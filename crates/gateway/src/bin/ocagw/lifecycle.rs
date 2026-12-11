use std::{
    env, fs,
    io::{self, Read, Seek, SeekFrom},
    net::{Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use gateway::{
    DEFAULT_CONFIG_DIR,
    config::Config,
    read_control_api_token,
    startup::{
        INSTANCE_HEADER, RunningGateway, SERVICE_RUNTIME_DIR, SHUTDOWN_PATH, STARTUP_REQUEST_ENV,
        StartupOptions, StartupRequest, StartupSettings, StartupStore,
    },
};
use serde::Serialize;
use serde_json::Value;
use ureq::{Agent, http::StatusCode};

const READY_TIMEOUT: Duration = Duration::from_secs(30);
const SERVICE_UNIT: &str = "ocagwd.service";

#[derive(Clone)]
pub(super) struct LocalGateway {
    root: PathBuf,
    store: StartupStore,
    requested_address: Option<SocketAddr>,
    followed_address: Option<SocketAddr>,
    target_config_dir: Option<PathBuf>,
    initial: StartupOptions,
    backend: Backend,
}

#[derive(Clone)]
enum Backend {
    SystemService,
    Development(PathBuf),
}

#[derive(Serialize)]
pub(super) struct ReadyGateway {
    pub(super) address: SocketAddr,
    pub(super) instance: Option<String>,
    pub(super) settings: StartupSettings,
    #[serde(skip)]
    runtime_root: Option<PathBuf>,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(super) enum DaemonStatus {
    Running {
        #[serde(flatten)]
        gateway: ReadyGateway,
    },
    Stopped,
}

pub(super) enum RestartTarget<'a> {
    Any,
    Instance(&'a str),
    Stopped,
}

impl LocalGateway {
    pub(super) fn new(
        address: SocketAddr,
        address_is_default: bool,
        config_dir: Option<PathBuf>,
    ) -> io::Result<Self> {
        if !address.ip().to_canonical().is_loopback() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "local startup requires a loopback Control API address",
            ));
        }
        let executable = env::current_exe()?;
        let installed = cfg!(target_os = "linux")
            && executable == Path::new("/usr/local/bin/ocagw")
            && Path::new("/etc/systemd/system/ocagwd.service").is_file();
        let (backend, root, runtime_dir) = if installed {
            (
                Backend::SystemService,
                PathBuf::from(DEFAULT_CONFIG_DIR),
                PathBuf::from(SERVICE_RUNTIME_DIR),
            )
        } else {
            let root = development_config_dir()?;
            let daemon = executable.with_file_name(format!("ocagwd{}", env::consts::EXE_SUFFIX));
            (Backend::Development(daemon), root.clone(), root)
        };
        let initial = StartupOptions {
            config_dir: config_dir.map(std::path::absolute).transpose()?,
            ..StartupOptions::default()
        };
        let store = StartupStore::new(root.clone(), runtime_dir);
        Ok(Self {
            root,
            store,
            requested_address: (!address_is_default).then_some(address),
            followed_address: None,
            target_config_dir: None,
            initial,
            backend,
        })
    }

    fn defaults(&self) -> io::Result<StartupOptions> {
        match self.store.defaults() {
            Err(error) if self.is_service() && error.kind() == io::ErrorKind::PermissionDenied => {
                Ok(StartupOptions::default())
            }
            result => result,
        }
    }

    fn options(&self, mut overrides: StartupOptions) -> io::Result<StartupOptions> {
        overrides.config_dir = overrides.config_dir.map(std::path::absolute).transpose()?;
        if overrides.port.is_none() {
            overrides.port = self.requested_address.map(|address| address.port());
        }
        Ok(self.initial.clone().overlay(overrides))
    }

    pub(super) fn settings(&self, overrides: StartupOptions) -> io::Result<StartupSettings> {
        let options = self.defaults()?.overlay(self.options(overrides)?);
        self.resolve(&options)
    }

    fn resolve(&self, options: &StartupOptions) -> io::Result<StartupSettings> {
        let directory = options.config_dir(&self.root);
        let config = match Config::load(&directory) {
            Err(error) if self.is_service() && error.kind() == io::ErrorKind::PermissionDenied => {
                Config::default()
            }
            result => result?,
        };
        let settings = options.resolve(&self.root, &config);
        settings.linus64_subnet()?;
        Ok(settings)
    }

    pub(super) fn save_defaults(&self, overrides: StartupOptions) -> io::Result<StartupSettings> {
        let _lock = self.lock()?;
        let defaults = self.defaults()?.overlay(self.options(overrides)?);
        let settings = self.resolve(&defaults)?;
        if settings.linus64_scan_subnet.is_some() && !self.supports_linus64_scan_subnet() {
            return Err(unsupported_linus64());
        }
        self.store.save_defaults(&defaults)?;
        Ok(settings)
    }

    pub(super) fn supports_linus64_scan_subnet(&self) -> bool {
        let daemon = match &self.backend {
            Backend::SystemService => Path::new("/usr/local/bin/ocagwd"),
            Backend::Development(daemon) => daemon,
        };
        Command::new(daemon)
            .arg("--help")
            .output()
            .is_ok_and(|output| {
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout).contains("--linus64-scan-subnet")
            })
    }

    pub(super) fn select_config_dir(&mut self, directory: Option<PathBuf>) -> io::Result<()> {
        self.target_config_dir = directory.map(std::path::absolute).transpose()?;
        Ok(())
    }

    pub(super) fn follow(&mut self, address: SocketAddr) {
        self.followed_address = Some(address);
    }

    fn selected_address(&self) -> Option<SocketAddr> {
        self.followed_address.or(self.requested_address)
    }

    pub(super) fn running(&self) -> Option<ReadyGateway> {
        if let Some((running, root)) = self
            .runtime_records()
            .find(|(record, _)| control_api_ready(record.address.into(), Some(&record.instance)))
        {
            return Some(ready(running, root));
        }
        let settings = self
            .settings(StartupOptions {
                config_dir: self.target_config_dir.clone(),
                ..StartupOptions::default()
            })
            .ok()?;
        let address = self
            .followed_address
            .unwrap_or_else(|| self.target_address(&settings));
        control_api_ready(address, None).then_some(ReadyGateway {
            address,
            instance: None,
            settings,
            runtime_root: None,
        })
    }

    fn runtime_sources(&self) -> Vec<(StartupStore, PathBuf)> {
        let mut sources = vec![(self.store.clone(), self.root.clone())];
        if !self.is_service() {
            let config_dirs = [
                self.target_config_dir.clone(),
                self.initial.config_dir.clone(),
                self.defaults().ok().and_then(|options| options.config_dir),
                Some(PathBuf::from(DEFAULT_CONFIG_DIR)),
            ];
            for directory in config_dirs.into_iter().flatten() {
                if !sources.iter().any(|(_, root)| *root == directory) {
                    let store = StartupStore::new(directory.clone(), directory.clone());
                    sources.push((store, directory));
                }
            }
        }
        sources
    }

    fn runtime_records(&self) -> impl Iterator<Item = (RunningGateway, PathBuf)> + '_ {
        self.runtime_sources()
            .into_iter()
            .filter_map(|(store, root)| {
                let record = store.runtime().ok().flatten()?;
                self.matches_target(&record).then_some((record, root))
            })
    }

    fn matches_target(&self, record: &RunningGateway) -> bool {
        self.selected_address().is_none_or(|requested| {
            requested.port() == 0 || SocketAddr::V4(record.address) == requested
        }) && self
            .target_config_dir
            .as_ref()
            .is_none_or(|directory| *directory == record.settings.config_dir)
    }

    fn target_address(&self, settings: &StartupSettings) -> SocketAddr {
        let ip = self
            .requested_address
            .map_or(Ipv4Addr::LOCALHOST.into(), |address| address.ip());
        SocketAddr::new(ip, settings.port)
    }

    pub(super) fn start(&self, overrides: StartupOptions, save: bool) -> io::Result<ReadyGateway> {
        let options = self.options(overrides)?;
        let _lock = self.operation_lock()?;
        self.start_with(options, save, false)
    }

    fn start_with(
        &self,
        options: StartupOptions,
        save: bool,
        expect_stopped: bool,
    ) -> io::Result<ReadyGateway> {
        let defaults = self.defaults()?.overlay(options.clone());
        let settings = self.resolve(&defaults)?;
        if let DaemonStatus::Running { gateway: running } = self.status()? {
            if expect_stopped {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "the Gateway started before confirmation. Review the current target",
                ));
            }
            if running.settings != settings && options != StartupOptions::default() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "the Gateway is already running. Stop it before changing startup options",
                ));
            }
            if save {
                self.store.save_defaults(&defaults)?;
            }
            return Ok(running);
        }
        if settings.linus64_scan_subnet.is_some() && !self.supports_linus64_scan_subnet() {
            return Err(unsupported_linus64());
        }
        if self.target_address(&settings).ip() != Ipv4Addr::LOCALHOST {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the local Gateway listens on 127.0.0.1",
            ));
        }
        let request = (!self.is_service() || options != StartupOptions::default())
            .then(|| StartupRequest::new(options.clone()))
            .transpose()?;
        let result = match &self.backend {
            Backend::SystemService => {
                if let Some(request) = &request {
                    self.store.set_request(request)?;
                }
                let result = self.start_service(request.as_ref(), settings);
                if request.is_some() {
                    self.store.clear_request()?;
                }
                result
            }
            Backend::Development(daemon) => {
                self.start_development(daemon, request.as_ref().unwrap(), settings)
            }
        };
        let running = result?;
        if save {
            self.store.save_defaults(&defaults).map_err(|error| {
                io::Error::other(format!(
                    "the Gateway is running, but saving startup defaults failed: {error}"
                ))
            })?;
        }
        Ok(running)
    }

    pub(super) fn status(&self) -> io::Result<DaemonStatus> {
        if let Some(gateway) = self.running() {
            return Ok(DaemonStatus::Running { gateway });
        }
        self.verify_inactive()?;
        Ok(DaemonStatus::Stopped)
    }

    fn verify_inactive(&self) -> io::Result<()> {
        if self.is_service() {
            let state = self.service_state()?;
            return if matches!(state.as_str(), "inactive" | "failed") {
                Ok(())
            } else {
                Err(io::Error::other(format!(
                    "{SERVICE_UNIT} is {state}, but the selected Control API is unavailable"
                )))
            };
        }
        for (store, root) in self.runtime_sources() {
            match Self::runtime_released(&root) {
                Ok(true) => continue,
                Err(error)
                    if error.kind() == io::ErrorKind::PermissionDenied
                        && root != self.root
                        && self.target_config_dir.as_deref() != Some(&root)
                        && self.initial.config_dir.as_deref() != Some(&root) =>
                {
                    continue;
                }
                Err(error) => return Err(error),
                Ok(false) => {}
            }
            if let Some(record) = store.runtime()?
                && !self.matches_target(&record)
                && control_api_ready(record.address.into(), Some(&record.instance))
            {
                continue;
            }
            return Err(io::Error::other(format!(
                "a Gateway at {} is active, but the selected Control API is unavailable",
                root.display()
            )));
        }
        Ok(())
    }

    pub(super) fn stop(&self, expected: Option<&str>) -> io::Result<DaemonStatus> {
        let _lock = self.operation_lock()?;
        self.stop_current(expected)?;
        Ok(DaemonStatus::Stopped)
    }

    pub(super) fn restart(
        &self,
        overrides: StartupOptions,
        save: bool,
        target: RestartTarget<'_>,
    ) -> io::Result<ReadyGateway> {
        let _lock = self.operation_lock()?;
        let running = self.running();
        let latest = self.runtime_records().next().map(|(record, _)| record);
        let base = running
            .as_ref()
            .and_then(|running| running.instance.as_ref().map(|_| &running.settings))
            .or_else(|| latest.as_ref().map(|last| &last.settings))
            .map(StartupSettings::as_options)
            .map(Ok)
            .unwrap_or_else(|| self.options(StartupOptions::default()))?;
        let mut overrides = overrides;
        overrides.config_dir = overrides.config_dir.map(std::path::absolute).transpose()?;
        let options = base.overlay(overrides);
        // Validate edits before disconnecting Controllers.
        let effective = self.resolve(&self.defaults()?.overlay(options.clone()))?;
        if effective.linus64_scan_subnet.is_some() && !self.supports_linus64_scan_subnet() {
            return Err(unsupported_linus64());
        }
        let options =
            if self.is_service() && !save && effective == self.settings(StartupOptions::default())?
            {
                StartupOptions::default()
            } else {
                options
            };
        match target {
            RestartTarget::Any => self.stop_current(None)?,
            RestartTarget::Instance(expected) => self.stop_current(Some(expected))?,
            RestartTarget::Stopped => {}
        }
        self.start_with(options, save, matches!(target, RestartTarget::Stopped))
            .map_err(|error| {
                let state = match self.status() {
                    Ok(DaemonStatus::Running { .. }) => "running",
                    Ok(DaemonStatus::Stopped) => "stopped",
                    Err(_) => "unavailable",
                };
                io::Error::other(format!("Gateway is {state}. Restart failed: {error}"))
            })
    }

    fn stop_current(&self, expected: Option<&str>) -> io::Result<()> {
        let target = match self.status()? {
            DaemonStatus::Running { gateway } => gateway,
            DaemonStatus::Stopped if expected.is_some() => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "the selected Gateway is no longer running",
                ));
            }
            DaemonStatus::Stopped => return Ok(()),
        };
        let Some(instance) = target.instance else {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "cannot verify the selected Gateway. Supply --target-config-dir or stop it using the process manager that launched it",
            ));
        };
        if expected.is_some_and(|expected| expected != instance) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "the Gateway changed before confirmation. Review the current target",
            ));
        }
        if self.is_service() {
            self.systemctl("stop")?;
        } else {
            let root = target.runtime_root.as_deref().ok_or_else(|| {
                io::Error::other("cannot verify the selected Gateway token directory")
            })?;
            let token = read_control_api_token(root)?;
            let response = Agent::config_builder()
                .proxy(None)
                .max_redirects(0)
                .timeout_global(Some(Duration::from_secs(5)))
                .build()
                .new_agent()
                .post(format!("http://{}{}", target.address, SHUTDOWN_PATH))
                .header("Authorization", format!("Bearer {token}"))
                .header(INSTANCE_HEADER, &instance)
                .send_empty()
                .map_err(io::Error::other)?;
            if response.status() != StatusCode::ACCEPTED {
                return Err(io::Error::other(format!(
                    "the Gateway rejected the shutdown request ({})",
                    response.status()
                )));
            }
        }
        let deadline = Instant::now() + READY_TIMEOUT;
        loop {
            let inactive = if self.is_service() {
                matches!(self.service_state()?.as_str(), "inactive" | "failed")
            } else if let Some(root) = target.runtime_root.as_deref() {
                Self::runtime_released(root)?
            } else {
                false
            };
            if inactive && !control_api_ready(target.address, None) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("Gateway at {} did not finish shutting down", target.address),
                ));
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    fn runtime_released(root: &Path) -> io::Result<bool> {
        let lock = match fs::File::open(root.join(".ocagwd-runtime.lock")) {
            Ok(lock) => lock,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(true),
            Err(error) => return Err(error),
        };
        match lock.try_lock() {
            Ok(()) => Ok(true),
            Err(std::fs::TryLockError::WouldBlock) => Ok(false),
            Err(error) => Err(io::Error::from(error)),
        }
    }

    fn operation_lock(&self) -> io::Result<Option<fs::File>> {
        match self.lock() {
            Err(error) if self.is_service() && error.kind() == io::ErrorKind::PermissionDenied => {
                Ok(None)
            }
            result => result.map(Some),
        }
    }

    fn is_service(&self) -> bool {
        matches!(self.backend, Backend::SystemService)
    }

    fn lock(&self) -> io::Result<fs::File> {
        fs::create_dir_all(&self.root)?;
        let path = self.root.join(".ocagw-start.lock");
        let lock = match fs::File::open(&path) {
            Ok(lock) => lock,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let fresh = tempfile::NamedTempFile::new_in(&self.root)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    // The state directory controls access. Set the mode before
                    // publication so the service account can share a root-created lock.
                    fresh
                        .as_file()
                        .set_permissions(fs::Permissions::from_mode(0o644))?;
                }
                match fresh.persist_noclobber(&path) {
                    Ok(lock) => lock,
                    Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
                        fs::File::open(&path)?
                    }
                    Err(error) => return Err(error.error),
                }
            }
            Err(error) => return Err(error),
        };
        lock.lock()?;
        Ok(lock)
    }

    fn start_service(
        &self,
        request: Option<&StartupRequest>,
        settings: StartupSettings,
    ) -> io::Result<ReadyGateway> {
        self.systemctl("start")?;
        self.wait_until_ready(None, request, settings).map_err(|error| {
            io::Error::other(format!(
                "{error}. Check systemctl status {SERVICE_UNIT} and journalctl -u {SERVICE_UNIT}"
            ))
        })
    }

    fn service_state(&self) -> io::Result<String> {
        let output = Command::new("systemctl")
            .args(["show", "--property=ActiveState", "--value", SERVICE_UNIT])
            .stdin(Stdio::null())
            .output()
            .map_err(|error| io::Error::other(format!("could not run systemctl: {error}")))?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "systemctl could not determine the state of {SERVICE_UNIT}: {}",
                String::from_utf8_lossy(&output.stderr).trim(),
            )));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }

    fn systemctl(&self, operation: &str) -> io::Result<()> {
        let output = Command::new("systemctl")
            .args(["--no-ask-password", operation, SERVICE_UNIT])
            .stdin(Stdio::null())
            .output()
            .map_err(|error| io::Error::other(format!("could not run systemctl: {error}")))?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "systemctl could not {operation} {SERVICE_UNIT}: {}",
                String::from_utf8_lossy(&output.stderr).trim(),
            )));
        }
        Ok(())
    }

    fn start_development(
        &self,
        daemon: &Path,
        request: &StartupRequest,
        settings: StartupSettings,
    ) -> io::Result<ReadyGateway> {
        fs::create_dir_all(&settings.config_dir)?;
        let log = settings.config_dir.join("ocagwd.log");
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
            .arg(&self.root)
            .arg("--managed-startup")
            .env_remove("RUNTIME_DIRECTORY")
            .env(STARTUP_REQUEST_ENV, serde_json::to_string(request)?)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(output.try_clone()?);
        if let Some(subnet) = &settings.linus64_scan_subnet {
            command.arg("--linus64-scan-subnet").arg(subnet);
        }
        detach(&mut command);
        let mut child = command.spawn().map_err(|error| {
            io::Error::other(format!("could not launch {}: {error}", daemon.display()))
        })?;

        match self.wait_until_ready(Some(&mut child), Some(request), settings) {
            Ok(ready) => {
                // A foreground WebUI can start and stop several detached daemons.
                // Reap each one without keeping a one-shot CLI invocation alive.
                thread::spawn(move || {
                    let _ = child.wait();
                });
                Ok(ready)
            }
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

    fn wait_until_ready(
        &self,
        mut child: Option<&mut Child>,
        request: Option<&StartupRequest>,
        settings: StartupSettings,
    ) -> io::Result<ReadyGateway> {
        let deadline = Instant::now() + READY_TIMEOUT;
        let address = self.target_address(&settings);
        loop {
            if let Some(running) = self.store.runtime()?
                && request.is_none_or(|request| request.instance == running.instance)
                && control_api_ready(running.address.into(), Some(&running.instance))
            {
                return Ok(ready(running, self.root.clone()));
            }
            if request.is_none() && control_api_ready(address, None) {
                return Ok(ReadyGateway {
                    address,
                    instance: None,
                    settings,
                    runtime_root: None,
                });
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
                    format!("Control API at {address} did not become ready"),
                ));
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
}

fn ready(running: RunningGateway, root: PathBuf) -> ReadyGateway {
    ReadyGateway {
        address: SocketAddr::V4(running.address),
        instance: Some(running.instance),
        settings: running.settings,
        runtime_root: Some(root),
    }
}

fn unsupported_linus64() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "this ocagwd build does not support --linus64-scan-subnet. Upgrade ocagwd to use it",
    )
}

fn control_api_ready(address: SocketAddr, instance: Option<&str>) -> bool {
    if address.port() == 0 {
        return false;
    }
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
    if instance.is_some_and(|id| {
        response
            .headers()
            .get(INSTANCE_HEADER)
            .and_then(|value| value.to_str().ok())
            != Some(id)
    }) {
        return false;
    }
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
