use std::{
    fs,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    process::{Output, Stdio},
    time::Duration,
};

use coda_legacy::simulator::{NativeSimulator, PacketDirection, SimulatorControls, WriteFault};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    net::UdpSocket,
    process::{Child, Command},
    time::timeout,
};

#[path = "control_api/controller.rs"]
mod controller;
#[path = "control_api/linus64.rs"]
mod linus64;

const PROCESS_TIMEOUT: Duration = Duration::from_secs(10);

struct Gateway {
    address: SocketAddr,
    daemon: Child,
    config: TempDir,
}

impl Gateway {
    async fn start(targets: &[SocketAddrV4]) -> Self {
        Self::start_in(tempfile::tempdir().unwrap(), targets).await
    }

    async fn start_in(config: TempDir, targets: &[SocketAddrV4]) -> Self {
        Self::start_with_args(config, targets, &[]).await
    }

    async fn start_with_args(config: TempDir, targets: &[SocketAddrV4], args: &[&str]) -> Self {
        let mut command = daemon_command(&config, targets);
        command.args(args);
        Self::spawn(config, command).await
    }

    async fn spawn(config: TempDir, mut command: Command) -> Self {
        let mut daemon = command.stdout(Stdio::piped()).spawn().unwrap();
        let address = daemon_address(&mut daemon).await;
        Self {
            address,
            daemon,
            config,
        }
    }

    fn connect_address(&self) -> SocketAddr {
        if self.address.ip().is_unspecified() {
            SocketAddr::from((Ipv4Addr::LOCALHOST, self.address.port()))
        } else {
            self.address
        }
    }

    fn ocagw_command(&self, arguments: &[&str]) -> Command {
        let mut command = ocagw_command(&["--address", &self.connect_address().to_string()]);
        command.args(arguments);
        command
    }

    async fn ocagw(&self, arguments: &[&str]) -> Output {
        ocagw_output(self.ocagw_command(arguments)).await
    }

    async fn token(&self) -> String {
        let output = ocagw_output(token_command(&self.config)).await;
        json_output(&output)["token"].as_str().unwrap().to_owned()
    }
}

fn token_command(config: &TempDir) -> Command {
    let mut command = ocagw_command(&["token", "show", "--config-dir"]);
    command.arg(config.path());
    command
}

fn ocagw_command(arguments: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ocagw"));
    command
        .args(arguments)
        .env_remove("OCAGW_ADDRESS")
        .env_remove("OCAGW_TOKEN")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    command
}

async fn ocagw_output(mut command: Command) -> Output {
    timeout(PROCESS_TIMEOUT, command.output())
        .await
        .expect("ocagw did not exit in time")
        .unwrap()
}

async fn wait_for_daemon_log(
    logs: &mut tokio::io::Lines<BufReader<tokio::process::ChildStderr>>,
    expected: &str,
) {
    timeout(PROCESS_TIMEOUT, async {
        while let Some(line) = logs.next_line().await.unwrap() {
            if line == expected {
                return;
            }
        }
        panic!("daemon exited before logging {expected:?}");
    })
    .await
    .unwrap_or_else(|_| panic!("daemon did not log {expected:?}"));
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn headless_ui_prints_address_and_leaves_daemon_running() {
    let gateway = Gateway::start(&[]).await;
    let mut command = gateway.ocagw_command(&["ui"]);
    command.env_remove("DISPLAY").env_remove("WAYLAND_DISPLAY");
    let output = ocagw_output(command).await;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        json_output(&output)["url"],
        format!("http://{}/ui/", gateway.connect_address())
    );
    assert_eq!(
        json_output(&gateway.ocagw(&["device", "list"]).await),
        json!([])
    );
}

#[tokio::test]
async fn ui_rejects_nonloopback_addresses() {
    let output = ocagw_output(ocagw_command(&["--address", "192.0.2.1:8080", "ui"])).await;
    assert_eq!(output.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("Run ocagw ui there with a loopback address.")
    );
}

#[tokio::test]
async fn local_ui_serves_bundled_assets_and_preserves_api_authentication() {
    let gateway =
        Gateway::start_with_args(tempfile::tempdir().unwrap(), &[], &["--expose-lan"]).await;
    let address = gateway.connect_address();
    tokio::task::spawn_blocking(move || {
        let http = ureq::Agent::config_builder()
            .proxy(None)
            .timeout_global(Some(PROCESS_TIMEOUT))
            .http_status_as_error(false)
            .build()
            .new_agent();
        let base = format!("http://{address}");
        let mut page = http.get(format!("{base}/ui/")).call().unwrap();
        if option_env!("OCAGW_UI_BUNDLED").is_some() {
            assert_eq!(page.status(), 200);
            assert_eq!(page.headers()["content-type"], "text/html; charset=utf-8");
            let html = page.body_mut().read_to_string().unwrap();
            let script = html
                .split_once("src=\"./")
                .unwrap()
                .1
                .split('"')
                .next()
                .unwrap();
            let style = html
                .split_once("href=\"./")
                .unwrap()
                .1
                .split('"')
                .next()
                .unwrap();
            for (resource, expected_type) in [
                (script, "text/javascript; charset=utf-8"),
                (style, "text/css; charset=utf-8"),
                ("LICENSE-PREACT.txt", "text/plain; charset=utf-8"),
            ] {
                let mut asset = http.get(format!("{base}/ui/{resource}")).call().unwrap();
                assert_eq!(asset.status(), 200);
                assert_eq!(asset.headers()["content-type"], expected_type);
                assert!(!asset.body_mut().read_to_vec().unwrap().is_empty());
            }
        } else {
            assert_eq!(page.status(), 503);
        }
        let foreign = http
            .get(format!("{base}/ui/"))
            .header("Host", "gateway.example")
            .call()
            .unwrap();
        assert_eq!(foreign.status(), 421);
        assert_eq!(
            http.get(format!("{base}/proxies")).call().unwrap().status(),
            401
        );
    })
    .await
    .unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn systemd_exec_start_serves_a_scan() {
    let unit_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../packaging/systemd/ocagwd.service"
    );
    let unit = fs::read_to_string(unit_path).expect("read the shipped ocagwd unit");
    let setting = |name| {
        unit.lines()
            .filter_map(|line| line.split_once('='))
            .find_map(|(key, value)| (key.trim() == name).then_some(value.trim()))
            .unwrap_or_else(|| panic!("missing {name} in the ocagwd unit"))
    };
    assert_eq!(
        std::path::Path::new("/var/lib").join(setting("StateDirectory")),
        std::path::Path::new(gateway::DEFAULT_CONFIG_DIR)
    );
    let mut exec_start = setting("ExecStart").split_whitespace();
    assert_eq!(exec_start.next(), Some("/usr/local/bin/ocagwd"));
    let arguments: Vec<_> = exec_start.collect();
    assert!(
        arguments
            .windows(2)
            .any(|pair| pair == ["--config-dir", "${STATE_DIRECTORY}"]),
        "ExecStart must use the systemd state directory"
    );

    let mac = "02:36:84:51:12:34";
    let target = simulator([127, 0, 0, 1], "LINUS14", mac).await;
    let config = tempfile::tempdir().unwrap();
    fs::write(
        config.path().join("startup-defaults.json"),
        serde_json::json!({ "port": 0, "scan_targets": [target] }).to_string(),
    )
    .unwrap();

    let request = config.path().join("startup-request.json");
    fs::write(
        &request,
        serde_json::json!({
            "boot_id": "previous-boot",
            "expires_at": std::time::SystemTime::now() + Duration::from_secs(60),
            "request": {
                "instance": "previous-request",
                "options": { "expose_lan": true, "scan_targets": [] }
            }
        })
        .to_string(),
    )
    .unwrap();

    // Use the built binary and a temporary systemd state directory for this process.
    let mut command = Command::new(env!("CARGO_BIN_EXE_ocagwd"));
    command.stdin(Stdio::null()).kill_on_drop(true);
    for argument in arguments {
        if argument == "${STATE_DIRECTORY}" {
            command.arg(config.path());
        } else {
            command.arg(argument);
        }
    }
    let gateway = Gateway::spawn(config, command).await;
    assert!(!request.exists());
    assert!(gateway.address.ip().is_loopback());
    assert_eq!(json_output(&gateway.ocagw(&["scan"]).await)[0]["mac"], mac);
}

