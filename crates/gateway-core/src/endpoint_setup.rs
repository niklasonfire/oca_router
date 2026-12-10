use std::{
    fs, io,
    net::{Ipv4Addr, SocketAddr},
    sync::Arc,
};

use crate::{
    Adapter, AdapterSettings, DeviceProfile, DeviceStatus, Endpoint, Gateway, KnownDevice,
    MacAddress, ProxyDevice, ProxyError, ReportedIdentity, neighbour_table,
    proxy_devices::validate_proxy_name,
    transaction_queue::{Priority, Transaction, TransactionQueue},
    usable_device_revision,
};

#[derive(Debug)]
pub enum EndpointSetupError {
    InvalidInput(String),
    Unavailable(String),
    EndpointBusy(Endpoint),
    Proxy(MacAddress, ProxyError),
    Task(tokio::task::JoinError),
}

enum SetupIdentity {
    Protocol(Option<Arc<DeviceProfile>>),
    Neighbour(Arc<DeviceProfile>),
}

impl Gateway {
    pub async fn add_proxy_by_endpoint(
        self: &Arc<Self>,
        adapter_id: &str,
        input: &str,
        profile_id: Option<&str>,
        name: Option<String>,
        settings: AdapterSettings,
    ) -> Result<ProxyDevice, EndpointSetupError> {
        if let Some(name) = name.as_deref() {
            validate_proxy_name(name)
                .map_err(|detail| EndpointSetupError::InvalidInput(detail.to_owned()))?;
        }
        let index = self
            .adapters
            .iter()
            .position(|registered| registered.adapter.id() == adapter_id)
            .ok_or_else(|| {
                EndpointSetupError::InvalidInput(format!("unknown Adapter {adapter_id:?}"))
            })?;
        let adapter = &self.adapters[index].adapter;
        let reports_identity = adapter.capabilities().identity;
        let explicit_profile_required = || {
            EndpointSetupError::InvalidInput(format!(
                "Adapter {adapter_id} requires an explicit Device Profile. Available ids: {}",
                adapter.device_profile_ids().join(", ")
            ))
        };
        if !reports_identity && profile_id.is_none() {
            return Err(explicit_profile_required());
        }
        let settings = adapter
            .validate_settings(profile_id, settings)
            .map_err(EndpointSetupError::InvalidInput)?;
        let endpoint = adapter.parse_endpoint(input).map_err(|detail| {
            EndpointSetupError::InvalidInput(format!("invalid Endpoint {input:?}: {detail}"))
        })?;
        let selected = profile_id
            .map(|id| {
                adapter.configured_profile(id, &settings).ok_or_else(|| {
                    EndpointSetupError::InvalidInput(format!(
                        "unknown Device Profile {id:?} for Adapter {adapter_id}"
                    ))
                })
            })
            .transpose()?;

        let identity = match (reports_identity, selected) {
            (true, selected) => SetupIdentity::Protocol(selected),
            (false, Some(profile)) => SetupIdentity::Neighbour(profile),
            (false, None) => return Err(explicit_profile_required()),
        };
        let address = resolve_socket_address(&endpoint)
            .await
            .map_err(|error| match identity {
                SetupIdentity::Protocol(_) => contact_failed(&endpoint, error),
                SetupIdentity::Neighbour(_) => no_neighbour_mac(
                    &endpoint,
                    format!("could not resolve the Endpoint: {error}"),
                ),
            })?;
        let peer = Endpoint::from(address);
        let gateway = Arc::clone(self);
        // Finish the contact even if the client disconnects. The peer might be
        // a known MAC at a new address, so Endpoint equality cannot select a queue.
        tokio::spawn(async move {
            let registered = &gateway.adapters[index];
            let adapter = &*registered.adapter;
            let persistent =
                adapter.capabilities().push && matches!(&identity, SetupIdentity::Neighbour(_));
            // Keep the Endpoint reserved from the first contact until the Proxy
            // Device is published. This also covers contacts with an unknown MAC.
            let gate = {
                let mut state = gateway.state.lock().await;
                if state.is_static_ipv4_destination(&peer) {
                    return Err(EndpointSetupError::EndpointBusy(peer));
                }
                state.endpoint_gate(address)
            };
            let endpoint_guard = gate.lock_owned().await;
            // Discovery-based setup takes the same gates as a Scan. If its MAC
            // slot is busy, release both before waiting for that slot.
            let mut exclusive = if adapter.capabilities().discovery && !persistent {
                let scan = registered.scan.lock().await;
                Some((registered.wire.write().await, scan))
            } else {
                None
            };
            let mut contacted_session = None;
            let mut reserved_mac = None;
            let (identity, profile) = match identity {
                SetupIdentity::Protocol(selected) => {
                    identify(adapter, &peer, &endpoint, selected).await?
                }
                SetupIdentity::Neighbour(profile) => {
                    let SocketAddr::V4(address) = address else {
                        return Err(no_neighbour_mac(
                            &endpoint,
                            "the Linux ARP table requires an IPv4 Endpoint",
                        ));
                    };
                    // Pin contact and neighbour lookups to the same resolved address.
                    let mac = if persistent {
                        let known_mac = gateway.neighbour_mac(&endpoint, *address.ip()).await.ok();
                        // When ARP already identifies the peer, serialize setups
                        // for that MAC before opening a stream, even at another Endpoint.
                        if let Some(candidate) = known_mac {
                            let (queue, reservation) = gateway.reserve_setup_mac(candidate).await?;
                            reserved_mac = Some((candidate, queue, reservation.acquire().await));
                        }
                        gateway
                            .reject_duplicate_session(index, &peer, known_mac)
                            .await?;
                        let session = adapter
                            .contact_push_session(&peer, &profile, &settings)
                            .await
                            .map_err(|error| contact_failed(&endpoint, error))?;
                        contacted_session = Some(session);
                        gateway.neighbour_mac(&endpoint, *address.ip()).await?
                    } else {
                        let reply = adapter.contact(&peer, &profile).await;
                        drop(exclusive.take());
                        let mac = gateway.neighbour_mac(&endpoint, *address.ip()).await?;
                        reply.map_err(|error| contact_failed(&endpoint, error))?;
                        mac
                    };
                    (
                        ReportedIdentity {
                            mac,
                            model: profile.id.clone(),
                            revision: None,
                        },
                        profile,
                    )
                }
            };
            let ReportedIdentity {
                mac,
                model,
                revision,
            } = identity;
            let (transactions, transaction) = match reserved_mac {
                Some((candidate, queue, transaction)) if candidate == mac => (queue, transaction),
                previous => {
                    // A stale neighbour entry cannot determine the MAC slot.
                    drop(previous);
                    let (queue, reservation) = gateway.reserve_setup_mac(mac).await?;
                    if reservation.is_waiting() {
                        drop(exclusive.take());
                    }
                    (queue, reservation.acquire().await)
                }
            };
            drop(exclusive);
            let device = KnownDevice {
                model,
                device_revision: usable_device_revision(revision),
                status: DeviceStatus::Controllable,
                profile: Some(profile),
                reachable: !adapter.capabilities().push,
                eligible_for_mac_setup: true,
                adapter: index,
                endpoint: peer,
                last_static_ipv4_change: None,
                settings,
                session: None,
                // Successful contact clears rediscovery backoff, as a Scan does.
                rediscovery_backoff: None,
                transactions,
                values: Arc::default(),
            };
            let setup = Arc::clone(&gateway);
            tokio::task::spawn_blocking(move || {
                let _endpoint_guard = endpoint_guard;
                let _transaction = transaction;
                // Publication checks for a duplicate again under the state lock.
                setup.add_endpoint_device(mac, name, device, contacted_session)
            })
            .await
            .map_err(EndpointSetupError::Task)?
            .map_err(|error| EndpointSetupError::Proxy(mac, error))
        })
        .await
        .map_err(EndpointSetupError::Task)?
    }

