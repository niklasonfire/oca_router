use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use allenheath_sq::AllenHeathSq;
use gateway_core::{Adapter, AdapterSettings, DeviceProfile, ProfileObject, ProfileObjectKind};

#[test]
fn sq_settings_require_an_explicit_device_profile() {
    let adapter = AllenHeathSq::new(Duration::from_millis(200));
    let error = adapter
        .validate_settings(None, AdapterSettings::new())
        .unwrap_err();
    assert!(
        error.contains("requires an explicit Device Profile"),
        "{error}"
    );
}

#[test]
fn sq_plus_profile_matches_every_v2_0_3_phase_one_address() {
    let adapter = AllenHeathSq::new(Duration::from_millis(200));
    let profile = adapter.device_profile("SQ+").expect("SQ+ Device Profile");
    let mut actual = BTreeMap::new();
    for block in profile.objects() {
        let ProfileObjectKind::Block(children) = &block.kind else {
            panic!("expected strip block {}", block.role);
        };
        for object in children.iter().filter(|object| object.role != "Sends") {
            let ProfileObjectKind::Property(property) = &object.kind else {
                panic!("expected property {}/{}", block.role, object.role);
            };
            let path = format!("{}/{}", block.role, object.role);
            let address = u16::from_str_radix(property.address.as_str(), 16).unwrap();
            assert!(actual.insert(path, address).is_none());
        }
    }

    // Expand the SQ+ protocol address ranges across the Router's strip roles.
    let mut expected = BTreeMap::new();
    let mut range = |family, role, msb: u16, first: u16, last: u16| {
        for (index, lsb) in (first..=last).enumerate() {
            let path = if family == "LR" {
                format!("LR/{role}")
            } else {
                format!("{family} {}/{role}", index + 1)
            };
            assert!(expected.insert(path, msb * 128 + lsb).is_none());
        }
    };
    for (family, first, last) in [
        ("Input", 0x00, 0x2F),
        ("Group", 0x30, 0x3B),
        ("FX Return", 0x3C, 0x43),
    ] {
        for (role, msb) in [
            ("Mute", 0x00),
            ("Fader", 0x40),
            ("Pan", 0x50),
            ("LR Assign", 0x60),
        ] {
            range(family, role, msb, first, last);
        }
    }
    range("LR", "Mute", 0x00, 0x44, 0x44);
    range("Aux", "Mute", 0x00, 0x45, 0x50);
    range("FX Send", "Mute", 0x00, 0x51, 0x54);
    range("Matrix", "Mute", 0x00, 0x55, 0x5A);
    range("DCA", "Mute", 0x02, 0x00, 0x07);
    range("Mute Group", "Mute", 0x04, 0x00, 0x07);
    range("LR", "Fader", 0x4F, 0x50, 0x50);
    range("Aux", "Fader", 0x4F, 0x51, 0x5C);
    range("FX Send", "Fader", 0x4F, 0x5D, 0x60);
    range("Matrix", "Fader", 0x4F, 0x61, 0x66);
    range("DCA", "Fader", 0x4F, 0x67, 0x6E);
    range("LR", "Balance", 0x5F, 0x50, 0x50);
    range("Aux", "Balance", 0x5F, 0x51, 0x5C);
    range("Matrix", "Balance", 0x5F, 0x61, 0x63);
    assert_eq!(actual.len(), 358);
    for (path, address) in expected {
        assert_eq!(actual[&path], address, "{path}");
    }
}

