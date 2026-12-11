use std::{
    collections::BTreeMap,
    fmt, io,
    net::{Ipv4Addr, SocketAddr, TcpListener},
    ops::RangeInclusive,
    sync::Arc,
    time::Duration,
};

use oca_device::oca_types::ONo;
use oca_factory::{
    BlockSpec, DeviceIdentity, DeviceRuntime, DeviceSpec, Float32ValueSpec, GainSpec, MuteState,
    NetworkConfig, ObjectClass, ObjectSpec, PanBalanceSpec, RuntimeError, RuntimeOptions,
    StringValueSpec, SwitchSpec,
};
use oca_net::ServerError;
use serde::{
    Deserialize, Deserializer, Serialize,
    de::{self, MapAccess, Visitor, value::MapAccessDeserializer},
};

use crate::{
    AdapterSettings, ContactedPushSession, DeviceProfile, DeviceStatus, Endpoint, Gateway,
    GatewayState, KnownDevice, MacAddress, NativeCommandError, ObjectAddress, ProfileObject,
    ProfileObjectKind, PropertyClass, ProxySetups,
    polling::PollSchedule,
    property_backing::ProxyPropertySource,
    proxy_values::{MappedObject, PropertyBindings, describe},
};

const MAX_IDENTITY_BYTES: usize = 64;
// Match oca-core's MAX_CONFIGURED_PENDING_COMMANDS. The stack keeps it private.
const MAX_PROXY_PENDING_COMMAND_CAPACITY: usize = u16::MAX as usize;

pub struct ProxyConfig {
    name: String,
    ports: RangeInclusive<u16>,
    advertise_mdns: bool,
    runtime_options: RuntimeOptions,
    log_startup: bool,
    pub(super) active_poll_interval: Duration,
    pub(super) idle_poll_interval: Duration,
}

impl ProxyConfig {
    pub const DEFAULT_PENDING_COMMAND_CAPACITY: usize = 64;

    pub fn new(
        name: String,
        first_port: u16,
        last_port: u16,
        advertise_mdns: bool,
        active_poll_interval: Duration,
        idle_poll_interval: Duration,
    ) -> io::Result<Self> {
        if name.len() > MAX_IDENTITY_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "gateway_name must fit the OCA stack's 64-byte device message",
            ));
        }
        if first_port > last_port || (first_port == 0 && last_port != 0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Proxy Device port range must be nonzero and ascending, or 0–0 for OS-assigned ports",
            ));
        }
        Ok(Self {
            name,
            ports: first_port..=last_port,
            advertise_mdns,
            runtime_options: RuntimeOptions::default()
                .with_pending_command_capacity(Self::DEFAULT_PENDING_COMMAND_CAPACITY),
            log_startup: false,
            active_poll_interval,
            idle_poll_interval,
        })
    }

    pub fn with_pending_command_capacity(mut self, capacity: usize) -> io::Result<Self> {
        if !(1..=MAX_PROXY_PENDING_COMMAND_CAPACITY).contains(&capacity) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "proxy_pending_command_capacity must be between 1 and {MAX_PROXY_PENDING_COMMAND_CAPACITY} (got {capacity})"
                ),
            ));
        }
        self.runtime_options = self.runtime_options.with_pending_command_capacity(capacity);
        Ok(self)
    }

    pub fn with_startup_logging(mut self, enabled: bool) -> Self {
        self.log_startup = enabled;
        self
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ProxyDevice {
    pub mac: MacAddress,
    pub name: String,
    pub port: u16,
    pub reachable: bool,
    pub device_profile: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_revision: Option<String>,
    pub profile_warning: Option<String>,
    #[serde(default, skip_serializing_if = "AdapterSettings::is_empty")]
    pub settings: AdapterSettings,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProxySetup {
    adapter: String,
    model: String,
    device_profile: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    device_revision: Option<String>,
    #[serde(default, skip_serializing_if = "AdapterSettings::is_empty")]
    settings: AdapterSettings,
    #[serde(
        alias = "last_known_address",
        deserialize_with = "deserialize_endpoint"
    )]
    last_known_endpoint: Endpoint,
    name: String,
    port: u16,
}

