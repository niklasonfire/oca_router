mod profiles;
mod reply_port;
pub mod simulator;

use std::{
    collections::HashMap,
    fmt, io,
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4},
    sync::Arc,
    time::Duration,
};

use async_trait::async_trait;
use gateway_core::{
    Adapter, AdapterCapabilities, DeviceProfile, DeviceStatus, DiscoveredDevice, Endpoint,
    MacAddress, NativeDevice, ObjectAddress, PropertyValue, ReportedIdentity, WriteConfirmation,
};
use native_io::{Codec, Interaction, RequestReply, TextLineCodec, UdpTransport};
use tokio::{
    sync::{RwLock, mpsc},
    task::JoinSet,
    time::sleep,
};

use reply_port::{Datagram, FixedPortExchange, FixedReplyPorts};

pub const DISCOVERY_PORT: u16 = 3000;
const SCAN_WINDOW: Duration = Duration::from_millis(500);
pub const DEFAULT_REPLY_TIMEOUT_MS: u32 = 200;
const GET_DEVICE_INFO: &str = "*GETDEVINFO";
const DEVICE_INFO_PREFIX: &str = "*DEVINFO_";
const LINUS_CHANNELS: u8 = 4;
const MIN_GAIN_TENTHS: i16 = -990;
const MAX_GAIN_TENTHS: i16 = 150;

pub struct CodaLegacy {
    targets: Vec<SocketAddrV4>,
    reply_timeout: Duration,
    test_without_identity: bool,
    reply_port: FixedReplyPorts,
    identity_wire: RwLock<()>,
}

impl CodaLegacy {
    pub fn new(mut targets: Vec<SocketAddrV4>) -> Self {
        if targets.is_empty() {
            targets.push(SocketAddrV4::new(Ipv4Addr::BROADCAST, DISCOVERY_PORT));
        }
        Self {
            targets,
            reply_timeout: Duration::from_millis(u64::from(DEFAULT_REPLY_TIMEOUT_MS)),
            test_without_identity: false,
            reply_port: FixedReplyPorts::default(),
            identity_wire: RwLock::default(),
        }
    }

    /// Test fixture for Endpoint setup against the CODA Legacy Native Simulator.
    #[doc(hidden)]
    pub fn without_identity_for_testing(timeout: Duration) -> Self {
        Self {
            targets: Vec::new(),
            reply_timeout: timeout,
            test_without_identity: true,
            reply_port: FixedReplyPorts::default(),
            identity_wire: RwLock::default(),
        }
    }

    pub fn with_reply_timeout(mut self, timeout: Duration) -> Self {
        self.reply_timeout = timeout;
        self
    }

    async fn transaction(&self, endpoint: &Endpoint) -> io::Result<LegacyInteraction> {
        let transport = UdpTransport::connect_to(endpoint).await?;
        let peer = transport.peer_addr()?;
        match transport.local_addr()? {
            SocketAddr::V4(local)
                if peer.port() == DISCOVERY_PORT && IpAddr::V4(*local.ip()) != peer.ip() =>
            {
                let replies = self.reply_port.on(*local.ip()).await?;
                Ok(LegacyInteraction::Fixed(replies.transaction(peer).await))
            }
            // A same-host simulator already owns the standard port on this IP.
            _ => Ok(LegacyInteraction::Ephemeral(RequestReply::new(
                transport,
                TextLineCodec,
                UdpTransport::MAX_IPV4_PAYLOAD,
            ))),
        }
    }

    async fn read_property_value(
        &self,
        endpoint: &Endpoint,
        property: LinusProperty,
    ) -> io::Result<NativeValue> {
        let mut interaction = self.transaction(endpoint).await?;
        read_native_property(&mut interaction, property, self.reply_timeout).await
    }
}

enum LegacyInteraction {
    Ephemeral(RequestReply<UdpTransport, TextLineCodec>),
    Fixed(FixedPortExchange),
}

impl Interaction for LegacyInteraction {
    type Message = String;

    async fn send(&self, message: &String) -> io::Result<()> {
        match self {
            Self::Ephemeral(exchange) => exchange.send(message).await,
            Self::Fixed(exchange) => exchange.send(message).await,
        }
    }

    async fn request<T: Send>(
        &mut self,
        message: &String,
        reply_timeout: Duration,
        accept: impl Fn(String) -> Option<io::Result<T>> + Send,
    ) -> io::Result<T> {
        match self {
            Self::Ephemeral(exchange) => exchange.request(message, reply_timeout, accept).await,
            Self::Fixed(exchange) => exchange.request(message, reply_timeout, accept).await,
        }
    }
}

