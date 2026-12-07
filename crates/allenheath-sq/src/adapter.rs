use std::{collections::BTreeMap, io, sync::Arc, time::Duration};

use async_trait::async_trait;
use gateway_core::{
    Adapter, AdapterCapabilities, AdapterSettings, ContactedPushSession, DeviceProfile,
    DiscoveredDevice, Endpoint, EndpointResolver, MacAddress, NativeEvent, NativeEvents,
    NativeSample, NativeSession, ObjectAddress, PropertyValue, PushSession, WriteConfirmation,
};
use native_io::{Codec, ConnectionId, DEFAULT_CONNECT_TIMEOUT, Probe, StreamConfig};
use native_io::{Received, ReplyMatch, StreamEvent, StreamEvents, StreamInteraction, TcpTransport};
use tokio::time::timeout;

use crate::{
    DEFAULT_PORT, FirmwareGeneration,
    midi::{MidiChannel, MidiCodec, MidiMessage},
    pan::{position_to_raw, raw_to_position},
    profile::{ParameterKind, SQ_PLUS_PROFILE, SQ_PROFILE, object_address},
    taper::{db_to_raw, raw_to_db},
};

pub const DEFAULT_REPLY_TIMEOUT_MS: u32 = 200;
pub const INITIAL_READ_SPACING: Duration = Duration::from_millis(15);

pub struct AllenHeathSq {
    reply_timeout: Duration,
}

impl AllenHeathSq {
    pub fn new(reply_timeout: Duration) -> Self {
        Self { reply_timeout }
    }

    fn start_session(
        &self,
        resolver: EndpointResolver,
        generation: FirmwareGeneration,
        settings: &AdapterSettings,
        mut contacted: Option<TcpTransport>,
    ) -> PushSession {
        let channel = channel(settings).expect("per-device settings were validated");
        let parameters: Arc<Parameters> = Arc::new(
            generation
                .parameters()
                .enumerate()
                .map(|(slot, parameter)| (parameter.address, (parameter.kind, slot)))
                .collect(),
        );
        let keys = parameters.clone();
        let codec = MidiCodec::new(channel);
        // Input 1–4 Mute exist on SQ 1.5, SQ 1.6 and SQ+. Separate
        // addresses let the Interaction fence an orphan even if it is itself
        // a read or a write confirmation for one of these properties.
        let probes = [0x0000, 0x0001, 0x0002, 0x0003].map(|address| Probe {
            key: address,
            bytes: codec
                .encode(&MidiMessage::Get { address })
                .unwrap()
                .into_owned(),
        });
        let (stream, events) = StreamInteraction::start(
            resolver,
            move |endpoint| {
                let contacted = contacted.take();
                async move {
                    let stream = match contacted {
                        Some(stream) => stream,
                        None => TcpTransport::connect_to(&endpoint).await?,
                    };
                    let peer = stream.peer_endpoint()?;
                    Ok((stream, peer))
                }
            },
            move || MidiCodec::new(channel),
            StreamConfig {
                reply_timeout: self.reply_timeout,
                reply_key: |message| match message {
                    MidiMessage::Set { address, .. } => Some(*address),
                    _ => None,
                },
                probes,
            },
            parameters.len(),
            move |message| match message {
                MidiMessage::Set { address, value } => keys
                    .get(address)
                    .filter(|(parameter, _)| parameter.accepts(*value))
                    .map(|&(_, slot)| slot),
                _ => None,
            },
        );
        let events = SqEvents {
            events,
            parameters: parameters.clone(),
        };
        (
            Arc::new(SqSession {
                stream,
                channel,
                parameters,
            }),
            Box::new(events),
        )
    }
}