fn deserialize_endpoint<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Endpoint, D::Error> {
    struct EndpointVisitor;

    impl<'de> Visitor<'de> for EndpointVisitor {
        type Value = Endpoint;

        fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
            out.write_str("an Endpoint mapping or a legacy socket address string")
        }

        fn visit_str<E: de::Error>(self, address: &str) -> Result<Self::Value, E> {
            address
                .parse::<SocketAddr>()
                .map(Endpoint::from)
                .map_err(E::custom)
        }

        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
            Endpoint::deserialize(MapAccessDeserializer::new(map))
        }
    }

    deserializer.deserialize_any(EndpointVisitor)
}

#[derive(Debug)]
pub enum ProxyError {
    UnknownMac,
    UnverifiedScanCandidate,
    AlreadySetUp,
    StaticIpv4InProgress,
    NotSetUp,
    NotControllable(String),
    NoDeviceProfile(String),
    ExplicitProfileRequired(String),
    InvalidName(&'static str),
    NoAvailablePort { first: u16, last: u16 },
    StoredPortOccupied(u16),
    Runtime(RuntimeError),
    Config(io::Error),
    ShuttingDown,
    NotPresented(String),
    UnknownRolePath(String),
    InvalidValue(String),
    Read(NativeCommandError),
    Write(NativeCommandError),
}

pub(crate) struct ConfiguredProxy {
    setup: ProxySetup,
    runtime: Result<Presentation, String>,
    pub(super) poll: PollSchedule,
    pub(super) stop_push: Option<tokio::sync::oneshot::Sender<()>>,
}

struct Presentation {
    runtime: DeviceRuntime,
    objects: Arc<[MappedObject]>,
    publishers: BTreeMap<ObjectAddress, (ONo, PropertyClass)>,
    source: Arc<ProxyPropertySource>,
}

impl ConfiguredProxy {
    pub(super) fn has_sessions(&self) -> bool {
        self.runtime
            .as_ref()
            .is_ok_and(|presentation| presentation.runtime.session_count() > 0)
    }

    fn summary(&self, mac: MacAddress, device: &KnownDevice) -> ProxyDevice {
        ProxyDevice {
            mac,
            name: self.setup.name.clone(),
            port: self.setup.port,
            reachable: device.reachable,
            device_profile: self.setup.device_profile.clone(),
            device_revision: self.setup.device_revision.clone(),
            settings: device.profile.as_ref().map_or_else(
                || self.setup.settings.clone(),
                |profile| profile.effective_settings(&self.setup.settings),
            ),
            profile_warning: device
                .profile
                .as_deref()
                .and_then(DeviceProfile::profile_warning)
                .map(str::to_owned),
            error: self.runtime.as_ref().err().cloned(),
        }
    }