    async fn reserve_setup_mac(
        &self,
        mac: MacAddress,
    ) -> Result<(Arc<TransactionQueue>, Transaction), EndpointSetupError> {
        let mut state = self.state.lock().await;
        let proxies = state
            .proxies
            .as_ref()
            .ok_or(EndpointSetupError::Proxy(mac, ProxyError::ShuttingDown))?;
        if proxies.contains_key(&mac) {
            return Err(EndpointSetupError::Proxy(mac, ProxyError::AlreadySetUp));
        }
        let queue = state.transaction_queue(mac);
        let reservation = self.reserve_transaction(mac, &queue, Priority::Normal);
        Ok((queue, reservation))
    }

    async fn reject_duplicate_session(
        &self,
        adapter: usize,
        endpoint: &Endpoint,
        current_mac: Option<MacAddress>,
    ) -> Result<(), EndpointSetupError> {
        let state = self.state.lock().await;
        let known = state.proxies.as_ref().and_then(|proxies| {
            if let Some(mac) = current_mac {
                return proxies.contains_key(&mac).then_some(mac);
            }
            // With a missing neighbour entry, avoid contacting an Endpoint
            // that already has a configured session. If the device moved to a
            // new IP, contact can briefly open a second connection before ARP
            // reveals the configured MAC. The Native Device's client limit
            // may be unknown.
            proxies.keys().copied().find(|mac| {
                let device = &state.devices[mac];
                device.adapter == adapter && &device.endpoint == endpoint
            })
        });
        if let Some(mac) = known {
            return Err(EndpointSetupError::Proxy(mac, ProxyError::AlreadySetUp));
        }
        Ok(())
    }

