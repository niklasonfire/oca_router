mod channel;
mod codec;
mod controls;
mod discovery;
mod network;
mod operations;
mod profile;
pub mod simulator;
mod simulator_telemetry;
mod switch;
mod telemetry;

use std::{
    collections::BTreeMap,
    future::Future,
    io,
    net::{Ipv4Addr, SocketAddrV4},
    sync::{Arc, Mutex, Weak},
    time::Duration,
};

use async_trait::async_trait;
use gateway_core::{
    Adapter, AdapterCapabilities, ConfirmedWrite, DeviceProfile, DiscoveredDevice, Endpoint,
    MacAddress, ObjectAddress, PropertySample, PropertyValue, ReportedIdentity, StaticIpv4Setting,
    WriteConfirmation,
};
use native_io::{Codec, Interaction, RequestReply, UdpTransport};
use serde_json::{Value, json};
use tokio::{
    sync::Mutex as AsyncMutex,
    time::{sleep, timeout},
};

use crate::{
    channel::{ChannelKind, ChannelProperty, ChannelValue},
    codec::{JsonDatagram, JsonDatagramCodec},
    controls::{Control, invalid},
    operations::{
        ALL_MUTE_STATE, Action, PreparedAction, SNAPSHOT_CATALOGUE, SNAPSHOT_CONFORMS,
        SNAPSHOT_LAST, WireRequest,
    },
    profile::{GAIN_STEPS_PER_DB, MODEL, PROFILE},
    switch::SwitchProperty,
};
pub use discovery::ScanSubnet;

pub const DEFAULT_PORT: u16 = 6791;
pub const DEFAULT_REPLY_TIMEOUT_MS: u32 = 200;
const GET_DEVICE_INFO: &str = "get_device_info";

type LinusExchange = RequestReply<UdpTransport, JsonDatagramCodec>;

pub struct CodaLinus64 {
    reply_timeout: Duration,
    scan_subnet: Option<ScanSubnet>,
    probe_gates: Mutex<BTreeMap<SocketAddrV4, Weak<AsyncMutex<()>>>>,
}

impl CodaLinus64 {
    pub fn new(reply_timeout: Duration) -> Self {
        Self {
            reply_timeout,
            scan_subnet: None,
            probe_gates: Mutex::default(),
        }
    }

    pub fn with_scan_subnet(mut self, subnet: Option<ScanSubnet>) -> Self {
        self.scan_subnet = subnet;
        self
    }

    fn probe_gate(&self, peer: SocketAddrV4) -> Arc<AsyncMutex<()>> {
        let mut gates = self.probe_gates.lock().unwrap();
        if let Some(gate) = gates.get(&peer).and_then(Weak::upgrade) {
            return gate;
        }
        gates.retain(|_, gate| gate.strong_count() != 0);
        let gate = Arc::default();
        gates.insert(peer, Arc::downgrade(&gate));
        gate
    }

    fn scan_peer(&self, endpoint: &Endpoint) -> Option<SocketAddrV4> {
        let Endpoint::HostPort { host, port } = endpoint else {
            return None;
        };
        let ip = host.parse().ok()?;
        (*port == DEFAULT_PORT && self.scan_subnet?.contains(ip))
            .then(|| SocketAddrV4::new(ip, *port))
    }