#[async_trait]
impl Adapter for AllenHeathSq {
    fn id(&self) -> &'static str {
        "allenheath-sq"
    }

    fn capabilities(&self) -> AdapterCapabilities {
        AdapterCapabilities {
            discovery: false,
            identity: false,
            push: true,
            poll: false,
            confirmation: WriteConfirmation::ReadBack,
        }
    }

    fn device_profile(&self, id: &str) -> Option<Arc<DeviceProfile>> {
        self.configured_profile(id, &AdapterSettings::new())
    }

    fn configured_profile(
        &self,
        id: &str,
        settings: &AdapterSettings,
    ) -> Option<Arc<DeviceProfile>> {
        let generation = generation_for_profile(id, settings).ok()??;
        let assumed = id == SQ_PROFILE && !settings.contains_key("firmware");
        Some(Arc::new(generation.device_profile(assumed)))
    }

    fn device_profile_ids(&self) -> &[&str] {
        &[SQ_PROFILE, SQ_PLUS_PROFILE]
    }

    fn default_port(&self) -> Option<u16> {
        Some(DEFAULT_PORT)
    }

    fn validate_settings(
        &self,
        profile_id: Option<&str>,
        mut settings: AdapterSettings,
    ) -> Result<AdapterSettings, String> {
        let profile_id =
            profile_id.ok_or("Allen & Heath SQ requires an explicit Device Profile")?;
        for key in settings.keys() {
            if key != "midi_channel" && key != "firmware" {
                return Err(format!("unknown Adapter setting {key:?}"));
            }
        }
        settings
            .entry("midi_channel".to_owned())
            .or_insert(1.into());
        channel(&settings)?;
        let selected = generation_for_profile(profile_id, &settings)?;
        if let Some(selected) = selected
            && settings.contains_key("firmware")
        {
            settings.insert("firmware".into(), selected.as_str().into());
        }
        Ok(settings)
    }

    async fn contact_push_session(
        &self,
        endpoint: &Endpoint,
        profile: &DeviceProfile,
        settings: &AdapterSettings,
    ) -> io::Result<ContactedPushSession> {
        let generation = generation_for_profile(&profile.id, settings)
            .and_then(|generation| generation.ok_or("unknown SQ Device Profile"))
            .map_err(|detail| io::Error::new(io::ErrorKind::InvalidInput, detail))?;
        let stream = timeout(DEFAULT_CONNECT_TIMEOUT, TcpTransport::connect_to(endpoint)).await??;
        let reply_timeout = self.reply_timeout;
        let settings = settings.clone();
        Ok(Box::new(move |resolver| {
            AllenHeathSq::new(reply_timeout).start_session(
                resolver,
                generation,
                &settings,
                Some(stream),
            )
        }))
    }

    fn open_push_session(
        &self,
        resolver: EndpointResolver,
        profile: &DeviceProfile,
        settings: &AdapterSettings,
    ) -> Option<PushSession> {
        let generation = generation_for_profile(&profile.id, settings).ok()??;
        Some(self.start_session(resolver, generation, settings, None))
    }

    fn poll_set(&self, _: &DeviceProfile) -> Vec<ObjectAddress> {
        Vec::new()
    }

    async fn scan(&self) -> io::Result<Vec<DiscoveredDevice>> {
        Ok(Vec::new())
    }

    async fn probe(&self, _: &Endpoint, _: MacAddress) -> io::Result<()> {
        Err(disconnected())
    }

    async fn read_property(
        &self,
        _: &Endpoint,
        _: MacAddress,
        _: &ObjectAddress,
    ) -> io::Result<PropertyValue> {
        Err(disconnected())
    }

    async fn confirm_property_write(
        &self,
        _: &Endpoint,
        _: MacAddress,
        _: &ObjectAddress,
        _: PropertyValue<f64>,
    ) -> io::Result<PropertyValue> {
        Err(disconnected())
    }

    fn write_confirmation_timeout(&self) -> Duration {
        self.reply_timeout
    }

    fn native_command_requires_identity(&self, _: &str) -> bool {
        false
    }

    async fn send_native(&self, _: &Endpoint, _: MacAddress, _: &str) -> io::Result<String> {
        Err(disconnected())
    }
}

