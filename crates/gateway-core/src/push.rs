use std::{
    io,
    sync::{Arc, Weak},
    time::{Duration, Instant},
};

use async_trait::async_trait;
use tokio::{sync::oneshot, time::sleep};

use crate::{
    Endpoint, EndpointResolver, Gateway, MacAddress, NativeCommandError, ObjectAddress,
    PropertyValue, neighbour_table, transaction_queue::Priority,
};

/// Events from a persistent Interaction, in stream order. The epoch changes
/// on each connection. A transport connection does not establish reachability.
pub enum NativeEvent {
    Connected(u64),
    Proven {
        epoch: u64,
        endpoint: Endpoint,
    },
    Disconnected,
    Changed {
        address: ObjectAddress,
        sample: NativeSample,
    },
}

/// A sample stamped when observed on the Native Device connection. Events can
/// wait behind a write in the queue, so publication cannot use queue arrival time.
pub struct NativeSample {
    pub epoch: u64,
    pub sampled_at: Instant,
    pub value: PropertyValue,
}

pub type PushSession = (Arc<dyn NativeSession>, Box<dyn NativeEvents>);

/// A contacted Transport which can be adopted by a single persistent Interaction
/// once setup has identified its MAC and made the Proxy Device.
pub type ContactedPushSession = Box<dyn FnOnce(EndpointResolver) -> PushSession + Send>;

#[async_trait]
pub trait NativeEvents: Send {
    /// Receive the next event from the Adapter's bounded push buffer.
    async fn recv(&mut self) -> Option<NativeEvent>;
}

#[async_trait]
pub trait NativeSession: Send + Sync {
    // Operations own their wire deadline. The Gateway holds the Native Device
    // transaction slot until the operation completes, so each must be bounded.
    /// Minimum spacing between reads used to refresh the profile after connecting.
    fn initial_read_spacing(&self) -> Duration {
        Duration::ZERO
    }
    async fn read_property(&self, epoch: u64, address: &ObjectAddress) -> io::Result<NativeSample>;
    async fn confirm_property_write(
        &self,
        epoch: u64,
        address: &ObjectAddress,
        value: PropertyValue<f64>,
    ) -> io::Result<NativeSample>;
    async fn send_native(&self, epoch: u64, request: &str) -> io::Result<String>;
}

#[derive(Clone)]
pub(super) struct SessionBinding {
    pub io: Arc<dyn NativeSession>,
    pub epoch: Option<u64>,
}

impl SessionBinding {
    pub fn epoch(&self) -> io::Result<u64> {
        self.epoch.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotConnected,
                "Native Device stream is disconnected",
            )
        })
    }

    pub fn matches(&self, session: &Arc<dyn NativeSession>, epoch: u64) -> bool {
        self.epoch == Some(epoch) && Arc::ptr_eq(&self.io, session)
    }
}

impl Gateway {
    pub(super) fn start_push_session(
        self: &Arc<Self>,
        state: &mut crate::GatewayState,
        mac: MacAddress,
        contacted: Option<ContactedPushSession>,
    ) {
        let device = state.devices.get_mut(&mac).unwrap();
        let adapter = &self.adapters[device.adapter].adapter;
        if !adapter.capabilities().push {
            return;
        }
        let profile = device.profile.as_deref().unwrap();
        let table = self.neighbour_table.clone();
        let verify_table = table.clone();
        let gateway = Arc::downgrade(self);
        let resolver = EndpointResolver::new(
            device.endpoint.clone(),
            move |endpoint| {
                let table = table.clone();
                async move {
                    tokio::task::spawn_blocking(move || {
                        let table = std::fs::read_to_string(table).ok()?;
                        let Endpoint::HostPort { host, port } = endpoint else {
                            return None;
                        };
                        let ip = neighbour_table::find_ip(&table, mac)?;
                        (host != ip.to_string())
                            .then(|| Endpoint::from(std::net::SocketAddr::from((ip, port))))
                    })
                    .await
                    .ok()
                    .flatten()
                }
            },
            move |attempt, peer| {
                let table = verify_table.clone();
                let gateway = gateway.clone();
                async move {
                    let Some(gateway) = gateway.upgrade() else {
                        return false;
                    };
                    let require_match =
                        gateway.state.lock().await.devices[&mac].endpoint != attempt;
                    tokio::task::spawn_blocking(move || {
                        let Endpoint::HostPort { host, .. } = peer else {
                            return !require_match;
                        };
                        let Ok(address) = host.parse() else {
                            return !require_match;
                        };
                        let table = std::fs::read_to_string(table).unwrap_or_default();
                        neighbour_table::permits_peer(&table, address, mac, require_match)
                    })
                    .await
                    .unwrap_or(false)
                }
            },
        );
        let opened = match contacted {
            Some(adopt) => Some(adopt(resolver)),
            None => adapter.open_push_session(resolver, profile, &device.settings),
        };
        let Some((session, events)) = opened else {
            return;
        };
        device.values.set_push_connection(false);
        device.session = Some(SessionBinding {
            io: session.clone(),
            epoch: None,
        });
        let (stop, stopped) = oneshot::channel();
        state
            .proxies
            .as_mut()
            .unwrap()
            .get_mut(&mac)
            .unwrap()
            .stop_push = Some(stop);
        tokio::spawn(monitor(Arc::downgrade(self), mac, session, events, stopped));
    }

