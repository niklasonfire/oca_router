use gateway_core::{
    AdapterSettings, DeviceProfile, ObjectAddress, ProfileObject, ProfileObjectKind,
    ProfileProperty, PropertyClass,
};

use crate::{
    sends::{Send, SourceFamily},
    taper::{MAX_DB, MAX_RAW, MIN_DB},
};

pub const SQ_PROFILE: &str = "SQ";
pub const SQ_PLUS_PROFILE: &str = "SQ+";
const INPUT_COUNT: u8 = 48;

/// The console generation selects both the tree and its address table.
#[derive(Clone, Copy, Debug, Default)]
pub enum FirmwareGeneration {
    #[default]
    Sq15,
    Sq16,
    SqPlus,
}

impl FirmwareGeneration {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sq15 => "1.5",
            Self::Sq16 => "1.6",
            Self::SqPlus => "2",
        }
    }
}

impl std::str::FromStr for FirmwareGeneration {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "1.5" => Ok(Self::Sq15),
            "1.6" => Ok(Self::Sq16),
            "2" => Ok(Self::SqPlus),
            _ => Err("simulator firmware must be 1.5, 1.6 or 2"),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ParameterKind {
    Mute,
    Fader,
    PanBalance,
    Assign,
}

#[derive(Clone, Copy)]
struct Worker {
    role: &'static str,
    kind: ParameterKind,
    slot: usize,
}

const MUTE: Worker = Worker {
    role: "Mute",
    kind: ParameterKind::Mute,
    slot: 0,
};
const FADER: Worker = Worker {
    role: "Fader",
    kind: ParameterKind::Fader,
    slot: 1,
};
const PAN: Worker = Worker {
    role: "Pan",
    kind: ParameterKind::PanBalance,
    slot: 2,
};
const BALANCE: Worker = Worker {
    role: "Balance",
    ..PAN
};
const ASSIGN: Worker = Worker {
    role: "LR Assign",
    kind: ParameterKind::Assign,
    slot: 3,
};

struct StripFamily {
    role: &'static str,
    count: u8,
    send_source: Option<SourceFamily>,
    workers: &'static [Worker],
    pan_balance_count: u8,
}

const STRIP_FAMILIES: [StripFamily; 9] = [
    StripFamily {
        role: "Input",
        count: INPUT_COUNT,
        send_source: Some(SourceFamily::Input),
        workers: &[MUTE, FADER, PAN, ASSIGN],
        pan_balance_count: INPUT_COUNT,
    },
    StripFamily {
        role: "Group",
        count: 12,
        send_source: Some(SourceFamily::Group),
        workers: &[MUTE, FADER, PAN, ASSIGN],
        pan_balance_count: 12,
    },
    StripFamily {
        role: "FX Return",
        count: 8,
        send_source: Some(SourceFamily::FxReturn),
        workers: &[MUTE, FADER, PAN, ASSIGN],
        pan_balance_count: 8,
    },
    StripFamily {
        role: "LR",
        count: 1,
        send_source: Some(SourceFamily::Lr),
        workers: &[MUTE, FADER, BALANCE],
        pan_balance_count: 1,
    },
    StripFamily {
        role: "Aux",
        count: 12,
        send_source: Some(SourceFamily::Aux),
        workers: &[MUTE, FADER, BALANCE],
        pan_balance_count: 12,
    },
    StripFamily {
        role: "FX Send",
        count: 4,
        send_source: None,
        workers: &[MUTE, FADER],
        pan_balance_count: 0,
    },
    StripFamily {
        role: "DCA",
        count: 8,
        send_source: None,
        workers: &[MUTE, FADER],
        pan_balance_count: 0,
    },
    StripFamily {
        role: "Mute Group",
        count: 8,
        send_source: None,
        workers: &[MUTE],
        pan_balance_count: 0,
    },
    StripFamily {
        role: "Matrix",
        count: 6,
        send_source: None,
        workers: &[MUTE, FADER, BALANCE],
        pan_balance_count: 3,
    },
];

// Vendor bases as MSB/LSB pairs, in strip family and worker-slot order.
const SQ_BASES: [[(u8, u8); 4]; STRIP_FAMILIES.len()] = [
    [(0x00, 0x00), (0x40, 0x00), (0x50, 0x00), (0x60, 0x00)], // Input
    [(0x00, 0x30), (0x40, 0x30), (0x50, 0x30), (0x60, 0x30)], // Group
    [(0x00, 0x3C), (0x40, 0x3C), (0x50, 0x3C), (0x60, 0x3C)], // FX Return
    [(0x00, 0x44), (0x4F, 0x00), (0x5F, 0x00), (0, 0)],       // LR
    [(0x00, 0x45), (0x4F, 0x01), (0x5F, 0x01), (0, 0)],       // Aux
    [(0x00, 0x51), (0x4F, 0x0D), (0, 0), (0, 0)],             // FX Send
    [(0x02, 0x00), (0x4F, 0x20), (0, 0), (0, 0)],             // DCA
    [(0x04, 0x00), (0, 0), (0, 0), (0, 0)],                   // Mute Group
    [(0x00, 0x55), (0x4F, 0x11), (0x5F, 0x11), (0, 0)],       // Matrix
];

const SQ_PLUS_BASES: [[(u8, u8); 4]; STRIP_FAMILIES.len()] = [
    SQ_BASES[0],                                        // Input
    SQ_BASES[1],                                        // Group
    SQ_BASES[2],                                        // FX Return
    [(0x00, 0x44), (0x4F, 0x50), (0x5F, 0x50), (0, 0)], // LR
    [(0x00, 0x45), (0x4F, 0x51), (0x5F, 0x51), (0, 0)], // Aux
    [(0x00, 0x51), (0x4F, 0x5D), (0, 0), (0, 0)],       // FX Send
    [(0x02, 0x00), (0x4F, 0x67), (0, 0), (0, 0)],       // DCA
    SQ_BASES[7],                                        // Mute Group
    [(0x00, 0x55), (0x4F, 0x61), (0x5F, 0x61), (0, 0)], // Matrix
];

pub(crate) struct Strip {
    pub role: String,
    ono: u32,
    pub parameters: Vec<Parameter>,
    pub sends: Option<(u32, Vec<Send>)>,
}

pub(crate) struct Parameter {
    pub role: &'static str,
    pub address: u16,
    pub kind: ParameterKind,
    pub ono: u32,
}

impl FirmwareGeneration {
    pub(crate) fn strips(self) -> impl Iterator<Item = Strip> {
        let bases = match self {
            Self::Sq15 | Self::Sq16 => &SQ_BASES,
            Self::SqPlus => &SQ_PLUS_BASES,
        };
        STRIP_FAMILIES
            .iter()
            .zip(bases)
            .flat_map(|(family, bases)| (0..family.count).map(move |index| (family, bases, index)))
            .enumerate()
            // Allocate ordinals across the full tree before omitting Matrix 4–6.
            .filter(move |(_, (family, _, index))| {
                !matches!(self, Self::Sq15) || family.role != "Matrix" || *index < 3
            })
            .map(move |(ordinal, (family, bases, index))| {
                let ordinal = ordinal as u32;
                // Keep the original Input block, Mute and Fader ONos.
                let ono = 4096 + 3 * ordinal;
                let role = if family.count == 1 {
                    family.role.to_owned()
                } else {
                    format!("{} {}", family.role, index + 1)
                };
                let parameters = family
                    .workers
                    .iter()
                    .filter(|worker| worker.slot != PAN.slot || index < family.pan_balance_count)
                    .map(|worker| {
                        let (msb, lsb) = bases[worker.slot];
                        let address = u16::from(msb) * 128 + u16::from(lsb) + u16::from(index);
                        let slot = worker.slot as u32;
                        let ono = match worker.slot {
                            0 | 1 => ono + 1 + slot,
                            _ => 8192 + 2 * ordinal + (slot - 2),
                        };
                        Parameter {
                            role: worker.role,
                            address,
                            kind: worker.kind,
                            ono,
                        }
                    })
                    .collect();
                Strip {
                    role,
                    ono,
                    parameters,
                    sends: family.send_source.map(|source| {
                        let index = u16::from(index);
                        (source.sends_ono(index), source.sends(index, self))
                    }),
                }
            })
    }

