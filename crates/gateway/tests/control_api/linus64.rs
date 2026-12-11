use super::controller::Controller;
use super::*;
use coda_linus64::simulator::NativeSimulator;
use oca_device::{
    oca_codec::{Decode, Encode, OcaManufacturer, OcaProduct, OcaString, Reader},
    oca_types::{MethodId, ONo, OcaMuteState, OcaStatus},
};

const MAC: &str = "02:36:84:51:6C:A0";
const SUBSTITUTE_MAC: &str = "02:36:84:51:6C:A1";

fn add(endpoint: &str) -> [&str; 6] {
    [
        "device",
        "add",
        "--adapter",
        "coda-linus64",
        "--endpoint",
        endpoint,
    ]
}

async fn recv(socket: &UdpSocket) -> (Value, SocketAddr) {
    let (text, sender) = recv_text(socket).await;
    (serde_json::from_str(&text).unwrap(), sender)
}

async fn recv_text(socket: &UdpSocket) -> (String, SocketAddr) {
    let mut buffer = [0; 1024];
    let (length, sender) = timeout(Duration::from_secs(2), socket.recv_from(&mut buffer))
        .await
        .expect("Gateway did not send the expected LINUS6.4 request")
        .unwrap();
    (
        std::str::from_utf8(&buffer[..length]).unwrap().to_owned(),
        sender,
    )
}

async fn reply_identity(socket: &UdpSocket, sender: SocketAddr, mac: &str, model: &str) {
    let reply = json!({"command": "get_device_info", "hw_addr": mac, "model": model});
    socket
        .send_to(reply.to_string().as_bytes(), sender)
        .await
        .unwrap();
}

async fn recv_verified(socket: &UdpSocket) -> (String, SocketAddr) {
    let (probe, peer) = recv(socket).await;
    assert_eq!(probe, json!({"command": "get_device_info"}));
    reply_identity(socket, peer, MAC, "LINUS6.4").await;
    let (request, sender) = recv_text(socket).await;
    assert_eq!(
        sender, peer,
        "command changed sockets after identifying the amplifier"
    );
    (request, sender)
}

// Aggregate operations can send several commands after one identity check.
async fn recv_authenticated(
    socket: &UdpSocket,
    verified: &mut std::collections::BTreeSet<SocketAddr>,
) -> (Value, SocketAddr) {
    loop {
        let (request, sender) = recv(socket).await;
        if request == json!({"command": "get_device_info"}) {
            verified.insert(sender);
            reply_identity(socket, sender, MAC, "LINUS6.4").await;
        } else {
            assert!(verified.contains(&sender), "unverified request: {request}");
            return (request, sender);
        }
    }
}