    fn stop(self, mac: MacAddress) {
        drop(self.stop_push);
        if let Ok(presentation) = self.runtime
            && let Err(error) = presentation.runtime.stop()
        {
            eprintln!("Stopping Proxy Device for {mac} failed: {error}");
        }
    }
}

impl Gateway {
    /// Restores set-up Native Devices and their Proxy Devices. Call before serving the Control API.
    pub fn restore(self: &Arc<Self>, mut setups: ProxySetups) -> io::Result<()> {
        let _updates = self.proxy_updates.lock().unwrap();
        let mut state = self.state.blocking_lock();
        let mut ports = BTreeMap::new();
        for (&mac, setup) in &mut setups {
            let invalid = |message: &str| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("Proxy Device for {mac}: {message}"),
                )
            };
            if setup.port == 0 || setup.name.len() > MAX_IDENTITY_BYTES {
                return Err(invalid("invalid name or port"));
            }
            if let Some(other_mac) = ports.insert(setup.port, mac) {
                return Err(invalid(&format!(
                    "port {} is also assigned to {other_mac}",
                    setup.port
                )));
            }
            let adapter = self
                .adapters
                .iter()
                .position(|registered| registered.adapter.id() == setup.adapter)
                .ok_or_else(|| invalid(&format!("unknown Adapter {}", setup.adapter)))?;
            let adapter_impl = &self.adapters[adapter].adapter;
            setup.settings = adapter_impl
                .validate_settings(
                    Some(&setup.device_profile),
                    std::mem::take(&mut setup.settings),
                )
                .map_err(|detail| invalid(&detail))?;
            let profile = adapter_impl
                .configured_profile(&setup.device_profile, &setup.settings)
                .ok_or_else(|| {
                    invalid(&format!("unknown Device Profile {}", setup.device_profile))
                })?;
            let transactions = state.transaction_queue(mac);
            state.remember_device(
                mac,
                KnownDevice {
                    model: setup.model.clone(),
                    device_revision: setup.device_revision.clone(),
                    status: DeviceStatus::Controllable,
                    profile: Some(profile),
                    reachable: false,
                    adapter,
                    endpoint: setup.last_known_endpoint.clone(),
                    settings: setup.settings.clone(),
                    session: None,
                    rediscovery_backoff: None,
                    eligible_for_mac_setup: true,
                    last_static_ipv4_change: None,
                    transactions,
                    values: Arc::default(),
                },
            );
        }
        (self.save_proxy_setups)(&setups)?;
        for (mac, setup) in setups {
            let device = &state.devices[&mac];
            let profile = device.profile.as_deref().unwrap();
            let source = ProxyPropertySource::new(self, mac, device);
            let runtime = start_stored_proxy(mac, &setup, &self.proxy_config, profile, &source)
                .map_err(|(_, detail)| detail);
            state.proxies.as_mut().unwrap().insert(
                mac,
                ConfiguredProxy {
                    setup,
                    runtime,
                    poll: PollSchedule::new(mac, &self.proxy_config),
                    stop_push: None,
                },
            );
            self.start_push_session(&mut state, mac, None);
        }
        Ok(())
    }

    /// Starts a Proxy Device and advertises it when DNS-SD is enabled. Call on a blocking thread.
    pub fn add_proxy(
        self: &Arc<Self>,
        mac: MacAddress,
        name: Option<String>,
    ) -> Result<ProxyDevice, ProxyError> {
        let _updates = self.proxy_updates.lock().unwrap();
        let state = self.state.blocking_lock();
        let proxies = state.proxies.as_ref().ok_or(ProxyError::ShuttingDown)?;
        let device = state
            .devices
            .get(&mac)
            .ok_or(ProxyError::UnknownMac)?
            .clone();
        if state.static_ipv4_in_progress(mac) || state.is_static_ipv4_destination(&device.endpoint)
        {
            return Err(ProxyError::StaticIpv4InProgress);
        }
        if let Some(proxy) = proxies.get(&mac) {
            if proxy.runtime.is_ok() {
                return Err(ProxyError::AlreadySetUp);
            }
            let profile = device
                .profile
                .as_deref()
                .expect("a set-up Native Device has a Device Profile");
            let source = ProxyPropertySource::new(self, mac, &device);
            let setup = proxy.setup.clone();
            drop(state);
            let runtime = start_stored_proxy(mac, &setup, &self.proxy_config, profile, &source);
            let mut state = self.state.blocking_lock();
            let state = &mut *state;
            let proxy = state.proxies.as_mut().unwrap().get_mut(&mac).unwrap();
            proxy.runtime = match runtime {
                Ok(runtime) => Ok(runtime),
                Err((error, detail)) => {
                    proxy.runtime = Err(detail);
                    return Err(error);
                }
            };
            return Ok(proxy.summary(mac, &state.devices[&mac]));
        }
        if !device.eligible_for_mac_setup {
            return Err(ProxyError::UnverifiedScanCandidate);
        }
        if device
            .profile
            .as_ref()
            .is_some_and(|profile| profile.profile_warning().is_some())
        {
            return Err(ProxyError::ExplicitProfileRequired(device.model.clone()));
        }
        let setups = proxy_setups(proxies);
        drop(state);
        let proxy = self.start_new_proxy(mac, name, &device, setups)?;
        let mut state = self.state.blocking_lock();
        let result = proxy.summary(mac, &state.devices[&mac]);
        state.proxies.as_mut().unwrap().insert(mac, proxy);
        self.start_push_session(&mut state, mac, None);
        Ok(result)
    }

    pub(super) fn add_endpoint_device(
        self: &Arc<Self>,
        mac: MacAddress,
        name: Option<String>,
        mut device: KnownDevice,
        contacted: Option<ContactedPushSession>,
    ) -> Result<ProxyDevice, ProxyError> {
        let _updates = self.proxy_updates.lock().unwrap();
        let state = self.state.blocking_lock();
        let proxies = state.proxies.as_ref().ok_or(ProxyError::ShuttingDown)?;
        if proxies.contains_key(&mac) {
            return Err(ProxyError::AlreadySetUp);
        }
        if let Some(known) = state.devices.get(&mac)
            && known.adapter == device.adapter
            && known.endpoint == device.endpoint
            && !self.adapters[device.adapter].adapter.capabilities().push
        {
            device.values = Arc::clone(&known.values);
        }
        let setups = proxy_setups(proxies);
        drop(state);
        let proxy = self.start_new_proxy(mac, name, &device, setups)?;
        let result = proxy.summary(mac, &device);
        let mut state = self.state.blocking_lock();
        state.proxies.as_mut().unwrap().insert(mac, proxy);
        state.remember_device(mac, device);
        self.start_push_session(&mut state, mac, contacted);
        Ok(result)
    }

    fn start_new_proxy(
        self: &Arc<Self>,
        mac: MacAddress,
        name: Option<String>,
        device: &KnownDevice,
        mut setups: ProxySetups,
    ) -> Result<ConfiguredProxy, ProxyError> {
        if device.status == DeviceStatus::NotControllable {
            return Err(ProxyError::NotControllable(device.model.clone()));
        }
        let profile = device
            .profile
            .as_deref()
            .ok_or_else(|| ProxyError::NoDeviceProfile(device.model.clone()))?;
        let model = device.model.clone();
        let name = name.unwrap_or_else(|| format!("{model} {}", mac.suffix()));
        validate_proxy_name(&name).map_err(ProxyError::InvalidName)?;
        let (spec, bindings) = proxy_spec(
            mac,
            &name,
            &self.proxy_config,
            &model,
            device.device_revision.as_deref(),
            profile,
        );
        let source = ProxyPropertySource::new(self, mac, device);
        let presentation = start_proxy(spec, &bindings, &source, &self.proxy_config, &setups)?;
        let setup = ProxySetup {
            adapter: self.adapters[device.adapter].adapter.id().to_owned(),
            model,
            device_profile: profile.id.to_owned(),
            device_revision: device.device_revision.clone(),
            settings: device.settings.clone(),
            last_known_endpoint: device.endpoint.clone(),
            name,
            port: presentation.runtime.local_addr().port(),
        };
        setups.insert(mac, setup.clone());
        let proxy = ConfiguredProxy {
            setup,
            runtime: Ok(presentation),
            poll: PollSchedule::new(mac, &self.proxy_config),
            stop_push: None,
        };
        if let Err(error) = (self.save_proxy_setups)(&setups) {
            proxy.stop(mac);
            return Err(ProxyError::Config(error));
        }
        if let Ok(presentation) = &proxy.runtime {
            source.attach_runtime(&presentation.runtime);
        }
        Ok(proxy)
    }

    /// Lists Proxy Devices and the last observed reachability of their Native Devices.
    /// Call on a blocking thread.
    pub fn list_proxies(&self) -> Vec<ProxyDevice> {
        let state = self.state.blocking_lock();
        let Some(proxies) = state.proxies.as_ref() else {
            return Vec::new();
        };
        proxies
            .iter()
            .map(|(&mac, proxy)| proxy.summary(mac, &state.devices[&mac]))
            .collect()
    }

    pub(super) async fn presented_proxy(
        &self,
        mac: MacAddress,
    ) -> Result<(ProxyDevice, Arc<[MappedObject]>, Arc<ProxyPropertySource>), ProxyError> {
        let state = self.state.lock().await;
        let proxy = state
            .proxies
            .as_ref()
            .ok_or(ProxyError::ShuttingDown)?
            .get(&mac)
            .ok_or(ProxyError::NotSetUp)?;
        let presentation = proxy
            .runtime
            .as_ref()
            .map_err(|detail| ProxyError::NotPresented(detail.clone()))?;
        let device = &state.devices[&mac];
        Ok((
            proxy.summary(mac, device),
            Arc::clone(&presentation.objects),
            Arc::clone(&presentation.source),
        ))
    }

    /// Stops a Proxy Device and withdraws its advertisement. Call on a blocking thread.
    pub fn remove_proxy(&self, mac: MacAddress) -> Result<ProxyDevice, ProxyError> {
        let _updates = self.proxy_updates.lock().unwrap();
        let state = self.state.blocking_lock();
        if state.static_ipv4_in_progress(mac) {
            return Err(ProxyError::StaticIpv4InProgress);
        }
        let mut setups = proxy_setups(state.proxies.as_ref().ok_or(ProxyError::ShuttingDown)?);
        setups.remove(&mac).ok_or(ProxyError::NotSetUp)?;
        drop(state);
        (self.save_proxy_setups)(&setups).map_err(ProxyError::Config)?;
        let mut state = self.state.blocking_lock();
        let proxy = state.proxies.as_mut().unwrap().remove(&mac).unwrap();
        let device = state.devices.get_mut(&mac).unwrap();
        let result = proxy.summary(mac, device);
        if device.session.take().is_some() {
            device.mark_unreachable();
        }
        drop(state);
        proxy.stop(mac);
        Ok(result)
    }

    /// Stops all Proxy Devices and withdraws their advertisements. Call on a blocking thread.
    pub fn shutdown(&self) {
        let _updates = self.proxy_updates.lock().unwrap();
        let mut state = self.state.blocking_lock();
        let proxies = state.proxies.take().unwrap_or_default();
        for mac in proxies.keys() {
            state.devices.get_mut(mac).unwrap().session = None;
        }
        drop(state);
        for (mac, proxy) in proxies {
            proxy.stop(mac);
        }
    }
}

