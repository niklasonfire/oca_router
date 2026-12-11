#[path = "ocagw-manager/discovery.rs"]
mod discovery;

use std::{
    io,
    net::SocketAddrV4,
    path::PathBuf,
    process::{Command, Stdio},
    sync::{Arc, Mutex},
};

use axum::{
    Json, Router,
    extract::{Path, Request, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use clap::Parser;
use discovery::{Advertisement, GatewayIdentity};
use gateway::{
    ControlApiError, DEFAULT_CONFIG_DIR,
    token::{bearer_token_matches, load_or_create_control_api_token},
};
use serde::Deserialize;
use serde_json::Value;

#[derive(Parser)]
#[command(about = "Serve the opt-in Gateway daemon management API")]
struct Args {
    /// Address on which to serve the management API
    #[arg(
        long,
        required_unless_present = "init_token",
        conflicts_with = "init_token"
    )]
    listen: Option<SocketAddrV4>,
    /// Advertise this management service to FOH operators on the local network
    #[arg(long, env = "OCAGW_MANAGER_ADVERTISE", requires = "listen")]
    advertise: bool,
    /// Gateway server name shown to FOH operators
    #[arg(long, env = "OCAGW_MANAGER_NAME", requires = "listen")]
    server_name: Option<String>,
    /// Protected management state directory
    #[arg(long, default_value = DEFAULT_CONFIG_DIR)]
    config_dir: PathBuf,
    /// Create and print the Gateway token locally, without running a server
    #[arg(long)]
    init_token: bool,
    #[arg(long, default_value = "/usr/local/bin/ocagw", hide = true)]
    lifecycle_cli: PathBuf,
}

#[derive(Clone)]
struct Management {
    identity: GatewayIdentity,
    token: Arc<str>,
    lifecycle_cli: PathBuf,
    transitions: Arc<Mutex<()>>,
}

#[derive(Deserialize, Default, PartialEq)]
#[serde(default, deny_unknown_fields)]
struct StartupForm {
    config_dir: Option<PathBuf>,
    port: Option<u16>,
    expose_lan: Option<bool>,
    scan_targets: Option<Vec<SocketAddrV4>>,
    log_native_queue: Option<bool>,
    log_proxy_startup: Option<bool>,
    linus64_scan_subnet: Option<String>,
    save_defaults: bool,
    confirmed: bool,
    expected_instance: Option<String>,
    expect_stopped: bool,
}

impl StartupForm {
    fn confirms_target(&self, operation: &str) -> bool {
        let has_instance = self
            .expected_instance
            .as_deref()
            .is_some_and(|id| !id.is_empty());
        self.confirmed
            && match (has_instance, self.expect_stopped) {
                (true, false) => true,
                (false, true) => operation == "restart",
                _ => false,
            }
    }

    fn append_args(self, command: &mut Command) {
        if let Some(directory) = self.config_dir {
            command.arg("--config-dir").arg(directory);
        }
        if let Some(port) = self.port {
            command.arg("--port").arg(port.to_string());
        }
        if let Some(expose_lan) = self.expose_lan {
            command.arg(if expose_lan {
                "--expose-lan"
            } else {
                "--loopback-only"
            });
        }
        if let Some(targets) = self.scan_targets {
            if targets.is_empty() {
                command.arg("--clear-scan-targets");
            }
            for target in targets {
                command.arg("--scan-target").arg(target.to_string());
            }
        }
        if let Some(value) = self.log_native_queue {
            command.arg(format!("--log-native-queue={value}"));
        }
        if let Some(value) = self.log_proxy_startup {
            command.arg(format!("--log-proxy-startup={value}"));
        }
        if let Some(subnet) = self.linus64_scan_subnet {
            command.arg(format!("--linus64-scan-subnet={subnet}"));
        }
        if self.save_defaults {
            command.arg("--save-defaults");
        }
        if let Some(expected) = self.expected_instance {
            command.arg(format!("--expected-instance={expected}"));
        }
        if self.expect_stopped {
            command.arg("--expect-stopped");
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> io::Result<()> {
    let args = Args::parse();
    let token = load_or_create_control_api_token(&args.config_dir)?;
    let Some(address) = args.listen else {
        println!("{token}");
        return Ok(());
    };

    if args.advertise && address.ip().is_loopback() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Gateway discovery requires a management listener on the local network",
        ));
    }
    let identity = GatewayIdentity::load(&args.config_dir, args.server_name.as_deref())?;
    let listener = tokio::net::TcpListener::bind(address).await?;
    let bound_address = match listener.local_addr()? {
        std::net::SocketAddr::V4(address) => address,
        std::net::SocketAddr::V6(_) => unreachable!("a bound IPv4 listener remains IPv4"),
    };
    let _advertisement = if args.advertise {
        match Advertisement::start(bound_address, &identity) {
            Ok(advertisement) => Some(advertisement),
            Err(error) => {
                eprintln!("ocagw-manager: could not advertise Gateway discovery: {error}");
                None
            }
        }
    } else {
        None
    };
    let management = Management {
        identity,
        token: token.into(),
        lifecycle_cli: args.lifecycle_cli,
        transitions: Arc::new(Mutex::new(())),
    };
    let app = Router::new()
        .route("/management/{operation}", get(read).post(transition))
        .with_state(management.clone())
        .layer(middleware::from_fn_with_state(management, authenticate));
    if !address.ip().is_loopback() {
        eprintln!(
            "ocagw-manager: enable on trusted networks only. The Gateway token travels in cleartext HTTP."
        );
    }
    let shutdown = shutdown_signal()?;
    println!("Gateway management listening on {bound_address}");
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown)
        .await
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