#[tokio::test]
async fn control_api_token_is_created_by_ocagwd_and_survives_restart() {
    let target = simulator([127, 0, 0, 1], "LINUS14", "02:36:84:51:12:34").await;
    let config = tempfile::tempdir().unwrap();
    let before_start = ocagw_output(token_command(&config)).await;
    assert_eq!(before_start.status.code(), Some(1));
    assert_eq!(fs::read_dir(config.path()).unwrap().count(), 0);

    let mut gateway = Gateway::start_in(config, &[target]).await;
    let token = gateway.token().await;
    assert_eq!(token.len(), 64);
    assert!(token.bytes().all(|byte| byte.is_ascii_hexdigit()));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let token_path = gateway.config.path().join("control-api-token");
        assert_eq!(
            fs::metadata(token_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    gateway.daemon.kill().await.unwrap();
    assert_eq!(gateway.token().await, token);
    let restarted = Gateway::start_with_args(gateway.config, &[target], &["--expose-lan"]).await;
    assert_eq!(restarted.token().await, token);
    let scan = restarted.ocagw(&["--token", &token, "scan"]).await;
    assert_eq!(json_output(&scan)[0]["mac"], "02:36:84:51:12:34");
}

#[tokio::test]
async fn control_api_keeps_its_port_and_lan_opt_in_across_restarts() {
    let available = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = available.local_addr().unwrap().port();
    let config = tempfile::tempdir().unwrap();
    let mut command = ocagwd_command(&config);
    command.args(["--port", &port.to_string(), "--expose-lan"]);
    drop(available);
    let mut gateway = Gateway::spawn(config, command).await;
    let token = gateway.token().await;
    gateway.daemon.kill().await.unwrap();

    let command = ocagwd_command(&gateway.config);
    let mut gateway = Gateway::spawn(gateway.config, command).await;
    assert_eq!(
        gateway.address,
        SocketAddr::from((Ipv4Addr::UNSPECIFIED, port))
    );
    assert_eq!(
        gateway.ocagw(&["device", "list"]).await.status.code(),
        Some(2)
    );
    assert_eq!(
        json_output(&gateway.ocagw(&["--token", &token, "device", "list"]).await),
        json!([])
    );
    gateway.daemon.kill().await.unwrap();

    let mut command = ocagwd_command(&gateway.config);
    command.arg("--loopback-only");
    let gateway = Gateway::spawn(gateway.config, command).await;
    assert_eq!(
        gateway.address,
        SocketAddr::from((Ipv4Addr::LOCALHOST, port))
    );
    assert_eq!(
        json_output(&gateway.ocagw(&["device", "list"]).await),
        json!([])
    );
}

#[cfg(unix)]
#[tokio::test]
async fn ocagwd_refuses_to_start_with_a_world_readable_token() {
    use std::os::unix::fs::PermissionsExt;

    let target = simulator([127, 0, 0, 1], "LINUS14", "02:36:84:51:12:34").await;
    let mut gateway = Gateway::start(&[target]).await;
    let token = gateway.token().await;
    gateway.daemon.kill().await.unwrap();

    let path = gateway.config.path().join("control-api-token");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    for args in [&[][..], &["--expose-lan"][..]] {
        let mut command = daemon_command(&gateway.config, &[target]);
        command.args(args);
        let output = daemon_startup_failure(command).await;
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains("control-api-token"));
        assert!(error.contains("0600"));
        assert!(!error.contains(&token));
    }

    fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
    let restarted = Gateway::start_in(gateway.config, &[target]).await;
    assert_eq!(restarted.token().await, token);
}

#[tokio::test]
async fn exposed_ocagwd_warns_that_bearer_tokens_travel_in_cleartext() {
    let target = simulator([127, 0, 0, 1], "LINUS14", "02:36:84:51:12:34").await;
    let config = tempfile::tempdir().unwrap();
    let mut daemon = daemon_command(&config, &[target])
        .arg("--expose-lan")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    daemon_address(&mut daemon).await;
    let token = json_output(&ocagw_output(token_command(&config)).await);
    daemon.kill().await.unwrap();
    let output = daemon.wait_with_output().await.unwrap();
    let warning = String::from_utf8_lossy(&output.stderr);
    assert!(warning.contains("cleartext HTTP"));
    assert!(warning.contains("trusted networks only"));
    assert!(!warning.contains(token["token"].as_str().unwrap()));
}

#[tokio::test]
async fn exposed_control_api_requires_bearer_auth_on_every_request() {
    let target = simulator([127, 0, 0, 1], "LINUS14", "02:36:84:51:12:34").await;
    let gateway = Gateway::start_with_args(
        proxy_test_config(65100, 65199),
        &[target],
        &["--expose-lan"],
    )
    .await;
    assert_eq!(gateway.address.ip(), Ipv4Addr::UNSPECIFIED);
    let address = gateway.connect_address();
    let token = gateway.token().await;

    tokio::task::spawn_blocking(move || {
        let http = ureq::Agent::config_builder()
            .proxy(None)
            .timeout_global(Some(PROCESS_TIMEOUT))
            .http_status_as_error(false)
            .build()
            .new_agent();
        let correct = format!("Bearer {token}");
        let mut wrong = token;
        wrong.replace_range(..1, if wrong.starts_with('0') { "1" } else { "0" });
        let wrong = format!("Bearer {wrong}");

        for (method, path, body, expected) in [
            ("GET", "/openapi.json", "", 200),
            ("GET", "/proxies", "", 200),
            ("POST", "/proxies", "{}", 422),
            ("POST", "/scan", "", 200),
            (
                "POST",
                "/native/02:36:84:51:12:34/send",
                r#"{"request":"*GET_GAIN=0"}"#,
                200,
            ),
            ("POST", "/proxies/02:36:84:51:12:34", "{}", 201),
            (
                "PUT",
                "/proxies/02:36:84:51:12:34/values/Channel%201%2FMute",
                r#"{"value":true}"#,
                200,
            ),
            ("DELETE", "/proxies/02:36:84:51:12:34", "", 200),
            ("GET", "/unknown", "", 404),
            ("GET", "/scan", "", 405),
        ] {
            for (authorization, status) in [
                (None, 401),
                (Some(wrong.as_str()), 401),
                (Some(correct.as_str()), expected),
            ] {
                let mut request = ureq::http::Request::builder()
                    .method(method)
                    .uri(format!("http://{address}{path}"))
                    .header("Host", "gateway.example")
                    .header("Content-Type", "application/json");
                if let Some(authorization) = authorization {
                    request = request.header("Authorization", authorization);
                }
                let response = http.run(request.body(body).unwrap()).unwrap();
                assert_eq!(response.status(), status, "{method} {path}");
                if status == 401 {
                    assert_eq!(response.headers()["www-authenticate"], "Bearer");
                }
            }
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn ocagw_authenticates_to_an_explicit_control_api_address() {
    let target = simulator([127, 0, 0, 1], "LINUS14", "02:36:84:51:12:34").await;
    let gateway =
        Gateway::start_with_args(tempfile::tempdir().unwrap(), &[target], &["--expose-lan"]).await;
    let address = gateway.connect_address().to_string();
    let token = gateway.token().await;
    let scan = ocagw_output(ocagw_command(&[
        "--address",
        &address,
        "--token",
        &token,
        "scan",
    ]))
    .await;
    assert_eq!(json_output(&scan)[0]["mac"], "02:36:84:51:12:34");

    let native = ["native", "send", "023684511234", "*GET_GAIN=0"];
    let mut command = ocagw_command(&native);
    command
        .env("OCAGW_ADDRESS", &address)
        .env("OCAGW_TOKEN", &token);
    let output = ocagw_output(command).await;
    assert_eq!(json_output(&output)["reply"], "*GAIN=1,0,0");
    assert!(output.stderr.is_empty());

    for operation in [&["scan"][..], &native[..]] {
        let mut missing = ocagw_command(&["--address", &address]);
        missing.args(operation);
        let mut wrong = ocagw_command(&["--address", &address, "--token", "wrong"]);
        wrong.args(operation);
        for command in [missing, wrong] {
            let denied = ocagw_output(command).await;
            assert_eq!(denied.status.code(), Some(2));
            assert!(denied.stdout.is_empty());
            assert!(String::from_utf8_lossy(&denied.stderr).contains("bearer token"));
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn ocagw_warns_when_sending_an_environment_token_to_a_lan_address() {
    let Some(ip) = non_loopback_ipv4() else {
        eprintln!("Skipping the OCAGW_TOKEN warning check: no local non-loopback IPv4 address");
        return;
    };
    let target = simulator([127, 0, 0, 1], "LINUS14", "02:36:84:51:12:34").await;
    let gateway =
        Gateway::start_with_args(tempfile::tempdir().unwrap(), &[target], &["--expose-lan"]).await;
    let address = SocketAddr::from((ip, gateway.address.port())).to_string();
    let token = gateway.token().await;

    let mut command = ocagw_command(&["--address", &address, "scan"]);
    command.env("OCAGW_TOKEN", &token);
    let output = ocagw_output(command).await;
    assert_eq!(json_output(&output)[0]["mac"], "02:36:84:51:12:34");
    let warning = String::from_utf8_lossy(&output.stderr);
    assert_eq!(warning.lines().count(), 1);
    assert!(warning.contains(&address));
    assert!(warning.contains("OCAGW_TOKEN"));
    assert!(!warning.contains(&token));

    let mut command = ocagw_command(&["scan", "--address", &address, "--token", &token]);
    command.env("OCAGW_TOKEN", "wrong");
    let output = ocagw_output(command).await;
    assert_eq!(json_output(&output)[0]["mac"], "02:36:84:51:12:34");
    assert!(output.stderr.is_empty());
}

fn daemon_command(config: &TempDir, targets: &[SocketAddrV4]) -> Command {
    let mut command = ocagwd_command(config);
    command.args(["--port", "0"]);
    for target in targets {
        command.args(["--scan-target", &target.to_string()]);
    }
    command
}

fn ocagwd_command(config: &TempDir) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ocagwd"));
    command
        .arg("--config-dir")
        .arg(config.path())
        .stdin(Stdio::null())
        .kill_on_drop(true);
    command
}

async fn daemon_address(daemon: &mut Child) -> SocketAddr {
    let mut output = BufReader::new(daemon.stdout.take().unwrap()).lines();
    timeout(PROCESS_TIMEOUT, output.next_line())
        .await
        .expect("ocagwd did not start in time")
        .unwrap()
        .expect("ocagwd exited before reporting its Control API address")
        .strip_prefix("Control API listening on ")
        .expect("ocagwd did not report its Control API address")
        .parse()
        .unwrap()
}

async fn simulator(ip: [u8; 4], model: &str, mac: &str) -> SocketAddrV4 {
    controlled_simulator(ip, model, mac).await.0
}

async fn controlled_simulator(
    ip: [u8; 4],
    model: &str,
    mac: &str,
) -> (SocketAddrV4, SimulatorControls) {
    let simulator = NativeSimulator::bind(
        SocketAddrV4::new(Ipv4Addr::from(ip), 0),
        model.to_owned(),
        mac,
    )
    .await
    .unwrap();
    let address = simulator.local_addr().unwrap();
    let controls = simulator.controls();
    tokio::spawn(simulator.run());
    (address, controls)
}

fn json_output(output: &Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn coda_legacy_controller_port_replies_work_for_scan_and_direct_requests() {
    let first = SocketAddrV4::new(Ipv4Addr::new(127, 0, 0, 27), 3000);
    let second = SocketAddrV4::new(Ipv4Addr::new(127, 0, 0, 28), 3000);
    let mut amplifiers = tokio::task::JoinSet::new();
    let concurrent_mute = std::sync::Arc::new(tokio::sync::Barrier::new(2));
    let mut discovery_replies = Vec::new();
    for (endpoint, identity, mute) in [
        (first, "*DEVINFO_LINUS14_02368451980A", "1"),
        (second, "*DEVINFO_LINUS14_02368451980B", "0"),
    ] {
        let socket = std::sync::Arc::new(UdpSocket::bind(endpoint).await.unwrap());
        discovery_replies.push((socket.clone(), identity));
        let concurrent_mute = concurrent_mute.clone();
        amplifiers.spawn(async move {
            let mut packet = [0; 128];
            loop {
                let (len, mut controller) = socket.recv_from(&mut packet).await.unwrap();
                let command = std::str::from_utf8(&packet[..len]).unwrap().trim_end();
                controller.set_port(3000);
                let reply = if command == "*GETDEVINFO" {
                    identity.to_owned()
                } else if let Some(channel) = command.strip_prefix("*GET_GAIN=") {
                    let channel = match (endpoint == first, channel.strip_suffix(",0")) {
                        (true, Some(channel)) => channel.parse::<i16>().unwrap(),
                        (false, None) => channel.parse::<i16>().unwrap() + 1,
                        _ => continue,
                    };
                    format!("*GAIN={channel},0,{}", -10 * channel)
                } else if let Some(channel) = command.strip_prefix("*GET_MUTE=") {
                    if channel == "4" {
                        concurrent_mute.wait().await;
                    }
                    if endpoint == first {
                        // Firmware 3.70 includes the channel. Reject a reply for a different one.
                        let other_channel = if channel == "1" { 2 } else { 1 };
                        let stray = format!("*MUTE={other_channel},0");
                        socket.send_to(stray.as_bytes(), controller).await.unwrap();
                        format!("*MUTE={channel},{mute}")
                    } else {
                        format!("*MUTE={mute}")
                    }
                } else {
                    panic!("unexpected command: {command}");
                };
                socket.send_to(reply.as_bytes(), controller).await.unwrap();
            }
        });
    }

    // Firmware 3.70 responds to the limited broadcast on the selected interface.
    let broadcast = UdpSocket::bind((Ipv4Addr::BROADCAST, 3000)).await.unwrap();
    amplifiers.spawn(async move {
        let mut packet = [0; 128];
        let (len, mut gateway) = broadcast.recv_from(&mut packet).await.unwrap();
        assert_eq!(&packet[..len], b"*GETDEVINFO");
        assert_eq!(gateway.ip(), Ipv4Addr::LOCALHOST);
        assert_ne!(gateway.port(), 3000);
        gateway.set_port(3000);
        for (amplifier, identity) in discovery_replies {
            amplifier
                .send_to(identity.as_bytes(), gateway)
                .await
                .unwrap();
        }
    });

    let subnet = SocketAddrV4::new(Ipv4Addr::new(127, 255, 255, 255), 3000);
    let mut gateway = Gateway::start_in(live_read_config(), &[subnet]).await;
    let scan = gateway.ocagw(&["scan", "--json"]).await;
    assert_eq!(
        json_output(&scan),
        json!([
            {"model": "LINUS14", "mac": "02:36:84:51:98:0A", "address": first.ip(), "status": "controllable"},
            {"model": "LINUS14", "mac": "02:36:84:51:98:0B", "address": second.ip(), "status": "controllable"}
        ])
    );

    for endpoint in [first, second] {
        let output = gateway
            .ocagw(&[
                "device",
                "add",
                "--adapter",
                "coda-legacy",
                "--endpoint",
                &endpoint.ip().to_string(),
            ])
            .await;
        json_output(&output);
    }
    let first_mac = "02:36:84:51:98:0A";
    let second_mac = "02:36:84:51:98:0B";
    for channel in 1..=4 {
        let gain_path = format!("Channel {channel}/Gain");
        let gain = gateway.ocagw(&["get", first_mac, &gain_path]).await;
        assert_eq!(json_output(&gain)["value"], -f64::from(channel));

        let mute_path = format!("Channel {channel}/Mute");
        let first_request = ["get", first_mac, &mute_path];
        let second_request = ["get", second_mac, &mute_path];
        let (first_mute, second_mute) = tokio::join!(
            gateway.ocagw(&first_request),
            gateway.ocagw(&second_request),
        );
        assert_eq!(json_output(&first_mute)["value"], true);
        assert_eq!(json_output(&second_mute)["value"], false);
    }
    let gain = gateway.ocagw(&["get", second_mac, "Channel 1/Gain"]).await;
    assert_eq!(json_output(&gain)["value"], -1.0);
    gateway.daemon.kill().await.unwrap();

    // The Native Simulator's documented default shares the Gateway's host.
    let local = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 3000);
    let simulator = NativeSimulator::bind(local, "LINUS14".to_owned(), first_mac)
        .await
        .unwrap();
    amplifiers.spawn(async move { simulator.run().await.unwrap() });
    let gateway = Gateway::start_in(live_read_config(), &[local]).await;
    assert_eq!(
        json_output(&gateway.ocagw(&["scan"]).await)[0]["mac"],
        first_mac
    );
    let added = gateway
        .ocagw(&[
            "device",
            "add",
            "--adapter",
            "coda-legacy",
            "--endpoint",
            "127.0.0.1",
        ])
        .await;
    assert_eq!(json_output(&added)["mac"], first_mac);
    let gain = gateway.ocagw(&["get", first_mac, "Channel 1/Gain"]).await;
    assert_eq!(json_output(&gain)["value"], 0.0);
}

fn proxy_test_config(first_port: u16, last_port: u16) -> TempDir {
    let config = tempfile::tempdir().unwrap();
    fs::write(
        config.path().join("config.yaml"),
        format!(
            "proxy_advertise_mdns: false\nproxy_port_min: {first_port}\nproxy_port_max: {last_port}\n"
        ),
    )
    .unwrap();
    config
}

fn live_read_config() -> TempDir {
    proxy_test_config(0, 0)
}

async fn start_with_proxy_startup_log(
    config: TempDir,
    targets: &[SocketAddrV4],
    extra_args: &[&str],
) -> (Gateway, std::path::PathBuf) {
    let log = config.path().join("proxy-startup.log");
    let mut command = daemon_command(&config, targets);
    command
        .args(extra_args)
        .arg("--log-proxy-startup")
        .stderr(Stdio::from(fs::File::create(&log).unwrap()));
    (Gateway::spawn(config, command).await, log)
}

async fn queue_test_gateway(target: SocketAddrV4) -> Gateway {
    let config = tempfile::tempdir().unwrap();
    fs::write(
        config.path().join("config.yaml"),
        "proxy_advertise_mdns: false\nproxy_port_min: 0\nproxy_port_max: 0\ncoda_legacy_reply_timeout_ms: 5000\n",
    )
    .unwrap();
    let mut command = daemon_command(&config, &[target]);
    command.arg("--log-native-queue").stderr(Stdio::piped());
    Gateway::spawn(config, command).await
}

#[tokio::test]
async fn get_reads_live_gain_by_role_path_and_proxy_name() {
    let mac = "02:36:84:51:12:34";
    let (target, controls) = controlled_simulator([127, 0, 0, 1], "LINUS14", mac).await;
    let gateway = Gateway::start_in(live_read_config(), &[target]).await;
    json_output(&gateway.ocagw(&["scan"]).await);
    json_output(
        &gateway
            .ocagw(&["device", "add", mac, "--name", "Stage Left"])
            .await,
    );

    controls.set_gain(1, -73).unwrap();

    assert_eq!(
        json_output(
            &gateway
                .ocagw(&["get", "Stage Left", "Channel 1/Gain"])
                .await
        ),
        json!({
            "role": "Gain",
            "path": "Channel 1/Gain",
            "class": "OcaGain",
            "ono": 4097,
            "value": -7.3
        })
    );
    controls.set_gain(1, 150).unwrap();
    json_output(&gateway.ocagw(&["scan"]).await);
    assert_eq!(
        json_output(&gateway.ocagw(&["get", mac, "Channel 1/Gain"]).await)["value"],
        15.0
    );
    let unknown = gateway.ocagw(&["get", mac, "Channel 1/Unknown"]).await;
    assert_eq!(unknown.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&unknown.stderr).contains("unknown role path"));
}

#[tokio::test]
async fn set_confirms_gain_and_mute_by_role_path() {
    let mac = "02:36:84:51:12:34";
    let target = simulator([127, 0, 0, 1], "LINUS14", mac).await;
    let gateway = Gateway::start_in(live_read_config(), &[target]).await;
    json_output(&gateway.ocagw(&["scan"]).await);
    json_output(
        &gateway
            .ocagw(&["device", "add", mac, "--name", "Stage Left"])
            .await,
    );

    let gain = gateway
        .ocagw(&["set", "Stage Left", "Channel 1/Gain", "-6.04"])
        .await;
    assert_eq!(json_output(&gain)["value"], -6.0);
    let readback = gateway.ocagw(&["native", "send", mac, "*GET_GAIN=0"]).await;
    assert_eq!(json_output(&readback)["reply"], "*GAIN=1,0,-60");

    for (value, muted, reply) in [("true", true, "*MUTE=1"), ("false", false, "*MUTE=0")] {
        let mute = gateway.ocagw(&["set", mac, "Channel 2/Mute", value]).await;
        assert_eq!(json_output(&mute)["value"], muted);
        let readback = gateway.ocagw(&["native", "send", mac, "*GET_MUTE=2"]).await;
        assert_eq!(json_output(&readback)["reply"], reply);
    }
}

#[tokio::test]
async fn set_reports_user_errors_and_unconfirmed_writes() {
    let mac = "02:36:84:51:12:34";
    let (target, controls) = controlled_simulator([127, 0, 0, 1], "LINUS14", mac).await;
    let gateway = Gateway::start_in(live_read_config(), &[target]).await;
    json_output(&gateway.ocagw(&["scan"]).await);
    json_output(&gateway.ocagw(&["device", "add", mac]).await);

    for (path, value, reason) in [
        ("Channel 1/Gain", "-99.001", "Gain must be in range"),
        ("Channel 1/Gain", "15.00000001", "Gain must be in range"),
        ("Channel 1/Gain", "NaN", "finite Gain"),
        ("Channel 1/Gain", "false", "Gain requires a number"),
        ("Channel 1/Mute", "1", "Mute requires true or false"),
        ("Channel 1/Unknown", "0", "unknown role path"),
    ] {
        let output = gateway.ocagw(&["set", mac, path, value]).await;
        assert_eq!(output.status.code(), Some(2), "{path} {value}");
        assert!(String::from_utf8_lossy(&output.stderr).contains(reason));
        assert!(output.stdout.is_empty());
    }

    controls.set_gain(1, 90).unwrap();
    let initial = gateway.ocagw(&["get", mac, "Channel 1/Gain"]).await;
    assert_eq!(json_output(&initial)["value"], 9.0);
    controls.fault_next_write(WriteFault::Alter);
    let mismatch = gateway
        .ocagw(&["set", mac, "Channel 1/Gain", "-6.05"])
        .await;
    assert_eq!(mismatch.status.code(), Some(1));
    let error = String::from_utf8_lossy(&mismatch.stderr);
    assert!(error.contains("write mismatch"), "{error}");
    assert!(
        error.contains("expected -61 tenths of a dB, read-back -60"),
        "{error}"
    );
    assert!(mismatch.stdout.is_empty());
    let actual = gateway.ocagw(&["get", mac, "Channel 1/Gain"]).await;
    assert_eq!(json_output(&actual)["value"], -6.0);

    let held = controls.hold_next_read();
    let timed_out = gateway.ocagw(&["set", mac, "Channel 1/Gain", "-7"]).await;
    assert_eq!(timed_out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&timed_out.stderr).contains("timed out"));
    assert!(timed_out.stdout.is_empty());
    held.send(()).unwrap();
}

#[tokio::test]
async fn device_show_lists_the_full_proxy_tree_and_current_values() {
    let mac = "02:36:84:51:12:34";
    let (target, controls) = controlled_simulator([127, 0, 0, 1], "LINUS14", mac).await;
    let gateway = Gateway::start_in(live_read_config(), &[target]).await;
    json_output(&gateway.ocagw(&["scan"]).await);
    let added = json_output(&gateway.ocagw(&["device", "add", mac]).await);
    controls.set_gain(1, -73).unwrap();
    controls.set_mute(4, true).unwrap();

    let show = json_output(
        &gateway
            .ocagw(&["device", "show", "LINUS14 1234", "--json"])
            .await,
    );
    let mut objects = vec![
        json!({"role": "DeviceManager", "path": "DeviceManager", "class": "OcaDeviceManager", "ono": 1, "value": null}),
        json!({"role": "SubscriptionManager", "path": "SubscriptionManager", "class": "OcaSubscriptionManager", "ono": 4, "value": null}),
        json!({"role": "", "path": "", "class": "OcaBlock", "ono": 100, "value": null}),
    ];
    for (channel, ono) in [(1, 4096), (2, 4099), (3, 4102), (4, 4105)] {
        let role = format!("Channel {channel}");
        objects.extend([
            json!({"role": role, "path": role, "class": "OcaBlock", "ono": ono, "value": null}),
            json!({"role": "Gain", "path": format!("{role}/Gain"), "class": "OcaGain", "ono": ono + 1,
                "value": if channel == 1 { -7.3 } else { 0.0 }}),
            json!({"role": "Mute", "path": format!("{role}/Mute"), "class": "OcaMute", "ono": ono + 2,
                "value": channel == 4}),
        ]);
    }
    assert_eq!(
        show,
        json!({
            "mac": mac,
            "name": "LINUS14 1234",
            "port": added["port"],
            "device_profile": "LINUS14",
            "profile_warning": null,
            "objects": objects
        })
    );
}

#[tokio::test]
async fn live_reads_discard_mismatched_native_replies() {
    let mac = "02:36:84:51:12:34";
    let (target, controls) = controlled_simulator([127, 0, 0, 1], "LINUS14", mac).await;
    let gateway = Gateway::start_in(live_read_config(), &[target]).await;
    json_output(&gateway.ocagw(&["scan"]).await);
    json_output(&gateway.ocagw(&["device", "add", mac]).await);

    controls.set_gain(2, 64).unwrap();
    controls.inject_before_next_read("*MUTE=1");
    controls.inject_before_next_read("*GAIN=1,0,101");
    controls.inject_before_next_read("*GAIN=2,0,invalid");
    assert_eq!(
        json_output(&gateway.ocagw(&["get", mac, "Channel 2/Gain"]).await)["value"],
        6.4
    );

    controls.set_mute(2, true).unwrap();
    controls.inject_before_next_read("*GAIN=2,0,0");
    controls.inject_before_next_read("*MUTE=1,0");
    assert_eq!(
        json_output(&gateway.ocagw(&["get", mac, "Channel 2/Mute"]).await)["value"],
        true
    );
}

#[tokio::test]
async fn matching_out_of_range_gain_fails_without_rediscovery() {
    let mac = "02:36:84:51:12:34";
    let (target, controls) = controlled_simulator([127, 0, 0, 1], "LINUS14", mac).await;
    let gateway = Gateway::start_in(live_read_config(), &[target]).await;
    json_output(&gateway.ocagw(&["scan"]).await);
    json_output(&gateway.ocagw(&["device", "add", mac]).await);

    controls.inject_before_next_read("*GAIN=1,0,151");
    let mut packets = controls.subscribe_packets();
    let output = gateway.ocagw(&["get", mac, "Channel 1/Gain"]).await;
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("out of range"));
    let mut requests = Vec::new();
    while let Ok(packet) = packets.try_recv() {
        if packet.direction == PacketDirection::Received {
            requests.push(packet.payload);
        }
    }
    assert_eq!(requests, ["*GET_GAIN=0"]);
}

#[tokio::test]
async fn device_show_prints_the_tree_and_reports_failed_values() {
    let mac = "02:36:84:51:12:34";
    let (target, controls) = controlled_simulator([127, 0, 0, 1], "LINUS14", mac).await;
    let gateway = Gateway::start_in(live_read_config(), &[target]).await;
    json_output(&gateway.ocagw(&["scan"]).await);
    json_output(&gateway.ocagw(&["device", "add", mac]).await);

    controls.inject_before_next_read("*GAIN=1,0,-991");
    controls.set_mute(1, true).unwrap();
    let output = gateway.ocagw(&["device", "show", mac, "--json"]).await;
    assert_eq!(output.status.code(), Some(1));
    let tree: Value = serde_json::from_slice(&output.stdout).unwrap();
    let objects = tree["objects"].as_array().unwrap();
    assert_eq!(objects.len(), 15);
    assert_eq!(objects[4]["path"], "Channel 1/Gain");
    assert_eq!(objects[4]["value"], Value::Null);
    assert!(
        objects[4]["error"]
            .as_str()
            .unwrap()
            .contains("out of range")
    );
    assert_eq!(objects[5]["path"], "Channel 1/Mute");
    assert_eq!(objects[5]["value"], true);
    assert!(objects[5].get("error").is_none());
}

#[tokio::test]
async fn device_show_prints_errors_when_only_discovery_replies() {
    let mac = "02:36:84:51:12:34";
    let simulator = NativeSimulator::bind(
        SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0),
        "LINUS14".to_owned(),
        mac,
    )
    .await
    .unwrap()
    .with_scan_only(true);
    let target = simulator.local_addr().unwrap();
    tokio::spawn(simulator.run());
    let gateway = Gateway::start_in(live_read_config(), &[target]).await;
    json_output(&gateway.ocagw(&["scan"]).await);
    json_output(&gateway.ocagw(&["device", "add", mac]).await);

    let output = gateway.ocagw(&["device", "show", mac]).await;
    assert_eq!(output.status.code(), Some(1));
    let tree: Value = serde_json::from_slice(&output.stdout).unwrap();
    let objects = tree["objects"].as_array().unwrap();
    assert_eq!(objects.len(), 15);
    assert_eq!(
        objects
            .iter()
            .filter(|object| object.get("error").is_some())
            .count(),
        8
    );
}

#[tokio::test]
async fn live_reads_and_native_commands_share_one_transaction_queue_per_mac() {
    let mac = "02:36:84:51:12:34";
    let (target, controls) = controlled_simulator([127, 0, 0, 1], "LINUS14", mac).await;
    let mut gateway = queue_test_gateway(target).await;
    let mut logs = BufReader::new(gateway.daemon.stderr.take().unwrap()).lines();
    json_output(&gateway.ocagw(&["scan"]).await);
    json_output(&gateway.ocagw(&["device", "add", mac]).await);

    controls.set_gain(1, -73).unwrap();
    controls.set_mute(2, true).unwrap();
    let mut packets = controls.subscribe_packets();
    let release = controls.hold_next_read();
    let first = gateway
        .ocagw_command(&["get", mac, "Channel 1/Gain"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let request = timeout(PROCESS_TIMEOUT, packets.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(request.direction, PacketDirection::Received);
    assert_eq!(request.payload, "*GET_GAIN=0");

    let command = ["native", "send", mac, "*GET_MUTE=2"];
    let second = gateway.ocagw(&command);
    let observe = async {
        let queued = format!("Queued transaction for Native Device {mac}");
        tokio::select! {
            packet = packets.recv() => panic!("a second datagram arrived before the held reply: {packet:?}"),
            () = wait_for_daemon_log(&mut logs, &queued) => {}
        }
        release.send(()).unwrap();
        let reply = timeout(PROCESS_TIMEOUT, packets.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply.direction, PacketDirection::Sending);
        assert_eq!(reply.payload, "*GAIN=1,0,-73");
        assert_eq!(reply.peer, request.peer);
        let next = timeout(PROCESS_TIMEOUT, packets.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(next.direction, PacketDirection::Received);
        assert_eq!(next.payload, "*GET_MUTE=2");
        assert!(request.at <= reply.at && reply.at <= next.at);
    };
    let (second, ()) = tokio::join!(second, observe);
    let first = timeout(PROCESS_TIMEOUT, first.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(json_output(&first)["value"], -7.3);
    assert_eq!(json_output(&second)["reply"], "*MUTE=1");
}

#[tokio::test]
async fn live_reads_follow_a_rediscovered_mac_and_fail_without_a_fresh_reply() {
    let mac = "02:36:84:51:12:34";
    let original = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let SocketAddr::V4(old_address) = original.local_addr().unwrap() else {
        unreachable!("bound an IPv4 socket");
    };
    let moved = NativeSimulator::bind(
        SocketAddrV4::new(Ipv4Addr::new(127, 0, 0, 2), 0),
        "LINUS14".to_owned(),
        mac,
    )
    .await
    .unwrap();
    let new_address = moved.local_addr().unwrap();
    let controls = moved.controls();
    let gateway = Gateway::start_in(live_read_config(), &[old_address, new_address]).await;
    let (scan, ()) = tokio::join!(
        gateway.ocagw(&["scan"]),
        reply_to_discovery(&original, b"*DEVINFO_LINUS14_023684511234")
    );
    assert_eq!(json_output(&scan).as_array().unwrap().len(), 1);
    let proxy = json_output(&gateway.ocagw(&["device", "add", mac]).await);

    controls.set_gain(3, -300).unwrap();
    let moved = tokio::spawn(moved.run());
    let read = ["get", mac, "Channel 3/Gain"];
    assert_eq!(json_output(&gateway.ocagw(&read).await)["value"], -30.0);
    assert_eq!(
        json_output(&gateway.ocagw(&["device", "list"]).await),
        json!([proxy])
    );

    drop(controls.hold_next_read());
    json_output(&gateway.ocagw(&["scan"]).await);
    let unavailable = gateway.ocagw(&read).await;
    assert_eq!(unavailable.status.code(), Some(1));
    assert!(unavailable.stdout.is_empty());
    assert!(String::from_utf8_lossy(&unavailable.stderr).contains("could not read a live value"));

    moved.abort();
    assert!(moved.await.unwrap_err().is_cancelled());
    let unavailable = gateway.ocagw(&["device", "show", mac]).await;
    assert_eq!(unavailable.status.code(), Some(1));
    let tree: Value = serde_json::from_slice(&unavailable.stdout).unwrap();
    assert_eq!(
        tree["objects"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|object| object.get("error").is_some())
            .count(),
        8,
    );
    assert_eq!(
        json_output(&gateway.ocagw(&["device", "list"]).await)[0]["reachable"],
        false
    );
}

#[tokio::test]
async fn endpoint_setup_rejects_invalid_input_without_contacting_the_native_device() {
    let silent = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let endpoint = silent.local_addr().unwrap().to_string();
    let gateway = Gateway::start_with_args(
        live_read_config(),
        &[],
        &["--test-adapter", "coda-legacy-noid"],
    )
    .await;
    let oversized_name = "é".repeat(33);
    for (adapter, options, expected) in [
        (
            "coda-legacy",
            vec!["--name", &oversized_name],
            "64 UTF-8 bytes",
        ),
        ("unknown", vec![], "unknown Adapter"),
        (
            "coda-legacy",
            vec!["--profile", "unknown"],
            "unknown Device Profile",
        ),
        (
            "coda-legacy-noid",
            vec![],
            "requires an explicit Device Profile",
        ),
    ] {
        let mut args = vec![
            "device",
            "add",
            "--adapter",
            adapter,
            "--endpoint",
            &endpoint,
        ];
        args.extend(options);
        let output = gateway.ocagw(&args).await;
        let error = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{error}");
        assert!(error.contains(expected), "{error}");
    }
    let mut packet = [0; 128];
    assert!(
        timeout(Duration::from_millis(100), silent.recv_from(&mut packet))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn endpoint_setup_distinguishes_malformed_unresolvable_and_silent_endpoints() {
    let silent = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let silent_endpoint = silent.local_addr().unwrap().to_string();
    let gateway = Gateway::start_in(live_read_config(), &[]).await;
    let cases = [
        ("amp.example:wrong", 422, 2, "invalid Endpoint"),
        (
            "native-device.invalid.:3000",
            502,
            1,
            "could not contact Native Device",
        ),
        (
            silent_endpoint.as_str(),
            502,
            1,
            "could not contact Native Device",
        ),
    ];
    let url = format!("http://{}/proxies", gateway.address);
    for (endpoint, status, exit, expected) in cases {
        let output = gateway
            .ocagw(&[
                "device",
                "add",
                "--adapter",
                "coda-legacy",
                "--endpoint",
                endpoint,
            ])
            .await;
        let error = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(exit), "{error}");
        assert!(error.contains(expected), "{error}");

        let url = url.clone();
        let command = json!({"adapter": "coda-legacy", "endpoint": endpoint});
        let (actual, error) = tokio::task::spawn_blocking(move || {
            let http = ureq::Agent::config_builder()
                .proxy(None)
                .timeout_global(Some(PROCESS_TIMEOUT))
                .http_status_as_error(false)
                .build()
                .new_agent();
            let mut response = http.post(&url).send_json(&command).unwrap();
            let status = response.status();
            let error: Value = response.body_mut().read_json().unwrap();
            (status, error)
        })
        .await
        .unwrap();
        assert_eq!(actual, status, "{error}");
        assert!(
            error["error"].as_str().unwrap().contains(expected),
            "{error}"
        );
    }
}

#[tokio::test]
async fn setup_by_endpoint_identifies_coda_and_reads_live_values_without_a_scan() {
    let mac = "02:36:84:51:17:01";
    let target = simulator([127, 0, 0, 1], "LINUS14", mac).await;
    let endpoint = target.to_string();
    let gateway = Gateway::start_in(live_read_config(), &[target]).await;

    let rejected = gateway
        .ocagw(&[
            "device",
            "add",
            "--adapter",
            "coda-legacy",
            "--endpoint",
            &endpoint,
            "--profile",
            "LINUS12C",
        ])
        .await;
    assert_eq!(rejected.status.code(), Some(2));
    let error = String::from_utf8_lossy(&rejected.stderr);
    assert!(error.contains("does not match"), "{error}");
    assert!(error.contains("LINUS14"), "{error}");

    let proxy = json_output(
        &gateway
            .ocagw(&[
                "device",
                "add",
                "--adapter",
                "coda-legacy",
                "--endpoint",
                &endpoint,
                "--name",
                "Stage Left",
            ])
            .await,
    );
    assert_eq!(proxy["mac"], mac);
    assert_eq!(proxy["name"], "Stage Left");
    assert_eq!(proxy["device_profile"], "LINUS14");
    assert_eq!(proxy.get("profile_warning"), Some(&Value::Null));
    assert_eq!(proxy["reachable"], true);
    let tree = json_output(&gateway.ocagw(&["device", "show", mac]).await);
    assert_eq!(tree["device_profile"], "LINUS14");
    assert_eq!(
        json_output(&gateway.ocagw(&["get", mac, "Channel 1/Gain"]).await)["value"],
        0.0
    );
    let port = u16::try_from(proxy["port"].as_u64().unwrap()).unwrap();
    tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port))
        .await
        .unwrap();
}

#[tokio::test]
async fn setup_by_endpoint_uses_the_neighbour_table_and_requires_an_explicit_profile() {
    let mac = "02:00:00:00:17:02";
    let target = simulator([127, 0, 0, 1], "LINUS14", "02:36:84:51:17:02").await;
    let endpoint = format!("localhost:{}", target.port());
    let config = live_read_config();
    let table = config.path().join("arp");
    let header = "IP address       HW type     Flags       HW address            Mask     Device\n";
    fs::write(&table, header).unwrap();
    let gateway = Gateway::start_with_args(
        config,
        &[target],
        &[
            "--test-adapter",
            "coda-legacy-noid",
            "--neighbour-table",
            table.to_str().unwrap(),
        ],
    )
    .await;
    let args = [
        "device",
        "add",
        "--adapter",
        "coda-legacy-noid",
        "--endpoint",
        &endpoint,
    ];

    let missing_profile = gateway.ocagw(&args).await;
    let error = String::from_utf8_lossy(&missing_profile.stderr);
    assert_eq!(missing_profile.status.code(), Some(2), "{error}");
    for text in [
        "requires an explicit Device Profile",
        "LINUS14",
        "LINUS14D",
        "LINUS12C",
        "LINUS10-C",
        "LINUS5-C",
    ] {
        assert!(error.contains(text), "{error}");
    }

    let args = [args.as_slice(), &["--profile", "LINUS14"]].concat();
    let missing_mac = gateway.ocagw(&args).await;
    let error = String::from_utf8_lossy(&missing_mac.stderr);
    assert_eq!(missing_mac.status.code(), Some(1), "{error}");
    assert!(
        error.contains(&format!("no MAC for {endpoint} in the neighbour table")),
        "{error}"
    );
    assert_eq!(
        json_output(&gateway.ocagw(&["device", "list"]).await),
        json!([])
    );

    fs::write(
        &table,
        format!("{header}127.0.0.1  0x1  0x2  {mac}  *  lo\n"),
    )
    .unwrap();
    let proxy = json_output(&gateway.ocagw(&args).await);
    let warning = proxy["profile_warning"].as_str().unwrap();
    assert!(
        warning.contains("controls would silently act on different parameters"),
        "{warning}"
    );
    assert_eq!(proxy["mac"], mac);
    assert_eq!(proxy["device_profile"], "LINUS14");
    assert_eq!(proxy["reachable"], true);
    let tree = json_output(&gateway.ocagw(&["device", "show", mac]).await);
    assert_eq!(tree["profile_warning"], warning);
    assert_eq!(tree["device_profile"], "LINUS14");
    assert_eq!(
        json_output(&gateway.ocagw(&["device", "list"]).await),
        json!([proxy])
    );

    #[cfg(unix)]
    {
        let list = ocagw_on_terminal(&gateway, &["device", "list"]).await;
        let port = proxy["port"].as_u64().unwrap();
        assert!(
            list.trim()
                .ends_with(&format!("{port}  LINUS14  reachable  Warning: {warning}")),
            "{list}"
        );
        let show = ocagw_on_terminal(&gateway, &["device", "show", mac]).await;
        assert!(show.contains("Device Profile: LINUS14"), "{show}");
        assert!(show.contains(&format!("Warning: {warning}")), "{show}");
        json_output(&gateway.ocagw(&["device", "remove", mac]).await);
        let add = ocagw_on_terminal(&gateway, &args).await;
        assert!(add.contains("Device Profile: LINUS14"), "{add}");
        assert!(add.contains(&format!("Warning: {warning}")), "{add}");
    }
}

#[tokio::test]
async fn control_api_endpoint_setup_coexists_with_scan_based_setup() {
    let endpoint_mac = "02:36:84:51:17:03";
    let scan_mac = "02:36:84:51:17:04";
    let endpoint_target = simulator([127, 0, 0, 1], "LINUS 14D", endpoint_mac).await;
    let scan_target = simulator([127, 0, 0, 1], "LINUS12C", scan_mac).await;
    let gateway = Gateway::start_in(live_read_config(), &[endpoint_target, scan_target]).await;
    let api = gateway.address;
    let endpoint = endpoint_target.to_string();
    let request_endpoint = endpoint.clone();

    let endpoint_proxy = tokio::task::spawn_blocking(move || {
        let http = ureq::Agent::config_builder()
            .proxy(None)
            .timeout_global(Some(PROCESS_TIMEOUT))
            .http_status_as_error(false)
            .build()
            .new_agent();
        let url = format!("http://{api}/proxies");
        let command = json!({
            "adapter": "coda-legacy", "endpoint": request_endpoint, "profile": "LINUS14D",
            "name": "Direct"
        });
        let rejected = http
            .post(&url)
            .header("Host", "gateway.example")
            .send_json(&command)
            .unwrap();
        assert_eq!(rejected.status(), 421);
        for (field, invalid, expected) in [
            ("adapter", "coda-legacy-noid", "unknown Adapter"),
            ("profile", "unknown", "unknown Device Profile"),
            ("endpoint", "127.0.0.17:wrong", "invalid Endpoint"),
        ] {
            let mut request = command.clone();
            request[field] = json!(invalid);
            let mut response = http.post(&url).send_json(&request).unwrap();
            assert_eq!(response.status(), 422);
            let body: Value = response.body_mut().read_json().unwrap();
            assert!(body["error"].as_str().unwrap().contains(expected), "{body}");
        }
        let mut response = http.post(&url).send_json(&command).unwrap();
        assert_eq!(response.status(), 201);
        let proxy: Value = response.body_mut().read_json().unwrap();
        let duplicate = http.post(&url).send_json(&command).unwrap();
        assert_eq!(duplicate.status(), 409);
        proxy
    })
    .await
    .unwrap();
    assert_eq!(endpoint_proxy["mac"], endpoint_mac);
    assert_eq!(endpoint_proxy["device_profile"], "LINUS14D");
    assert_eq!(endpoint_proxy["name"], "Direct");

    let mixed = gateway
        .ocagw(&[
            "device",
            "add",
            endpoint_mac,
            "--adapter",
            "coda-legacy",
            "--endpoint",
            &endpoint,
        ])
        .await;
    assert_eq!(mixed.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&mixed.stderr).contains("cannot be used with"));

    let scan = json_output(&gateway.ocagw(&["scan"]).await);
    assert_eq!(scan.as_array().unwrap().len(), 2);
    let scan_proxy = json_output(&gateway.ocagw(&["device", "add", scan_mac]).await);
    assert_eq!(scan_proxy["mac"], scan_mac);
    assert_eq!(scan_proxy["device_profile"], "LINUS12C");
    assert_ne!(scan_proxy["port"], endpoint_proxy["port"]);
    assert_eq!(
        json_output(&gateway.ocagw(&["device", "list"]).await),
        json!([endpoint_proxy, scan_proxy])
    );
}

#[tokio::test]
async fn restart_restores_both_endpoint_setups_with_their_profiles_warnings_and_ports() {
    let coda_mac = "02:36:84:51:17:05";
    let neighbour_mac = "02:36:84:52:17:06";
    let coda = simulator([127, 0, 0, 1], "LINUS12C", coda_mac).await;
    let neighbour = simulator([127, 0, 0, 1], "LINUS14", "02:36:84:51:17:06").await;
    let config = live_read_config();
    let table = config.path().join("arp");
    fs::write(&table, format!(
        "IP address       HW type     Flags       HW address            Mask     Device\n127.0.0.1  0x1  0x2  {neighbour_mac}  *  lo\n"
    )).unwrap();
    let daemon_args = [
        "--test-adapter",
        "coda-legacy-noid",
        "--neighbour-table",
        table.to_str().unwrap(),
    ];
    let mut gateway = Gateway::start_with_args(config, &[], &daemon_args).await;
    let identified = json_output(
        &gateway
            .ocagw(&[
                "device",
                "add",
                "--adapter",
                "coda-legacy",
                "--endpoint",
                &coda.to_string(),
            ])
            .await,
    );
    let from_table = json_output(
        &gateway
            .ocagw(&[
                "device",
                "add",
                "--adapter",
                "coda-legacy-noid",
                "--endpoint",
                &neighbour.to_string(),
                "--profile",
                "LINUS14",
            ])
            .await,
    );

    gateway.daemon.kill().await.unwrap();
    // Both MACs must be restored from setup even after the neighbour entry is gone.
    fs::remove_file(table.as_path()).unwrap();
    let restarted = Gateway::start_with_args(gateway.config, &[], &daemon_args).await;
    let list = json_output(&restarted.ocagw(&["device", "list"]).await);
    for (mac, profile, before, restored) in [
        (coda_mac, "LINUS12C", &identified, &list[0]),
        (neighbour_mac, "LINUS14", &from_table, &list[1]),
    ] {
        assert_eq!(restored["mac"], mac);
        assert_eq!(restored["port"], before["port"]);
        assert_eq!(restored["name"], before["name"]);
        assert_eq!(restored["device_profile"], profile);
        assert_eq!(restored["profile_warning"], before["profile_warning"]);
        let tree = json_output(&restarted.ocagw(&["device", "show", mac]).await);
        assert_eq!(tree["profile_warning"], before["profile_warning"]);
        assert_eq!(tree["device_profile"], profile);
        let port = u16::try_from(restored["port"].as_u64().unwrap()).unwrap();
        tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port))
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn setup_lists_and_removes_a_proxy_device_by_mac() {
    let target = simulator([127, 0, 0, 1], "LINUS14", "02:36:84:51:12:34").await;
    let gateway = Gateway::start_in(proxy_test_config(65300, 65399), &[target]).await;
    let mac = "02:36:84:51:12:34";
    assert_eq!(
        json_output(&gateway.ocagw(&["device", "list"]).await),
        json!([])
    );
    let unscanned = gateway.ocagw(&["device", "add", mac]).await;
    assert_eq!(unscanned.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&unscanned.stderr).contains("Run ocagw scan first"));
    json_output(&gateway.ocagw(&["scan"]).await);

    let oversized_name = "é".repeat(33);
    let invalid = gateway
        .ocagw(&["device", "add", mac, "--name", &oversized_name])
        .await;
    assert_eq!(invalid.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("64 UTF-8 bytes"));
    assert_eq!(
        json_output(&gateway.ocagw(&["device", "list"]).await),
        json!([])
    );

    let proxy = json_output(&gateway.ocagw(&["device", "add", "023684511234"]).await);
    assert_eq!(proxy["mac"], mac);
    assert_eq!(proxy["name"], "LINUS14 1234");
    assert_eq!(proxy["reachable"], true);
    let port = u16::try_from(proxy["port"].as_u64().unwrap()).unwrap();
    assert!((65300..=65399).contains(&port));
    assert_eq!(
        json_output(&gateway.ocagw(&["device", "list"]).await),
        json!([proxy])
    );
    let duplicate = gateway
        .ocagw(&["device", "add", mac, "--name", "Duplicate"])
        .await;
    assert_eq!(duplicate.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&duplicate.stderr).contains("already set up"));
    assert_eq!(
        json_output(&gateway.ocagw(&["device", "list"]).await),
        json!([proxy])
    );
    let address = (Ipv4Addr::LOCALHOST, port);
    let session = tokio::net::TcpStream::connect(address).await.unwrap();

    assert_eq!(
        json_output(&gateway.ocagw(&["device", "remove", mac]).await),
        proxy
    );
    let error = tokio::net::TcpStream::connect(address).await.unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::ConnectionRefused);
    drop(session);
    assert_eq!(
        json_output(&gateway.ocagw(&["device", "list"]).await),
        json!([])
    );
    assert_eq!(
        gateway
            .ocagw(&["device", "remove", mac])
            .await
            .status
            .code(),
        Some(2)
    );
}

#[tokio::test]
async fn remove_requires_a_mac_when_a_proxy_device_name_is_ambiguous() {
    let first_mac = "02:36:84:51:12:34";
    let second_mac = "02:36:84:51:12:35";
    let first = simulator([127, 0, 0, 1], "LINUS14", first_mac).await;
    let second = simulator([127, 0, 0, 2], "LINUS12C", second_mac).await;
    let gateway = Gateway::start_in(proxy_test_config(64800, 64899), &[first, second]).await;
    let name = "Stage Left Amp";
    json_output(&gateway.ocagw(&["scan"]).await);
    for mac in [first_mac, second_mac] {
        json_output(&gateway.ocagw(&["device", "add", mac, "--name", name]).await);
    }

    let ambiguous = gateway.ocagw(&["device", "remove", name]).await;
    assert_eq!(ambiguous.status.code(), Some(2));
    assert!(ambiguous.stdout.is_empty());
    let diagnostic = String::from_utf8_lossy(&ambiguous.stderr);
    for text in ["ambiguous", name, first_mac, second_mac] {
        assert!(diagnostic.contains(text), "{diagnostic}");
    }
    let listing = json_output(&gateway.ocagw(&["device", "list"]).await);
    assert_eq!(listing.as_array().unwrap().len(), 2);

    let removed = json_output(&gateway.ocagw(&["device", "remove", "023684511234"]).await);
    assert_eq!(removed["mac"], first_mac);
    let removed = json_output(&gateway.ocagw(&["device", "remove", name]).await);
    assert_eq!(removed["mac"], second_mac);

    let missing = gateway.ocagw(&["device", "remove", name]).await;
    assert_eq!(missing.status.code(), Some(2));
    let diagnostic = String::from_utf8_lossy(&missing.stderr);
    assert!(diagnostic.contains("no Proxy Device named"), "{diagnostic}");
    assert!(diagnostic.contains(name), "{diagnostic}");
}

#[cfg(unix)]
#[tokio::test]
async fn ocagwd_exits_cleanly_on_sigterm_and_sigint_and_closes_proxy_port() {
    use nix::{
        sys::signal::{Signal, kill},
        unistd::Pid,
    };

    let mac = "02:36:84:51:12:34";
    let target = simulator([127, 0, 0, 1], "LINUS14", mac).await;
    for signal in [Signal::SIGTERM, Signal::SIGINT] {
        let mut gateway = Gateway::start_in(proxy_test_config(65200, 65299), &[target]).await;
        json_output(&gateway.ocagw(&["scan"]).await);
        let proxy = json_output(&gateway.ocagw(&["device", "add", mac]).await);
        let port = u16::try_from(proxy["port"].as_u64().unwrap()).unwrap();
        let endpoint = (Ipv4Addr::LOCALHOST, port);
        let _session = tokio::net::TcpStream::connect(endpoint).await.unwrap();

        let pid = Pid::from_raw(i32::try_from(gateway.daemon.id().unwrap()).unwrap());
        kill(pid, signal).unwrap();
        let status = timeout(PROCESS_TIMEOUT, gateway.daemon.wait())
            .await
            .expect("ocagwd did not shut down")
            .unwrap();
        assert_eq!(status.code(), Some(0), "ocagwd exit after {signal}");
        let error = tokio::net::TcpStream::connect(endpoint).await.unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::ConnectionRefused);
    }
}

#[tokio::test]
async fn proxy_add_fails_when_the_entire_configured_range_is_occupied() {
    let occupied = std::net::TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
    let port = occupied.local_addr().unwrap().port();
    let mac = "02:36:84:51:12:34";
    let target = simulator([127, 0, 0, 1], "LINUS14", mac).await;
    let gateway = Gateway::start_in(proxy_test_config(port, port), &[target]).await;
    json_output(&gateway.ocagw(&["scan"]).await);

    let failed = gateway.ocagw(&["device", "add", mac]).await;
    assert_eq!(failed.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&failed.stderr).contains("no Proxy Device port available"));
    assert_eq!(
        json_output(&gateway.ocagw(&["device", "list"]).await),
        json!([])
    );
    drop(occupied);
}

#[tokio::test]
async fn occupied_stored_port_is_reported_and_reserved_for_its_mac() {
    let first_mac = "02:36:84:51:12:34";
    let second_mac = "02:36:84:51:12:35";
    let targets = [
        simulator([127, 0, 0, 1], "LINUS14", first_mac).await,
        simulator([127, 0, 0, 1], "LINUS12C", second_mac).await,
    ];
    let mut gateway = Gateway::start_in(proxy_test_config(65100, 65199), &targets).await;
    json_output(&gateway.ocagw(&["scan"]).await);
    let first = json_output(&gateway.ocagw(&["device", "add", first_mac]).await);
    let port = u16::try_from(first["port"].as_u64().unwrap()).unwrap();
    gateway.daemon.kill().await.unwrap();

    let occupied = std::net::TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).unwrap();
    let config = gateway.config;
    let mut daemon = daemon_command(&config, &targets)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let address = daemon_address(&mut daemon).await;
    let mut log = BufReader::new(daemon.stderr.take().unwrap()).lines();
    let conflict = format!("port {port} is already in use");
    timeout(PROCESS_TIMEOUT, async {
        while let Some(line) = log.next_line().await.unwrap() {
            if line.contains(first_mac) && line.contains(&conflict) {
                return;
            }
        }
        panic!("ocagwd exited without logging {conflict} for {first_mac}");
    })
    .await
    .expect("ocagwd did not log the stored-port conflict");
    let gateway = Gateway {
        daemon,
        config,
        address,
    };
    let restored = &json_output(&gateway.ocagw(&["device", "list"]).await)[0];
    assert_eq!(restored["mac"], first_mac);
    assert_eq!(restored["name"], first["name"]);
    assert_eq!(restored["port"], port);
    assert_eq!(restored["error"], format!("port {port} is already in use"));
    #[cfg(unix)]
    assert!(
        ocagw_on_terminal(&gateway, &["device", "list"])
            .await
            .contains("not presented")
    );

    // Releasing the socket must not let a different MAC take the reserved port.
    drop(occupied);
    json_output(&gateway.ocagw(&["scan"]).await);
    let second = json_output(&gateway.ocagw(&["device", "add", second_mac]).await);
    assert_ne!(second["port"], port);

    let recovered = json_output(
        &gateway
            .ocagw(&["device", "add", first_mac, "--name", "Ignored"])
            .await,
    );
    assert_eq!(recovered, first);
    assert_eq!(
        json_output(&gateway.ocagw(&["device", "list"]).await),
        json!([first, second])
    );
    tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port))
        .await
        .unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn restore_respects_a_gateway_startup_claim_on_the_saved_port() {
    use std::os::{
        linux::net::SocketAddrExt,
        unix::net::{SocketAddr as UnixSocketAddr, UnixDatagram},
    };

    let mac = "02:36:84:51:12:34";
    let target = simulator([127, 0, 0, 1], "LINUS14", mac).await;
    let config = proxy_test_config(28_000, 28_127);
    let mut gateway = Gateway::start_in(config, &[target]).await;
    json_output(&gateway.ocagw(&["scan"]).await);
    let proxy = json_output(&gateway.ocagw(&["device", "add", mac]).await);
    let port = u16::try_from(proxy["port"].as_u64().unwrap()).unwrap();

    // Hold the same kernel claim as another Gateway between its port probe
    // and TCP bind. Acquire it while the saved port is still listening.
    let claim = UnixSocketAddr::from_abstract_name(format!("ocagwd.proxy-port.{port}")).unwrap();
    let claim = UnixDatagram::bind_addr(&claim).unwrap();
    gateway.daemon.kill().await.unwrap();

    let gateway = Gateway::start_in(gateway.config, &[target]).await;
    let listed = json_output(&gateway.ocagw(&["device", "list"]).await);
    assert_eq!(listed[0]["port"], port);
    assert_eq!(listed[0]["error"], format!("port {port} is already in use"));
    let retry = gateway.ocagw(&["device", "add", mac]).await;
    assert_eq!(retry.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&retry.stderr).contains(&format!("port {port} is already in use"))
    );

    drop(claim);
    let retry = json_output(&gateway.ocagw(&["device", "add", mac]).await);
    assert_eq!(retry["port"], port);
    assert!(retry.get("error").is_none());
    tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port))
        .await
        .unwrap();
}

