use std::sync::{Arc, LazyLock};

use gateway_core::{
    DeviceProfile, ObjectAddress, ProfileObject, ProfileObjectKind, ProfileProperty, PropertyClass,
};

use crate::{
    controls::{FREQUENCY, PILOT_TIMER, THRESHOLD},
    operations::{ALL_MUTE_STATE, SNAPSHOT_CATALOGUE, SNAPSHOT_CONFORMS, SNAPSHOT_LAST},
    switch::SwitchProperty,
    telemetry,
};

pub(crate) const MODEL: &str = "LINUS6.4";
pub(crate) const OUTPUTS: u8 = 4;
pub(crate) const MAX_CHANNEL_DELAY_SECONDS: f32 = 0.25;
// Channel limits verified by SET and GET on LINUS6.4 V4.8.
pub(crate) const MIN_GAIN_DB: f32 = -99.0;
pub(crate) const MAX_GAIN_DB: f32 = 15.0;
pub(crate) const GAIN_STEPS_PER_DB: f64 = 10.0;

pub(crate) static PROFILE: LazyLock<Arc<DeviceProfile>> = LazyLock::new(|| {
    use PropertyClass::{BooleanSensor, JsonAction, JsonActuator, JsonSensor, StringSensor};
    let mut objects: Vec<_> = (1..=OUTPUTS)
        .map(|channel| {
            let ono = 4096 + 3 * u32::from(channel - 1);
            let added = 4200 + 20 * u32::from(channel - 1);
            let mut controls = vec![
                leaf(
                    ono + 1,
                    "Gain",
                    format!("gain/{channel}"),
                    PropertyClass::Gain {
                        initial_db: 0.0,
                        min_db: MIN_GAIN_DB,
                        max_db: MAX_GAIN_DB,
                    },
                ),
                leaf(
                    ono + 2,
                    "Mute",
                    format!("mute/{channel}"),
                    PropertyClass::Mute {
                        initially_muted: false,
                    },
                ),
                SwitchProperty::SineMeasurement(channel).object(4112 + u32::from(channel)),
                leaf(
                    added,
                    "Delay",
                    format!("delay/{channel}"),
                    PropertyClass::Delay {
                        max_seconds: MAX_CHANNEL_DELAY_SECONDS,
                    },
                ),
                leaf(
                    added + 1,
                    "Adjust Gain",
                    format!("adjust-gain/{channel}"),
                    JsonAction,
                ),
                leaf(
                    added + 2,
                    "Impedance Points",
                    format!("impedance-points/{channel}"),
                    JsonActuator,
                ),
            ];
            controls.push(block(
                added + 3,
                "Telemetry",
                telemetry::channel_objects(channel, added + 4),
            ));
            block(ono, format!("Channel {channel}"), controls)
        })
        .collect();
    objects.extend([
        SwitchProperty::Standby.object(4108),
        SwitchProperty::Fallback.object(4109),
        SwitchProperty::PilotSource.object(4110),
        leaf(4300, "All Channel Mute State", ALL_MUTE_STATE, StringSensor),
        leaf(4301, "Mute All Channels", "mute-all", JsonAction),
        leaf(4302, "Fallback Active", "fallback-active", BooleanSensor),
        leaf(
            4303,
            "Fallback Time",
            "fallback-time",
            PropertyClass::FloatSensor {
                min: 0.0,
                max: 65_536.0,
            },
        ),
        leaf(4304, "Select Primary Source", "select-primary", JsonAction),
        leaf(
            4305,
            "Select Secondary Source",
            "select-secondary",
            JsonAction,
        ),
        leaf(4306, "Identify", "identify", JsonAction),
        leaf(4307, "Clear Group", "clear-group", JsonAction),
        leaf(4308, "Bridge 1-2 Active", "bridge-12", BooleanSensor),
        leaf(4309, "Bridge 3-4 Active", "bridge-34", BooleanSensor),
        leaf(4310, "Apply Static IPv4", "apply-static-ipv4", JsonAction),
        block(
            4320,
            "Snapshots",
            vec![
                leaf(4321, "Catalogue", SNAPSHOT_CATALOGUE, JsonSensor),
                leaf(4322, "Last Loaded Path", SNAPSHOT_LAST, StringSensor),
                leaf(
                    4323,
                    "Running State Conforms",
                    SNAPSHOT_CONFORMS,
                    BooleanSensor,
                ),
                leaf(4324, "Recall", "recall-snapshot", JsonAction),
            ],
        ),
        block(
            4330,
            "Pilot Detector",
            vec![
                leaf(4331, "Frequency", "pilot-frequency", FREQUENCY),
                leaf(4332, "Threshold dBFS", "pilot-threshold", THRESHOLD),
                leaf(4333, "Off Time", "pilot-off-time", PILOT_TIMER),
                leaf(4334, "On Time", "pilot-on-time", PILOT_TIMER),
                leaf(
                    4335,
                    "Source ID",
                    "pilot-source-id",
                    PropertyClass::FloatSensor {
                        min: 1.0,
                        max: 308.0,
                    },
                ),
                leaf(
                    4336,
                    "Select Dante Source",
                    "select-dante-source",
                    JsonAction,
                ),
            ],
        ),
        block(4400, "Telemetry", telemetry::device_objects()),
        block(4500, "Identity", telemetry::identity_objects()),
    ]);
    Arc::new(DeviceProfile::new(MODEL, "CODA Audio", objects).expect("valid LINUS6.4 profile"))
});

pub(crate) fn leaf(
    ono: u32,
    role: impl Into<String>,
    address: impl Into<Arc<str>>,
    class: PropertyClass,
) -> ProfileObject {
    ProfileObject {
        ono,
        role: role.into(),
        kind: ProfileObjectKind::Property(ProfileProperty {
            address: ObjectAddress::new(address),
            class,
        }),
    }
}

fn block(ono: u32, role: impl Into<String>, objects: Vec<ProfileObject>) -> ProfileObject {
    ProfileObject {
        ono,
        role: role.into(),
        kind: ProfileObjectKind::Block(objects),
    }
}