fn generation_for_profile(
    profile_id: &str,
    settings: &AdapterSettings,
) -> Result<Option<FirmwareGeneration>, &'static str> {
    let firmware = settings.get("firmware");
    match (profile_id, firmware) {
        (SQ_PROFILE, None) => Ok(Some(FirmwareGeneration::Sq15)),
        (SQ_PROFILE, Some(value)) => {
            // CLI KEY=VALUE parses JSON scalars, so accept the numeric spelling too.
            let version = if let Some(text) = value.as_str() {
                text.parse()
            } else {
                value.to_string().parse()
            };
            match version {
                Ok(version @ (FirmwareGeneration::Sq15 | FirmwareGeneration::Sq16)) => {
                    Ok(Some(version))
                }
                _ => Err("firmware must be 1.5 or 1.6"),
            }
        }
        (SQ_PLUS_PROFILE, None) => Ok(Some(FirmwareGeneration::SqPlus)),
        (SQ_PLUS_PROFILE, Some(_)) => Err("firmware applies only to profile SQ"),
        _ => Ok(None),
    }
}

fn channel(settings: &AdapterSettings) -> Result<MidiChannel, String> {
    settings
        .get("midi_channel")
        .and_then(|value| value.as_u64())
        .and_then(|channel| u8::try_from(channel).ok())
        .and_then(MidiChannel::new)
        .ok_or_else(|| "midi_channel must be an integer from 1 to 16".into())
}

type Parameters = BTreeMap<u16, (ParameterKind, usize)>;

struct SqEvents {
    events: StreamEvents<MidiMessage>,
    parameters: Arc<Parameters>,
}

#[async_trait]
impl NativeEvents for SqEvents {
    async fn recv(&mut self) -> Option<NativeEvent> {
        loop {
            let event = match self.events.recv().await? {
                StreamEvent::Connected(epoch) => NativeEvent::Connected(epoch.get()),
                StreamEvent::Disconnected => NativeEvent::Disconnected,
                StreamEvent::Proven(id, endpoint) => NativeEvent::Proven {
                    epoch: id.get(),
                    endpoint,
                },
                StreamEvent::Message(received) => {
                    let MidiMessage::Set { address, value } = received.message else {
                        continue;
                    };
                    let Some(value) = self
                        .parameters
                        .get(&address)
                        .and_then(|&(parameter, _)| value_from_raw(parameter, value).ok())
                    else {
                        continue;
                    };
                    NativeEvent::Changed {
                        address: object_address(address),
                        sample: sample(received, value),
                    }
                }
            };
            return Some(event);
        }
    }
}

struct SqSession {
    stream: StreamInteraction<MidiMessage>,
    channel: MidiChannel,
    parameters: Arc<Parameters>,
}

impl SqSession {
    fn connection(&self, epoch: u64) -> io::Result<ConnectionId> {
        self.stream
            .connection()
            .filter(|id| id.get() == epoch)
            .ok_or_else(disconnected)
    }

    fn parameter(&self, address: &ObjectAddress) -> io::Result<(u16, ParameterKind)> {
        let parsed = u16::from_str_radix(address.as_str(), 16).ok();
        parsed
            .and_then(|number| {
                self.parameters
                    .get(&number)
                    .map(|&(parameter, _)| (number, parameter))
            })
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("unmapped SQ address {address}"),
                )
            })
    }

    async fn request(
        &self,
        connection: ConnectionId,
        address: u16,
        bytes: &[u8],
    ) -> io::Result<Received<MidiMessage>> {
        self.stream
            .request(connection, address, bytes, |_| true)
            .await
    }
}

#[async_trait]
impl NativeSession for SqSession {
    fn initial_read_spacing(&self) -> Duration {
        INITIAL_READ_SPACING
    }

    async fn read_property(&self, epoch: u64, address: &ObjectAddress) -> io::Result<NativeSample> {
        let (address, parameter) = self.parameter(address)?;
        let codec = MidiCodec::new(self.channel);
        let get = MidiMessage::Get { address };
        let bytes = codec.encode(&get)?;
        let received = self
            .request(self.connection(epoch)?, address, &bytes)
            .await?;
        let value = value_from_raw(parameter, set_value(&received))?;
        Ok(sample(received, value))
    }