pub(super) fn validate_proxy_name(name: &str) -> Result<(), &'static str> {
    if name.len() > MAX_IDENTITY_BYTES {
        return Err("Proxy Device name must be at most 64 UTF-8 bytes");
    }
    Ok(())
}

fn start_stored_proxy(
    mac: MacAddress,
    setup: &ProxySetup,
    config: &ProxyConfig,
    profile: &DeviceProfile,
    source: &Arc<ProxyPropertySource>,
) -> Result<Presentation, (ProxyError, String)> {
    let (spec, bindings) = proxy_spec(
        mac,
        &setup.name,
        config,
        &setup.model,
        setup.device_revision.as_deref(),
        profile,
    );
    let port = setup.port;
    let presentation =
        start_presentation(&spec, port, &bindings, source, config).map_err(|error| {
            let (error, detail) = if port_is_occupied(&error) {
                (
                    ProxyError::StoredPortOccupied(port),
                    format!("port {port} is already in use"),
                )
            } else {
                let detail = format!("could not start on port {port}: {error}");
                (ProxyError::Runtime(error), detail)
            };
            eprintln!("Proxy Device for {mac} was not presented: {detail}");
            (error, detail)
        })?;
    source.attach_runtime(&presentation.runtime);
    Ok(presentation)
}

