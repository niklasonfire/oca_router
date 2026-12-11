use std::{
    fmt::Write as _,
    fs,
    io::{self, Write},
    net::{IpAddr, SocketAddrV4},
    path::Path,
    time::Duration,
};

use mdns_sd::{IfKind, ServiceDaemon, ServiceInfo};
use serde::Serialize;

const GATEWAY_SERVICE: &str = "_ocagw._tcp.local.";
const ID_FILE: &str = "gateway-id";
const ID_BYTES: usize = 16;

#[derive(Clone, Serialize)]
pub struct GatewayIdentity {
    id: String,
    name: String,
}

impl GatewayIdentity {
    pub fn load(directory: &Path, name: Option<&str>) -> io::Result<Self> {
        let id = load_id(directory)?;
        let name = match name {
            Some(name) if valid_name(name.trim()) => name.trim().to_owned(),
            Some(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Server name must be 1–100 UTF-8 bytes and contain no control characters",
                ));
            }
            None => fs::read_to_string("/etc/hostname")
                .ok()
                .map(|name| name.trim().to_owned())
                .filter(|name| valid_name(name))
                .unwrap_or_else(|| format!("Gateway {}", &id[..8])),
        };
        Ok(Self { id, name })
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 100 && !name.chars().any(|character| character.is_control())
}

fn load_id(directory: &Path) -> io::Result<String> {
    let path = directory.join(ID_FILE);
    match read_id(&path) {
        Ok(id) => return Ok(id),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }

    let mut random = [0; ID_BYTES];
    getrandom::fill(&mut random).map_err(io::Error::other)?;
    let mut id = String::with_capacity(2 * random.len());
    for byte in random {
        write!(id, "{byte:02x}").expect("writing to a String is infallible");
    }
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.write_all(id.as_bytes())?;
    file.as_file().sync_all()?;
    match file.persist_noclobber(&path) {
        Ok(_) => {
            #[cfg(unix)]
            fs::File::open(directory)?.sync_all()?;
            Ok(id)
        }
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => read_id(&path),
        Err(error) => Err(error.error),
    }
}

fn read_id(path: &Path) -> io::Result<String> {
    let id = fs::read_to_string(path)?;
    if id.len() == 2 * ID_BYTES
        && id
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        Ok(id)
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{}: invalid Gateway server identity", path.display()),
        ))
    }
}

pub struct Advertisement {
    daemon: ServiceDaemon,
    fullname: String,
}

impl Advertisement {
    pub fn start(address: SocketAddrV4, identity: &GatewayIdentity) -> mdns_sd::Result<Self> {
        let daemon = ServiceDaemon::new()?;
        let result = publish(&daemon, address, identity);
        if result.is_err() {
            let _ = daemon.shutdown();
        }
        Ok(Self {
            daemon,
            fullname: result?,
        })
    }
}

fn publish(
    daemon: &ServiceDaemon,
    address: SocketAddrV4,
    identity: &GatewayIdentity,
) -> mdns_sd::Result<String> {
    daemon.disable_interface(vec![IfKind::LoopbackV4, IfKind::IPv6])?;
    let instance = format!("OCA Gateway {}", identity.id);
    let hostname = format!("ocagw-{}.local.", identity.id);
    let properties = [
        ("id", identity.id.as_str()),
        ("name", identity.name.as_str()),
    ];
    let addresses: Vec<_> = (!address.ip().is_unspecified())
        .then_some(IpAddr::V4(*address.ip()))
        .into_iter()
        .collect();
    let mut service = ServiceInfo::new(
        GATEWAY_SERVICE,
        &instance,
        &hostname,
        addresses.as_slice(),
        address.port(),
        &properties[..],
    )?;
    if address.ip().is_unspecified() {
        service = service.enable_addr_auto();
    } else {
        service.set_interfaces(vec![IfKind::Addr(IpAddr::V4(*address.ip()))]);
    }
    let fullname = service.get_fullname().to_owned();
    daemon.register(service)?;
    Ok(fullname)
}

impl Drop for Advertisement {
    fn drop(&mut self) {
        if let Ok(result) = self.daemon.unregister(&self.fullname) {
            let _ = result.recv_timeout(Duration::from_secs(1));
        }
        let _ = self.daemon.shutdown();
    }
}