#[async_trait]
impl Adapter for CodaLegacy {
    fn id(&self) -> &'static str {
        if self.test_without_identity {
            "coda-legacy-noid"
        } else {
            "coda-legacy"
        }
    }

    fn capabilities(&self) -> AdapterCapabilities {
        AdapterCapabilities {
            discovery: !self.test_without_identity,
            identity: !self.test_without_identity,
            push: false,
            poll: true,
            confirmation: WriteConfirmation::ReadBack,
        }
    }

    fn device_profile(&self, id: &str) -> Option<Arc<DeviceProfile>> {
        profiles::lookup(id, self.test_without_identity).ok()
    }

    fn device_profile_ids(&self) -> &[&str] {
        &profiles::CONTROLLABLE_LINUS_MODELS
    }

    fn profile_for_model(&self, model: &str) -> Result<Arc<DeviceProfile>, DeviceStatus> {
        profiles::lookup(model, self.test_without_identity)
    }

    fn default_port(&self) -> Option<u16> {
        Some(DISCOVERY_PORT)
    }

    async fn identify(&self, endpoint: &Endpoint) -> io::Result<ReportedIdentity> {
        if self.test_without_identity {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Adapter cannot report identity",
            ));
        }
        let _identity = self.identity_wire.read().await;
        self.transaction(endpoint)
            .await?
            .request(&GET_DEVICE_INFO.to_owned(), self.reply_timeout, |reply| {
                let (model, mac) = parse_device_info(&reply)?;
                Some(Ok(ReportedIdentity {
                    mac,
                    model: model.to_owned(),
                    revision: None,
                }))
            })
            .await
    }

    async fn contact(&self, endpoint: &Endpoint, _profile: &DeviceProfile) -> io::Result<()> {
        self.read_property_value(endpoint, LinusProperty::Gain(1))
            .await
            .map(|_| ())
    }

    fn poll_set(&self, profile: &DeviceProfile) -> Vec<ObjectAddress> {
        profile.addresses()
    }

    async fn scan(&self) -> io::Result<Vec<DiscoveredDevice>> {
        // A discovery reply and a reply to a direct identity query have the same shape.
        let fixed_port = self
            .targets
            .iter()
            .any(|target| target.port() == DISCOVERY_PORT);
        let _identity = if fixed_port {
            Some(self.identity_wire.write().await)
        } else {
            None
        };
        let (sender, mut replies) = mpsc::channel(256);
        let mut readers = JoinSet::new();
        let mut routes = HashMap::new();
        let mut codec = TextLineCodec;
        let request = codec.parse_native_command(GET_DEVICE_INFO)?;
        let request = codec.encode(&request)?;
        for target in &self.targets {
            let (local, broadcast) = if target.port() == DISCOVERY_PORT {
                discovery_route(*target).await?
            } else {
                (Ipv4Addr::UNSPECIFIED, false)
            };
            let (socket, _fixed_receiver) = match routes.entry(local) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    let socket = UdpTransport::bind(SocketAddrV4::new(local, 0)).await?;
                    socket.set_broadcast(true)?;
                    let socket = Arc::new(socket);
                    let fixed_receiver = if local.is_unspecified() {
                        None
                    } else {
                        Some(self.reply_port.on(local).await?.scan(sender.clone()))
                    };
                    readers.spawn(scan_replies(Arc::clone(&socket), sender.clone()));
                    entry.insert((socket, fixed_receiver))
                }
            };
            if broadcast && *target.ip() != Ipv4Addr::BROADCAST {
                // Some LINUS firmware only responds to the limited broadcast.
                // Use the interface selected by the configured subnet broadcast.
                socket
                    .send_to(
                        &request,
                        SocketAddrV4::new(Ipv4Addr::BROADCAST, DISCOVERY_PORT),
                    )
                    .await?;
            }
            socket.send_to(&request, *target).await?;
        }

        let deadline = sleep(SCAN_WINDOW);
        tokio::pin!(deadline);
        let mut devices = Vec::new();
        loop {
            let (bytes, source) = tokio::select! {
                biased;
                _ = &mut deadline => break,
                Some((bytes, source)) = replies.recv() => (bytes, source),
                Some(result) = readers.join_next() => {
                    result.map_err(io::Error::other)??;
                    continue;
                }
            };
            if let Some(reply) = codec.decode(&bytes)
                && let Some(device) = parse_discovery_reply(&reply, source)
            {
                devices.push(device);
            }
        }
        Ok(devices)
    }

    async fn probe(&self, endpoint: &Endpoint, mac: MacAddress) -> io::Result<()> {
        if self.test_without_identity {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Adapter cannot verify a MAC on the wire",
            ));
        }
        self.send_native(endpoint, mac, GET_DEVICE_INFO)
            .await
            .map(|_| ())
    }

    async fn read_property(
        &self,
        endpoint: &Endpoint,
        _mac: MacAddress,
        address: &ObjectAddress,
    ) -> io::Result<PropertyValue> {
        let property = LinusProperty::from_address(address)?;
        self.read_property_value(endpoint, property)
            .await?
            .property_value()
    }

    async fn confirm_property_write(
        &self,
        endpoint: &Endpoint,
        _: MacAddress,
        address: &ObjectAddress,
        setting: PropertyValue<f64>,
    ) -> io::Result<PropertyValue> {
        let property = LinusProperty::from_address(address)?;
        let expected = match setting {
            PropertyValue::Gain(db) => NativeValue::Gain((db * 10.0).round() as i16),
            PropertyValue::Mute(muted) => NativeValue::Mute(muted),
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "setting does not match CODA property",
                ));
            }
        };
        let request = match (property, expected) {
            (LinusProperty::Gain(channel), NativeValue::Gain(gain)) => {
                format!("*SET_GAIN={channel},0,{gain}")
            }
            (LinusProperty::Mute(channel), NativeValue::Mute(muted)) => {
                format!("*SET_MUTE={channel},{}", u8::from(muted))
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "setting does not match CODA property",
                ));
            }
        };
        let mut interaction = self.transaction(endpoint).await?;
        interaction.send(&request).await?;
        let actual = read_native_property(&mut interaction, property, self.reply_timeout)
            .await
            .map_err(|error| {
                if error.kind() == io::ErrorKind::TimedOut {
                    io::Error::new(io::ErrorKind::TimedOut, "write read-back timed out")
                } else {
                    error
                }
            })?;
        if actual != expected {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("write mismatch (expected {expected}, read-back {actual})"),
            ));
        }
        actual.property_value()
    }

    fn write_confirmation_timeout(&self) -> Duration {
        self.reply_timeout
    }

    fn native_command_requires_identity(&self, request: &str) -> bool {
        let (command, _) = command_parts(request);
        command_has_no_reply(command)
    }

    async fn send_native(
        &self,
        endpoint: &Endpoint,
        mac: MacAddress,
        request: &str,
    ) -> io::Result<String> {
        let codec = TextLineCodec;
        let request = codec.parse_native_command(request)?;
        let _identity = if command_parts(&request).0 == GET_DEVICE_INFO {
            Some(self.identity_wire.read().await)
        } else {
            None
        };
        let reply = self
            .transaction(endpoint)
            .await?
            .request(&request, self.reply_timeout, |reply| {
                matches_reply(&request, mac, &reply).then_some(Ok(reply))
            })
            .await?;
        Ok(codec.render_native_reply(reply))
    }
}

