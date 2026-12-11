use std::{collections::BTreeSet, fmt, sync::Arc};

use crate::{AdapterSettings, PropertySetting, PropertyValue, ProxyError};

/// A key with a stable meaning within an Adapter. The Gateway stores, compares,
/// and logs it. Its contents are interpreted by the Adapter.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ObjectAddress(Arc<str>);

impl ObjectAddress {
    pub fn new(key: impl Into<Arc<str>>) -> Self {
        Self(key.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ObjectAddress {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(self.as_str())
    }
}

/// Per-model data used to construct the Proxy Device under its root block.
pub struct DeviceProfile {
    pub id: String,
    pub manufacturer: String,
    profile_warning: Option<String>,
    setting_defaults: AdapterSettings,
    objects: Vec<ProfileObject>,
}

#[derive(Debug, Eq, PartialEq)]
pub enum DeviceProfileError {
    DuplicateObjectNumber(u32),
    DuplicateAddress(ObjectAddress),
}

impl fmt::Display for DeviceProfileError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateObjectNumber(ono) => {
                write!(out, "duplicate ONo {ono} in Device Profile")
            }
            Self::DuplicateAddress(address) => {
                write!(
                    out,
                    "duplicate object address \"{address}\" in Device Profile"
                )
            }
        }
    }
}

impl std::error::Error for DeviceProfileError {}

impl DeviceProfile {
    /// Constructs a Device Profile with unique ONos and controllable addresses.
    pub fn new(
        id: impl Into<String>,
        manufacturer: impl Into<String>,
        objects: Vec<ProfileObject>,
    ) -> Result<Self, DeviceProfileError> {
        validate_objects(&objects, &mut BTreeSet::new(), &mut BTreeSet::new())?;
        Ok(Self {
            id: id.into(),
            manufacturer: manufacturer.into(),
            profile_warning: None,
            setting_defaults: AdapterSettings::new(),
            objects,
        })
    }

    pub fn with_unverifiable_warning(mut self, warning: impl Into<String>) -> Self {
        self.profile_warning = Some(warning.into());
        self
    }

    /// Expose effective defaults without persisting an explicit choice on behalf of the user.
    pub fn with_setting_defaults(mut self, defaults: AdapterSettings) -> Self {
        self.setting_defaults = defaults;
        self
    }

    pub(super) fn effective_settings(&self, configured: &AdapterSettings) -> AdapterSettings {
        let mut settings = self.setting_defaults.clone();
        settings.extend(configured.clone());
        settings
    }

    pub fn profile_warning(&self) -> Option<&str> {
        self.profile_warning.as_deref()
    }

    pub fn objects(&self) -> &[ProfileObject] {
        &self.objects
    }

    /// Readable native addresses in tree order. Action readback is local.
    pub fn polled_addresses(&self) -> Vec<ObjectAddress> {
        self.addresses_matching(|class| !class.is_action())
    }

    /// Mapped addresses in tree order.
    pub fn addresses(&self) -> Vec<ObjectAddress> {
        self.addresses_matching(|_| true)
    }

    fn addresses_matching(&self, include: fn(PropertyClass) -> bool) -> Vec<ObjectAddress> {
        fn collect(
            objects: &[ProfileObject],
            include: fn(PropertyClass) -> bool,
            addresses: &mut Vec<ObjectAddress>,
        ) {
            for object in objects {
                match &object.kind {
                    ProfileObjectKind::Block(children) => collect(children, include, addresses),
                    ProfileObjectKind::Property(property) if include(property.class) => {
                        addresses.push(property.address.clone());
                    }
                    ProfileObjectKind::Property(_) => {}
                }
            }
        }

        let mut addresses = Vec::new();
        collect(&self.objects, include, &mut addresses);
        addresses
    }
}

fn validate_objects<'a>(
    objects: &'a [ProfileObject],
    numbers: &mut BTreeSet<u32>,
    addresses: &mut BTreeSet<&'a ObjectAddress>,
) -> Result<(), DeviceProfileError> {
    for object in objects {
        if !numbers.insert(object.ono) {
            return Err(DeviceProfileError::DuplicateObjectNumber(object.ono));
        }
        match &object.kind {
            ProfileObjectKind::Block(children) => validate_objects(children, numbers, addresses)?,
            ProfileObjectKind::Property(property) => {
                if !addresses.insert(&property.address) {
                    return Err(DeviceProfileError::DuplicateAddress(
                        property.address.clone(),
                    ));
                }
            }
        }
    }
    Ok(())
}