#[tokio::test]
async fn restores_legacy_proxy_endpoint_and_rewrites_it_on_save() {
    let mac = "02:36:84:51:12:34";
    let target = simulator([127, 0, 0, 1], "LINUS14", mac).await;
    let proxy_listener = std::net::TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
    let port = proxy_listener.local_addr().unwrap().port();
    let config = tempfile::tempdir().unwrap();
    let path = config.path().join("config.yaml");
    fs::write(
        &path,
        format!(
            "proxy_advertise_mdns: false
scan_targets: ['127.0.0.1:9']
proxies:
  '{mac}':
    adapter: coda-legacy
    model: LINUS14
    device_profile: LINUS14
    last_known_address: '{target}'
    name: Restored amplifier
    port: {port}
"
        ),
    )
    .unwrap();
    drop(proxy_listener);

    let mut gateway = Gateway::start_in(config, &[]).await;
    let listing = json_output(&gateway.ocagw(&["device", "list"]).await);
    assert_eq!(listing.as_array().unwrap().len(), 1);
    assert_eq!(listing[0]["mac"], mac);
    assert_eq!(listing[0]["name"], "Restored amplifier");
    assert_eq!(listing[0]["port"], port);
    tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port))
        .await
        .unwrap();
    let read = ["native", "send", mac, "*GET_GAIN=0"];
    assert_eq!(
        json_output(&gateway.ocagw(&read).await)["reply"],
        "*GAIN=1,0,0"
    );

    let saved: serde_yaml_ng::Value = serde_yaml_ng::from_slice(&fs::read(&path).unwrap()).unwrap();
    let setup = &saved["proxies"][mac];
    assert!(setup.get("last_known_address").is_none());
    assert_eq!(setup["last_known_endpoint"]["kind"], "host_port");
    assert_eq!(setup["last_known_endpoint"]["host"], "127.0.0.1");
    assert_eq!(setup["last_known_endpoint"]["port"], target.port());
    assert_eq!(saved["scan_targets"][0], "127.0.0.1:9");

    gateway.daemon.kill().await.unwrap();
    let restarted = Gateway::start_in(gateway.config, &[]).await;
    assert_eq!(
        json_output(&restarted.ocagw(&read).await)["reply"],
        "*GAIN=1,0,0"
    );
    assert_eq!(
        json_output(&restarted.ocagw(&["device", "list"]).await)[0]["port"],
        port
    );
}

