use oca_device::oca_types::ONo;
use std::{
    collections::{BTreeMap, BTreeSet, btree_map::Entry},
    future::Future,
    io,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    sync::{OwnedMutexGuard, watch},
    time::timeout,
};

use crate::{
    ConfirmedWrite, DiscoveredDevice, Endpoint, Gateway, GatewayState, KnownDevice, MacAddress,
    NativeCommandError, NativeDevice, ObjectAddress, ProfileProperty, PropertyClass,
    PropertySample, PropertyValue, StaticIpv4Setting, WriteConfirmation,
    property_backing::ProxyPropertySource,
    transaction_queue::{Priority, Transaction, TransactionQueue},
    usable_device_revision,
};

const INITIAL_REDISCOVERY_BACKOFF: Duration = Duration::from_secs(5);
const MAX_REDISCOVERY_BACKOFF: Duration = Duration::from_secs(60);

pub(super) struct StaticIpv4Move {
    adapter: usize,
    original: Endpoint,
    target: SocketAddrV4,
    destination: Endpoint,
    _endpoint_guard: OwnedMutexGuard<()>,
}

type ReadReply = watch::Receiver<Option<Result<Arc<PropertySample>, NativeCommandError>>>;

pub(super) struct PendingRead {
    replies: ReadReply,
    pub(super) priority: Priority,
}

pub(super) enum NativeRead {
    Cached(PropertyValue),
    Pending(ReadReply),
}

pub(super) struct CompletedScan {
    started_at: Instant,
    completed_at: Instant,
    endpoints: BTreeMap<MacAddress, Endpoint>,
}

pub(super) struct WriteOutcome {
    pub result: Result<PropertyValue, NativeCommandError>,
    pub rediscover_with: Option<usize>,
    pub updates: Vec<(ONo, ObjectAddress, PropertyClass, PropertyValue)>,
    pub refresh: Vec<ObjectAddress>,
}

impl WriteOutcome {
    fn failed(error: NativeCommandError, rediscover_with: Option<usize>) -> Self {
        Self {
            result: Err(error),
            rediscover_with,
            updates: Vec::new(),
            refresh: Vec::new(),
        }
    }
}

struct PollFailure {
    endpoint: Endpoint,
    at: Instant,
    backed_off_until: Instant,
}

#[derive(Clone, Copy)]
pub(super) struct RediscoveryBackoff {
    until: Instant,
    delay: Duration,
}

impl Gateway {
    pub async fn scan(self: &Arc<Self>) -> io::Result<Vec<NativeDevice>> {
        if self.log_native_queue {
            eprintln!("Scan requested");
        }
        let mut pending = Vec::new();
        for (index, registered) in self.adapters.iter().enumerate() {
            if !registered.adapter.capabilities().discovery {
                continue;
            }
            let gateway = Arc::clone(self);
            pending.push(tokio::spawn(async move {
                // Serialize this Adapter's results with rediscovery and Endpoint contact.
                let mut cached = gateway.adapters[index].scan.lock().await;
                let (started_at, discovered) = gateway.scan_adapter(index, &mut cached).await?;
                let record = Arc::clone(&gateway);
                tokio::task::spawn_blocking(move || {
                    record.record_scan(index, started_at, discovered)
                })
                .await
                .map_err(io::Error::other)?
            }));
        }
        // An Adapter can run its Scan even while an earlier Adapter is identifying
        // an Endpoint. Merge the returned candidates in registration order.
        let mut devices = BTreeMap::new();
        let mut error = None;
        for scan in pending {
            match scan
                .await
                .map_err(io::Error::other)
                .and_then(|result| result)
            {
                Ok(found) => devices.extend(found.into_iter().map(|device| (device.mac, device))),
                Err(failure) => {
                    error.get_or_insert(failure);
                }
            }
        }
        error.map_or_else(|| Ok(devices.into_values().collect()), Err)
    }

