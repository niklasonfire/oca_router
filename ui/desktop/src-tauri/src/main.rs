use std::{net::SocketAddr, sync::Mutex};

use oca_router_desktop::{
    ApiResponse, Gateway,
    discovery::{DiscoveredGateway, Discovery},
};
use serde::Serialize;
use serde_json::Value;
use tauri::{Manager, State, WindowEvent, async_runtime};

#[derive(Default)]
struct WindowSession {
    selection: Option<Selection>,
    generation: u64,
}

struct Selection {
    manager: Option<Gateway>,
    control: Option<Gateway>,
    status: Option<Value>,
    manager_identity: Option<String>,
    error: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionInfo {
    id: u64,
    address: String,
    control_address: Option<String>,
    managed: bool,
    manager_status: Option<Value>,
    error: Option<String>,
}

impl Selection {
    fn info(&self, id: u64) -> SessionInfo {
        let control_address = self
            .control
            .as_ref()
            .map(|gateway| gateway.address().to_owned());
        let address = self
            .manager
            .as_ref()
            .map(|manager| manager.address().to_owned())
            .or_else(|| control_address.clone())
            .unwrap_or_default();
        SessionInfo {
            id,
            address,
            control_address,
            managed: self.manager.is_some(),
            manager_status: self.status.clone(),
            error: self.error.clone(),
        }
    }
}

impl WindowSession {
    fn disconnect(&mut self) -> u64 {
        self.selection = None;
        self.generation += 1;
        self.generation
    }

    fn install(&mut self, generation: u64, selection: Selection) -> Result<SessionInfo, String> {
        if self.generation != generation {
            return Err("The Gateway selection changed.".to_owned());
        }
        let info = selection.info(generation);
        self.selection = Some(selection);
        Ok(info)
    }

