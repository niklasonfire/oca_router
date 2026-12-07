//! CODA Legacy Native Simulator over UDP.

use std::{
    collections::BTreeMap,
    io,
    net::{SocketAddr, SocketAddrV4},
    sync::{Arc, Mutex},
    time::Instant,
};

use gateway_core::MacAddress;
use native_io::{Codec, TextLineCodec, UdpTransport};
use tokio::{
    sync::{broadcast, oneshot},
    task::JoinSet,
};

use crate::{DEVICE_INFO_PREFIX, GET_DEVICE_INFO, NativeValue, query_channel, valid_model};

pub struct NativeSimulator {
    transport: Arc<UdpTransport>,
    model: String,
    mac: MacAddress,
    controls: SimulatorControls,
    scan_only: bool,
}

/// Front-panel controls for a running Native Simulator.
#[derive(Clone)]
pub struct SimulatorControls {
    state: Arc<Mutex<SimulatorState>>,
    packets: broadcast::Sender<SimulatorPacket>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PacketDirection {
    Received,
    Sending,
}

#[derive(Clone, Debug)]
pub struct SimulatorPacket {
    pub at: Instant,
    pub direction: PacketDirection,
    pub peer: SocketAddr,
    pub payload: String,
}

#[derive(Clone, Copy)]
pub enum WriteFault {
    Drop,
    Alter,
}

#[derive(Default)]
struct SimulatorState {
    gain: [i16; 4],
    mute: [bool; 4],
    stray_replies: Vec<String>,
    release_next_read: Option<oneshot::Receiver<()>>,
    next_write_fault: Option<WriteFault>,
    request_counts: BTreeMap<&'static str, u64>,
}

struct PropertyReply {
    strays: Vec<String>,
    payload: String,
    release: Option<oneshot::Receiver<()>>,
}

impl SimulatorControls {
    /// Counts received requests by CODA Legacy command, regardless of arguments or reply.
    pub fn request_counts(&self) -> BTreeMap<&'static str, u64> {
        self.state.lock().unwrap().request_counts.clone()
    }

    fn count_request(&self, request: &str) {
        let command = match crate::command_parts(request.trim_ascii_end()).0 {
            GET_DEVICE_INFO => GET_DEVICE_INFO,
            "*GET_GAIN" => "*GET_GAIN",
            "*GET_MUTE" => "*GET_MUTE",
            "*SET_GAIN" => "*SET_GAIN",
            "*SET_MUTE" => "*SET_MUTE",
            _ => return,
        };
        *self
            .state
            .lock()
            .unwrap()
            .request_counts
            .entry(command)
            .or_default() += 1;
    }

    pub fn set_gain(&self, channel: u8, tenths_db: i16) -> io::Result<()> {
        let index = channel_index(channel)?;
        if !(-990..=150).contains(&tenths_db) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "gain must be -990 through 150 tenths of a dB",
            ));
        }
        self.state.lock().unwrap().gain[index] = tenths_db;
        Ok(())
    }

    pub fn set_mute(&self, channel: u8, muted: bool) -> io::Result<()> {
        self.state.lock().unwrap().mute[channel_index(channel)?] = muted;
        Ok(())
    }

    /// Prepends a datagram to the next Gain or Mute reply, using the same socket.
    pub fn inject_before_next_read(&self, reply: impl Into<String>) {
        self.state.lock().unwrap().stray_replies.push(reply.into());
    }

    /// Holds the next Gain or Mute reply while the Simulator keeps receiving.
    /// Dropping the release sender discards the held reply.
    pub fn hold_next_read(&self) -> oneshot::Sender<()> {
        let (send, receive) = oneshot::channel();
        self.state.lock().unwrap().release_next_read = Some(receive);
        send
    }

    /// Simulates a dropped SET or an incorrect value stored by the next SET.
    pub fn fault_next_write(&self, fault: WriteFault) {
        self.state.lock().unwrap().next_write_fault = Some(fault);
    }

    fn apply_write(&self, channel: u8, value: NativeValue) {
        let index = usize::from(channel - 1);
        let mut state = self.state.lock().unwrap();
        let value = match (state.next_write_fault.take(), value) {
            (Some(WriteFault::Drop), _) => return,
            (Some(WriteFault::Alter), NativeValue::Gain(gain)) => {
                NativeValue::Gain(if gain == 150 { gain - 1 } else { gain + 1 })
            }
            (Some(WriteFault::Alter), NativeValue::Mute(muted)) => NativeValue::Mute(!muted),
            (None, value) => value,
        };
        match value {
            NativeValue::Gain(gain) => state.gain[index] = gain,
            NativeValue::Mute(muted) => state.mute[index] = muted,
        }
    }

    /// Observes incoming datagrams and outgoing replies, with monotonic timestamps.
    /// A receiver that falls behind the bounded log is told how many packets it missed.
    pub fn subscribe_packets(&self) -> broadcast::Receiver<SimulatorPacket> {
        self.packets.subscribe()
    }

    fn log(&self, direction: PacketDirection, peer: SocketAddr, packet: &[u8]) {
        if self.packets.receiver_count() > 0 {
            let _ = self.packets.send(SimulatorPacket {
                at: Instant::now(),
                direction,
                peer,
                payload: String::from_utf8_lossy(packet).into_owned(),
            });
        }
    }

    fn property_reply(&self, request: &str) -> Option<PropertyReply> {
        let mut state = self.state.lock().unwrap();
        let reply =
            if let Some(channel) = request.strip_prefix("*GET_GAIN=").and_then(query_channel) {
                let gain = state.gain[usize::from(channel - 1)];
                format!("*GAIN={channel},0,{gain}")
            } else {
                let channel = request
                    .strip_prefix("*GET_MUTE=")?
                    .trim_ascii_end()
                    .parse()
                    .ok()?;
                let muted = state.mute[channel_index(channel).ok()?];
                format!("*MUTE={}", u8::from(muted))
            };
        Some(PropertyReply {
            strays: std::mem::take(&mut state.stray_replies),
            payload: reply,
            release: state.release_next_read.take(),
        })
    }

    async fn reply(
        &self,
        transport: &UdpTransport,
        peer: SocketAddr,
        payload: &String,
    ) -> io::Result<()> {
        let bytes = TextLineCodec.encode(payload)?;
        self.log(PacketDirection::Sending, peer, &bytes);
        transport.send_to(&bytes, peer).await?;
        Ok(())
    }
}

