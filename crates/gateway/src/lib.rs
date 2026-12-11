pub mod config;
pub mod startup;

use std::{
    fs,
    io::{self, Read},
    net::Ipv4Addr,
    path::Path,
};

use serde::{Deserialize, Serialize};

pub const DEFAULT_CONFIG_DIR: &str = "/var/lib/gateway";
pub const CONTROL_API_TOKEN_FILE: &str = "control-api-token";
pub const CONTROL_API_TOKEN_BYTES: usize = 32;

pub fn read_control_api_token(directory: &Path) -> io::Result<String> {
    read_token(directory, |_| Ok(()))
}

pub fn read_daemon_control_api_token(directory: &Path) -> io::Result<String> {
    #[cfg(unix)]
    {
        read_token(directory, check_token_file_permissions)
    }
    #[cfg(not(unix))]
    {
        read_control_api_token(directory)
    }
}

fn read_token(
    directory: &Path,
    validate_file: fn(&fs::File) -> io::Result<()>,
) -> io::Result<String> {
    let path = directory.join(CONTROL_API_TOKEN_FILE);
    let mut options = fs::File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // A FIFO at the token path must not block startup before validation.
        options.custom_flags(nix::libc::O_NONBLOCK);
    }

    let token = options
        .open(&path)
        .and_then(|file| {
            validate_file(&file)?;
            let mut token = String::new();
            file.take((2 * CONTROL_API_TOKEN_BYTES + 1) as u64)
                .read_to_string(&mut token)?;
            Ok(token)
        })
        .map_err(|error| io::Error::new(error.kind(), format!("{}: {error}", path.display())))?;
    if token.len() != 2 * CONTROL_API_TOKEN_BYTES
        || !token.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{}: invalid Control API token", path.display()),
        ));
    }
    Ok(token)
}

#[cfg(unix)]
fn check_token_file_permissions(file: &fs::File) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;

    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Control API token must be a regular file",
        ));
    }
    if metadata.uid() != nix::unistd::geteuid().as_raw() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Control API token file must be owned by the daemon user",
        ));
    }
    let mode = metadata.mode() & 0o7777;
    if mode & !0o600 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("Control API token file mode {mode:04o} is broader than 0600"),
        ));
    }
    Ok(())
}

#[derive(Deserialize, Serialize)]
pub struct NativeCommand {
    pub request: String,
}

#[derive(Deserialize, Serialize)]
pub struct NativeCommandResult {
    pub request: String,
    pub reply: String,
    pub bypasses_cache: bool,
    pub bypasses_confirmation: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StaticIpv4Request {
    pub address: Ipv4Addr,
    pub netmask: Ipv4Addr,
}

#[derive(Deserialize, Serialize)]
pub struct StaticIpv4Result {
    pub endpoint: String,
}

#[derive(Deserialize, Serialize)]
pub struct ControlApiError {
    pub error: String,
}

#[derive(Deserialize, Serialize)]
pub struct AddProxyDevice {
    pub name: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub struct AddProxyByEndpoint {
    pub adapter: String,
    pub endpoint: String,
    pub profile: Option<String>,
    pub name: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "gateway_core::AdapterSettings::is_empty"
    )]
    pub settings: gateway_core::AdapterSettings,
}

#[derive(Deserialize, Serialize)]
pub struct SetProxyValue {
    pub value: gateway_core::PropertySetting,
}

pub mod token;
