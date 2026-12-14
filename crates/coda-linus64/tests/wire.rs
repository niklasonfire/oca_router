use std::{net::SocketAddr, time::Duration};

use coda_linus64::simulator::NativeSimulator;
use serde_json::{Value, json};
use tokio::{net::UdpSocket, time::timeout};

const MAC: &str = "02:36:84:51:6C:A0";

async fn exchange(socket: &UdpSocket, peer: SocketAddr, request: Value) -> Value {
    socket
        .send_to(request.to_string().as_bytes(), peer)
        .await
        .unwrap();
    let mut buffer = vec![0; 65507];
    let (length, sender) = timeout(Duration::from_secs(2), socket.recv_from(&mut buffer))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(sender, peer);
    let response: Value = serde_json::from_slice(&buffer[..length]).unwrap();
    assert_eq!(response["command"], request["command"]);
    response
}

#[tokio::test]
async fn relative_gain_shares_absolute_gain_and_all_mute_preserves_independent_channels() {
    let simulator = NativeSimulator::bind("127.0.0.1:0".parse().unwrap(), MAC.parse().unwrap())
        .await
        .unwrap();
    let peer = simulator.local_addr().unwrap();
    let task = tokio::spawn(simulator.run());
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    for (request, response) in [
        (
            json!({"command":"set_channel_gain","channel":2,"gain":-6.5}),
            json!({"channel":2,"gain":-6.5}),
        ),
        (
            json!({"command":"set_channel_gain_down","channel":2,"step":1.5}),
            json!({"channel":2,"step":1.5,"gain":-8.0}),
        ),
        (
            json!({"command":"set_channel_gain_up","channel":2,"step":3.0}),
            json!({"channel":2,"step":3.0,"gain":-5.0}),
        ),
        (
            json!({"command":"get_channel_gain","channel":2}),
            json!({"channel":2,"gain":-5.0}),
        ),
        (
            json!({"command":"get_channel_gain","channel":1}),
            json!({"channel":1,"gain":0.0}),
        ),
        (
            json!({"command":"set_mute_all","enable":true}),
            json!({"mute":true}),
        ),
        (
            json!({"command":"set_channel_mute","channel":3,"enable":false}),
            json!({"channel":3,"mute":false}),
        ),
        (
            json!({"command":"get_channel_mute","channel":2}),
            json!({"channel":2,"mute":true}),
        ),
        (
            json!({"command":"get_channel_mute","channel":3}),
            json!({"channel":3,"mute":false}),
        ),
        (
            json!({"command":"set_channel_delay","channel":4,"delay":201.25}),
            json!({"channel":4,"delay":201.25}),
        ),
        (
            json!({"command":"get_channel_delay","channel":4}),
            json!({"channel":4,"delay":201.25}),
        ),
        (
            json!({"command":"get_channel_delay","channel":3}),
            json!({"channel":3,"delay":0.0}),
        ),
    ] {
        check_ok(&socket, peer, request, response).await;
    }
    task.abort();
}

async fn check_ok(socket: &UdpSocket, peer: SocketAddr, request: Value, mut expected: Value) {
    expected["command"] = request["command"].clone();
    expected["status"] = json!("OK");
    assert_eq!(exchange(socket, peer, request).await, expected);
}

