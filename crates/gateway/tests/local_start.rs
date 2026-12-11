#![cfg(unix)]

use std::{
    fs,
    io::{BufRead, BufReader},
    net::{Ipv4Addr, SocketAddr, TcpListener},
    os::unix::{fs::PermissionsExt, process::ExitStatusExt},
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::Duration,
};

use nix::{
    sys::signal::{Signal, kill},
    unistd::Pid,
};

static TEST_GATEWAY: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct LocalGateway {
    _guard: std::sync::MutexGuard<'static, ()>,
    directory: tempfile::TempDir,
    address: SocketAddr,
}

impl LocalGateway {
    fn new() -> Self {
        let guard = TEST_GATEWAY
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let directory = tempfile::tempdir().unwrap();
        let executable = directory.path().join("ocagw");
        fs::copy(env!("CARGO_BIN_EXE_ocagw"), &executable).unwrap();
        let wrapper = directory.path().join("ocagwd");
        fs::write(
            &wrapper,
            "#!/bin/sh\nif [ \"$1\" = --help ]; then exec \"$TEST_DAEMON\" \"$@\"; fi\nprintf '%s' \"$$\" > \"$TEST_DAEMON_PID\"\nexec \"$TEST_DAEMON\" \"$@\"\n",
        )
        .unwrap();
        fs::set_permissions(wrapper, fs::Permissions::from_mode(0o755)).unwrap();
        let address = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .unwrap()
            .local_addr()
            .unwrap();
        Self {
            _guard: guard,
            directory,
            address,
        }
    }

    fn cli(&self) -> Command {
        let mut command = Command::new(self.directory.path().join("ocagw"));
        command
            .arg("--address")
            .arg(self.address.to_string())
            .env("TEST_DAEMON", env!("CARGO_BIN_EXE_ocagwd"))
            .env("TEST_DAEMON_PID", self.pid_file())
            .env("XDG_STATE_HOME", self.directory.path())
            .env_remove("OCAGW_ADDRESS")
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY");
        command
    }

    fn config_dir(&self) -> PathBuf {
        self.directory.path().join("state")
    }

    fn pid_file(&self) -> PathBuf {
        self.directory.path().join("pid")
    }
}

impl Drop for LocalGateway {
    fn drop(&mut self) {
        if let Ok(pid) = fs::read_to_string(self.pid_file())
            && let Ok(pid) = pid.parse::<i32>()
        {
            let _ = kill(Pid::from_raw(pid), Signal::SIGTERM);
        }
    }
}

#[test]
fn cli_starts_a_detached_gateway_and_waits_for_the_control_api() {
    let gateway = LocalGateway::new();
    let output = gateway
        .cli()
        .args(["daemon", "start", "--config-dir"])
        .arg(gateway.config_dir())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{} ({:?})",
        String::from_utf8_lossy(&output.stderr),
        output.status.signal()
    );
    let response: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(response["status"], "running");
    let agent = http_client();
    let proxies: serde_json::Value = agent
        .get(format!("http://{}/proxies", gateway.address))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    assert_eq!(proxies, serde_json::json!([]));
}

