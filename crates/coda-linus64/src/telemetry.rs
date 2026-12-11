use gateway_core::{
    MAX_PROPERTY_TEXT, ObjectAddress, ProfileObject, PropertyClass, PropertySample, PropertyValue,
};
use serde_json::Value;

use crate::profile::leaf;

pub(crate) const READBACK: &str = "get_readback";
pub(crate) const IDENTITY: &str = "get_device_info";
const READBACK_PREFIX: &str = "readback/";
const IDENTITY_PREFIX: &str = "identity/";

const OUTPUT_METRICS: &[(&str, &str)] = &[
    ("V", "Output Voltage"),
    ("I", "Output Current"),
    ("GRRMS", "RMS Gain Reduction"),
    ("GRPK", "Peak Gain Reduction"),
    ("GR1DYN", "Dynamics 1 Gain Reduction"),
    ("GR2DYN", "Dynamics 2 Gain Reduction"),
    ("GRAMP", "Amplifier Gain Reduction"),
    ("Z", "Load Impedance"),
    ("Zf", "Impedance Frequency"),
];

const DEVICE_METRICS: &[(&str, &str, PropertyClass)] = &[
    ("AMPON", "Amplifier On", PropertyClass::BooleanSensor),
    ("OVERTEMP", "Over Temperature", PropertyClass::BooleanSensor),
    (
        "AVGLIM",
        "Average Limiter Active",
        PropertyClass::BooleanSensor,
    ),
    // Use a display range for the temperature sensor instead of the Float32 limits.
    (
        "TEMP",
        "Temperature",
        PropertyClass::FloatSensor {
            min: -64.0,
            max: 192.0,
        },
    ),
    (
        "SMPS",
        "Power Supply Reading",
        PropertyClass::UNBOUNDED_FLOAT_SENSOR,
    ),
    (
        "SMPS_RAIL",
        "Power Supply Rail",
        PropertyClass::UNBOUNDED_FLOAT_SENSOR,
    ),
    (
        "SMPS_DCERR",
        "Power Supply DC Error",
        PropertyClass::BooleanSensor,
    ),
    ("DANTELOCK", "Dante Lock", PropertyClass::BooleanSensor),
    ("DANTEFS", "Dante Sample Rate", PropertyClass::StringSensor),
    ("ACTIVESOURCE", "Active Source", PropertyClass::StringSensor),
    (
        "PILOTLEVEL",
        "Pilot Level",
        PropertyClass::UNBOUNDED_FLOAT_SENSOR,
    ),
    (
        "PILOTPRESENT",
        "Pilot Present",
        PropertyClass::BooleanSensor,
    ),
    ("GPI0", "GPI 0", PropertyClass::BooleanSensor),
    ("GPI1", "GPI 1", PropertyClass::BooleanSensor),
    ("RLY", "Relay State", PropertyClass::BooleanSensor),
];

const IDENTITY_METRICS: &[(&str, &str)] = &[
    ("hw_addr", "MAC Address"),
    ("model", "Model"),
    ("serial", "Serial Number"),
    ("hw_version", "Hardware Version"),
    ("sw_version", "Software Version"),
    ("desc", "Device Description"),
    ("ip_addr", "IPv4 Address"),
    ("ip_mask", "IPv4 Netmask"),
];

fn device_metrics() -> impl Iterator<Item = (String, String, PropertyClass)> {
    DEVICE_METRICS
        .iter()
        .map(|&(field, role, class)| (field.into(), role.into(), class))
        .chain((1..=8).map(|id| {
            (
                format!("S{id}"),
                format!("Input {id} Level"),
                PropertyClass::UNBOUNDED_FLOAT_SENSOR,
            )
        }))
        .chain((1..=4).flat_map(|id| {
            [
                (
                    format!("AES{id}LOCK"),
                    format!("AES Input {id} Lock"),
                    PropertyClass::BooleanSensor,
                ),
                (
                    format!("AES{id}FS"),
                    format!("AES Input {id} Sample Rate"),
                    PropertyClass::StringSensor,
                ),
                (
                    format!("DANTEACTIVE{id}"),
                    format!("Dante Input {id} Active"),
                    PropertyClass::BooleanSensor,
                ),
            ]
        }))
}

pub(crate) fn device_objects() -> Vec<ProfileObject> {
    device_metrics()
        .enumerate()
        .map(|(index, (field, role, class))| {
            leaf(
                4401 + index as u32,
                role,
                format!("{READBACK_PREFIX}{field}"),
                class,
            )
        })
        .collect()
}

pub(crate) fn channel_objects(channel: u8, ono: u32) -> Vec<ProfileObject> {
    OUTPUT_METRICS
        .iter()
        .enumerate()
        .map(|(index, (field, role))| {
            leaf(
                ono + index as u32,
                *role,
                format!("{READBACK_PREFIX}{field}{channel}"),
                PropertyClass::UNBOUNDED_FLOAT_SENSOR,
            )
        })
        .collect()
}

pub(crate) fn identity_objects() -> Vec<ProfileObject> {
    IDENTITY_METRICS
        .iter()
        .enumerate()
        .map(|(index, (field, role))| {
            leaf(
                4501 + index as u32,
                *role,
                format!("{IDENTITY_PREFIX}{field}"),
                PropertyClass::StringSensor,
            )
        })
        .collect()
}

pub(crate) fn read_key(address: &str) -> Option<&'static str> {
    if address.starts_with(READBACK_PREFIX) {
        Some(READBACK)
    } else if address.starts_with(IDENTITY_PREFIX) {
        Some(IDENTITY)
    } else {
        None
    }
}

pub(crate) fn identity_sample(reply: &Value) -> PropertySample {
    IDENTITY_METRICS
        .iter()
        .map(|&(field, _)| metric(IDENTITY_PREFIX, reply, field, PropertyClass::StringSensor))
        .collect()
}

pub(crate) fn readback_sample(reply: &Value) -> PropertySample {
    device_metrics()
        .map(|(field, _, class)| metric(READBACK_PREFIX, reply, &field, class))
        .chain((1..=crate::profile::OUTPUTS).flat_map(|channel| {
            OUTPUT_METRICS.iter().map(move |(stem, _)| {
                metric(
                    READBACK_PREFIX,
                    reply,
                    &format!("{stem}{channel}"),
                    PropertyClass::UNBOUNDED_FLOAT_SENSOR,
                )
            })
        }))
        .collect()
}

fn metric(
    prefix: &str,
    reply: &Value,
    field: &str,
    class: PropertyClass,
) -> (ObjectAddress, Option<PropertyValue>) {
    let entry = &reply[field];
    let value = match class {
        PropertyClass::FloatSensor { .. } => entry.as_f64().and_then(|value| {
            let number = value as f32;
            number
                .is_finite()
                .then_some(PropertyValue::Float { number })
        }),
        PropertyClass::BooleanSensor => entry
            .as_bool()
            .map(|boolean| PropertyValue::Boolean { boolean }),
        PropertyClass::StringSensor => entry
            .as_str()
            .filter(|text| text.len() <= usize::from(MAX_PROPERTY_TEXT))
            .map(|value| PropertyValue::Text(value.to_owned())),
        _ => unreachable!("readback supports only scalar sensors"),
    };
    (ObjectAddress::new(format!("{prefix}{field}")), value)
}
