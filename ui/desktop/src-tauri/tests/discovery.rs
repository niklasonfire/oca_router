use std::{
    net::{IpAddr, Ipv4Addr, SocketAddrV4, UdpSocket},
    thread,
    time::{Duration, Instant},
};

use mdns_sd::{ServiceDaemon, ServiceInfo};
use oca_router_desktop::discovery::{DiscoveredGateway, Discovery, GATEWAY_SERVICE};

#[test]
fn discovery_lists_one_manager_per_identity_and_updates_addresses() {
    // Use the active IPv4 interface so the test exercises the same multicast path as the FOH app.
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
    socket.connect("192.0.2.1:9").unwrap();
    let IpAddr::V4(ip) = socket.local_addr().unwrap().ip() else {
        unreachable!("IPv4 socket returned another address family");
    };
    let publisher = ServiceDaemon::new().unwrap();
    let browser = Discovery::new().unwrap();
    let id = format!("{:032x}", std::process::id());
    let properties = [("id", id.as_str()), ("name", "Discovery test Gateway")];
    let register = |name: &str, port| {
        let host = format!("{name}.local.");
        let service = ServiceInfo::new(
            GATEWAY_SERVICE,
            name,
            &host,
            [IpAddr::V4(ip)].as_slice(),
            port,
            &properties[..],
        )
        .unwrap();
        let fullname = service.get_fullname().to_owned();
        publisher.register(service).unwrap();
        fullname
    };
    let first = register(&format!("first-{id}"), 26081);
    let second = register(&format!("second-{id}"), 26082);
    let current = || -> Vec<DiscoveredGateway> {
        browser
            .snapshot()
            .into_iter()
            .filter(|gateway| gateway.id == id)
            .collect()
    };
    let original = SocketAddrV4::new(ip, 26081);
    let updated = SocketAddrV4::new(ip, 26082);
    wait_for(|| {
        current()
            == vec![DiscoveredGateway {
                id: id.clone(),
                name: "Discovery test Gateway".to_owned(),
                addresses: vec![original, updated],
            }]
    });
    publisher
        .unregister(&first)
        .unwrap()
        .recv_timeout(Duration::from_secs(2))
        .unwrap();
    wait_for(|| {
        current()
            .first()
            .is_some_and(|gateway| gateway.addresses == vec![updated])
    });
    publisher
        .unregister(&second)
        .unwrap()
        .recv_timeout(Duration::from_secs(2))
        .unwrap();
    wait_for(|| current().is_empty());
    let _ = publisher.shutdown();
}

fn wait_for(mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(12);
    while !condition() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for manager discovery"
        );
        thread::sleep(Duration::from_millis(50));
    }
}
