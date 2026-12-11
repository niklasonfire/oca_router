use std::{
    io,
    net::{Ipv4Addr, SocketAddr},
    sync::{Arc, RwLock},
};

use axum::{
    Json, Router,
    extract::{Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;

use gateway::startup::StartupOptions;

use super::lifecycle::{DaemonStatus, LocalGateway, ReadyGateway};

#[derive(Clone)]
struct ManagementPage {
    gateway: Arc<RwLock<LocalGateway>>,
    listener: SocketAddr,
}

impl ManagementPage {
    fn gateway(&self) -> LocalGateway {
        self.gateway
            .read()
            .expect("management state poisoned")
            .clone()
    }

    fn overview(&self, address: SocketAddr) -> String {
        format!("http://{address}/ui/?manage={}", self.listener.port())
    }

    fn follow(&self, gateway: &ReadyGateway) {
        self.gateway
            .write()
            .expect("management state poisoned")
            .follow(gateway.address);
    }

    fn response(&self, status: DaemonStatus) -> Response {
        let overview = match &status {
            DaemonStatus::Running { gateway } => Some(self.overview(gateway.address)),
            DaemonStatus::Stopped => None,
        };
        match serde_json::to_value(status) {
            Ok(mut value) => {
                if let Some(overview) = overview {
                    value["overview"] = overview.into();
                }
                Json(value).into_response()
            }
            Err(error) => error_response(io::Error::other(error)),
        }
    }
}

#[tokio::main(flavor = "current_thread")]
pub(super) async fn serve(
    gateway: LocalGateway,
    open: impl FnOnce(&str) -> io::Result<()>,
) -> io::Result<()> {
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let state = ManagementPage {
        gateway: Arc::new(RwLock::new(gateway)),
        listener: listener.local_addr()?,
    };
    let url = match state.gateway().running() {
        Some(gateway) => state.overview(gateway.address),
        None => format!("http://{}/", state.listener),
    };
    open(&url)?;
    let app = Router::new()
        .route("/", get(page))
        .route("/settings", get(settings))
        .route("/status", get(status))
        .route("/start", post(start))
        .route("/stop", post(stop))
        .route("/restart", post(restart))
        .with_state(state.clone())
        .layer(middleware::from_fn_with_state(state, require_local_browser));
    axum::serve(listener, app).await
}

async fn require_local_browser(
    State(state): State<ManagementPage>,
    request: Request,
    next: Next,
) -> Response {
    let authority = state.listener.to_string();
    if single_header(request.headers(), header::HOST) != Some(authority.as_str())
        || request
            .uri()
            .authority()
            .is_some_and(|host| host.as_str() != authority)
    {
        return StatusCode::MISDIRECTED_REQUEST.into_response();
    }
    if request.method() == axum::http::Method::POST
        && single_header(request.headers(), header::ORIGIN)
            != Some(format!("http://{authority}").as_str())
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    next.run(request).await
}

fn single_header(headers: &HeaderMap, name: header::HeaderName) -> Option<&str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

async fn page() -> impl IntoResponse {
    (
        [
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'",
            ),
            (header::CACHE_CONTROL, "no-store"),
        ],
        Html(include_str!("startup.html")),
    )
}

async fn settings(State(state): State<ManagementPage>) -> Response {
    match tokio::task::spawn_blocking(move || {
        let gateway = state.gateway();
        let settings = gateway.settings(StartupOptions::default())?;
        let mut details = serde_json::to_value(&settings)?;
        details["address"] = serde_json::to_value(settings.address())?;
        details["linus64_scan_supported"] = gateway.supports_linus64_scan_subnet().into();
        Ok::<_, io::Error>(details)
    })
    .await
    {
        Ok(Ok(details)) => Json(details).into_response(),
        Ok(Err(error)) => error_response(error),
        Err(error) => error_response(io::Error::other(error)),
    }
}

async fn status(State(state): State<ManagementPage>) -> Response {
    let gateway = state.gateway();
    match tokio::task::spawn_blocking(move || gateway.status()).await {
        Ok(Ok(status)) => state.response(status),
        Ok(Err(error)) => error_response(error),
        Err(error) => error_response(io::Error::other(error)),
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct StartForm {
    options: StartupOptions,
    save_defaults: bool,
}

#[derive(Deserialize)]
struct StopForm {
    expected_instance: String,
}

#[derive(Deserialize)]
struct RestartForm {
    expected_instance: String,
    #[serde(default)]
    options: StartupOptions,
    #[serde(default)]
    save_defaults: bool,
}

async fn start(State(state): State<ManagementPage>, form: Option<Json<StartForm>>) -> Response {
    let form = form.map(|Json(form)| form).unwrap_or_default();
    let gateway = state.gateway();
    let result =
        tokio::task::spawn_blocking(move || gateway.start(form.options, form.save_defaults)).await;
    ready_response(state, result)
}

async fn stop(State(state): State<ManagementPage>, Json(form): Json<StopForm>) -> Response {
    let gateway = state.gateway();
    match tokio::task::spawn_blocking(move || gateway.stop(Some(&form.expected_instance))).await {
        Ok(Ok(status)) => state.response(status),
        Ok(Err(error)) => error_response(error),
        Err(error) => error_response(io::Error::other(error)),
    }
}

async fn restart(State(state): State<ManagementPage>, Json(form): Json<RestartForm>) -> Response {
    let gateway = state.gateway();
    let result = tokio::task::spawn_blocking(move || {
        gateway.restart(
            form.options,
            form.save_defaults,
            super::lifecycle::RestartTarget::Instance(&form.expected_instance),
        )
    })
    .await;
    ready_response(state, result)
}

fn ready_response(
    state: ManagementPage,
    result: Result<io::Result<ReadyGateway>, tokio::task::JoinError>,
) -> Response {
    match result {
        Ok(Ok(gateway)) => {
            state.follow(&gateway);
            state.response(DaemonStatus::Running { gateway })
        }
        Ok(Err(error)) => error_response(error),
        Err(error) => error_response(io::Error::other(error)),
    }
}

fn error_response(error: io::Error) -> Response {
    let status = match error.kind() {
        io::ErrorKind::AlreadyExists => StatusCode::CONFLICT,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (
        status,
        Json(gateway::ControlApiError {
            error: error.to_string(),
        }),
    )
        .into_response()
}
