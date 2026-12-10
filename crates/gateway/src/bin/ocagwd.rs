#[path = "ocagwd/web_ui.rs"]
mod web_ui;

use std::{
    fmt::Write as _,
    fs,
    future::Future,
    io::{self, Write},
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use allenheath_sq::AllenHeathSq;
use axum::{
    Json, Router,
    extract::{ConnectInfo, Path as ApiPath, Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use clap::{Parser, ValueEnum};
use coda_legacy::CodaLegacy;
use coda_linus64::CodaLinus64;
use gateway::{
    AddProxyByEndpoint, AddProxyDevice, CONTROL_API_TOKEN_BYTES, CONTROL_API_TOKEN_FILE,
    ControlApiError, DEFAULT_CONFIG_DIR, NativeCommand, NativeCommandResult, SetProxyValue,
    StaticIpv4Request, StaticIpv4Result,
    config::ConfigFile,
    read_daemon_control_api_token,
    startup::{
        INSTANCE_HEADER, RunningGateway, SHUTDOWN_PATH, STARTUP_REQUEST_ENV, StartupOptions,
        StartupRequest, StartupStore,
    },
};
use gateway_core::{
    Adapter, EndpointSetupError, Gateway, MacAddress, NativeCommandError, NativeDevice,
    ProxyConfig, ProxyDevice, ProxyError, ProxyObject, ProxyTree,
};
use subtle::ConstantTimeEq;
use tokio::{net::TcpListener, sync::Notify};

#[derive(Parser)]
#[command(about = "Run the Gateway and serve the Control API")]
struct Args {
    #[arg(long)]
    port: Option<u16>,
    /// Listen on all IPv4 interfaces and require bearer authentication
    #[arg(long)]
    expose_lan: bool,
    /// Listen only on localhost and return to loopback Host validation
    #[arg(long, conflicts_with = "expose_lan")]
    loopback_only: bool,
    #[arg(long, default_value = DEFAULT_CONFIG_DIR)]
    config_dir: PathBuf,
    #[arg(long, value_name = "IP:PORT")]
    scan_target: Vec<SocketAddrV4>,
    /// Log Scan requests, queued Native Device transactions, and shared property reads
    #[arg(long)]
    log_native_queue: bool,
    /// Log Proxy Device builds and their pending command capacity
    #[arg(long)]
    log_proxy_startup: bool,
    #[arg(long, hide = true)]
    managed_startup: bool,
    #[arg(long, hide = true)]
    test_adapter: Option<TestAdapter>,
    #[arg(long, hide = true)]
    neighbour_table: Option<PathBuf>,
}

#[derive(Clone, ValueEnum)]
enum TestAdapter {
    CodaLegacyNoid,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> io::Result<()> {
    let args = Args::parse();
    let startup_root = std::path::absolute(&args.config_dir)?;
    let runtime_dir = if args.managed_startup {
        std::env::var_os("RUNTIME_DIRECTORY").map(PathBuf::from)
    } else {
        None
    }
    .unwrap_or_else(|| startup_root.clone());
    let store = StartupStore::new(startup_root.clone(), runtime_dir);
    let lock_runtime = || -> io::Result<fs::File> {
        fs::create_dir_all(&startup_root)?;
        let lock = fs::File::options()
            .create(true)
            .write(true)
            .truncate(false)
            .open(startup_root.join(".ocagwd-runtime.lock"))?;
        lock.try_lock().map_err(io::Error::from)?;
        Ok(lock)
    };
    let runtime_lock = match lock_runtime() {
        Ok(lock) => Some(lock),
        Err(error) if !args.managed_startup && error.kind() == io::ErrorKind::PermissionDenied => {
            eprintln!("ocagwd: warning: could not publish local lifecycle state: {error}");
            None
        }
        Err(error) => return Err(error),
    };
    let (instance, options) = if args.managed_startup {
        let request = if let Ok(request) = std::env::var(STARTUP_REQUEST_ENV) {
            serde_json::from_str::<StartupRequest>(&request)?
        } else {
            store
                .take_request()?
                .map_or_else(|| StartupRequest::new(StartupOptions::default()), Ok)?
        };
        let defaults = store.defaults()?.overlay(request.options);
        (request.instance, defaults)
    } else {
        let options = StartupOptions::default();
        (StartupRequest::new(options.clone())?.instance, options)
    };
    let options = options.overlay(StartupOptions {
        port: args.port,
        expose_lan: (args.expose_lan || args.loopback_only).then_some(args.expose_lan),
        scan_targets: (!args.scan_target.is_empty()).then_some(args.scan_target),
        log_proxy_startup: args.log_proxy_startup.then_some(true),
        log_native_queue: args.log_native_queue.then_some(true),
        ..StartupOptions::default()
    });
    let config_dir = options.config_dir(&startup_root);
    let file = ConfigFile::open(&config_dir)?;
    let mut config = file.load()?;
    let settings = options.resolve(&startup_root, &config);
    if !args.managed_startup {
        // Preserve the settings a standalone ocagwd historically saved with
        // Proxy Devices. Managed launches resolve one-time flags separately.
        config.control_api_port = settings.port;
        config.control_api_expose_lan = settings.expose_lan;
    }
    if settings.linus64_scan_subnet.is_some() {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "this ocagwd build does not support --linus64-scan-subnet",
        ));
    }
    let proxy_config = ProxyConfig::new(
        config.gateway_name.clone(),
        config.proxy_port_min,
        config.proxy_port_max,
        config.proxy_advertise_mdns,
        Duration::from_millis(u64::from(config.active_poll_interval_ms.get())),
        Duration::from_millis(u64::from(config.idle_poll_interval_ms.get())),
    )?
    .with_pending_command_capacity(config.proxy_pending_command_capacity)?
    .with_startup_logging(settings.log_proxy_startup);
    let expose_lan = settings.expose_lan;
    let token = load_or_create_control_api_token(&config_dir)?;
    let listener = TcpListener::bind(settings.address()).await?;
    let shutdown = shutdown_signal()?;
    let stop = Arc::new(Notify::new());
    let token: Arc<str> = token.into();
    let timeout = Duration::from_millis(u64::from(config.coda_legacy_reply_timeout_ms.get()));
    let linus64_timeout =
        Duration::from_millis(u64::from(config.coda_linus64_reply_timeout_ms.get()));
    let sq_timeout = Duration::from_millis(u64::from(config.allenheath_sq_reply_timeout_ms.get()));
    let mut built_in_adapters: Vec<Box<dyn Adapter>> = vec![
        Box::new(CodaLegacy::new(settings.scan_targets.clone()).with_reply_timeout(timeout)),
        Box::new(CodaLinus64::new(linus64_timeout)),
        Box::new(AllenHeathSq::new(sq_timeout)),
    ];
    if let Some(TestAdapter::CodaLegacyNoid) = args.test_adapter {
        built_in_adapters.push(Box::new(CodaLegacy::without_identity_for_testing(timeout)));
    }
    let gateway = tokio::task::spawn_blocking(move || {
        let setups = std::mem::take(&mut config.proxies);
        let mut gateway = Gateway::new(built_in_adapters, proxy_config, move |setups| {
            let mut config = config.clone();
            config.proxies = setups.clone();
            file.save(&config)
        })
        .with_native_queue_logging(settings.log_native_queue);
        if let Some(path) = args.neighbour_table {
            gateway = gateway.with_neighbour_table(path);
        }
        let gateway = Arc::new(gateway);
        gateway.restore(setups)?;
        Ok::<_, io::Error>(gateway)
    })
    .await
    .map_err(io::Error::other)??;
    let polling = tokio::spawn(Arc::clone(&gateway).poll_native_devices());
    let app = Router::new()
        .route("/openapi.json", get(openapi))
        .route("/scan", post(scan))
        .route("/proxies", get(list_proxies).post(add_proxy_by_endpoint))
        .route(
            "/proxies/{mac}",
            get(show_proxy).post(add_proxy).delete(remove_proxy),
        )
        .route(
            "/proxies/{mac}/values/{*role_path}",
            get(get_proxy_value).put(set_proxy_value),
        )
        .route("/native/{mac}/send", post(send_native))
        .route("/proxies/{mac}/static-ipv4", post(set_static_ipv4))
        .fallback(|| async { StatusCode::NOT_FOUND })
        .with_state(Arc::clone(&gateway));
    let app = if expose_lan {
        app.layer(middleware::from_fn_with_state(
            Arc::clone(&token),
            require_bearer_token,
        ))
    } else {
        app.layer(middleware::from_fn(require_loopback_host))
    };
    if expose_lan {
        eprintln!(
            "ocagwd: warning: --expose-lan is for trusted networks only. The bearer token travels in cleartext HTTP."
        );
    }
    let publish_runtime = || -> io::Result<bool> {
        if runtime_lock.is_none() {
            return Ok(false);
        }
        let address = SocketAddrV4::new(Ipv4Addr::LOCALHOST, listener.local_addr()?.port());
        match store.publish(&RunningGateway {
            instance: instance.clone(),
            pid: std::process::id(),
            address,
            settings,
        }) {
            Ok(()) => Ok(true),
            Err(error) if !args.managed_startup => {
                eprintln!("ocagwd: warning: could not publish local lifecycle state: {error}");
                Ok(false)
            }
            Err(error) => Err(error),
        }
    };
    let app = if publish_runtime()? {
        let local_stop = Router::new()
            .route(SHUTDOWN_PATH, post(request_shutdown))
            .with_state(ManagedShutdown {
                token,
                instance: instance.clone(),
                stop: Arc::clone(&stop),
            })
            .layer(middleware::from_fn(require_loopback_host));
        app.merge(local_stop)
            .layer(middleware::from_fn(move |request, next: Next| {
                let instance = instance.clone();
                async move {
                    let mut response = next.run(request).await;
                    response.headers_mut().insert(
                        INSTANCE_HEADER,
                        instance.parse().expect("instance id is hexadecimal"),
                    );
                    response
                }
            }))
    } else {
        app
    };
    println!("Control API listening on {}", listener.local_addr()?);
    let app = app.merge(web_ui::routes());
    let result = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        tokio::select! {
            _ = shutdown => {}
            _ = stop.notified() => {}
        }
    })
    .await;
    polling.abort();
    tokio::task::spawn_blocking(move || gateway.shutdown())
        .await
        .map_err(io::Error::other)?;
    result
}

