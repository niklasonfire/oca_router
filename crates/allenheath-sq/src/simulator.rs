use std::{
    collections::BTreeMap,
    io,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};

use native_io::{Codec, TcpTransport, Transport};
use tokio::{net::TcpListener, sync::mpsc, task::JoinSet, time::timeout};

use crate::{
    FirmwareGeneration,
    midi::{MidiChannel, MidiCodec, MidiMessage},
    pan::CENTRE_RAW,
    profile::ParameterKind,
    taper::db_to_raw,
};

const SEND_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Clone, Copy)]
pub enum WriteFault {
    /// Leave the previous value in place.
    Drop,
    /// Apply the set but suppress its read-back reply.
    DropReadBack,
    /// Send an earlier surface sample for this address before answering the get.
    PushBeforeReadBack,
}

enum Surface {
    Set(MidiMessage),
    Disconnect(Vec<u8>),
}

struct State {
    addresses: BTreeMap<String, u16>,
    parameters: BTreeMap<u16, (ParameterKind, u16)>,
    clients: BTreeMap<usize, mpsc::UnboundedSender<Surface>>,
    next_connection_bytes: Vec<u8>,
    received_bytes: usize,
    connections: usize,
    peak_connections: usize,
    silent: bool,
    suppress_replies: bool,
    requests: usize,
    unsupported_gets: usize,
    writes: usize,
    next_write_fault: Option<WriteFault>,
    suppress_reply: Option<u16>,
}

#[derive(Clone)]
pub struct SimulatorControls(Arc<Mutex<State>>);

impl SimulatorControls {
    pub fn set_mute(&self, input: u8, muted: bool) -> io::Result<()> {
        self.set(&format!("Input {input}/Mute"), u16::from(muted))
    }

    pub fn set_fader_raw(&self, input: u8, raw: u16) -> io::Result<()> {
        self.set(&format!("Input {input}/Fader"), raw)
    }

    pub fn mute(&self, input: u8) -> io::Result<bool> {
        self.raw(&format!("Input {input}/Mute")).map(|raw| raw == 1)
    }

    pub fn fader_raw(&self, input: u8) -> io::Result<u16> {
        self.raw(&format!("Input {input}/Fader"))
    }

    /// Set a surface value by role path or flat hexadecimal NRPN and push it to clients.
    pub fn set(&self, target: &str, value: u16) -> io::Result<()> {
        let mut state = self.0.lock().unwrap();
        let address = state.address(target)?;
        let (kind, raw) = state.parameters.get_mut(&address).unwrap();
        if !kind.accepts(value) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid NRPN value",
            ));
        }
        *raw = value;
        state.clients.retain(|_, client| {
            client
                .send(Surface::Set(MidiMessage::Set { address, value }))
                .is_ok()
        });
        Ok(())
    }

    /// Read a surface value by role path or flat hexadecimal NRPN.
    pub fn raw(&self, target: &str) -> io::Result<u16> {
        let state = self.0.lock().unwrap();
        let address = state.address(target)?;
        Ok(state.parameters[&address].1)
    }

    pub fn fault_next_write(&self, fault: WriteFault) {
        self.0.lock().unwrap().next_write_fault = Some(fault);
    }

    pub fn connection_count(&self) -> usize {
        self.0.lock().unwrap().connections
    }

    pub fn peak_connection_count(&self) -> usize {
        self.0.lock().unwrap().peak_connections
    }

    /// Suppress all protocol output while leaving the TCP sockets open.
    pub fn set_silent(&self, silent: bool) {
        self.0.lock().unwrap().silent = silent;
    }

    fn is_silent(&self) -> bool {
        self.0.lock().unwrap().silent
    }

    pub fn received_bytes(&self) -> usize {
        self.0.lock().unwrap().received_bytes
    }

    pub fn suppress_get_replies(&self, suppress: bool) {
        self.0.lock().unwrap().suppress_replies = suppress;
    }

    pub fn get_count(&self) -> usize {
        self.0.lock().unwrap().requests
    }

    /// Gets left unanswered because the address is absent from this generation.
    pub fn unsupported_get_count(&self) -> usize {
        self.0.lock().unwrap().unsupported_gets
    }

    pub fn set_count(&self) -> usize {
        self.0.lock().unwrap().writes
    }

    /// Send these bytes before reading any commands on the next connection.
    pub fn send_on_next_connection(&self, bytes: Vec<u8>) {
        self.0.lock().unwrap().next_connection_bytes = bytes;
    }

    /// Optionally send an incomplete MIDI message before closing each client.
    pub fn disconnect_clients(&self, partial: &[u8]) {
        let state = self.0.lock().unwrap();
        for client in state.clients.values() {
            let _ = client.send(Surface::Disconnect(partial.to_vec()));
        }
    }

    fn reply(&self, message: MidiMessage) -> Option<MidiMessage> {
        let mut state = self.0.lock().unwrap();
        if state.silent {
            return None;
        }
        match message {
            MidiMessage::Get { address } => {
                state.requests += 1;
                if state.suppress_replies {
                    return None;
                }
                if state.suppress_reply == Some(address) {
                    state.suppress_reply = None;
                    return None;
                }
                let Some(&(_, value)) = state.parameters.get(&address) else {
                    state.unsupported_gets += 1;
                    return None;
                };
                Some(MidiMessage::Set { address, value })
            }
            MidiMessage::Set { address, value } => {
                state.writes += 1;
                let fault = state.next_write_fault.take();
                if let Some((parameter, existing)) = state.parameters.get_mut(&address)
                    && parameter.accepts(value)
                    && !matches!(fault, Some(WriteFault::Drop))
                {
                    let previous = std::mem::replace(existing, value);
                    match fault {
                        Some(WriteFault::DropReadBack) => state.suppress_reply = Some(address),
                        Some(WriteFault::PushBeforeReadBack) => {
                            return Some(MidiMessage::Set {
                                address,
                                value: previous,
                            });
                        }
                        _ => {}
                    }
                }
                // SQ mute sets have no echo. The simulator waits for a get
                // to report writes for each parameter kind.
                None
            }
            MidiMessage::Raw(_) => None,
        }
    }
}