#[tokio::test]
async fn ocagwd_rejects_unknown_fields_in_endpoint_config() {
    assert_endpoint_config_error(
        "    last_known_endpoint:
      kind: host_port
      host: 127.0.0.1
      port: 3000
      unexpected: true",
        "unknown field `unexpected`",
    )
    .await;
}

#[tokio::test]
async fn ocagwd_reports_an_invalid_legacy_endpoint_address() {
    assert_endpoint_config_error(
        "    last_known_address: '127.0.0.1:invalid'",
        "invalid socket address syntax",
    )
    .await;
}

#[tokio::test]
async fn ocagwd_rejects_both_saved_endpoint_keys() {
    assert_endpoint_config_error(
        "    last_known_address: '127.0.0.1:3000'
    last_known_endpoint:
      kind: host_port
      host: 127.0.0.1
      port: 3000",
        "duplicate field `last_known_endpoint`",
    )
    .await;
}

async fn assert_endpoint_config_error(endpoint_fields: &str, expected: &str) {
    let config = tempfile::tempdir().unwrap();
    fs::write(
        config.path().join("config.yaml"),
        format!(
            "proxies:
  '02:36:84:51:12:34':
    adapter: coda-legacy
    model: LINUS14
    device_profile: LINUS14
{endpoint_fields}
    name: Amplifier
    port: 65000
",
        ),
    )
    .unwrap();

    let output = daemon_startup_failure(daemon_command(&config, &[])).await;
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("config.yaml"), "{error}");
    assert!(error.contains(expected), "{error}");
}

#[tokio::test]
async fn restart_ignores_a_partial_config_write_and_keeps_a_device_removed() {
    let kept_mac = "02:36:84:51:12:34";
    let removed_mac = "02:36:84:51:12:35";
    let targets = [
        simulator([127, 0, 0, 1], "LINUS14", kept_mac).await,
        simulator([127, 0, 0, 1], "LINUS12C", removed_mac).await,
    ];
    let mut gateway = Gateway::start_in(proxy_test_config(64900, 64999), &targets).await;
    json_output(&gateway.ocagw(&["scan"]).await);
    let mut kept = json_output(&gateway.ocagw(&["device", "add", kept_mac]).await);
    json_output(&gateway.ocagw(&["device", "add", removed_mac]).await);
    json_output(&gateway.ocagw(&["device", "remove", removed_mac]).await);
    gateway.daemon.kill().await.unwrap();

    // Model an interrupted next write before its rename, leaving the published config alone.
    let interrupted = gateway.config.path().join(".config.yaml.interrupted");
    fs::write(&interrupted, "proxies: [").unwrap();
    let restarted = Gateway::start_in(gateway.config, &targets).await;
    kept["reachable"] = json!(false);
    assert_eq!(
        json_output(&restarted.ocagw(&["device", "list"]).await),
        json!([kept])
    );
    assert!(!interrupted.exists());
}

#[tokio::test]
async fn proxy_uses_the_configured_port_range_and_reports_scan_reachability() {
    let mac = "02:36:84:51:12:34";
    let simulator = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let SocketAddr::V4(target) = simulator.local_addr().unwrap() else {
        unreachable!("bound an IPv4 socket");
    };
    let gateway = Gateway::start_in(proxy_test_config(65400, 65499), &[target]).await;
    let identity = b"*DEVINFO_LINUS14_023684511234";
    let (scan, ()) = tokio::join!(
        gateway.ocagw(&["scan"]),
        reply_to_discovery(&simulator, identity)
    );
    assert_eq!(json_output(&scan)[0]["mac"], mac);

    let mut proxy = json_output(&gateway.ocagw(&["device", "add", mac]).await);
    let port = u16::try_from(proxy["port"].as_u64().unwrap()).unwrap();
    assert!((65400..=65499).contains(&port));
    assert_eq!(proxy["reachable"], true);
    assert_eq!(json_output(&gateway.ocagw(&["scan"]).await), json!([]));
    // The Native Device went silent. Keep its socket bound for the next Scan.
    receive_native_packet(&simulator, b"*GETDEVINFO").await;
    proxy["reachable"] = json!(false);
    assert_eq!(
        json_output(&gateway.ocagw(&["device", "list"]).await),
        json!([proxy])
    );
    tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port))
        .await
        .unwrap();

    let (scan, ()) = tokio::join!(
        gateway.ocagw(&["scan"]),
        reply_to_discovery(&simulator, identity)
    );
    assert_eq!(json_output(&scan)[0]["mac"], mac);
    proxy["reachable"] = json!(true);
    assert_eq!(
        json_output(&gateway.ocagw(&["device", "list"]).await),
        json!([proxy])
    );
    json_output(&gateway.ocagw(&["device", "remove", mac]).await);
}

async fn discover_scripted_simulator() -> (UdpSocket, Gateway) {
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let SocketAddr::V4(target) = socket.local_addr().unwrap() else {
        unreachable!("bound an IPv4 socket");
    };
    let gateway = queue_test_gateway(target).await;
    let (scan, ()) = tokio::join!(
        gateway.ocagw(&["scan"]),
        reply_to_discovery(&socket, b"*DEVINFO_LINUS14_023684511234")
    );
    assert_eq!(json_output(&scan).as_array().unwrap().len(), 1);
    (socket, gateway)
}

#[tokio::test]
async fn endpoint_setup_waits_for_a_moved_macs_transaction_and_excludes_scan() {
    let mac = "02:36:84:51:12:34";
    let (original, mut gateway) = discover_scripted_simulator().await;
    let mut logs = BufReader::new(gateway.daemon.stderr.take().unwrap()).lines();
    wait_for_daemon_log(&mut logs, "Scan requested").await;
    let moved = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let endpoint = moved.local_addr().unwrap().to_string();
    let read_args = ["native", "send", mac, "*GET_GAIN=0"];
    let read = gateway.ocagw(&read_args);
    let setup_after_read = async {
        let reader = receive_native_packet(&original, b"*GET_GAIN=0").await;
        let setup_args = [
            "device",
            "add",
            "--adapter",
            "coda-legacy",
            "--endpoint",
            &endpoint,
        ];
        let setup = gateway.ocagw(&setup_args);
        let observe = async {
            let mut packet = [0; 128];
            assert!(
                timeout(Duration::from_millis(150), moved.recv_from(&mut packet))
                    .await
                    .is_err(),
                "Endpoint identification started before the old address sent its reply"
            );
            original.send_to(b"*GAIN=1,0,-60", reader).await.unwrap();
            let identity_peer = receive_native_packet(&moved, b"*GETDEVINFO").await;
            let scan = gateway.ocagw(&["scan"]);
            let observe_scan = async {
                wait_for_daemon_log(&mut logs, "Scan requested").await;
                assert!(
                    timeout(Duration::from_millis(150), original.recv_from(&mut packet))
                        .await
                        .is_err(),
                    "Scan started before Endpoint identification finished"
                );
                moved
                    .send_to(b"*DEVINFO_LINUS14_023684511234", identity_peer)
                    .await
                    .unwrap();
                receive_native_packet(&original, b"*GETDEVINFO").await;
            };
            let (scan, ()) = tokio::join!(scan, observe_scan);
            assert_eq!(json_output(&scan), json!([]));
        };
        let (setup, ()) = tokio::join!(setup, observe);
        assert_eq!(json_output(&setup)["mac"], mac);
    };
    let (read, ()) = tokio::join!(read, setup_after_read);
    assert_eq!(json_output(&read)["reply"], "*GAIN=1,0,-60");
}

#[tokio::test]
async fn confirmed_write_restores_reachability_after_a_concurrent_scan() {
    let mac = "02:36:84:51:12:34";
    let (simulator, gateway) = discover_scripted_simulator().await;
    json_output(&gateway.ocagw(&["device", "add", mac]).await);

    let set = ["set", mac, "Channel 1/Gain", "-6"];
    let write = gateway.ocagw(&set);
    let scan_during_write = async {
        let set_peer = receive_native_packet(&simulator, b"*SET_GAIN=1,0,-60").await;
        let read_peer = receive_native_packet(&simulator, b"*GET_GAIN=0").await;
        assert_eq!(set_peer, read_peer);

        let (scan, _) = tokio::join!(
            gateway.ocagw(&["scan"]),
            receive_native_packet(&simulator, b"*GETDEVINFO")
        );
        assert_eq!(json_output(&scan), json!([]));
        let list = gateway.ocagw(&["device", "list"]).await;
        assert_eq!(json_output(&list)[0]["reachable"], false);
        simulator
            .send_to(b"*GAIN=1,0,-60", read_peer)
            .await
            .unwrap();
    };
    let (output, ()) = tokio::join!(write, scan_during_write);
    assert_eq!(json_output(&output)["value"], -6.0);
    let list = gateway.ocagw(&["device", "list"]).await;
    assert_eq!(json_output(&list)[0]["reachable"], true);
}

#[tokio::test]
async fn unconfirmed_writes_rediscover_and_back_off_without_retrying_the_set() {
    let mac = "02:36:84:51:12:34";
    let simulator = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let SocketAddr::V4(target) = simulator.local_addr().unwrap() else {
        unreachable!("bound an IPv4 socket");
    };
    let gateway = Gateway::start_in(live_read_config(), &[target]).await;
    let (scan, ()) = tokio::join!(
        gateway.ocagw(&["scan"]),
        reply_to_discovery(&simulator, b"*DEVINFO_LINUS14_023684511234")
    );
    assert_eq!(json_output(&scan)[0]["mac"], mac);
    json_output(&gateway.ocagw(&["device", "add", mac]).await);

    let set = ["set", mac, "Channel 1/Gain", "-6"];
    let silent = async {
        receive_native_packet(&simulator, b"*SET_GAIN=1,0,-60").await;
        receive_native_packet(&simulator, b"*GET_GAIN=0").await;
    };
    let (output, ()) = tokio::join!(gateway.ocagw(&set), silent);
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("write read-back timed out"));
    receive_native_packet(&simulator, b"*GETDEVINFO").await;

    // The next operation waits for the discovery Scan, which finds no matching MAC.
    let recovering = gateway.ocagw(&set).await;
    assert_eq!(recovering.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&recovering.stderr).contains("rediscovery is backed off"));
    let backed_off = timeout(Duration::from_millis(175), gateway.ocagw(&set))
        .await
        .expect("an active discovery backoff should fail without a native timeout");
    assert_eq!(backed_off.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&backed_off.stderr).contains("rediscovery is backed off"));
    assert_eq!(
        simulator.try_recv_from(&mut [0; 128]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

async fn reply_to_discovery(socket: &UdpSocket, reply: &[u8]) {
    let peer = receive_native_packet(socket, b"*GETDEVINFO").await;
    socket.send_to(reply, peer).await.unwrap();
}

async fn receive_native_packet(socket: &UdpSocket, expected: &[u8]) -> SocketAddr {
    let mut buffer = [0; 128];
    let (len, peer) = timeout(PROCESS_TIMEOUT, socket.recv_from(&mut buffer))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&buffer[..len], expected);
    peer
}

#[tokio::test]
async fn native_send_prints_the_raw_gain_reply_as_json() {
    let target = simulator([127, 0, 0, 1], "LINUS14", "02:36:84:51:12:34").await;
    let gateway = Gateway::start(&[target]).await;
    assert_eq!(
        json_output(&gateway.ocagw(&["scan"]).await)
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let output = gateway
        .ocagw(&["native", "send", "023684511234", "*GET_GAIN=0"])
        .await;
    assert_eq!(
        json_output(&output),
        json!({
            "request": "*GET_GAIN=0",
            "reply": "*GAIN=1,0,0",
            "bypasses_cache": true,
            "bypasses_confirmation": true
        })
    );
}

#[tokio::test]
async fn native_transactions_follow_a_moved_mac_and_remember_its_address() {
    let mac = "02:36:84:51:12:34";
    let original = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let SocketAddr::V4(old_address) = original.local_addr().unwrap() else {
        unreachable!("bound an IPv4 socket");
    };
    let moved = NativeSimulator::bind(
        SocketAddrV4::new(Ipv4Addr::new(127, 0, 0, 2), 0),
        "LINUS14".to_owned(),
        mac,
    )
    .await
    .unwrap();
    let new_address = moved.local_addr().unwrap();
    let mut gateway =
        Gateway::start_in(proxy_test_config(65500, 65535), &[old_address, new_address]).await;
    let (scan, ()) = tokio::join!(
        gateway.ocagw(&["scan"]),
        reply_to_discovery(&original, b"*DEVINFO_LINUS14_023684511234")
    );
    assert_eq!(json_output(&scan).as_array().unwrap().len(), 1);
    let proxy = json_output(&gateway.ocagw(&["device", "add", mac]).await);

    // Keep ownership of the socket while changing the identity at the old address.
    let replacement = tokio::spawn(async move {
        loop {
            reply_to_discovery(&original, b"*DEVINFO_LINUS12C_023684511235").await;
        }
    });
    tokio::spawn(moved.run());

    // The Native write has no reply. A separate raw read checks which value arrived.
    let write = gateway
        .ocagw(&["native", "send", mac, "*SET_GAIN=1,0,-73"])
        .await;
    assert_eq!(write.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&write.stderr).contains("Native command timed out"));
    let read = ["native", "send", mac, "*GET_GAIN=0"];
    assert_eq!(
        json_output(&gateway.ocagw(&read).await)["reply"],
        "*GAIN=1,0,-73"
    );
    assert_eq!(
        json_output(&gateway.ocagw(&["device", "list"]).await),
        json!([proxy])
    );

    gateway.daemon.kill().await.unwrap();
    // Only the old endpoint can be scanned on this run. The new one must be remembered.
    let restarted = Gateway::start_in(gateway.config, &[old_address]).await;
    assert_eq!(
        json_output(&restarted.ocagw(&read).await)["reply"],
        "*GAIN=1,0,-73"
    );
    assert_eq!(
        json_output(&restarted.ocagw(&["device", "list"]).await),
        json!([proxy])
    );
    replacement.abort();
    assert!(replacement.await.unwrap_err().is_cancelled());
}

#[tokio::test]
async fn simultaneous_native_timeouts_share_a_scan_and_back_off_for_a_missing_mac() {
    let first_mac = "02:36:84:51:12:34";
    let second_mac = "02:36:84:51:12:35";
    let first = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let second = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let witness = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let moved = NativeSimulator::bind(
        SocketAddrV4::new(Ipv4Addr::new(127, 0, 0, 2), 0),
        "LINUS12C".to_owned(),
        second_mac,
    )
    .await
    .unwrap();
    let mut targets: Vec<_> = [&first, &second, &witness]
        .into_iter()
        .map(|socket| match socket.local_addr().unwrap() {
            SocketAddr::V4(address) => address,
            SocketAddr::V6(_) => unreachable!("bound an IPv4 socket"),
        })
        .collect();
    targets.push(moved.local_addr().unwrap());
    let gateway = Gateway::start(&targets).await;
    let (scan, (), ()) = tokio::join!(
        gateway.ocagw(&["scan"]),
        reply_to_discovery(&first, b"*DEVINFO_LINUS14_023684511234"),
        reply_to_discovery(&second, b"*DEVINFO_LINUS12C_023684511235")
    );
    assert_eq!(json_output(&scan).as_array().unwrap().len(), 2);
    receive_native_packet(&witness, b"*GETDEVINFO").await;
    tokio::spawn(moved.run());

    let missing = ["native", "send", first_mac, "*GET_GAIN=0"];
    let moving = ["native", "send", second_mac, "*GET_GAIN=0"];
    let (failed, followed, _, _) = tokio::join!(
        gateway.ocagw(&missing),
        gateway.ocagw(&moving),
        receive_native_packet(&first, b"*GET_GAIN=0"),
        receive_native_packet(&second, b"*GET_GAIN=0"),
    );
    assert_eq!(failed.status.code(), Some(1));
    assert_eq!(json_output(&followed)["reply"], "*GAIN=1,0,0");

    receive_native_packet(&witness, b"*GETDEVINFO").await;
    receive_native_packet(&first, b"*GETDEVINFO").await;
    let backed_off = gateway.ocagw(&missing).await;
    assert_eq!(backed_off.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&backed_off.stderr).contains("rediscovery is backed off"));
    let mut first_packet = [0; 128];
    let mut witness_packet = [0; 128];
    let quiet_window = Duration::from_millis(100);
    let (first_packet, witness_packet) = tokio::join!(
        timeout(quiet_window, first.recv(&mut first_packet)),
        timeout(quiet_window, witness.recv(&mut witness_packet)),
    );
    assert!(first_packet.is_err(), "backoff sent another Native packet");
    assert!(witness_packet.is_err(), "rediscovery sent a second Scan");
}

#[tokio::test]
async fn polls_are_staggered_across_native_devices() {
    let macs = [
        "02:36:84:51:12:30",
        "02:36:84:51:12:31",
        "02:36:84:51:12:32",
        "02:36:84:51:12:33",
        "02:36:84:51:12:34",
        "02:36:84:51:12:35",
        "02:36:84:51:12:36",
    ];
    let mut targets = Vec::new();
    let mut simulators = Vec::new();
    for mac in macs {
        let (target, controls) = controlled_simulator([127, 0, 0, 1], "LINUS14", mac).await;
        targets.push(target);
        simulators.push(controls);
    }
    let config = tempfile::tempdir().unwrap();
    fs::write(
        config.path().join("config.yaml"),
        "proxy_advertise_mdns: false\nproxy_port_min: 0\nproxy_port_max: 0\nactive_poll_interval_ms: 300\nidle_poll_interval_ms: 1000\n",
    )
    .unwrap();
    let mut gateway = Gateway::start_in(config, &targets).await;
    assert_eq!(
        json_output(&gateway.ocagw(&["scan"]).await)
            .as_array()
            .unwrap()
            .len(),
        macs.len()
    );
    for mac in macs {
        json_output(&gateway.ocagw(&["device", "add", mac]).await);
    }
    gateway.daemon.kill().await.unwrap();
    let mut logs: Vec<_> = simulators
        .iter()
        .map(SimulatorControls::subscribe_packets)
        .collect();
    let _restored = Gateway::start_in(gateway.config, &targets).await;
    let mut starts = Vec::new();
    for log in &mut logs {
        starts.push(
            timeout(PROCESS_TIMEOUT, async {
                loop {
                    let packet = log.recv().await.unwrap();
                    if packet.direction == PacketDirection::Received
                        && packet.payload == "*GET_GAIN=0"
                    {
                        break packet.at;
                    }
                }
            })
            .await
            .unwrap(),
        );
    }
    starts.sort_unstable();
    let spread = starts.last().unwrap().duration_since(starts[0]);
    eprintln!(
        "First idle polls for {} restored Native Devices spanned {spread:?}",
        macs.len()
    );
    assert!(spread >= Duration::from_millis(450), "{spread:?}");
}

#[tokio::test]
async fn polls_use_the_native_device_rediscovery_backoff() {
    let mac = "02:36:84:51:12:34";
    // Keep the Simulator's endpoint bound while it goes silent.
    let simulator = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let SocketAddr::V4(target) = simulator.local_addr().unwrap() else {
        unreachable!("bound an IPv4 socket");
    };
    let config = tempfile::tempdir().unwrap();
    fs::write(
        config.path().join("config.yaml"),
        "proxy_advertise_mdns: false\nproxy_port_min: 0\nproxy_port_max: 0\nidle_poll_interval_ms: 300\n",
    )
    .unwrap();
    let gateway = Gateway::start_in(config, &[target]).await;
    let (scan, ()) = tokio::join!(
        gateway.ocagw(&["scan"]),
        reply_to_discovery(&simulator, b"*DEVINFO_LINUS14_023684511234"),
    );
    assert_eq!(json_output(&scan)[0]["mac"], mac);
    json_output(&gateway.ocagw(&["device", "add", mac]).await);
    let recover = async || {
        let mut buffer = [0; 128];
        for expected in [b"*GET_GAIN=0".as_slice(), b"*GETDEVINFO".as_slice()] {
            let len = timeout(Duration::from_secs(13), simulator.recv(&mut buffer))
                .await
                .expect("no poll or rediscovery at the expected backoff")
                .unwrap();
            assert_eq!(&buffer[..len], expected);
        }
        std::time::Instant::now()
    };
    let first = recover().await;
    let mut packet = [0; 128];
    let observed = timeout(Duration::from_millis(1500), simulator.recv(&mut packet)).await;
    assert!(
        observed.is_err(),
        "polling sent a packet during backoff: {packet:?}"
    );
    let listing = json_output(&gateway.ocagw(&["device", "list"]).await);
    assert_eq!(listing[0]["reachable"], false);
    let read = gateway.ocagw(&["get", mac, "Channel 1/Gain"]).await;
    assert_eq!(read.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&read.stderr).contains("rediscovery is backed off"));

    let second = recover().await;
    let third = recover().await;
    let initial_gap = second - first;
    let doubled_gap = third - second;
    eprintln!("Automatic rediscovery intervals {initial_gap:?} and {doubled_gap:?}");
    assert!((4.8..6.5).contains(&initial_gap.as_secs_f64()));
    assert!((9.5..12.0).contains(&doubled_gap.as_secs_f64()));

    // The automatic rediscovery is still running when the explicit Scan arrives.
    let started = std::time::Instant::now();
    let (scan, ()) = timeout(Duration::from_millis(1750), async {
        tokio::join!(
            gateway.ocagw(&["scan"]),
            reply_to_discovery(&simulator, b"*DEVINFO_LINUS14_023684511234"),
        )
    })
    .await
    .expect("an explicit Scan should finish even during background rediscovery");
    eprintln!(
        "Explicit Scan during background rediscovery took {:?}",
        started.elapsed()
    );
    assert_eq!(json_output(&scan)[0]["mac"], mac);
    let after_scan = recover().await;
    let reset_gap = recover().await - after_scan;
    eprintln!("Automatic rediscovery interval after a successful Scan was {reset_gap:?}");
    assert!((4.8..6.5).contains(&reset_gap.as_secs_f64()));
}