    async fn neighbour_mac(
        &self,
        endpoint: &Endpoint,
        address: Ipv4Addr,
    ) -> Result<MacAddress, EndpointSetupError> {
        let path = self.neighbour_table.clone();
        let entry = tokio::task::spawn_blocking(move || {
            fs::read_to_string(path).map(|table| neighbour_table::find_mac(&table, address))
        })
        .await
        .map_err(EndpointSetupError::Task)?;
        entry
            .map_err(|error| {
                no_neighbour_mac(
                    endpoint,
                    format!("could not read the Linux ARP table: {error}"),
                )
            })?
            .ok_or_else(|| {
                no_neighbour_mac(
                    endpoint,
                    "check that the Native Device is reachable on the local network",
                )
            })
    }
}

async fn resolve_socket_address(endpoint: &Endpoint) -> io::Result<SocketAddr> {
    endpoint
        .socket_addresses()
        .await?
        .min_by_key(SocketAddr::is_ipv6)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::AddrNotAvailable,
                "Endpoint resolved to no IP address",
            )
        })
}

async fn identify(
    adapter: &dyn Adapter,
    peer: &Endpoint,
    endpoint: &Endpoint,
    selected: Option<Arc<DeviceProfile>>,
) -> Result<(ReportedIdentity, Arc<DeviceProfile>), EndpointSetupError> {
    let identity = adapter
        .identify(peer)
        .await
        .map_err(|error| contact_failed(endpoint, error))?;
    let mac = identity.mac;
    let model = &identity.model;
    let profile = adapter.profile_for_model(model).map_err(|status| {
        let error = if status == DeviceStatus::NotControllable {
            ProxyError::NotControllable(model.clone())
        } else {
            ProxyError::NoDeviceProfile(model.clone())
        };
        EndpointSetupError::Proxy(mac, error)
    })?;
    if let Some(selected) = selected {
        if selected.id != profile.id {
            return Err(EndpointSetupError::InvalidInput(format!(
                "Device Profile {} does not match the reported model {model:?}, which uses {}",
                selected.id, profile.id
            )));
        }
    } else if profile.profile_warning().is_some() {
        return Err(EndpointSetupError::Proxy(
            mac,
            ProxyError::ExplicitProfileRequired(model.clone()),
        ));
    }
    Ok((identity, profile))
}

fn contact_failed(endpoint: &Endpoint, error: io::Error) -> EndpointSetupError {
    EndpointSetupError::Unavailable(format!(
        "could not contact Native Device at {endpoint}: {error}"
    ))
}

