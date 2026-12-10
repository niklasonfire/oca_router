use std::{
    fs,
    io::{self, Write},
    net::{Ipv4Addr, SocketAddrV4},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::config::Config;

pub const INSTANCE_HEADER: &str = "x-ocagw-instance";
pub const STARTUP_REQUEST_ENV: &str = "OCAGWD_STARTUP_REQUEST";
pub const SERVICE_RUNTIME_DIR: &str = "/run/ocagwd";

// Options are kept separate from config.yaml so runtime changes never persist
// when the daemon saves Proxy Device setups.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct StartupOptions {
    pub config_dir: Option<PathBuf>,
    pub port: Option<u16>,
    pub expose_lan: Option<bool>,
    pub scan_targets: Option<Vec<SocketAddrV4>>,
    pub log_native_queue: Option<bool>,
    pub log_proxy_startup: Option<bool>,
    pub linus64_scan_subnet: Option<String>,
}

impl StartupOptions {
    pub fn overlay(self, overrides: Self) -> Self {
        Self {
            config_dir: overrides.config_dir.or(self.config_dir),
            port: overrides.port.or(self.port),
            expose_lan: overrides.expose_lan.or(self.expose_lan),
            scan_targets: overrides.scan_targets.or(self.scan_targets),
            log_native_queue: overrides.log_native_queue.or(self.log_native_queue),
            log_proxy_startup: overrides.log_proxy_startup.or(self.log_proxy_startup),
            linus64_scan_subnet: overrides.linus64_scan_subnet.or(self.linus64_scan_subnet),
        }
    }

    pub fn config_dir(&self, root: &Path) -> PathBuf {
        self.config_dir.clone().unwrap_or_else(|| root.to_owned())
    }

    pub fn resolve(&self, root: &Path, config: &Config) -> StartupSettings {
        StartupSettings {
            config_dir: self.config_dir(root),
            port: self.port.unwrap_or(config.control_api_port),
            expose_lan: self.expose_lan.unwrap_or(config.control_api_expose_lan),
            scan_targets: self
                .scan_targets
                .clone()
                .unwrap_or_else(|| config.scan_targets.clone()),
            log_native_queue: self.log_native_queue.unwrap_or(false),
            log_proxy_startup: self.log_proxy_startup.unwrap_or(false),
            linus64_scan_subnet: self
                .linus64_scan_subnet
                .clone()
                .filter(|value| !value.is_empty()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct StartupSettings {
    pub config_dir: PathBuf,
    pub port: u16,
    pub expose_lan: bool,
    pub scan_targets: Vec<SocketAddrV4>,
    pub log_native_queue: bool,
    pub log_proxy_startup: bool,
    pub linus64_scan_subnet: Option<String>,
}

impl StartupSettings {
    pub fn address(&self) -> SocketAddrV4 {
        let ip = if self.expose_lan {
            Ipv4Addr::UNSPECIFIED
        } else {
            Ipv4Addr::LOCALHOST
        };
        SocketAddrV4::new(ip, self.port)
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub struct StartupRequest {
    pub instance: String,
    pub options: StartupOptions,
}

impl StartupRequest {
    pub fn new(options: StartupOptions) -> io::Result<Self> {
        use std::fmt::Write as _;

        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes).map_err(io::Error::other)?;
        let mut instance = String::new();
        for byte in bytes {
            write!(&mut instance, "{byte:02x}").expect("writing to a String cannot fail");
        }
        Ok(Self { instance, options })
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub struct RunningGateway {
    pub instance: String,
    pub pid: u32,
    pub address: SocketAddrV4,
    pub settings: StartupSettings,
}

#[derive(Clone)]
pub struct StartupStore {
    root: PathBuf,
    runtime_dir: PathBuf,
}

impl StartupStore {
    pub fn new(root: PathBuf, runtime_dir: PathBuf) -> Self {
        Self { root, runtime_dir }
    }

    pub fn defaults(&self) -> io::Result<StartupOptions> {
        read_json(&self.root.join("startup-defaults.json")).map(Option::unwrap_or_default)
    }

    pub fn save_defaults(&self, options: &StartupOptions) -> io::Result<()> {
        write_json(&self.root.join("startup-defaults.json"), options, 0o644)
    }

    pub fn set_request(&self, request: &StartupRequest) -> io::Result<()> {
        write_json(&self.request_path(), request, 0o644)
    }

    pub fn take_request(&self) -> io::Result<Option<StartupRequest>> {
        let request = read_json(&self.request_path())?;
        if request.is_some() {
            self.clear_request()?;
        }
        Ok(request)
    }

    pub fn clear_request(&self) -> io::Result<()> {
        match fs::remove_file(self.request_path()) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }

    pub fn runtime(&self) -> io::Result<Option<RunningGateway>> {
        read_json(&self.runtime_dir.join("startup-runtime.json"))
    }

    pub fn publish(&self, running: &RunningGateway) -> io::Result<()> {
        write_json(
            &self.runtime_dir.join("startup-runtime.json"),
            running,
            0o644,
        )
    }

    fn request_path(&self) -> PathBuf {
        self.runtime_dir.join("startup-request.json")
    }
}

fn read_json<T: DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    match fs::read(path) {
        Ok(content) => serde_json::from_slice(&content)
            .map(Some)
            .map_err(io::Error::other),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
    .map_err(|error| io::Error::new(error.kind(), format!("{}: {error}", path.display())))
}

fn write_json(path: &Path, value: &impl Serialize, _mode: u32) -> io::Result<()> {
    let directory = path.parent().expect("startup file has a parent directory");
    fs::create_dir_all(directory)?;
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(_mode))?;
    }
    serde_json::to_writer(&mut file, value)?;
    file.write_all(b"\n")?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}