fn proxy_setups(proxies: &BTreeMap<MacAddress, ConfiguredProxy>) -> ProxySetups {
    proxies
        .iter()
        .map(|(&mac, proxy)| (mac, proxy.setup.clone()))
        .collect()
}

impl GatewayState {
    pub(super) fn property_publisher(
        &self,
        mac: MacAddress,
        address: &ObjectAddress,
    ) -> Option<(ONo, PropertyClass, Arc<ProxyPropertySource>)> {
        let presentation = self.proxies.as_ref()?.get(&mac)?.runtime.as_ref().ok()?;
        let &(ono, class) = presentation.publishers.get(address)?;
        Some((ono, class, Arc::clone(&presentation.source)))
    }
}

impl Gateway {
    // The caller holds proxy_updates so the configuration snapshot stays current
    // while the save runs without the state lock.
    pub(super) fn remember_proxy_endpoints<'a>(
        &self,
        endpoints: impl Iterator<Item = (MacAddress, usize, &'a Endpoint)>,
    ) -> io::Result<()> {
        let state = self.state.blocking_lock();
        let Some(proxies) = state.proxies.as_ref() else {
            return Ok(());
        };
        let changed: Vec<_> = endpoints
            .filter(|(mac, adapter, endpoint)| {
                proxies.get(mac).is_some_and(|proxy| {
                    state.devices[mac].adapter == *adapter
                        && &proxy.setup.last_known_endpoint != *endpoint
                })
            })
            .collect();
        if changed.is_empty() {
            return Ok(());
        }

        let mut setups = proxy_setups(proxies);
        for (mac, _, endpoint) in &changed {
            setups.get_mut(mac).unwrap().last_known_endpoint = (*endpoint).clone();
        }
        drop(state);
        (self.save_proxy_setups)(&setups)?;
        let mut state = self.state.blocking_lock();
        let proxies = state.proxies.as_mut().unwrap();
        for (mac, _, endpoint) in changed {
            proxies.get_mut(&mac).unwrap().setup.last_known_endpoint = endpoint.clone();
        }
        Ok(())
    }
}