fn no_neighbour_mac(endpoint: &Endpoint, detail: impl std::fmt::Display) -> EndpointSetupError {
    EndpointSetupError::Unavailable(format!(
        "no MAC for {endpoint} in the neighbour table; {detail}"
    ))
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{Mutex, mpsc},
        time::{Duration, Instant},
    };

    use tokio::{
        sync::{Notify, oneshot},
        time::timeout,
    };

    use super::*;
    use crate::{
        AdapterCapabilities, DiscoveredDevice, NativeDevice, NativeEvent, NativeEvents,
        NativeSample, NativeSession, ObjectAddress, ProfileObject, ProfileObjectKind,
        ProfileProperty, PropertyClass, PropertySetting, PropertyValue, ProxyConfig, PushSession,
        ReportedIdentity, WriteConfirmation,
    };

    const PROFILE: &str = "Model A";
    const WARNING: &str = "A wrong Device Profile would address other controls.";

    struct IdentityAdapter {
        id: &'static str,
        devices: Vec<(Endpoint, MacAddress)>,
        profile: Arc<DeviceProfile>,
        held_identification: Option<HeldIdentification>,
        push: bool,
        identity: bool,
    }

    struct HeldIdentification {
        mac: MacAddress,
        entered: Arc<Notify>,
        release: Arc<Notify>,
    }

    #[async_trait::async_trait]
    impl Adapter for IdentityAdapter {
        fn id(&self) -> &'static str {
            self.id
        }

        fn capabilities(&self) -> AdapterCapabilities {
            AdapterCapabilities {
                discovery: true,
                identity: self.identity,
                push: self.push,
                poll: false,
                confirmation: WriteConfirmation::ReadBack,
            }
        }

        fn device_profile(&self, id: &str) -> Option<Arc<DeviceProfile>> {
            (id == PROFILE).then(|| Arc::clone(&self.profile))
        }

        fn device_profile_ids(&self) -> &[&str] {
            &[PROFILE]
        }

        fn open_push_session(
            &self,
            _: crate::EndpointResolver,
            _: &DeviceProfile,
            _: &AdapterSettings,
        ) -> Option<PushSession> {
            self.push.then(|| {
                let io: Arc<dyn NativeSession> = Arc::new(TestSession);
                let events: Box<dyn NativeEvents> =
                    Box::new(TestEvents(Some(NativeEvent::Connected(1))));
                (io, events)
            })
        }

        async fn contact_push_session(
            &self,
            endpoint: &Endpoint,
            _: &DeviceProfile,
            _: &AdapterSettings,
        ) -> io::Result<crate::ContactedPushSession> {
            self.identify(endpoint).await?;
            Ok(Box::new(|_| {
                let io: Arc<dyn NativeSession> = Arc::new(TestSession);
                let events: Box<dyn NativeEvents> =
                    Box::new(TestEvents(Some(NativeEvent::Connected(1))));
                (io, events)
            }))
        }

        fn poll_set(&self, _: &DeviceProfile) -> Vec<ObjectAddress> {
            Vec::new()
        }

        async fn scan(&self) -> io::Result<Vec<DiscoveredDevice>> {
            Ok(self
                .devices
                .iter()
                .map(|(endpoint, mac)| DiscoveredDevice {
                    device: NativeDevice {
                        model: PROFILE.to_owned(),
                        mac: *mac,
                        address: endpoint.to_string(),
                        status: DeviceStatus::Controllable,
                    },
                    endpoint: endpoint.clone(),
                    profile: Some(Arc::clone(&self.profile)),
                    revision: None,
                })
                .collect())
        }

        async fn identify(&self, endpoint: &Endpoint) -> io::Result<ReportedIdentity> {
            let (_, mac) = self
                .devices
                .iter()
                .find(|(peer, _)| peer == endpoint)
                .unwrap();
            if let Some(hold) = &self.held_identification
                && hold.mac == *mac
            {
                hold.entered.notify_one();
                hold.release.notified().await;
            }
            Ok(ReportedIdentity {
                mac: *mac,
                model: PROFILE.to_owned(),
                revision: None,
            })
        }

        async fn probe(&self, _: &Endpoint, _: MacAddress) -> io::Result<()> {
            unreachable!("the test only scans, identifies and sets up the Native Device")
        }

        async fn read_property(
            &self,
            _: &Endpoint,
            _: MacAddress,
            _: &ObjectAddress,
        ) -> io::Result<PropertyValue> {
            unreachable!("the profile has no properties")
        }

        async fn confirm_property_write(
            &self,
            _: &Endpoint,
            _: MacAddress,
            _: &ObjectAddress,
            setting: PropertyValue<f64>,
        ) -> io::Result<PropertyValue> {
            let PropertyValue::Gain(db) = setting else {
                unreachable!("the test only sets Gain")
            };
            Ok(PropertyValue::Gain(db as f32))
        }

        fn write_confirmation_timeout(&self) -> Duration {
            Duration::from_millis(200)
        }

        fn native_command_requires_identity(&self, _: &str) -> bool {
            unreachable!("the test does not send Native commands")
        }

        async fn send_native(&self, _: &Endpoint, _: MacAddress, _: &str) -> io::Result<String> {
            unreachable!("the test does not send Native commands")
        }
    }

    #[tokio::test]
    async fn reported_identity_still_requires_an_explicit_unverifiable_profile() {
        let mac = "02:00:00:00:17:09".parse().unwrap();
        let endpoint = "127.0.0.1:12345";
        let profile = DeviceProfile::new(PROFILE, "Test Manufacturer", Vec::new())
            .unwrap()
            .with_unverifiable_warning(WARNING);
        let adapter = IdentityAdapter {
            id: "identity-adapter",
            devices: vec![(endpoint.parse().unwrap(), mac)],
            profile: Arc::new(profile),
            held_identification: None,
            push: false,
            identity: true,
        };
        let config = ProxyConfig::new(
            "Test Gateway".to_owned(),
            0,
            0,
            false,
            Duration::from_secs(1),
            Duration::from_secs(10),
        )
        .unwrap();
        let gateway = Arc::new(Gateway::new(vec![Box::new(adapter)], config, |_| Ok(())));

        let endpoint_add = gateway
            .add_proxy_by_endpoint(
                "identity-adapter",
                endpoint,
                None,
                None,
                AdapterSettings::new(),
            )
            .await;
        assert!(matches!(
            endpoint_add,
            Err(EndpointSetupError::Proxy(found, ProxyError::ExplicitProfileRequired(model)))
                if found == mac && model == PROFILE
        ));

        let scan = gateway.scan().await.unwrap();
        assert_eq!(scan[0].mac, mac);
        let scanned = Arc::clone(&gateway);
        let scan_add = tokio::task::spawn_blocking(move || scanned.add_proxy(mac, None))
            .await
            .unwrap();
        assert!(matches!(
            scan_add, Err(ProxyError::ExplicitProfileRequired(model)) if model == PROFILE
        ));

        let added = gateway
            .add_proxy_by_endpoint(
                "identity-adapter",
                endpoint,
                Some(PROFILE),
                None,
                AdapterSettings::new(),
            )
            .await
            .unwrap();
        assert_eq!(added.mac, mac);
        assert_eq!(added.device_profile, PROFILE);
        assert_eq!(added.profile_warning.as_deref(), Some(WARNING));
        tokio::task::spawn_blocking(move || gateway.shutdown())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn endpoint_setup_leaves_unrelated_native_writes_running() {
        let current = "02:00:00:00:17:10".parse().unwrap();
        let added = "02:00:00:00:17:11".parse().unwrap();
        let other = "02:00:00:00:17:12".parse().unwrap();
        let existing_endpoint = "127.0.0.1:12345";
        let new_endpoint = "127.0.0.1:12346";
        let other_endpoint = "127.0.0.1:12347";
        let profile = gain_profile();
        let identifying = Arc::new(Notify::new());
        let finish_identifying = Arc::new(Notify::new());
        let adapter = IdentityAdapter {
            id: "identity-adapter",
            devices: vec![
                (existing_endpoint.parse().unwrap(), current),
                (new_endpoint.parse().unwrap(), added),
            ],
            profile: Arc::clone(&profile),
            held_identification: Some(HeldIdentification {
                mac: added,
                entered: Arc::clone(&identifying),
                release: Arc::clone(&finish_identifying),
            }),
            push: false,
            identity: true,
        };
        let other_adapter = IdentityAdapter {
            id: "other-adapter",
            devices: vec![(other_endpoint.parse().unwrap(), other)],
            profile,
            held_identification: None,
            push: false,
            identity: true,
        };
        let config = ProxyConfig::new(
            "Test Gateway".to_owned(),
            0,
            0,
            false,
            Duration::from_secs(1),
            Duration::from_secs(10),
        )
        .unwrap();
        let (entered, saving) = oneshot::channel();
        let entered = Mutex::new(Some(entered));
        let (finish, release) = mpsc::channel();
        let release = Mutex::new(release);
        let gateway = Arc::new(Gateway::new(
            vec![Box::new(adapter), Box::new(other_adapter)],
            config,
            move |setups| {
                if setups.contains_key(&added)
                    && let Some(entered) = entered.lock().unwrap().take()
                {
                    entered.send(()).unwrap();
                    let _ = release.lock().unwrap().recv();
                }
                Ok(())
            },
        ));
        gateway
            .add_proxy_by_endpoint(
                "identity-adapter",
                existing_endpoint,
                None,
                None,
                AdapterSettings::new(),
            )
            .await
            .unwrap();
        gateway
            .add_proxy_by_endpoint(
                "other-adapter",
                other_endpoint,
                None,
                None,
                AdapterSettings::new(),
            )
            .await
            .unwrap();

        let setup = Arc::clone(&gateway);
        let setup = tokio::spawn(async move {
            setup
                .add_proxy_by_endpoint(
                    "identity-adapter",
                    new_endpoint,
                    None,
                    None,
                    AdapterSettings::new(),
                )
                .await
        });
        timeout(Duration::from_secs(2), identifying.notified())
            .await
            .unwrap();
        let other_write = timeout(
            Duration::from_secs(2),
            gateway.set_proxy_value(other, "Gain", PropertySetting::Number(-3.0)),
        )
        .await;
        finish_identifying.notify_one();
        timeout(Duration::from_secs(2), saving)
            .await
            .unwrap()
            .unwrap();
        let write = timeout(
            Duration::from_secs(2),
            gateway.set_proxy_value(current, "Gain", PropertySetting::Number(-6.0)),
        )
        .await;
        finish.send(()).unwrap();
        assert_eq!(setup.await.unwrap().unwrap().mac, added);
        assert_eq!(
            other_write
                .expect("Set was blocked by identification on another Adapter")
                .unwrap()
                .value,
            Some(PropertyValue::Gain(-3.0)),
        );
        assert_eq!(
            write
                .expect("Set was blocked by the other device's config save")
                .unwrap()
                .value,
            Some(PropertyValue::Gain(-6.0))
        );
        tokio::task::spawn_blocking(move || gateway.shutdown())
            .await
            .unwrap();
    }
    struct TestSession;

    #[async_trait::async_trait]
    impl NativeSession for TestSession {
        async fn read_property(&self, epoch: u64, _: &ObjectAddress) -> io::Result<NativeSample> {
            Ok(NativeSample {
                epoch,
                sampled_at: Instant::now(),
                value: PropertyValue::Gain(0.0),
            })
        }

        async fn confirm_property_write(
            &self,
            epoch: u64,
            _: &ObjectAddress,
            setting: PropertyValue<f64>,
        ) -> io::Result<NativeSample> {
            let PropertyValue::Gain(db) = setting else {
                unreachable!()
            };
            Ok(NativeSample {
                epoch,
                sampled_at: Instant::now(),
                value: PropertyValue::Gain(db as f32),
            })
        }

        async fn send_native(&self, _: u64, _: &str) -> io::Result<String> {
            unreachable!("the test only sets Gain")
        }
    }

    struct TestEvents(Option<NativeEvent>);

    #[async_trait::async_trait]
    impl NativeEvents for TestEvents {
        async fn recv(&mut self) -> Option<NativeEvent> {
            if let Some(event) = self.0.take() {
                return Some(event);
            }
            std::future::pending().await
        }
    }

    fn gain_profile() -> Arc<DeviceProfile> {
        let profile = DeviceProfile::new(
            PROFILE,
            "Test Manufacturer",
            vec![ProfileObject {
                ono: 4096,
                role: "Gain".to_owned(),
                kind: ProfileObjectKind::Property(ProfileProperty {
                    address: ObjectAddress::new("gain"),
                    class: PropertyClass::Gain {
                        initial_db: 0.0,
                        min_db: -99.0,
                        max_db: 15.0,
                    },
                }),
            }],
        )
        .unwrap();
        Arc::new(profile)
    }

    #[tokio::test]
    async fn endpoint_setup_never_holds_a_write_on_another_session() {
        let current = "02:00:00:00:17:20".parse().unwrap();
        let added = "02:00:00:00:17:21".parse().unwrap();
        let existing_endpoint = "127.0.0.1:12345";
        let new_endpoint = "127.0.0.1:12346";
        let identifying = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let adapter = IdentityAdapter {
            id: "push-adapter",
            devices: vec![
                (existing_endpoint.parse().unwrap(), current),
                (new_endpoint.parse().unwrap(), added),
            ],
            profile: gain_profile(),
            held_identification: Some(HeldIdentification {
                mac: added,
                entered: Arc::clone(&identifying),
                release: Arc::clone(&release),
            }),
            push: true,
            identity: true,
        };
        let config = ProxyConfig::new(
            "Test Gateway".to_owned(),
            0,
            0,
            false,
            Duration::from_secs(1),
            Duration::from_secs(10),
        )
        .unwrap();
        let gateway = Arc::new(Gateway::new(vec![Box::new(adapter)], config, |_| Ok(())));
        gateway
            .add_proxy_by_endpoint(
                "push-adapter",
                existing_endpoint,
                None,
                None,
                AdapterSettings::new(),
            )
            .await
            .unwrap();
        timeout(Duration::from_secs(2), async {
            while gateway.get_proxy_value(current, "Gain").await.is_err() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();

        let setup = Arc::clone(&gateway);
        let setup = tokio::spawn(async move {
            setup
                .add_proxy_by_endpoint(
                    "push-adapter",
                    new_endpoint,
                    None,
                    None,
                    AdapterSettings::new(),
                )
                .await
        });
        timeout(Duration::from_secs(2), identifying.notified())
            .await
            .unwrap();
        let write = timeout(
            Duration::from_millis(500),
            gateway.set_proxy_value(current, "Gain", PropertySetting::Number(-6.0)),
        )
        .await;
        release.notify_one();
        assert_eq!(setup.await.unwrap().unwrap().mac, added);
        assert_eq!(
            write
                .expect("another session's setup held the write")
                .unwrap()
                .value,
            Some(PropertyValue::Gain(-6.0))
        );
        tokio::task::spawn_blocking(move || gateway.shutdown())
            .await
            .unwrap();
    }
    #[tokio::test]
    async fn push_setup_allows_another_endpoint_to_contact_during_config_save() {
        let first = "02:00:00:00:18:11".parse().unwrap();
        let other = "02:00:00:00:18:12".parse().unwrap();
        let first_addr = "127.0.0.1:12345";
        let other_addr = "127.0.0.2:12345";
        let arp = tempfile::NamedTempFile::new().unwrap();
        fs::write(arp.path(), format!(
            "IP address HW type Flags HW address Mask Device\n127.0.0.1 0x1 0x2 {first} * eth0\n127.0.0.2 0x1 0x2 {other} * eth0\n"
        )).unwrap();
        let contacting = Arc::new(Notify::new());
        let release_contact = Arc::new(Notify::new());
        let adapter = IdentityAdapter {
            id: "push-adapter",
            devices: vec![
                (first_addr.parse().unwrap(), first),
                (other_addr.parse().unwrap(), other),
            ],
            profile: gain_profile(),
            held_identification: Some(HeldIdentification {
                mac: other,
                entered: Arc::clone(&contacting),
                release: Arc::clone(&release_contact),
            }),
            push: true,
            identity: false,
        };
        let config = ProxyConfig::new(
            "Test Gateway".to_owned(),
            0,
            0,
            false,
            Duration::from_secs(1),
            Duration::from_secs(10),
        )
        .unwrap();
        let (entered, saving) = oneshot::channel();
        let entered = Mutex::new(Some(entered));
        let (finish, release_save) = mpsc::channel();
        let release_save = Mutex::new(release_save);
        let gateway = Arc::new(
            Gateway::new(vec![Box::new(adapter)], config, move |_| {
                if let Some(entered) = entered.lock().unwrap().take() {
                    entered.send(()).unwrap();
                    let _ = release_save.lock().unwrap().recv();
                }
                Ok(())
            })
            .with_neighbour_table(arp.path().to_owned()),
        );

        let setup = |endpoint| {
            let gateway = Arc::clone(&gateway);
            tokio::spawn(async move {
                gateway
                    .add_proxy_by_endpoint(
                        "push-adapter",
                        endpoint,
                        Some(PROFILE),
                        None,
                        AdapterSettings::new(),
                    )
                    .await
            })
        };
        let first_setup = setup(first_addr);
        timeout(Duration::from_secs(2), saving)
            .await
            .unwrap()
            .unwrap();
        let other_setup = setup(other_addr);
        let reached = timeout(Duration::from_millis(500), contacting.notified()).await;
        finish.send(()).unwrap();
        release_contact.notify_one();
        assert_eq!(first_setup.await.unwrap().unwrap().mac, first);
        assert_eq!(other_setup.await.unwrap().unwrap().mac, other);
        reached.expect("contact waited for an unrelated Proxy Device's config save");
        tokio::task::spawn_blocking(move || gateway.shutdown())
            .await
            .unwrap();
    }
}