#[derive(Clone)]
struct ManagedShutdown {
    token: Arc<str>,
    instance: String,
    stop: Arc<Notify>,
}

async fn request_shutdown(
    State(state): State<ManagedShutdown>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> StatusCode {
    if !peer.ip().to_canonical().is_loopback() {
        return StatusCode::NOT_FOUND;
    }
    if !bearer_token(&headers)
        .is_some_and(|presented| bool::from(state.token.as_bytes().ct_eq(presented)))
    {
        return StatusCode::UNAUTHORIZED;
    }
    if headers
        .get(INSTANCE_HEADER)
        .and_then(|value| value.to_str().ok())
        != Some(state.instance.as_str())
    {
        return StatusCode::PRECONDITION_FAILED;
    }
    state.stop.notify_one();
    StatusCode::ACCEPTED
}

fn shutdown_signal() -> io::Result<impl Future<Output = ()>> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};

        let mut terminate = signal(SignalKind::terminate())?;
        let mut interrupt = signal(SignalKind::interrupt())?;
        Ok(async move {
            tokio::select! {
                _ = terminate.recv() => {}
                _ = interrupt.recv() => {}
            }
        })
    }
    #[cfg(not(unix))]
    Ok(async {
        if let Err(error) = tokio::signal::ctrl_c().await {
            eprintln!("Could not listen for Ctrl-C: {error}");
        }
    })
}

