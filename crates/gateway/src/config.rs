use std::{
    fs,
    io::{self, Write},
    net::SocketAddrV4,
    path::{Path, PathBuf},
};

use gateway_core::{ProxyConfig, ProxySetups};
use serde::{Deserialize, Serialize};

const CONFIG_TEMP_PREFIX: &str = ".config.yaml.";
const MAX_REPLY_TIMEOUT_MS: u32 = 5_000;

#[derive(Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub scan_targets: Vec<SocketAddrV4>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub linus64_scan_subnet: Option<coda_linus64::ScanSubnet>,
    pub coda_legacy_reply_timeout_ms: std::num::NonZeroU32,
    pub coda_linus64_reply_timeout_ms: std::num::NonZeroU32,
    pub allenheath_sq_reply_timeout_ms: std::num::NonZeroU32,
    pub gateway_name: String,
    pub proxy_port_min: u16,
    pub proxy_port_max: u16,
    pub proxy_advertise_mdns: bool,
    pub proxy_pending_command_capacity: usize,
    pub active_poll_interval_ms: std::num::NonZeroU32,
    pub idle_poll_interval_ms: std::num::NonZeroU32,
    pub control_api_port: u16,
    pub control_api_expose_lan: bool,
    pub proxies: ProxySetups,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            scan_targets: Vec::new(),
            linus64_scan_subnet: None,
            coda_legacy_reply_timeout_ms: std::num::NonZeroU32::new(
                coda_legacy::DEFAULT_REPLY_TIMEOUT_MS,
            )
            .unwrap(),
            coda_linus64_reply_timeout_ms: std::num::NonZeroU32::new(
                coda_linus64::DEFAULT_REPLY_TIMEOUT_MS,
            )
            .unwrap(),
            allenheath_sq_reply_timeout_ms: std::num::NonZeroU32::new(
                allenheath_sq::DEFAULT_REPLY_TIMEOUT_MS,
            )
            .unwrap(),
            gateway_name: "Gateway".into(),
            proxy_port_min: 65000,
            proxy_port_max: 65099,
            proxy_advertise_mdns: true,
            proxy_pending_command_capacity: ProxyConfig::DEFAULT_PENDING_COMMAND_CAPACITY,
            active_poll_interval_ms: std::num::NonZeroU32::new(1_000).unwrap(),
            idle_poll_interval_ms: std::num::NonZeroU32::new(10_000).unwrap(),
            control_api_port: 8080,
            control_api_expose_lan: false,
            proxies: ProxySetups::new(),
        }
    }
}

pub struct ConfigFile {
    path: PathBuf,
    #[cfg(unix)]
    // Keep an exclusive lock on the directory for the life of this daemon.
    directory: fs::File,
}

impl ConfigFile {
    pub fn open(directory: &Path) -> io::Result<Self> {
        fs::create_dir_all(directory)?;
        #[cfg(unix)]
        let directory_file = {
            let file = fs::File::open(directory)?;
            file.try_lock().map_err(|error| {
                let error = io::Error::from(error);
                io::Error::new(error.kind(), format!("{}: {error}", directory.display()))
            })?;
            file
        };
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            if entry
                .file_name()
                .as_encoded_bytes()
                .starts_with(CONFIG_TEMP_PREFIX.as_bytes())
                && entry.file_type()?.is_file()
                && let Err(error) = fs::remove_file(entry.path())
                && error.kind() != io::ErrorKind::NotFound
            {
                eprintln!(
                    "ocagwd: warning: could not remove temporary configuration {}: {error}",
                    entry.path().display()
                );
            }
        }
        Ok(Self {
            path: directory.join("config.yaml"),
            #[cfg(unix)]
            directory: directory_file,
        })
    }

    pub fn load(&self) -> io::Result<Config> {
        Config::read(&self.path)
    }

    pub fn save(&self, config: &Config) -> io::Result<()> {
        self.replace(config)
            .map_err(|error| self.path_error(error))?;
        // After the rename the new file is live, even if the directory sync fails.
        #[cfg(unix)]
        if let Err(error) = self.directory.sync_all() {
            eprintln!(
                "ocagwd: warning: published {} but could not sync its directory: {error}",
                self.path.display()
            );
        }
        Ok(())
    }

    fn replace(&self, config: &Config) -> io::Result<()> {
        let mut file = tempfile::Builder::new()
            .prefix(CONFIG_TEMP_PREFIX)
            .tempfile_in(self.path.parent().unwrap())?;
        let yaml = serde_yaml_ng::to_string(config).map_err(io::Error::other)?;
        file.write_all(yaml.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(&self.path)?;
        Ok(())
    }

    fn path_error(&self, error: io::Error) -> io::Error {
        path_error(&self.path, error)
    }
}

impl Config {
    pub fn load(directory: &Path) -> io::Result<Self> {
        Self::read(&directory.join("config.yaml"))
    }

    fn read(path: &Path) -> io::Result<Self> {
        match fs::read(path) {
            Ok(content) => serde_yaml_ng::from_slice(&content)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Config::default()),
            Err(error) => Err(error),
        }
        .and_then(|config| {
            for (key, timeout) in [
                (
                    "coda_legacy_reply_timeout_ms",
                    config.coda_legacy_reply_timeout_ms.get(),
                ),
                (
                    "coda_linus64_reply_timeout_ms",
                    config.coda_linus64_reply_timeout_ms.get(),
                ),
                (
                    "allenheath_sq_reply_timeout_ms",
                    config.allenheath_sq_reply_timeout_ms.get(),
                ),
            ] {
                if timeout > MAX_REPLY_TIMEOUT_MS {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "{key} must be between 1 and {MAX_REPLY_TIMEOUT_MS} (got {timeout})"
                        ),
                    ));
                }
            }
            Ok(config)
        })
        .map_err(|error| path_error(path, error))
    }
}

fn path_error(path: &Path, error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{}: {error}", path.display()))
}
