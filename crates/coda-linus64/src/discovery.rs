use std::{
    collections::{BTreeMap, VecDeque, btree_map::Entry},
    io,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    ops::RangeInclusive,
    str::FromStr,
    time::Duration,
};

use gateway_core::{
    DeviceStatus, DiscoveredDevice, Endpoint, MacAddress, NativeDevice, ReportedIdentity,
};
use native_io::{Codec, Ipv4UdpScan, UdpTransport};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::{
    sync::OwnedMutexGuard,
    time::{Instant, sleep},
};

use crate::{
    CodaLinus64, DEFAULT_PORT, GET_DEVICE_INFO,
    codec::JsonDatagramCodec,
    decode_identity, invalid_reply,
    profile::{MODEL, PROFILE},
};

const PROBE_INTERVAL: Duration = Duration::from_millis(10);
const REPLY_WINDOW: Duration = Duration::from_secs(1);
pub(super) const SCAN_TIMEOUT: Duration = Duration::from_secs(8);

/// An explicitly configured IPv4 network containing at most 254 usable hosts.
#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct ScanSubnet {
    network: Ipv4Addr,
    prefix: u8,
}

impl FromStr for ScanSubnet {
    type Err = &'static str;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        let (network, prefix) = input.split_once('/').ok_or("expected an IPv4 CIDR")?;
        let network: Ipv4Addr = network.parse().map_err(|_| "expected an IPv4 CIDR")?;
        let prefix: u8 = prefix
            .parse()
            .map_err(|_| "expected an IPv4 prefix length")?;
        if !(24..=30).contains(&prefix) {
            return Err("LINUS6.4 Scan requires an IPv4 prefix from /24 to /30");
        }
        let host_mask = u32::MAX >> prefix;
        if network.is_unspecified() || network.is_multicast() || u32::from(network) & host_mask != 0
        {
            return Err("expected a unicast IPv4 network address with no host bits");
        }
        Ok(Self { network, prefix })
    }
}

impl From<ScanSubnet> for String {
    fn from(subnet: ScanSubnet) -> Self {
        format!("{}/{}", subnet.network, subnet.prefix)
    }
}

impl TryFrom<String> for ScanSubnet {
    type Error = &'static str;

    fn try_from(input: String) -> Result<Self, Self::Error> {
        input.parse()
    }
}

impl ScanSubnet {
    pub(super) fn contains(self, ip: Ipv4Addr) -> bool {
        self.hosts().contains(&u32::from(ip))
    }

    fn hosts(self) -> RangeInclusive<u32> {
        let network = u32::from(self.network);
        let broadcast = network | (u32::MAX >> self.prefix);
        (network + 1)..=(broadcast - 1)
    }
}

#[derive(Default)]
struct Probe {
    sent: bool,
    exchange: Option<OwnedMutexGuard<()>>,
    identity: Option<ReportedIdentity>,
    conflicting: bool,
}