async fn setup(gateway: &Gateway, socket: &UdpSocket) -> Value {
    let endpoint = socket.local_addr().unwrap().to_string();
    let args = add(&endpoint);
    let amplifier = async {
        let (request, sender) = recv(socket).await;
        assert_eq!(request, json!({"command": "get_device_info"}));
        socket
            .send_to(
                br#"{"command":"get_device_info","hw_addr":"02:36:84:51:6c:a0","model":"LINUS6.4","serial":"SIM-IDENTITY-74","sw_version":"V4.20","hw_version":"REV-SIM-2","ip_addr":"192.0.2.74"}"#,
                sender,
            )
            .await
            .unwrap();
    };
    let (proxy, ()) = tokio::join!(
        async { json_output(&gateway.ocagw(&args).await) },
        amplifier
    );
    proxy
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn scan_finds_and_sets_up_a_linus64_in_the_startup_subnet() {
    let endpoint = "127.73.30.5:6791";
    let amplifier = NativeSimulator::bind(endpoint.parse().unwrap(), MAC.parse().unwrap())
        .await
        .unwrap();
    amplifier.controls().set_gain(1, -6.4).unwrap();
    let outside = NativeSimulator::bind(
        "127.73.30.9:6791".parse().unwrap(),
        SUBSTITUTE_MAC.parse().unwrap(),
    )
    .await
    .unwrap();
    let mut simulators = tokio::task::JoinSet::new();
    simulators.spawn(amplifier.run());
    simulators.spawn(outside.run());
    let mut gateway = Gateway::start_with_args(
        live_read_config(),
        &["127.0.0.1:9".parse().unwrap()],
        &["--linus64-scan-subnet", "127.73.30.0/29"],
    )
    .await;
    assert_eq!(
        json_output(&gateway.ocagw(&["scan"]).await),
        json!([{"model": "LINUS6.4", "mac": MAC, "address": endpoint, "status": "controllable"}])
    );
    assert_eq!(
        json_output(&gateway.ocagw(&["device", "list"]).await),
        json!([])
    );
    let added = json_output(&gateway.ocagw(&["device", "add", MAC]).await);
    assert_eq!(added["mac"], MAC);
    assert_eq!(added["device_profile"], "LINUS6.4");
    assert_eq!(
        json_output(&gateway.ocagw(&["get", MAC, "Channel 1/Gain"]).await)["value"],
        -6.4
    );
    gateway.daemon.kill().await.unwrap();
    fs::write(
        gateway.config.path().join("startup-defaults.json"),
        r#"{"linus64_scan_subnet":"127.73.30.0/29"}"#,
    )
    .unwrap();
    let boot = Gateway::start_with_args(
        gateway.config,
        &["127.0.0.1:9".parse().unwrap()],
        &["--managed-startup"],
    )
    .await;
    assert_eq!(
        json_output(&boot.ocagw(&["scan"]).await)[0]["address"],
        endpoint
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn subnet_scan_preserves_reachability_of_a_linus64_added_outside_it() {
    let endpoint = "127.73.31.9:6791";
    let amplifier = NativeSimulator::bind(endpoint.parse().unwrap(), MAC.parse().unwrap())
        .await
        .unwrap();
    let mut simulators = tokio::task::JoinSet::new();
    simulators.spawn(amplifier.run());

    let config = live_read_config();
    let path = config.path().join("config.yaml");
    let content = fs::read_to_string(&path).unwrap();
    fs::write(
        &path,
        format!("{content}linus64_scan_subnet: 127.73.31.0/29\n"),
    )
    .unwrap();
    let gateway = Gateway::start_in(config, &["127.0.0.1:9".parse().unwrap()]).await;
    let added = json_output(&gateway.ocagw(&add(endpoint)).await);
    assert_eq!(added["reachable"], true);
    assert_eq!(json_output(&gateway.ocagw(&["scan"]).await), json!([]));
    let list = json_output(&gateway.ocagw(&["device", "list"]).await);
    assert_eq!(list, json!([added]));

    json_output(&gateway.ocagw(&["device", "remove", MAC]).await);
    assert_eq!(json_output(&gateway.ocagw(&["scan"]).await), json!([]));
    let restored = json_output(&gateway.ocagw(&["device", "add", MAC]).await);
    assert_eq!(restored["mac"], MAC);
    assert_eq!(restored["reachable"], true);
}

#[tokio::test]
async fn endpoint_setup_uses_reported_mac_and_selects_the_profile() {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut gateway = Gateway::start_in(live_read_config(), &[]).await;
    let proxy = setup(&gateway, &socket).await;
    assert_eq!(proxy["mac"], MAC);
    assert_eq!(proxy["device_profile"], "LINUS6.4");
    assert_eq!(proxy["name"], "LINUS6.4 6CA0");
    assert_eq!(proxy["device_revision"], "HW REV-SIM-2 / SW V4.20");

    gateway.daemon.kill().await.unwrap();
    let restored = Gateway::start_in(gateway.config, &[]).await;
    let port = proxy["port"].as_u64().unwrap() as u16;
    let mut buffer = [0; 1024];
    let mut controller = Controller::connect(port, &mut buffer).await;
    let (status, data) = controller
        .command(ONo::new(1), MethodId::new(3, 20), 0, &[])
        .await;
    assert_eq!(status, OcaStatus::Ok);
    assert_eq!(
        OcaString::decode(&mut Reader::new(&data)).unwrap().0,
        "HW REV-SIM-2 / SW V4.20"
    );
    assert_eq!(
        json_output(&restored.ocagw(&["device", "list"]).await)[0]["device_revision"],
        "HW REV-SIM-2 / SW V4.20"
    );
}

#[tokio::test]
async fn endpoint_setup_refuses_invalid_identity_and_unsupported_models() {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let endpoint = socket.local_addr().unwrap().to_string();
    let gateway = Gateway::start_in(live_read_config(), &[]).await;
    for (mac, model, code, diagnostic) in [
        ("bad MAC", "LINUS6.4", 1, "no valid hw_addr"),
        (MAC, "LINUS14", 2, "no Device Profile"),
    ] {
        let identify = async {
            let (request, sender) = recv(&socket).await;
            assert_eq!(request, json!({"command": "get_device_info"}));
            let reply = json!({"command": "get_device_info", "hw_addr": mac, "model": model});
            socket
                .send_to(reply.to_string().as_bytes(), sender)
                .await
                .unwrap();
        };
        let args = add(&endpoint);
        let (output, ()) = tokio::join!(gateway.ocagw(&args), identify);
        let error = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(code), "{error}");
        assert!(error.contains(diagnostic), "{error}");
        assert_eq!(
            json_output(&gateway.ocagw(&["device", "list"]).await),
            json!([]),
        );
    }
}

#[tokio::test]
async fn channel_reads_use_the_contacted_socket_and_keep_zero_and_false_values() {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let gateway = Gateway::start_in(live_read_config(), &[]).await;
    setup(&gateway, &socket).await;
    let amplifier = async {
        let mut verified = Default::default();
        loop {
            let (request, sender) = recv_authenticated(&socket, &mut verified).await;
            let channel = &request["channel"];
            let reply = match request["command"].as_str().unwrap() {
                "get_channel_gain" => {
                    assert_eq!(
                        request,
                        json!({"command": "get_channel_gain", "channel": channel})
                    );
                    json!({"command": "get_channel_gain", "channel": channel, "status": "OK",
                        "gain": if channel == 1 { -6.4 } else { 0.0 }})
                }
                "get_channel_mute" => {
                    assert_eq!(
                        request,
                        json!({"command": "get_channel_mute", "channel": channel})
                    );
                    json!({"command": "get_channel_mute", "channel": channel, "status": "OK",
                        "mute": channel == 4})
                }
                _ => switch_read_reply(&request),
            };
            socket
                .send_to(reply.to_string().as_bytes(), sender)
                .await
                .unwrap();
        }
    };
    let show = gateway.ocagw(&["device", "show", MAC]);
    let output = tokio::select! {
        output = show => output,
        () = amplifier => unreachable!(),
    };
    // Optional native fields are absent from this fixture.
    assert_eq!(output.status.code(), Some(1));
    let tree: Value = serde_json::from_slice(&output.stdout).unwrap();
    let objects = tree["objects"].as_array().unwrap();
    for channel in 1..=4 {
        let path = format!("Channel {channel}");
        for (path, class, value) in [
            (path.clone(), "OcaBlock", Value::Null),
            (
                format!("{path}/Gain"),
                "OcaGain",
                json!(if channel == 1 { -6.4 } else { 0.0 }),
            ),
            (format!("{path}/Mute"), "OcaMute", json!(channel == 4)),
        ] {
            let object = objects
                .iter()
                .find(|object| object["path"] == path)
                .unwrap();
            assert_eq!(object["class"], class);
            assert_eq!(object["value"], value);
        }
    }
}

fn switch_read_reply(request: &Value) -> Value {
    let command = request["command"].as_str().unwrap();
    match command {
        "get_standby" => json!({"command":command,"status":"OK","standby":false}),
        "get_fall_back_enabled" => {
            json!({"command":command,"status":"OK","fall_back_enabled":false})
        }
        "get_pilot_source" => json!({"command":command,"status":"OK","pilot_source":1}),
        "get_channel_sine_impedance_measurement_enable" => json!({
            "command":command,"status":"OK","channel":request["channel"],"impedance_sine_measurement_enable":false,
        }),
        "get_channel_delay" => {
            json!({"command":command,"status":"OK","channel":request["channel"],"delay":0})
        }
        "get_channel_impedance_points_list" => {
            json!({"command":command,"status":"OK","channel":request["channel"],"impedance_points_list":[]})
        }
        "get_snapshot_folders" => json!({"command":command,"folders":[]}),
        "get_snapshot_last_loaded" => {
            json!({"command":command,"snapshot_last_loaded":"","conform running state":false})
        }
        "get_fall_back_active" | "get_bridge_mode_12" | "get_bridge_mode_34" => {
            json!({"command":command,"status":"OK",(command.trim_start_matches("get_")):false})
        }
        "get_fall_back_time"
        | "get_pilot_freq"
        | "get_pilot_threshold"
        | "get_pilot_timer_edge_down"
        | "get_pilot_timer_edge_up" => {
            json!({"command":command,"status":"OK",(command.trim_start_matches("get_")):1})
        }
        "get_readback" => json!({"command":command,"status":"OK"}),
        _ => panic!("unexpected request {request}"),
    }
}

async fn expect_wire(socket: &UdpSocket, expected: Value) -> (String, SocketAddr) {
    loop {
        let (text, sender) = recv_verified(socket).await;
        let actual: Value = serde_json::from_str(&text).unwrap();
        if actual["command"] == expected["command"] {
            assert_eq!(actual, expected);
            return (text, sender);
        }
        let reply = match actual["command"].as_str().unwrap() {
            "get_channel_gain" => json!({"command": "get_channel_gain",
                "channel": actual["channel"], "status": "OK", "gain": 0.0}),
            "get_channel_mute" => json!({"command": "get_channel_mute",
                "channel": actual["channel"], "status": "OK", "mute": false}),
            _ => switch_read_reply(&actual),
        };
        socket
            .send_to(reply.to_string().as_bytes(), sender)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn identity_and_acknowledgement_share_the_write_deadline() {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let gateway = Gateway::start_in(live_read_config(), &[]).await;
    setup(&gateway, &socket).await;
    let slow_amplifier = async {
        let (probe, peer) = recv(&socket).await;
        assert_eq!(probe, json!({"command": "get_device_info"}));
        tokio::time::sleep(Duration::from_millis(115)).await;
        reply_identity(&socket, peer, MAC, "LINUS6.4").await;
        let (request, sender) = recv(&socket).await;
        assert_eq!(sender, peer);
        assert_eq!(
            request,
            json!({"command": "set_channel_mute", "channel": 1, "enable": true})
        );
        tokio::time::sleep(Duration::from_millis(115)).await;
        socket
            .send_to(
                br#"{"command":"set_channel_mute","channel":1,"status":"OK","mute":true}"#,
                sender,
            )
            .await
            .unwrap();
    };
    let (output, ()) = tokio::join!(
        gateway.ocagw(&["set", MAC, "Channel 1/Mute", "true"]),
        slow_amplifier,
    );
    let error = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{error}");
    assert!(error.contains("timed out"), "{error}");
}

#[tokio::test]
async fn writes_use_a_matching_ack_and_round_gain_in_db() {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let unrelated = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let gateway = Gateway::start_in(live_read_config(), &[]).await;
    setup(&gateway, &socket).await;
    let gain_ack = async {
        let (_, sender) = expect_wire(
            &socket,
            json!({"command": "set_channel_gain", "channel": 2, "gain": -6.1}),
        )
        .await;
        unrelated
            .send_to(
                br#"{"command":"set_channel_gain","channel":2,"status":"OK","gain":0.0}"#,
                sender,
            )
            .await
            .unwrap();
        for reply in [
            "unparseable datagram",
            r#"{"command":"get_channel_gain","channel":2,"status":"OK","gain":0.0}"#,
            r#"{"command":"set_channel_gain","channel":1,"status":"OK","gain":0.0}"#,
            r#"{"command":"set_channel_gain","channel":2,"status":"OK","gain":-6.1}"#,
        ] {
            socket.send_to(reply.as_bytes(), sender).await.unwrap();
        }
    };
    let (gain, ()) = tokio::join!(
        async {
            let output = gateway
                .ocagw(&["set", MAC, "Channel 2/Gain", "-6.05"])
                .await;
            json_output(&output)["value"].clone()
        },
        gain_ack,
    );
    assert_eq!(gain, -6.1);

    let mute_ack = async {
        let (_, sender) = expect_wire(
            &socket,
            json!({"command": "set_channel_mute", "channel": 4, "enable": true}),
        )
        .await;
        socket
            .send_to(
                br#"{"command":"set_channel_mute","channel":4,"status":"OK","mute":true}"#,
                sender,
            )
            .await
            .unwrap();
    };
    let (mute, ()) = tokio::join!(
        async {
            let output = gateway.ocagw(&["set", MAC, "Channel 4/Mute", "true"]).await;
            json_output(&output)["value"].clone()
        },
        mute_ack,
    );
    assert_eq!(mute, true);
}

#[tokio::test]
async fn native_send_preserves_raw_json_even_for_an_unknown_vendor_command() {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let gateway = Gateway::start_in(live_read_config(), &[]).await;
    setup(&gateway, &socket).await;
    let request = r#"{ "command" : "future_command", "value" : 42 }"#;
    let reply =
        r#"{ "status": "Error", "command": "future_command", "response": "unknown command" }"#;
    let amplifier = async {
        let (actual, sender) = expect_wire(&socket, serde_json::from_str(request).unwrap()).await;
        assert_eq!(actual, request);
        socket.send_to(reply.as_bytes(), sender).await.unwrap();
    };
    let (native, ()) = tokio::join!(
        async { json_output(&gateway.ocagw(&["native", "send", MAC, request]).await) },
        amplifier,
    );
    assert_eq!(native["reply"], reply);
    assert_eq!(native["bypasses_cache"], true);
    assert_eq!(native["bypasses_confirmation"], true);
    let invalid = gateway.ocagw(&["native", "send", MAC, "not JSON"]).await;
    assert_eq!(invalid.status.code(), Some(2));
}

#[tokio::test]
async fn confirmed_writes_reject_vendor_errors_invalid_values_and_timeouts() {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let gateway = Gateway::start_in(live_read_config(), &[]).await;
    setup(&gateway, &socket).await;
    let expected = json!({"command": "set_channel_gain", "channel": 1, "gain": -6.1});
    for (reply, diagnostic) in [
        (
            r#"{"command":"set_channel_gain","channel":1,"status":"Error","gain":-6.1,"response":"unknown command"}"#,
            "unknown command",
        ),
        (
            r#"{"command":"set_channel_gain","channel":1,"gain":-6.1}"#,
            "no OK status",
        ),
        (
            r#"{"command":"set_channel_gain","channel":1,"status":"OK","gain":"-6.1"}"#,
            "no valid gain",
        ),
        (
            r#"{"command":"set_channel_gain","channel":1,"status":"OK","gain":-6.100000001}"#,
            "write mismatch",
        ),
        (
            r#"{"command":"set_channel_gain","channel":2,"status":"OK","gain":-6.1}"#,
            "timed out",
        ),
    ] {
        let amplifier = async {
            let (_, sender) = expect_wire(&socket, expected.clone()).await;
            socket.send_to(reply.as_bytes(), sender).await.unwrap();
        };
        let (output, ()) = tokio::join!(
            gateway.ocagw(&["set", MAC, "Channel 1/Gain", "-6.1"]),
            amplifier,
        );
        let error = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{error}");
        assert!(error.contains(diagnostic), "{error}");
        assert!(output.stdout.is_empty());
    }

    let amplifier = async {
        let (_, sender) = expect_wire(
            &socket,
            json!({"command": "set_channel_mute", "channel": 3, "enable": false}),
        )
        .await;
        socket
            .send_to(
                br#"{"command":"set_channel_mute","channel":3,"status":"OK","enable":false}"#,
                sender,
            )
            .await
            .unwrap();
    };
    let (output, ()) = tokio::join!(
        gateway.ocagw(&["set", MAC, "Channel 3/Mute", "false"]),
        amplifier,
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("no boolean mute"));
}

#[tokio::test]
async fn restores_one_proxy_per_mac_with_its_name_port_and_native_endpoint() {
    let amplifier = NativeSimulator::bind("127.0.0.1:0".parse().unwrap(), MAC.parse().unwrap())
        .await
        .unwrap();
    let endpoint = amplifier.local_addr().unwrap().to_string();
    let simulator = tokio::spawn(amplifier.run());
    let mut gateway = Gateway::start_in(live_read_config(), &[]).await;
    let args = [add(&endpoint).as_slice(), &["--name", "Front Fill"]].concat();
    let proxy = json_output(&gateway.ocagw(&args).await);
    json_output(&gateway.ocagw(&["set", MAC, "Channel 3/Mute", "true"]).await);

    let duplicate = gateway.ocagw(&add(&endpoint)).await;
    assert_eq!(duplicate.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&duplicate.stderr).contains("already set up"));
    assert_eq!(
        json_output(&gateway.ocagw(&["device", "list"]).await),
        json!([proxy]),
    );

    gateway.daemon.kill().await.unwrap();
    let restored = Gateway::start_in(gateway.config, &[]).await;
    let output = restored.ocagw(&["device", "show", MAC]).await;
    assert_eq!(
        output.status.code(),
        Some(1),
        "simulator has optional telemetry absent"
    );
    let tree: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(tree["mac"], MAC);
    assert_eq!(tree["name"], "Front Fill");
    assert_eq!(tree["port"], proxy["port"]);
    assert_eq!(tree["device_profile"], "LINUS6.4");
    assert_eq!(
        json_output(&restored.ocagw(&["get", MAC, "Channel 3/Mute"]).await)["value"],
        true,
    );
    simulator.abort();
}

#[tokio::test]
async fn restored_proxy_rejects_a_substitute_amplifier_and_recovers_for_the_original_mac() {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut gateway = Gateway::start_in(live_read_config(), &[]).await;
    let proxy = setup(&gateway, &socket).await;
    gateway.daemon.kill().await.unwrap();

    let restored = Gateway::start_in(gateway.config, &[]).await;
    let attempts = async {
        for args in [
            &["set", MAC, "Channel 1/Mute", "true"][..],
            &["get", MAC, "Channel 1/Mute"][..],
            &[
                "native",
                "send",
                MAC,
                r#"{"command":"set_channel_mute","channel":1,"enable":true}"#,
            ][..],
            &["native", "send", MAC, r#"{"command":"get_device_info"}"#][..],
        ] {
            let output = restored.ocagw(args).await;
            let error = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(1), "{error}");
            assert!(output.stdout.is_empty());
        }
        let devices = json_output(&restored.ocagw(&["device", "list"]).await);
        assert_eq!(devices[0]["reachable"], false);
    };
    tokio::select! {
        biased;
        () = serve_substitute(&socket, SUBSTITUTE_MAC, "LINUS6.4") => unreachable!(),
        () = attempts => {},
    }

    // Switch the amplifier identity and state while keeping the Endpoint bound.
    let recover = async {
        assert_eq!(
            json_output(&restored.ocagw(&["get", MAC, "Channel 1/Gain"]).await)["value"],
            -7.5
        );
        assert_eq!(
            json_output(
                &restored
                    .ocagw(&["set", MAC, "Channel 1/Mute", "true"])
                    .await
            )["value"],
            true
        );
        let devices = json_output(&restored.ocagw(&["device", "list"]).await);
        assert_eq!(devices.as_array().unwrap().len(), 1);
        assert_eq!(devices[0]["mac"], MAC);
        assert_eq!(devices[0]["port"], proxy["port"]);
        assert_eq!(devices[0]["reachable"], true);
    };
    tokio::select! {
        biased;
        () = serve_original(&socket) => unreachable!(),
        () = recover => {},
    }
}

async fn serve_original(socket: &UdpSocket) {
    let mut muted = false;
    let mut verified = Default::default();
    loop {
        let (request, sender) = recv_authenticated(socket, &mut verified).await;
        let command = request["command"].as_str().unwrap();
        let channel = &request["channel"];
        let reply = match command {
            "get_channel_gain" => {
                assert_eq!(request, json!({"command": command, "channel": channel}));
                let gain = if channel == 1 { -7.5 } else { 0.0 };
                json!({"command": command, "channel": channel, "status": "OK", "gain": gain})
            }
            "get_channel_mute" => {
                assert_eq!(request, json!({"command": command, "channel": channel}));
                json!({"command": command, "channel": channel, "status": "OK", "mute": channel == 1 && muted})
            }
            "set_channel_mute" => {
                assert_eq!(
                    request,
                    json!({"command": "set_channel_mute", "channel": 1, "enable": true})
                );
                muted = true;
                json!({"command": "set_channel_mute", "channel": 1, "status": "OK", "mute": true})
            }
            _ => switch_read_reply(&request),
        };
        socket
            .send_to(reply.to_string().as_bytes(), sender)
            .await
            .unwrap();
    }
}

async fn serve_substitute(socket: &UdpSocket, mac: &str, model: &str) {
    loop {
        let (request, sender) = recv(socket).await;
        assert_eq!(
            request,
            json!({"command": "get_device_info"}),
            "substitute received a non-identity command",
        );
        reply_identity(socket, sender, mac, model).await;
    }
}

#[tokio::test]
async fn poll_marks_a_setup_proxy_unreachable_when_the_model_changes() {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let config = live_read_config();
    let file = config.path().join("config.yaml");
    let mut contents = fs::read_to_string(&file).unwrap();
    contents.push_str("idle_poll_interval_ms: 100\n");
    fs::write(file, contents).unwrap();
    let gateway = Gateway::start_in(config, &[]).await;
    let proxy = setup(&gateway, &socket).await;
    assert_eq!(proxy["reachable"], true);

    let client = async {
        timeout(Duration::from_secs(2), async {
            loop {
                let devices = json_output(&gateway.ocagw(&["device", "list"]).await);
                if devices[0]["reachable"] == false {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("poll did not mark the Proxy Device unreachable");

        let failed = gateway.ocagw(&["set", MAC, "Channel 2/Gain", "-6.4"]).await;
        let error = String::from_utf8_lossy(&failed.stderr);
        assert_eq!(failed.status.code(), Some(1), "{error}");
        assert!(error.contains("LINUS14"), "{error}");
    };
    tokio::select! {
        biased;
        () = serve_substitute(&socket, MAC, "LINUS14") => unreachable!(),
        () = client => {},
    }
}

#[tokio::test]
async fn ocp1_reports_identity_and_polls_external_changes_after_a_rejected_write() {
    let amplifier = NativeSimulator::bind("127.0.0.1:0".parse().unwrap(), MAC.parse().unwrap())
        .await
        .unwrap();
    let controls = amplifier.controls();
    let endpoint = amplifier.local_addr().unwrap().to_string();
    let simulator = tokio::spawn(amplifier.run());
    let gateway = Gateway::start_in(live_read_config(), &[]).await;
    let proxy = json_output(&gateway.ocagw(&add(&endpoint)).await);
    let port = u16::try_from(proxy["port"].as_u64().unwrap()).unwrap();

    let mut buffer = [0; 1024];
    let mut controller = Controller::connect(port, &mut buffer).await;
    let manager = ONo::new(1);
    let (status, data) = controller
        .command(manager, MethodId::new(3, 3), 0, &[])
        .await;
    assert_eq!(status, OcaStatus::Ok);
    assert_eq!(OcaString::decode(&mut Reader::new(&data)).unwrap().0, MAC);
    let (status, data) = controller
        .command(manager, MethodId::new(3, 21), 0, &[])
        .await;
    assert_eq!(status, OcaStatus::Ok);
    assert_eq!(
        OcaManufacturer::decode(&mut Reader::new(&data))
            .unwrap()
            .name
            .0,
        "CODA Audio",
    );
    let (status, data) = controller
        .command(manager, MethodId::new(3, 22), 0, &[])
        .await;
    assert_eq!(status, OcaStatus::Ok);
    assert_eq!(
        OcaProduct::decode(&mut Reader::new(&data)).unwrap().name.0,
        "LINUS6.4"
    );

    let gain = ONo::new(4097);
    let get = MethodId::new(4, 1);
    let set = MethodId::new(4, 2);
    let (status, _) = controller
        .command(gain, set, 1, &(-6.05_f32).encode_to_vec().unwrap())
        .await;
    assert_eq!(status, OcaStatus::Ok);
    let (status, data) = controller.command(gain, get, 0, &[]).await;
    assert_eq!(status, OcaStatus::Ok);
    let mut data = Reader::new(&data);
    for db in [-6.1, -99.0, 15.0] {
        assert_eq!(f32::decode(&mut data).unwrap(), db);
    }

    let mute = ONo::new(4098);
    controller.subscribe_property_changes(mute).await;
    let (status, data) = controller.command(mute, get, 0, &[]).await;
    assert_eq!(status, OcaStatus::Ok);
    assert_eq!(
        OcaMuteState::decode(&mut Reader::new(&data)).unwrap(),
        OcaMuteState::Unmuted
    );
    controls.drop_next_write();
    let (status, _) = controller
        .command(mute, set, 1, &OcaMuteState::Muted.encode_to_vec().unwrap())
        .await;
    assert_eq!(status, OcaStatus::DeviceError);
    let (status, data) = controller.command(mute, get, 0, &[]).await;
    assert_eq!(status, OcaStatus::Ok);
    assert_eq!(
        OcaMuteState::decode(&mut Reader::new(&data)).unwrap(),
        OcaMuteState::Unmuted
    );

    controls.set_mute(1, true).unwrap();
    let changes = timeout(Duration::from_secs(3), controller.mute_changes(1))
        .await
        .expect("poll did not publish the external mute change");
    assert_eq!(changes, [(mute, OcaMuteState::Muted)]);
    simulator.abort();
}

#[tokio::test]
async fn fallback_enable_uses_distinct_get_and_ack_fields() {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let gateway = Gateway::start_in(live_read_config(), &[]).await;
    setup(&gateway, &socket).await;

    let amplifier = async {
        let (_, sender) = expect_wire(&socket, json!({"command":"get_fall_back_enabled"})).await;
        socket
            .send_to(
                br#"{"command":"get_fall_back_enabled","status":"OK","fall_back_enabled":false}"#,
                sender,
            )
            .await
            .unwrap();
    };
    let (result, ()) = tokio::join!(gateway.ocagw(&["get", MAC, "Fallback Enable"]), amplifier);
    assert_eq!(json_output(&result)["value"], json!({"switch":1}));

    let amplifier = async {
        let (_, sender) = expect_wire(
            &socket,
            json!({"command":"set_fall_back_enabled","enable":true}),
        )
        .await;
        socket
            .send_to(
                br#"{"command":"set_fall_back_enabled","status":"OK","enabled":true}"#,
                sender,
            )
            .await
            .unwrap();
    };
    let (result, ()) = tokio::join!(
        gateway.ocagw(&["set", MAC, "Fallback Enable", "Enabled"]),
        amplifier
    );
    assert_eq!(json_output(&result)["value"], json!({"switch":2}));
}

#[tokio::test]
async fn static_ip_keeps_the_proxy_identity_and_port_after_restart() {
    let amplifier = NativeSimulator::bind("127.0.0.1:0".parse().unwrap(), MAC.parse().unwrap())
        .await
        .unwrap();
    let address = amplifier.local_addr().unwrap();
    let simulator = tokio::spawn(amplifier.run());
    let mut gateway = Gateway::start_in(live_read_config(), &[]).await;
    let proxy = json_output(&gateway.ocagw(&add(&address.to_string())).await);
    json_output(&gateway.ocagw(&["set", MAC, "Channel 2/Gain", "-7.5"]).await);
    let command = [
        "device",
        "set-ip-static",
        MAC,
        "127.0.0.33",
        "255.255.255.0",
    ];
    let result = json_output(&gateway.ocagw(&command).await);
    assert_eq!(
        result,
        json!({"endpoint":format!("127.0.0.33:{}", address.port())})
    );
    gateway.daemon.kill().await.unwrap();

    let restored = Gateway::start_in(gateway.config, &[]).await;
    let listed = json_output(&restored.ocagw(&["device", "list"]).await);
    assert_eq!(listed[0]["mac"], MAC);
    assert_eq!(listed[0]["name"], proxy["name"]);
    assert_eq!(listed[0]["port"], proxy["port"]);
    assert_eq!(
        json_output(&restored.ocagw(&["get", MAC, "Channel 2/Gain"]).await)["value"],
        -7.5
    );
    simulator.abort();
}

#[tokio::test]
async fn channel_errors_without_a_channel_leave_supported_reads_available() {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let gateway = Gateway::start_in(live_read_config(), &[]).await;
    setup(&gateway, &socket).await;

    for (role, command) in [
        (
            "Channel 1/Sine Impedance Measurement",
            "get_channel_sine_impedance_measurement_enable",
        ),
        (
            "Channel 1/Impedance Points",
            "get_channel_impedance_points_list",
        ),
        ("Channel 1/Gain", "get_channel_gain"),
    ] {
        let amplifier = async {
            let (_, sender) = expect_wire(&socket, json!({"command":command,"channel":1})).await;
            let wrong_channel = json!({
                "command": command, "channel": 2, "status": "Error", "response": "wrong channel",
            });
            let unsupported = json!({
                "command": command, "status": "Error", "response": "unknown command",
            });
            for reply in [wrong_channel, unsupported] {
                socket
                    .send_to(reply.to_string().as_bytes(), sender)
                    .await
                    .unwrap();
            }
        };
        let args = ["get", MAC, role];
        let (output, ()) = tokio::join!(gateway.ocagw(&args), amplifier);
        let error = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{error}");
        assert!(error.contains("unknown command"), "{error}");
    }

    let amplifier = async {
        let (_, sender) =
            expect_wire(&socket, json!({"command":"get_channel_mute","channel":1})).await;
        socket
            .send_to(
                br#"{"command":"get_channel_mute","channel":1,"status":"OK","mute":true}"#,
                sender,
            )
            .await
            .unwrap();
    };
    let (output, ()) = tokio::join!(gateway.ocagw(&["get", MAC, "Channel 1/Mute"]), amplifier);
    assert_eq!(json_output(&output)["value"], true);
}

#[tokio::test]
async fn switch_ack_errors_reach_cli_and_ocp1_without_a_false_success() {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let gateway = Gateway::start_in(live_read_config(), &[]).await;
    let proxy = setup(&gateway, &socket).await;
    let port = proxy["port"].as_u64().unwrap() as u16;
    let mut buffer = [0; 1024];
    let mut controller = Controller::connect(port, &mut buffer).await;
    let target = ONo::new(4109);
    let set = MethodId::new(4, 2);
    let expected = json!({"command":"set_fall_back_enabled","enable":true});
    for reply in [
        br#"{"command":"set_fall_back_enabled","status":"OK","fall_back_enabled":true}"#.as_slice(),
        br#"{"command":"set_fall_back_enabled","status":"OK","enabled":"true"}"#,
        br#"{"command":"set_fall_back_enabled","status":"OK","enabled":false}"#,
        br#"{"command":"set_fall_back_enabled","status":"Error","enabled":true,"response":"rejected"}"#,
    ] {
        let amplifier = async {
            let (_, sender) = expect_wire(&socket, expected.clone()).await;
            socket.send_to(reply, sender).await.unwrap();
        };
        let request = 2_u16.to_be_bytes();
        let ((status, _), ()) = tokio::join!(controller.command(target, set, 1, &request), amplifier);
        assert_eq!(status, OcaStatus::DeviceError);
    }
    let amplifier = async {
        let (_, sender) = expect_wire(&socket, expected).await;
        socket
            .send_to(
                br#"{"command":"set_fall_back_enabled","status":"OK","enabled":false}"#,
                sender,
            )
            .await
            .unwrap();
    };
    let (result, ()) = tokio::join!(
        gateway.ocagw(&["set", MAC, "Fallback Enable", "Enabled"]),
        amplifier
    );
    assert_eq!(result.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&result.stderr).contains("write mismatch"));

    let amplifier = async {
        let (_, sender) = expect_wire(&socket, json!({"command":"get_pilot_source"})).await;
        socket
            .send_to(
                br#"{"command":"get_pilot_source","status":"OK","pilot_source":301}"#,
                sender,
            )
            .await
            .unwrap();
    };
    let (result, ()) = tokio::join!(gateway.ocagw(&["get", MAC, "Pilot Source"]), amplifier);
    assert_eq!(result.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&result.stderr).contains("does not provide pilot-source"));
    assert_eq!(
        json_output(
            &gateway
                .ocagw(&["get", MAC, "Pilot Detector/Source ID"])
                .await
        )["value"],
        json!({"number": 301.0}),
    );
}

#[tokio::test]
async fn static_ip_does_not_save_a_destination_with_the_wrong_mac() {
    let original = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let substitute = UdpSocket::bind(("127.0.0.37", original.local_addr().unwrap().port()))
        .await
        .unwrap();
    let mut gateway = Gateway::start_in(live_read_config(), &[]).await;
    let proxy = setup(&gateway, &original).await;
    let original_exchange = async {
        let (_, sender) = expect_wire(
            &original,
            json!({
                "command":"set_ip_static","ip_address":"127.0.0.37","netmask":"255.255.255.0",
            }),
        )
        .await;
        original.send_to(br#"{"command":"set_ip_static","status":"OK","ip_address":"127.0.0.1","netmask":"255.0.0.0"}"#, sender).await.unwrap();
    };
    let target_exchange = async {
        let (preflight, _) = recv(&substitute).await;
        assert_eq!(preflight, json!({"command":"get_device_info"}));
        let (request, sender) = recv(&substitute).await;
        assert_eq!(request, json!({"command":"get_device_info"}));
        substitute.send_to(br#"{"command":"get_device_info","hw_addr":"02:36:84:51:6C:A1","model":"LINUS6.4","ip_addr":"127.0.0.37","ip_mask":"255.255.255.0"}"#, sender).await.unwrap();
    };
    let (result, (), ()) = tokio::join!(
        gateway.ocagw(&[
            "device",
            "set-ip-static",
            MAC,
            "127.0.0.37",
            "255.255.255.0"
        ]),
        original_exchange,
        target_exchange,
    );
    assert_eq!(result.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&result.stderr).contains(SUBSTITUTE_MAC));
    gateway.daemon.kill().await.unwrap();

    let restored = Gateway::start_in(gateway.config, &[]).await;
    let listed = json_output(&restored.ocagw(&["device", "list"]).await);
    assert_eq!(listed[0]["port"], proxy["port"]);
    let amplifier = async {
        let (request, sender) = recv(&original).await;
        assert_eq!(request, json!({"command":"get_device_info"}));
        reply_identity(&original, sender, MAC, "LINUS6.4").await;
    };
    let (result, ()) = tokio::join!(
        restored.ocagw(&["native", "send", MAC, r#"{"command":"get_device_info"}"#]),
        amplifier,
    );
    assert_eq!(json_output(&result)["bypasses_confirmation"], true);
}

#[tokio::test]
async fn raw_actions_preserve_snapshot_whitespace_and_are_not_replayed_on_restart() {
    let amplifier = NativeSimulator::bind("127.0.0.1:0".parse().unwrap(), MAC.parse().unwrap())
        .await
        .unwrap();
    let controls = amplifier.controls();
    let endpoint = amplifier.local_addr().unwrap().to_string();
    let simulator = tokio::spawn(amplifier.run());
    let mut gateway = Gateway::start_in(live_read_config(), &[]).await;
    json_output(&gateway.ocagw(&add(&endpoint)).await);

    let recall = r#"{"command":"set_snapshot","path":"17/17 Delay Rack          "}"#;
    let trimmed = r#"{"command":"set_snapshot","path":"17/17 Delay Rack"}"#;
    assert_eq!(raw(&gateway, trimmed).await["status"], "Error");
    assert_eq!(raw(&gateway, recall).await["status"], "OK");
    assert_eq!(
        raw(&gateway, r#"{"command":"get_snapshot_last_loaded"}"#).await,
        json!({
            "command":"get_snapshot_last_loaded","snapshot_last_loaded":"17/17 Delay Rack          ",
            "conform running state":true,
        })
    );
    assert_eq!(
        json_output(&gateway.ocagw(&["get", MAC, "Channel 1/Gain"]).await)["value"],
        -12.0
    );
    controls.set_group_assigned(true);
    assert_eq!(
        raw(&gateway, r#"{"command":"set_group_clear"}"#).await["status"],
        "OK"
    );
    assert!(!controls.group_assigned());
    controls.set_group_assigned(true);
    controls.set_gain(1, -3.0).unwrap();
    gateway.daemon.kill().await.unwrap();

    let restored = Gateway::start_in(gateway.config, &[]).await;
    assert_eq!(
        json_output(&restored.ocagw(&["get", MAC, "Channel 1/Gain"]).await)["value"],
        -3.0
    );
    assert_eq!(
        raw(&restored, r#"{"command":"get_snapshot_last_loaded"}"#).await["conform running state"],
        false
    );
    assert!(controls.group_assigned());
    simulator.abort();
}

#[tokio::test]
async fn raw_readback_uses_one_aggregate_request_and_preserves_wire_fields() {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let gateway = Gateway::start_in(live_read_config(), &[]).await;
    setup(&gateway, &socket).await;
    let reply = r#"{ "command":"get_readback", "status":"OK", "V1":-80.0, "I1":0.0, "TEMP":31, "AMPON":false, "AES1FS":"Unknown" }"#;
    let amplifier = async {
        let (request, sender) = recv_verified(&socket).await;
        assert_eq!(request, r#"{"command":"get_readback"}"#);
        socket.send_to(reply.as_bytes(), sender).await.unwrap();
        let mut bytes = [0; 4096];
        assert!(
            timeout(Duration::from_millis(100), socket.recv_from(&mut bytes))
                .await
                .is_err()
        );
    };
    let (result, ()) = tokio::join!(
        gateway.ocagw(&["native", "send", MAC, r#"{"command":"get_readback"}"#]),
        amplifier,
    );
    assert_eq!(json_output(&result)["reply"], reply);
}

async fn raw(gateway: &Gateway, request: &str) -> Value {
    let result = json_output(&gateway.ocagw(&["native", "send", MAC, request]).await);
    serde_json::from_str(result["reply"].as_str().unwrap()).unwrap()
}

#[tokio::test]
async fn static_ip_verifies_a_delayed_move_after_the_ack_is_lost() {
    let original = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let destination = UdpSocket::bind(("127.0.0.42", original.local_addr().unwrap().port()))
        .await
        .unwrap();
    let gateway = Gateway::start_in(live_read_config(), &[]).await;
    setup(&gateway, &original).await;
    let amplifier = async {
        let (request, _) = recv_verified(&original).await;
        assert_eq!(
            serde_json::from_str::<Value>(&request).unwrap(),
            json!({"command":"set_ip_static","ip_address":"127.0.0.42","netmask":"255.255.255.0"})
        );
        // Discard any queued preflight and the first probe after the missing ACK.
        let mut bytes = [0; 1024];
        while destination.try_recv_from(&mut bytes).is_ok() {}
        let (probe, _) = recv(&destination).await;
        assert_eq!(probe, json!({"command":"get_device_info"}));
        let (probe, sender) = recv(&destination).await;
        assert_eq!(probe, json!({"command":"get_device_info"}));
        reply_network_identity(&destination, sender, MAC).await;
    };
    let command = [
        "device",
        "set-ip-static",
        MAC,
        "127.0.0.42",
        "255.255.255.0",
    ];
    let mut request = std::pin::pin!(gateway.ocagw(&command));
    tokio::select! {
        result = &mut request => panic!("configuration returned before verification: {}", String::from_utf8_lossy(&result.stderr)),
        () = amplifier => {}
    }
    assert_eq!(
        json_output(&request.await)["endpoint"],
        destination.local_addr().unwrap().to_string()
    );
    assert_no_packet(&original).await;
}

async fn reply_network_identity(socket: &UdpSocket, sender: SocketAddr, mac: &str) {
    let reply = json!({
        "command":"get_device_info","hw_addr":mac,"model":"LINUS6.4",
        "ip_addr":socket.local_addr().unwrap().ip(),"ip_mask":"255.255.255.0",
    });
    socket
        .send_to(reply.to_string().as_bytes(), sender)
        .await
        .unwrap();
}

#[tokio::test]
async fn static_ip_destination_and_proxy_stay_reserved_during_a_move() {
    let source = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let port = source.local_addr().unwrap().port();
    let other = UdpSocket::bind(("127.0.0.43", port)).await.unwrap();
    let destination = UdpSocket::bind(("127.0.0.44", port)).await.unwrap();
    let gateway = Gateway::start_in(live_read_config(), &[]).await;
    setup(&gateway, &source).await;
    setup_other(&gateway, &other).await;

    let first = [
        "device",
        "set-ip-static",
        MAC,
        "127.0.0.44",
        "255.255.255.0",
    ];
    let mut moving = std::pin::pin!(gateway.ocagw(&first));
    let exercise = async {
        let (request, sender) = recv_verified(&source).await;
        assert_eq!(
            serde_json::from_str::<Value>(&request).unwrap()["command"],
            "set_ip_static"
        );
        source.send_to(br#"{"command":"set_ip_static","status":"OK","ip_address":"127.0.0.1","netmask":"255.0.0.0"}"#, sender).await.unwrap();

        let second = [
            "device",
            "set-ip-static",
            SUBSTITUTE_MAC,
            "127.0.0.44",
            "255.255.255.0",
        ];
        let conflict = tokio::select! {
            result = gateway.ocagw(&second) => result,
            (request, _) = recv(&other) => panic!("a second move contacted its source: {request}"),
        };
        assert_conflict(&conflict, "destination");

        let target = destination.local_addr().unwrap().to_string();
        let setup = gateway.ocagw(&add(&target)).await;
        assert_conflict(&setup, "in use");

        let removal = gateway.ocagw(&["device", "remove", MAC]).await;
        assert_conflict(&removal, "in progress");

        // A held move has no effect on a command on another MAC.
        let unrelated = async {
            let (request, sender) = recv(&other).await;
            assert_eq!(request, json!({"command":"get_device_info"}));
            reply_identity(&other, sender, SUBSTITUTE_MAC, "LINUS6.4").await;
        };
        let (result, ()) = tokio::join!(
            gateway.ocagw(&[
                "native",
                "send",
                SUBSTITUTE_MAC,
                r#"{"command":"get_device_info"}"#
            ]),
            unrelated,
        );
        assert_eq!(json_output(&result)["bypasses_confirmation"], true);

        // Skip any probes with expired reply sockets and keep replying until success.
        loop {
            let (request, sender) = recv(&destination).await;
            assert_eq!(request, json!({"command":"get_device_info"}));
            reply_network_identity(&destination, sender, MAC).await;
        }
    };
    let result = tokio::select! {
        result = &mut moving => result,
        () = exercise => unreachable!(),
    };
    assert_eq!(
        json_output(&result)["endpoint"],
        destination.local_addr().unwrap().to_string()
    );
    let removed = json_output(&gateway.ocagw(&["device", "remove", MAC]).await);
    assert_eq!(removed["mac"], MAC);
}

async fn setup_other(gateway: &Gateway, socket: &UdpSocket) {
    let endpoint = socket.local_addr().unwrap().to_string();
    let args = add(&endpoint);
    let amplify = async {
        let (request, sender) = recv(socket).await;
        assert_eq!(request, json!({"command":"get_device_info"}));
        reply_identity(socket, sender, SUBSTITUTE_MAC, "LINUS6.4").await;
    };
    let (result, ()) = tokio::join!(gateway.ocagw(&args), amplify);
    assert_eq!(json_output(&result)["mac"], SUBSTITUTE_MAC);
}

fn assert_conflict(result: &Output, message: &str) {
    let error = String::from_utf8_lossy(&result.stderr);
    assert_eq!(result.status.code(), Some(2), "{error}");
    assert!(error.contains(message), "{error}");
}

#[tokio::test]
async fn static_ip_keeps_diagnostic_access_when_save_fails_and_retry_does_not_send_set() {
    let source = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let destination = UdpSocket::bind(("127.0.0.45", source.local_addr().unwrap().port()))
        .await
        .unwrap();
    let mut gateway = Gateway::start_in(live_read_config(), &[]).await;
    let proxy = setup(&gateway, &source).await;
    let file = gateway.config.path().join("config.yaml");
    let backup = gateway.config.path().join("config-before-move.yaml");
    fs::rename(&file, &backup).unwrap();
    // Config saves use an atomic rename. A directory at the destination makes
    // that rename fail even when the daemon's user has elevated permissions.
    fs::create_dir(&file).unwrap();

    let command = [
        "device",
        "set-ip-static",
        MAC,
        "127.0.0.45",
        "255.255.255.0",
    ];
    let amplifier = async {
        let (preflight, _) = recv(&destination).await;
        assert_eq!(preflight, json!({"command":"get_device_info"}));
        let (request, peer) = recv_verified(&source).await;
        assert_eq!(
            serde_json::from_str::<Value>(&request).unwrap(),
            json!({"command":"set_ip_static","ip_address":"127.0.0.45","netmask":"255.255.255.0"})
        );
        source.send_to(br#"{"command":"set_ip_static","status":"OK","ip_address":"127.0.0.1","netmask":"255.0.0.0"}"#, peer).await.unwrap();
        answer_network_probe(&destination, MAC).await;
    };
    let (result, ()) = tokio::join!(gateway.ocagw(&command), amplifier);
    let error = String::from_utf8_lossy(&result.stderr);
    assert_eq!(result.status.code(), Some(1), "{error}");
    assert!(error.contains("could not save the Endpoint"), "{error}");
    assert!(
        error.contains(&destination.local_addr().unwrap().to_string()),
        "{error}"
    );

    let (reply, ()) = tokio::join!(
        raw(&gateway, r#"{"command":"get_device_info"}"#),
        answer_network_probe(&destination, MAC),
    );
    assert_eq!(reply["ip_addr"], "127.0.0.45");

    fs::remove_dir(&file).unwrap();
    fs::rename(&backup, &file).unwrap();
    gateway.daemon.kill().await.unwrap();
    let mut restored = Gateway::start_in(gateway.config, &[]).await;
    // The restarted daemon still has the old address on disk. A successful
    // retry may only read identity at the requested destination.
    let amplifier = async {
        answer_network_probe(&destination, MAC).await;
        tokio::join!(assert_no_packet(&source), assert_no_packet(&destination));
    };
    let (result, ()) = tokio::join!(restored.ocagw(&command), amplifier);
    assert_eq!(
        json_output(&result)["endpoint"],
        destination.local_addr().unwrap().to_string()
    );

    restored.daemon.kill().await.unwrap();
    let restored = Gateway::start_in(restored.config, &[]).await;
    assert_eq!(
        json_output(&restored.ocagw(&["device", "list"]).await)[0]["port"],
        proxy["port"]
    );
    let (reply, ()) = tokio::join!(
        raw(&restored, r#"{"command":"get_device_info"}"#),
        answer_network_probe(&destination, MAC),
    );
    assert_eq!(reply["ip_addr"], "127.0.0.45");
}

#[tokio::test]
async fn static_ip_does_not_probe_past_an_explicit_rejection() {
    let source = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let destination = UdpSocket::bind(("127.0.0.46", source.local_addr().unwrap().port()))
        .await
        .unwrap();
    let gateway = Gateway::start_in(live_read_config(), &[]).await;
    setup(&gateway, &source).await;
    let amplifier = async {
        let (probe, _) = recv(&destination).await;
        assert_eq!(probe, json!({"command":"get_device_info"}));
        let (request, sender) = recv_verified(&source).await;
        assert_eq!(
            serde_json::from_str::<Value>(&request).unwrap()["command"],
            "set_ip_static"
        );
        source.send_to(br#"{"command":"set_ip_static","status":"Error","response":"rejected by amplifier"}"#, sender).await.unwrap();

        let mut bytes = [0; 1024];
        if let Ok(Ok((length, sender))) = timeout(
            Duration::from_millis(300),
            destination.recv_from(&mut bytes),
        )
        .await
        {
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes[..length]).unwrap(),
                json!({"command":"get_device_info"})
            );
            reply_network_identity(&destination, sender, MAC).await;
            panic!("a rejected command queried the destination");
        }
    };
    let (result, ()) = tokio::join!(
        gateway.ocagw(&[
            "device",
            "set-ip-static",
            MAC,
            "127.0.0.46",
            "255.255.255.0"
        ]),
        amplifier,
    );
    assert_eq!(result.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&result.stderr).contains("rejected by amplifier"));
}

#[tokio::test]
async fn static_ip_refuses_an_occupied_live_destination_before_writing() {
    let source = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let destination = UdpSocket::bind(("127.0.0.47", source.local_addr().unwrap().port()))
        .await
        .unwrap();
    let gateway = Gateway::start_in(live_read_config(), &[]).await;
    setup(&gateway, &source).await;
    let amplifier = async {
        answer_network_probe(&destination, SUBSTITUTE_MAC).await;
        tokio::join!(assert_no_packet(&source), assert_no_packet(&destination));
    };
    let (result, ()) = tokio::join!(
        gateway.ocagw(&[
            "device",
            "set-ip-static",
            MAC,
            "127.0.0.47",
            "255.255.255.0"
        ]),
        amplifier,
    );
    assert_conflict(&result, SUBSTITUTE_MAC);
}

#[tokio::test]
async fn static_ip_respects_an_endpoint_setup_that_started_first() {
    let source = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let destination = UdpSocket::bind(("127.0.0.48", source.local_addr().unwrap().port()))
        .await
        .unwrap();
    let gateway = Gateway::start_in(live_read_config(), &[]).await;
    setup(&gateway, &source).await;
    let target = destination.local_addr().unwrap().to_string();
    let args = add(&target);
    let mut setting_up = std::pin::pin!(gateway.ocagw(&args));

    let exercise = async {
        let (probe, sender) = recv(&destination).await;
        assert_eq!(probe, json!({"command":"get_device_info"}));
        let change = [
            "device",
            "set-ip-static",
            MAC,
            "127.0.0.48",
            "255.255.255.0",
        ];
        let conflict = tokio::select! {
            result = gateway.ocagw(&change) => result,
            (request, _) = recv(&destination) => panic!("a move queried the destination during setup: {request}"),
        };
        assert_conflict(&conflict, "destination");
        reply_network_identity(&destination, sender, SUBSTITUTE_MAC).await;
    };
    tokio::select! {
        result = &mut setting_up => panic!("setup finished prematurely: {}", String::from_utf8_lossy(&result.stderr)),
        () = exercise => {}
    }
    assert_eq!(json_output(&setting_up.await)["mac"], SUBSTITUTE_MAC);

    let result = gateway
        .ocagw(&[
            "device",
            "set-ip-static",
            MAC,
            "127.0.0.48",
            "255.255.255.0",
        ])
        .await;
    assert_conflict(&result, "assigned");
}

async fn answer_network_probe(socket: &UdpSocket, mac: &str) {
    let (request, sender) = recv(socket).await;
    assert_eq!(request, json!({"command":"get_device_info"}));
    reply_network_identity(socket, sender, mac).await;
}

async fn assert_no_packet(socket: &UdpSocket) {
    let mut buffer = [0; 1024];
    if let Ok(Ok((length, _))) =
        timeout(Duration::from_millis(100), socket.recv_from(&mut buffer)).await
    {
        panic!(
            "unexpected UDP request: {:?}",
            String::from_utf8_lossy(&buffer[..length])
        );
    }
}

#[tokio::test]
async fn channel_delay_compares_integer_and_fractional_acks_at_ocp_float32_precision() {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let gateway = Gateway::start_in(sparse_poll_config(), &[]).await;
    let proxy = setup(&gateway, &socket).await;
    let mut buffer = [0; 1024];
    let mut client = Controller::connect(proxy["port"].as_u64().unwrap() as u16, &mut buffer).await;
    let params = 0.1_f32.to_be_bytes();
    let delay = ONo::new(4200);
    for (ack, expected) in [
        (json!(100), OcaStatus::Ok),
        (json!(100.000_001_49), OcaStatus::Ok),
        (json!(100.000_01), OcaStatus::DeviceError),
    ] {
        let wire = async {
            let (_, sender) = expect_wire(
                &socket,
                json!({
                    "command": "set_channel_delay", "channel": 1, "delay": 100.0,
                }),
            )
            .await;
            let response = json!({
                "command": "set_channel_delay", "channel": 1, "delay": ack, "status": "OK",
            });
            socket
                .send_to(response.to_string().as_bytes(), sender)
                .await
                .unwrap();
        };
        let ((status, _), ()) =
            tokio::join!(client.command(delay, MethodId::new(4, 2), 1, &params), wire,);
        assert_eq!(status, expected, "native ACK delay {ack} ms");
        if status == OcaStatus::Ok {
            let (status, data) = client.command(delay, MethodId::new(4, 1), 0, &[]).await;
            assert_eq!(status, OcaStatus::Ok);
            assert_eq!(f32::decode(&mut Reader::new(&data)).unwrap(), 0.1);
        }
    }
}

fn sparse_poll_config() -> TempDir {
    let config = live_read_config();
    fs::write(
        config.path().join("config.yaml"),
        "proxy_advertise_mdns: false\nproxy_port_min: 0\nproxy_port_max: 0\nactive_poll_interval_ms: 60000\nidle_poll_interval_ms: 60000\ncoda_linus64_reply_timeout_ms: 500\n",
    )
    .unwrap();
    config
}

#[tokio::test]
async fn coherent_readback_shares_one_transaction_and_leaves_other_proxy_responsive() {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let gateway = Gateway::start_in(sparse_poll_config(), &[]).await;
    let proxy = setup(&gateway, &socket).await;
    let port = proxy["port"].as_u64().unwrap() as u16;
    let other = NativeSimulator::bind(
        "127.0.0.1:0".parse().unwrap(),
        SUBSTITUTE_MAC.parse().unwrap(),
    )
    .await
    .unwrap();
    let endpoint = other.local_addr().unwrap().to_string();
    let simulator = tokio::spawn(other.run());
    let other_proxy = json_output(&gateway.ocagw(&add(&endpoint)).await);
    let mut buffer_a = [0; 1024];
    let mut buffer_b = [0; 1024];
    let mut buffer_c = [0; 1024];
    let client_a = Controller::connect(port, &mut buffer_a);
    let client_b = Controller::connect(port, &mut buffer_b);
    let client_c = Controller::connect(other_proxy["port"].as_u64().unwrap() as u16, &mut buffer_c);
    let (mut client_a, mut client_b, mut client_c) = tokio::join!(client_a, client_b, client_c);

    let method = MethodId::new(5, 1);
    let reads = async {
        tokio::join!(
            client_a.command(ONo::new(4204), method, 0, &[]),
            client_b.command(ONo::new(4205), method, 0, &[]),
        )
    };
    let wire = async {
        let (_, sender) = expect_wire(&socket, json!({"command":"get_readback"})).await;
        let (status, data) = timeout(
            Duration::from_millis(250),
            client_c.command(ONo::new(4097), MethodId::new(4, 1), 0, &[]),
        )
        .await
        .expect("other Proxy Device was blocked by the readback");
        assert_eq!(status, OcaStatus::Ok);
        assert_eq!(f32::decode(&mut Reader::new(&data)).unwrap(), 0.0);
        socket
            .send_to(
                br#"{"command":"get_readback","status":"OK","V1":-36.5,"I1":1.125}"#,
                sender,
            )
            .await
            .unwrap();
    };
    let (((voltage, volts), (current, amps)), ()) = tokio::join!(reads, wire);
    assert_eq!(voltage, OcaStatus::Ok);
    assert_eq!(current, OcaStatus::Ok);
    assert_eq!(f32::decode(&mut Reader::new(&volts)).unwrap(), -36.5);
    assert_eq!(f32::decode(&mut Reader::new(&amps)).unwrap(), 1.125);
    let (status, _) = client_a.command(ONo::new(4206), method, 0, &[]).await;
    assert_eq!(
        status,
        OcaStatus::DeviceError,
        "missing gain reduction became a value"
    );
    let (status, _) = client_a
        .command(
            ONo::new(4204),
            MethodId::new(5, 2),
            1,
            &0.0_f32.to_be_bytes(),
        )
        .await;
    assert_ne!(status, OcaStatus::Ok, "a read-only sensor accepted a write");
    assert_no_packet(&socket).await;
    simulator.abort();
}

#[tokio::test]
async fn actions_validate_before_wire_execute_identical_requests_and_reject_wrong_ack() {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let gateway = Gateway::start_in(sparse_poll_config(), &[]).await;
    let proxy = setup(&gateway, &socket).await;
    let mut buffer = [0; 1024];
    let mut controller =
        Controller::connect(proxy["port"].as_u64().unwrap() as u16, &mut buffer).await;
    let identify = ONo::new(4306);
    let get = MethodId::new(5, 1);
    let set = MethodId::new(5, 2);
    let (status, data) = controller.command(identify, get, 0, &[]).await;
    assert_eq!(status, OcaStatus::Ok);
    assert_eq!(OcaString::decode_exact(&data).unwrap().0, "null");

    let invalid = OcaString::new(r#"{"enabled":true,"duration_seconds":-1}"#)
        .encode_to_vec()
        .unwrap();
    let (status, _) = controller.command(identify, set, 1, &invalid).await;
    assert_eq!(status, OcaStatus::BadFormat);
    assert_no_packet(&socket).await;

    let request = r#"{"enabled":true,"duration_seconds":3}"#;
    let params = OcaString::new(request).encode_to_vec().unwrap();
    for _ in 0..2 {
        let wire = async {
            let (_, sender) = expect_wire(
                &socket,
                json!({"command":"set_identify","time":3.0,"enable":true}),
            )
            .await;
            socket
                .send_to(
                    br#"{"command":"set_identify","status":"OK","identify":true}"#,
                    sender,
                )
                .await
                .unwrap();
        };
        let ((status, _), ()) = tokio::join!(controller.command(identify, set, 1, &params), wire);
        assert_eq!(status, OcaStatus::Ok);
    }

    let attempt = OcaString::new(r#"{"enabled":false,"duration_seconds":0}"#)
        .encode_to_vec()
        .unwrap();
    let wire = async {
        let (_, sender) = expect_wire(
            &socket,
            json!({"command":"set_identify","time":0.0,"enable":false}),
        )
        .await;
        socket
            .send_to(
                br#"{"command":"set_group_clear","status":"OK","identify":false}"#,
                sender,
            )
            .await
            .unwrap();
        socket
            .send_to(
                br#"{"command":"set_identify","status":"OK","identify":true}"#,
                sender,
            )
            .await
            .unwrap();
    };
    let ((status, _), ()) = tokio::join!(controller.command(identify, set, 1, &attempt), wire);
    assert_eq!(status, OcaStatus::DeviceError);
    let (status, data) = controller.command(identify, get, 0, &[]).await;
    assert_eq!(status, OcaStatus::Ok);
    assert_eq!(
        serde_json::from_str::<Value>(OcaString::decode_exact(&data).unwrap().0).unwrap(),
        serde_json::from_str::<Value>(request).unwrap()
    );
    assert_no_packet(&socket).await;
}

#[tokio::test]
async fn impedance_write_rejects_a_partial_list_ack_on_ocp1() {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let gateway = Gateway::start_in(sparse_poll_config(), &[]).await;
    let proxy = setup(&gateway, &socket).await;
    let mut buffer = [0; 1024];
    let mut controller =
        Controller::connect(proxy["port"].as_u64().unwrap() as u16, &mut buffer).await;
    let points =
        r#"[{"freq":60,"min":2,"max":16,"level":1.2},{"freq":120,"min":4,"max":10,"level":0.5}]"#;
    let params = OcaString::new(points).encode_to_vec().unwrap();
    let wire = async {
        let (text, sender) = recv_verified(&socket).await;
        let request: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(request["command"], "set_channel_impedance_points_list");
        assert_eq!(request["channel"], 1);
        assert_eq!(
            request["impedance_points_list"].as_array().unwrap().len(),
            2
        );
        let point = &request["impedance_points_list"][0];
        assert_eq!(point["level"], 1.2);
        let ack = json!({"command": request["command"], "status": "OK", "channel": 1,
            "impedance_points_list": [point]});
        socket
            .send_to(ack.to_string().as_bytes(), sender)
            .await
            .unwrap();
    };
    let ((status, _), ()) = tokio::join!(
        controller.command(ONo::new(4202), MethodId::new(5, 2), 1, &params),
        wire
    );
    assert_eq!(status, OcaStatus::DeviceError);
}

#[tokio::test]
async fn ocp1_static_ipv4_rejects_another_macs_destination_before_sending_a_set() {
    let source = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let port = source.local_addr().unwrap().port();
    let destination = UdpSocket::bind(("127.0.0.37", port)).await.unwrap();
    let gateway = Gateway::start_in(sparse_poll_config(), &[]).await;
    let proxy = setup(&gateway, &source).await;
    let mut buffer = [0; 1024];
    let mut client = Controller::connect(proxy["port"].as_u64().unwrap() as u16, &mut buffer).await;
    let params = OcaString::new(r#"{"address":"127.0.0.37","netmask":"255.255.255.0"}"#)
        .encode_to_vec()
        .unwrap();
    let wire = async {
        let (request, sender) = recv(&destination).await;
        assert_eq!(request, json!({"command": "get_device_info"}));
        reply_identity(&destination, sender, SUBSTITUTE_MAC, "LINUS6.4").await;
    };
    let ((status, _), ()) = tokio::join!(
        client.command(ONo::new(4310), MethodId::new(5, 2), 1, &params),
        wire
    );
    assert_eq!(status, OcaStatus::DeviceError);
    let (status, data) = client
        .command(ONo::new(4310), MethodId::new(5, 1), 0, &[])
        .await;
    assert_eq!(status, OcaStatus::Ok);
    assert_eq!(OcaString::decode_exact(&data).unwrap().0, "null");
    tokio::join!(assert_no_packet(&source), assert_no_packet(&destination));
    let config = fs::read_to_string(gateway.config.path().join("config.yaml")).unwrap();
    let config: Value = serde_yaml_ng::from_str(&config).unwrap();
    let endpoint = &config["proxies"][MAC]["last_known_endpoint"];
    assert_eq!(endpoint["host"], "127.0.0.1");
    assert_eq!(endpoint["port"], port);
}

#[tokio::test]
async fn ocp1_identify_and_group_clear_repeat_and_are_not_replayed_after_restart() {
    let simulator = NativeSimulator::bind("127.0.0.1:0".parse().unwrap(), MAC.parse().unwrap())
        .await
        .unwrap();
    let controls = simulator.controls();
    let endpoint = simulator.local_addr().unwrap().to_string();
    let simulator = tokio::spawn(simulator.run());
    let mut gateway = Gateway::start_in(sparse_poll_config(), &[]).await;
    let proxy = json_output(&gateway.ocagw(&add(&endpoint)).await);
    let port = proxy["port"].as_u64().unwrap() as u16;
    let mut buffer = [0; 1024];
    let mut controller = Controller::connect(port, &mut buffer).await;
    let set = MethodId::new(5, 2);
    let empty = OcaString::new("{}").encode_to_vec().unwrap();
    let identify = OcaString::new(r#"{"enabled":true,"duration_seconds":0.4}"#)
        .encode_to_vec()
        .unwrap();
    for _ in 0..2 {
        controls.set_group_assigned(true);
        assert_eq!(
            controller.command(ONo::new(4307), set, 1, &empty).await.0,
            OcaStatus::Ok
        );
        assert!(!controls.group_assigned());
        assert_eq!(
            controller
                .command(ONo::new(4306), set, 1, &identify)
                .await
                .0,
            OcaStatus::Ok
        );
        assert!(controls.identifying());
        tokio::time::sleep(Duration::from_millis(450)).await;
        assert!(!controls.identifying());
    }

    controls.set_group_assigned(true);
    gateway.daemon.kill().await.unwrap();
    let _restored = Gateway::start_in(gateway.config, &[]).await;
    let mut buffer = [0; 1024];
    let mut controller = Controller::connect(port, &mut buffer).await;
    for ono in [4306, 4307] {
        let (status, data) = controller
            .command(ONo::new(ono), MethodId::new(5, 1), 0, &[])
            .await;
        assert_eq!(status, OcaStatus::Ok);
        assert_eq!(OcaString::decode_exact(&data).unwrap().0, "null");
    }
    assert!(controls.group_assigned());
    assert!(!controls.identifying());
    simulator.abort();
}

#[tokio::test]
async fn ocp1_catalogue_correlates_unlabelled_file_replies_to_verbatim_folders() {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let gateway = Gateway::start_in(sparse_poll_config(), &[]).await;
    let proxy = setup(&gateway, &socket).await;
    let mut buffer = [0; 4096];
    let mut controller =
        Controller::connect(proxy["port"].as_u64().unwrap() as u16, &mut buffer).await;
    let wire = async {
        let (_, folders) = expect_wire(&socket, json!({"command":"get_snapshot_folders"})).await;
        socket
            .send_to(
                br#"{"command":"get_snapshot_folders","folders":["1","House Left  "]}"#,
                folders,
            )
            .await
            .unwrap();
        let (_, first) = expect_wire(
            &socket,
            json!({"command":"get_snapshot_files","folder":"1"}),
        )
        .await;
        assert_ne!(first, folders);
        let first_files = br#"{"command":"get_snapshot_files","files":["1 Balcony             "]}"#;
        socket.send_to(first_files, first).await.unwrap();
        let (_, second) = expect_wire(
            &socket,
            json!({"command":"get_snapshot_files","folder":"House Left  "}),
        )
        .await;
        assert_ne!(first, second);
        // A duplicate first reply must never become the second folder's files.
        socket.send_to(first_files, first).await.unwrap();
        socket
            .send_to(
                br#"{"command":"get_snapshot_files","files":["House Left  "]}"#,
                second,
            )
            .await
            .unwrap();
    };
    let ((status, catalogue), ()) = tokio::join!(
        controller.command(ONo::new(4321), MethodId::new(5, 1), 0, &[]),
        wire
    );
    assert_eq!(status, OcaStatus::Ok);
    let text = OcaString::decode_exact(&catalogue).unwrap().0;
    assert_eq!(
        serde_json::from_str::<Value>(text).unwrap(),
        json!({
            "folders": [
                {"folder":"1", "files":["1 Balcony             "]},
                {"folder":"House Left  ", "files":["House Left  "]},
            ]
        })
    );
}

#[tokio::test]
async fn ordinary_ocp1_edits_notify_snapshot_subscribers_without_periodic_polling() {
    use oca_device::{
        oca_codec::Message,
        oca_types::{OcaPropertyChangeType, PropertyId},
    };

    let amplifier = NativeSimulator::bind("127.0.0.1:0".parse().unwrap(), MAC.parse().unwrap())
        .await
        .unwrap();
    let endpoint = amplifier.local_addr().unwrap().to_string();
    let simulator = tokio::spawn(amplifier.run());
    let gateway = Gateway::start_in(sparse_poll_config(), &[]).await;
    let proxy = json_output(&gateway.ocagw(&add(&endpoint)).await);
    let port = proxy["port"].as_u64().unwrap() as u16;
    let mut storage = [0; 1024];
    let mut controller = Controller::connect(port, &mut storage).await;
    let conforms = ONo::new(4323);
    let recall = r#"{"command":"set_snapshot","path":"17/17 Delay Rack          "}"#;
    let cases = [
        (
            "absolute gain",
            4097,
            MethodId::new(4, 2),
            (-9.0_f32).to_be_bytes().to_vec(),
        ),
        (
            "delay",
            4200,
            MethodId::new(4, 2),
            0.1_f32.to_be_bytes().to_vec(),
        ),
        (
            "impedance list",
            4202,
            MethodId::new(5, 2),
            OcaString::new(r#"[{"freq":60,"min":2,"max":16,"level":1.25}]"#)
                .encode_to_vec()
                .unwrap(),
        ),
        (
            "fallback enable",
            4109,
            MethodId::new(4, 2),
            2_u16.to_be_bytes().to_vec(),
        ),
        (
            "pilot frequency",
            4331,
            MethodId::new(4, 2),
            19_000.0_f32.to_be_bytes().to_vec(),
        ),
    ];
    for (name, ono, method, parameters) in cases {
        assert_eq!(raw(&gateway, recall).await["status"], "OK");
        // Expire the previous edit's sample before priming this trial.
        tokio::time::sleep(Duration::from_millis(120)).await;
        let (status, data) = controller
            .command(conforms, MethodId::new(5, 1), 0, &[])
            .await;
        assert_eq!(status, OcaStatus::Ok);
        assert!(bool::decode_exact(&data).unwrap(), "{name}");

        let mut storage = [0; 1024];
        let mut observer = Controller::connect(port, &mut storage).await;
        observer.subscribe_property_changes(conforms).await;
        let (status, _) = controller
            .command(ONo::new(ono), method, 1, &parameters)
            .await;
        assert_eq!(status, OcaStatus::Ok, "{name}");
        let changed = timeout(
            Duration::from_millis(700),
            observer.read(|message| {
                let Message::Notification2(event) = message else {
                    return None;
                };
                if event.emitter != conforms {
                    return None;
                }
                let mut reader = Reader::new(event.data);
                assert_eq!(
                    PropertyId::decode(&mut reader).unwrap(),
                    PropertyId::new(5, 1)
                );
                let reading = bool::decode(&mut reader).unwrap();
                assert_eq!(
                    OcaPropertyChangeType::decode(&mut reader).unwrap(),
                    OcaPropertyChangeType::CurrentChanged
                );
                Some(reading)
            }),
        )
        .await
        .unwrap_or_else(|_| panic!("no snapshot conformance notification after {name}"));
        assert!(!changed, "{name}");
        let (status, data) = controller
            .command(conforms, MethodId::new(5, 1), 0, &[])
            .await;
        assert_eq!(status, OcaStatus::Ok);
        assert!(!bool::decode_exact(&data).unwrap(), "{name}");
    }
    simulator.abort();
}

#[tokio::test]
async fn rejected_ocp1_edit_leaves_confirmed_snapshot_state_intact() {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let gateway = Gateway::start_in(sparse_poll_config(), &[]).await;
    let proxy = setup(&gateway, &socket).await;
    let mut buffer = [0; 1024];
    let mut controller =
        Controller::connect(proxy["port"].as_u64().unwrap() as u16, &mut buffer).await;
    let conforms = ONo::new(4323);
    let get = MethodId::new(5, 1);
    let fixture = async {
        let (_, sender) = expect_wire(&socket, json!({"command":"get_snapshot_last_loaded"})).await;
        socket.send_to(br#"{"command":"get_snapshot_last_loaded","snapshot_last_loaded":"17/17 Delay Rack          ","conform running state":true}"#, sender).await.unwrap();
    };
    let ((status, data), ()) = tokio::join!(controller.command(conforms, get, 0, &[]), fixture);
    assert_eq!(status, OcaStatus::Ok);
    assert!(bool::decode_exact(&data).unwrap());
    let fixture = async {
        let (_, sender) = expect_wire(
            &socket,
            json!({
                "command":"set_channel_gain","channel":1,"gain":-6.0,
            }),
        )
        .await;
        socket.send_to(br#"{"command":"set_channel_gain","channel":1,"status":"Error","response":"rejected"}"#, sender).await.unwrap();
    };
    let setting = (-6.0_f32).to_be_bytes();
    let ((status, _), ()) = tokio::join!(
        controller.command(ONo::new(4097), MethodId::new(4, 2), 1, &setting),
        fixture,
    );
    assert_eq!(status, OcaStatus::DeviceError);
    let ((status, data), ()) = tokio::join!(
        controller.command(conforms, get, 0, &[]),
        assert_no_packet(&socket)
    );
    assert_eq!(status, OcaStatus::Ok);
    assert!(bool::decode_exact(&data).unwrap());
}

#[tokio::test]
async fn snapshot_readback_distinguishes_missing_fields_from_vendor_error() {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let gateway = Gateway::start_in(sparse_poll_config(), &[]).await;
    let proxy = setup(&gateway, &socket).await;
    let mut buffer = [0; 1024];
    let mut controller =
        Controller::connect(proxy["port"].as_u64().unwrap() as u16, &mut buffer).await;
    let last = ONo::new(4322);
    let conforms = ONo::new(4323);
    let get = MethodId::new(5, 1);
    let sample = |reply: &'static [u8]| {
        let socket = &socket;
        async move {
            let (_, sender) =
                expect_wire(socket, json!({"command":"get_snapshot_last_loaded"})).await;
            socket.send_to(reply, sender).await.unwrap();
        }
    };
    let ((status, data), ()) = tokio::join!(
        controller.command(last, get, 0, &[]),
        sample(br#"{"command":"get_snapshot_last_loaded","snapshot_last_loaded":"17/17 Delay Rack          "}"#),
    );
    assert_eq!(status, OcaStatus::Ok);
    assert_eq!(
        OcaString::decode_exact(&data).unwrap().0,
        "17/17 Delay Rack          "
    );
    let ((status, _), ()) = tokio::join!(
        controller.command(conforms, get, 0, &[]),
        assert_no_packet(&socket)
    );
    assert_eq!(status, OcaStatus::DeviceError);

    let ((status, _), ()) = tokio::join!(
        controller.command(conforms, get, 0, &[]),
        sample(br#"{"command":"get_snapshot_last_loaded","status":"Error","snapshot_last_loaded":"17/17 Delay Rack          ","conform running state":false}"#),
    );
    assert_eq!(
        status,
        OcaStatus::DeviceError,
        "a vendor error must not supply a reading"
    );

    let ((status, data), ()) = tokio::join!(
        controller.command(conforms, get, 0, &[]),
        sample(br#"{"command":"get_snapshot_last_loaded","conform running state":false}"#),
    );
    assert_eq!(status, OcaStatus::Ok);
    assert!(!bool::decode_exact(&data).unwrap());
    let ((status, _), ()) = tokio::join!(
        controller.command(last, get, 0, &[]),
        assert_no_packet(&socket)
    );
    assert_eq!(status, OcaStatus::DeviceError);
}