    async fn within_deadline<T>(
        &self,
        exchange: impl Future<Output = io::Result<T>>,
    ) -> io::Result<T> {
        tokio::select! {
            biased;
            _ = sleep(self.reply_timeout) => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "LINUS6.4 exchange timed out",
            )),
            result = exchange => result,
        }
    }

    async fn transaction(&self, endpoint: &Endpoint) -> io::Result<LinusExchange> {
        // A connected socket filters other senders. A fresh port isolates late replies.
        let transport = UdpTransport::connect_to(endpoint).await?;
        Ok(RequestReply::new(
            transport,
            JsonDatagramCodec,
            UdpTransport::MAX_IPV4_PAYLOAD,
        ))
    }

    async fn request_identity(
        &self,
        exchange: &mut LinusExchange,
        request: &JsonDatagram,
    ) -> io::Result<JsonDatagram> {
        exchange
            .request(request, self.reply_timeout, |reply| {
                (reply.value["command"].as_str() == Some(GET_DEVICE_INFO)).then_some(Ok(reply))
            })
            .await
    }

    async fn verify_identity(
        &self,
        exchange: &mut LinusExchange,
        mac: MacAddress,
    ) -> io::Result<()> {
        let request = json!({"command": GET_DEVICE_INFO}).into();
        let reply = self.request_identity(exchange, &request).await?;
        verify_identity_reply(&reply.value, mac)
    }

    async fn domain_request(
        &self,
        exchange: &mut LinusExchange,
        request: &WireRequest,
    ) -> io::Result<Value> {
        exchange
            .request(&request.body.clone().into(), self.reply_timeout, |reply| {
                request.matches(&reply.value).then(|| {
                    request.check_status(&reply.value)?;
                    Ok(reply.value)
                })
            })
            .await
    }

    async fn verified_exchange(
        &self,
        endpoint: &Endpoint,
        mac: MacAddress,
    ) -> io::Result<LinusExchange> {
        let mut exchange = self.transaction(endpoint).await?;
        self.verify_identity(&mut exchange, mac).await?;
        Ok(exchange)
    }

    async fn write_control(
        &self,
        endpoint: &Endpoint,
        mac: MacAddress,
        property: Control,
        setting: &PropertyValue<f64>,
    ) -> io::Result<PropertyValue> {
        let (request, field) = property.write(setting)?;
        self.within_deadline(async {
            let mut exchange = self.verified_exchange(endpoint, mac).await?;
            let reply = self.domain_request(&mut exchange, &request).await?;
            property.verify(&request.body[field], &reply[field])
        })
        .await
    }

    async fn exchange_switch(
        &self,
        endpoint: &Endpoint,
        mac: MacAddress,
        property: SwitchProperty,
        expected: Option<u16>,
    ) -> io::Result<PropertyValue> {
        let request = property.request(expected)?.into();
        let actual = self
            .within_deadline(async {
                let mut exchange = self.transaction(endpoint).await?;
                self.verify_identity(&mut exchange, mac).await?;
                exchange
                    .request(&request, self.reply_timeout, |reply| {
                        property.match_reply(expected.is_some(), &reply.value)
                    })
                    .await
            })
            .await?;
        if let Some(expected) = expected
            && actual != expected
        {
            return Err(invalid_reply(format!(
                "write mismatch (sent switch position {expected}, acknowledged {actual})"
            )));
        }
        Ok(PropertyValue::Switch { switch: actual })
    }

    async fn exchange_channel(
        &self,
        exchange: &mut LinusExchange,
        property: ChannelProperty,
        command: &str,
        request: Value,
    ) -> io::Result<ChannelValue> {
        exchange
            .request(&request.into(), self.reply_timeout, |reply| {
                property
                    .matches(command, &reply.value)
                    .then(|| property.kind.decode(&reply.value))
            })
            .await
    }
}