    async fn confirm_property_write(
        &self,
        epoch: u64,
        address: &ObjectAddress,
        value: PropertyValue<f64>,
    ) -> io::Result<NativeSample> {
        let (address, parameter) = self.parameter(address)?;
        let value = match (parameter, value) {
            (ParameterKind::Mute, PropertyValue::Mute(muted)) => u16::from(muted),
            (ParameterKind::Fader, PropertyValue::Gain(db)) => db_to_raw(db),
            (ParameterKind::PanBalance, PropertyValue::PanBalance { pan_balance })
                if (-1.0..=1.0).contains(&pan_balance) =>
            {
                position_to_raw(pan_balance)
            }
            (
                ParameterKind::Assign,
                PropertyValue::Switch {
                    switch: switch @ (1 | 2),
                },
            ) => switch - 1,
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "wrong SQ property type",
                ));
            }
        };
        let codec = MidiCodec::new(self.channel);
        let mut bytes = codec
            .encode(&MidiMessage::Set { address, value })?
            .into_owned();
        bytes.extend(codec.encode(&MidiMessage::Get { address })?.as_ref());
        let received =
            self.stream
                .request_matching(self.connection(epoch)?, address, &bytes, move |message| {
                    match message {
                        MidiMessage::Set {
                            address: found,
                            value: raw,
                        } if *found == address => {
                            if *raw == value {
                                ReplyMatch::Accepted
                            } else {
                                ReplyMatch::Mismatch(io::Error::new(
                                    io::ErrorKind::InvalidData,
                                    format!(
                                        "SQ read-back mismatch: expected raw {value}, got {raw}"
                                    ),
                                ))
                            }
                        }
                        _ => ReplyMatch::Unrelated,
                    }
                })
                .await?;
        Ok(sample(received, value_from_raw(parameter, value)?))
    }

    async fn send_native(&self, epoch: u64, request: &str) -> io::Result<String> {
        let mut codec = MidiCodec::new(self.channel);
        let command = codec.parse_native_command(request)?;
        let bytes = codec.encode(&command)?.into_owned();
        let connection = self.connection(epoch)?;
        let reads: Vec<_> = codec
            .decode(&bytes)
            .into_iter()
            .filter_map(|message| match message {
                MidiMessage::Get { address } => Some(address),
                _ => None,
            })
            .collect();
        if reads.is_empty() {
            self.stream.send(connection, &bytes).await?;
            Ok(String::new())
        } else {
            let received = self.stream.request_batch(connection, &bytes, reads).await?;
            Ok(codec.render_native_reply(received.message))
        }
    }
}

fn disconnected() -> io::Error {
    io::Error::new(
        io::ErrorKind::NotConnected,
        "SQ Native Device stream is disconnected",
    )
}

fn sample(received: Received<MidiMessage>, value: PropertyValue) -> NativeSample {
    NativeSample {
        epoch: received.connection.get(),
        sampled_at: received.sampled_at,
        value,
    }
}

fn set_value(received: &Received<MidiMessage>) -> u16 {
    match received.message {
        MidiMessage::Set { value, .. } => value,
        _ => unreachable!("a get matches only an NRPN Set"),
    }
}

fn value_from_raw(parameter: ParameterKind, value: u16) -> io::Result<PropertyValue> {
    if !parameter.accepts(value) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid SQ property value",
        ));
    }
    Ok(match parameter {
        ParameterKind::Mute => PropertyValue::Mute(value == 1),
        ParameterKind::Fader => PropertyValue::Gain(raw_to_db(value)),
        ParameterKind::PanBalance => PropertyValue::PanBalance {
            pan_balance: raw_to_position(value),
        },
        ParameterKind::Assign => PropertyValue::Switch { switch: value + 1 },
    })
}
