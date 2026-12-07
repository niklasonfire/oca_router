use crate::{
    FirmwareGeneration,
    profile::{Parameter, ParameterKind},
};

#[derive(Clone, Copy)]
pub(crate) enum SourceFamily {
    Input,
    Group,
    FxReturn,
    Lr,
    Aux,
}

#[derive(Clone, Copy)]
enum Destination {
    Aux,
    FxSend,
    Group,
    Matrix,
}

pub(crate) struct Send {
    pub role: String,
    pub ono: u32,
    pub parameters: Vec<Parameter>,
}

impl SourceFamily {
    pub fn sends_ono(self, index: u16) -> u32 {
        let source_slot = match self {
            Self::Input => index,
            Self::Group => 48 + index,
            Self::FxReturn => 60 + index,
            Self::Lr => 68,
            Self::Aux => 69 + index,
        };
        // One Sends block, then 34 destinations of four slots each. Reserve
        // slots for absent Group → Aux cells and all six Matrix destinations.
        9000 + u32::from(source_slot) * (1 + 34 * 4)
    }

    pub fn sends(self, index: u16, generation: FirmwareGeneration) -> Vec<Send> {
        use Destination::{Aux, FxSend, Group, Matrix};

        let matrix_count = match generation {
            FirmwareGeneration::Sq15 | FirmwareGeneration::Sq16 => 3,
            FirmwareGeneration::SqPlus => 6,
        };
        let sends_ono = self.sends_ono(index);
        let mut sends = Vec::new();
        let mut add = |dest: Destination, count: u16, offset: u16| {
            sends.extend((0..count).map(|index| dest.send(sends_ono, index, offset + index)));
        };
        let channel = match self {
            Self::Input => index,
            Self::Group => 48 + index,
            Self::FxReturn => 60 + index,
            Self::Lr | Self::Aux => 0,
        };

        // Offsets are 14-bit NRPN numbers from the Issue 5, V1.6 and V2.0.3 tables.
        match self {
            Self::Input | Self::Group | Self::FxReturn => {
                let aux_count = match self {
                    // One-based group g shares the pool with up to 12 − g Aux buses.
                    Self::Group => 11 - index,
                    _ => 12,
                };
                add(Aux, aux_count, 68 + 12 * channel);
                add(FxSend, 4, 1556 + 4 * channel);
            }
            Self::Lr | Self::Aux => {}
        }
        match self {
            Self::Input => add(Group, 12, 884 + 12 * index),
            Self::FxReturn => add(Group, 12, 884 + 12 * (48 + index)),
            Self::Lr => add(Matrix, matrix_count, 1828),
            Self::Aux => add(Matrix, matrix_count, 1828 + matrix_count * (1 + index)),
            Self::Group => add(Matrix, matrix_count, 1828 + matrix_count * (13 + index)),
        }
        sends
    }
}

impl Destination {
    fn send(self, sends_ono: u32, index: u16, offset: u16) -> Send {
        use ParameterKind::{Assign, Fader, PanBalance};

        let (role, first_slot, workers): (_, _, &[_]) = match self {
            Self::Aux => (
                "Aux",
                0,
                &[("Level", Fader), ("Pan", PanBalance), ("Assign", Assign)],
            ),
            Self::FxSend => ("FX Send", 12, &[("Level", Fader), ("Assign", Assign)]),
            Self::Group => ("Group", 16, &[("Assign", Assign)]),
            Self::Matrix => (
                "Matrix",
                28,
                &[
                    ("Level", Fader),
                    ("Balance", PanBalance),
                    ("Assign", Assign),
                ],
            ),
        };
        let ono = sends_ono + 1 + 4 * (first_slot + u32::from(index));
        let parameters = workers
            .iter()
            .map(|&(role, kind)| {
                let (base, slot) = match kind {
                    Fader => (0x2000, 1),
                    PanBalance => (0x2800, 2),
                    Assign => (0x3000, 3),
                    ParameterKind::Mute => unreachable!("send destinations have no mute"),
                };
                Parameter {
                    role,
                    address: base + offset,
                    kind,
                    ono: ono + slot,
                }
            })
            .collect();
        Send {
            role: format!("{role} {}", index + 1),
            ono,
            parameters,
        }
    }
}