async fn require_loopback_host(request: Request, next: Next) -> Response {
    let mut hosts = request.headers().get_all(header::HOST).iter();
    let loopback_host = hosts
        .next()
        .and_then(|host| host.to_str().ok())
        .is_some_and(is_loopback_authority);
    if loopback_host
        && hosts.next().is_none()
        && request
            .uri()
            .authority()
            .is_none_or(|authority| is_loopback_authority(authority.as_str()))
    {
        return next.run(request).await;
    }

    (
        StatusCode::MISDIRECTED_REQUEST,
        Json(ControlApiError {
            error: "the loopback Control API requires Host localhost, 127.0.0.1, or [::1]"
                .to_owned(),
        }),
    )
        .into_response()
}

fn is_loopback_authority(authority: &str) -> bool {
    let host = authority
        .rsplit_once(':')
        .filter(|(_, port)| {
            port.bytes().all(|byte| byte.is_ascii_digit()) && port.parse::<u16>().is_ok()
        })
        .map_or(authority, |(host, _)| host);
    host.eq_ignore_ascii_case("localhost") || matches!(host, "127.0.0.1" | "[::1]")
}

async fn require_bearer_token(
    State(expected): State<Arc<str>>,
    request: Request,
    next: Next,
) -> Response {
    // The token length is public. Compare all bytes of credentials of that length.
    if bearer_token(request.headers())
        .is_some_and(|presented| bool::from(expected.as_bytes().ct_eq(presented)))
    {
        return next.run(request).await;
    }

    (
        StatusCode::UNAUTHORIZED,
        [(header::WWW_AUTHENTICATE, "Bearer")],
        Json(ControlApiError {
            error: "a valid Control API bearer token is required".to_owned(),
        }),
    )
        .into_response()
}