#[tokio::test]
async fn static_ip_updates_the_loopback_socket_and_reports_previous_settings_in_the_ack() {
    let simulator = NativeSimulator::bind("127.0.0.1:0".parse().unwrap(), MAC.parse().unwrap())
        .await
        .unwrap();
    let peer = simulator.local_addr().unwrap();
    let moved = SocketAddr::from(([127, 0, 0, 21], peer.port()));
    let task = tokio::spawn(simulator.run());
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let info = json!({"command":"get_device_info"});
    let initial = exchange(&socket, peer, info.clone()).await;
    assert_eq!(initial["hw_addr"], MAC);
    assert_eq!(initial["model"], "LINUS6.4");
    assert_eq!(initial["ip_addr"], "127.0.0.1");
    assert_eq!(initial["ip_mask"], "255.0.0.0");
    assert!(initial.get("status").is_none());

    for (ip, mask) in [
        ("127.0.0.21", "255.0.255.0"),
        ("192.0.2.1", "255.255.255.0"),
        ("::1", "255.255.255.0"),
    ] {
        check_error(
            &socket,
            peer,
            json!({"command":"set_ip_static","ip_address":ip,"netmask":mask}),
        )
        .await;
        assert_eq!(exchange(&socket, peer, info.clone()).await, initial);
    }

    let occupied = UdpSocket::bind(moved).await.unwrap();
    let change =
        json!({"command":"set_ip_static","ip_address":"127.0.0.21","netmask":"255.255.255.0"});
    check_error(&socket, peer, change.clone()).await;
    drop(occupied);
    check_ok(
        &socket,
        peer,
        change,
        json!({"ip_address":"127.0.0.1","netmask":"255.0.0.0"}),
    )
    .await;
    let new = exchange(&socket, moved, info.clone()).await;
    assert_eq!(new["hw_addr"], MAC);
    assert_eq!(new["ip_addr"], "127.0.0.21");
    assert_eq!(new["ip_mask"], "255.255.255.0");

    check_ok(
        &socket,
        moved,
        json!({"command":"set_ip_static","ip_address":"127.0.0.21","netmask":"255.255.0.0"}),
        json!({"ip_address":"127.0.0.21","netmask":"255.255.255.0"}),
    )
    .await;
    assert_eq!(
        exchange(&socket, moved, info).await["ip_mask"],
        "255.255.0.0"
    );
    task.abort();
}

#[tokio::test]
async fn snapshot_catalogue_preserves_padded_paths_and_recall_changes_running_state() {
    let simulator = NativeSimulator::bind("127.0.0.1:0".parse().unwrap(), MAC.parse().unwrap())
        .await
        .unwrap();
    let peer = simulator.local_addr().unwrap();
    let task = tokio::spawn(simulator.run());
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let folders = exchange(&socket, peer, json!({"command":"get_snapshot_folders"})).await;
    assert_eq!(folders["folders"].as_array().unwrap().len(), 21);
    assert_eq!(folders["folders"][20], "21");
    assert!(folders.get("status").is_none());
    let files = exchange(
        &socket,
        peer,
        json!({"command":"get_snapshot_files","folder":"1"}),
    )
    .await;
    assert_eq!(
        files,
        json!({"command":"get_snapshot_files","files":["1 House Left          "]})
    );
    let empty = exchange(
        &socket,
        peer,
        json!({"command":"get_snapshot_files","folder":"21"}),
    )
    .await;
    assert_eq!(empty["files"], json!([]));
    check_error(
        &socket,
        peer,
        json!({"command":"get_snapshot_files","folder":"1 "}),
    )
    .await;
    let last = json!({"command":"get_snapshot_last_loaded"});
    assert_eq!(
        exchange(&socket, peer, last.clone()).await,
        json!({
            "command":"get_snapshot_last_loaded","snapshot_last_loaded":"","conform running state":false,
        })
    );
    check_error(
        &socket,
        peer,
        json!({"command":"set_snapshot","path":"1/1 House Left"}),
    )
    .await;
    assert_eq!(
        exchange(&socket, peer, last.clone()).await["conform running state"],
        false
    );
    let path = "1/1 House Left          ";
    check_ok(
        &socket,
        peer,
        json!({"command":"set_snapshot","path":path}),
        json!({}),
    )
    .await;
    assert_eq!(
        exchange(&socket, peer, last.clone()).await,
        json!({
            "command":"get_snapshot_last_loaded","snapshot_last_loaded":path,"conform running state":true,
        })
    );
    let gain = json!({"command":"get_channel_gain","channel":1});
    check_ok(
        &socket,
        peer,
        gain.clone(),
        json!({"channel":1,"gain":-6.0}),
    )
    .await;
    check_ok(
        &socket,
        peer,
        json!({"command":"set_pilot_freq","freq":19000}),
        json!({"freq":19000.0}),
    )
    .await;
    assert_eq!(
        exchange(&socket, peer, last.clone()).await["conform running state"],
        false
    );
    check_ok(
        &socket,
        peer,
        json!({"command":"set_pilot_freq","freq":18000}),
        json!({"freq":18000.0}),
    )
    .await;
    assert_eq!(
        exchange(&socket, peer, last.clone()).await["conform running state"],
        true
    );
    check_ok(
        &socket,
        peer,
        json!({"command":"set_snapshot","path":"17/17 Delay Rack          "}),
        json!({}),
    )
    .await;
    check_ok(&socket, peer, gain, json!({"channel":1,"gain":-12.0})).await;
    check_ok(
        &socket,
        peer,
        json!({"command":"get_channel_mute","channel":1}),
        json!({"channel":1,"mute":true}),
    )
    .await;
    assert_eq!(
        exchange(&socket, peer, last).await["snapshot_last_loaded"],
        "17/17 Delay Rack          "
    );
    task.abort();
}

