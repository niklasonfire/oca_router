use serde_json::{Map, Value};

// The aggregate example includes S5–S8 independently of the four output channels.
const NUMERIC_FIELDS: &[&str] = &[
    "TEMP",
    "SMPS",
    "SMPS_RAIL",
    "PILOTLEVEL",
    "S5",
    "S6",
    "S7",
    "S8",
];
const BOOLEAN_FIELDS: &[&str] = &[
    "OVERTEMP",
    "AVGLIM",
    "SMPS_DCERR",
    "DANTELOCK",
    "PILOTPRESENT",
    "GPI0",
    "GPI1",
    "RLY",
];
const OUTPUT_NUMERIC_FIELDS: &[&str] = &[
    "V", "I", "GRRMS", "GRPK", "GR1DYN", "GR2DYN", "GRAMP", "Z", "Zf", "S",
];

/// Check the documented optional sample fields for a four-output device.
pub(super) fn validate_sample(sample: &Map<String, Value>) -> Result<(), String> {
    for (field, value) in sample {
        let valid = if NUMERIC_FIELDS.contains(&field.as_str())
            || (1..=4).any(|output| {
                OUTPUT_NUMERIC_FIELDS
                    .iter()
                    .any(|stem| *field == format!("{stem}{output}"))
            }) {
            value.is_number()
        } else if BOOLEAN_FIELDS.contains(&field.as_str())
            || (1..=4).any(|channel| {
                *field == format!("AES{channel}LOCK") || *field == format!("DANTEACTIVE{channel}")
            })
        {
            value.is_boolean()
        } else if field == "DANTEFS" || (1..=4).any(|channel| *field == format!("AES{channel}FS")) {
            value.is_string()
        } else {
            false
        };
        if !valid {
            return Err(format!(
                "invalid or unsupported readback fixture field {field:?}"
            ));
        }
    }
    Ok(())
}