fn channel_index(channel: u8) -> io::Result<usize> {
    if !(1..=4).contains(&channel) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "channel must be 1 through 4",
        ));
    }
    Ok(usize::from(channel - 1))
}

impl NativeSimulator {
    pub async fn bind(address: SocketAddrV4, model: String, mac: &str) -> io::Result<Self> {
        if !valid_model(&model) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected a nonempty ASCII model name",
            ));
        }
        let mac = mac
            .parse()
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        let transport = UdpTransport::bind(address).await?;
        Ok(Self {
            transport: Arc::new(transport),
            model,
            mac,
            controls: SimulatorControls {
                state: Arc::default(),
                packets: broadcast::Sender::new(256),
            },
            scan_only: false,
        })
    }

    pub fn controls(&self) -> SimulatorControls {
        self.controls.clone()
    }

    pub fn with_scan_only(mut self, scan_only: bool) -> Self {
        self.scan_only = scan_only;
        self
    }

    pub fn local_addr(&self) -> io::Result<SocketAddrV4> {
        match self.transport.local_addr()? {
            std::net::SocketAddr::V4(address) => Ok(address),
            std::net::SocketAddr::V6(_) => unreachable!("the Simulator binds an IPv4 socket"),
        }
    }

    pub async fn run(self) -> io::Result<()> {
        let mac = self.mac.to_string().replace(':', "");
        let device_info = format!("{DEVICE_INFO_PREFIX}{}_{mac}", self.model);
        let mut codec = TextLineCodec;
        let mut packet = [0; 1024];
        let mut held_replies = JoinSet::new();
        loop {
            let (len, source) = tokio::select! {
                Some(result) = held_replies.join_next(), if !held_replies.is_empty() => {
                    result.map_err(io::Error::other)??;
                    continue;
                }
                received = self.transport.receive_from(&mut packet) => received?,
            };
            let request = &packet[..len];
            let Some(command) = codec.decode(request) else {
                self.controls
                    .log(PacketDirection::Received, source, request);
                continue;
            };
            self.controls.count_request(&command);
            self.controls
                .log(PacketDirection::Received, source, request);
            if command == GET_DEVICE_INFO {
                self.controls
                    .reply(&self.transport, source, &device_info)
                    .await?;
                continue;
            }
            if self.scan_only {
                continue;
            }
            if let Some(reply) = self.controls.property_reply(&command) {
                for stray in reply.strays {
                    self.controls.reply(&self.transport, source, &stray).await?;
                }
                if let Some(release) = reply.release {
                    let transport = Arc::clone(&self.transport);
                    let controls = self.controls();
                    held_replies.spawn(async move {
                        if release.await.is_ok() {
                            controls.reply(&transport, source, &reply.payload).await?;
                        }
                        Ok::<_, io::Error>(())
                    });
                } else {
                    self.controls
                        .reply(&self.transport, source, &reply.payload)
                        .await?;
                }
            } else if let Some((channel, value)) = parse_write(&command) {
                self.controls.apply_write(channel, value);
            }
        }
    }
}

fn parse_write(request: &str) -> Option<(u8, NativeValue)> {
    let (command, arguments) = crate::command_parts(request);
    match command {
        "*SET_GAIN" => {
            parse_gain_write(arguments).map(|(channel, gain)| (channel, NativeValue::Gain(gain)))
        }
        "*SET_MUTE" => {
            parse_mute_write(arguments).map(|(channel, mute)| (channel, NativeValue::Mute(mute)))
        }
        _ => None,
    }
}

fn parse_mute_write(arguments: &str) -> Option<(u8, bool)> {
    let (channel, state) = arguments.trim_ascii_end().split_once(',')?;
    let channel = channel.parse().ok()?;
    channel_index(channel).ok()?;
    match state {
        "0" => Some((channel, false)),
        "1" => Some((channel, true)),
        _ => None,
    }
}

fn parse_gain_write(arguments: &str) -> Option<(u8, i16)> {
    let (channel, gain) = arguments.trim_ascii_end().rsplit_once(',')?;
    let channel = query_channel(channel).filter(|_| channel.ends_with(",0"))?;
    let gain = gain.parse().ok()?;
    (-990..=150).contains(&gain).then_some((channel, gain))
}
