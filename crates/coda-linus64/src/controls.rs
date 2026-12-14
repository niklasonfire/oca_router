use std::io;

use gateway_core::{MAX_PROPERTY_TEXT, ObjectAddress, PropertyClass, PropertyValue};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    invalid_reply,
    operations::WireRequest,
    profile::{MAX_CHANNEL_DELAY_SECONDS, OUTPUTS},
};

// Tested V4.8 operating windows, not DSP limits. The firmware even echoes
// negative frequencies and timers. See the hardware range report.
pub(crate) const MAX_TIMER_MS: u32 = 65_536;
pub(crate) const MAX_FREQ_HZ: f32 = 96_000.0;
pub(crate) const MIN_THRESHOLD_DBFS: f32 = -144.0;
pub(crate) const MAX_THRESHOLD_DBFS: f32 = 12.0;

pub(crate) const PILOT_TIMER: PropertyClass = PropertyClass::Delay {
    max_seconds: MAX_TIMER_MS as f32 / 1000.0,
};
pub(crate) const FREQUENCY: PropertyClass = PropertyClass::Frequency {
    min_hz: 0.0,
    max_hz: MAX_FREQ_HZ,
};
pub(crate) const THRESHOLD: PropertyClass = PropertyClass::FloatActuator {
    min: MIN_THRESHOLD_DBFS,
    max: MAX_THRESHOLD_DBFS,
};
#[derive(Clone, Copy)]
pub(crate) enum Control {
    Delay(u8),
    PilotFrequency,
    PilotThreshold,
    PilotOffTime,
    PilotOnTime,
    ImpedancePoints(u8),
    FallbackActive,
    FallbackTime,
    Bridge12,
    Bridge34,
}

impl Control {
    pub fn from_address(address: &ObjectAddress) -> Option<Self> {
        Some(match address.as_str() {
            "pilot-frequency" => Self::PilotFrequency,
            "pilot-threshold" => Self::PilotThreshold,
            "pilot-off-time" => Self::PilotOffTime,
            "pilot-on-time" => Self::PilotOnTime,
            "fallback-active" => Self::FallbackActive,
            "fallback-time" => Self::FallbackTime,
            "bridge-12" => Self::Bridge12,
            "bridge-34" => Self::Bridge34,
            value => {
                let (kind, channel) = value.split_once('/')?;
                let channel = channel
                    .parse()
                    .ok()
                    .filter(|channel| (1..=OUTPUTS).contains(channel))?;
                match kind {
                    "delay" => Self::Delay(channel),
                    "impedance-points" => Self::ImpedancePoints(channel),
                    _ => return None,
                }
            }
        })
    }

    fn channel(self) -> Option<u8> {
        match self {
            Self::Delay(channel) | Self::ImpedancePoints(channel) => Some(channel),
            _ => None,
        }
    }

    fn read_fields(self) -> (&'static str, &'static str) {
        match self {
            Self::Delay(_) => ("get_channel_delay", "delay"),
            Self::PilotFrequency => ("get_pilot_freq", "pilot_freq"),
            Self::PilotThreshold => ("get_pilot_threshold", "pilot_threshold"),
            Self::PilotOffTime => ("get_pilot_timer_edge_down", "pilot_timer_edge_down"),
            Self::PilotOnTime => ("get_pilot_timer_edge_up", "pilot_timer_edge_up"),
            Self::ImpedancePoints(_) => {
                ("get_channel_impedance_points_list", "impedance_points_list")
            }
            Self::FallbackActive => ("get_fall_back_active", "fall_back_active"),
            Self::FallbackTime => ("get_fall_back_time", "fall_back_time"),
            Self::Bridge12 => ("get_bridge_mode_12", "bridge_mode_12"),
            Self::Bridge34 => ("get_bridge_mode_34", "bridge_mode_34"),
        }
    }

    fn write_fields(self) -> Option<(&'static str, &'static str)> {
        Some(match self {
            Self::Delay(_) => ("set_channel_delay", "delay"),
            Self::PilotFrequency => ("set_pilot_freq", "freq"),
            Self::PilotThreshold => ("set_pilot_threshold", "threshold"),
            Self::PilotOffTime => ("set_pilot_timer_edge_down", "time"),
            Self::PilotOnTime => ("set_pilot_timer_edge_up", "time"),
            Self::ImpedancePoints(_) => {
                ("set_channel_impedance_points_list", "impedance_points_list")
            }
            _ => return None,
        })
    }

    pub fn read(self) -> (WireRequest, &'static str) {
        let (command, field) = self.read_fields();
        (WireRequest::new(command, self.channel()), field)
    }