fn proxy_spec(
    mac: MacAddress,
    name: &str,
    config: &ProxyConfig,
    model: &str,
    revision: Option<&str>,
    profile: &DeviceProfile,
) -> (DeviceSpec, PropertyBindings) {
    let mut bindings = BTreeMap::new();
    let objects = profile
        .objects()
        .iter()
        .map(|object| object_spec(object, &mut bindings))
        .collect();
    let spec = DeviceSpec {
        identity: DeviceIdentity {
            name: name.into(),
            manufacturer: profile.manufacturer.clone(),
            model: model.into(),
            version: revision.unwrap_or_default().into(),
            serial_number: mac.to_string(),
            message: config.name.clone(),
        },
        network: NetworkConfig {
            advertise_mdns: config.advertise_mdns,
            mdns_name: name.into(),
            mdns_txt_records: vec![("proxy".into(), config.name.clone())],
            ..NetworkConfig::default()
        },
        buffers: Default::default(),
        objects,
    };
    (spec, bindings)
}

fn object_spec(object: &ProfileObject, bindings: &mut PropertyBindings) -> ObjectSpec {
    let class = match &object.kind {
        ProfileObjectKind::Block(children) => ObjectClass::Block(BlockSpec {
            objects: children
                .iter()
                .map(|child| object_spec(child, bindings))
                .collect(),
        }),
        ProfileObjectKind::Property(property) => {
            bindings.insert(ONo(object.ono), property.clone());
            match property.class {
                PropertyClass::Delay { .. }
                | PropertyClass::Frequency { .. }
                | PropertyClass::FloatActuator { .. }
                | PropertyClass::FloatSensor { .. } => {
                    let (min, max) = property.class.scalar_range().unwrap();
                    let spec = Float32ValueSpec {
                        initial: 0.0_f32.clamp(min, max),
                        min,
                        max,
                    };
                    match property.class {
                        PropertyClass::Delay { .. } => ObjectClass::Delay(spec),
                        PropertyClass::Frequency { .. } => ObjectClass::FrequencyActuator(spec),
                        PropertyClass::FloatActuator { .. } => ObjectClass::Float32Actuator(spec),
                        _ => ObjectClass::Float32Sensor(spec),
                    }
                }
                PropertyClass::BooleanSensor => ObjectClass::BooleanSensor(false),
                PropertyClass::StringSensor
                | PropertyClass::JsonSensor
                | PropertyClass::JsonActuator
                | PropertyClass::JsonAction => {
                    let text = matches!(property.class, PropertyClass::StringSensor);
                    let spec = StringValueSpec {
                        initial: if text { "" } else { "null" }.into(),
                        max_len: crate::device_profile::MAX_PROPERTY_TEXT,
                    };
                    match property.class {
                        PropertyClass::StringSensor => ObjectClass::StringSensor(spec),
                        PropertyClass::JsonSensor => ObjectClass::JsonSensor(spec),
                        _ => ObjectClass::JsonActuator(spec),
                    }
                }
                PropertyClass::Gain {
                    initial_db,
                    min_db,
                    max_db,
                } => ObjectClass::Gain(GainSpec {
                    initial_gain: initial_db,
                    gain_min: min_db,
                    gain_max: max_db,
                }),
                PropertyClass::Mute { initially_muted } => ObjectClass::Mute(if initially_muted {
                    MuteState::Muted
                } else {
                    MuteState::Unmuted
                }),
                PropertyClass::PanBalance {
                    initial_position,
                    min_position,
                    max_position,
                    midpoint_gain,
                } => ObjectClass::PanBalance(PanBalanceSpec {
                    initial_position,
                    position_min: min_position,
                    position_max: max_position,
                    midpoint_gain,
                }),
                PropertyClass::Switch {
                    positions,
                    initial_position,
                } => ObjectClass::Switch(SwitchSpec {
                    positions: positions.iter().map(|name| (*name).to_owned()).collect(),
                    initial_position,
                    position_enabled: vec![true; positions.len()],
                }),
            }
        }
    };
    ObjectSpec {
        ono: object.ono,
        role: object.role.clone(),
        class,
    }
}