#[tokio::test]
async fn native_send_requires_the_mac_to_be_discovered() {
    let target = simulator([127, 0, 0, 1], "LINUS14", "02:36:84:51:12:34").await;
    let gateway = Gateway::start(&[target]).await;

    let output = gateway
        .ocagw(&["native", "send", "02:36:84:51:12:34", "*GET_GAIN=0"])
        .await;
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unknown MAC 02:36:84:51:12:34"));
}

#[tokio::test]
async fn native_send_times_out_when_the_native_simulator_is_silent() {
    let simulator = NativeSimulator::bind(
        SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0),
        "LINUS14".to_owned(),
        "02:36:84:51:12:34",
    )
    .await
    .unwrap()
    .with_scan_only(true);
    let target = simulator.local_addr().unwrap();
    tokio::spawn(simulator.run());
    let gateway = Gateway::start(&[target]).await;
    assert_eq!(
        json_output(&gateway.ocagw(&["scan"]).await)
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let output = gateway
        .ocagw(&[
            "native",
            "send",
            "02:36:84:51:12:34",
            "*GET_GAIN=0",
            "--json",
        ])
        .await;
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("Native command timed out"));
}

#[tokio::test]
async fn native_send_queues_transactions_for_the_same_mac() {
    let (simulator, mut gateway) = discover_scripted_simulator().await;
    let mut logs = BufReader::new(gateway.daemon.stderr.take().unwrap()).lines();
    let mut packet = [0; 128];
    let first = gateway
        .ocagw_command(&["native", "send", "023684511234", "*GET_GAIN=0"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (len, first_peer) = timeout(PROCESS_TIMEOUT, simulator.recv_from(&mut packet))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&packet[..len], b"*GET_GAIN=0");

    let second = gateway.ocagw(&["native", "send", "02:36:84:51:12:34", "*GET_GAIN=1"]);
    let answer_requests = async {
        tokio::select! {
            packet = simulator.recv_from(&mut packet) => {
                panic!("a second Native command arrived before the first reply: {packet:?}");
            }
            () = wait_for_daemon_log(&mut logs, "Queued transaction for Native Device 02:36:84:51:12:34") => {}
        }
        simulator
            .send_to(b"*GAIN=1,0,10", first_peer)
            .await
            .unwrap();
        let (len, second_peer) = timeout(PROCESS_TIMEOUT, simulator.recv_from(&mut packet))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&packet[..len], b"*GET_GAIN=1");
        simulator
            .send_to(b"*GAIN=2,0,20", second_peer)
            .await
            .unwrap();
    };
    let (second, ()) = tokio::join!(second, answer_requests);
    let first = timeout(PROCESS_TIMEOUT, first.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(json_output(&first)["reply"], "*GAIN=1,0,10");
    assert_eq!(json_output(&second)["reply"], "*GAIN=2,0,20");
}

#[tokio::test]
async fn native_send_discards_replies_for_another_command_or_channel() {
    let (simulator, gateway) = discover_scripted_simulator().await;
    let send = gateway.ocagw(&["native", "send", "023684511234", "*GET_GAIN=0"]);
    let answer = async {
        let mut packet = [0; 128];
        let (len, peer) = timeout(PROCESS_TIMEOUT, simulator.recv_from(&mut packet))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&packet[..len], b"*GET_GAIN=0");
        for reply in ["*MUTE=1", "*GAIN=2,0,20", "*GAIN=1,0,10\r\n"] {
            simulator.send_to(reply.as_bytes(), peer).await.unwrap();
        }
    };
    let (output, ()) = tokio::join!(send, answer);
    assert_eq!(json_output(&output)["reply"], "*GAIN=1,0,10\r\n");
}

