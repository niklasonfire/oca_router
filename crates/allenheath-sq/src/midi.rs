use std::{borrow::Cow, io};

use native_io::Codec;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MidiChannel(u8);

impl Default for MidiChannel {
    fn default() -> Self {
        Self(1)
    }
}

impl MidiChannel {
    pub fn new(channel: u8) -> Option<Self> {
        (1..=16).contains(&channel).then_some(Self(channel))
    }

    pub fn number(self) -> u8 {
        self.0
    }

    fn control_change(self) -> u8 {
        0xB0 | (self.0 - 1)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MidiMessage {
    Get { address: u16 },
    Set { address: u16, value: u16 },
    Raw(Vec<u8>),
}

#[derive(Default)]
enum Nrpn {
    #[default]
    Idle,
    CoarseAddress(u8),
    Address(u16),
    CoarseValue(u16, u8),
}

pub struct MidiCodec {
    channel: MidiChannel,
    status: u8,
    data: [u8; 2],
    used: usize,
    in_sysex: bool,
    nrpn: Nrpn,
}

impl MidiCodec {
    pub fn new(channel: MidiChannel) -> Self {
        Self {
            channel,
            status: 0,
            data: [0; 2],
            used: 0,
            in_sysex: false,
            nrpn: Nrpn::Idle,
        }
    }

    fn consume(&mut self, byte: u8) -> Option<MidiMessage> {
        // Realtime bytes can interrupt even a two-byte MIDI message or SysEx.
        if byte >= 0xF8 {
            return None;
        }
        if self.in_sysex && byte < 0x80 {
            return None;
        }
        if byte >= 0x80 {
            self.used = 0;
            self.in_sysex = byte == 0xF0;
            self.status = byte;
            return None;
        }
        let count = match self.status {
            0x80..=0xBF | 0xE0..=0xEF | 0xF2 => 2,
            0xC0..=0xDF | 0xF1 | 0xF3 => 1,
            _ => return None,
        };
        self.data[self.used] = byte;
        self.used += 1;
        if self.used != count {
            return None;
        }
        self.used = 0;
        if self.status == self.channel.control_change() {
            let [controller, value] = self.data;
            return self.control_change(controller, value);
        }
        if self.status >= 0xF0 {
            self.status = 0;
        }
        None
    }

    fn control_change(&mut self, controller: u8, value: u8) -> Option<MidiMessage> {
        let next = match (controller, &self.nrpn) {
            (0x63, _) => Nrpn::CoarseAddress(value),
            (0x62, Nrpn::CoarseAddress(msb)) => Nrpn::Address(join(*msb, value)),
            (0x06, Nrpn::Address(address)) => Nrpn::CoarseValue(*address, value),
            (0x26, Nrpn::CoarseValue(address, msb)) => {
                let message = MidiMessage::Set {
                    address: *address,
                    value: join(*msb, value),
                };
                self.nrpn = Nrpn::Idle;
                return Some(message);
            }
            (0x60, Nrpn::Address(address)) if value == 0x7F => {
                let message = MidiMessage::Get { address: *address };
                self.nrpn = Nrpn::Idle;
                return Some(message);
            }
            (0x62 | 0x06 | 0x26 | 0x60 | 0x61 | 0x64 | 0x65 | 0x79, _) => Nrpn::Idle,
            _ => return None,
        };
        self.nrpn = next;
        None
    }
}

fn join(msb: u8, lsb: u8) -> u16 {
    u16::from(msb) * 128 + u16::from(lsb)
}

fn split(raw: u16) -> io::Result<[u8; 2]> {
    if raw > 0x3FFF {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "NRPN must fit in 14 bits",
        ));
    }
    Ok([(raw >> 7) as u8, (raw & 0x7F) as u8])
}

impl Codec for MidiCodec {
    type Message = MidiMessage;
    type Messages = Vec<MidiMessage>;

    fn encode<'a>(&self, message: &'a MidiMessage) -> io::Result<Cow<'a, [u8]>> {
        let status = self.channel.control_change();
        let address = match message {
            MidiMessage::Raw(bytes) => return Ok(Cow::Borrowed(bytes)),
            MidiMessage::Get { address } | MidiMessage::Set { address, .. } => *address,
        };
        let [msb, lsb] = split(address)?;
        let mut bytes = vec![status, 0x63, msb, status, 0x62, lsb];
        match message {
            MidiMessage::Get { .. } => bytes.extend([status, 0x60, 0x7F]),
            MidiMessage::Set { value, .. } => {
                let [msb, lsb] = split(*value)?;
                bytes.extend([status, 0x06, msb, status, 0x26, lsb]);
            }
            MidiMessage::Raw(_) => unreachable!(),
        }
        Ok(Cow::Owned(bytes))
    }

    fn decode(&mut self, bytes: &[u8]) -> Vec<MidiMessage> {
        bytes
            .iter()
            .filter_map(|&byte| self.consume(byte))
            .collect()
    }

    fn parse_native_command(&self, text: &str) -> io::Result<MidiMessage> {
        let digits: Vec<_> = text.chars().filter(|c| !c.is_ascii_whitespace()).collect();
        let invalid = || {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "MIDI hex must contain complete byte pairs (0–9, A–F)",
            )
        };
        if digits.is_empty() || digits.len() % 2 != 0 {
            return Err(invalid());
        }
        let bytes = digits
            .chunks_exact(2)
            .map(|pair| {
                let high = pair[0].to_digit(16).ok_or_else(invalid)?;
                let low = pair[1].to_digit(16).ok_or_else(invalid)?;
                Ok((high * 16 + low) as u8)
            })
            .collect::<io::Result<_>>()?;
        Ok(MidiMessage::Raw(bytes))
    }

    fn render_native_reply(&self, message: MidiMessage) -> String {
        self.encode(&message)
            .map(|bytes| {
                bytes
                    .iter()
                    .map(|b| format!("{b:02X}"))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default()
    }
}