    async fn scan_adapter(
        self: &Arc<Self>,
        index: usize,
        cached: &mut Option<CompletedScan>,
    ) -> io::Result<(Instant, Vec<DiscoveredDevice>)> {
        let registered = &self.adapters[index];
        let started_at = Instant::now();
        let result = registered.exchange(registered.adapter.scan()).await;
        let endpoints = result
            .as_ref()
            .map(|devices| {
                devices
                    .iter()
                    .map(|device| (device.device.mac, device.endpoint.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let endpoints = if result.is_ok() && registered.adapter.scan_verifies_candidates() {
            let gateway = Arc::clone(self);
            tokio::task::spawn_blocking(move || {
                gateway.invalidate_scan_candidates(index, started_at, &endpoints);
                endpoints
            })
            .await
            .map_err(io::Error::other)?
        } else {
            endpoints
        };
        *cached = Some(CompletedScan {
            started_at,
            completed_at: Instant::now(),
            endpoints,
        });
        result.map(|devices| (started_at, devices))
    }

    fn invalidate_scan_candidates(
        &self,
        index: usize,
        started_at: Instant,
        endpoints: &BTreeMap<MacAddress, Endpoint>,
    ) {
        let adapter = &self.adapters[index].adapter;
        let _updates = self.proxy_updates.lock().unwrap();
        let mut state = self.state.blocking_lock();
        let unverified: Vec<_> = state
            .devices
            .iter()
            .filter(|&(&mac, device)| {
                device.adapter == index
                    && adapter.scan_covers_endpoint(&device.endpoint)
                    && state.scan_can_update(mac, started_at)
                    && (endpoints.get(&mac) != Some(&device.endpoint)
                        || !state.scan_can_use_endpoint(mac, &device.endpoint, started_at))
            })
            .map(|(&mac, _)| mac)
            .collect();
        for mac in unverified {
            state.devices.get_mut(&mac).unwrap().eligible_for_mac_setup = false;
        }
    }

    fn record_scan(
        &self,
        adapter: usize,
        started_at: Instant,
        devices: Vec<DiscoveredDevice>,
    ) -> io::Result<Vec<NativeDevice>> {
        let mut devices: BTreeMap<_, _> = devices
            .into_iter()
            .map(|discovered| (discovered.device.mac, discovered))
            .collect();
        let _updates = self.proxy_updates.lock().unwrap();
        let protected = {
            let state = self.state.blocking_lock();
            devices.retain(|&mac, discovered| {
                state.scan_can_update(mac, started_at)
                    && state.scan_can_use_endpoint(mac, &discovered.endpoint, started_at)
            });
            state
                .devices
                .keys()
                .copied()
                .filter(|&mac| !state.scan_can_update(mac, started_at))
                .collect::<BTreeSet<_>>()
        };
        self.remember_proxy_endpoints(
            devices
                .iter()
                .map(|(&mac, discovered)| (mac, adapter, &discovered.endpoint)),
        )?;
        let mut state = self.state.blocking_lock();
        for (&mac, device) in &mut state.devices {
            if device.adapter == adapter
                && !devices.contains_key(&mac)
                && !protected.contains(&mac)
                && self.adapters[adapter]
                    .adapter
                    .scan_covers_endpoint(&device.endpoint)
            {
                device.mark_unreachable();
            }
        }
        let mut found = Vec::with_capacity(devices.len());
        for (mac, discovered) in devices {
            let set_up = state
                .proxies
                .as_ref()
                .is_some_and(|proxies| proxies.contains_key(&mac));
            if set_up {
                let device = state.devices.get_mut(&mac).unwrap();
                if device.adapter == adapter {
                    device.mark_reachable(&discovered.endpoint);
                    device.eligible_for_mac_setup = true;
                }
            } else {
                let transactions = state.transaction_queue(mac);
                let values = state
                    .devices
                    .get(&mac)
                    .filter(|device| {
                        device.adapter == adapter && device.endpoint == discovered.endpoint
                    })
                    .map(|device| Arc::clone(&device.values))
                    .unwrap_or_default();
                state.remember_device(
                    mac,
                    KnownDevice {
                        model: discovered.device.model.clone(),
                        device_revision: usable_device_revision(discovered.revision),
                        status: discovered.device.status,
                        profile: discovered.profile,
                        reachable: true,
                        eligible_for_mac_setup: true,
                        adapter,
                        endpoint: discovered.endpoint,
                        last_static_ipv4_change: None,
                        settings: Default::default(),
                        session: None,
                        rediscovery_backoff: None,
                        transactions,
                        values,
                    },
                );
            }
            found.push(discovered.device);
        }
        Ok(found)
    }

    pub async fn send_native(
        self: &Arc<Self>,
        mac: MacAddress,
        request: &str,
    ) -> Result<String, NativeCommandError> {
        let request = request.to_owned();
        self.with_native_queue(mac, move |gateway| async move {
            let (index, endpoint) = gateway.native_target(mac).await?;
            let adapter = &gateway.adapters[index].adapter;
            let request = request.as_str();
            let session = gateway.state.lock().await.devices[&mac].session.clone();
            if let Some(session) = session {
                let epoch = session.epoch().map_err(NativeCommandError::from)?;
                return session
                    .io
                    .send_native(epoch, request)
                    .await
                    .map_err(NativeCommandError::from);
            }
            let requires_identity = adapter.native_command_requires_identity(request);
            gateway
                .run_native_operation(
                    mac,
                    index,
                    endpoint,
                    requires_identity,
                    |endpoint| async move { adapter.send_native(&endpoint, mac, request).await },
                )
                .await
                .map(|(value, _)| value)
                .map_err(NativeCommandError::from)
        })
        .await
    }

    pub async fn set_native_static_ipv4(
        self: &Arc<Self>,
        mac: MacAddress,
        address: Ipv4Addr,
        netmask: Ipv4Addr,
    ) -> Result<Endpoint, NativeCommandError> {
        self.with_native_queue(mac, move |gateway| async move {
            gateway.relocate_static_ipv4(mac, address, netmask).await
        })
        .await
    }

    /// Both entry points hold the same per-device transaction across verification and save.
    async fn relocate_static_ipv4(
        self: &Arc<Self>,
        mac: MacAddress,
        address: Ipv4Addr,
        netmask: Ipv4Addr,
    ) -> Result<Endpoint, NativeCommandError> {
        let reserve = Arc::clone(self);
        let operation =
            tokio::task::spawn_blocking(move || reserve.reserve_static_ipv4(mac, address))
                .await
                .map_err(io::Error::other)??;
        let registered = &self.adapters[operation.adapter];
        self.exchange_stateless(
            mac,
            operation.adapter,
            &operation.original,
            registered
                .adapter
                .set_static_ipv4(&operation.original, mac, operation.target, netmask),
        )
        .await?;

        let gateway = Arc::clone(self);
        tokio::task::spawn_blocking(move || -> io::Result<Endpoint> {
            let _updates = gateway.proxy_updates.lock().unwrap();
            let destination = &operation.destination;
            {
                let mut state = gateway.state.blocking_lock();
                state.check_static_ipv4_endpoint(mac, destination)?;
                // Keep the verified route available for diagnostics if saving fails.
                let device = state.devices.get_mut(&mac).unwrap();
                device.values.invalidate_all();
                device.mark_reachable(destination);
                device.last_static_ipv4_change = Some(Instant::now());
            }
            gateway
                .remember_proxy_endpoints(std::iter::once((mac, operation.adapter, destination)))
                .map_err(|error| {
                    io::Error::other(format!(
                        "verified {destination} but could not save the Endpoint: {error}",
                    ))
                })?;
            Ok(destination.clone())
        })
        .await
        .map_err(io::Error::other)?
        .map_err(NativeCommandError::from)
    }

    fn reserve_static_ipv4(
        &self,
        mac: MacAddress,
        address: Ipv4Addr,
    ) -> io::Result<Arc<StaticIpv4Move>> {
        // Order admission against add/remove and saves. The endpoint guard and
        // live operation marker protect the move after we drop this mutex.
        let _updates = self.proxy_updates.lock().unwrap();
        let mut state = self.state.blocking_lock();
        let device = &state.devices[&mac];
        let Endpoint::HostPort { port, .. } = device.endpoint else {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "expected a socket Endpoint",
            ));
        };
        let target = SocketAddrV4::new(address, port);
        let socket = SocketAddr::V4(target);
        let destination = Endpoint::from(socket);
        state.check_static_ipv4_endpoint(mac, &destination)?;
        let operation = Arc::new(StaticIpv4Move {
            adapter: device.adapter,
            original: device.endpoint.clone(),
            target,
            destination,
            _endpoint_guard: state.endpoint_gate(socket).try_lock_owned().map_err(|_| {
                io::Error::new(
                    io::ErrorKind::AddrInUse,
                    "destination is reserved by another Endpoint operation",
                )
            })?,
        });
        state
            .static_ipv4_moves
            .retain(|_, operation| operation.strong_count() != 0);
        state
            .static_ipv4_moves
            .insert(mac, Arc::downgrade(&operation));
        Ok(operation)
    }

    pub(super) async fn read_native_property(
        self: &Arc<Self>,
        mac: MacAddress,
        address: &ObjectAddress,
    ) -> Result<PropertyValue, NativeCommandError> {
        let mut replies = {
            let mut state = self.state.lock().await;
            match self.schedule_native_read(&mut state, mac, address, false)? {
                NativeRead::Cached(value) => return Ok(value),
                NativeRead::Pending(replies) => replies,
            }
        };
        replies
            .changed()
            .await
            .map_err(|error| NativeCommandError::Transport(io::Error::other(error).into()))?;
        let sample = replies
            .borrow()
            .as_ref()
            .expect("a shared read publishes one result")
            .clone()?;
        sample
            .get(address)
            .cloned()
            .flatten()
            .ok_or_else(|| unavailable(address))
    }

    pub(super) fn schedule_native_read(
        self: &Arc<Self>,
        state: &mut GatewayState,
        mac: MacAddress,
        address: &ObjectAddress,
        poll: bool,
    ) -> Result<NativeRead, NativeCommandError> {
        let device = state
            .devices
            .get(&mac)
            .ok_or(NativeCommandError::UnknownMac)?;
        if let Some(value) = device.cached_read(address)? {
            return Ok(NativeRead::Cached(value));
        }
        let key = self.adapters[device.adapter].adapter.read_key(address);
        let replies = match state
            .pending_reads
            .entry(mac)
            .or_default()
            .entry(key.clone())
        {
            Entry::Occupied(entry) => {
                let pending = entry.get();
                if !poll {
                    pending.priority.promote();
                    if self.log_native_queue {
                        eprintln!("Joined {address} read for Native Device {mac}");
                    }
                }
                pending.replies.clone()
            }
            Entry::Vacant(entry) => {
                let (result, replies) = watch::channel(None);
                let priority = if poll {
                    Priority::poll()
                } else {
                    Priority::Normal
                };
                entry.insert(PendingRead {
                    replies: replies.clone(),
                    priority: priority.clone(),
                });
                let transaction =
                    self.reserve_transaction(mac, &device.transactions, priority.clone());
                let gateway = Arc::clone(self);
                let address = address.clone();
                // Finish the shared read even if the initiating client disconnects.
                tokio::spawn(async move {
                    let transaction = transaction.acquire().await;
                    let reply = gateway
                        .refresh_native_property(mac, &key, &address, &priority, transaction)
                        .await;
                    let mut state = gateway.state.lock().await;
                    if let Some(pending) = state.pending_reads.get_mut(&mac) {
                        pending.remove(&key);
                        if pending.is_empty() {
                            state.pending_reads.remove(&mac);
                        }
                    }
                    result.send_replace(Some(reply));
                });
                replies
            }
        };
        Ok(NativeRead::Pending(replies))
    }

    async fn refresh_native_property(
        self: &Arc<Self>,
        mac: MacAddress,
        key: &ObjectAddress,
        address: &ObjectAddress,
        priority: &Priority,
        transaction: Transaction,
    ) -> Result<Arc<PropertySample>, NativeCommandError> {
        let ((index, endpoint), session) = {
            let state = self.state.lock().await;
            if priority.is_poll_only()
                && !state
                    .proxies
                    .as_ref()
                    .is_some_and(|proxies| proxies.contains_key(&mac))
            {
                return Err(NativeCommandError::UnknownMac);
            }
            let device = &state.devices[&mac];
            if key == address
                && let Some(value) = device.cached_read(address)?
            {
                return Ok(Arc::new(BTreeMap::from([(key.clone(), Some(value))])));
            }
            (device.native_target()?, device.session.clone())
        };
        let registered = &self.adapters[index];
        let adapter = &registered.adapter;
        if let Some(session) = session {
            let value = self.read_session_property(mac, &session, key).await?;
            return Ok(Arc::new(BTreeMap::from([(key.clone(), Some(value))])));
        }
        let ((value, sampled_at), source) = if matches!(priority, Priority::Poll(_)) {
            let value = match self
                .exchange_stateless(
                    mac,
                    index,
                    &endpoint,
                    adapter.read_sample(&endpoint, mac, key),
                )
                .await
            {
                Ok(value) => value,
                Err(error) => {
                    if no_reply(&error) {
                        let failure = self.back_off_poll(mac, index, endpoint).await;
                        drop(transaction);
                        if let Some(failure) = failure {
                            let gateway = Arc::clone(self);
                            tokio::spawn(async move {
                                if let Err(error) =
                                    gateway.recover_address(mac, index, Some(failure)).await
                                {
                                    eprintln!(
                                        "Address rediscovery after a poll of Native Device {mac} failed: {error}"
                                    );
                                }
                            });
                        }
                    }
                    return Err(NativeCommandError::Transport(error.into()));
                }
            };
            let sampled_at = Instant::now();
            self.mark_reachable(mac, index, &endpoint).await;
            ((value, sampled_at), endpoint)
        } else {
            self.run_native_operation(mac, index, endpoint, false, |endpoint| async move {
                let value = adapter.read_sample(&endpoint, mac, key).await?;
                Ok((value, Instant::now()))
            })
            .await
            .map_err(|error| NativeCommandError::Transport(error.into()))?
        };
        let publications = {
            let state = self.state.lock().await;
            let device = &state.devices[&mac];
            if device.adapter == index && device.endpoint == source && device.reachable {
                publications(&state, mac, &value, sampled_at)
            } else {
                Vec::new()
            }
        };
        for (ono, address, class, sample, source) in publications {
            source.publish_read(ono, address, class, sample).await;
        }
        Ok(Arc::new(value))
    }

    pub(super) async fn schedule_followup(
        self: &Arc<Self>,
        mac: MacAddress,
        addresses: Vec<ObjectAddress>,
    ) {
        let mut state = self.state.lock().await;
        for address in addresses {
            let _ = self.schedule_native_read(&mut state, mac, &address, true);
        }
    }

    pub(super) async fn write_native_property(
        self: &Arc<Self>,
        mac: MacAddress,
        property: &ProfileProperty,
        setting: PropertyValue<f64>,
        relocation: Option<StaticIpv4Setting>,
    ) -> WriteOutcome {
        let address = &property.address;
        if let Some(relocation) = relocation {
            if let Err(error) = self
                .relocate_static_ipv4(mac, relocation.address, relocation.netmask)
                .await
            {
                return WriteOutcome::failed(error, None);
            }
            let PropertyValue::Json { json } = setting else {
                unreachable!("relocation must be structured")
            };
            let value = PropertyValue::Json { json };
            let state = self.state.lock().await;
            state.devices[&mac]
                .values
                .record_action(address, value.clone());
            return WriteOutcome {
                result: Ok(value),
                rediscover_with: None,
                updates: Vec::new(),
                refresh: Vec::new(),
            };
        }
        let (target, session, reachable) = {
            let state = self.state.lock().await;
            let device = &state.devices[&mac];
            if device.session.is_none() && !property.class.is_action() {
                device.values.invalidate(address);
            }
            (
                device.native_target(),
                device.session.clone(),
                device.reachable,
            )
        };
        let (index, endpoint) = match target {
            Ok(target) => target,
            Err(error) => {
                return WriteOutcome::failed(error, None);
            }
        };
        let registered = &self.adapters[index];
        let adapter = &registered.adapter;
        // A persistent Interaction allows four reply intervals for dispatch
        // (current request and probe fence), then one for wire I/O. A write
        // behind one transaction can spend both budgets twice, up to 2 s at
        // the SQ default, plus any earlier queued work and publication time.
        // Legacy exchanges take the Adapter wire gate and can wait through
        // the current exchange and one Endpoint contact.
        let result = if let Some(session) = &session {
            async {
                let epoch = session.epoch()?;
                if !reachable {
                    return Err(io::Error::new(
                        io::ErrorKind::NotConnected,
                        "Native Device has not proven liveness",
                    ));
                }
                let sample = session
                    .io
                    .confirm_property_write(epoch, address, setting)
                    .await?;
                Ok((
                    ConfirmedWrite::from(sample.value),
                    sample.sampled_at,
                    Some(sample.epoch),
                ))
            }
            .await
        } else {
            self.exchange_stateless(mac, index, &endpoint, async {
                let value = timeout(
                    adapter.write_confirmation_timeout(),
                    adapter.confirm_write(&endpoint, mac, address, setting),
                )
                .await
                .map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::TimedOut,
                        match adapter.capabilities().confirmation {
                            WriteConfirmation::ReadBack => "write read-back timed out",
                            WriteConfirmation::Ack => "write acknowledgement timed out",
                        },
                    )
                })??;
                Ok((value, Instant::now(), None))
            })
            .await
        };
        let (confirmed, sampled_at, epoch) = match result {
            Ok(value) => value,
            Err(error) => {
                let rediscover_with = (session.is_none() && no_reply(&error)).then_some(index);
                return WriteOutcome::failed(error.into(), rediscover_with);
            }
        };
        let ConfirmedWrite {
            value,
            updates,
            refresh,
        } = confirmed;
        let mut state = self.state.lock().await;
        let device = state.devices.get_mut(&mac).unwrap();
        let mut changed = Vec::new();
        // A newer Scan may already have moved the MAC. Keep that address and its
        // cache, and acknowledge the value confirmed by the original endpoint.
        if let (Some(session), Some(epoch)) = (&session, epoch) {
            if device
                .session
                .as_ref()
                .is_some_and(|binding| binding.matches(&session.io, epoch))
            {
                device.values.record(address, value.clone(), sampled_at);
            }
        } else if device.adapter == index && device.endpoint == endpoint {
            device.mark_reachable(&endpoint);
            for address in &refresh {
                device.values.invalidate(address);
            }
            if property.class.is_action() {
                device.values.record_action(address, value.clone());
            } else {
                device.values.record(address, value.clone(), sampled_at);
            }
            changed = publications(&state, mac, &updates, sampled_at)
                .into_iter()
                .map(|(ono, address, class, value, _)| (ono, address, class, value))
                .collect();
        }
        WriteOutcome {
            result: Ok(value),
            rediscover_with: None,
            updates: changed,
            refresh,
        }
    }

    pub(super) fn rediscover_after_write(
        self: &Arc<Self>,
        mac: MacAddress,
        index: usize,
        transaction: Transaction,
    ) {
        let gateway = Arc::clone(self);
        tokio::spawn(async move {
            // Reuse the #7 recovery while later transactions wait for the MAC's
            // current address. The write has already been completed or returned.
            let _transaction = transaction;
            if let Err(error) = gateway.rediscover(mac, index).await {
                eprintln!(
                    "Address rediscovery after a write to Native Device {mac} failed: {error}"
                );
            }
        });
    }

    pub(super) fn reserve_transaction(
        &self,
        mac: MacAddress,
        queue: &Arc<TransactionQueue>,
        priority: Priority,
    ) -> Transaction {
        let transaction = queue.reserve(priority);
        if transaction.is_waiting() && self.log_native_queue {
            eprintln!("Queued transaction for Native Device {mac}");
        }
        transaction
    }

    async fn native_target(
        &self,
        mac: MacAddress,
    ) -> Result<(usize, Endpoint), NativeCommandError> {
        let state = self.state.lock().await;
        state
            .devices
            .get(&mac)
            .ok_or(NativeCommandError::UnknownMac)?
            .native_target()
    }

    // Let an operation and any recovery run together inside the Native Device's queue.
    async fn with_native_queue<T, F, Fut>(
        self: &Arc<Self>,
        mac: MacAddress,
        operation: F,
    ) -> Result<T, NativeCommandError>
    where
        T: Send + 'static,
        F: FnOnce(Arc<Self>) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T, NativeCommandError>> + Send + 'static,
    {
        let queue = self
            .state
            .lock()
            .await
            .devices
            .get(&mac)
            .map(|device| Arc::clone(&device.transactions))
            .ok_or(NativeCommandError::UnknownMac)?;
        let transaction = self
            .reserve_transaction(mac, &queue, Priority::Normal)
            .acquire()
            .await;
        let gateway = Arc::clone(self);

        // Keep the operation in flight until it finishes, even if the client disconnects.
        tokio::spawn(async move {
            let _transaction = transaction;
            operation(gateway).await
        })
        .await
        .map_err(|error| NativeCommandError::Transport(io::Error::other(error).into()))?
    }

    async fn run_native_operation<T, Fut>(
        self: &Arc<Self>,
        mac: MacAddress,
        index: usize,
        endpoint: Endpoint,
        requires_identity: bool,
        operation: impl Fn(Endpoint) -> Fut,
    ) -> io::Result<(T, Endpoint)>
    where
        Fut: Future<Output = io::Result<T>> + Send,
    {
        let registered = &self.adapters[index];
        if requires_identity {
            // A replyless command cannot distinguish successful delivery from a timeout.
            // Resolve its MAC before sending it once.
            let endpoint = match registered
                .exchange_at(&endpoint, registered.adapter.probe(&endpoint, mac))
                .await
            {
                Ok(()) => {
                    self.mark_reachable(mac, index, &endpoint).await;
                    endpoint
                }
                Err(error) if no_reply(&error) => {
                    self.rediscover(mac, index).await?.ok_or(error)?
                }
                Err(error) => return Err(error),
            };
            return registered
                .exchange_at(&endpoint, operation(endpoint.clone()))
                .await
                .map(|value| (value, endpoint));
        }

        let (value, source) = match self
            .exchange_stateless(mac, index, &endpoint, operation(endpoint.clone()))
            .await
        {
            Ok(value) => (value, endpoint),
            Err(error) if no_reply(&error) => {
                let moved = self
                    .rediscover(mac, index)
                    .await?
                    .filter(|address| *address != endpoint)
                    .ok_or(error)?;
                (
                    self.exchange_stateless(mac, index, &moved, operation(moved.clone()))
                        .await?,
                    moved,
                )
            }
            Err(error) => return Err(error),
        };
        self.mark_reachable(mac, index, &source).await;
        Ok((value, source))
    }

    async fn mark_reachable(&self, mac: MacAddress, index: usize, endpoint: &Endpoint) {
        let mut state = self.state.lock().await;
        let device = state.devices.get_mut(&mac).unwrap();
        if device.adapter == index && &device.endpoint == endpoint {
            device.mark_reachable(endpoint);
        }
    }

    async fn exchange_stateless<T>(
        &self,
        mac: MacAddress,
        index: usize,
        endpoint: &Endpoint,
        exchange: impl Future<Output = io::Result<T>>,
    ) -> io::Result<T> {
        let result = self.adapters[index].exchange_at(endpoint, exchange).await;
        // The Adapter could contact the Endpoint but could not establish the
        // configured peer. Invalidate its samples and let the next exchange retry.
        if let Err(error) = &result
            && error.kind() == io::ErrorKind::NotConnected
        {
            let mut state = self.state.lock().await;
            let device = state.devices.get_mut(&mac).unwrap();
            if device.adapter == index && &device.endpoint == endpoint {
                device.mark_unreachable();
            }
        }
        result
    }

    async fn rediscover(
        self: &Arc<Self>,
        mac: MacAddress,
        index: usize,
    ) -> io::Result<Option<Endpoint>> {
        self.recover_address(mac, index, None).await
    }

    async fn back_off_poll(
        &self,
        mac: MacAddress,
        index: usize,
        endpoint: Endpoint,
    ) -> Option<PollFailure> {
        let mut state = self.state.lock().await;
        if !state.proxies.as_ref()?.contains_key(&mac) {
            return None;
        }
        let device = state.devices.get_mut(&mac)?;
        if device.adapter != index || device.endpoint != endpoint {
            return None;
        }
        let at = Instant::now();
        let backed_off_until = device.back_off(at);
        Some(PollFailure {
            endpoint,
            at,
            backed_off_until,
        })
    }

    async fn recover_address(
        self: &Arc<Self>,
        mac: MacAddress,
        index: usize,
        poll: Option<PollFailure>,
    ) -> io::Result<Option<Endpoint>> {
        let registered = &self.adapters[index];
        if !registered.adapter.capabilities().discovery {
            return Ok(None);
        }
        let failed_at = poll
            .as_ref()
            .map_or_else(Instant::now, |failure| failure.at);
        let (mut scans, may_start_scan) = if poll.is_none() {
            (registered.scan.lock().await, true)
        } else if let Ok(cached) = registered.scan.try_lock() {
            (cached, true)
        } else {
            // Only reuse an overlapping Scan. Waiting poll recoveries must not
            // start more Scans ahead of an explicit Scan waiting for this lock.
            (registered.scan.lock().await, false)
        };
        let reusable = if let Some(scan) = scans.as_ref() {
            scan.completed_at >= failed_at
                && self
                    .state
                    .lock()
                    .await
                    .scan_can_update(mac, scan.started_at)
        } else {
            false
        };
        if !reusable {
            if !may_start_scan {
                return Ok(None);
            }
            if let Some(failure) = &poll
                && !self.state.lock().await.has_poll_failure(mac, failure)
            {
                return Ok(None);
            }
            if let Err(error) = self.scan_adapter(index, &mut scans).await {
                eprintln!("Rediscovery Scan for Native Device {mac} failed: {error}");
            }
        }
        let Some((started_at, endpoint)) = scans.as_ref().and_then(|scan| {
            scan.endpoints
                .get(&mac)
                .map(|endpoint| (scan.started_at, endpoint.clone()))
        }) else {
            if poll.is_none() {
                self.state
                    .lock()
                    .await
                    .devices
                    .get_mut(&mac)
                    .unwrap()
                    .back_off(Instant::now());
            }
            return Ok(None);
        };
        // A discovery reply from the same endpoint does not confirm property
        // reads have recovered. Let the next poll verify them after backoff.
        if poll
            .as_ref()
            .is_some_and(|failure| failure.endpoint == endpoint)
        {
            return Ok(None);
        }
        let gateway = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            let _updates = gateway.proxy_updates.lock().unwrap();
            let state = gateway.state.blocking_lock();
            if state.devices[&mac].adapter != index
                || !state.scan_can_update(mac, started_at)
                || !state.scan_can_use_endpoint(mac, &endpoint, started_at)
            {
                return Ok(None);
            }
            let apply = poll
                .as_ref()
                .is_none_or(|failure| state.has_poll_failure(mac, failure));
            drop(state);
            if apply {
                gateway.remember_proxy_endpoints(std::iter::once((mac, index, &endpoint)))?;
                let mut state = gateway.state.blocking_lock();
                let device = state.devices.get_mut(&mac).unwrap();
                device.mark_reachable(&endpoint);
                device.eligible_for_mac_setup = true;
            }
            Ok(Some(endpoint))
        })
        .await
        .map_err(io::Error::other)?
    }
}