async fn scan_replies(socket: Arc<UdpTransport>, sender: mpsc::Sender<Datagram>) -> io::Result<()> {
    let mut packet = [0; 1024];
    loop {
        let (len, peer) = socket.receive_from(&mut packet).await?;
        if sender.send((packet[..len].to_vec(), peer)).await.is_err() {
            return Ok(());
        }
    }
}

async fn discovery_route(target: SocketAddrV4) -> io::Result<(Ipv4Addr, bool)> {
    let route = tokio::net::UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)).await?;
    let broadcast = match route.connect(target).await {
        Ok(()) => false,
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            route.set_broadcast(true)?;
            route.connect(target).await?;
            true
        }
        Err(error) => return Err(error),
    };
    match route.local_addr()? {
        SocketAddr::V4(local) if local.ip() == target.ip() => Ok((Ipv4Addr::UNSPECIFIED, false)),
        SocketAddr::V4(local) => Ok((*local.ip(), broadcast)),
        SocketAddr::V6(_) => unreachable!("IPv4 discovery socket"),
    }
}

#[derive(Clone, Copy)]
enum LinusProperty {
    Gain(u8),
    Mute(u8),
}

impl LinusProperty {
    fn address(self) -> ObjectAddress {
        // The Adapter's address also serves as its label in native queue diagnostics.
        ObjectAddress::new(match self {
            Self::Gain(channel) => format!("Gain({channel})"),
            Self::Mute(channel) => format!("Mute({channel})"),
        })
    }