async fn authenticate(
    State(management): State<Management>,
    request: Request,
    next: Next,
) -> Response {
    if bearer_token_matches(request.headers(), management.token.as_bytes()) {
        let mut response = next.run(request).await;
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("no-store"),
        );
        response
    } else {
        (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
            Json(ControlApiError {
                error: "a valid Gateway bearer token is required".to_owned(),
            }),
        )
            .into_response()
    }
}

async fn read(State(management): State<Management>, Path(operation): Path<String>) -> Response {
    match operation.as_str() {
        "status" => run(management, "status", None).await,
        "settings" => run(management, "settings", None).await,
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn transition(
    State(management): State<Management>,
    Path(operation): Path<String>,
    Json(form): Json<StartupForm>,
) -> Response {
    match operation.as_str() {
        "start" => run(management, "start", Some(form)).await,
        "stop" | "restart" if !form.confirms_target(&operation) => fail(
            StatusCode::CONFLICT,
            "Confirm this Gateway lifecycle action with the selected daemon state.".to_owned(),
        ),
        "stop"
            if (StartupForm {
                confirmed: true,
                expected_instance: form.expected_instance.clone(),
                ..StartupForm::default()
            }) != form =>
        {
            fail(
                StatusCode::UNPROCESSABLE_ENTITY,
                "A stop request does not accept startup options.".to_owned(),
            )
        }
        "stop" => run(management, "stop", Some(form)).await,
        "restart" => run(management, "restart", Some(form)).await,
        "settings" => run(management, "settings", Some(form)).await,
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn run(
    management: Management,
    operation: &'static str,
    form: Option<StartupForm>,
) -> Response {
    let identity = management.identity.clone();
    let result = tokio::task::spawn_blocking(move || {
        let _transition = management.transitions.lock().unwrap();
        let mut command = Command::new(&management.lifecycle_cli);
        command
            .args(["--json", "daemon", operation])
            .stdin(Stdio::null());
        if let Some(form) = form {
            form.append_args(&mut command);
        }
        let output = command.output().map_err(|error| {
            format!("Could not run the local Gateway lifecycle command: {error}")
        })?;
        if !output.status.success() {
            let error = String::from_utf8_lossy(&output.stderr);
            return Err(format!("ocagw daemon {operation} failed: {}", error.trim()));
        }
        let mut response = serde_json::from_slice::<Value>(&output.stdout).map_err(|error| {
            format!("The local Gateway lifecycle command returned invalid JSON: {error}")
        })?;
        if operation == "status" {
            let object = response
                .as_object_mut()
                .ok_or("The local Gateway status did not return an object.")?;
            object.insert(
                "identity".to_owned(),
                serde_json::json!(management.identity),
            );
        }
        Ok(response)
    })
    .await;
    match result {
        Ok(Ok(response)) => Json(response).into_response(),
        Ok(Err(error)) if operation == "status" => {
            Json(serde_json::json!({"status": "unavailable", "error": error, "identity": identity}))
                .into_response()
        }
        Ok(Err(message)) => fail(StatusCode::SERVICE_UNAVAILABLE, message),
        Err(error) => fail(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    }
}

fn fail(status: StatusCode, error: String) -> Response {
    (status, Json(ControlApiError { error })).into_response()
}