pub(super) async fn scan(
    adapter: &CodaLinus64,
    subnet: ScanSubnet,
) -> io::Result<Vec<DiscoveredDevice>> {
    let hosts = subnet.hosts();
    let first = *hosts.start();
    let mut probes: Vec<_> = hosts.clone().map(|_| Probe::default()).collect();
    // One claim and one conflicting identity per host fit even on small subnets.
    // Further distinct MACs are accepted within the same fixed budget.
    let mac_capacity = 2 * probes.len();
    let mut macs = BTreeMap::new();
    let target = |host| SocketAddrV4::new(Ipv4Addr::from(host), DEFAULT_PORT);
    let socket = Ipv4UdpScan::bind(Ipv4Addr::from(first), Ipv4Addr::from(*hosts.end())).await?;
    let mut pending = VecDeque::from_iter(hosts);
    let mut expirations = VecDeque::<(Instant, usize)>::new();
    let mut finish = None;
    let probe_timeout = REPLY_WINDOW.min(adapter.reply_timeout);
    let mut codec = JsonDatagramCodec;
    let request = json!({"command": GET_DEVICE_INFO}).into();
    let bytes = codec.encode(&request)?;
    let mut buffer = vec![0; UdpTransport::MAX_IPV4_PAYLOAD];
    let timer = sleep(Duration::ZERO);
    tokio::pin!(timer);
    loop {
        tokio::select! {
            biased;
            _ = &mut timer => {
                let now = Instant::now();
                if finish.is_some_and(|deadline| deadline <= now) {
                    break;
                }
                while let Some(&(deadline, index)) = expirations.front() {
                    if deadline > now {
                        break;
                    }
                    probes[index].exchange.take();
                    expirations.pop_front();
                }
                if let Some(host) = pending.pop_front() {
                    let peer = target(host);
                    if let Ok(exchange) = adapter.probe_gate(peer).try_lock_owned() {
                        socket.send_to(&bytes, peer).await?;
                        let index = (host - first) as usize;
                        probes[index].sent = true;
                        probes[index].exchange = Some(exchange);
                        let sent_at = Instant::now();
                        expirations.push_back((sent_at + probe_timeout, index));
                        if pending.is_empty() {
                            // A successful Scan confirms coverage of every Endpoint.
                            finish = Some(sent_at + REPLY_WINDOW);
                        }
                    } else {
                        // Keep sweeping while native transactions use this peer.
                        // Native operations can queue on the gate, Scan only tries it.
                        pending.push_back(host);
                    }
                }
                timer.as_mut().reset(Instant::now() + PROBE_INTERVAL);
            }
            packet = socket.receive_from(&mut buffer) => {
                let (length, peer) = packet?;
                if peer.port() == DEFAULT_PORT
                    && let Some(index) = u32::from(*peer.ip()).checked_sub(first)
                    && let Some(probe) = probes.get_mut(index as usize)
                    && probe.sent
                    && let Some(reply) = codec.decode(&buffer[..length])
                    && reply.value["command"].as_str() == Some(GET_DEVICE_INFO)
                    && let Ok(identity) = decode_identity(&reply.value)
                    && identity.model == MODEL
                {
                    probe.exchange.take();
                    match &mut probe.identity {
                        None => {
                            let mac = identity.mac;
                            probe.identity = Some(identity);
                            record_mac(&mut macs, mac_capacity, index, mac)?;
                        }
                        Some(previous) if previous.mac == identity.mac => {
                            if previous.revision.is_none() {
                                previous.revision = identity.revision;
                            }
                        }
                        Some(_) => {
                            probe.conflicting = true;
                            record_mac(&mut macs, mac_capacity, index, identity.mac)?;
                        }
                    }
                }
            }
        }
    }
    Ok(probes
        .into_iter()
        .enumerate()
        .filter_map(|(index, probe)| {
            let identity = probe.identity?;
            if probe.conflicting || macs[&identity.mac] != Some(index as u32) {
                return None;
            }
            // The sender is the contacted Endpoint. The vendor's ip_addr
            // field describes Device configuration and can differ.
            let endpoint = Endpoint::from(SocketAddr::V4(target(first + index as u32)));
            Some(DiscoveredDevice {
                device: NativeDevice {
                    model: identity.model,
                    mac: identity.mac,
                    address: endpoint.to_string(),
                    status: DeviceStatus::Controllable,
                },
                endpoint,
                profile: Some(PROFILE.clone()),
                revision: identity.revision,
            })
        })
        .collect())
}

fn record_mac(
    macs: &mut BTreeMap<MacAddress, Option<u32>>,
    capacity: usize,
    index: u32,
    mac: MacAddress,
) -> io::Result<()> {
    let full = macs.len() == capacity;
    match macs.entry(mac) {
        Entry::Occupied(mut entry) if *entry.get() != Some(index) => {
            entry.insert(None);
        }
        Entry::Occupied(_) => {}
        Entry::Vacant(_) if full => {
            return Err(invalid_reply("too many distinct LINUS6.4 Scan MACs"));
        }
        Entry::Vacant(entry) => {
            entry.insert(Some(index));
        }
    }
    Ok(())
}