#[test]
fn startup_page_waits_for_readiness_before_handing_off_to_the_overview() {
    let gateway = LocalGateway::new();
    let mut launcher = Launcher(
        gateway
            .cli()
            .args(["ui", "--config-dir"])
            .arg(gateway.config_dir())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut url = String::new();
    BufReader::new(launcher.0.stdout.take().unwrap())
        .read_line(&mut url)
        .unwrap();
    let url: serde_json::Value = serde_json::from_str(&url).unwrap();
    let origin = url["url"].as_str().unwrap().trim_end_matches('/');
    assert!(origin.starts_with("http://127.0.0.1:"), "{url:?}");
    let http = http_client();
    let page = http
        .get(format!("{origin}/"))
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap();
    assert!(page.contains("Start Gateway"));
    let bad_origin = http
        .post(format!("{origin}/start"))
        .header("Origin", "https://example.com")
        .send_empty()
        .unwrap_err();
    assert!(matches!(bad_origin, ureq::Error::StatusCode(403)));
    assert!(!gateway.pid_file().exists());

    fs::create_dir_all(gateway.config_dir()).unwrap();
    let config_file = gateway.config_dir().join("config.yaml");
    fs::write(&config_file, "control_api_port: invalid\n").unwrap();
    let mut failure = ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .new_agent()
        .post(format!("{origin}/start"))
        .header("Origin", origin)
        .send_empty()
        .unwrap();
    assert_eq!(failure.status(), 500);
    let failure: gateway::ControlApiError = failure.body_mut().read_json().unwrap();
    assert!(
        failure.error.contains("control_api_port"),
        "{}",
        failure.error
    );
    fs::remove_file(config_file).unwrap();

    let result: serde_json::Value = http
        .post(format!("{origin}/start"))
        .header("Origin", origin)
        .send_empty()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    let overview = format!(
        "http://{}/ui/?manage={}",
        gateway.address,
        origin.rsplit_once(':').unwrap().1
    );
    assert_eq!(result["overview"], overview);
    drop(launcher);
    assert!(
        http.get(format!("http://{}/openapi.json", gateway.address))
            .call()
            .is_ok()
    );

    let mut attached = Launcher(
        gateway
            .cli()
            .args(["ui", "--serve"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut output = String::new();
    BufReader::new(attached.0.stdout.take().unwrap())
        .read_line(&mut output)
        .unwrap();
    let output: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert!(
        output["url"]
            .as_str()
            .unwrap()
            .starts_with(&format!("http://{}/ui/?manage=", gateway.address))
    );
}

struct Launcher(Child);

impl Drop for Launcher {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn http_client() -> ureq::Agent {
    ureq::Agent::config_builder()
        .proxy(None)
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .new_agent()
}

#[test]
fn cli_starts_an_ephemeral_port_without_saving_one_time_overrides() {
    let gateway = LocalGateway::new();
    let execute = |args: &[&str]| {
        let output = Command::new(gateway.directory.path().join("ocagw"))
            .args(args)
            .env("XDG_STATE_HOME", gateway.directory.path())
            .env_remove("OCAGW_ADDRESS")
            .env("TEST_DAEMON", env!("CARGO_BIN_EXE_ocagwd"))
            .env("TEST_DAEMON_PID", gateway.pid_file())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
    };

    let saved = execute(&["daemon", "settings", "--port", "12042", "--save-defaults"]);
    assert_eq!(saved["port"], 12042);
    // An administrator can create the lock before the service account uses it.
    // The owner of the Gateway state directory must be able to lock a readable
    // lock file and atomically replace the defaults.
    fs::set_permissions(
        gateway.directory.path().join("gateway/.ocagw-start.lock"),
        fs::Permissions::from_mode(0o444),
    )
    .unwrap();
    let mut defaults = vec!["daemon", "settings", "--port", "12042", "--save-defaults"];
    if cfg!(target_os = "linux") {
        defaults.extend(["--linus64-scan-subnet", "127.73.32.0/29"]);
    }
    let saved = execute(&defaults);
    assert_eq!(saved["port"], 12042);
    let mut start = vec!["daemon", "start", "--port", "0", "--log-proxy-startup"];
    if cfg!(target_os = "linux") {
        start.extend(["--linus64-scan-subnet", "127.73.32.8/29"]);
    }
    let status = execute(&start);
    if cfg!(target_os = "linux") {
        assert_eq!(status["settings"]["linus64_scan_subnet"], "127.73.32.8/29");
    }
    let address: SocketAddr = status["address"].as_str().unwrap().parse().unwrap();
    assert_ne!(address.port(), 0);
    assert_ne!(address.port(), 12042);
    assert_eq!(status["settings"]["port"], 0);
    assert_eq!(status["settings"]["log_proxy_startup"], true);
    assert!(
        http_client()
            .get(format!("http://{address}/openapi.json"))
            .call()
            .is_ok()
    );

    let defaults = execute(&["daemon", "settings"]);
    assert_eq!(defaults["port"], 12042);
    assert_eq!(defaults["log_proxy_startup"], false);
    if cfg!(target_os = "linux") {
        assert_eq!(defaults["linus64_scan_subnet"], "127.73.32.0/29");
    }
}

#[test]
fn startup_page_shows_effective_options_and_saves_explicit_defaults() {
    let gateway = LocalGateway::new();
    let mut launcher = Launcher(
        gateway
            .cli()
            .arg("ui")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut line = String::new();
    BufReader::new(launcher.0.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let url: serde_json::Value = serde_json::from_str(&line).unwrap();
    let origin = url["url"].as_str().unwrap().trim_end_matches('/');
    let http = http_client();
    let defaults: serde_json::Value = http
        .get(format!("{origin}/settings"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    assert_eq!(defaults["port"], gateway.address.port());
    assert_eq!(defaults["address"], gateway.address.to_string());
    assert_eq!(defaults["expose_lan"], false);

    let mut options = serde_json::json!({
        "config_dir": gateway.config_dir(),
        "port": 0,
        "log_native_queue": true,
    });
    if cfg!(target_os = "linux") {
        assert_eq!(defaults["linus64_scan_supported"], true);
        let invalid = ureq::Agent::config_builder()
            .proxy(None)
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(5)))
            .build()
            .new_agent()
            .post(format!("{origin}/start"))
            .header("Origin", origin)
            .send_json(serde_json::json!({
                "options": {"linus64_scan_subnet": "127.73.33.1/29"},
                "save_defaults": true,
            }))
            .unwrap();
        assert_eq!(invalid.status(), 500);
        assert!(!gateway.pid_file().exists());
        options["linus64_scan_subnet"] = serde_json::json!("127.73.33.0/29");
    }

    let result: serde_json::Value = http
        .post(format!("{origin}/start"))
        .header("Origin", origin)
        .send_json(serde_json::json!({"options": options, "save_defaults": true}))
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    let overview = result["overview"].as_str().unwrap();
    let api = overview.split_once("/ui/").unwrap().0;
    assert!(!api.ends_with(":0"));
    assert!(http.get(format!("{api}/openapi.json")).call().is_ok());

    let saved: serde_json::Value = http
        .get(format!("{origin}/settings"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    assert_eq!(saved["log_native_queue"], true);
    assert_eq!(saved["config_dir"], gateway.config_dir().to_str().unwrap());
    if cfg!(target_os = "linux") {
        assert_eq!(saved["linus64_scan_subnet"], "127.73.33.0/29");
    }
}

#[test]
fn cli_restarts_with_last_effective_options_and_can_apply_new_options() {
    let gateway = LocalGateway::new();
    let execute = |args: &[&str]| {
        let output = gateway.cli().args(args).output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
    };

    let initial = execute(&["daemon", "start", "--log-native-queue"]);
    assert_eq!(initial["status"], "running");
    let restarted = execute(&["daemon", "restart"]);
    assert_eq!(restarted["address"], initial["address"]);
    assert_eq!(restarted["settings"]["log_native_queue"], true);
    assert_ne!(restarted["instance"], initial["instance"]);

    let changed = execute(&[
        "daemon",
        "restart",
        "--port",
        "0",
        "--log-native-queue=false",
    ]);
    assert_eq!(changed["settings"]["port"], 0);
    assert_eq!(changed["settings"]["log_native_queue"], false);
    let address = changed["address"].as_str().unwrap();
    assert!(
        http_client()
            .get(format!("http://{address}/openapi.json"))
            .call()
            .is_ok()
    );

    // Select the changed API endpoint for subsequent commands.
    let command = |operation: &str| {
        let output = gateway
            .cli()
            .args(["daemon", operation, "--address", address])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
    };
    assert_eq!(command("stop")["status"], "stopped");
    assert_eq!(command("status")["status"], "stopped");
    assert!(
        http_client()
            .get(format!("http://{address}/openapi.json"))
            .call()
            .is_err()
    );
}

#[test]
fn management_page_survives_stop_and_confirms_the_selected_gateway() {
    let gateway = LocalGateway::new();
    let mut launcher = Launcher(
        gateway
            .cli()
            .arg("ui")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut line = String::new();
    BufReader::new(launcher.0.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let url: serde_json::Value = serde_json::from_str(&line).unwrap();
    let origin = url["url"].as_str().unwrap().trim_end_matches('/');
    let http = http_client();
    let post = |operation: &str, data: serde_json::Value| {
        http.post(format!("{origin}/{operation}"))
            .header("Origin", origin)
            .send_json(data)
            .unwrap()
            .body_mut()
            .read_json::<serde_json::Value>()
            .unwrap()
    };
    let get_status = || {
        http.get(format!("{origin}/status"))
            .call()
            .unwrap()
            .body_mut()
            .read_json::<serde_json::Value>()
            .unwrap()
    };
    assert_eq!(get_status()["status"], "stopped");
    let started = post(
        "start",
        serde_json::json!({ "options": { "log_native_queue": true } }),
    );
    let instance = started["instance"].as_str().unwrap();
    let restarted = post(
        "restart",
        serde_json::json!({
            "expected_instance": instance,
            "options": { "port": 0 },
        }),
    );
    assert_eq!(restarted["status"], "running");
    assert_eq!(restarted["settings"]["log_native_queue"], true);
    assert_eq!(get_status()["instance"], restarted["instance"]);

    let stale = http
        .post(format!("{origin}/stop"))
        .header("Origin", origin)
        .send_json(serde_json::json!({ "expected_instance": instance }))
        .unwrap_err();
    assert!(matches!(stale, ureq::Error::StatusCode(409)));
    assert_eq!(get_status()["status"], "running");
    let stopped = post(
        "stop",
        serde_json::json!({ "expected_instance": restarted["instance"] }),
    );
    assert_eq!(stopped["status"], "stopped");
    assert_eq!(get_status()["status"], "stopped");
    assert!(http.get(format!("{origin}/")).call().is_ok());
}

#[test]
fn cli_restarts_a_verified_direct_daemon_and_preserves_its_options() {
    let gateway = LocalGateway::new();
    let mut process = Launcher(
        Command::new(env!("CARGO_BIN_EXE_ocagwd"))
            .arg("--config-dir")
            .arg(gateway.config_dir())
            .arg("--port")
            .arg(gateway.address.port().to_string())
            .arg("--log-proxy-startup")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut ready = String::new();
    BufReader::new(process.0.stdout.take().unwrap())
        .read_line(&mut ready)
        .unwrap();
    assert!(ready.contains("Control API listening"));

    let output = gateway
        .cli()
        .args(["daemon", "restart", "--target-config-dir"])
        .arg(gateway.config_dir())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let restarted: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(restarted["address"], gateway.address.to_string());
    assert_eq!(restarted["settings"]["log_proxy_startup"], true);
    assert_eq!(
        restarted["settings"]["config_dir"],
        gateway.config_dir().to_str().unwrap()
    );
    assert!(process.0.wait().unwrap().success());

    let stopped = gateway.cli().args(["daemon", "stop"]).output().unwrap();
    assert!(
        stopped.status.success(),
        "{}",
        String::from_utf8_lossy(&stopped.stderr)
    );
}

#[test]
fn an_unresponsive_managed_gateway_is_not_reported_stopped() {
    let gateway = LocalGateway::new();
    let started = gateway.cli().args(["daemon", "start"]).output().unwrap();
    assert!(
        started.status.success(),
        "{}",
        String::from_utf8_lossy(&started.stderr)
    );
    let pid = Pid::from_raw(
        fs::read_to_string(gateway.pid_file())
            .unwrap()
            .parse()
            .unwrap(),
    );
    kill(pid, Signal::SIGSTOP).unwrap();
    let status = gateway.cli().args(["daemon", "status"]).output();
    let _ = kill(pid, Signal::SIGCONT);
    let status = status.unwrap();
    assert!(!status.status.success());
    assert!(String::from_utf8_lossy(&status.stderr).contains("Control API"));
    assert!(status.stdout.is_empty());
}