    fn from_address(address: &ObjectAddress) -> io::Result<Self> {
        let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "invalid CODA channel");
        let (kind, channel) = address
            .as_str()
            .strip_suffix(')')
            .and_then(|key| key.split_once('('))
            .ok_or_else(invalid)?;
        let channel = channel
            .parse::<u8>()
            .ok()
            .filter(|channel| (1..=LINUS_CHANNELS).contains(channel))
            .ok_or_else(invalid)?;
        match kind {
            "Gain" => Ok(Self::Gain(channel)),
            "Mute" => Ok(Self::Mute(channel)),
            _ => Err(invalid()),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NativeValue {
    Gain(i16),
    Mute(bool),
}

impl NativeValue {
    fn property_value(self) -> io::Result<PropertyValue> {
        match self {
            Self::Gain(gain) if (MIN_GAIN_TENTHS..=MAX_GAIN_TENTHS).contains(&gain) => {
                Ok(PropertyValue::Gain(f32::from(gain) / 10.0))
            }
            Self::Gain(_) => Err(invalid_gain_reply()),
            Self::Mute(muted) => Ok(PropertyValue::Mute(muted)),
        }
    }
}

impl fmt::Display for NativeValue {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Gain(gain) => write!(out, "{gain} tenths of a dB"),
            Self::Mute(muted) => write!(out, "{muted}"),
        }
    }
}

fn invalid_gain_reply() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "CODA Gain reply is out of range (−99.0 to +15.0 dB)",
    )
}

async fn read_native_property(
    interaction: &mut LegacyInteraction,
    property: LinusProperty,
    timeout: Duration,
) -> io::Result<NativeValue> {
    let accept = |reply: String| parse_property_reply(property, &reply);
    let mut remaining = timeout;
    if let LinusProperty::Gain(channel) = property
        && matches!(interaction, LegacyInteraction::Fixed(_))
    {
        // Firmware 3.70 requires the channel and group. Keep part of the same
        // deadline for devices that only implement the abbreviated command.
        let first = timeout / 2;
        let result = interaction
            .request(&format!("*GET_GAIN={channel},0"), first, accept)
            .await;
        if !result
            .as_ref()
            .is_err_and(|error| error.kind() == io::ErrorKind::TimedOut)
        {
            return result;
        }
        remaining -= first;
    }
    let request = match property {
        LinusProperty::Gain(channel) => format!("*GET_GAIN={}", channel - 1),
        LinusProperty::Mute(channel) => format!("*GET_MUTE={channel}"),
    };
    interaction.request(&request, remaining, accept).await
}

fn parse_discovery_reply(reply: &str, source: SocketAddr) -> Option<DiscoveredDevice> {
    let (model, mac) = parse_device_info(reply)?;
    let profile = profiles::lookup(model, false);
    Some(DiscoveredDevice {
        device: NativeDevice {
            model: model.to_owned(),
            mac,
            address: source.ip().to_string(),
            status: profile
                .as_ref()
                .err()
                .copied()
                .unwrap_or(DeviceStatus::Controllable),
        },
        endpoint: source.into(),
        profile: profile.ok(),
        revision: None,
    })
}

fn parse_device_info(reply: &str) -> Option<(&str, MacAddress)> {
    let (model, mac) = reply
        .trim_ascii_end()
        .strip_prefix(DEVICE_INFO_PREFIX)?
        .rsplit_once('_')?;
    if !valid_model(model) {
        return None;
    }
    Some((model, mac.parse().ok()?))
}

fn matches_reply(request: &str, mac: MacAddress, reply: &str) -> bool {
    let (command, arguments) = command_parts(request);
    let (reply_type, fields) = reply.split_once('=').unwrap_or((reply, ""));
    let expected_type = match command {
        "*GETDEVINFO" => {
            return parse_device_info(reply).is_some_and(|(_, source_mac)| source_mac == mac);
        }
        "*GET_GAIN" => "*GAIN",
        "*GET_DELAY" => "*DELAY",
        "*GET_MUTE" => "*MUTE",
        "*GET_FALLBACK" => "*FALLBACK",
        "*GET_ACT_SNAPSHOT" => "*ACT_SNAPSHOT",
        _ if command_has_no_reply(command) => return false,
        // Undocumented commands have no known reply format to match.
        _ => return true,
    };
    if reply_type.trim_ascii_end() != expected_type {
        return false;
    }
    if matches!(command, "*GET_GAIN" | "*GET_DELAY") {
        return query_channel(arguments).is_some_and(|expected| {
            fields
                .split_once(',')
                .and_then(|(channel, _)| channel.trim_ascii().parse().ok())
                == Some(expected)
        });
    }
    if command == "*GET_MUTE"
        && let Some((channel, state)) = fields.split_once(',')
    {
        return matches!(state.trim_ascii(), "0" | "1")
            && channel
                .trim_ascii()
                .parse::<u8>()
                .is_ok_and(|channel| arguments.trim_ascii().parse() == Ok(channel));
    }
    !fields.trim_ascii().is_empty()
}