    pub(crate) fn parameters(self) -> impl Iterator<Item = Parameter> {
        self.strips().flat_map(|strip| {
            let sends = strip
                .sends
                .into_iter()
                .flat_map(|(_, sends)| sends)
                .flat_map(|send| send.parameters);
            strip.parameters.into_iter().chain(sends)
        })
    }

    pub(crate) fn device_profile(self, assumed: bool) -> DeviceProfile {
        let objects = self
            .strips()
            .map(|strip| {
                let mut children: Vec<_> = strip
                    .parameters
                    .into_iter()
                    .map(Parameter::object)
                    .collect();
                if let Some((ono, sends)) = strip.sends {
                    children.push(ProfileObject {
                        ono,
                        role: "Sends".into(),
                        kind: ProfileObjectKind::Block(
                            sends
                                .into_iter()
                                .map(|send| ProfileObject {
                                    ono: send.ono,
                                    role: send.role,
                                    kind: ProfileObjectKind::Block(
                                        send.parameters
                                            .into_iter()
                                            .map(Parameter::object)
                                            .collect(),
                                    ),
                                })
                                .collect(),
                        ),
                    });
                }
                ProfileObject {
                    ono: strip.ono,
                    role: strip.role,
                    kind: ProfileObjectKind::Block(children),
                }
            })
            .collect();
        let (id, guidance, defaults) = match self {
            Self::Sq15 | Self::Sq16 => (
                SQ_PROFILE,
                "Choose profile SQ+ for SQ5+/SQ6+/SQ7+ on firmware 2.x.",
                AdapterSettings::from([("firmware".into(), self.as_str().into())]),
            ),
            Self::SqPlus => (
                SQ_PLUS_PROFILE,
                "Choose profile SQ for firmware 1.x.",
                AdapterSettings::new(),
            ),
        };
        let mut warning = format!(
            "The Gateway cannot verify the firmware generation, MIDI channel, or fader law on the wire. A wrong generation (SQ vs SQ+) changes other controls than the ones shown. {guidance} Use NRPN Fader Law = Linear Taper and verify the configured MIDI channel on the mixer.",
        );
        if assumed {
            warning.push_str(" SQ firmware not set; assuming 1.5 (Matrix 1–3). Set firmware=1.6 to control Matrix 4–6.");
        }
        DeviceProfile::new(id, "Allen & Heath", objects)
            .unwrap()
            .with_unverifiable_warning(warning)
            .with_setting_defaults(defaults)
    }
}

impl Parameter {
    fn object(self) -> ProfileObject {
        ProfileObject {
            ono: self.ono,
            role: self.role.into(),
            kind: ProfileObjectKind::Property(ProfileProperty {
                address: object_address(self.address),
                class: self.kind.class(),
            }),
        }
    }
}

impl ParameterKind {
    fn class(self) -> PropertyClass {
        match self {
            Self::Mute => PropertyClass::Mute {
                initially_muted: false,
            },
            Self::Fader => PropertyClass::Gain {
                initial_db: 0.0,
                min_db: MIN_DB,
                max_db: MAX_DB,
            },
            Self::PanBalance => PropertyClass::PanBalance {
                initial_position: 0.0,
                min_position: -1.0,
                max_position: 1.0,
                midpoint_gain: 0.0,
            },
            Self::Assign => PropertyClass::Switch {
                positions: &["Off", "On"],
                initial_position: 2,
            },
        }
    }

    pub(crate) fn accepts(self, raw: u16) -> bool {
        raw <= match self {
            Self::Mute | Self::Assign => 1,
            Self::Fader | Self::PanBalance => MAX_RAW,
        }
    }
}

pub(crate) fn object_address(address: u16) -> ObjectAddress {
    ObjectAddress::new(format!("{address:04X}"))
}
