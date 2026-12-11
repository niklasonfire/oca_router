mod device_profile;
mod endpoint_setup;
mod mac_address;
mod native_devices;
mod neighbour_table;
mod polling;
mod property_backing;
mod proxy_devices;
mod proxy_values;
mod push;
mod transaction_queue;

use std::{
    collections::BTreeMap,
    fmt,
    future::Future,
    io,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    path::PathBuf,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex as AsyncMutex, RwLock};

pub use device_profile::{
    DeviceProfile, DeviceProfileError, MAX_PROPERTY_TEXT, ObjectAddress, ProfileObject,
    ProfileObjectKind, ProfileProperty, PropertyClass,
};
pub use endpoint_setup::EndpointSetupError;
pub use mac_address::MacAddress;
use native_devices::{CompletedScan, PendingRead, RediscoveryBackoff, StaticIpv4Move};
pub use native_io::{Endpoint, EndpointResolver};
use proxy_devices::ConfiguredProxy;
pub use proxy_devices::{ProxyConfig, ProxyDevice, ProxyError, ProxySetup};
use proxy_values::ValueCache;
pub use proxy_values::{PropertySetting, PropertyValue, ProxyObject, ProxyTree};
use push::SessionBinding;
pub use push::{
    ContactedPushSession, NativeEvent, NativeEvents, NativeSample, NativeSession, PushSession,
};
use transaction_queue::TransactionQueue;