#[tokio::test]
async fn control_api_documents_and_sends_native_commands() {
    let target = simulator([127, 0, 0, 1], "LINUS14", "02:36:84:51:12:34").await;
    let gateway = Gateway::start(&[target]).await;
    assert_eq!(
        json_output(&gateway.ocagw(&["scan"]).await)
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let base = format!("http://{}", gateway.address);
    tokio::task::spawn_blocking(move || {
        let http = ureq::Agent::config_builder()
            .proxy(None)
            .timeout_global(Some(PROCESS_TIMEOUT))
            .build()
            .new_agent();
        let document: Value = http
            .get(&format!("{base}/openapi.json"))
            .call()
            .unwrap()
            .body_mut()
            .read_json()
            .unwrap();
        let operation = &document["paths"]["/native/{mac}/send"]["post"];
        assert_eq!(operation["operationId"], "sendNative");
        assert!(operation["responses"]["404"].is_object());
        assert!(operation["responses"]["504"].is_object());

        let reply: Value = http
            .post(&format!("{base}/native/02:36:84:51:12:34/send"))
            .send_json(json!({"request": "*GET_GAIN=0"}))
            .unwrap()
            .body_mut()
            .read_json()
            .unwrap();
        assert_eq!(
            reply,
            json!({
                "request": "*GET_GAIN=0",
                "reply": "*GAIN=1,0,0",
                "bypasses_cache": true,
                "bypasses_confirmation": true
            })
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn scan_lists_both_native_devices() {
    let first = simulator([127, 0, 0, 1], "LINUS14", "02:36:84:51:12:34").await;
    let second = simulator([127, 0, 0, 2], "LINUS12C", "02:36:84:51:12:35").await;
    let gateway = Gateway::start(&[first, second]).await;

    let devices = json_output(&gateway.ocagw(&["scan"]).await);
    assert_eq!(
        devices,
        json!([
            {"model": "LINUS14", "mac": "02:36:84:51:12:34", "address": "127.0.0.1", "status": "controllable"},
            {"model": "LINUS12C", "mac": "02:36:84:51:12:35", "address": "127.0.0.2", "status": "controllable"}
        ])
    );
}

#[tokio::test]
async fn scan_distinguishes_device_profiles_and_uncontrollable_models() {
    let models = [
        ("LINUS 14D", "02:36:84:51:12:41", "controllable"),
        ("LINUS10-C", "02:36:84:51:12:42", "controllable"),
        ("LINUS5-C", "02:36:84:51:12:43", "controllable"),
        ("LINUS10", "02:36:84:51:12:44", "not_controllable"),
        ("LINUS CON", "02:36:84:51:12:45", "not_controllable"),
        ("NEW MODEL", "02:36:84:51:12:46", "no_device_profile"),
    ];
    let mut targets = Vec::new();
    for (model, mac, _) in models {
        targets.push(simulator([127, 0, 0, 1], model, mac).await);
    }
    let gateway = Gateway::start(&targets).await;

    let devices = json_output(&gateway.ocagw(&["scan"]).await);
    let actual: Vec<_> = devices
        .as_array()
        .unwrap()
        .iter()
        .map(|device| {
            (
                device["model"].as_str().unwrap(),
                device["mac"].as_str().unwrap(),
                device["status"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(actual, models);
}

#[tokio::test]
async fn default_control_api_only_accepts_loopback_host_headers() {
    let target = simulator([127, 0, 0, 1], "LINUS14", "02:36:84:51:12:34").await;
    let gateway = Gateway::start(&[target]).await;
    let address = gateway.address;

    tokio::task::spawn_blocking(move || {
        let http = ureq::Agent::config_builder()
            .proxy(None)
            .timeout_global(Some(PROCESS_TIMEOUT))
            .http_status_as_error(false)
            .build()
            .new_agent();
        let url = format!("http://{address}/openapi.json");
        let host_with_port = address.to_string();
        for (host, status) in [
            ("evil.example", 421),
            ("localhost.example", 421),
            ("127.0.0.1:bad", 421),
            (&host_with_port, 200),
            ("127.0.0.1", 200),
            ("LOCALHOST", 200),
            ("localhost:8080", 200),
            ("[::1]", 200),
            ("[::1]:8080", 200),
        ] {
            let response = http.get(&url).header("Host", host).call().unwrap();
            assert_eq!(response.status(), status, "Host {host}");
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn control_api_serves_openapi_and_scan_on_localhost() {
    let target = simulator([127, 0, 0, 1], "LINUS14", "02:36:84:51:12:34").await;
    let gateway = Gateway::start(&[target]).await;
    assert_eq!(gateway.address.ip(), Ipv4Addr::LOCALHOST);
    #[cfg(unix)]
    assert_no_non_loopback_listener(gateway.address.port());

    let base = format!("http://{}", gateway.address);
    let devices: Value =
        tokio::task::spawn_blocking(move || {
            let http = ureq::Agent::config_builder()
                .proxy(None)
                .timeout_global(Some(PROCESS_TIMEOUT))
                .build()
                .new_agent();
            let mut response = http.get(&format!("{base}/openapi.json")).call().unwrap();
            assert_eq!(response.headers()["content-type"], "application/json");
            let document: Value = response.body_mut().read_json().unwrap();
            assert_eq!(document["openapi"], "3.1.0");
            let bearer = &document["components"]["securitySchemes"]["bearerAuth"];
            assert_eq!(bearer["type"], "http");
            assert_eq!(bearer["scheme"], "bearer");
            assert_eq!(document["security"], json!([{"bearerAuth": []}, {}]));
            for (path, method) in [
                ("/openapi.json", "get"),
                ("/scan", "post"),
                ("/proxies", "get"),
                ("/proxies", "post"),
                ("/proxies/{mac}", "get"),
                ("/proxies/{mac}", "post"),
                ("/proxies/{mac}", "delete"),
                ("/proxies/{mac}/values/{role_path}", "get"),
                ("/proxies/{mac}/values/{role_path}", "put"),
                ("/native/{mac}/send", "post"),
            ] {
                assert!(document["paths"][path][method]["responses"]["401"].is_object());
                assert_eq!(
                    document["paths"][path][method]["responses"]["421"]["$ref"],
                    "#/components/responses/MisdirectedRequest"
                );
            }
            let scan = &document["paths"]["/scan"]["post"];
            assert_eq!(scan["operationId"], "scan");
            assert_eq!(
                scan["responses"]["200"]["content"]["application/json"]["schema"]["type"],
                "array"
            );
            let schemas = &document["components"]["schemas"];
            assert_eq!(
                document["paths"]["/proxies"]["post"]["requestBody"]["content"]["application/json"]
                    ["schema"]["$ref"],
                "#/components/schemas/AddProxyByEndpoint"
            );
            let setting = &document["paths"]["/proxies/{mac}/values/{role_path}"]["put"]
                ["requestBody"]["content"]["application/json"]["schema"]["properties"]["value"];
            assert_eq!(setting["$ref"], "#/components/schemas/PropertySetting");
            let live_values = schemas["LivePropertyValue"]["oneOf"].as_array().unwrap();
            assert_eq!(
                live_values[..4],
                [
                    json!({"type": "number", "description": "Gain in dB."}),
                    json!({"type": "boolean", "description": "Mute state. True means muted."}),
                    json!({"$ref": "#/components/schemas/PanBalanceValue"}),
                    json!({"$ref": "#/components/schemas/SwitchValue"})
                ]
            );
            assert_eq!(live_values.len(), 8);
            assert_eq!(live_values[4]["type"], "string");
            for (schema, field, kind) in [
                (&live_values[5], "number", Some("number")),
                (&live_values[6], "boolean", Some("boolean")),
                (&live_values[7], "json", None),
            ] {
                assert_eq!(schema["type"], "object");
                assert_eq!(schema["required"], json!([field]));
                assert_eq!(schema["properties"][field]["type"].as_str(), kind);
                assert_eq!(schema["additionalProperties"], false);
            }
            let setting_types: Vec<_> = schemas["PropertySetting"]["oneOf"].as_array().unwrap()
                .iter().map(|schema| schema["type"].as_str().unwrap()).collect();
            assert_eq!(setting_types, ["number", "boolean", "string", "object", "array"]);
            assert_eq!(schemas["PanBalanceValue"]["required"], json!(["pan_balance"]));
            assert_eq!(schemas["SwitchValue"]["properties"]["switch"]["minimum"], 1);
            assert_eq!(schemas["AdapterSettings"]["type"], "object");
            let firmware = &schemas["AdapterSettings"]["properties"]["firmware"];
            let description = firmware["description"].as_str().unwrap();
            assert!(description.contains("For SQ, omitting firmware selects 1.5 and adds the assumed-firmware warning."));
            assert!(description.contains("Firmware must be omitted for SQ+."));
            assert!(firmware.get("default").is_none());
            assert_eq!(firmware["enum"], json!(["1.5", "1.6", 1.5, 1.6]));
            for schema in ["AddProxyByEndpoint", "ProxyDevice", "ProxyTree"] {
                assert_eq!(
                    schemas[schema]["properties"]["settings"]["$ref"],
                    "#/components/schemas/AdapterSettings"
                );
            }
            for schema in ["ProxyDevice", "ProxyTree"] {
                assert_eq!(
                    schemas[schema]["properties"]["profile_warning"]["type"],
                    json!(["string", "null"])
                );
                assert_eq!(
                    schemas[schema]["properties"]["device_profile"]["type"],
                    "string"
                );
            }

            http.post(&format!("{base}/scan"))
                .send_empty()
                .unwrap()
                .body_mut()
                .read_json()
                .unwrap()
        })
        .await
        .unwrap();
    assert_eq!(
        devices,
        json_output(&gateway.ocagw(&["scan", "--json"]).await)
    );
}

#[cfg(unix)]
fn assert_no_non_loopback_listener(port: u16) {
    if let Some(ip) = non_loopback_ipv4() {
        let address = SocketAddr::from((ip, port));
        let error = std::net::TcpStream::connect_timeout(&address, Duration::from_secs(1))
            .expect_err("the default Control API accepted a connection on a non-loopback address");
        assert_eq!(error.kind(), std::io::ErrorKind::ConnectionRefused);
        eprintln!("Default Control API refused a connection on local non-loopback IPv4 {ip}");
    } else {
        eprintln!("Skipping the non-loopback connection check: no local non-loopback IPv4 address");
    }
}

#[cfg(unix)]
fn non_loopback_ipv4() -> Option<Ipv4Addr> {
    nix::ifaddrs::getifaddrs()
        .expect("could not enumerate local interfaces")
        .filter_map(|interface| Some(interface.address?.as_sockaddr_in()?.ip()))
        .find(|address| !address.is_loopback() && !address.is_unspecified())
}

#[tokio::test]
async fn ocagwd_rejects_an_invalid_scan_config() {
    let config = tempfile::tempdir().unwrap();
    fs::write(config.path().join("config.yaml"), "scan_targets: [invalid]").unwrap();

    let output = daemon_startup_failure(daemon_command(&config, &[])).await;
    assert!(String::from_utf8_lossy(&output.stderr).contains("config.yaml"));
}

#[tokio::test]
async fn ocagwd_rejects_a_reply_timeout_over_5000_ms() {
    let config = tempfile::tempdir().unwrap();
    fs::write(
        config.path().join("config.yaml"),
        "coda_legacy_reply_timeout_ms: 5001\n",
    )
    .unwrap();

    let output = daemon_startup_failure(daemon_command(&config, &[])).await;
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("coda_legacy_reply_timeout_ms must be between 1 and 5000"),
        "{error}"
    );
}

#[tokio::test]
async fn ocagwd_accepts_the_stack_maximum_pending_command_floor() {
    use std::io::Write;

    let config = live_read_config();
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(config.path().join("config.yaml"))
        .unwrap();
    writeln!(file, "proxy_pending_command_capacity: 65535").unwrap();
    let mac = "02:36:84:51:12:34";
    let target = simulator([127, 0, 0, 1], "LINUS14", mac).await;
    let (gateway, log) = start_with_proxy_startup_log(config, &[target], &[]).await;
    json_output(&gateway.ocagw(&["scan"]).await);
    let proxy = json_output(&gateway.ocagw(&["device", "add", mac]).await);
    assert_eq!(proxy["mac"], mac);
    let startup = fs::read_to_string(log).unwrap();
    assert!(
        startup.contains("with 65535 pending command slots"),
        "{startup}"
    );
}

#[tokio::test]
async fn ocagwd_rejects_out_of_range_proxy_pending_command_capacities() {
    for capacity in [0, 65536] {
        let config = tempfile::tempdir().unwrap();
        fs::write(
            config.path().join("config.yaml"),
            format!("proxy_pending_command_capacity: {capacity}\n"),
        )
        .unwrap();
        let output = daemon_startup_failure(daemon_command(&config, &[])).await;
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            error.contains("proxy_pending_command_capacity must be between 1 and 65535"),
            "{error}"
        );
    }
}

async fn daemon_startup_failure(mut command: Command) -> Output {
    let mut daemon = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(daemon.stdout.take().unwrap()).lines();
    assert_eq!(
        timeout(PROCESS_TIMEOUT, stdout.next_line())
            .await
            .unwrap()
            .unwrap(),
        None,
        "ocagwd unexpectedly started"
    );
    let output = timeout(PROCESS_TIMEOUT, daemon.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    output
}

#[tokio::test]
async fn ocagwd_uses_scan_targets_from_its_config_directory() {
    let target = simulator([127, 0, 0, 2], "LINUS14", "02:36:84:51:12:34").await;
    let config = tempfile::tempdir().unwrap();
    fs::write(
        config.path().join("config.yaml"),
        format!("scan_targets: ['{target}']\n"),
    )
    .unwrap();
    let gateway = Gateway::start_in(config, &[]).await;

    let devices = json_output(&gateway.ocagw(&["scan"]).await);
    assert_eq!(
        devices,
        json!([{"model": "LINUS14", "mac": "02:36:84:51:12:34", "address": "127.0.0.2", "status": "controllable"}])
    );
}

#[tokio::test]
async fn scan_deduplicates_replies_by_native_device_mac() {
    let first = simulator([127, 0, 0, 1], "LINUS14", "02:36:84:51:12:34").await;
    let second = simulator([127, 0, 0, 2], "LINUS14", "023684511234").await;
    let gateway = Gateway::start(&[first, second]).await;

    let result = json_output(&gateway.ocagw(&["scan"]).await);
    let devices = result.as_array().unwrap();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0]["mac"], "02:36:84:51:12:34");
    let address = devices[0]["address"].as_str().unwrap();
    assert!(matches!(address, "127.0.0.1" | "127.0.0.2"));
}

#[tokio::test]
async fn ocagw_distinguishes_success_user_error_and_gateway_failure() {
    let target = simulator([127, 0, 0, 1], "LINUS14", "02:36:84:51:12:34").await;
    let mut gateway = Gateway::start(&[target]).await;
    assert_eq!(gateway.ocagw(&["scan"]).await.status.code(), Some(0));
    assert_eq!(
        gateway.ocagw(&["scan", "--invalid"]).await.status.code(),
        Some(2)
    );

    gateway.daemon.kill().await.unwrap();
    let output = gateway.ocagw(&["scan"]).await;
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(!output.stderr.is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn native_send_labels_the_bypass_in_help_and_terminal_output() {
    let target = simulator([127, 0, 0, 1], "LINUS14", "02:36:84:51:12:34").await;
    let gateway = Gateway::start(&[target]).await;
    assert!(gateway.ocagw(&["scan"]).await.status.success());

    let help = gateway
        .ocagw(&["native", "send", "023684511234", "--help"])
        .await;
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("bypassing cache and confirmation"));

    let command = ["native", "send", "023684511234", "*GET_GAIN=0"];
    let human = ocagw_on_terminal(&gateway, &command).await;
    assert_eq!(
        human.lines().collect::<Vec<_>>(),
        [
            "Native command bypasses cache and confirmation.",
            "*GAIN=1,0,0"
        ]
    );

    let mut json_command = command.to_vec();
    json_command.push("--json");
    let explicit: Value =
        serde_json::from_str(&ocagw_on_terminal(&gateway, &json_command).await).unwrap();
    assert_eq!(explicit, json_output(&gateway.ocagw(&command).await));
}

#[cfg(unix)]
#[tokio::test]
async fn ocagw_uses_human_output_on_a_terminal_unless_json_is_requested() {
    let target = simulator([127, 0, 0, 1], "LINUS14", "02:36:84:51:12:34").await;
    let gateway = Gateway::start(&[target]).await;

    let human = ocagw_on_terminal(&gateway, &["scan"]).await;
    assert_eq!(
        human.trim(),
        "LINUS14  02:36:84:51:12:34  127.0.0.1  can be set up"
    );

    let json = ocagw_on_terminal(&gateway, &["scan", "--json"]).await;
    let devices: Value = serde_json::from_str(&json).unwrap();
    assert_eq!(devices, json_output(&gateway.ocagw(&["scan"]).await));
}

#[cfg(unix)]
async fn ocagw_on_terminal(gateway: &Gateway, args: &[&str]) -> String {
    use std::io::Read;

    let terminal = nix::pty::openpty(None, None).unwrap();
    let child = gateway
        .ocagw_command(args)
        .stdout(Stdio::from(terminal.slave))
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let reader = tokio::task::spawn_blocking(move || {
        let mut text = Vec::new();
        if let Err(error) = fs::File::from(terminal.master).read_to_end(&mut text) {
            // Linux reports EIO once the last writer on the terminal closes.
            assert_eq!(error.raw_os_error(), Some(nix::errno::Errno::EIO as i32));
        }
        String::from_utf8(text).unwrap()
    });
    let output = timeout(PROCESS_TIMEOUT, child.wait_with_output())
        .await
        .expect("ocagw did not exit in time")
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    reader.await.unwrap()
}

#[cfg(target_os = "linux")]
mod sq {
    use super::controller::Controller;
    use super::*;
    use allenheath_sq::{
        AllenHeathSq, FirmwareGeneration, INITIAL_READ_SPACING,
        midi::MidiChannel,
        simulator::{NativeSimulator, SimulatorControls, WriteFault},
    };
    use gateway_core::{Adapter, AdapterSettings, ProfileObject, ProfileObjectKind, PropertyClass};
    use oca_device::{
        oca_codec::{
            Decode, Encode, Message, OcaBlockMember, OcaListRef, Ocp1Command, Ocp1Parameters,
            PduRef,
        },
        oca_types::{MethodId, ONo, OcaMuteState, OcaStatus},
    };
    use std::{path::Path, time::Instant};
    use tokio::io::AsyncWriteExt;

    const MAC: &str = "02:00:00:00:18:01";
    const PHASE_ONE_PROPERTIES: usize = 358;
    const PROPERTIES: usize = PHASE_ONE_PROPERTIES + 3655;
    const SQ15_PROPERTIES: usize = 352 + 3655;
    const SQ_PLUS_PROPERTIES: usize = PHASE_ONE_PROPERTIES + 3880;

    // Stable ONo assigned to Input 1/Mute by the SQ Device Profile.
    const INPUT_1_MUTE: ONo = ONo::new(4097);
    const INPUT_2_MUTE: ONo = ONo::new(4100);
    impl Controller<'_> {
        async fn set_mute(&mut self, state: OcaMuteState) -> OcaStatus {
            self.command(
                INPUT_1_MUTE,
                MethodId::new(4, 2),
                1,
                &state.encode_to_vec().unwrap(),
            )
            .await
            .0
        }
    }

    struct SqProcess {
        child: Child,
        output: tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
        endpoint: SocketAddr,
        listening_at: Instant,
    }

    impl SqProcess {
        async fn start(endpoint: &str, firmware: &str) -> Self {
            Self::with_initial_values(endpoint, firmware, &[]).await
        }

        async fn with_initial_values(endpoint: &str, firmware: &str, settings: &[&str]) -> Self {
            let bin = std::env::current_exe().unwrap();
            let bin = bin
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join("allenheath-sq-sim");
            let mut child = Command::new(bin)
                .args([
                    "--bind",
                    endpoint,
                    "--firmware",
                    firmware,
                    "--stdin-control",
                ])
                .args(
                    settings
                        .iter()
                        .flat_map(|setting| ["--initialize", *setting]),
                )
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
            let ready = timeout(PROCESS_TIMEOUT, output.next_line())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let listening_at = Instant::now();
            let endpoint = ready
                .strip_prefix("Native Simulator listening on ")
                .unwrap()
                .parse()
                .unwrap();
            Self {
                child,
                output,
                endpoint,
                listening_at,
            }
        }

        async fn command(&mut self, command: &str) -> String {
            let input = self.child.stdin.as_mut().unwrap();
            input.write_all(command.as_bytes()).await.unwrap();
            input.write_all(b"\n").await.unwrap();
            let reply = timeout(PROCESS_TIMEOUT, self.output.next_line())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            reply
                .strip_prefix("OK")
                .unwrap_or_else(|| panic!("{command}: {reply}"))
                .trim()
                .to_owned()
        }

        async fn gets(&mut self) -> usize {
            let counts = self.command("counts").await;
            counts
                .split_whitespace()
                .next()
                .unwrap()
                .strip_prefix("get=")
                .unwrap()
                .parse()
                .unwrap()
        }

        async fn connections(&mut self) -> usize {
            self.command("connections")
                .await
                .strip_prefix("connections=")
                .unwrap()
                .parse()
                .unwrap()
        }
    }

    #[tokio::test]
    async fn sq_killed_simulator_serves_last_value_and_rejects_writes_offline() {
        let mut simulator = SqProcess::start("127.0.0.1:0", "1.6").await;
        let config = live_read_config();
        neighbour_table(config.path());
        let gateway = start(config).await;
        let proxy = json_output(&gateway.ocagw(&add(&simulator.endpoint.to_string())).await);
        let mut frames = [0; 4096];
        let mut controller =
            Controller::connect(proxy["port"].as_u64().unwrap() as u16, &mut frames).await;
        wait_until(async || simulator.gets().await >= 20).await;
        let set = gateway.ocagw(&["set", MAC, "Input 1/Mute", "true"]).await;
        assert_eq!(json_output(&set)["value"], true);
        let killed = Instant::now();
        simulator.child.kill().await.unwrap();
        wait_until(async || listed(&gateway).await["reachable"] == false).await;
        assert!(killed.elapsed() <= Duration::from_secs(10));

        let address = gateway.connect_address();
        tokio::task::spawn_blocking(move || {
            let client = ureq::Agent::config_builder()
                .proxy(None)
                .timeout_global(Some(PROCESS_TIMEOUT))
                .http_status_as_error(false)
                .build()
                .new_agent();
            let mut write = client
                .put(format!(
                    "http://{address}/proxies/{MAC}/values/Input%201%2FMute"
                ))
                .send_json(json!({ "value": false }))
                .unwrap();
            assert_eq!(write.status().as_u16(), 502);
            let error: Value = write.body_mut().read_json().unwrap();
            assert!(
                error["error"]
                    .as_str()
                    .unwrap()
                    .contains("could not confirm a write")
            );
        })
        .await
        .unwrap();
        assert_eq!(
            controller.set_mute(OcaMuteState::Unmuted).await,
            OcaStatus::DeviceError
        );
        let (status, value) = controller
            .command(INPUT_1_MUTE, MethodId::new(4, 1), 0, &[])
            .await;
        assert_eq!(status, OcaStatus::Ok);
        assert_eq!(
            OcaMuteState::decode_exact(&value).unwrap(),
            OcaMuteState::Muted
        );
        let get = gateway.ocagw(&["get", MAC, "Input 1/Mute"]).await;
        assert_eq!(json_output(&get)["value"], true);
        let unknown = gateway.ocagw(&["get", MAC, "Mute Group 8/Mute"]).await;
        assert_eq!(unknown.status.code(), Some(1));
    }

    #[tokio::test]
    async fn sq_root_enumerates_the_full_send_tree_at_default_capacity() {
        for (generation, profile, firmware, expected_members) in [
            (FirmwareGeneration::Sq15, "SQ", None, 5949),
            (FirmwareGeneration::Sq16, "SQ", Some("1.6"), 5958),
            (FirmwareGeneration::SqPlus, "SQ+", None, 6258),
        ] {
            let (endpoint, _) = simulator_with_firmware(1, generation).await;
            let config = TempDir::new().unwrap();
            neighbour_table(config.path());
            let gateway = start(config).await;
            let endpoint = endpoint.to_string();
            let mut args = add_profile(&endpoint, profile).to_vec();
            if let Some(firmware) = firmware {
                assert_eq!(firmware, "1.6");
                args.extend(["--setting", "firmware=1.6"]);
            }
            let proxy = json_output(&gateway.ocagw(&args).await);
            let mut frames = vec![0; expected_members * 32];
            let mut controller =
                Controller::connect(proxy["port"].as_u64().unwrap() as u16, &mut frames).await;
            let handle = controller.next_handle();
            controller
                .send(&Ocp1Command::new(
                    true,
                    handle,
                    ONo::new(100),
                    MethodId::new(3, 6),
                    Ocp1Parameters::EMPTY,
                ))
                .await;
            let (status, members, bytes) = controller
                .read(|message| match message {
                    Message::Response(response) if response.handle == handle => {
                        let bytes = PduRef::single(&response).encoded_len();
                        let count = if response.status == OcaStatus::Ok {
                            OcaListRef::<OcaBlockMember>::decode_exact(response.parameters.data())
                                .unwrap()
                                .len()
                        } else {
                            0
                        };
                        Some((response.status, count, bytes))
                    }
                    _ => None,
                })
                .await;
            eprintln!(
                "{generation:?}: recursive root members={members}, wire bytes={bytes}, status={status:?}"
            );
            assert_eq!(status, OcaStatus::Ok);
            assert_eq!(members, expected_members);
        }
    }

    #[tokio::test]
    async fn sq_plus_add_skips_occupied_ports_without_rebuilding_the_tree() {
        use std::net::TcpListener;

        // Keep the entire test range occupied. The successful add uses port
        // zero so the OS hands the Gateway a listener without a free-port gap.
        let (first, last, _occupied) = (24000..26000)
            .step_by(32)
            .find_map(|first| {
                let last = first + 17;
                let listeners = (first..=last)
                    .map(|port| TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)))
                    .collect::<std::io::Result<Vec<_>>>()
                    .ok()?;
                Some((first, last, listeners))
            })
            .expect("an isolated port range for the test");
        let (endpoint, _) = simulator_with_firmware(1, FirmwareGeneration::SqPlus).await;
        let endpoint = endpoint.to_string();
        let add = add_profile(&endpoint, "SQ+");

        let config = proxy_test_config(first, last);
        neighbour_table(config.path());
        let arp = config.path().join("arp");
        let (gateway, log) = start_with_proxy_startup_log(
            config,
            &[],
            &["--neighbour-table", arp.to_str().unwrap()],
        )
        .await;
        let failed = gateway.ocagw(&add).await;
        assert_eq!(failed.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&failed.stderr).contains("no Proxy Device port available"));
        let startup = fs::read_to_string(log).unwrap();
        assert!(!startup.contains("Building Proxy Device"), "{startup}");

        let config = live_read_config();
        neighbour_table(config.path());
        let arp = config.path().join("arp");
        let (gateway, log) = start_with_proxy_startup_log(
            config,
            &[],
            &["--neighbour-table", arp.to_str().unwrap()],
        )
        .await;
        let proxy = json_output(&gateway.ocagw(&add).await);
        assert!(proxy["port"].as_u64().unwrap() > 0);
        let startup = fs::read_to_string(log).unwrap();
        assert_eq!(
            startup.matches("Building Proxy Device").count(),
            1,
            "{startup}"
        );
    }

    #[tokio::test]
    async fn sq_controller_reuses_a_pushed_sample_after_the_polling_freshness_window() {
        let (endpoint, controls) = simulator(1).await;
        let config = TempDir::new().unwrap();
        neighbour_table(config.path());
        let gateway = start(config).await;
        let proxy = json_output(&gateway.ocagw(&add(&endpoint.to_string())).await);
        let mut frames = [0; 4096];
        let mut controller =
            Controller::connect(proxy["port"].as_u64().unwrap() as u16, &mut frames).await;
        // Finish the resync so it cannot reread this address during the test,
        // even if the Device Profile changes the order of its reads.
        wait_for_paced_reads(PROPERTIES, async || controls.get_count() >= PROPERTIES).await;
        let (status, initial) = controller
            .command(INPUT_1_MUTE, MethodId::new(4, 1), 0, &[])
            .await;
        assert_eq!(status, OcaStatus::Ok);
        assert_eq!(
            OcaMuteState::decode_exact(&initial).unwrap(),
            OcaMuteState::Unmuted
        );
        controller.subscribe_property_changes(INPUT_1_MUTE).await;
        controls.set_mute(1, true).unwrap();
        assert_eq!(
            controller.mute_changes(1).await,
            [(INPUT_1_MUTE, OcaMuteState::Muted)]
        );

        // Pin ADR-0006's missed-push limit. Native passthrough changes the
        // value silently, so the session cache keeps the last push after 100 ms.
        let clear_mute = gateway
            .ocagw(&["native", "send", MAC, "B06300B06200B00600B02600"])
            .await;
        assert_eq!(json_output(&clear_mute)["reply"], "");
        assert!(!controls.mute(1).unwrap());
        tokio::time::sleep(Duration::from_millis(150)).await;
        let (status, value) = controller
            .command(INPUT_1_MUTE, MethodId::new(4, 1), 0, &[])
            .await;
        assert_eq!(status, OcaStatus::Ok);
        assert_eq!(
            OcaMuteState::decode_exact(&value).unwrap(),
            OcaMuteState::Muted
        );
    }

    #[tokio::test]
    async fn sq_resync_skips_unanswered_firmware_addresses_without_reconnecting() {
        let mut simulator = SqProcess::start("127.0.0.1:0", "1.5").await;
        let config = live_read_config();
        neighbour_table(config.path());
        let gateway = start(config).await;
        json_output(&gateway.ocagw(&add(&simulator.endpoint.to_string())).await);
        // All profile reads plus a fencing probe for each of the six
        // unsupported addresses. The first idle probe cannot hide an early abort.
        wait_for_paced_reads(PROPERTIES, async || {
            simulator.gets().await >= PROPERTIES + 6
        })
        .await;
        assert_single_sq_connection_for_15_seconds(&gateway, &mut simulator).await;
    }

    async fn assert_single_sq_connection_for_15_seconds(
        gateway: &Gateway,
        simulator: &mut SqProcess,
    ) {
        let initial_gets = simulator.gets().await;
        let until = Instant::now() + Duration::from_secs(15);
        loop {
            assert_eq!(listed(gateway).await["reachable"], true);
            assert_eq!(simulator.command("connections").await, "connections=1");
            if Instant::now() >= until {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        // About three idle probes are expected. A second full read takes
        // hundreds of gets, or any restart raises the cumulative connection count.
        assert!(simulator.gets().await <= initial_gets + 5);
    }

    #[tokio::test]
    async fn sq_silent_socket_is_detected_with_default_liveness() {
        let mut simulator = SqProcess::start("127.0.0.1:0", "1.6").await;
        let config = live_read_config();
        neighbour_table(config.path());
        let gateway = start(config).await;
        json_output(&gateway.ocagw(&add(&simulator.endpoint.to_string())).await);
        wait_for_paced_reads(PROPERTIES, async || simulator.gets().await >= PROPERTIES).await;
        assert_eq!(listed(&gateway).await["reachable"], true);

        let silenced = Instant::now();
        simulator.command("silent on").await;
        wait_until_with_deadline(Duration::from_secs(12), async || {
            listed(&gateway).await["reachable"] == false
        })
        .await;
        assert!(silenced.elapsed() <= Duration::from_secs(10));
        simulator.command("silent off").await;
        wait_until(async || listed(&gateway).await["reachable"] == true).await;
        assert_eq!(simulator.command("peak-connections").await, "connections=1");
    }

    #[tokio::test]
    async fn sq_unsupported_native_get_times_out_without_reconnecting() {
        let mut simulator = SqProcess::start("127.0.0.1:0", "1.5").await;
        let config = live_read_config();
        neighbour_table(config.path());
        let gateway = start(config).await;
        json_output(
            &gateway
                .ocagw(&add_default(&simulator.endpoint.to_string()))
                .await,
        );
        wait_for_paced_reads(SQ15_PROPERTIES, async || {
            simulator.gets().await >= SQ15_PROPERTIES
        })
        .await;
        // SQ 1.6 Matrix 4 Mute is absent on 1.5.
        let result = gateway
            .ocagw(&["native", "send", MAC, "B06300B06258B0607F"])
            .await;
        assert_eq!(result.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&result.stderr).contains("timed out"));
        assert_single_sq_connection_for_15_seconds(&gateway, &mut simulator).await;
    }

    #[tokio::test]
    async fn sq_restart_resync_publishes_changes_to_existing_controller() {
        let mut original = SqProcess::start("127.0.0.1:0", "1.6").await;
        let endpoint = original.endpoint.to_string();
        let config = live_read_config();
        neighbour_table(config.path());
        let gateway = start(config).await;
        let proxy = json_output(&gateway.ocagw(&add(&endpoint)).await);
        wait_for_paced_reads(PROPERTIES, async || original.gets().await >= PROPERTIES).await;
        let mut frames = [0; 4096];
        let mut controller =
            Controller::connect(proxy["port"].as_u64().unwrap() as u16, &mut frames).await;
        controller.subscribe_property_changes(INPUT_1_MUTE).await;
        controller.subscribe_property_changes(INPUT_2_MUTE).await;

        original.child.kill().await.unwrap();
        wait_until(async || listed(&gateway).await["reachable"] == false).await;
        let late_property = "Mute Group 8/Mute";
        let offline = gateway.ocagw(&["get", MAC, late_property]).await;
        assert_eq!(json_output(&offline)["value"], false);
        let mut simulator = SqProcess::with_initial_values(
            &endpoint,
            "1.6",
            &["mute 1 1", "mute 2 1", "set Mute Group 8/Mute 1"],
        )
        .await;
        wait_until(async || listed(&gateway).await["reachable"] == true).await;
        let elapsed = simulator.listening_at.elapsed();
        assert!(
            elapsed <= Duration::from_secs(4),
            "{elapsed:?} from simulator readiness"
        );
        assert_eq!(
            controller.mute_changes(2).await,
            [
                (INPUT_1_MUTE, OcaMuteState::Muted),
                (INPUT_2_MUTE, OcaMuteState::Muted)
            ]
        );
        let during_resync = gateway.ocagw(&["get", MAC, late_property]).await;
        assert_eq!(json_output(&during_resync)["value"], true);
        assert!(simulator.gets().await < PROPERTIES);
        assert_eq!(simulator.command("connections").await, "connections=1");
    }

    #[tokio::test]
    async fn sq_confirmed_controller_write_has_priority_during_paced_full_read() {
        let mut simulator = SqProcess::start("127.0.0.1:0", "1.6").await;
        let config = live_read_config();
        neighbour_table(config.path());
        let gateway = start(config).await;
        let reading = Instant::now();
        let proxy = json_output(&gateway.ocagw(&add(&simulator.endpoint.to_string())).await);
        wait_until(async || simulator.gets().await >= 20).await;
        let mut frames = [0; 4096];
        let mut controller =
            Controller::connect(proxy["port"].as_u64().unwrap() as u16, &mut frames).await;
        assert!(simulator.gets().await < PROPERTIES);
        let writing = Instant::now();
        assert_eq!(
            controller.set_mute(OcaMuteState::Muted).await,
            OcaStatus::Ok
        );
        assert!(writing.elapsed() <= Duration::from_secs(1));
        assert!(simulator.gets().await < PROPERTIES);
        wait_for_paced_reads(PROPERTIES, async || simulator.gets().await > PROPERTIES).await;
        assert!(reading.elapsed() >= INITIAL_READ_SPACING * (PROPERTIES as u32 - 1));
        assert_eq!(simulator.command("connections").await, "connections=1");
    }

    #[tokio::test]
    async fn sq_follows_mac_to_new_endpoint_and_remembers_it_across_daemon_restart() {
        let mut original = SqProcess::start("127.0.0.1:0", "1.6").await;
        let config = live_read_config();
        neighbour_table(config.path());
        let mut gateway = start(config).await;
        let added = json_output(&gateway.ocagw(&add(&original.endpoint.to_string())).await);
        wait_until(async || listed(&gateway).await["reachable"] == true).await;
        let endpoint = SocketAddr::from(([127, 0, 0, 2], original.endpoint.port())).to_string();

        assert_eq!(original.command("connections").await, "connections=1");
        original.child.kill().await.unwrap();
        wait_until(async || listed(&gateway).await["reachable"] == false).await;
        let mut moved = SqProcess::with_initial_values(&endpoint, "1.6", &["mute 1 1"]).await;
        neighbour_table_at(gateway.config.path(), "127.0.0.2");
        wait_until(async || listed(&gateway).await["reachable"] == true).await;
        let tree = json_output(&gateway.ocagw(&["device", "show", MAC]).await);
        assert_eq!(tree["endpoint"], endpoint);
        assert_eq!(tree["port"], added["port"]);
        assert_eq!(moved.command("connections").await, "connections=1");

        gateway.daemon.kill().await.unwrap();
        fs::remove_file(gateway.config.path().join("arp")).unwrap();
        let gateway = start(gateway.config).await;
        wait_until(async || listed(&gateway).await["reachable"] == true).await;
        let tree = json_output(&gateway.ocagw(&["device", "show", MAC]).await);
        assert_eq!(tree["endpoint"], endpoint);
        assert_eq!(tree["port"], added["port"]);
        assert_eq!(moved.command("connections").await, "connections=2");
        assert_eq!(moved.command("peak-connections").await, "connections=1");
    }

    #[tokio::test]
    async fn sq_rejects_reconnect_when_neighbour_entry_has_another_mac() {
        let mut original = SqProcess::start("127.0.0.1:0", "1.6").await;
        let endpoint = original.endpoint.to_string();
        let config = live_read_config();
        neighbour_table(config.path());
        let gateway = start(config).await;
        json_output(&gateway.ocagw(&add(&endpoint)).await);
        wait_until(async || original.gets().await >= 20).await;
        let config_path = gateway.config.path().join("config.yaml");
        let saved = fs::read(&config_path).unwrap();

        original.child.kill().await.unwrap();
        wait_until(async || listed(&gateway).await["reachable"] == false).await;
        fs::write(
            gateway.config.path().join("arp"),
            "127.0.0.1 0x1 0x2 02:00:00:00:18:02 * lo\n",
        )
        .unwrap();
        let mut wrong = SqProcess::with_initial_values(&endpoint, "1.6", &["mute 1 1"]).await;
        let mut initial_attempts = 0;
        wait_until(async || {
            initial_attempts = wrong.connections().await;
            initial_attempts > 0
        })
        .await;
        let until = Instant::now() + Duration::from_secs(3);
        loop {
            assert_eq!(listed(&gateway).await["reachable"], false);
            if Instant::now() >= until {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        // Connection refusals before the simulator listened may already have
        // advanced the backoff. Count only attempts in the observation window.
        let attempts = wrong.connections().await - initial_attempts;
        assert!(
            attempts <= 6,
            "saw {attempts} additional reconnect attempts"
        );
        assert_eq!(wrong.gets().await, 0);
        let cached = gateway.ocagw(&["get", MAC, "Input 1/Mute"]).await;
        assert_eq!(json_output(&cached)["value"], false);
        let write = gateway.ocagw(&["set", MAC, "Input 1/Mute", "true"]).await;
        assert_eq!(write.status.code(), Some(1));
        assert!(
            fs::read(config_path).unwrap() == saved,
            "saved Endpoint changed"
        );
    }

    #[tokio::test]
    async fn sq_native_command_returns_last_distinct_get_and_rejects_repeated_address() {
        let mut simulator =
            SqProcess::with_initial_values("127.0.0.1:0", "1.6", &["mute 2 1"]).await;
        let config = live_read_config();
        neighbour_table(config.path());
        let gateway = start(config).await;
        json_output(&gateway.ocagw(&add(&simulator.endpoint.to_string())).await);
        wait_for_paced_reads(PROPERTIES, async || simulator.gets().await >= PROPERTIES).await;

        // The second get uses MIDI running status.
        let get_both = "B0 63 00 62 00 60 7F 63 00 62 01 60 7F";
        let result = gateway.ocagw(&["native", "send", MAC, get_both]).await;
        assert_eq!(
            json_output(&result)["reply"],
            "B0 63 00 B0 62 01 B0 06 00 B0 26 01"
        );

        let before = simulator.gets().await;
        let get_same = "B0 63 00 62 01 60 7F 63 00 62 01 60 7F";
        let result = gateway.ocagw(&["native", "send", MAC, get_same]).await;
        assert_eq!(result.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&result.stderr).contains("repeated"));
        assert_eq!(simulator.gets().await, before);
    }

    #[tokio::test]
    async fn sq_native_command_must_leave_a_probe_address_free() {
        for firmware in ["1.6", "2"] {
            let mut simulator = SqProcess::start("127.0.0.1:0", firmware).await;
            let config = live_read_config();
            neighbour_table(config.path());
            let gateway = start(config).await;
            let endpoint = simulator.endpoint.to_string();
            let args = if firmware == "1.6" {
                add(&endpoint)
            } else {
                add_profile(&endpoint, "SQ+").to_vec()
            };
            json_output(&gateway.ocagw(&args).await);
            let properties = if firmware == "1.6" {
                PROPERTIES
            } else {
                SQ_PLUS_PROPERTIES
            };
            wait_for_paced_reads(properties, async || simulator.gets().await >= properties).await;

            // Input 1–3 Mute leave Input 4 Mute available for a probe.
            let three_gets = "B0 63 00 62 00 60 7F 63 00 62 01 60 7F 63 00 62 02 60 7F";
            let result = gateway.ocagw(&["native", "send", MAC, three_gets]).await;
            assert_eq!(
                json_output(&result)["reply"],
                "B0 63 00 B0 62 02 B0 06 00 B0 26 00"
            );

            let before = simulator.command("counts").await;
            let four_gets = format!("{three_gets} 63 00 62 03 60 7F");
            let result = gateway.ocagw(&["native", "send", MAC, &four_gets]).await;
            assert_eq!(result.status.code(), Some(2));
            assert!(String::from_utf8_lossy(&result.stderr).contains("probe key free"));
            assert_eq!(simulator.command("counts").await, before);
            assert_eq!(simulator.command("connections").await, "connections=1");
            assert_eq!(listed(&gateway).await["reachable"], true);
        }
    }

    async fn simulator(channel: u8) -> (SocketAddr, SimulatorControls) {
        simulator_with_firmware(channel, FirmwareGeneration::Sq16).await
    }

    async fn simulator_with_firmware(
        channel: u8,
        firmware: FirmwareGeneration,
    ) -> (SocketAddr, SimulatorControls) {
        let simulator = NativeSimulator::bind(
            "127.0.0.1:0".parse().unwrap(),
            firmware,
            MidiChannel::new(channel).unwrap(),
        )
        .await
        .unwrap();
        let address = simulator.local_addr().unwrap();
        let controls = simulator.controls();
        tokio::spawn(simulator.run());
        (address, controls)
    }

    async fn start(config: TempDir) -> Gateway {
        let table = config.path().join("arp");
        Gateway::start_with_args(config, &[], &["--neighbour-table", table.to_str().unwrap()]).await
    }

    fn neighbour_table(config: &Path) {
        neighbour_table_at(config, "127.0.0.1");
    }

    fn neighbour_table_at(config: &Path, ip: &str) {
        fs::write(config.join("arp"), format!(
            "IP address       HW type     Flags       HW address            Mask     Device\n{ip}  0x1  0x2  {MAC}  *  lo\n"
        )).unwrap();
    }

    fn add(endpoint: &str) -> Vec<&str> {
        [&add_default(endpoint)[..], &["--setting", "firmware=1.6"]].concat()
    }

    fn add_default(endpoint: &str) -> [&str; 8] {
        add_profile(endpoint, "SQ")
    }

    fn add_profile<'a>(endpoint: &'a str, profile: &'a str) -> [&'a str; 8] {
        [
            "device",
            "add",
            "--adapter",
            "allenheath-sq",
            "--endpoint",
            endpoint,
            "--profile",
            profile,
        ]
    }

    async fn wait_until(condition: impl AsyncFnMut() -> bool) {
        wait_until_with_deadline(PROCESS_TIMEOUT, condition).await;
    }

    async fn wait_for_paced_reads(properties: usize, condition: impl AsyncFnMut() -> bool) {
        let paced = INITIAL_READ_SPACING * u32::try_from(properties).unwrap();
        wait_until_with_deadline(paced * 2 + PROCESS_TIMEOUT, condition).await;
    }

    async fn wait_until_with_deadline(wait: Duration, mut condition: impl AsyncFnMut() -> bool) {
        timeout(wait, async {
            while !condition().await {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("SQ condition did not become true");
    }

    async fn listed(gateway: &Gateway) -> Value {
        json_output(&gateway.ocagw(&["device", "list"]).await)[0].clone()
    }

    #[tokio::test]
    async fn sq_setup_requires_a_profile_and_rejects_firmware_for_sq_plus() {
        let config = live_read_config();
        let gateway = start(config).await;
        let args = [
            "device",
            "add",
            "--adapter",
            "allenheath-sq",
            "--endpoint",
            "127.0.0.1",
        ];
        let missing = gateway.ocagw(&args).await;
        assert_eq!(missing.status.code(), Some(2));
        assert!(
            String::from_utf8_lossy(&missing.stderr)
                .contains("requires an explicit Device Profile. Available ids: SQ, SQ+")
        );
        let invalid = gateway
            .ocagw(
                &[
                    &args[..],
                    &["--profile", "SQ+", "--setting", "firmware=1.6"],
                ]
                .concat(),
            )
            .await;
        assert_eq!(invalid.status.code(), Some(2));
        assert!(
            String::from_utf8_lossy(&invalid.stderr)
                .contains("firmware applies only to profile SQ")
        );
        let address = gateway.connect_address();
        tokio::task::spawn_blocking(move || {
            let client = ureq::Agent::config_builder()
                .proxy(None)
                .timeout_global(Some(PROCESS_TIMEOUT))
                .http_status_as_error(false)
                .build()
                .new_agent();
            let mut response = client
                .post(format!("http://{address}/proxies"))
                .send_json(json!({
                    "adapter": "allenheath-sq", "endpoint": "127.0.0.1", "profile": "SQ+",
                    "settings": { "firmware": "2" },
                }))
                .unwrap();
            assert_eq!(response.status().as_u16(), 422);
            let error: Value = response.body_mut().read_json().unwrap();
            assert!(
                error["error"]
                    .as_str()
                    .unwrap()
                    .contains("firmware applies only to profile SQ")
            );
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn sq_plus_restore_rejects_a_saved_firmware_setting() {
        let config = live_read_config();
        fs::write(
            config.path().join("config.yaml"),
            format!(
                "proxies:\n  {MAC}:\n    adapter: allenheath-sq\n    model: SQ+\n    device_profile: SQ+\n    settings: {{firmware: '1.6'}}\n    last_known_endpoint: '127.0.0.1:51325'\n    name: FOH\n    port: 52901\n"
            ),
        )
        .unwrap();
        let output = daemon_startup_failure(daemon_command(&config, &[])).await;
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            error.contains("firmware applies only to profile SQ"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn sq_profiles_send_lr_fader_writes_to_different_nrpns() {
        for (generation, profile, address, has_group_send) in [
            (FirmwareGeneration::Sq15, "SQ", "2780", false), // 4F 00
            (FirmwareGeneration::SqPlus, "SQ+", "27D0", true), // 4F 50
        ] {
            let (endpoint, controls) = simulator_with_firmware(1, generation).await;
            let config = live_read_config();
            neighbour_table(config.path());
            let gateway = start(config).await;
            let endpoint = endpoint.to_string();
            let human = ocagw_on_terminal(&gateway, &add_profile(&endpoint, profile)).await;
            assert!(human.contains("Warning: "), "{human}");
            assert_profile_warning(&human, profile);
            assert_eq!(controls.raw(address).unwrap(), 15196);
            if !has_group_send {
                assert!(controls.raw("27D0").is_err());
            }
            let written = gateway.ocagw(&["set", MAC, "LR/Fader", "-89"]).await;
            assert_eq!(json_output(&written)["value"], -89.0);
            assert_eq!(controls.raw(address).unwrap(), 4630);
            if has_group_send {
                assert_eq!(controls.raw("2780").unwrap(), 15196, "Group 3 to Matrix 3");
            }
        }
    }

    #[tokio::test]
    async fn sq_plus_sync_resync_and_idle_probe_use_supported_addresses() {
        let (endpoint, controls) = simulator_with_firmware(2, FirmwareGeneration::SqPlus).await;
        let config = live_read_config();
        neighbour_table(config.path());
        let mut gateway = start(config).await;
        let endpoint = endpoint.to_string();
        let args = [
            &add_profile(&endpoint, "SQ+")[..],
            &["--setting", "midi_channel=2", "--json"],
        ]
        .concat();
        let added = json_output(&gateway.ocagw(&args).await);
        assert_eq!(added["device_profile"], "SQ+");
        assert_eq!(added["settings"], json!({ "midi_channel": 2 }));
        assert_profile_warning(added["profile_warning"].as_str().unwrap(), "SQ+");
        let port = added["port"].as_u64().unwrap() as u16;
        let mut storage = [0; 4096];
        let _controller = Controller::connect(port, &mut storage).await;

        wait_for_paced_reads(SQ_PLUS_PROPERTIES, async || {
            controls.get_count() >= SQ_PLUS_PROPERTIES
        })
        .await;
        assert_eq!(controls.unsupported_get_count(), 0, "initial sync");
        let initial_gets = controls.get_count();
        controls.disconnect_clients(&[]);
        wait_until(async || controls.connection_count() == 2).await;
        wait_for_paced_reads(SQ_PLUS_PROPERTIES, async || {
            controls.get_count() >= initial_gets + SQ_PLUS_PROPERTIES
        })
        .await;
        assert_eq!(controls.unsupported_get_count(), 0, "resync");

        // The SQ Adapter has no poll set, so the extra get after the full
        // resync is the idle probe even with a Controller connected.
        wait_until(async || controls.get_count() > initial_gets + SQ_PLUS_PROPERTIES).await;
        assert_eq!(controls.connection_count(), 2);
        assert_eq!(controls.unsupported_get_count(), 0, "idle probe");
        let before = listed(&gateway).await;
        assert_eq!(before["reachable"], true);
        assert_eq!(before["device_profile"], "SQ+");
        assert_eq!(before["settings"], added["settings"]);
        assert_eq!(before["profile_warning"], added["profile_warning"]);
        let human = ocagw_on_terminal(&gateway, &["device", "list"]).await;
        assert!(
            human.contains("  SQ+  reachable  midi_channel=2"),
            "{human}"
        );
        assert_profile_warning(&human, "SQ+");

        // The original SQ LR Fader address now reads Group 3 to Matrix 3.
        controls.set("Group 3/Sends/Matrix 3/Level", 4630).unwrap();
        let old_lr = gateway
            .ocagw(&["native", "send", MAC, "B1 63 4F B1 62 00 B1 60 7F"])
            .await;
        assert_eq!(
            json_output(&old_lr)["reply"],
            "B1 63 4F B1 62 00 B1 06 24 B1 26 16"
        );
        assert_eq!(controls.unsupported_get_count(), 0);

        gateway.daemon.kill().await.unwrap();
        fs::remove_file(gateway.config.path().join("arp")).unwrap();
        let restored = start(gateway.config).await;
        wait_until(async || listed(&restored).await["reachable"] == true).await;
        assert_eq!(listed(&restored).await, before);
    }

    #[tokio::test]
    async fn sq_defaults_to_the_shared_firmware_tree_and_loads_it_after_restart() {
        let (endpoint, controls) = simulator_with_firmware(1, FirmwareGeneration::Sq15).await;
        for address in ["0058", "0059", "005A", "2794", "2795", "2796"] {
            assert!(controls.raw(address).is_err(), "{address}");
            assert!(controls.set(address, 0).is_err(), "{address}");
        }
        let config = live_read_config();
        neighbour_table(config.path());
        let mut gateway = start(config).await;
        let proxy = json_output(&gateway.ocagw(&add_default(&endpoint.to_string())).await);
        assert_firmware(&proxy, "1.5", true);
        let list = ocagw_on_terminal(&gateway, &["device", "list"]).await;
        assert!(
            list.contains("firmware=1.5") && list.contains("firmware not set"),
            "{list}"
        );
        let show = ocagw_on_terminal(&gateway, &["device", "show", MAC]).await;
        assert!(show.contains("Setting firmware = 1.5") && show.contains("firmware not set"));
        let tree = json_output(&gateway.ocagw(&["device", "show", MAC]).await);
        assert_firmware(&tree, "1.5", true);
        let common = sq_tree_numbers(&tree);
        assert_eq!(
            common
                .values()
                .filter(|(class, _)| class == "OcaBlock")
                .count(),
            1943
        );
        assert_eq!(
            tree["objects"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|o| !o["value"].is_null())
                .count(),
            SQ15_PROPERTIES
        );
        assert!(!common.contains_key("Matrix 4"));

        gateway.daemon.kill().await.unwrap();
        fs::remove_file(gateway.config.path().join("arp")).unwrap();
        let restored = start(gateway.config).await;
        wait_until(async || listed(&restored).await["reachable"] == true).await;
        let restored_tree = json_output(&restored.ocagw(&["device", "show", MAC]).await);
        assert_firmware(&restored_tree, "1.5", true);
        assert_eq!(sq_tree_numbers(&restored_tree), common);
    }

    #[tokio::test]
    async fn sq_keeps_common_object_numbers_across_firmware_choices() {
        let mut trees = Vec::new();
        for (generation, profile, firmware, properties) in [
            (FirmwareGeneration::Sq15, "SQ", Some("1.5"), SQ15_PROPERTIES),
            (FirmwareGeneration::Sq16, "SQ", Some("1.6"), PROPERTIES),
            (FirmwareGeneration::SqPlus, "SQ+", None, SQ_PLUS_PROPERTIES),
        ] {
            let (endpoint, _) = simulator_with_firmware(1, generation).await;
            let config = live_read_config();
            neighbour_table(config.path());
            let gateway = start(config).await;
            let address = gateway.connect_address();
            let added = tokio::task::spawn_blocking(move || {
                let client = ureq::Agent::config_builder()
                    .proxy(None)
                    .timeout_global(Some(PROCESS_TIMEOUT))
                    .http_status_as_error(false)
                    .build()
                    .new_agent();
                let url = format!("http://{address}/proxies");
                let mut request = json!({
                    "adapter": "allenheath-sq",
                    "endpoint": endpoint.to_string(),
                    "profile": profile,
                    "settings": { "firmware": "2" },
                });
                let invalid = client.post(&url).send_json(&request).unwrap();
                assert_eq!(invalid.status().as_u16(), 422);
                request["settings"] =
                    firmware.map_or_else(|| json!({}), |version| json!({"firmware": version}));
                let mut added = client.post(&url).send_json(request).unwrap();
                assert_eq!(added.status().as_u16(), 201);
                added.body_mut().read_json::<Value>().unwrap()
            })
            .await
            .unwrap();
            let tree = json_output(&gateway.ocagw(&["device", "show", MAC]).await);
            let human = ocagw_on_terminal(&gateway, &["device", "show", MAC]).await;
            let profile_line = format!("Device Profile: {profile}");
            assert!(human.lines().any(|line| line == profile_line));
            if let Some(firmware) = firmware {
                assert!(human.contains(&format!("Setting firmware = {firmware}")));
            } else {
                assert!(!human.contains("Setting firmware"));
            }
            for result in [&added, &tree] {
                assert_eq!(result["device_profile"], profile);
                if let Some(firmware) = firmware {
                    assert_firmware(result, firmware, false);
                } else {
                    assert_eq!(result["settings"], json!({ "midi_channel": 1 }));
                    assert_profile_warning(result["profile_warning"].as_str().unwrap(), profile);
                }
            }
            assert!(!human.contains("firmware not set"));
            let objects = tree["objects"].as_array().unwrap();
            assert_eq!(
                objects.iter().filter(|o| !o["value"].is_null()).count(),
                properties
            );
            let onos: std::collections::BTreeSet<_> = objects
                .iter()
                .map(|object| object["ono"].as_u64().unwrap())
                .collect();
            assert_eq!(onos.len(), objects.len(), "{generation:?}");

            let numbers = sq_tree_numbers(&tree);
            for (path, ono) in [
                ("Input 1/Sends", 9000),
                ("Input 1/Sends/Aux 1/Level", 9002),
                ("Aux 12/Sends/Matrix 3/Assign", 20084),
            ] {
                assert_eq!(numbers[path].1, ono, "{generation:?} {path}");
            }
            if matches!(generation, FirmwareGeneration::SqPlus) {
                assert_eq!(numbers["Aux 12/Sends/Matrix 6/Assign"].1, 20096);
            }
            trees.push(numbers);
        }
        let [old, mut new, mut plus] = <[_; 3]>::try_from(trees).unwrap();
        let sources = std::iter::once("LR".to_owned())
            .chain((1..=12).map(|index| format!("Aux {index}")))
            .chain((1..=12).map(|index| format!("Group {index}")));
        for source in sources {
            for matrix in 4..=6 {
                for suffix in ["", "/Level", "/Balance", "/Assign"] {
                    let path = format!("{source}/Sends/Matrix {matrix}{suffix}");
                    assert!(plus.remove(&path).is_some(), "{path}");
                    assert!(!new.contains_key(&path), "{path}");
                }
            }
        }
        assert_eq!(new, plus);
        for matrix in 4..=6 {
            for suffix in ["", "/Mute", "/Fader"] {
                let path = format!("Matrix {matrix}{suffix}");
                assert!(new.remove(&path).is_some(), "{path}");
                assert!(!old.contains_key(&path), "{path}");
            }
            assert!(!new.contains_key(&format!("Matrix {matrix}/Balance")));
        }
        assert_eq!(old, new);
    }

    fn assert_firmware(object: &Value, firmware: &str, assumed: bool) {
        assert_eq!(object["settings"]["firmware"], firmware);
        let warning = object["profile_warning"].as_str().unwrap();
        assert_eq!(warning.contains("firmware not set"), assumed, "{warning}");
        assert_profile_warning(warning, "SQ");
    }

    fn assert_profile_warning(warning: &str, profile: &str) {
        assert!(
            warning.contains(
                "cannot verify the firmware generation, MIDI channel, or fader law on the wire"
            ),
            "{warning}"
        );
        assert!(
            warning.contains(
                "A wrong generation (SQ vs SQ+) changes other controls than the ones shown"
            ),
            "{warning}"
        );
        assert!(warning.contains("Linear Taper"), "{warning}");
        let guidance = if profile == "SQ" {
            "Choose profile SQ+ for SQ5+/SQ6+/SQ7+ on firmware 2.x"
        } else {
            "Choose profile SQ for firmware 1.x"
        };
        assert!(warning.contains(guidance), "{warning}");
    }

    fn sq_tree_numbers(tree: &Value) -> std::collections::BTreeMap<String, (String, u64)> {
        tree["objects"]
            .as_array()
            .unwrap()
            .iter()
            .map(|object| {
                (
                    object["path"].as_str().unwrap().to_owned(),
                    (
                        object["class"].as_str().unwrap().to_owned(),
                        object["ono"].as_u64().unwrap(),
                    ),
                )
            })
            .collect()
    }

    #[tokio::test]
    async fn sq_setup_presents_the_selected_device_profile_and_restores_settings() {
        let (endpoint, controls) = simulator(2).await;
        let endpoint = endpoint.to_string();
        let config = live_read_config();
        neighbour_table(config.path());
        let mut gateway = start(config).await;
        let args = add_default(&endpoint);
        for (setting, expected) in [
            ("bad_key=2", "unknown Adapter setting"),
            ("midi_channel=17", "must be an integer from 1 to 16"),
            ("midi_channel=true", "must be an integer from 1 to 16"),
            ("firmware=1.7", "firmware must be 1.5 or 1.6"),
        ] {
            let rejected = gateway
                .ocagw(&[&args[..], &["--setting", setting]].concat())
                .await;
            assert_eq!(rejected.status.code(), Some(2));
            assert!(String::from_utf8_lossy(&rejected.stderr).contains(expected));
        }
        let human = ocagw_on_terminal(
            &gateway,
            &[
                &args[..],
                &["--setting", "midi_channel=2", "--setting", "firmware=1.6"],
            ]
            .concat(),
        )
        .await;
        assert!(human.contains("Warning: "), "{human}");
        assert_profile_warning(&human, "SQ");
        assert!(
            human.contains("Linear Taper") && !human.contains("firmware not set"),
            "{human}"
        );

        wait_for_paced_reads(PROPERTIES, async || controls.get_count() >= PROPERTIES).await;
        let before = listed(&gateway).await;
        assert_eq!(before["mac"], MAC);
        assert_eq!(before["device_profile"], "SQ");
        assert_eq!(before["reachable"], true);
        assert_firmware(&before, "1.6", false);
        let human_list = ocagw_on_terminal(&gateway, &["device", "list"]).await;
        assert!(human_list.contains("firmware=1.6") && !human_list.contains("firmware not set"));
        let human_show = ocagw_on_terminal(&gateway, &["device", "show", MAC]).await;
        assert!(
            human_show.contains("Setting firmware = 1.6")
                && !human_show.contains("firmware not set")
        );
        let port = before["port"].as_u64().unwrap() as u16;
        tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port))
            .await
            .unwrap();
        let tree = json_output(&gateway.ocagw(&["device", "show", MAC]).await);
        assert_eq!(tree["profile_warning"], before["profile_warning"]);
        assert!(
            tree["profile_warning"]
                .as_str()
                .unwrap()
                .contains("configured MIDI channel")
        );
        assert_eq!(
            tree["settings"],
            json!({ "midi_channel": 2, "firmware": "1.6" })
        );
        let objects = tree["objects"].as_array().unwrap();
        assert_eq!(
            objects.iter().filter(|o| o["class"] == "OcaMute").count(),
            107
        );
        assert_eq!(
            objects
                .iter()
                .filter(
                    |o| o["class"] == "OcaGain" && !o["path"].as_str().unwrap().contains("/Sends/")
                )
                .count(),
            99
        );
        assert_eq!(
            objects.iter().filter(|o| !o["value"].is_null()).count(),
            PROPERTIES
        );
        assert!(objects.iter().any(|o| o["path"] == "Input 48/Fader"));

        gateway.daemon.kill().await.unwrap();
        fs::remove_file(gateway.config.path().join("arp")).unwrap();
        controls.set_mute(48, true).unwrap();
        let restored = start(gateway.config).await;
        wait_until(async || listed(&restored).await["reachable"] == true).await;
        assert_eq!(listed(&restored).await, before);
        assert_eq!(
            json_output(&restored.ocagw(&["get", MAC, "Input 48/Mute"]).await)["value"],
            true
        );
    }

    #[derive(Clone, Copy)]
    struct ValueExample {
        role: &'static str,
        class: &'static str,
        initial: &'static str,
        human: &'static str,
        write: &'static str,
        confirmed: &'static str,
        raw: u16,
    }

    const MUTE: ValueExample = ValueExample {
        role: "Mute",
        class: "OcaMute",
        initial: "false",
        human: "unmuted",
        write: "true",
        confirmed: "true",
        raw: 1,
    };
    const FADER: ValueExample = ValueExample {
        role: "Fader",
        class: "OcaGain",
        initial: "0.0",
        human: "0 dB",
        write: "-89",
        confirmed: "-89.0",
        raw: 4630,
    };
    const PAN: ValueExample = ValueExample {
        role: "Pan",
        class: "OcaPanBalance",
        initial: r#"{"pan_balance":0.0}"#,
        human: "0",
        write: "0.5",
        confirmed: r#"{"pan_balance":0.5}"#,
        raw: 0x5F * 128 + 0x7F,
    };
    const BALANCE: ValueExample = ValueExample {
        role: "Balance",
        ..PAN
    };
    const ASSIGN: ValueExample = ValueExample {
        role: "LR Assign",
        class: "OcaSwitch",
        initial: r#"{"switch":2}"#,
        human: "On",
        write: r#""Off""#,
        confirmed: r#"{"switch":1}"#,
        raw: 0,
    };

    type VendorRange = (ValueExample, u8, u8, u8);

    // Independent wire addresses (MSB, first LSB, last LSB) from the vendor
    // Issue 5 reference tables and the V1.6 matrix additions.
    const VENDOR_STRIPS: &[(&str, u8, &[VendorRange])] = &[
        (
            "Input",
            48,
            &[
                (MUTE, 0x00, 0x00, 0x2F),
                (FADER, 0x40, 0x00, 0x2F),
                (PAN, 0x50, 0x00, 0x2F),
                (ASSIGN, 0x60, 0x00, 0x2F),
            ],
        ),
        (
            "Group",
            12,
            &[
                (MUTE, 0x00, 0x30, 0x3B),
                (FADER, 0x40, 0x30, 0x3B),
                (PAN, 0x50, 0x30, 0x3B),
                (ASSIGN, 0x60, 0x30, 0x3B),
            ],
        ),
        (
            "FX Return",
            8,
            &[
                (MUTE, 0x00, 0x3C, 0x43),
                (FADER, 0x40, 0x3C, 0x43),
                (PAN, 0x50, 0x3C, 0x43),
                (ASSIGN, 0x60, 0x3C, 0x43),
            ],
        ),
        (
            "LR",
            1,
            &[
                (MUTE, 0x00, 0x44, 0x44),
                (FADER, 0x4F, 0x00, 0x00),
                (BALANCE, 0x5F, 0x00, 0x00),
            ],
        ),
        (
            "Aux",
            12,
            &[
                (MUTE, 0x00, 0x45, 0x50),
                (FADER, 0x4F, 0x01, 0x0C),
                (BALANCE, 0x5F, 0x01, 0x0C),
            ],
        ),
        (
            "FX Send",
            4,
            &[(MUTE, 0x00, 0x51, 0x54), (FADER, 0x4F, 0x0D, 0x10)],
        ),
        (
            "Matrix",
            6,
            &[
                (MUTE, 0x00, 0x55, 0x5A),
                (FADER, 0x4F, 0x11, 0x16),
                (BALANCE, 0x5F, 0x11, 0x13),
            ],
        ),
        (
            "DCA",
            8,
            &[(MUTE, 0x02, 0x00, 0x07), (FADER, 0x4F, 0x20, 0x27)],
        ),
        ("Mute Group", 8, &[(MUTE, 0x04, 0x00, 0x07)]),
    ];

    #[tokio::test]
    async fn sq_phase_one_show_and_confirmed_writes_cover_every_vendor_address() {
        let (endpoint, controls) = simulator(1).await;
        let config = TempDir::new().unwrap();
        neighbour_table(config.path());
        let gateway = start(config).await;
        json_output(&gateway.ocagw(&add(&endpoint.to_string())).await);
        wait_for_paced_reads(PROPERTIES, async || controls.get_count() >= PROPERTIES).await;

        let tree = json_output(&gateway.ocagw(&["device", "show", MAC, "--json"]).await);
        let human = ocagw_on_terminal(&gateway, &["device", "show", MAC]).await;
        let objects = tree["objects"].as_array().unwrap();
        let objects_by_path: std::collections::BTreeMap<_, _> = objects
            .iter()
            .map(|object| (object["path"].as_str().unwrap(), object))
            .collect();
        assert_eq!(objects_by_path.len(), objects.len());
        let onos: std::collections::BTreeSet<_> = objects
            .iter()
            .map(|object| object["ono"].as_u64().unwrap())
            .collect();
        assert_eq!(onos.len(), objects.len());
        assert_eq!(
            objects
                .iter()
                .filter(|o| o["class"] == "OcaBlock"
                    && o["path"] != ""
                    && !o["path"].as_str().unwrap().contains('/'))
                .count(),
            107
        );
        assert_eq!(
            objects.iter().filter(|o| !o["value"].is_null()).count(),
            PROPERTIES
        );
        assert!(objects.iter().all(|object| object.get("error").is_none()));

        let mut writes = Vec::new();
        for &(family, count, ranges) in VENDOR_STRIPS {
            for index in 0..count {
                let block = if count == 1 {
                    family.to_owned()
                } else {
                    format!("{family} {}", index + 1)
                };
                assert_eq!(objects_by_path[block.as_str()]["class"], "OcaBlock");
                if family == "Input" {
                    let ono = 4096 + 3 * u32::from(index);
                    assert_eq!(objects_by_path[block.as_str()]["ono"], ono);
                    assert_eq!(
                        objects_by_path[format!("{block}/Mute").as_str()]["ono"],
                        ono + 1
                    );
                    assert_eq!(
                        objects_by_path[format!("{block}/Fader").as_str()]["ono"],
                        ono + 2
                    );
                }
                for &(example, msb, first, last) in ranges {
                    let path = format!("{block}/{}", example.role);
                    let lsb = first + index;
                    if lsb > last {
                        assert!(!objects_by_path.contains_key(path.as_str()), "{path}");
                        continue;
                    }
                    let object = objects_by_path[path.as_str()];
                    assert_eq!(object["class"], example.class, "{path}");
                    let initial: Value = serde_json::from_str(example.initial).unwrap();
                    assert_eq!(object["value"], initial, "{path}");
                    let human_row = format!("  {}  {path}  {}", example.class, example.human);
                    assert!(
                        human.lines().any(|line| line.ends_with(&human_row)),
                        "{human_row}"
                    );
                    let address = u16::from(msb) * 128 + u16::from(lsb);
                    writes.push((path, format!("{address:04X}"), example));
                }
            }
        }
        assert_eq!(writes.len(), PHASE_ONE_PROPERTIES);

        let address = gateway.connect_address();
        tokio::task::spawn_blocking(move || {
            let client = ureq::Agent::config_builder()
                .proxy(None)
                .timeout_global(Some(PROCESS_TIMEOUT))
                .build()
                .new_agent();
            for (path, native_address, example) in writes {
                use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
                let url = format!(
                    "http://{address}/proxies/{MAC}/values/{}",
                    utf8_percent_encode(&path, NON_ALPHANUMERIC)
                );
                let setting: Value = serde_json::from_str(example.write).unwrap();
                let mut response = client
                    .put(&url)
                    .send_json(json!({ "value": setting }))
                    .unwrap_or_else(|error| panic!("{path}: {error}"));
                let object: Value = response.body_mut().read_json().unwrap();
                let confirmed: Value = serde_json::from_str(example.confirmed).unwrap();
                assert_eq!(object["value"], confirmed, "{path}");
                assert_eq!(
                    controls.raw(&native_address).unwrap(),
                    example.raw,
                    "{path} at {native_address}"
                );
            }
            assert_eq!(controls.set_count(), PHASE_ONE_PROPERTIES);
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn sq_confirms_one_write_to_every_send_address_on_each_firmware() {
        tokio::join!(
            confirm_send_writes(FirmwareGeneration::Sq15, "SQ", None, SQ15_PROPERTIES, 3655),
            confirm_send_writes(
                FirmwareGeneration::Sq16,
                "SQ",
                Some("1.6"),
                PROPERTIES,
                3655
            ),
            confirm_send_writes(
                FirmwareGeneration::SqPlus,
                "SQ+",
                None,
                SQ_PLUS_PROPERTIES,
                3880
            ),
        );
    }

    async fn confirm_send_writes(
        generation: FirmwareGeneration,
        profile: &str,
        firmware: Option<&str>,
        properties: usize,
        expected_writes: usize,
    ) {
        let (endpoint, controls) = simulator_with_firmware(1, generation).await;
        let config = TempDir::new().unwrap();
        neighbour_table(config.path());
        let gateway = start(config).await;
        let endpoint = endpoint.to_string();
        let mut args = add_profile(&endpoint, profile).to_vec();
        let mut settings = AdapterSettings::new();
        if let Some(firmware) = firmware {
            settings.insert("firmware".into(), firmware.into());
            args.extend(["--setting", "firmware=1.6"]);
        }
        json_output(&gateway.ocagw(&args).await);
        wait_for_paced_reads(properties, async || controls.get_count() >= properties).await;

        let adapter = AllenHeathSq::new(Duration::from_millis(200));
        let profile = adapter.configured_profile(profile, &settings).unwrap();
        let mut writes = Vec::new();
        collect_send_writes(profile.objects(), "", &mut writes);
        assert_eq!(writes.len(), expected_writes);

        let address = gateway.connect_address();
        tokio::task::spawn_blocking(move || {
            use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
            let client = ureq::Agent::config_builder()
                .proxy(None)
                .timeout_global(Some(PROCESS_TIMEOUT))
                .build()
                .new_agent();
            for (path, native_address, example) in writes {
                let url = format!(
                    "http://{address}/proxies/{MAC}/values/{}",
                    utf8_percent_encode(&path, NON_ALPHANUMERIC)
                );
                let value: Value = serde_json::from_str(example.write).unwrap();
                let mut response = client
                    .put(&url)
                    .send_json(json!({ "value": value }))
                    .unwrap_or_else(|error| panic!("{generation:?} {path}: {error}"));
                let object: Value = response.body_mut().read_json().unwrap();
                let confirmed: Value = serde_json::from_str(example.confirmed).unwrap();
                assert_eq!(object["value"], confirmed, "{generation:?} {path}");
                assert_eq!(
                    controls.raw(&native_address).unwrap(),
                    example.raw,
                    "{generation:?} {path} at {native_address}"
                );
            }
            assert_eq!(controls.set_count(), expected_writes, "{generation:?}");
        })
        .await
        .unwrap();
    }

    fn collect_send_writes(
        objects: &[ProfileObject],
        parent: &str,
        writes: &mut Vec<(String, String, ValueExample)>,
    ) {
        for object in objects {
            let path = format!("{parent}{}", object.role);
            match &object.kind {
                ProfileObjectKind::Block(children) => {
                    collect_send_writes(children, &format!("{path}/"), writes);
                }
                ProfileObjectKind::Property(property) if parent.contains("/Sends/") => {
                    let example = match property.class {
                        PropertyClass::Gain { .. } => FADER,
                        PropertyClass::PanBalance { .. } => PAN,
                        PropertyClass::Switch { .. } => ASSIGN,
                        _ => panic!("unexpected send class {:?} at {path}", property.class),
                    };
                    writes.push((path, property.address.to_string(), example));
                }
                ProfileObjectKind::Property(_) => {}
            }
        }
    }

    #[tokio::test]
    async fn sq_pan_and_assign_fail_without_matching_native_read_back() {
        let (endpoint, controls) = simulator(1).await;
        let config = TempDir::new().unwrap();
        neighbour_table(config.path());
        let gateway = start(config).await;
        json_output(&gateway.ocagw(&add(&endpoint.to_string())).await);

        for (role, requested, fault, message, raw) in [
            (
                "Input 1/Pan",
                "0.5",
                WriteFault::Drop,
                "expected raw 12287, got 8191",
                8191,
            ),
            (
                "Input 1/LR Assign",
                "Off",
                WriteFault::DropReadBack,
                "timed out",
                0,
            ),
        ] {
            controls.fault_next_write(fault);
            let result = gateway.ocagw(&["set", MAC, role, requested]).await;
            assert_eq!(result.status.code(), Some(1), "{role}");
            assert!(
                String::from_utf8_lossy(&result.stderr).contains(message),
                "{role}: {:?}",
                result.stderr
            );
            assert_eq!(controls.raw(role).unwrap(), raw);
        }
    }

    #[tokio::test]
    async fn sq_cli_reads_and_writes_pan_positions() {
        let (endpoint, _) = simulator(1).await;
        let config = TempDir::new().unwrap();
        neighbour_table(config.path());
        let gateway = start(config).await;
        json_output(&gateway.ocagw(&add(&endpoint.to_string())).await);

        let read = gateway.ocagw(&["get", MAC, "Input 1/Pan"]).await;
        assert_eq!(json_output(&read)["value"], json!({ "pan_balance": 0.0 }));
        let write = gateway.ocagw(&["set", MAC, "Input 1/Pan", "0.5"]).await;
        assert_eq!(json_output(&write)["value"], json!({ "pan_balance": 0.5 }));
        let rounded = gateway.ocagw(&["set", MAC, "Input 1/Pan", "0.2"]).await;
        let position = json_output(&rounded)["value"]["pan_balance"]
            .as_f64()
            .unwrap();
        assert!((position - 0.199_951_171_875).abs() < 1e-8, "{position}");
        let invalid = gateway.ocagw(&["set", MAC, "Input 1/Pan", "1.1"]).await;
        assert_eq!(invalid.status.code(), Some(2));
    }

    #[tokio::test]
    async fn sq_cli_accepts_switch_names_and_one_based_positions() {
        let (endpoint, controls) = simulator(1).await;
        let config = TempDir::new().unwrap();
        neighbour_table(config.path());
        let gateway = start(config).await;
        json_output(&gateway.ocagw(&add(&endpoint.to_string())).await);

        let role = "Input 1/LR Assign";
        assert_eq!(
            ocagw_on_terminal(&gateway, &["get", MAC, role])
                .await
                .trim(),
            "On"
        );
        assert_eq!(
            ocagw_on_terminal(&gateway, &["set", MAC, role, "Off"])
                .await
                .trim(),
            "Off"
        );
        assert_eq!(
            ocagw_on_terminal(&gateway, &["set", MAC, role, "On"])
                .await
                .trim(),
            "On"
        );
        let read = json_output(&gateway.ocagw(&["get", MAC, role]).await);
        assert_eq!(read["value"], json!({ "switch": 2 }));
        assert_eq!(read["position_name"], "On");
        let write = gateway.ocagw(&["set", MAC, role, "Off"]).await;
        assert_eq!(json_output(&write)["value"], json!({ "switch": 1 }));
        let write = gateway.ocagw(&["set", MAC, role, "2"]).await;
        assert_eq!(json_output(&write)["value"], json!({ "switch": 2 }));
        let writes = controls.set_count();
        for invalid in ["0", "3", "1.5", "true", "Unknown"] {
            let result = gateway.ocagw(&["set", MAC, role, invalid]).await;
            assert_eq!(result.status.code(), Some(2), "{invalid}");
        }
        assert_eq!(controls.set_count(), writes);
    }

    #[tokio::test]
    async fn sq_cli_confirms_native_values_and_round_trips_hex() {
        let (endpoint, controls) = simulator(1).await;
        let config = live_read_config();
        neighbour_table(config.path());
        let gateway = start(config).await;
        let device = json_output(&gateway.ocagw(&add(&endpoint.to_string())).await);
        assert_eq!(
            device["settings"],
            json!({ "midi_channel": 1, "firmware": "1.6" })
        );
        wait_for_paced_reads(PROPERTIES, async || controls.get_count() >= PROPERTIES).await;
        for (db, raw) in [("-90", 0), ("-89", 4630), ("10", 16383)] {
            let result = gateway.ocagw(&["set", MAC, "Input 48/Fader", db]).await;
            assert_eq!(json_output(&result)["value"], db.parse::<f64>().unwrap());
            assert_eq!(controls.fader_raw(48).unwrap(), raw);
            let result = gateway.ocagw(&["get", MAC, "Input 48/Fader"]).await;
            assert_eq!(json_output(&result)["value"], db.parse::<f64>().unwrap());
        }
        let result = gateway.ocagw(&["set", MAC, "Input 1/Mute", "true"]).await;
        assert_eq!(json_output(&result)["value"], true);
        assert!(controls.mute(1).unwrap());
        let reads_before = controls.get_count();
        controls.fault_next_write(WriteFault::Drop);
        let mismatch = gateway.ocagw(&["set", MAC, "Input 1/Mute", "false"]).await;
        assert_eq!(mismatch.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&mismatch.stderr).contains("expected raw 0, got 1"));
        // The rejected confirmation is followed by a distinct-key probe.
        wait_until(async || controls.get_count() >= reads_before + 2).await;
        assert_eq!(controls.get_count(), reads_before + 2);
        assert!(controls.mute(1).unwrap());

        let reply = gateway
            .ocagw(&["native", "send", MAC, "b06300 B06200 b0 60 7f"])
            .await;
        assert_eq!(
            json_output(&reply)["reply"],
            "B0 63 00 B0 62 00 B0 06 00 B0 26 01"
        );
        let bad_hex = gateway.ocagw(&["native", "send", MAC, "B0 6G"]).await;
        assert_eq!(bad_hex.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&bad_hex.stderr).contains("MIDI hex"));
        let reply = gateway
            .ocagw(&["native", "send", MAC, "B0 63 00 B0 62 00 B0 06 00 B0 26 00"])
            .await;
        assert_eq!(json_output(&reply)["reply"], "");
        wait_until(async || !controls.mute(1).unwrap()).await;

        controls.fault_next_write(WriteFault::DropReadBack);
        let address = gateway.connect_address();
        let elapsed = tokio::task::spawn_blocking(move || {
            let client = ureq::Agent::config_builder()
                .proxy(None)
                .timeout_global(Some(PROCESS_TIMEOUT))
                .http_status_as_error(false)
                .build()
                .new_agent();
            let start = Instant::now();
            let mut response = client
                .put(&format!(
                    "http://{address}/proxies/{MAC}/values/Input%2048%2FFader"
                ))
                .send_json(json!({ "value": -6 }))
                .unwrap();
            let elapsed = start.elapsed();
            assert_eq!(response.status().as_u16(), 502);
            let error: Value = response.body_mut().read_json().unwrap();
            assert!(error["error"].as_str().unwrap().contains("timed out"));
            elapsed
        })
        .await
        .unwrap();
        // Measure the HTTP request, excluding process spawn. Allow 250 ms on
        // top of the 200 ms wire deadline for local HTTP and scheduler overhead.
        assert!(elapsed < Duration::from_millis(450), "{elapsed:?}");
        assert_eq!(controls.fader_raw(48).unwrap(), 14484);
    }

    #[tokio::test]
    async fn sq_setup_reuses_the_contact_connection_and_rejects_duplicate_opens() {
        let (endpoint, controls) = simulator(1).await;
        let config = live_read_config();
        neighbour_table(config.path());
        let gateway = start(config).await;
        let endpoint = endpoint.to_string();
        let args = add(&endpoint);
        let (first, second) = tokio::join!(gateway.ocagw(&args), gateway.ocagw(&args));
        let (added, duplicate) = if first.status.success() {
            (first, second)
        } else {
            (second, first)
        };
        let added = json_output(&added);
        assert_eq!(added["mac"], MAC);
        assert_eq!(duplicate.status.code(), Some(2));
        let conflict = String::from_utf8_lossy(&duplicate.stderr);
        assert!(
            conflict.contains(&format!("Native Device {MAC} is already set up")),
            "{conflict}"
        );

        let listed = json_output(&gateway.ocagw(&["device", "list"]).await);
        let proxies = listed.as_array().unwrap();
        assert_eq!(proxies.len(), 1, "{listed}");
        assert_eq!(proxies[0]["mac"], MAC);
        assert_eq!(proxies[0]["port"], added["port"]);
        wait_for_paced_reads(PROPERTIES, async || controls.get_count() >= PROPERTIES).await;
        assert_eq!(controls.connection_count(), 1);

        fs::remove_file(gateway.config.path().join("arp")).unwrap();
        let duplicate = gateway.ocagw(&args).await;
        assert_eq!(duplicate.status.code(), Some(2));
        assert_eq!(controls.connection_count(), 1);
    }

    #[tokio::test]
    async fn sq_write_ignores_an_earlier_surface_value_for_the_same_address() {
        let (endpoint, controls) = simulator(1).await;
        let config = live_read_config();
        neighbour_table(config.path());
        let gateway = start(config).await;
        let _ = json_output(&gateway.ocagw(&add(&endpoint.to_string())).await);
        wait_for_paced_reads(PROPERTIES, async || controls.get_count() >= PROPERTIES).await;
        let reads_before = controls.get_count();
        controls.fault_next_write(WriteFault::PushBeforeReadBack);
        let write = gateway.ocagw(&["set", MAC, "Input 48/Fader", "-6"]).await;
        assert_eq!(json_output(&write)["value"], -6.0);
        assert_eq!(controls.fader_raw(48).unwrap(), 14484);
        assert_eq!(controls.get_count(), reads_before + 1);
    }

    #[tokio::test]
    async fn sq_wrong_midi_channel_is_unreachable_and_cannot_change_state() {
        let (endpoint, controls) = simulator(1).await;
        let config = live_read_config();
        neighbour_table(config.path());
        let gateway = start(config).await;
        let endpoint = endpoint.to_string();
        let proxy = json_output(
            &gateway
                .ocagw(&[&add(&endpoint)[..], &["--setting", "midi_channel=2"]].concat())
                .await,
        );
        assert_eq!(proxy["reachable"], false);
        // A probe was on the wire and the Interaction retries after no reply.
        wait_until(async || controls.received_bytes() >= 18).await;
        assert_eq!(controls.get_count(), 0);
        let read = gateway.ocagw(&["get", MAC, "Input 1/Mute"]).await;
        assert_eq!(read.status.code(), Some(1));
        let write = gateway.ocagw(&["set", MAC, "Input 1/Mute", "true"]).await;
        assert_eq!(write.status.code(), Some(1));
        assert_eq!(listed(&gateway).await["reachable"], false);
        assert_eq!(controls.set_count(), 0);
        assert!(!controls.mute(1).unwrap());
    }

    #[tokio::test]
    async fn sq_disconnect_marks_offline_and_reconnect_refills_the_profile() {
        let (endpoint, controls) = simulator(1).await;
        let config = live_read_config();
        neighbour_table(config.path());
        let gateway = start(config).await;
        let _ = json_output(&gateway.ocagw(&add(&endpoint.to_string())).await);
        wait_for_paced_reads(PROPERTIES, async || controls.get_count() >= PROPERTIES).await;
        assert_eq!(listed(&gateway).await["reachable"], true);
        controls.suppress_get_replies(true);
        controls.disconnect_clients(&[]);
        wait_until(async || listed(&gateway).await["reachable"] == false).await;
        controls.set_fader_raw(48, 4630).unwrap();
        controls.suppress_get_replies(false);
        wait_for_paced_reads(PROPERTIES, async || controls.get_count() >= 2 * PROPERTIES).await;
        assert_eq!(listed(&gateway).await["reachable"], true);
        let result = gateway.ocagw(&["get", MAC, "Input 48/Fader"]).await;
        assert_eq!(json_output(&result)["value"], -89.0);
    }
}