#[test]
fn sq_send_addresses_cover_worker_lanes_and_14_bit_rollovers() {
    let adapter = AllenHeathSq::new(Duration::from_millis(200));
    for (firmware, name, counts) in [
        ("1.5", "SQ", [1085, 813, 1757]),
        ("1.6", "SQ", [1085, 813, 1757]),
        ("2", "SQ+", [1160, 888, 1832]),
    ] {
        let settings = if name == "SQ" {
            AdapterSettings::from([("firmware".into(), firmware.into())])
        } else {
            AdapterSettings::new()
        };
        let profile = adapter
            .configured_profile(name, &settings)
            .expect("SQ Device Profile");
        let addresses = addresses_by_path(&profile);
        let mut send_counts = [0; 3];
        let mut masters = BTreeSet::new();
        let mut sends = BTreeSet::new();
        for (path, address) in &addresses {
            if path.contains("/Sends/") {
                assert!(sends.insert(*address), "duplicate send address {path}");
                let index = match path.rsplit('/').next().unwrap() {
                    "Level" => 0,
                    "Pan" | "Balance" => 1,
                    "Assign" => 2,
                    _ => panic!("unexpected send worker {path}"),
                };
                send_counts[index] += 1;
            } else {
                assert!(masters.insert(*address), "duplicate master address {path}");
            }
        }
        assert_eq!(send_counts, counts);
        assert!(sends.is_disjoint(&masters));

        for group in 1..=12 {
            for aux in 1..=12 {
                for kind in ["Level", "Pan", "Assign"] {
                    let path = format!("Group {group}/Sends/Aux {aux}/{kind}");
                    assert_eq!(addresses.contains_key(&path), aux <= 12 - group, "{path}");
                }
            }
        }

        // A 14-bit address carries into the upper seven bits between the last
        // FX send of Input 27 and the first FX send of Input 28.
        for (path, expected) in [
            ("Input 27/Sends/FX Send 3/Level", 0x267e),
            ("Input 27/Sends/FX Send 4/Level", 0x267f),
            ("Input 28/Sends/FX Send 1/Level", 0x2680),
            ("Input 8/Sends/Aux 3/Level", 0x209a),
            ("Input 8/Sends/Aux 3/Pan", 0x289a),
            ("Input 8/Sends/Aux 3/Assign", 0x309a),
            ("Group 7/Sends/Aux 3/Level", 0x22ce),
            ("FX Return 4/Sends/Aux 9/Pan", 0x2b40),
            ("FX Return 7/Sends/Group 2/Assign", 0x35fd),
            ("Group 10/Sends/FX Send 2/Assign", 0x36f9),
            ("Input 1/Mute", 0x0000),
            ("LR/Mute", 0x0044),
        ] {
            assert_eq!(
                addresses.get(path),
                Some(&expected),
                "firmware {firmware}: {path}"
            );
        }

        // Expanding the SQ+ matrix domain shifts the start of each later source row.
        let (aux_level, group_balance, lr_master) = if name == "SQ+" {
            (0x2731, 0x2f8c, 0x27d0)
        } else {
            (0x272b, 0x2f59, 0x2780)
        };
        for (path, expected) in [
            ("Aux 2/Sends/Matrix 2/Level", aux_level),
            ("Group 5/Sends/Matrix 3/Balance", group_balance),
            ("LR/Fader", lr_master),
        ] {
            assert_eq!(
                addresses.get(path),
                Some(&expected),
                "firmware {firmware}: {path}"
            );
        }
        for kind in ["Level", "Balance", "Assign"] {
            let path = format!("Group 5/Sends/Matrix 6/{kind}");
            assert_eq!(
                addresses.contains_key(&path),
                name == "SQ+",
                "firmware {firmware}: {path}"
            );
        }
        assert!(!addresses.contains_key("Input 8/Sends/Group 3/Level"));
        assert!(!addresses.contains_key("FX Return 4/Sends/FX Send 2/Pan"));
    }
}

fn addresses_by_path(profile: &DeviceProfile) -> BTreeMap<String, u16> {
    fn visit(objects: &[ProfileObject], parent: &str, addresses: &mut BTreeMap<String, u16>) {
        for object in objects {
            let path = format!("{parent}{}", object.role);
            match &object.kind {
                ProfileObjectKind::Block(children) => {
                    visit(children, &format!("{path}/"), addresses)
                }
                ProfileObjectKind::Property(property) => {
                    let address = u16::from_str_radix(property.address.as_str(), 16).unwrap();
                    assert!(addresses.insert(path, address).is_none());
                }
            }
        }
    }

    let mut addresses = BTreeMap::new();
    visit(profile.objects(), "", &mut addresses);
    addresses
}