pub struct ProfileObject {
    pub ono: u32,
    pub role: String,
    pub kind: ProfileObjectKind,
}

pub enum ProfileObjectKind {
    Block(Vec<ProfileObject>),
    Property(ProfileProperty),
}

#[derive(Clone)]
pub struct ProfileProperty {
    pub address: ObjectAddress,
    pub class: PropertyClass,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PropertyClass {
    Gain {
        initial_db: f32,
        min_db: f32,
        max_db: f32,
    },
    Mute {
        initially_muted: bool,
    },
    PanBalance {
        initial_position: f32,
        min_position: f32,
        max_position: f32,
        midpoint_gain: f32,
    },
    Switch {
        positions: &'static [&'static str],
        initial_position: u16,
    },
    Delay {
        max_seconds: f32,
    },
    Frequency {
        min_hz: f32,
        max_hz: f32,
    },
    FloatActuator {
        min: f32,
        max: f32,
    },
    FloatSensor {
        min: f32,
        max: f32,
    },
    BooleanSensor,
    StringSensor,
    JsonSensor,
    JsonActuator,
    JsonAction,
}

/// Maximum UTF-8 bytes for the stack's backed string and JSON properties.
pub const MAX_PROPERTY_TEXT: u16 = 4096;

impl PropertyClass {
    pub const UNBOUNDED_FLOAT_SENSOR: Self = Self::FloatSensor {
        min: f32::MIN,
        max: f32::MAX,
    };

    pub fn is_action(self) -> bool {
        matches!(self, Self::JsonAction)
    }

    pub fn is_read_only(self) -> bool {
        matches!(
            self,
            Self::FloatSensor { .. } | Self::BooleanSensor | Self::StringSensor | Self::JsonSensor
        )
    }

    pub(super) fn scalar_range(self) -> Option<(f32, f32)> {
        match self {
            Self::Delay { max_seconds } => Some((0.0, max_seconds)),
            Self::Frequency { min_hz, max_hz } => Some((min_hz, max_hz)),
            Self::FloatActuator { min, max } | Self::FloatSensor { min, max } => Some((min, max)),
            _ => None,
        }
    }