#[tokio::test]
async fn fallback_standby_identify_group_and_bridge_commands_affect_only_their_native_state() {
    let simulator = NativeSimulator::bind("127.0.0.1:0".parse().unwrap(), MAC.parse().unwrap())
        .await
        .unwrap();
    let controls = simulator.controls();
    let peer = simulator.local_addr().unwrap();
    let task = tokio::spawn(simulator.run());
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let secondary = json!({"command":"set_fall_back_revert_to_secondary_source"});
    check_error(&socket, peer, secondary.clone()).await;
    for (request, response) in [
        (
            json!({"command":"get_fall_back_enabled"}),
            json!({"fall_back_enabled":false}),
        ),
        (
            json!({"command":"get_fall_back_active"}),
            json!({"fall_back_active":false}),
        ),
        (
            json!({"command":"get_fall_back_time"}),
            json!({"fall_back_time":2}),
        ),
        (
            json!({"command":"set_fall_back_enabled","enable":true}),
            json!({"enabled":true}),
        ),
        (
            json!({"command":"get_fall_back_enabled"}),
            json!({"fall_back_enabled":true}),
        ),
        (
            json!({"command":"get_fall_back_active"}),
            json!({"fall_back_active":false}),
        ),
        (secondary.clone(), json!({})),
        (
            json!({"command":"get_fall_back_active"}),
            json!({"fall_back_active":true}),
        ),
        (json!({"command":"get_standby"}), json!({"standby":false})),
        (
            json!({"command":"set_standby","enable":true}),
            json!({"standby":true}),
        ),
        (json!({"command":"get_standby"}), json!({"standby":true})),
        (
            json!({"command":"get_readback"}),
            json!({"ACTIVESOURCE":"source_sec","AMPON":false,"PILOTPRESENT":false}),
        ),
        (
            json!({"command":"set_fall_back_revert_to_primary_source"}),
            json!({}),
        ),
        (
            json!({"command":"get_fall_back_active"}),
            json!({"fall_back_active":false}),
        ),
        (secondary, json!({})),
        (
            json!({"command":"set_fall_back_enabled","enable":false}),
            json!({"enabled":false}),
        ),
        (
            json!({"command":"get_fall_back_active"}),
            json!({"fall_back_active":false}),
        ),
        (
            json!({"command":"set_standby","enable":false}),
            json!({"standby":false}),
        ),
        (
            json!({"command":"get_readback"}),
            json!({"ACTIVESOURCE":"source_pri","AMPON":true,"PILOTPRESENT":false}),
        ),
    ] {
        check_ok(&socket, peer, request, response).await;
    }

    controls.set_bridge_modes(false, true);
    check_ok(
        &socket,
        peer,
        json!({"command":"get_bridge_mode_12"}),
        json!({"bridge_mode_12":false}),
    )
    .await;
    check_ok(
        &socket,
        peer,
        json!({"command":"get_bridge_mode_34"}),
        json!({"bridge_mode_34":true}),
    )
    .await;
    for command in ["get_bridge_mode_56", "get_bridge_mode_78"] {
        let reply = exchange(&socket, peer, json!({"command":command})).await;
        assert_eq!(
            reply,
            json!({"command":command,"status":"Error","response":"unsupported on LINUS6.4"})
        );
    }

    controls.set_group_assigned(true);
    check_ok(
        &socket,
        peer,
        json!({"command":"set_group_clear"}),
        json!({}),
    )
    .await;
    assert!(!controls.group_assigned());
    check_error(
        &socket,
        peer,
        json!({"command":"set_identify","enable":true,"time":-1}),
    )
    .await;
    assert!(!controls.identifying());
    check_ok(
        &socket,
        peer,
        json!({"command":"set_identify","enable":true,"time":0.2}),
        json!({"identify":true}),
    )
    .await;
    assert!(controls.identifying());
    tokio::time::sleep(Duration::from_millis(220)).await;
    assert!(!controls.identifying());
    check_ok(
        &socket,
        peer,
        json!({"command":"set_identify","enable":true,"time":10}),
        json!({"identify":true}),
    )
    .await;
    check_ok(
        &socket,
        peer,
        json!({"command":"set_identify","enable":false,"time":0}),
        json!({"identify":false}),
    )
    .await;
    assert!(!controls.identifying());
    task.abort();
}