fn parse_property_reply(property: LinusProperty, reply: &str) -> Option<io::Result<NativeValue>> {
    let (command, fields) = command_parts(reply);
    match (property, command.trim_ascii_end()) {
        (LinusProperty::Gain(expected), "*GAIN") => {
            let (channel, fields) = fields.split_once(',')?;
            let (group, gain) = fields.split_once(',')?;
            let channel: u8 = channel.trim_ascii().parse().ok()?;
            if channel != expected || group.trim_ascii() != "0" {
                return None;
            }
            let gain = gain.trim_ascii();
            let digits = gain.strip_prefix(['+', '-']).unwrap_or(gain);
            if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            Some(
                gain.parse()
                    .map(NativeValue::Gain)
                    .map_err(|_| invalid_gain_reply()),
            )
        }
        (LinusProperty::Mute(expected), "*MUTE") => {
            let state = match fields.split_once(',') {
                Some((channel, state)) if channel.trim_ascii().parse().ok() == Some(expected) => {
                    state
                }
                Some(_) => return None,
                None => fields,
            };
            match state.trim_ascii() {
                "0" => Some(Ok(NativeValue::Mute(false))),
                "1" => Some(Ok(NativeValue::Mute(true))),
                _ => None,
            }
        }
        _ => None,
    }
}

fn command_parts(request: &str) -> (&str, &str) {
    let request = request.trim_ascii_end();
    request.split_once('=').unwrap_or((request, ""))
}

fn command_has_no_reply(command: &str) -> bool {
    matches!(
        command,
        "*CHANGEIP"
            | "*LOADSNAPSHOT"
            | "*SET_MUTE"
            | "*SET_GAIN"
            | "*SET_DELAY"
            | "*SET_FALLBACK"
            | "*SET_FALLBACKFORCE"
            | "*SET_FALLBACKRECOVER"
            | "*SET_POWER"
            | "*CLEARGROUP"
    )
}

fn query_channel(arguments: &str) -> Option<u8> {
    let channel = match arguments.split_once(',') {
        Some((channel, "0")) => channel.parse().ok()?,
        Some(_) => return None,
        // The abbreviated query uses a zero-based index. Replies use channel numbers 1–4.
        None => arguments.parse::<u8>().ok()?.checked_add(1)?,
    };
    (1..=LINUS_CHANNELS).contains(&channel).then_some(channel)
}

fn valid_model(model: &str) -> bool {
    !model.trim().is_empty() && model.bytes().all(|b| b.is_ascii_graphic() || b == b' ')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_timed_out_mute_reply_cannot_satisfy_a_queued_read() {
        let address = SocketAddr::from(([127, 0, 0, 39], DISCOVERY_PORT));
        let amp = UdpTransport::bind(address).await.unwrap();
        let reply_timeout = Duration::from_millis(200);
        let adapter = CodaLegacy::new(Vec::new()).with_reply_timeout(reply_timeout);
        let endpoint = Endpoint::from(address);
        let mac = "02:36:84:51:98:0A".parse().unwrap();
        let first = ObjectAddress::new("Mute(1)");
        let second = ObjectAddress::new("Mute(2)");
        let (started, waiting) = tokio::sync::oneshot::channel();
        let serve = async {
            let mut packet = [0; 128];
            let (len, gateway) = amp.receive_from(&mut packet).await.unwrap();
            assert_eq!(&packet[..len], b"*GET_MUTE=1");
            started.send(()).unwrap();
            sleep(reply_timeout + reply_timeout / 2).await;
            amp.send_to(b"*MUTE=1", gateway).await.unwrap();

            let (len, gateway) = amp.receive_from(&mut packet).await.unwrap();
            assert_eq!(&packet[..len], b"*GET_MUTE=2");
            amp.send_to(b"*MUTE=0", gateway).await.unwrap();
        };
        let queued_read = async {
            waiting.await.unwrap();
            adapter.read_property(&endpoint, mac, &second).await
        };
        let ((), timed_out, fresh) = tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(
                serve,
                adapter.read_property(&endpoint, mac, &first),
                queued_read
            )
        })
        .await
        .unwrap();
        assert_eq!(timed_out.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert_eq!(fresh.unwrap(), PropertyValue::Mute(false));
    }

    #[test]
    fn setup_endpoints_default_to_the_coda_udp_port() {
        let adapter = CodaLegacy::new(Vec::new());
        assert_eq!(
            adapter.parse_endpoint("192.0.2.17").unwrap().to_string(),
            "192.0.2.17:3000"
        );
    }
}
