#![cfg(target_os = "linux")]

use std::{
    fs,
    io::{BufRead, BufReader},
    net::{Ipv4Addr, SocketAddrV4},
    os::unix::fs::PermissionsExt,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use gateway::read_control_api_token;
use mdns_sd::{IfKind, Receiver, ResolvedService, ServiceDaemon, ServiceEvent};
use serde_json::Value;

const SERVICE: &str = "_ocagw._tcp.local.";

struct Manager(Child);

impl Drop for Manager {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn manager(directory: &std::path::Path) -> (Manager, u16) {
    let mut child = Manager(
        Command::new(env!("CARGO_BIN_EXE_ocagw-manager"))
            .args([
                "--listen",
                "0.0.0.0:0",
                "--advertise",
                "--server-name",
                "Rack Discovery Test",
            ])
            .arg("--config-dir")
            .arg(directory)
            .arg("--lifecycle-cli")
            .arg(directory.join("ocagw"))
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut line = String::new();
    BufReader::new(child.0.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let address: SocketAddrV4 = line
        .trim()
        .strip_prefix("Gateway management listening on ")
        .expect("management service did not start")
        .parse()
        .unwrap();
    (child, address.port())
}

fn find(events: &Receiver<ServiceEvent>, id: &str, port: u16) -> ResolvedService {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let ServiceEvent::ServiceResolved(service) = events
            .recv_deadline(deadline)
            .expect("manager was not discovered")
            && service.get_property_val_str("id") == Some(id)
            && service.get_port() == port
        {
            return *service;
        }
    }
}

#[test]
fn management_advertises_a_stable_identity_while_the_daemon_is_stopped() {
    let directory = tempfile::tempdir().unwrap();
    let cli = directory.path().join("ocagw");
    fs::write(
        &cli,
        "#!/bin/sh\nprintf '%s\\n' '{\"status\":\"stopped\"}'\n",
    )
    .unwrap();
    fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
    let browser = ServiceDaemon::new().unwrap();
    browser
        .disable_interface(vec![IfKind::LoopbackV4, IfKind::IPv6])
        .unwrap();
    let events = browser.browse(SERVICE).unwrap();
    let http: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .into();
    let status = |address: SocketAddrV4| {
        let token = read_control_api_token(directory.path()).unwrap();
        let url = format!("http://{address}/management/status");
        assert_eq!(http.get(&url).call().unwrap().status(), 401);
        let mut response = http
            .get(&url)
            .header("Authorization", format!("Bearer {token}"))
            .call()
            .unwrap();
        assert_eq!(response.status(), 200);
        response.body_mut().read_json::<Value>().unwrap()
    };

    let (first, original_port) = manager(directory.path());
    let original = status(SocketAddrV4::new(Ipv4Addr::LOCALHOST, original_port));
    assert_eq!(original["status"], "stopped");
    assert_eq!(original["identity"]["name"], "Rack Discovery Test");
    let id = original["identity"]["id"].as_str().unwrap();
    let service = find(&events, id, original_port);
    assert_eq!(
        service.get_property_val_str("name"),
        Some("Rack Discovery Test")
    );
    assert_eq!(service.get_properties().len(), 2);

    let ip = *service.get_addresses_v4().iter().next().unwrap();
    assert_eq!(status(SocketAddrV4::new(ip, original_port)), original);

    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(i32::try_from(first.0.id()).unwrap()),
        nix::sys::signal::Signal::SIGTERM,
    )
    .unwrap();
    let mut first = first;
    assert!(first.0.wait().unwrap().success());
    let (_second, updated_port) = manager(directory.path());
    assert_eq!(
        status(SocketAddrV4::new(Ipv4Addr::LOCALHOST, updated_port))["identity"],
        original["identity"]
    );
    assert_eq!(find(&events, id, updated_port).get_port(), updated_port);
    let _ = browser.shutdown();
}