#[tokio::test]
async fn detector_and_impedance_settings_round_trip_and_reject_malformed_values_atomically() {
    let simulator = NativeSimulator::bind("127.0.0.1:0".parse().unwrap(), MAC.parse().unwrap())
        .await
        .unwrap();
    let peer = simulator.local_addr().unwrap();
    let task = tokio::spawn(simulator.run());
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    for (set, get, field, get_field, value, invalid) in [
        (
            "set_pilot_freq",
            "get_pilot_freq",
            "freq",
            "pilot_freq",
            json!(18550.5),
            json!("18550.5"),
        ),
        (
            "set_pilot_threshold",
            "get_pilot_threshold",
            "threshold",
            "pilot_threshold",
            json!(-18.75),
            json!(false),
        ),
        (
            "set_pilot_timer_edge_down",
            "get_pilot_timer_edge_down",
            "time",
            "pilot_timer_edge_down",
            json!(901.0),
            json!(-1),
        ),
        (
            "set_pilot_timer_edge_up",
            "get_pilot_timer_edge_up",
            "time",
            "pilot_timer_edge_up",
            json!(127.0),
            json!(null),
        ),
        (
            "set_pilot_source",
            "get_pilot_source",
            "source",
            "pilot_source",
            json!(108),
            json!(109),
        ),
    ] {
        check_ok(
            &socket,
            peer,
            json!({"command":set,(field):value}),
            json!({(field):value}),
        )
        .await;
        check_error(&socket, peer, json!({"command":set,(field):invalid})).await;
        check_ok(
            &socket,
            peer,
            json!({"command":get}),
            json!({(get_field):value}),
        )
        .await;
    }
    for edge in ["up", "down"] {
        check_ok(
            &socket,
            peer,
            json!({"command":format!("set_pilot_timer_edge_{edge}"),"time":901.5}),
            json!({"time":901.0}),
        )
        .await;
        check_ok(
            &socket,
            peer,
            json!({"command":format!("get_pilot_timer_edge_{edge}")}),
            json!({(format!("pilot_timer_edge_{edge}")):901.0}),
        )
        .await;
    }
    check_error(
        &socket,
        peer,
        json!({"command":"et_pilot_freq","freq":18000}),
    )
    .await;
    let points = json!([
        {"freq":60.0,"max":16.0,"min":2.0,"level":1.0},
        {"freq":120.0,"max":10.0,"min":2.0,"level":0.5},
    ]);
    let set_points = "set_channel_impedance_points_list";
    let get_points = "get_channel_impedance_points_list";
    check_ok(
        &socket,
        peer,
        json!({"command":set_points,"channel":2,"impedance_points_list":points}),
        json!({"channel":2,"impedance_points_list":points}),
    )
    .await;
    for invalid in [
        json!([{"freq":60,"max":16,"min":2}]),
        json!([{"freq":60,"max":1,"min":2,"level":1}]),
        json!([{"freq":60,"max":16,"min":2,"level":"1"}]),
        json!({"freq":60,"max":16,"min":2,"level":1}),
    ] {
        check_error(
            &socket,
            peer,
            json!({"command":set_points,"channel":2,"impedance_points_list":invalid}),
        )
        .await;
    }
    check_ok(
        &socket,
        peer,
        json!({"command":get_points,"channel":2}),
        json!({"channel":2,"impedance_points_list":points}),
    )
    .await;
    check_ok(
        &socket,
        peer,
        json!({"command":get_points,"channel":1}),
        json!({"channel":1,"impedance_points_list":[]}),
    )
    .await;

    let sine = "set_channel_sine_impedance_measurement_enable";
    let get_sine = "get_channel_sine_impedance_measurement_enable";
    check_ok(
        &socket,
        peer,
        json!({"command":sine,"channel":2,"enable":true}),
        json!({"channel":2,"enable":true}),
    )
    .await;
    for request in [
        json!({"command":sine,"channel":2,"enable":1}),
        json!({"command":sine,"channel":5,"enable":true}),
        json!({"command":get_sine,"channel":"2"}),
        json!({"command":"set_channel_delay","channel":1,"delay":-1}),
        json!({"command":"set_channel_delay","channel":1,"delay":250.001}),
        json!({"command":"set_pilot_source","source":5}),
        json!({"command":"set_pilot_threshold","threshold":13}),
        json!({"command":"set_pilot_freq","freq":96001}),
        json!({"command":"set_pilot_timer_edge_up","time":65537}),
        json!({"command":"set_channel_gain_down","channel":1,"step":-1}),
        json!({"command":"set_channel_gain_up","channel":1,"step":1000}),
        json!({"command":"set_mute_all","enable":"true"}),
        json!({"command":"set_standby","standby":true}),
        json!({"command":"set_fall_back_enabled","enabled":true}),
    ] {
        check_error(&socket, peer, request).await;
    }
    check_ok(
        &socket,
        peer,
        json!({"command":get_sine,"channel":2}),
        json!({"channel":2,"impedance_sine_measurement_enable":true}),
    )
    .await;
    check_ok(
        &socket,
        peer,
        json!({"command":get_sine,"channel":1}),
        json!({"channel":1,"impedance_sine_measurement_enable":false}),
    )
    .await;
    check_ok(
        &socket,
        peer,
        json!({"command":"get_channel_gain","channel":1}),
        json!({"channel":1,"gain":0.0}),
    )
    .await;
    task.abort();
}

