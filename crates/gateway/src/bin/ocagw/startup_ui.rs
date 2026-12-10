use std::{io, net::Ipv4Addr};

use axum::{
    Json, Router,
    extract::{Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};

use gateway::startup::StartupOptions;
use serde::Deserialize;

use super::lifecycle::LocalGateway;

#[derive(Clone)]
struct StartupPage {
    gateway: LocalGateway,
    authority: String,
}

#[tokio::main(flavor = "current_thread")]
pub(super) async fn serve(
    gateway: LocalGateway,
    open: impl FnOnce(&str) -> io::Result<()>,
) -> io::Result<()> {
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let authority = listener.local_addr()?.to_string();
    let url = format!("http://{authority}/");
    open(&url)?;
    let state = StartupPage { gateway, authority };
    let app = Router::new()
        .route("/", get(page))
        .route("/settings", get(settings))
        .route("/start", post(start))
        .with_state(state.clone())
        .layer(middleware::from_fn_with_state(state, require_local_host));
    axum::serve(listener, app).await
}

async fn require_local_host(
    State(state): State<StartupPage>,
    request: Request,
    next: Next,
) -> Response {
    if single_header(request.headers(), header::HOST) != Some(state.authority.as_str())
        || request
            .uri()
            .authority()
            .is_some_and(|host| host.as_str() != state.authority)
    {
        return StatusCode::MISDIRECTED_REQUEST.into_response();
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

async fn settings(State(state): State<StartupPage>) -> Response {
    match tokio::task::spawn_blocking(move || {
        let settings = state.gateway.settings(StartupOptions::default())?;
        let mut details = serde_json::to_value(&settings)?;
        details["address"] = serde_json::to_value(settings.address())?;
        details["linus64_scan_supported"] = state.gateway.supports_linus64_scan_subnet().into();
        Ok::<_, io::Error>(details)
    })
    .await
    {
        Ok(Ok(details)) => Json(details).into_response(),
        Ok(Err(error)) => error_response(error),
        Err(error) => error_response(error),
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct StartForm {
    options: StartupOptions,
    save_defaults: bool,
}

async fn start(
    State(state): State<StartupPage>,
    headers: HeaderMap,
    form: Option<Json<StartForm>>,
) -> Response {
    let origin = format!("http://{}", state.authority);
    if single_header(&headers, header::ORIGIN) != Some(origin.as_str()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let form = form.map(|Json(form)| form).unwrap_or_default();
    let result =
        tokio::task::spawn_blocking(move || state.gateway.start(form.options, form.save_defaults))
            .await;
    match result {
        Ok(Ok(running)) => Json(serde_json::json!({
            "overview": format!("http://{}/ui/", running.address)
        }))
        .into_response(),
        Ok(Err(error)) => error_response(error),
        Err(error) => error_response(error),
    }
}

fn error_response(error: impl std::fmt::Display) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(gateway::ControlApiError {
            error: error.to_string(),
        }),
    )
        .into_response()
}
