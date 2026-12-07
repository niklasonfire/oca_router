use std::sync::{Arc, LazyLock};

use gateway_core::{
    DeviceProfile, DeviceStatus, ProfileObject, ProfileObjectKind, ProfileProperty, PropertyClass,
};

use crate::{LINUS_CHANNELS, LinusProperty, MAX_GAIN_TENTHS, MIN_GAIN_TENTHS};

pub(crate) const CONTROLLABLE_LINUS_MODELS: [&str; 5] =
    ["LINUS14", "LINUS14D", "LINUS12C", "LINUS10-C", "LINUS5-C"];
const UNCONTROLLABLE_LINUS_MODELS: &[&str] = &["10", "CON"];

static LINUS_PROFILES: LazyLock<[Arc<DeviceProfile>; CONTROLLABLE_LINUS_MODELS.len()]> =
    LazyLock::new(|| CONTROLLABLE_LINUS_MODELS.map(|id| Arc::new(linus_profile(id))));

// The hidden test Adapter uses the same mappings with an unverifiable choice.
static UNVERIFIABLE_PROFILES: LazyLock<[Arc<DeviceProfile>; CONTROLLABLE_LINUS_MODELS.len()]> =
    LazyLock::new(|| {
        CONTROLLABLE_LINUS_MODELS.map(|id| Arc::new(
        linus_profile(id).with_unverifiable_warning(
            "The Device Profile cannot be verified on the wire. With the wrong profile, controls would silently act on different parameters."
        )
    ))
    });

pub(crate) fn lookup(
    model: &str,
    test_without_identity: bool,
) -> Result<Arc<DeviceProfile>, DeviceStatus> {
    // Match model variants with or without a space after LINUS.
    let model = model.trim().to_ascii_uppercase();
    let Some(suffix) = model.strip_prefix("LINUS") else {
        return Err(DeviceStatus::NoDeviceProfile);
    };
    let suffix = suffix.trim_start();
    let profiles = if test_without_identity {
        &UNVERIFIABLE_PROFILES
    } else {
        &LINUS_PROFILES
    };
    if let Some(profile) = profiles
        .iter()
        .find(|profile| profile.id.strip_prefix("LINUS") == Some(suffix))
    {
        Ok(Arc::clone(profile))
    } else if UNCONTROLLABLE_LINUS_MODELS.contains(&suffix) {
        Err(DeviceStatus::NotControllable)
    } else {
        Err(DeviceStatus::NoDeviceProfile)
    }
}

fn linus_profile(id: &str) -> DeviceProfile {
    let objects = (1..=LINUS_CHANNELS)
        .map(|channel| {
            let ono = 4096 + 3 * u32::from(channel - 1);
            ProfileObject {
                ono,
                role: format!("Channel {channel}"),
                kind: ProfileObjectKind::Block(vec![
                    ProfileObject {
                        ono: ono + 1,
                        role: "Gain".into(),
                        kind: ProfileObjectKind::Property(ProfileProperty {
                            address: LinusProperty::Gain(channel).address(),
                            class: PropertyClass::Gain {
                                initial_db: 0.0,
                                min_db: f32::from(MIN_GAIN_TENTHS) / 10.0,
                                max_db: f32::from(MAX_GAIN_TENTHS) / 10.0,
                            },
                        }),
                    },
                    ProfileObject {
                        ono: ono + 2,
                        role: "Mute".into(),
                        kind: ProfileObjectKind::Property(ProfileProperty {
                            address: LinusProperty::Mute(channel).address(),
                            class: PropertyClass::Mute {
                                initially_muted: false,
                            },
                        }),
                    },
                ]),
            }
        })
        .collect();
    DeviceProfile::new(id, "CODA Audio", objects)
        .unwrap_or_else(|error| panic!("invalid LINUS Device Profile {id} ({error})"))
}

#[cfg(test)]
mod tests {
    use gateway_core::{Adapter, ProfileObject, ProfileObjectKind, PropertyClass};

    use crate::CodaLegacy;

    use super::linus_profile;

    #[test]
    fn linus_profiles_preserve_all_object_identities_and_defaults() {
        fn describe(
            objects: &[ProfileObject],
            parent: &str,
            rows: &mut Vec<(u32, String, Option<PropertyClass>)>,
        ) {
            for object in objects {
                let path = format!("{parent}{}", object.role);
                match &object.kind {
                    ProfileObjectKind::Block(children) => {
                        let child_prefix = format!("{path}/");
                        rows.push((object.ono, path, None));
                        describe(children, &child_prefix, rows);
                    }
                    ProfileObjectKind::Property(property) => {
                        rows.push((object.ono, path, Some(property.class)));
                    }
                }
            }
        }

        let gain = Some(PropertyClass::Gain {
            initial_db: 0.0,
            min_db: -99.0,
            max_db: 15.0,
        });
        let mute = Some(PropertyClass::Mute {
            initially_muted: false,
        });
        let expected = [
            (4096, "Channel 1", None),
            (4097, "Channel 1/Gain", gain),
            (4098, "Channel 1/Mute", mute),
            (4099, "Channel 2", None),
            (4100, "Channel 2/Gain", gain),
            (4101, "Channel 2/Mute", mute),
            (4102, "Channel 3", None),
            (4103, "Channel 3/Gain", gain),
            (4104, "Channel 3/Mute", mute),
            (4105, "Channel 4", None),
            (4106, "Channel 4/Gain", gain),
            (4107, "Channel 4/Mute", mute),
        ]
        .map(|(ono, path, class)| (ono, path.to_owned(), class));

        for id in ["LINUS14", "LINUS14D", "LINUS12C", "LINUS10-C", "LINUS5-C"] {
            let profile = linus_profile(id);
            let mut rows = Vec::new();
            describe(profile.objects(), "", &mut rows);
            assert_eq!(rows, expected, "{id}");
        }
    }

    #[test]
    fn linus_profiles_poll_every_control_in_tree_order() {
        let adapter = CodaLegacy::new(Vec::new());
        for id in ["LINUS14", "LINUS14D", "LINUS12C", "LINUS10-C", "LINUS5-C"] {
            let profile = adapter.device_profile(id).unwrap();
            let addresses = adapter.poll_set(&profile);
            let keys: Vec<_> = addresses.iter().map(|address| address.as_str()).collect();
            assert_eq!(
                keys,
                [
                    "Gain(1)", "Mute(1)", "Gain(2)", "Mute(2)", "Gain(3)", "Mute(3)", "Gain(4)",
                    "Mute(4)"
                ],
                "{id}"
            );
        }
    }
}