async fn check_error(socket: &UdpSocket, peer: SocketAddr, request: Value) {
    let result = exchange(socket, peer, request).await;
    assert_eq!(result["status"], "Error");
    assert!(
        result["response"]
            .as_str()
            .is_some_and(|message| !message.is_empty())
    );
}

#[tokio::test]
async fn readback_combines_optional_samples_with_live_state_in_one_reply() {
    let simulator = NativeSimulator::bind("127.0.0.1:0".parse().unwrap(), MAC.parse().unwrap())
        .await
        .unwrap();
    let controls = simulator.controls();
    let peer = simulator.local_addr().unwrap();
    let task = tokio::spawn(simulator.run());
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let get = json!({"command":"get_readback"});
    let set = json!({"command":"set_standby","enable":true});
    check_ok(&socket, peer, set, json!({"standby":true})).await;
    assert!(
        exchange(&socket, peer, get.clone())
            .await
            .get("TEMP")
            .is_none()
    );

    let sample = json!({
        "I1":0.0,"TEMP":31,"AES1LOCK":false,"AES1FS":"Unknown","PILOTPRESENT":true,
        "S5":-88.8,"S6":-88.8,"S7":-88.8,"S8":-88.8,
    });
    controls
        .set_readback_sample(sample.as_object().unwrap().clone())
        .unwrap();
    for invalid in [
        json!({"S8":"-88.8"}),
        json!({"V5":-80.0}),
        json!({"S9":-88.8}),
        json!({"AES5LOCK":false}),
    ] {
        assert!(
            controls
                .set_readback_sample(invalid.as_object().unwrap().clone())
                .is_err()
        );
    }
    check_ok(
        &socket,
        peer,
        get.clone(),
        json!({
            "I1":0.0,"TEMP":31,"AES1LOCK":false,"AES1FS":"Unknown","PILOTPRESENT":true,
            "S5":-88.8,"S6":-88.8,"S7":-88.8,"S8":-88.8,
            "AMPON":false,"ACTIVESOURCE":"source_pri",
        }),
    )
    .await;

    controls.set_readback_sample(Default::default()).unwrap();
    check_ok(
        &socket,
        peer,
        get,
        json!({
            "PILOTPRESENT":false,"AMPON":false,"ACTIVESOURCE":"source_pri",
        }),
    )
    .await;
    task.abort();
}