fn bearer_token(headers: &HeaderMap) -> Option<&[u8]> {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let (scheme, token) = values.next()?.to_str().ok()?.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("Bearer") || values.next().is_some() {
        return None;
    }
    Some(token.trim_start_matches(' ').as_bytes())
}

fn load_or_create_control_api_token(directory: &Path) -> io::Result<String> {
    match read_daemon_control_api_token(directory) {
        Ok(token) => return Ok(token),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }

    fs::create_dir_all(directory)?;
    let mut random = [0; CONTROL_API_TOKEN_BYTES];
    getrandom::fill(&mut random).map_err(io::Error::other)?;
    let mut token = String::with_capacity(2 * random.len());
    for byte in random {
        write!(&mut token, "{byte:02x}").unwrap();
    }

    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(token.as_bytes())?;
    file.as_file().sync_all()?;
    // Publish only a complete token, and keep the first one if daemons start concurrently.
    match file.persist_noclobber(directory.join(CONTROL_API_TOKEN_FILE)) {
        Ok(_) => {
            #[cfg(unix)]
            fs::File::open(directory)?.sync_all()?;
            Ok(token)
        }
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
            read_daemon_control_api_token(directory)
        }
        Err(error) => Err(error.error),
    }
}

async fn scan(
    State(gateway): State<Arc<Gateway>>,
) -> Result<Json<Vec<NativeDevice>>, (StatusCode, Json<ControlApiError>)> {
    gateway.scan().await.map(Json).map_err(|error| {
        eprintln!("Scan failed: {error}");
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ControlApiError {
                error: "Native Device scan failed".to_owned(),
            }),
        )
    })
}

type ApiError = (StatusCode, Json<ControlApiError>);

async fn add_proxy_by_endpoint(
    State(gateway): State<Arc<Gateway>>,
    Json(command): Json<AddProxyByEndpoint>,
) -> Result<(StatusCode, Json<ProxyDevice>), ApiError> {
    let proxy = gateway
        .add_proxy_by_endpoint(
            &command.adapter,
            &command.endpoint,
            command.profile.as_deref(),
            command.name,
            command.settings,
        )
        .await
        .map_err(|error| match error {
            EndpointSetupError::InvalidInput(error) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(ControlApiError { error }),
            ),
            EndpointSetupError::Unavailable(error) => {
                (StatusCode::BAD_GATEWAY, Json(ControlApiError { error }))
            }
            EndpointSetupError::EndpointBusy(endpoint) => (
                StatusCode::CONFLICT,
                Json(ControlApiError {
                    error: format!("Endpoint {endpoint} is in use by a static IPv4 change"),
                }),
            ),
            EndpointSetupError::Proxy(mac, error) => proxy_error(mac, error),
            EndpointSetupError::Task(error) => proxy_task_error(error),
        })?;
    Ok((StatusCode::CREATED, Json(proxy)))
}

async fn add_proxy(
    State(gateway): State<Arc<Gateway>>,
    ApiPath(mac): ApiPath<MacAddress>,
    Json(command): Json<AddProxyDevice>,
) -> Result<(StatusCode, Json<ProxyDevice>), ApiError> {
    let proxy = tokio::task::spawn_blocking(move || gateway.add_proxy(mac, command.name))
        .await
        .map_err(proxy_task_error)?
        .map_err(|error| proxy_error(mac, error))?;
    Ok((StatusCode::CREATED, Json(proxy)))
}