    pub(super) async fn read_session_property(
        &self,
        mac: MacAddress,
        binding: &SessionBinding,
        address: &ObjectAddress,
    ) -> Result<PropertyValue, NativeCommandError> {
        let read = async { binding.io.read_property(binding.epoch()?, address).await };
        let sample = read
            .await
            .map_err(|error| NativeCommandError::Transport(error.into()))?;
        let value = sample.value.clone();
        self.publish_session_sample(mac, &binding.io, address, sample, false)
            .await;
        Ok(value)
    }

    async fn publish_session_sample(
        &self,
        mac: MacAddress,
        session: &Arc<dyn NativeSession>,
        address: &ObjectAddress,
        sample: NativeSample,
        pushed: bool,
    ) {
        let publication = {
            let mut state = self.state.lock().await;
            let device = state.devices.get_mut(&mac).unwrap();
            if !device
                .session
                .as_ref()
                .is_some_and(|binding| binding.matches(session, sample.epoch))
            {
                return;
            }
            if !pushed {
                // A reply to a get proves protocol reachability.
                device.reachable = true;
            }
            let changed = if pushed {
                device
                    .values
                    .record_push(address, sample.value.clone(), sample.sampled_at)
            } else {
                device
                    .values
                    .record(address, sample.value.clone(), sample.sampled_at)
            };
            changed
                .then(|| state.property_publisher(mac, address))
                .flatten()
        };
        if let Some((ono, class, source)) = publication {
            source
                .publish_read(ono, address.clone(), class, sample.value)
                .await;
        }
    }
}

async fn monitor(
    gateway: Weak<Gateway>,
    mac: MacAddress,
    session: Arc<dyn NativeSession>,
    mut events: Box<dyn NativeEvents>,
    mut stopped: oneshot::Receiver<()>,
) {
    loop {
        let event = tokio::select! {
            _ = &mut stopped => return,
            event = events.recv() => event,
        };
        let ended = event.is_none();
        let Some(gateway) = gateway.upgrade() else {
            return;
        };
        let mut state = gateway.state.lock().await;
        let device = state.devices.get_mut(&mac).unwrap();
        let Some(binding) = device
            .session
            .as_mut()
            .filter(|binding| Arc::ptr_eq(&binding.io, &session))
        else {
            return;
        };
        match event.unwrap_or(NativeEvent::Disconnected) {
            NativeEvent::Connected(epoch) => {
                binding.epoch = Some(epoch);
                device.values.set_push_connection(true);
                let binding = binding.clone();
                let spacing = binding.io.initial_read_spacing();
                let addresses = device.profile.as_ref().unwrap().addresses();
                let queue = device.transactions.clone();
                drop(state);
                // Keep the receiver draining while the initial reads are paced.
                let gateway = Arc::downgrade(&gateway);
                tokio::spawn(async move {
                    for address in addresses {
                        let Some(gateway) = gateway.upgrade() else {
                            return;
                        };
                        let transaction = gateway
                            .reserve_transaction(mac, &queue, Priority::poll())
                            .acquire()
                            .await;
                        {
                            let state = gateway.state.lock().await;
                            let current = state.devices[&mac].session.as_ref();
                            if !current.is_some_and(|current| current.matches(&binding.io, epoch)) {
                                return;
                            }
                        }
                        // Some configured addresses may be unsupported on the
                        // Native Device. Skip a failed read and keep pacing;
                        // the epoch check stops the refresh on disconnect.
                        let _ = gateway.read_session_property(mac, &binding, &address).await;
                        drop(transaction);
                        sleep(spacing).await;
                    }
                });
            }
            NativeEvent::Proven { epoch, endpoint } => {
                if binding.epoch != Some(epoch) {
                    continue;
                }
                device.reachable = true;
                if device.endpoint != endpoint {
                    let index = device.adapter;
                    drop(state);
                    let gateway = gateway.clone();
                    let session = session.clone();
                    let saved = tokio::task::spawn_blocking(move || {
                        let _updates = gateway.proxy_updates.lock().unwrap();
                        let state = gateway.state.blocking_lock();
                        let is_current = state.devices[&mac]
                            .session
                            .as_ref()
                            .is_some_and(|binding| binding.matches(&session, epoch));
                        drop(state);
                        if is_current {
                            gateway.remember_proxy_endpoints(std::iter::once((
                                mac, index, &endpoint,
                            )))?;
                            gateway
                                .state
                                .blocking_lock()
                                .devices
                                .get_mut(&mac)
                                .unwrap()
                                .endpoint = endpoint;
                        }
                        Ok::<_, io::Error>(())
                    })
                    .await
                    .map_err(io::Error::other)
                    .and_then(|saved| saved);
                    if let Err(error) = saved {
                        eprintln!("Saving Endpoint for Native Device {mac} failed: {error}");
                    }
                }
            }
            NativeEvent::Disconnected => {
                binding.epoch = None;
                device.reachable = false;
                device.values.set_push_connection(false);
                if ended {
                    return;
                }
            }
            NativeEvent::Changed { address, sample } => {
                let reservation =
                    gateway.reserve_transaction(mac, &device.transactions, Priority::Normal);
                drop(state);
                let _transaction = reservation.acquire().await;
                gateway
                    .publish_session_sample(mac, &session, &address, sample, true)
                    .await;
            }
        }
    }
}