#[tokio::test]
async fn command_matrix_matches_wire_fixtures_and_discoverable_profile_roles() {
    use coda_linus64::CodaLinus64;
    use gateway_core::{Adapter, ProfileObject, ProfileObjectKind};
    use std::{collections::BTreeSet, time::Duration};

    fn walk(objects: &[ProfileObject], prefix: &str, paths: &mut BTreeSet<String>) {
        for object in objects {
            let path = format!("{prefix}{}", object.role);
            if let ProfileObjectKind::Block(children) = &object.kind {
                walk(children, &format!("{path}/"), paths);
            }
            assert!(paths.insert(path));
        }
    }

    let adapter = CodaLinus64::new(Duration::from_millis(200));
    let profile = adapter.device_profile("LINUS6.4").unwrap();
    let mut paths = BTreeSet::new();
    walk(profile.objects(), "", &mut paths);
    let matrix = include_str!("../../../docs/linus64-command-matrix.md");
    let fixtures: Vec<(Value, serde_json::Map<String, Value>)> =
        serde_json::from_str(include_str!("fixtures/simulator-commands.json")).unwrap();
    let mut applicable = BTreeSet::new();
    let mut excluded = BTreeSet::new();
    for row in matrix
        .lines()
        .filter(|row| row.starts_with("| `get_") || row.starts_with("| `set_"))
    {
        let mut columns = row.split('|').skip(1).map(str::trim);
        let command = columns.next().unwrap().trim_matches('`');
        let roles = columns.next().unwrap();
        if roles == "Excluded (V908 only)" {
            assert!(excluded.insert(command));
        } else {
            assert!(applicable.insert(command));
            for role in roles.split(", ").map(|role| role.trim_matches('`')) {
                for channel in 1..=4 {
                    let path = role.replace("{channel}", &channel.to_string());
                    assert!(paths.contains(&path), "{command} names unknown role {path}");
                }
            }
        }
    }
    assert_eq!(applicable.len(), 42);
    assert_eq!(
        excluded,
        BTreeSet::from(["get_bridge_mode_56", "get_bridge_mode_78"])
    );
    let simulator = NativeSimulator::bind("127.0.0.1:0".parse().unwrap(), MAC.parse().unwrap())
        .await
        .unwrap();
    let peer = simulator.local_addr().unwrap();
    let task = tokio::spawn(simulator.run());
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    for (request, expected) in fixtures {
        let command = request["command"].as_str().unwrap().to_owned();
        assert!(
            applicable.remove(command.as_str()) || excluded.remove(command.as_str()),
            "duplicate or unknown command {command}"
        );
        let reply = exchange(&socket, peer, request).await;
        assert_eq!(reply["command"], command);
        for (field, value) in expected {
            assert_eq!(reply[&field], value, "{command}.{field}");
        }
    }
    assert!(
        applicable.is_empty(),
        "commands without wire fixtures: {applicable:?}"
    );
    assert!(
        excluded.is_empty(),
        "exclusions without negative fixtures: {excluded:?}"
    );
    task.abort();
}
