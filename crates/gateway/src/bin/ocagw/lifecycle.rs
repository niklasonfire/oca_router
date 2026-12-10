use std::{
    env, fs,
    io::{self, Read, Seek, SeekFrom},
    net::SocketAddr,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use gateway::DEFAULT_CONFIG_DIR;
use serde_json::Value;
use ureq::{Agent, http::StatusCode};

const READY_TIMEOUT: Duration = Duration::from_secs(30);
const SERVICE_UNIT: &str = "ocagwd.service";

#[derive(Clone)]
pub(super) struct LocalGateway {
    pub(super) address: SocketAddr,
    config_dir: PathBuf,
    backend: Backend,
}

#[derive(Clone)]
enum Backend {
    SystemService,
    Development(PathBuf),
}

impl LocalGateway {
    pub(super) fn new(
        mut address: SocketAddr,
        address_is_default: bool,
        config_dir: Option<PathBuf>,
    ) -> io::Result<Self> {
        if !address.ip().to_canonical().is_loopback() || address.port() == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "local startup requires a loopback Control API address with a fixed port",
            ));
        }
        let executable = env::current_exe()?;
        let installed = cfg!(target_os = "linux")
            && executable == Path::new("/usr/local/bin/ocagw")
            && Path::new("/etc/systemd/system/ocagwd.service").is_file();
        let (backend, config_dir) = if installed {
            if config_dir.is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "the installed ocagwd.service manages its own configuration directory",
                ));
            }
            (Backend::SystemService, PathBuf::from(DEFAULT_CONFIG_DIR))
        } else {
            let config_dir = config_dir.map_or_else(development_config_dir, Ok)?;
            let daemon = executable.with_file_name(format!("ocagwd{}", env::consts::EXE_SUFFIX));
            (
                Backend::Development(daemon),
                std::path::absolute(config_dir)?,
            )
        };
        if address_is_default && let Some(port) = configured_port(&config_dir) {
            address.set_port(port);
        }
        Ok(Self {
            address,
            config_dir,
            backend,
        })
    }

    pub(super) fn is_ready(&self) -> bool {
        control_api_ready(self.address)
    }

    pub(super) fn start(&self) -> io::Result<()> {
        if self.address.port() == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "pass --address with a fixed port to start the local Gateway",
            ));
        }
        if self.is_ready() {
            return Ok(());
        }
        match &self.backend {
            Backend::SystemService => self.start_service(),
            Backend::Development(daemon) => self.start_development(daemon),
        }
    }

    fn start_service(&self) -> io::Result<()> {
        let output = Command::new("systemctl")
            .args(["--no-ask-password", "start", SERVICE_UNIT])
            .stdin(Stdio::null())
            .output()
            .map_err(|error| io::Error::other(format!("could not run systemctl: {error}")))?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "systemctl could not start {SERVICE_UNIT}: {}",
                String::from_utf8_lossy(&output.stderr).trim(),
            )));
        }
        self.wait_until_ready(None).map_err(|error| {
            io::Error::other(format!(
                "{error}. Check systemctl status {SERVICE_UNIT} and journalctl -u {SERVICE_UNIT}"
            ))
        })
    }

    fn start_development(&self, daemon: &Path) -> io::Result<()> {
        if self.address.ip() != std::net::Ipv4Addr::LOCALHOST {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "ocagwd listens on 127.0.0.1 in its default configuration",
            ));
        }
        fs::create_dir_all(&self.config_dir)?;
        let launch_lock = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.config_dir.join(".ocagw-start.lock"))?;
        launch_lock.lock()?;
        if self.is_ready() {
            return Ok(());
        }

        let log = self.config_dir.join("ocagwd.log");
        let mut options = fs::OpenOptions::new();
        options.read(true).append(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut output = options.open(&log)?;
        let log_start = output.seek(SeekFrom::End(0))?;
        let mut command = Command::new(daemon);
        command
            .arg("--config-dir")
            .arg(&self.config_dir)
            .arg("--port")
            .arg(self.address.port().to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(output.try_clone()?);
        detach(&mut command);
        let mut child = command.spawn().map_err(|error| {
            io::Error::other(format!("could not launch {}: {error}", daemon.display()))
        })?;

        match self.wait_until_ready(Some(&mut child)) {
            Ok(()) => Ok(()),
            Err(error) => {
                if child.try_wait()?.is_none() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
                output.seek(SeekFrom::Start(log_start))?;
                let mut detail = Vec::new();
                output.take(4096).read_to_end(&mut detail)?;
                let detail = String::from_utf8_lossy(&detail);
                Err(io::Error::other(format!(
                    "{error}\n{}\nDaemon log: {}",
                    detail.trim(),
                    log.display()
                )))
            }
        }
    }

    fn wait_until_ready(&self, mut child: Option<&mut Child>) -> io::Result<()> {
        let deadline = Instant::now() + READY_TIMEOUT;
        loop {
            if self.is_ready() {
                return Ok(());
            }
            if let Some(child) = child.as_deref_mut()
                && let Some(status) = child.try_wait()?
            {
                return Err(io::Error::other(format!(
                    "ocagwd exited before the Control API was ready ({status})"
                )));
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("Control API at {} did not become ready", self.address),
                ));
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
}

pub(super) fn control_api_ready(address: SocketAddr) -> bool {
    let agent: Agent = Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_millis(500)))
        .http_status_as_error(false)
        .build()
        .new_agent();
    let Ok(mut response) = agent.get(format!("http://{address}/openapi.json")).call() else {
        return false;
    };
    match response.status() {
        StatusCode::OK => response
            .body_mut()
            .read_json::<Value>()
            .is_ok_and(|schema| schema["info"]["title"] == "Gateway Control API"),
        // LAN exposure also requires authentication for local requests.
        StatusCode::UNAUTHORIZED => response
            .body_mut()
            .read_json::<gateway::ControlApiError>()
            .is_ok_and(|response| response.error == "a valid Control API bearer token is required"),
        _ => false,
    }
}

fn configured_port(config_dir: &Path) -> Option<u16> {
    #[derive(serde::Deserialize)]
    struct ControlApiPort {
        control_api_port: u16,
    }

    // Let ocagwd report configuration errors when the operator starts it.
    let content = fs::read(config_dir.join("config.yaml")).ok()?;
    serde_yaml_ng::from_slice::<ControlApiPort>(&content)
        .ok()
        .map(|config| config.control_api_port)
}

fn development_config_dir() -> io::Result<PathBuf> {
    if cfg!(windows) {
        env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .map(|path| path.join("gateway"))
    } else {
        env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state")))
            .map(|path| path.join("gateway"))
    }
    .ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "could not find a local state directory. Set --config-dir explicitly",
        )
    })
}

#[cfg(unix)]
fn detach(command: &mut Command) {
    use std::os::unix::process::CommandExt;

    // setsid is async-signal-safe and removes the child's controlling terminal.
    unsafe {
        command.pre_exec(|| {
            nix::unistd::setsid()
                .map(|_| ())
                .map_err(|error| io::Error::from_raw_os_error(error as i32))
        });
    }
}

#[cfg(windows)]
fn detach(command: &mut Command) {
    use std::os::windows::process::CommandExt;

    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
}

#[cfg(not(any(unix, windows)))]
fn detach(_: &mut Command) {}
