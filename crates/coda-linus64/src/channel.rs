use std::io;

use gateway_core::{ObjectAddress, PropertyValue};
use serde_json::Value;

use crate::{
    invalid_reply,
    profile::{MAX_GAIN_DB, MIN_GAIN_DB, OUTPUTS},
};

pub(crate) struct ChannelProperty {
    pub channel: u8,
    pub kind: ChannelKind,
}

impl ChannelProperty {
    pub fn from_address(address: &ObjectAddress) -> io::Result<Self> {
        let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "invalid LINUS6.4 address");
        let (kind, channel) = address.as_str().split_once('/').ok_or_else(invalid)?;
        let channel = channel
            .parse()
            .ok()
            .filter(|channel| (1..=OUTPUTS).contains(channel))
            .ok_or_else(invalid)?;
        let kind = match kind {
            "gain" => ChannelKind::Gain,
            "mute" => ChannelKind::Mute,
            _ => return Err(invalid()),
        };
        Ok(Self { channel, kind })
    }

    pub fn matches(&self, command: &str, reply: &Value) -> bool {
        reply["command"].as_str() == Some(command)
            && reply["channel"].as_u64() == Some(u64::from(self.channel))
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ChannelKind {
    Gain,
    Mute,
}

impl ChannelKind {
    pub fn read_command(self) -> &'static str {
        match self {
            Self::Gain => "get_channel_gain",
            Self::Mute => "get_channel_mute",
        }
    }

    pub fn decode(self, reply: &Value) -> io::Result<ChannelValue> {
        if reply["status"].as_str() != Some("OK") {
            return Err(invalid_reply(format!(
                "LINUS6.4 reply has no OK status: {reply}"
            )));
        }
        match self {
            Self::Gain => reply["gain"]
                .as_f64()
                .filter(|db| (f64::from(MIN_GAIN_DB)..=f64::from(MAX_GAIN_DB)).contains(db))
                .map(ChannelValue::Gain)
                .ok_or_else(|| invalid_reply("LINUS6.4 reply has no valid gain in dB")),
            Self::Mute => reply["mute"]
                .as_bool()
                .map(ChannelValue::Mute)
                .ok_or_else(|| invalid_reply("LINUS6.4 reply has no boolean mute")),
        }
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum ChannelValue {
    Gain(f64),
    Mute(bool),
}

impl ChannelValue {
    pub fn sample(self) -> PropertyValue {
        match self {
            Self::Gain(db) => PropertyValue::Gain(db as f32),
            Self::Mute(muted) => PropertyValue::Mute(muted),
        }
    }
}