    pub fn write(self, value: &PropertyValue<f64>) -> io::Result<(WireRequest, &'static str)> {
        let (command, field) = self
            .write_fields()
            .ok_or_else(|| invalid("Property is read-only"))?;
        let native = match (self, value) {
            (Self::ImpedancePoints(_), PropertyValue::Json { json }) => {
                let points = json!(points(json).map_err(invalid)?);
                if !fits_json_property(&points) {
                    return Err(invalid(
                        "Impedance points exceed the JSON property's size limit",
                    ));
                }
                points
            }
            (_, PropertyValue::Float { number }) if self.valid_number(*number) => {
                let native = number * self.scale();
                if matches!(self, Self::PilotOffTime | Self::PilotOnTime) {
                    // V4.8 truncates fractional milliseconds. Allow one ULP for
                    // decimal inputs such as 1.001 s that scale just below 1001.
                    json!(native.next_up().trunc())
                } else {
                    json!(native)
                }
            }
            _ => return Err(invalid("Invalid LINUS6.4 property value")),
        };
        let mut request = WireRequest::new(command, self.channel());
        request.body[field] = native;
        Ok((request, field))
    }

    pub fn decode(self, value: &Value) -> io::Result<PropertyValue> {
        let invalid = || {
            invalid_reply(format!(
                "Invalid {} in LINUS6.4 reply",
                self.read_fields().1
            ))
        };
        match self {
            Self::ImpedancePoints(_) => {
                let points = points(value).map_err(|_| invalid())?;
                let json = json!(points);
                if !fits_json_property(&json) {
                    return Err(invalid_reply(
                        "Impedance points exceed the JSON property's size limit",
                    ));
                }
                Ok(PropertyValue::Json { json })
            }
            Self::FallbackActive | Self::Bridge12 | Self::Bridge34 => value
                .as_bool()
                .map(|boolean| PropertyValue::Boolean { boolean })
                .ok_or_else(invalid),
            _ => value
                .as_f64()
                .map(|value| value / self.scale())
                .filter(|value| self.valid_number(*value))
                .map(|number| PropertyValue::Float {
                    number: number as f32,
                })
                .ok_or_else(invalid),
        }
    }

    pub fn verify(self, requested: &Value, acknowledged: &Value) -> io::Result<PropertyValue> {
        let actual = self.decode(acknowledged)?;
        // A numeric ACK must represent the same OCA Float32 after conversion to
        // the property's units. Structured lists still compare every point.
        if actual != self.decode(requested)? {
            return Err(invalid_reply("LINUS6.4 acknowledged a different setting"));
        }
        Ok(actual)
    }

    fn scale(self) -> f64 {
        match self {
            Self::Delay(_) | Self::PilotOffTime | Self::PilotOnTime => 1000.0,
            _ => 1.0,
        }
    }

    fn valid_number(self, number: f64) -> bool {
        number.is_finite()
            && (number as f32).is_finite()
            && match self {
                Self::Delay(_) => (0.0..=f64::from(MAX_CHANNEL_DELAY_SECONDS)).contains(&number),
                Self::PilotOffTime | Self::PilotOnTime => {
                    (0.0..=f64::from(MAX_TIMER_MS) / 1000.0).contains(&number)
                }
                Self::PilotFrequency => (0.0..=f64::from(MAX_FREQ_HZ)).contains(&number),
                Self::PilotThreshold => (f64::from(MIN_THRESHOLD_DBFS)
                    ..=f64::from(MAX_THRESHOLD_DBFS))
                    .contains(&number),
                _ => true,
            }
    }
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct ImpedancePoint {
    freq: f64,
    min: f64,
    max: f64,
    level: f64,
}

fn points(value: &Value) -> Result<Vec<ImpedancePoint>, &'static str> {
    let points: Vec<ImpedancePoint> = serde_json::from_value(value.clone())
        .map_err(|_| "Expected an array of {freq,min,max,level} impedance points")?;
    if points.iter().any(|point| {
        ![point.freq, point.min, point.max, point.level]
            .into_iter()
            .all(f64::is_finite)
            || point.freq <= 0.0
            || point.min < 0.0
            || point.max < point.min
            || point.level < 0.0
    }) {
        return Err("Invalid impedance frequency, bounds or level in volts");
    }
    Ok(points)
}

pub(crate) fn fits_json_property(value: &Value) -> bool {
    value.to_string().len() <= usize::from(MAX_PROPERTY_TEXT)
}

pub(crate) fn same_number(expected: f64, actual: f64) -> bool {
    (expected - actual).abs() <= 4.0 * f64::EPSILON * expected.abs().max(actual.abs())
}

pub(crate) fn invalid(detail: impl ToString) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, detail.to_string())
}