#[async_trait]
impl Adapter for CodaLinus64 {
    fn id(&self) -> &'static str {
        "coda-linus64"
    }

    fn capabilities(&self) -> AdapterCapabilities {
        AdapterCapabilities {
            discovery: self.scan_subnet.is_some(),
            identity: true,
            push: false,
            poll: true,
            confirmation: WriteConfirmation::Ack,
        }
    }

    fn device_profile(&self, id: &str) -> Option<Arc<DeviceProfile>> {
        (id == MODEL).then(|| Arc::clone(&PROFILE))
    }

    fn device_profile_ids(&self) -> &[&str] {
        &[MODEL]
    }

    fn default_port(&self) -> Option<u16> {
        Some(DEFAULT_PORT)
    }

    async fn identify(&self, endpoint: &Endpoint) -> io::Result<ReportedIdentity> {
        let mut exchange = self.transaction(endpoint).await?;
        let request = json!({"command": GET_DEVICE_INFO}).into();
        let reply = self.request_identity(&mut exchange, &request).await?;
        decode_identity(&reply.value)
    }

    fn poll_set(&self, profile: &DeviceProfile) -> Vec<ObjectAddress> {
        profile.polled_addresses()
    }

    async fn scan(&self) -> io::Result<Vec<DiscoveredDevice>> {
        match self.scan_subnet {
            Some(subnet) => timeout(discovery::SCAN_TIMEOUT, discovery::scan(self, subnet))
                .await
                .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "LINUS6.4 Scan timed out"))?,
            None => Ok(Vec::new()),
        }
    }

    fn scan_probe_gate(&self, endpoint: &Endpoint) -> Option<Arc<AsyncMutex<()>>> {
        self.scan_peer(endpoint).map(|peer| self.probe_gate(peer))
    }

    fn scan_covers_endpoint(&self, endpoint: &Endpoint) -> bool {
        self.scan_peer(endpoint).is_some()
    }

    fn scan_verifies_candidates(&self) -> bool {
        true
    }

    async fn probe(&self, endpoint: &Endpoint, mac: MacAddress) -> io::Result<()> {
        let mut exchange = self.transaction(endpoint).await?;
        self.verify_identity(&mut exchange, mac).await
    }

    fn read_key(&self, address: &ObjectAddress) -> ObjectAddress {
        match address.as_str() {
            SNAPSHOT_CONFORMS => ObjectAddress::new(SNAPSHOT_LAST),
            "pilot-source" | "pilot-source-id" => ObjectAddress::new("get_pilot_source"),
            address_str => {
                telemetry::read_key(address_str).map_or_else(|| address.clone(), ObjectAddress::new)
            }
        }
    }

    async fn read_sample(
        &self,
        endpoint: &Endpoint,
        mac: MacAddress,
        key: &ObjectAddress,
    ) -> io::Result<PropertySample> {
        match key.as_str() {
            GET_DEVICE_INFO => {
                self.within_deadline(async {
                    let mut exchange = self.transaction(endpoint).await?;
                    let reply = self
                        .request_identity(
                            &mut exchange,
                            &json!({"command": GET_DEVICE_INFO}).into(),
                        )
                        .await?;
                    verify_identity_reply(&reply.value, mac)?;
                    Ok(telemetry::identity_sample(&reply.value))
                })
                .await
            }
            telemetry::READBACK => {
                self.within_deadline(async {
                    let mut exchange = self.verified_exchange(endpoint, mac).await?;
                    let reply = self
                        .domain_request(&mut exchange, &WireRequest::new(telemetry::READBACK, None))
                        .await?;
                    Ok(telemetry::readback_sample(&reply))
                })
                .await
            }
            SNAPSHOT_LAST => {
                self.within_deadline(async {
                    let mut exchange = self.verified_exchange(endpoint, mac).await?;
                    let (path, conforms) = self.last_snapshot(&mut exchange).await?;
                    Ok(PropertySample::from([
                        (key.clone(), path),
                        (ObjectAddress::new(SNAPSHOT_CONFORMS), conforms),
                    ]))
                })
                .await
            }
            "get_pilot_source" => {
                self.within_deadline(async {
                    let mut exchange = self.verified_exchange(endpoint, mac).await?;
                    let request = WireRequest::new("get_pilot_source", None);
                    let reply = self.domain_request(&mut exchange, &request).await?;
                    let source = reply["pilot_source"]
                        .as_u64()
                        .ok_or_else(|| invalid_reply("Missing pilot_source"))?;
                    Ok(switch::pilot_source_sample(source))
                })
                .await
            }
            _ => {
                let value = self.read_property(endpoint, mac, key).await?;
                Ok(PropertySample::from([(key.clone(), Some(value))]))
            }
        }
    }

    fn prepare_property_write(
        &self,
        address: &ObjectAddress,
        value: &PropertyValue<f64>,
    ) -> io::Result<Option<StaticIpv4Setting>> {
        if let Some(action) = Action::from_address(address) {
            return Ok(match action.prepare(value)? {
                PreparedAction::Send(_) => None,
                PreparedAction::Relocate(setting) => Some(setting),
            });
        }
        if let Some(property) = Control::from_address(address) {
            property.write(value)?;
        }
        Ok(None)
    }

    async fn confirm_write(
        &self,
        endpoint: &Endpoint,
        mac: MacAddress,
        address: &ObjectAddress,
        setting: PropertyValue<f64>,
    ) -> io::Result<ConfirmedWrite> {
        if let Some(action) = Action::from_address(address) {
            let PreparedAction::Send(request) = action.prepare(&setting)? else {
                return Err(invalid("Static address changes require Gateway relocation"));
            };
            let PropertyValue::Json { json } = setting else {
                unreachable!()
            };
            return self
                .within_deadline(async {
                    let mut exchange = self.verified_exchange(endpoint, mac).await?;
                    action.confirm(self, &mut exchange, request, json).await
                })
                .await;
        }
        let mut confirmed =
            ConfirmedWrite::from(if let Some(property) = Control::from_address(address) {
                self.write_control(endpoint, mac, property, &setting)
                    .await?
            } else {
                self.confirm_property_write(endpoint, mac, address, setting)
                    .await?
            });
        // A confirmed ordinary setting can change the running snapshot state.
        confirmed
            .refresh
            .push(ObjectAddress::new(SNAPSHOT_CONFORMS));
        match address.as_str() {
            "pilot-source" => {
                if let PropertyValue::Switch { switch } = confirmed.value {
                    let source = switch::PILOT_SOURCES[usize::from(switch - 1)];
                    confirmed.updates = switch::pilot_source_sample(source);
                    confirmed.updates.remove(address);
                }
            }
            "fallback" => {
                confirmed.refresh.extend([
                    ObjectAddress::new("fallback-active"),
                    ObjectAddress::new("readback/ACTIVESOURCE"),
                ]);
            }
            "standby" => confirmed.refresh.push(ObjectAddress::new("readback/AMPON")),
            target if target.starts_with("mute/") => {
                confirmed.refresh.push(ObjectAddress::new(ALL_MUTE_STATE));
            }
            _ => {}
        }
        Ok(confirmed)
    }

    async fn read_property(
        &self,
        endpoint: &Endpoint,
        mac: MacAddress,
        address: &ObjectAddress,
    ) -> io::Result<PropertyValue> {
        if let Some(property) = Control::from_address(address) {
            let (request, field) = property.read();
            return self
                .within_deadline(async {
                    let mut exchange = self.verified_exchange(endpoint, mac).await?;
                    let reply = self.domain_request(&mut exchange, &request).await?;
                    property.decode(&reply[field])
                })
                .await;
        }
        if address.as_str() == SNAPSHOT_CATALOGUE {
            return self
                .within_deadline(self.snapshot_catalogue(endpoint, mac))
                .await;
        }
        if address.as_str() == ALL_MUTE_STATE {
            return self
                .within_deadline(async {
                    let mut exchange = self.verified_exchange(endpoint, mac).await?;
                    self.all_mute_state(&mut exchange).await
                })
                .await;
        }
        if let Some(property) = SwitchProperty::from_address(address) {
            return self.exchange_switch(endpoint, mac, property, None).await;
        }
        let property = ChannelProperty::from_address(address)?;
        let command = property.kind.read_command();
        let request = json!({"command": command, "channel": property.channel});
        self.within_deadline(async {
            let mut exchange = self.transaction(endpoint).await?;
            self.verify_identity(&mut exchange, mac).await?;
            self.exchange_channel(&mut exchange, property, command, request)
                .await
                .map(ChannelValue::sample)
        })
        .await
    }

    async fn confirm_property_write(
        &self,
        endpoint: &Endpoint,
        mac: MacAddress,
        address: &ObjectAddress,
        setting: PropertyValue<f64>,
    ) -> io::Result<PropertyValue> {
        if let Some(property) = SwitchProperty::from_address(address) {
            let position = SwitchProperty::setting(setting)?;
            return self
                .exchange_switch(endpoint, mac, property, Some(position))
                .await;
        }
        let property = ChannelProperty::from_address(address)?;
        let channel = property.channel;
        let (command, request, expected) = match (property.kind, setting) {
            (ChannelKind::Gain, PropertyValue::Gain(db)) => {
                let gain = (db * GAIN_STEPS_PER_DB).round() / GAIN_STEPS_PER_DB;
                let command = "set_channel_gain";
                (
                    command,
                    json!({"command": command, "channel": channel, "gain": gain}),
                    ChannelValue::Gain(gain),
                )
            }
            (ChannelKind::Mute, PropertyValue::Mute(mute)) => {
                let command = "set_channel_mute";
                (
                    command,
                    json!({"command": command, "channel": channel, "enable": mute}),
                    ChannelValue::Mute(mute),
                )
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "setting does not match LINUS6.4 property",
                ));
            }
        };
        // The Gateway holds the MAC's queue slot and applies one deadline to the
        // identity request and acknowledgement. Use the same socket for both.
        let actual = self
            .within_deadline(async {
                let mut exchange = self.transaction(endpoint).await?;
                self.verify_identity(&mut exchange, mac).await?;
                self.exchange_channel(&mut exchange, property, command, request)
                    .await
            })
            .await?;
        if actual != expected {
            return Err(invalid_reply(format!(
                "write mismatch (sent {expected:?}, acknowledged {actual:?})"
            )));
        }
        Ok(actual.sample())
    }

    fn write_confirmation_timeout(&self) -> Duration {
        self.reply_timeout
    }

    async fn set_static_ipv4(
        &self,
        endpoint: &Endpoint,
        mac: MacAddress,
        target: SocketAddrV4,
        netmask: Ipv4Addr,
    ) -> io::Result<()> {
        self.change_static_ipv4(endpoint, mac, target, netmask)
            .await
    }

    fn native_command_requires_identity(&self, _: &str) -> bool {
        false
    }

    async fn send_native(
        &self,
        endpoint: &Endpoint,
        mac: MacAddress,
        request: &str,
    ) -> io::Result<String> {
        let codec = JsonDatagramCodec;
        let request = codec.parse_native_command(request)?;
        let command = request.value["command"]
            .as_str()
            .filter(|command| !command.trim().is_empty())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "expected a JSON command string",
                )
            })?;
        let channel = request.value.get("channel");
        self.within_deadline(async {
            let mut exchange = self.transaction(endpoint).await?;
            let reply = if command == GET_DEVICE_INFO {
                let reply = self.request_identity(&mut exchange, &request).await?;
                verify_identity_reply(&reply.value, mac)?;
                reply
            } else {
                self.verify_identity(&mut exchange, mac).await?;
                exchange
                    .request(&request, self.reply_timeout, |reply| {
                        // A raw vendor error can omit the channel.
                        let same_channel = match (channel, reply.value.get("channel")) {
                            (Some(expected), Some(actual)) => expected == actual,
                            _ => true,
                        };
                        (reply.value["command"].as_str() == Some(command) && same_channel)
                            .then_some(Ok(reply))
                    })
                    .await?
            };
            Ok(codec.render_native_reply(reply))
        })
        .await
    }
}