async fn list_proxies(
    State(gateway): State<Arc<Gateway>>,
) -> Result<Json<Vec<ProxyDevice>>, ApiError> {
    tokio::task::spawn_blocking(move || gateway.list_proxies())
        .await
        .map(Json)
        .map_err(proxy_task_error)
}

async fn remove_proxy(
    State(gateway): State<Arc<Gateway>>,
    ApiPath(mac): ApiPath<MacAddress>,
) -> Result<Json<ProxyDevice>, ApiError> {
    tokio::task::spawn_blocking(move || gateway.remove_proxy(mac))
        .await
        .map_err(proxy_task_error)?
        .map(Json)
        .map_err(|error| proxy_error(mac, error))
}

async fn get_proxy_value(
    State(gateway): State<Arc<Gateway>>,
    ApiPath((mac, role_path)): ApiPath<(MacAddress, String)>,
) -> Result<Json<ProxyObject>, ApiError> {
    gateway
        .get_proxy_value(mac, &role_path)
        .await
        .map(Json)
        .map_err(|error| proxy_error(mac, error))
}

async fn set_proxy_value(
    State(gateway): State<Arc<Gateway>>,
    ApiPath((mac, role_path)): ApiPath<(MacAddress, String)>,
    Json(setting): Json<SetProxyValue>,
) -> Result<Json<ProxyObject>, ApiError> {
    gateway
        .set_proxy_value(mac, &role_path, setting.value)
        .await
        .map(Json)
        .map_err(|error| proxy_error(mac, error))
}

async fn show_proxy(
    State(gateway): State<Arc<Gateway>>,
    ApiPath(mac): ApiPath<MacAddress>,
) -> Result<Json<ProxyTree>, ApiError> {
    gateway
        .show_proxy(mac)
        .await
        .map(Json)
        .map_err(|error| proxy_error(mac, error))
}

fn proxy_task_error(error: tokio::task::JoinError) -> ApiError {
    eprintln!("Proxy Device task failed: {error}");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(ControlApiError {
            error: "Proxy Device operation failed".to_owned(),
        }),
    )
}

fn proxy_error(mac: MacAddress, error: ProxyError) -> ApiError {
    let (status, error) = match error {
        ProxyError::UnknownMac => (
            StatusCode::NOT_FOUND,
            format!("unknown MAC {mac}. Run ocagw scan first."),
        ),
        ProxyError::AlreadySetUp => (
            StatusCode::CONFLICT,
            format!("Native Device {mac} is already set up"),
        ),
        ProxyError::StaticIpv4InProgress => (
            StatusCode::CONFLICT,
            "a static IPv4 change is in progress for this MAC or Endpoint".to_owned(),
        ),
        ProxyError::NotSetUp => (
            StatusCode::NOT_FOUND,
            format!("no Proxy Device is set up for {mac}"),
        ),
        ProxyError::NotControllable(model) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("{model} ({mac}) is not controllable"),
        ),
        ProxyError::NoDeviceProfile(model) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("no Device Profile for {model} ({mac})"),
        ),
        ProxyError::ExplicitProfileRequired(model) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            format!(
                "Device Profile for {model} cannot be verified on the wire. Set up by Endpoint with an explicit profile."
            ),
        ),
        ProxyError::InvalidName(detail) => (StatusCode::UNPROCESSABLE_ENTITY, detail.to_owned()),
        ProxyError::NoAvailablePort { first, last } => (
            StatusCode::SERVICE_UNAVAILABLE,
            format!("no Proxy Device port available in {first}–{last}"),
        ),
        ProxyError::StoredPortOccupied(port) => (
            StatusCode::SERVICE_UNAVAILABLE,
            format!("port {port} is already in use for Proxy Device {mac}"),
        ),
        ProxyError::ShuttingDown => (
            StatusCode::SERVICE_UNAVAILABLE,
            "the Gateway is shutting down".to_owned(),
        ),
        ProxyError::NotPresented(detail) => (
            StatusCode::SERVICE_UNAVAILABLE,
            format!("Proxy Device for {mac} is not presented: {detail}"),
        ),
        ProxyError::UnknownRolePath(path) => (
            StatusCode::NOT_FOUND,
            format!("unknown role path for a live value: {path:?}"),
        ),
        ProxyError::InvalidValue(detail) => (StatusCode::UNPROCESSABLE_ENTITY, detail),
        ProxyError::Write(error) => (
            StatusCode::BAD_GATEWAY,
            format!("could not confirm a write to Native Device {mac}: {error}"),
        ),
        ProxyError::Read(error) => {
            eprintln!("Reading a property from Native Device {mac} failed: {error:?}");
            (
                StatusCode::BAD_GATEWAY,
                format!("could not read a live value from Native Device {mac}: {error}"),
            )
        }
        ProxyError::Runtime(error) => {
            eprintln!("Proxy Device for {mac} failed: {error}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Proxy Device operation failed".to_owned(),
            )
        }
        ProxyError::Config(error) => {
            eprintln!("Saving Proxy Device setup for {mac} failed: {error}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not save Proxy Device setup".to_owned(),
            )
        }
    };
    (status, Json(ControlApiError { error }))
}