impl GatewayState {
    // Checked under proxy_updates at publication, which also orders relocation
    // admission and verification. Scan never waits for the relocating MAC's queue.
    fn scan_can_update(&self, mac: MacAddress, started_at: Instant) -> bool {
        !self.static_ipv4_in_progress(mac)
            && self
                .devices
                .get(&mac)
                .and_then(|device| device.last_static_ipv4_change)
                .is_none_or(|changed| changed < started_at)
    }

    fn scan_can_use_endpoint(
        &self,
        mac: MacAddress,
        endpoint: &Endpoint,
        started_at: Instant,
    ) -> bool {
        !self.is_static_ipv4_destination(endpoint)
            && !self.devices.iter().any(|(&other, device)| {
                other != mac
                    && &device.endpoint == endpoint
                    && device
                        .last_static_ipv4_change
                        .is_some_and(|changed| changed >= started_at)
            })
    }

    pub(super) fn static_ipv4_in_progress(&self, mac: MacAddress) -> bool {
        self.static_ipv4_moves
            .get(&mac)
            .is_some_and(|operation| operation.strong_count() != 0)
    }

    pub(super) fn is_static_ipv4_destination(&self, endpoint: &Endpoint) -> bool {
        self.static_ipv4_moves
            .values()
            .filter_map(std::sync::Weak::upgrade)
            .any(|operation| operation.destination == *endpoint)
    }