    fn selected(&self, id: u64) -> Result<&Selection, String> {
        self.selection
            .as_ref()
            .filter(|_| self.generation == id)
            .ok_or_else(|| "The Gateway selection changed.".to_owned())
    }
}

fn probe(gateway: &Gateway) -> Result<(), String> {
    let response = gateway.proxies()?;
    match response.status {
        200 if serde_json::from_str::<Vec<Value>>(&response.body).is_ok() => Ok(()),
        200 => Err("The Gateway did not return a Proxy Device overview.".to_owned()),
        401 => Err("The Gateway rejected the token.".to_owned()),
        status => Err(format!("The Control API returned HTTP {status}.")),
    }
}

fn manager_status(manager: &Gateway, expected_identity: Option<&str>) -> Result<Value, String> {
    let status = manager.management_request("status", None)?;
    if expected_identity.is_some_and(|expected| status["identity"]["id"].as_str() != Some(expected))
    {
        return Err(
            "The Gateway at this address does not match the selected server identity.".to_owned(),
        );
    }
    Ok(status)
}

fn resolve_managed(manager: Gateway, expected_identity: Option<&str>) -> Result<Selection, String> {
    let status = manager_status(&manager, expected_identity)?;
    let resolved = match status["status"].as_str() {
        Some("stopped") => Ok(None),
        Some("unavailable") => Err(status["error"]
            .as_str()
            .unwrap_or("Gateway state unavailable.")
            .to_owned()),
        Some("running") => resolve_control(&manager, &status).map(Some),
        _ => {
            return Err(
                "The management service did not report a Gateway lifecycle status.".to_owned(),
            );
        }
    };
    let (control, error) = match resolved {
        Ok(control) => (control, None),
        Err(error) => (None, Some(error)),
    };
    Ok(Selection {
        manager: Some(manager),
        control,
        manager_identity: status["identity"]["id"].as_str().map(str::to_owned),
        status: Some(status),
        error,
    })
}

fn resolve_control(manager: &Gateway, status: &Value) -> Result<Gateway, String> {
    if status["settings"]["expose_lan"].as_bool() == Some(false) {
        return Err("The Gateway is running. Enable Control API LAN access and restart it to manage devices from FOH.".to_owned());
    }
    let port = status["address"]
        .as_str()
        .and_then(|address| address.parse::<SocketAddr>().ok())
        .map(|address| address.port())
        .filter(|port| *port != 0)
        .ok_or_else(|| "The running Gateway did not report its Control API port.".to_owned())?;
    let gateway = manager.control_at(port);
    probe(&gateway)?;
    Ok(gateway)
}

#[tauri::command]
async fn connect_gateway(
    address: String,
    token: String,
    session: State<'_, Mutex<WindowSession>>,
) -> Result<SessionInfo, String> {
    let gateway = Gateway::new(&address, &token)?;
    let generation = session.lock().unwrap().disconnect();

    let selection = async_runtime::spawn_blocking(move || {
        probe(&gateway)?;
        Ok::<_, String>(Selection {
            manager: None,
            control: Some(gateway),
            status: None,
            manager_identity: None,
            error: None,
        })
    })
    .await
    .map_err(|_| "Could not check the Gateway connection.".to_owned())??;
    session.lock().unwrap().install(generation, selection)
}

#[tauri::command]
async fn connect_management(
    address: String,
    token: String,
    expected_identity: Option<String>,
    session: State<'_, Mutex<WindowSession>>,
) -> Result<SessionInfo, String> {
    let manager = Gateway::management(&address, &token)?;
    let generation = session.lock().unwrap().disconnect();
    let selection = async_runtime::spawn_blocking(move || {
        resolve_managed(manager, expected_identity.as_deref())
    })
    .await
    .map_err(|_| "Could not check the management connection.".to_owned())??;
    session.lock().unwrap().install(generation, selection)
}

#[tauri::command]
fn disconnect_gateway(session: State<'_, Mutex<WindowSession>>) {
    session.lock().unwrap().disconnect();
}

#[tauri::command]
fn gateway_selection(session: State<'_, Mutex<WindowSession>>) -> Option<SessionInfo> {
    let session = session.lock().unwrap();
    session
        .selection
        .as_ref()
        .map(|selection| selection.info(session.generation))
}

#[tauri::command]
async fn gateway_control(
    id: u64,
    method: String,
    path: String,
    body: Option<String>,
    session: State<'_, Mutex<WindowSession>>,
) -> Result<ApiResponse, String> {
    let gateway = session
        .lock()
        .unwrap()
        .selected(id)?
        .control
        .clone()
        .ok_or_else(|| "The Control API is unavailable.".to_owned())?;
    async_runtime::spawn_blocking(move || gateway.control_request(&method, &path, body.as_deref()))
        .await
        .map_err(|_| "Could not send the Control API request.".to_owned())?
}

#[tauri::command]
async fn management_settings(
    id: u64,
    session: State<'_, Mutex<WindowSession>>,
) -> Result<Value, String> {
    let manager = session
        .lock()
        .unwrap()
        .selected(id)?
        .manager
        .clone()
        .ok_or_else(|| "Connect to the Gateway management service first.".to_owned())?;
    async_runtime::spawn_blocking(move || manager.management_request("settings", None))
        .await
        .map_err(|_| "Could not read the Gateway startup options.".to_owned())?
}

#[tauri::command]
async fn management_action(
    id: u64,
    action: String,
    options: Option<Value>,
    session: State<'_, Mutex<WindowSession>>,
) -> Result<SessionInfo, String> {
    if !matches!(action.as_str(), "status" | "start" | "stop" | "restart") {
        return Err("Unknown Gateway lifecycle action.".to_owned());
    }
    let (manager, generation, expected_identity) = {
        let mut session = session.lock().unwrap();
        let selection = session.selected(id)?;
        let manager = selection
            .manager
            .clone()
            .ok_or_else(|| "Connect to the Gateway management service first.".to_owned())?;
        let expected_identity = selection.manager_identity.clone();
        // Invalidate staged device operations before the daemon or its port changes.
        session.generation += 1;
        if let Some(selection) = &mut session.selection {
            selection.control = None;
        }
        (manager, session.generation, expected_identity)
    };

    let selection = async_runtime::spawn_blocking(move || {
        let action_error = if action == "status" {
            None
        } else {
            let options = options.unwrap_or_else(|| serde_json::json!({}));
            let checked = match expected_identity.as_deref() {
                Some(identity) => manager_status(&manager, Some(identity)).map(|_| ()),
                None => Ok(()),
            };
            checked
                .and_then(|()| manager.management_request(&action, Some(&options)))
                .err()
        };
        let mut selection = resolve_managed(manager.clone(), expected_identity.as_deref())
            .unwrap_or_else(|error| Selection {
                manager: Some(manager),
                control: None,
                status: None,
                manager_identity: expected_identity,
                error: Some(error),
            });
        if let Some(error) = action_error {
            selection.error = Some(error);
        }
        selection
    })
    .await
    .map_err(|_| "Could not read the Gateway lifecycle result.".to_owned())?;
    session.lock().unwrap().install(generation, selection)
}

#[tauri::command]
fn discover_gateway_servers(
    state: State<'_, Mutex<Option<Discovery>>>,
) -> Result<Vec<DiscoveredGateway>, String> {
    let mut discovery = state.lock().unwrap();
    if let Some(discovery) = discovery.as_ref() {
        return Ok(discovery.snapshot());
    }
    let browser = Discovery::new().map_err(|error| error.to_string())?;
    let servers = browser.snapshot();
    *discovery = Some(browser);
    Ok(servers)
}

fn main() {
    tauri::Builder::default()
        .manage(Mutex::new(None::<Discovery>))
        .manage(Mutex::new(WindowSession::default()))
        .on_window_event(|window, event| {
            if window.label() == "main" && matches!(event, WindowEvent::Destroyed) {
                disconnect_gateway(window.state());
            }
        })
        .invoke_handler(tauri::generate_handler![
            connect_gateway,
            connect_management,
            discover_gateway_servers,
            disconnect_gateway,
            gateway_selection,
            gateway_control,
            management_settings,
            management_action,
        ])
        .run(tauri::generate_context!())
        .expect("failed to run OCA Router");
}