async fn set_static_ipv4(
    State(gateway): State<Arc<Gateway>>,
    ApiPath(mac): ApiPath<MacAddress>,
    Json(request): Json<StaticIpv4Request>,
) -> Result<Json<StaticIpv4Result>, (StatusCode, Json<ControlApiError>)> {
    let endpoint = gateway
        .set_native_static_ipv4(mac, request.address, request.netmask)
        .await
        .map_err(|error| {
            let status = match &error {
                NativeCommandError::UnknownMac => StatusCode::NOT_FOUND,
                NativeCommandError::RediscoveryBackoff => StatusCode::GATEWAY_TIMEOUT,
                NativeCommandError::Transport(error) => match error.kind() {
                    io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported => {
                        StatusCode::UNPROCESSABLE_ENTITY
                    }
                    io::ErrorKind::TimedOut => StatusCode::GATEWAY_TIMEOUT,
                    io::ErrorKind::NotFound => StatusCode::NOT_FOUND,
                    io::ErrorKind::AddrInUse => StatusCode::CONFLICT,
                    _ => StatusCode::BAD_GATEWAY,
                },
            };
            (
                status,
                Json(ControlApiError {
                    error: format!("static IPv4 for Native Device {mac}: {error}"),
                }),
            )
        })?;
    Ok(Json(StaticIpv4Result {
        endpoint: endpoint.to_string(),
    }))
}

async fn send_native(
    State(gateway): State<Arc<Gateway>>,
    ApiPath(mac): ApiPath<MacAddress>,
    Json(command): Json<NativeCommand>,
) -> Result<Json<NativeCommandResult>, (StatusCode, Json<ControlApiError>)> {
    let reply = gateway
        .send_native(mac, &command.request)
        .await
        .map_err(|error| {
            let (status, error) = match error {
                NativeCommandError::UnknownMac => (
                    StatusCode::NOT_FOUND,
                    format!("unknown MAC {mac}. Run ocagw scan first."),
                ),
                NativeCommandError::RediscoveryBackoff => (
                    StatusCode::GATEWAY_TIMEOUT,
                    "Native Device unavailable. Address rediscovery is backed off.".to_owned(),
                ),
                NativeCommandError::Transport(error) if error.kind() == io::ErrorKind::TimedOut => {
                    (
                        StatusCode::GATEWAY_TIMEOUT,
                        "Native command timed out".to_owned(),
                    )
                }
                NativeCommandError::Transport(error)
                    if error.kind() == io::ErrorKind::InvalidInput =>
                {
                    (StatusCode::UNPROCESSABLE_ENTITY, error.to_string())
                }
                NativeCommandError::Transport(error) => {
                    eprintln!("Native command to {mac} failed: {error}");
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "Native command failed".to_owned(),
                    )
                }
            };
            (status, Json(ControlApiError { error }))
        })?;
    Ok(Json(NativeCommandResult {
        request: command.request,
        reply,
        bypasses_cache: true,
        bypasses_confirmation: true,
    }))
}

async fn openapi() -> impl axum::response::IntoResponse {
    (
        [(header::CONTENT_TYPE, "application/json")],
        include_str!("../../openapi.json"),
    )
}