impl State {
    fn address(&self, target: &str) -> io::Result<u16> {
        self.addresses
            .get(target)
            .copied()
            .or_else(|| u16::from_str_radix(target, 16).ok())
            .filter(|address| self.parameters.contains_key(address))
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("unknown SQ parameter {target:?}"),
                )
            })
    }
}

pub struct NativeSimulator {
    listener: TcpListener,
    controls: SimulatorControls,
    channel: MidiChannel,
}

impl NativeSimulator {
    pub async fn bind(
        address: SocketAddr,
        generation: FirmwareGeneration,
        channel: MidiChannel,
    ) -> io::Result<Self> {
        let mut addresses = BTreeMap::new();
        let mut parameters = BTreeMap::new();
        let mut add = |path, parameter: crate::profile::Parameter| {
            let value = match parameter.kind {
                ParameterKind::Mute => 0,
                ParameterKind::Fader => db_to_raw(0.0),
                ParameterKind::PanBalance => CENTRE_RAW,
                ParameterKind::Assign => 1,
            };
            addresses.insert(path, parameter.address);
            parameters.insert(parameter.address, (parameter.kind, value));
        };
        for strip in generation.strips() {
            for parameter in strip.parameters {
                add(format!("{}/{}", strip.role, parameter.role), parameter);
            }
            if let Some((_, sends)) = strip.sends {
                for send in sends {
                    for parameter in send.parameters {
                        add(
                            format!("{}/Sends/{}/{}", strip.role, send.role, parameter.role),
                            parameter,
                        );
                    }
                }
            }
        }
        Ok(Self {
            listener: TcpListener::bind(address).await?,
            controls: SimulatorControls(Arc::new(Mutex::new(State {
                addresses,
                parameters,
                clients: BTreeMap::new(),
                next_connection_bytes: Vec::new(),
                received_bytes: 0,
                connections: 0,
                peak_connections: 0,
                silent: false,
                suppress_replies: false,
                requests: 0,
                unsupported_gets: 0,
                writes: 0,
                next_write_fault: None,
                suppress_reply: None,
            }))),
            channel,
        })
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    pub fn controls(&self) -> SimulatorControls {
        self.controls.clone()
    }

    pub async fn run(self) -> io::Result<()> {
        let mut clients = JoinSet::new();
        loop {
            tokio::select! {
                accepted = self.listener.accept() => {
                    let stream = TcpTransport::from_stream(accepted?.0)?;
                    let (surface, events) = mpsc::unbounded_channel();
                    let (id, initial) = {
                        let mut state = self.controls.0.lock().unwrap();
                        state.connections += 1;
                        let id = state.connections;
                        state.clients.insert(id, surface);
                        state.peak_connections = state.peak_connections.max(state.clients.len());
                        (id, std::mem::take(&mut state.next_connection_bytes))
                    };
                    let controls = self.controls.clone();
                    let channel = self.channel;
                    clients.spawn(async move {
                        let _ = serve(stream, MidiCodec::new(channel), &controls, events, initial).await;
                        controls.0.lock().unwrap().clients.remove(&id);
                    });
                }
                Some(result) = clients.join_next() => {
                    result.map_err(io::Error::other)?;
                }
            }
        }
    }
}

async fn serve(
    stream: TcpTransport,
    mut codec: MidiCodec,
    controls: &SimulatorControls,
    mut events: mpsc::UnboundedReceiver<Surface>,
    initial: Vec<u8>,
) -> io::Result<()> {
    if !initial.is_empty() && !controls.is_silent() {
        timeout(SEND_TIMEOUT, stream.send(&initial)).await??;
    }
    let mut buffer = [0; 4096];
    loop {
        tokio::select! {
            biased;
            event = events.recv() => match event {
                Some(Surface::Set(message)) if !controls.is_silent() => {
                    let bytes = codec.encode(&message)?;
                    timeout(SEND_TIMEOUT, stream.send(&bytes)).await??;
                }
                Some(Surface::Set(_)) => {}
                Some(Surface::Disconnect(partial)) => {
                    if !controls.is_silent() {
                        timeout(SEND_TIMEOUT, stream.send(&partial)).await??;
                    }
                    return Ok(());
                }
                None => return Ok(()),
            },
            received = stream.receive(&mut buffer) => {
                let len = received?;
                controls.0.lock().unwrap().received_bytes += len;
                for message in codec.decode(&buffer[..len]) {
                    if let Some(reply) = controls.reply(message) {
                        let bytes = codec.encode(&reply)?;
                        timeout(SEND_TIMEOUT, stream.send(&bytes)).await??;
                    }
                }
            }
        }
    }
}