    pub(super) fn setting(self, input: PropertySetting) -> Result<PropertyValue<f64>, ProxyError> {
        if self.is_read_only() {
            return Err(ProxyError::InvalidValue("Property is read-only".into()));
        }
        if let Some((min, max)) = self.scalar_range() {
            return match input {
                PropertySetting::Number(number)
                    if (f64::from(min)..=f64::from(max)).contains(&number) =>
                {
                    Ok(PropertyValue::Float { number })
                }
                _ => Err(ProxyError::InvalidValue(format!(
                    "Setting requires a number in range {min} to {max}"
                ))),
            };
        }
        match (self, input) {
            (Self::Gain { min_db, max_db, .. }, PropertySetting::Number(db)) => {
                if !(f64::from(min_db)..=f64::from(max_db)).contains(&db) {
                    return Err(ProxyError::InvalidValue(format!(
                        "Gain must be in range {min_db} to {max_db} dB"
                    )));
                }
                Ok(PropertyValue::Gain(db))
            }
            (Self::Mute { .. }, PropertySetting::Boolean(muted)) => Ok(PropertyValue::Mute(muted)),
            (
                Self::PanBalance {
                    min_position,
                    max_position,
                    ..
                },
                PropertySetting::Number(position),
            ) => {
                if !(f64::from(min_position)..=f64::from(max_position)).contains(&position) {
                    return Err(ProxyError::InvalidValue(format!(
                        "Pan or balance must be in range {min_position} to {max_position}"
                    )));
                }
                Ok(PropertyValue::PanBalance {
                    pan_balance: position,
                })
            }
            (Self::Switch { positions, .. }, input) => {
                let position = match input {
                    PropertySetting::Number(index)
                        if index.fract() == 0.0
                            && (1.0..=positions.len() as f64).contains(&index) =>
                    {
                        Some(index as u16)
                    }
                    PropertySetting::Text(name) => positions
                        .iter()
                        .position(|&position| position == name)
                        .map(|index| (index + 1) as u16),
                    _ => None,
                };
                position
                    .map(|switch| PropertyValue::Switch { switch })
                    .ok_or_else(|| {
                        ProxyError::InvalidValue(format!(
                            "Switch requires a position name ({}) or an integer from 1 to {}",
                            positions.join(", "),
                            positions.len()
                        ))
                    })
            }
            (Self::PanBalance { .. }, _) => Err(ProxyError::InvalidValue(
                "Pan or balance requires a number".into(),
            )),
            (Self::Gain { .. }, _) => Err(ProxyError::InvalidValue(
                "Gain requires a number in dB".into(),
            )),
            (Self::Mute { .. }, _) => Err(ProxyError::InvalidValue(
                "Mute requires true or false".into(),
            )),
            (Self::JsonActuator | Self::JsonAction, PropertySetting::Json(json))
                if (json.is_object() || json.is_array())
                    && oca_factory::encode_json_value(&json, MAX_PROPERTY_TEXT).is_ok() =>
            {
                Ok(PropertyValue::Json { json })
            }
            _ => Err(ProxyError::InvalidValue(
                "Expected a JSON object or array within the property's size limit".into(),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        DeviceProfile, DeviceProfileError, ObjectAddress, ProfileObject, ProfileObjectKind,
        ProfileProperty, PropertyClass, PropertySetting, PropertyValue, ProxyError,
    };

    fn mute(ono: u32, address: &str) -> ProfileObject {
        ProfileObject {
            ono,
            role: "Mute".into(),
            kind: ProfileObjectKind::Property(ProfileProperty {
                address: ObjectAddress::new(address),
                class: PropertyClass::Mute {
                    initially_muted: false,
                },
            }),
        }
    }

    #[test]
    fn profile_rejects_an_object_number_repeated_inside_a_block() {
        let objects = vec![ProfileObject {
            ono: 4096,
            role: "Block".into(),
            kind: ProfileObjectKind::Block(vec![mute(4096, "mute")]),
        }];

        assert_eq!(
            DeviceProfile::new("test", "test", objects).err(),
            Some(DeviceProfileError::DuplicateObjectNumber(4096))
        );
    }

    #[test]
    fn profile_rejects_an_address_shared_between_leaves() {
        let objects = vec![
            mute(4096, "shared"),
            ProfileObject {
                ono: 4097,
                role: "Block".into(),
                kind: ProfileObjectKind::Block(vec![mute(4098, "shared")]),
            },
        ];

        assert_eq!(
            DeviceProfile::new("test", "test", objects).err(),
            Some(DeviceProfileError::DuplicateAddress(ObjectAddress::new(
                "shared"
            )))
        );
    }

    #[test]
    fn settings_use_the_target_class_and_its_own_range() {
        let wide = PropertyClass::Gain {
            initial_db: 0.0,
            min_db: -99.0,
            max_db: 15.0,
        };
        let narrow = PropertyClass::Gain {
            initial_db: 0.0,
            min_db: -6.0,
            max_db: 3.0,
        };
        let mute = PropertyClass::Mute {
            initially_muted: false,
        };

        assert_eq!(
            wide.setting(PropertySetting::Number(-6.05)).unwrap(),
            PropertyValue::Gain(-6.05)
        );
        assert!(matches!(
            narrow.setting(PropertySetting::Number(-6.05)),
            Err(ProxyError::InvalidValue(message)) if message == "Gain must be in range -6 to 3 dB"
        ));
        assert!(matches!(
            mute.setting(PropertySetting::Number(1.0)),
            Err(ProxyError::InvalidValue(message)) if message == "Mute requires true or false"
        ));
        assert_eq!(
            mute.setting(PropertySetting::Boolean(true)).unwrap(),
            PropertyValue::Mute(true)
        );
    }
}