/// JSON configuration interpreted and validated by an Adapter.
pub type AdapterSettings = BTreeMap<String, serde_json::Value>;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceStatus {
    Controllable,
    NotControllable,
    NoDeviceProfile,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct NativeDevice {
    pub model: String,
    pub mac: MacAddress,
    /// Adapter-rendered address for Scan output.
    pub address: String,
    pub status: DeviceStatus,
}

pub struct DiscoveredDevice {
    pub device: NativeDevice,
    pub endpoint: Endpoint,
    pub profile: Option<Arc<DeviceProfile>>,
    /// Optional Adapter-rendered text for OcaDeviceManager.DeviceRevisionID.
    pub revision: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AdapterCapabilities {
    pub discovery: bool,
    pub identity: bool,
    pub push: bool,
    pub poll: bool,
    pub confirmation: WriteConfirmation,
}

pub struct ReportedIdentity {
    pub mac: MacAddress,
    pub model: String,
    /// Optional Adapter-rendered text for OcaDeviceManager.DeviceRevisionID.
    pub revision: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WriteConfirmation {
    ReadBack,
    Ack,
}

/// A coherent sample, with explicit absence for known but unavailable properties.
pub type PropertySample = BTreeMap<ObjectAddress, Option<PropertyValue>>;

pub struct ConfirmedWrite {
    pub value: PropertyValue,
    pub updates: PropertySample,
    pub refresh: Vec<ObjectAddress>,
}

impl From<PropertyValue> for ConfirmedWrite {
    fn from(value: PropertyValue) -> Self {
        Self {
            value,
            updates: PropertySample::new(),
            refresh: Vec::new(),
        }
    }
}

pub struct StaticIpv4Setting {
    pub address: Ipv4Addr,
    pub netmask: Ipv4Addr,
}

/// A stateless operation can return `NotConnected` when the Endpoint cannot be
/// used for the requested MAC. The Gateway then invalidates its cached samples.
#[async_trait]
pub trait Adapter: Send + Sync {
    fn id(&self) -> &'static str;
    fn capabilities(&self) -> AdapterCapabilities;
    fn device_profile(&self, id: &str) -> Option<Arc<DeviceProfile>>;
    fn device_profile_ids(&self) -> &[&str];
    /// Select the presentation for an explicit profile and validated device settings.
    fn configured_profile(
        &self,
        id: &str,
        _settings: &AdapterSettings,
    ) -> Option<Arc<DeviceProfile>> {
        self.device_profile(id)
    }
    fn profile_for_model(&self, model: &str) -> Result<Arc<DeviceProfile>, DeviceStatus> {
        self.device_profile(model)
            .ok_or(DeviceStatus::NoDeviceProfile)
    }
    /// Validate and fill in defaults for per-device settings, using the supplied
    /// Device Profile id when setup or restore has one.
    fn validate_settings(
        &self,
        _profile_id: Option<&str>,
        settings: AdapterSettings,
    ) -> Result<AdapterSettings, String> {
        match settings.keys().next() {
            Some(key) => Err(format!("unknown Adapter setting {key:?}")),
            None => Ok(settings),
        }
    }
    /// Start a persistent Interaction for a configured Native Device.
    fn open_push_session(
        &self,
        _resolver: EndpointResolver,
        _profile: &DeviceProfile,
        _settings: &AdapterSettings,
    ) -> Option<PushSession> {
        None
    }
    /// Contact an identity-less Native Device for neighbour-table setup and
    /// return the live Interaction so setup can adopt the same connection.
    async fn contact_push_session(
        &self,
        _endpoint: &Endpoint,
        _profile: &DeviceProfile,
        _settings: &AdapterSettings,
    ) -> io::Result<ContactedPushSession> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Adapter cannot contact a push session",
        ))
    }
    fn default_port(&self) -> Option<u16> {
        None
    }
    fn parse_endpoint(&self, input: &str) -> Result<Endpoint, &'static str> {
        Endpoint::parse_host_port(input, self.default_port())
    }
    /// Ask an Endpoint for the Native Device's identity without a prior Scan.
    async fn identify(&self, _endpoint: &Endpoint) -> io::Result<ReportedIdentity> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Adapter cannot report identity",
        ))
    }
    /// Contact an Endpoint without relying on protocol identity or writing any settings.
    async fn contact(&self, _endpoint: &Endpoint, _profile: &DeviceProfile) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Adapter has no contact operation without identity",
        ))
    }
    /// Return the addresses from this Device Profile to poll, in request order.
    fn poll_set(&self, profile: &DeviceProfile) -> Vec<ObjectAddress>;
    async fn scan(&self) -> io::Result<Vec<DiscoveredDevice>>;
    /// Gate shared with a unicast Scan probe to the same Endpoint, when applicable.
    /// The Gateway waits for it before starting the native exchange deadline.
    fn scan_probe_gate(&self, _endpoint: &Endpoint) -> Option<Arc<AsyncMutex<()>>> {
        None
    }
    /// Whether a successful Scan can treat a missing reply from this Endpoint
    /// as a reachability change. Adapters scanning a bounded scope override this.
    fn scan_covers_endpoint(&self, _endpoint: &Endpoint) -> bool {
        true
    }
    /// A successful Scan has probed every covered Endpoint and can invalidate
    /// setup candidates it no longer verifies.
    fn scan_verifies_candidates(&self) -> bool {
        false
    }
    async fn probe(&self, endpoint: &Endpoint, mac: MacAddress) -> io::Result<()>;
    async fn read_property(
        &self,
        endpoint: &Endpoint,
        mac: MacAddress,
        address: &ObjectAddress,
    ) -> io::Result<PropertyValue>;
    /// Properties sampled by the same native request share one queue entry.
    fn read_key(&self, address: &ObjectAddress) -> ObjectAddress {
        address.clone()
    }

    async fn read_sample(
        &self,
        endpoint: &Endpoint,
        mac: MacAddress,
        key: &ObjectAddress,
    ) -> io::Result<PropertySample> {
        let value = self.read_property(endpoint, mac, key).await?;
        Ok(BTreeMap::from([(key.clone(), Some(value))]))
    }

    /// Validate domain arguments before queueing. Static address changes use the
    /// gateway's shared relocation and persistence workflow.
    fn prepare_property_write(
        &self,
        _address: &ObjectAddress,
        _value: &PropertyValue<f64>,
    ) -> io::Result<Option<StaticIpv4Setting>> {
        Ok(None)
    }

    async fn confirm_write(
        &self,
        endpoint: &Endpoint,
        mac: MacAddress,
        address: &ObjectAddress,
        value: PropertyValue<f64>,
    ) -> io::Result<ConfirmedWrite> {
        self.confirm_property_write(endpoint, mac, address, value)
            .await
            .map(Into::into)
    }

    /// Apply a validated setting and return the value confirmed by the Native Device.
    async fn confirm_property_write(
        &self,
        endpoint: &Endpoint,
        mac: MacAddress,
        address: &ObjectAddress,
        value: PropertyValue<f64>,
    ) -> io::Result<PropertyValue>;
    fn write_confirmation_timeout(&self) -> Duration;
    /// Configure an explicit static IPv4 endpoint and verify the same device there.
    async fn set_static_ipv4(
        &self,
        _endpoint: &Endpoint,
        _mac: MacAddress,
        _target: SocketAddrV4,
        _netmask: Ipv4Addr,
    ) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Adapter does not support static IPv4 configuration",
        ))
    }
    fn native_command_requires_identity(&self, request: &str) -> bool;
    async fn send_native(
        &self,
        endpoint: &Endpoint,
        mac: MacAddress,
        request: &str,
    ) -> io::Result<String>;
}

#[derive(Clone, Debug)]
pub enum NativeCommandError {
    UnknownMac,
    RediscoveryBackoff,
    Transport(Arc<io::Error>),
}

impl fmt::Display for NativeCommandError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownMac => out.write_str("unknown MAC"),
            Self::RediscoveryBackoff => out.write_str("address rediscovery is backed off"),
            Self::Transport(error) => error.fmt(out),
        }
    }
}

impl From<io::Error> for NativeCommandError {
    fn from(error: io::Error) -> Self {
        Self::Transport(error.into())
    }
}

pub type ProxySetups = BTreeMap<MacAddress, ProxySetup>;

type SaveProxySetups = dyn Fn(&ProxySetups) -> io::Result<()> + Send + Sync;

pub struct Gateway {
    adapters: Vec<RegisteredAdapter>,
    proxy_config: ProxyConfig,
    save_proxy_setups: Box<SaveProxySetups>,
    state: AsyncMutex<GatewayState>,
    // Order config updates and port allocation without holding state across I/O.
    proxy_updates: Mutex<()>,
    neighbour_table: PathBuf,
    log_native_queue: bool,
}