    fn check_static_ipv4_endpoint(
        &self,
        mac: MacAddress,
        destination: &Endpoint,
    ) -> io::Result<()> {
        if !self
            .proxies
            .as_ref()
            .is_some_and(|proxies| proxies.contains_key(&mac))
        {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "Native Device has no configured Proxy Device",
            ));
        }
        if self
            .devices
            .iter()
            .any(|(other, device)| *other != mac && device.endpoint == *destination)
        {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                "destination is assigned to another Native Device",
            ));
        }
        Ok(())
    }

    fn has_poll_failure(&self, mac: MacAddress, failure: &PollFailure) -> bool {
        self.proxies
            .as_ref()
            .is_some_and(|proxies| proxies.contains_key(&mac))
            && self.devices[&mac].backed_off_until() == Some(failure.backed_off_until)
    }
}

impl KnownDevice {
    pub(super) fn backed_off_until(&self) -> Option<Instant> {
        self.rediscovery_backoff
            .as_ref()
            .map(|backoff| backoff.until)
    }

    fn back_off(&mut self, now: Instant) -> Instant {
        self.mark_unreachable();
        let delay = self
            .rediscovery_backoff
            .as_ref()
            .map_or(INITIAL_REDISCOVERY_BACKOFF, |backoff| {
                (backoff.delay * 2).min(MAX_REDISCOVERY_BACKOFF)
            });
        let until = now + delay;
        self.rediscovery_backoff = Some(RediscoveryBackoff { until, delay });
        until
    }