fn start_presentation(
    spec: &DeviceSpec,
    port: u16,
    bindings: &PropertyBindings,
    source: &Arc<ProxyPropertySource>,
    config: &ProxyConfig,
) -> Result<Presentation, RuntimeError> {
    let _reservation = (port != 0)
        .then(|| PortReservation::acquire(port))
        .transpose()
        .map_err(|error| RuntimeError::Server(ServerError::Bind(error)))?;
    let name = &spec.identity.name;
    if config.log_startup {
        eprintln!("Building Proxy Device {name:?} on port {port}");
    }
    let objects = describe(spec, bindings)?.into();
    let publishers = bindings
        .iter()
        .map(|(&ono, property)| (property.address.clone(), (ono, property.class)))
        .collect();
    let backings = bindings
        .iter()
        .map(|(&ono, property)| (ono, source.backing(property.clone())))
        .collect();
    let capacity = config
        .runtime_options
        .pending_command_capacity
        .max(bindings.len().saturating_mul(2))
        .min(MAX_PROXY_PENDING_COMMAND_CAPACITY);
    let options = config
        .runtime_options
        .with_pending_command_capacity(capacity);
    let mut spec = spec.clone();
    spec.network.port = port;
    let runtime = DeviceRuntime::start_with_backings_and_options(spec, backings, options)?;
    if config.log_startup {
        eprintln!(
            "Started Proxy Device {name:?} on port {} with {} pending command slots",
            runtime.local_addr().port(),
            options.pending_command_capacity
        );
    }
    Ok(Presentation {
        runtime,
        objects,
        publishers,
        source: Arc::clone(source),
    })
}

fn start_proxy(
    spec: DeviceSpec,
    bindings: &PropertyBindings,
    source: &Arc<ProxyPropertySource>,
    config: &ProxyConfig,
    setups: &ProxySetups,
) -> Result<Presentation, ProxyError> {
    let ports = &config.ports;
    // An OS-assigned port can coincide with a saved port for a Proxy Device that
    // could not start. Retry that allocation rather than reuse the reservation.
    let extra_attempts = if *ports.start() == 0 { setups.len() } else { 0 };
    for port in ports.clone().chain(std::iter::repeat_n(0, extra_attempts)) {
        if setups.values().any(|setup| setup.port == port) {
            continue;
        }
        match start_presentation(&spec, port, bindings, source, config) {
            Ok(presentation) => {
                let port = presentation.runtime.local_addr().port();
                if setups.values().any(|setup| setup.port == port) {
                    continue;
                }
                return Ok(presentation);
            }
            Err(error) if port_is_occupied(&error) => {}
            Err(error) => return Err(ProxyError::Runtime(error)),
        }
    }
    Err(ProxyError::NoAvailablePort {
        first: *ports.start(),
        last: *ports.end(),
    })
}

// The pinned stack builds the backed tree before binding its TCP listener.
// Claim each candidate during that build so concurrent Gateway instances
// try different ports. Only the stack owns the actual listening socket.
struct PortReservation {
    #[cfg(target_os = "linux")]
    _socket: std::os::unix::net::UnixDatagram,
}

impl PortReservation {
    fn acquire(port: u16) -> io::Result<Self> {
        #[cfg(target_os = "linux")]
        let socket = {
            use std::os::{
                linux::net::SocketAddrExt,
                unix::net::{SocketAddr, UnixDatagram},
            };

            // Abstract addresses are scoped to the network namespace. The
            // claim disappears when its socket closes, even after a crash.
            let name = format!("ocagwd.proxy-port.{port}");
            UnixDatagram::bind_addr(&SocketAddr::from_abstract_name(name.as_bytes())?)?
        };
        // Skip ports held by already-running listeners too. A non-cooperating
        // process can still take the port before the stack binds it.
        drop(TcpListener::bind((Ipv4Addr::UNSPECIFIED, port))?);
        Ok(Self {
            #[cfg(target_os = "linux")]
            _socket: socket,
        })
    }
}

fn port_is_occupied(error: &RuntimeError) -> bool {
    matches!(error, RuntimeError::Server(ServerError::Bind(error)) if error.kind() == io::ErrorKind::AddrInUse)
}