fn verify_identity_reply(reply: &Value, mac: MacAddress) -> io::Result<()> {
    let identity = decode_identity(reply)
        .map_err(|error| io::Error::new(io::ErrorKind::NotConnected, error))?;
    if identity.mac != mac || identity.model != MODEL {
        return Err(io::Error::new(
            io::ErrorKind::NotConnected,
            format!(
                "expected {MODEL} ({mac}), but Endpoint reports {} ({})",
                identity.model, identity.mac
            ),
        ));
    }
    Ok(())
}

fn decode_identity(reply: &Value) -> io::Result<ReportedIdentity> {
    // The documented identity reply has no status field.
    if let Some(status) = reply.get("status")
        && status.as_str() != Some("OK")
    {
        return Err(invalid_reply(format!(
            "LINUS6.4 rejected identity request: {reply}"
        )));
    }
    let mac: MacAddress = reply["hw_addr"]
        .as_str()
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| invalid_reply("LINUS6.4 identity reply has no valid hw_addr"))?;
    if !mac.is_unicast() {
        return Err(invalid_reply(
            "LINUS6.4 hw_addr is not a unicast device MAC",
        ));
    }
    let model = reply["model"]
        .as_str()
        .filter(|model| !model.trim().is_empty())
        .ok_or_else(|| invalid_reply("LINUS6.4 identity reply has no model"))?;
    let version = |field: &str| {
        reply[field]
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty() && !text.chars().any(char::is_control))
    };
    let revision = match (version("hw_version"), version("sw_version")) {
        (Some(hw), Some(sw)) => Some(format!("HW {hw} / SW {sw}")),
        (Some(hw), None) => Some(format!("HW {hw}")),
        (None, Some(sw)) => Some(format!("SW {sw}")),
        (None, None) => None,
    };
    Ok(ReportedIdentity {
        mac,
        model: model.to_owned(),
        revision,
    })
}

fn matches_reply(reply: &Value, command: &str, channel: Option<u8>) -> bool {
    reply["command"].as_str() == Some(command)
        && channel.is_none_or(|channel| {
            // Firmware V1.6 omits the channel when it rejects an unknown command.
            reply["channel"].as_u64() == Some(u64::from(channel))
                || (reply.get("channel").is_none() && reply["status"].as_str() == Some("Error"))
        })
}

fn invalid_reply(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}
