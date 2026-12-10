#![cfg(target_os = "linux")]

use std::{
    fs,
    io::{BufRead, BufReader},
    os::unix::fs::PermissionsExt,
    process::{Child, Command, Stdio},
};

use gateway::CONTROL_API_TOKEN_FILE;
use ureq::{Agent, http::StatusCode};

struct Manager(Child);

impl Drop for Manager {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn management_requires_the_gateway_token_before_starting_the_daemon() {
    let directory = tempfile::tempdir().unwrap();
    let arguments = directory.path().join("arguments");
    let cli = directory.path().join("ocagw");
    fs::write(
        &cli,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$ARGS_FILE\"\nprintf '%s\\n' '{\"status\":\"running\",\"address\":\"127.0.0.1:8080\"}'\n",
    )
    .unwrap();
    fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
    let mut manager = Manager(
        Command::new(env!("CARGO_BIN_EXE_ocagw-manager"))
            .args(["--listen", "127.0.0.1:0", "--config-dir"])
            .arg(directory.path())
            .arg("--lifecycle-cli")
            .arg(cli)
            .env("ARGS_FILE", &arguments)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut line = String::new();
    BufReader::new(manager.0.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let address = line
        .trim()
        .strip_prefix("Gateway management listening on ")
        .expect("management service did not start");
    let token_path = directory.path().join(CONTROL_API_TOKEN_FILE);
    let token = fs::read_to_string(&token_path).unwrap();
    assert_eq!(
        fs::metadata(&token_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let http: Agent = Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .build()
        .into();
    let start = format!("http://{address}/management/start");
    let unauthenticated = http
        .post(&start)
        .send_json(serde_json::json!({"port": 9090}))
        .unwrap();
    assert_eq!(unauthenticated.status(), StatusCode::UNAUTHORIZED);
    assert!(!arguments.exists());

    let mut authenticated = http
        .post(&start)
        .header("Authorization", format!("Bearer {token}"))
        .send_json(serde_json::json!({"port": 9090, "expose_lan": true}))
        .unwrap();
    assert_eq!(authenticated.status(), StatusCode::OK);
    let response: serde_json::Value = authenticated.body_mut().read_json().unwrap();
    assert_eq!(response["status"], "running");
    assert_eq!(
        fs::read_to_string(arguments).unwrap(),
        "--json\ndaemon\nstart\n--port\n9090\n--expose-lan\n"
    );
}

#[test]
fn management_stays_authenticated_while_stopped_and_requires_confirmation() {
    let directory = tempfile::tempdir().unwrap();
    let cli = directory.path().join("ocagw");
    fs::write(
        &cli,
        "#!/bin/sh\ncase \"$3\" in\nstatus|stop) echo '{\"status\":\"stopped\"}' ;;\nrestart) echo '{\"status\":\"running\"}' ;;\n*) exit 7 ;;\nesac\n",
    )
    .unwrap();
    fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
    let mut manager = Manager(
        Command::new(env!("CARGO_BIN_EXE_ocagw-manager"))
            .args(["--listen", "127.0.0.1:0", "--config-dir"])
            .arg(directory.path())
            .arg("--lifecycle-cli")
            .arg(cli)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut line = String::new();
    BufReader::new(manager.0.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let address = line
        .trim()
        .strip_prefix("Gateway management listening on ")
        .expect("management service did not start");
    let token = fs::read_to_string(directory.path().join(CONTROL_API_TOKEN_FILE)).unwrap();
    let auth = format!("Bearer {token}");
    let http: Agent = Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .build()
        .into();
    let base = format!("http://{address}/management");
    let status = |bearer: &str| {
        http.get(format!("{base}/status"))
            .header("Authorization", bearer)
            .call()
            .unwrap()
    };
    assert_eq!(status("Bearer wrong").status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        status(&auth)
            .body_mut()
            .read_json::<serde_json::Value>()
            .unwrap(),
        serde_json::json!({"status": "stopped"})
    );
    let transition = |operation, confirmed| {
        http.post(format!("{base}/{operation}"))
            .header("Authorization", &auth)
            .send_json(serde_json::json!({"confirmed": confirmed, "expected_instance": "confirmed-instance"}))
            .unwrap()
    };
    assert_eq!(transition("restart", false).status(), StatusCode::CONFLICT);
    assert_eq!(transition("stop", false).status(), StatusCode::CONFLICT);
    assert_eq!(
        transition("restart", true)
            .body_mut()
            .read_json::<serde_json::Value>()
            .unwrap(),
        serde_json::json!({"status": "running"})
    );
    assert_eq!(
        transition("stop", true)
            .body_mut()
            .read_json::<serde_json::Value>()
            .unwrap(),
        serde_json::json!({"status": "stopped"})
    );
    assert_eq!(status(&auth).status(), StatusCode::OK);
}
