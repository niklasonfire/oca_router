use std::{collections::BTreeMap, net::SocketAddrV4, sync::Mutex};

use mdns_sd::{IfKind, Receiver, ResolvedService, ServiceDaemon, ServiceEvent};
use serde::Serialize;

pub const GATEWAY_SERVICE: &str = "_ocagw._tcp.local.";

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct DiscoveredGateway {
    pub id: String,
    pub name: String,
    pub addresses: Vec<SocketAddrV4>,
}

pub struct Discovery {
    daemon: ServiceDaemon,
    events: Receiver<ServiceEvent>,
    services: Mutex<BTreeMap<String, DiscoveredGateway>>,
}

impl Discovery {
    pub fn new() -> mdns_sd::Result<Self> {
        let daemon = ServiceDaemon::new()?;
        let events = (|| {
            daemon.disable_interface(vec![IfKind::LoopbackV4, IfKind::IPv6])?;
            daemon.browse(GATEWAY_SERVICE)
        })();
        if events.is_err() {
            let _ = daemon.shutdown();
        }
        Ok(Self {
            daemon,
            events: events?,
            services: Mutex::default(),
        })
    }

    pub fn snapshot(&self) -> Vec<DiscoveredGateway> {
        let mut services = self.services.lock().unwrap();
        for event in self.events.try_iter() {
            match event {
                ServiceEvent::ServiceResolved(service) => {
                    let fullname = service.get_fullname().to_ascii_lowercase();
                    if let Some(gateway) = gateway_from_service(&service) {
                        services.insert(fullname, gateway);
                    } else {
                        services.remove(&fullname);
                    }
                }
                ServiceEvent::ServiceRemoved(_, fullname) => {
                    services.remove(&fullname.to_ascii_lowercase());
                }
                _ => {}
            }
        }

        let mut by_identity = BTreeMap::<String, DiscoveredGateway>::new();
        for gateway in services.values() {
            let entry =
                by_identity
                    .entry(gateway.id.clone())
                    .or_insert_with(|| DiscoveredGateway {
                        id: gateway.id.clone(),
                        name: gateway.name.clone(),
                        addresses: Vec::new(),
                    });
            entry.addresses.extend_from_slice(&gateway.addresses);
        }

        by_identity
            .into_values()
            .map(|mut gateway| {
                gateway.addresses.sort_unstable();
                gateway.addresses.dedup();
                gateway
            })
            .collect()
    }
}

impl Drop for Discovery {
    fn drop(&mut self) {
        let _ = self.daemon.shutdown();
    }
}

fn gateway_from_service(service: &ResolvedService) -> Option<DiscoveredGateway> {
    let id = service.get_property_val_str("id")?;
    let name = service.get_property_val_str("name")?;
    let port = service.get_port();
    if id.len() != 32
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        || name.trim().is_empty()
        || name.len() > 100
        || name.chars().any(|character| character.is_control())
        || port == 0
    {
        return None;
    }
    let addresses: Vec<_> = service
        .get_addresses_v4()
        .into_iter()
        .filter(|ip| {
            !ip.is_unspecified() && !ip.is_loopback() && !ip.is_multicast() && !ip.is_broadcast()
        })
        .map(|ip| SocketAddrV4::new(ip, port))
        .collect();
    if addresses.is_empty() {
        return None;
    }
    Some(DiscoveredGateway {
        id: id.to_owned(),
        name: name.to_owned(),
        addresses,
    })
}