struct RegisteredAdapter {
    adapter: Box<dyn Adapter>,
    // Scan takes this before wire access and keeps it through publication.
    // It also admits one Endpoint contact at a time to the exclusive gate.
    scan: AsyncMutex<Option<CompletedScan>>,
    wire: RwLock<()>,
}

impl RegisteredAdapter {
    async fn exchange<T>(&self, exchange: impl Future<Output = T>) -> T {
        let _wire = self.wire.read().await;
        exchange.await
    }

    async fn exchange_at<T>(&self, endpoint: &Endpoint, exchange: impl Future<Output = T>) -> T {
        self.exchange(async {
            let _probe = match self.adapter.scan_probe_gate(endpoint) {
                Some(gate) => Some(gate.lock_owned().await),
                None => None,
            };
            exchange.await
        })
        .await
    }
}

#[derive(Default)]
struct GatewayState {
    devices: BTreeMap<MacAddress, KnownDevice>,
    // Scan and Endpoint setup must share a queue even before a KnownDevice exists.
    pending_transactions: BTreeMap<MacAddress, Weak<TransactionQueue>>,
    endpoint_gates: BTreeMap<SocketAddr, Weak<AsyncMutex<()>>>,
    static_ipv4_moves: BTreeMap<MacAddress, Weak<StaticIpv4Move>>,
    pending_reads: BTreeMap<MacAddress, BTreeMap<ObjectAddress, PendingRead>>,
    // Taking the map closes admission to any add tasks that are still queued.
    proxies: Option<BTreeMap<MacAddress, ConfiguredProxy>>,
}

impl GatewayState {
    // Endpoint setup and address changes hold this gate through publication.
    fn endpoint_gate(&mut self, endpoint: SocketAddr) -> Arc<AsyncMutex<()>> {
        if let Some(gate) = self.endpoint_gates.get(&endpoint).and_then(Weak::upgrade) {
            return gate;
        }
        self.endpoint_gates
            .retain(|_, gate| gate.strong_count() != 0);
        let gate = Arc::default();
        self.endpoint_gates.insert(endpoint, Arc::downgrade(&gate));
        gate
    }

    fn transaction_queue(&mut self, mac: MacAddress) -> Arc<TransactionQueue> {
        if let Some(device) = self.devices.get(&mac) {
            return Arc::clone(&device.transactions);
        }
        if let Some(queue) = self.pending_transactions.get(&mac).and_then(Weak::upgrade) {
            return queue;
        }
        self.pending_transactions
            .retain(|_, queue| queue.strong_count() != 0);
        let queue = Arc::default();
        self.pending_transactions
            .insert(mac, Arc::downgrade(&queue));
        queue
    }

    fn remember_device(&mut self, mac: MacAddress, device: KnownDevice) {
        self.pending_transactions.remove(&mac);
        self.devices.insert(mac, device);
    }
}

#[derive(Clone)]
struct KnownDevice {
    model: String,
    device_revision: Option<String>,
    status: DeviceStatus,
    profile: Option<Arc<DeviceProfile>>,
    reachable: bool,
    // A definitive Scan can revoke setup admission independently of liveness.
    eligible_for_mac_setup: bool,
    adapter: usize,
    endpoint: Endpoint,
    last_static_ipv4_change: Option<std::time::Instant>,
    settings: AdapterSettings,
    session: Option<SessionBinding>,
    rediscovery_backoff: Option<RediscoveryBackoff>,
    transactions: Arc<TransactionQueue>,
    values: Arc<ValueCache>,
}

fn usable_device_revision(revision: Option<String>) -> Option<String> {
    revision.filter(|value| value.len() <= oca_device::oca_classes::storage::DEFAULT_TEXT_CAPACITY)
}

impl Gateway {
    pub fn new(
        adapters: Vec<Box<dyn Adapter>>,
        proxy_config: ProxyConfig,
        save_proxy_setups: impl Fn(&ProxySetups) -> io::Result<()> + Send + Sync + 'static,
    ) -> Self {
        Self {
            adapters: adapters
                .into_iter()
                .map(|adapter| RegisteredAdapter {
                    adapter,
                    scan: AsyncMutex::default(),
                    wire: RwLock::default(),
                })
                .collect(),
            proxy_config,
            save_proxy_setups: Box::new(save_proxy_setups),
            state: AsyncMutex::new(GatewayState {
                proxies: Some(BTreeMap::new()),
                ..GatewayState::default()
            }),
            proxy_updates: Mutex::default(),
            neighbour_table: PathBuf::from("/proc/net/arp"),
            log_native_queue: false,
        }
    }

    pub fn with_native_queue_logging(mut self, enabled: bool) -> Self {
        self.log_native_queue = enabled;
        self
    }

    pub fn with_neighbour_table(mut self, path: PathBuf) -> Self {
        self.neighbour_table = path;
        self
    }
}