    fn native_target(&self) -> Result<(usize, Endpoint), NativeCommandError> {
        if self
            .backed_off_until()
            .is_some_and(|until| Instant::now() < until)
        {
            return Err(NativeCommandError::RediscoveryBackoff);
        }
        Ok((self.adapter, self.endpoint.clone()))
    }

    fn cached_read(
        &self,
        address: &ObjectAddress,
    ) -> Result<Option<PropertyValue>, NativeCommandError> {
        let cached = match self.values.for_get(address) {
            Some(None) => return Err(unavailable(address)),
            Some(Some(value)) => Some(value),
            None => None,
        };
        if cached.is_none()
            && let Some(session) = &self.session
        {
            session
                .epoch()
                .map_err(|error| NativeCommandError::Transport(error.into()))?;
        }
        Ok(cached)
    }

    fn mark_reachable(&mut self, endpoint: &Endpoint) {
        if &self.endpoint != endpoint {
            self.values.invalidate_all();
            self.endpoint = endpoint.clone();
        }
        self.reachable = true;
        self.rediscovery_backoff = None;
    }

    pub(super) fn mark_unreachable(&mut self) {
        self.reachable = false;
        self.values.invalidate_all();
    }
}

fn unavailable(address: &ObjectAddress) -> NativeCommandError {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("Native sample does not provide {address}"),
    )
    .into()
}

type Publication = (
    ONo,
    ObjectAddress,
    PropertyClass,
    PropertyValue,
    Arc<ProxyPropertySource>,
);

fn publications(
    state: &GatewayState,
    mac: MacAddress,
    sample: &PropertySample,
    sampled_at: Instant,
) -> Vec<Publication> {
    state.devices[&mac]
        .values
        .record_batch(sample, sampled_at)
        .into_iter()
        .filter_map(|address| {
            let (ono, class, source) = state.property_publisher(mac, &address)?;
            let value = sample.get(&address)?.clone()?;
            Some((ono, address, class, value, source))
        })
        .collect()
}

fn no_reply(error: &io::Error) -> bool {
    // Connected UDP sockets can report an ICMP port-unreachable instead of timing out.
    matches!(
        error.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::ConnectionRefused
    )
}
