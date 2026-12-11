#![cfg(target_os = "linux")]

use std::{
    fs,
    io::{BufRead, BufReader},
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Child, Command, Output, Stdio},
};

use gateway::CONTROL_API_TOKEN_FILE;
use serde_json::{Value, json};
use ureq::{Agent, http::StatusCode};

struct Manager {
    child: Child,
    address: String,
    token: String,
}

impl Manager {
    fn start(directory: &Path, mut command: Command, cli: &Path) -> Self {
        let mut child = command
            .args(["--listen", "127.0.0.1:0", "--config-dir"])
            .arg(directory)
            .arg("--lifecycle-cli")
            .arg(cli)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let address = line
            .trim()
            .strip_prefix("Gateway management listening on ")
            .expect("management service did not start")
            .to_owned();
        let token_path = directory.join(CONTROL_API_TOKEN_FILE);
        let token = fs::read_to_string(&token_path).unwrap();
        assert_eq!(
            fs::metadata(&token_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        Self {
            child,
            address,
            token,
        }
    }

    fn remote(&self, arguments: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_ocagw"))
            .args(["--json", "daemon", "--management-address", &self.address])
            .args(arguments)
            .env("OCAGW_TOKEN", &self.token)
            .output()
            .unwrap()
    }
}

impl Drop for Manager {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn manager_command() -> Command {
    Command::new(env!("CARGO_BIN_EXE_ocagw-manager"))
}

fn fixture_cli(directory: &Path, script: &str) -> std::path::PathBuf {
    let path = directory.join("ocagw");
    fs::write(&path, script).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    path
}

fn http() -> Agent {
    Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .build()
        .into()
}

#[test]
fn management_requires_the_gateway_token_before_starting_the_daemon() {
    let directory = tempfile::tempdir().unwrap();
    let arguments = directory.path().join("arguments");
    let cli = fixture_cli(
        directory.path(),
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$ARGS_FILE\"\nprintf '%s\\n' '{\"status\":\"running\",\"address\":\"127.0.0.1:8080\"}'\n",
    );
    let mut command = manager_command();
    command.env("ARGS_FILE", &arguments);
    let manager = Manager::start(directory.path(), command, &cli);
    let http = http();
    let start = format!("http://{}/management/start", manager.address);
    let unauthenticated = http.post(&start).send_json(json!({"port": 9090})).unwrap();
    assert_eq!(unauthenticated.status(), StatusCode::UNAUTHORIZED);
    assert!(!arguments.exists());

    let mut authenticated = http
        .post(&start)
        .header("Authorization", format!("Bearer {}", manager.token))
        .send_json(json!({"port": 9090, "expose_lan": true}))
        .unwrap();
    assert_eq!(authenticated.status(), StatusCode::OK);
    let response: Value = authenticated.body_mut().read_json().unwrap();
    assert_eq!(response["status"], "running");
    assert_eq!(
        fs::read_to_string(arguments).unwrap(),
        "--json\ndaemon\nstart\n--port\n9090\n--expose-lan\n"
    );
}

#[test]
fn management_stays_authenticated_while_stopped_and_requires_confirmation() {
    let directory = tempfile::tempdir().unwrap();
    let fail_status = directory.path().join("unresponsive");
    let cli = fixture_cli(
        directory.path(),
        r#"#!/bin/sh
case "$3" in
status)
    if [ -e "$FAIL_STATUS" ]; then
        echo "Control API is unresponsive" >&2
        exit 1
    fi
    echo '{"status":"stopped"}'
    ;;
stop) echo '{"status":"stopped"}' ;;
restart) echo '{"status":"running"}' ;;
*) exit 7 ;;
esac
"#,
    );
    let mut command = manager_command();
    command.env("FAIL_STATUS", &fail_status);
    let manager = Manager::start(directory.path(), command, &cli);
    let auth = format!("Bearer {}", manager.token);
    let http = http();
    let base = format!("http://{}/management", manager.address);
    let status = |bearer: &str| {
        http.get(format!("{base}/status"))
            .header("Authorization", bearer)
            .call()
            .unwrap()
    };
    assert_eq!(status("Bearer wrong").status(), StatusCode::UNAUTHORIZED);
    let authenticated: Value = status(&auth).body_mut().read_json().unwrap();
    assert_eq!(authenticated["status"], "stopped");
    let transition = |operation, confirmed| {
        http.post(format!("{base}/{operation}"))
            .header("Authorization", &auth)
            .send_json(json!({"confirmed": confirmed, "expected_instance": "confirmed-instance"}))
            .unwrap()
    };
    assert_eq!(transition("restart", false).status(), StatusCode::CONFLICT);
    assert_eq!(transition("stop", false).status(), StatusCode::CONFLICT);
    assert_eq!(
        transition("restart", true)
            .body_mut()
            .read_json::<Value>()
            .unwrap(),
        json!({"status": "running"})
    );
    assert_eq!(
        transition("stop", true)
            .body_mut()
            .read_json::<Value>()
            .unwrap(),
        json!({"status": "stopped"})
    );
    assert_eq!(status(&auth).status(), StatusCode::OK);
    fs::write(fail_status, "").unwrap();
    let report: Value = status(&auth).body_mut().read_json().unwrap();
    assert_eq!(report["status"], "unavailable");
    assert_eq!(report["identity"], authenticated["identity"]);
    assert!(
        report["error"]
            .as_str()
            .unwrap()
            .contains("Control API is unresponsive")
    );
    let cli_status = manager.remote(&["status"]);
    assert!(!cli_status.status.success());
    assert!(String::from_utf8_lossy(&cli_status.stderr).contains("Control API is unresponsive"));
}

#[test]
fn remote_cli_restarts_a_stopped_gateway_with_last_effective_options() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("gateway");
    fs::create_dir(&root).unwrap();
    fs::write(
        root.join("config.yaml"),
        "proxy_advertise_mdns: false\ncontrol_api_port: 0\n",
    )
    .unwrap();
    let mut command = manager_command();
    command.env("XDG_STATE_HOME", directory.path());
    let manager = Manager::start(&root, command, Path::new(env!("CARGO_BIN_EXE_ocagw")));
    struct StopOnDrop<'a>(&'a Manager);
    impl Drop for StopOnDrop<'_> {
        fn drop(&mut self) {
            self.0.remote(&["stop"]);
        }
    }
    let _stop = StopOnDrop(&manager);
    let remote = |arguments: &[&str]| {
        let output = manager.remote(arguments);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };

    let first = remote(&[
        "start",
        "--port",
        "0",
        "--expose-lan",
        "--log-native-queue=true",
    ]);
    assert_eq!(first["settings"]["log_native_queue"], true);
    assert_eq!(remote(&["stop"])["status"], "stopped");
    let restarted = remote(&["restart"]);
    assert_eq!(restarted["settings"]["log_native_queue"], true);
    assert_eq!(restarted["settings"]["expose_lan"], true);
    assert_ne!(restarted["instance"], first["instance"]);

    let stale = manager.remote(&["restart", "--expect-stopped"]);
    assert!(!stale.status.success());
    assert_eq!(remote(&["status"])["instance"], restarted["instance"]);
}
