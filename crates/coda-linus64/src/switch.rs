use std::io;

use gateway_core::{
    ObjectAddress, ProfileObject, ProfileObjectKind, ProfileProperty, PropertyClass,
    PropertySample, PropertyValue,
};
use serde_json::{Value, json};

use crate::{CodaLinus64, invalid_reply, operations::WireRequest, profile::OUTPUTS};

const ENABLE_POSITIONS: &[&str] = &["Disabled", "Enabled"];
const PILOT_POSITIONS: &[&str] = &[
    "Analog 1", "Analog 2", "Analog 3", "Analog 4", "LiNET 1", "LiNET 2", "LiNET 3", "LiNET 4",
    "LiNET 5", "LiNET 6", "LiNET 7", "LiNET 8",
];
pub(crate) const PILOT_SOURCES: [u64; 12] = [1, 2, 3, 4, 101, 102, 103, 104, 105, 106, 107, 108];

#[derive(Clone, Copy)]
pub(crate) enum SwitchProperty {
    Standby,
    Fallback,
    PilotSource,
    SineMeasurement(u8),
}

impl SwitchProperty {
    pub fn from_address(address: &ObjectAddress) -> Option<Self> {
        match address.as_str() {
            "standby" => Some(Self::Standby),
            "fallback" => Some(Self::Fallback),
            "pilot-source" => Some(Self::PilotSource),
            address => {
                let channel = address.strip_prefix("sine-measurement/")?.parse().ok()?;
                (1..=OUTPUTS)
                    .contains(&channel)
                    .then_some(Self::SineMeasurement(channel))
            }
        }
    }

    pub fn object(self, ono: u32) -> ProfileObject {
        let (role, address, positions) = match self {
            Self::Standby => ("Standby", "standby".into(), &["Operating", "Standby"][..]),
            Self::Fallback => ("Fallback Enable", "fallback".into(), ENABLE_POSITIONS),
            Self::PilotSource => ("Pilot Source", "pilot-source".into(), PILOT_POSITIONS),
            Self::SineMeasurement(channel) => (
                "Sine Impedance Measurement",
                format!("sine-measurement/{channel}"),
                ENABLE_POSITIONS,
            ),
        };
        ProfileObject {
            ono,
            role: role.into(),
            kind: ProfileObjectKind::Property(ProfileProperty {
                address: ObjectAddress::new(address),
                class: PropertyClass::Switch {
                    positions,
                    initial_position: 1,
                },
            }),
        }
    }

    fn wire_fields(self, write: bool) -> (&'static str, &'static str) {
        match (self, write) {
            (Self::Standby, false) => ("get_standby", "standby"),
            (Self::Standby, true) => ("set_standby", "standby"),
            (Self::Fallback, false) => ("get_fall_back_enabled", "fall_back_enabled"),
            (Self::Fallback, true) => ("set_fall_back_enabled", "enabled"),
            (Self::PilotSource, false) => ("get_pilot_source", "pilot_source"),
            (Self::PilotSource, true) => ("set_pilot_source", "source"),
            (Self::SineMeasurement(_), false) => (
                "get_channel_sine_impedance_measurement_enable",
                "impedance_sine_measurement_enable",
            ),
            (Self::SineMeasurement(_), true) => {
                ("set_channel_sine_impedance_measurement_enable", "enable")
            }
        }
    }

    pub fn request(self, setting: Option<u16>) -> io::Result<Value> {
        let (command, _) = self.wire_fields(setting.is_some());
        let mut request = json!({"command": command});
        if let Self::SineMeasurement(channel) = self {
            request["channel"] = json!(channel);
        }
        if let Some(position) = setting {
            let invalid = || {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid LINUS6.4 switch position",
                )
            };
            if matches!(self, Self::PilotSource) {
                let index = usize::from(position.checked_sub(1).ok_or_else(invalid)?);
                request["source"] = json!(PILOT_SOURCES.get(index).ok_or_else(invalid)?);
            } else {
                request["enable"] = match position {
                    1 => json!(false),
                    2 => json!(true),
                    _ => return Err(invalid()),
                };
            }
        }
        Ok(request)
    }

    pub fn match_reply(self, write: bool, reply: &Value) -> Option<io::Result<u16>> {
        let (command, field) = self.wire_fields(write);
        if reply["command"].as_str() != Some(command) {
            return None;
        }
        if let Self::SineMeasurement(channel) = self
            && reply["channel"].as_u64() != Some(u64::from(channel))
        {
            return None;
        }
        if reply["status"].as_str() != Some("OK") {
            return Some(Err(invalid_reply(format!(
                "LINUS6.4 reply has no OK status: {reply}"
            ))));
        }
        let position = if matches!(self, Self::PilotSource) {
            reply[field]
                .as_u64()
                .and_then(|source| PILOT_SOURCES.iter().position(|&id| id == source))
                .map(|index| (index + 1) as u16)
        } else {
            reply[field]
                .as_bool()
                .map(|enabled| if enabled { 2 } else { 1 })
        };
        Some(position.ok_or_else(|| {
            invalid_reply(format!("LINUS6.4 reply has no supported {field}: {reply}"))
        }))
    }

    pub fn setting(value: PropertyValue<f64>) -> io::Result<u16> {
        match value {
            PropertyValue::Switch { switch } => Ok(switch),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "setting does not match LINUS6.4 switch",
            )),
        }
    }
}

fn known_source(id: u64) -> bool {
    PILOT_SOURCES.contains(&id) || (301..=308).contains(&id)
}

pub(crate) fn pilot_source_sample(id: u64) -> PropertySample {
    let position = PILOT_SOURCES
        .iter()
        .position(|&source| source == id)
        .map(|index| PropertyValue::Switch {
            switch: (index + 1) as u16,
        });
    let number = known_source(id).then_some(PropertyValue::Float { number: id as f32 });
    PropertySample::from([
        (ObjectAddress::new("pilot-source"), position),
        (ObjectAddress::new("pilot-source-id"), number),
    ])
}

impl CodaLinus64 {
    pub(crate) async fn verify_dante_input(
        &self,
        exchange: &mut crate::LinusExchange,
    ) -> io::Result<()> {
        let current = self
            .domain_request(exchange, &WireRequest::new("get_pilot_source", None))
            .await?;
        if current["pilot_source"]
            .as_u64()
            .is_some_and(|id| (301..=308).contains(&id))
        {
            return Ok(());
        }
        let sample = self
            .domain_request(exchange, &WireRequest::new("get_readback", None))
            .await?;
        // Plain LINUS6.4 and LINUS6.4-iD can report the same model name.
        let dante_active = sample["DANTELOCK"].as_bool() == Some(true)
            || (1..=4).any(|id| sample[format!("DANTEACTIVE{id}")].as_bool() == Some(true));
        if !dante_active {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Device has not established Dante input availability",
            ));
        }
        Ok(())
    }
}
