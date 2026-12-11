use std::sync::Mutex;

use oca_router_desktop::{Gateway, OverviewResponse};
use tauri::{Manager, State, WindowEvent, async_runtime};

#[derive(Default)]
struct WindowSession {
    gateway: Option<Gateway>,
    generation: u64,
}

impl WindowSession {
    fn disconnect(&mut self) {
        self.gateway = None;
        self.generation += 1;
    }
}

#[tauri::command]
async fn connect_gateway(
    address: String,
    token: String,
    session: State<'_, Mutex<WindowSession>>,
) -> Result<String, String> {
    let gateway = Gateway::new(&address, &token)?;
    let generation = {
        let mut session = session.lock().unwrap();
        session.disconnect();
        session.generation
    };

    let gateway = async_runtime::spawn_blocking(move || {
        let response = gateway.proxies()?;
        match response.status {
            200 if serde_json::from_str::<Vec<serde_json::Value>>(&response.body).is_ok() => {
                Ok(gateway)
            }
            200 => Err("The Gateway did not return a Proxy Device overview.".to_owned()),
            401 => Err("The Gateway rejected the token.".to_owned()),
            status => Err(format!("The Control API returned HTTP {status}.")),
        }
    })
    .await
    .map_err(|_| "Could not check the Gateway connection.".to_owned())??;

    let mut session = session.lock().unwrap();
    if session.generation != generation {
        return Err("The Gateway connection attempt was replaced.".to_owned());
    }
    let address = gateway.address().to_owned();
    session.gateway = Some(gateway);
    Ok(address)
}

#[tauri::command]
fn disconnect_gateway(session: State<'_, Mutex<WindowSession>>) {
    session.lock().unwrap().disconnect();
}

#[tauri::command]
fn gateway_address(session: State<'_, Mutex<WindowSession>>) -> Option<String> {
    session
        .lock()
        .unwrap()
        .gateway
        .as_ref()
        .map(|gateway| gateway.address().to_owned())
}

#[tauri::command]
async fn gateway_proxies(
    session: State<'_, Mutex<WindowSession>>,
) -> Result<OverviewResponse, String> {
    let gateway = session
        .lock()
        .unwrap()
        .gateway
        .clone()
        .ok_or_else(|| "Connect to a Gateway first.".to_owned())?;
    async_runtime::spawn_blocking(move || gateway.proxies())
        .await
        .map_err(|_| "Could not load the Gateway overview.".to_owned())?
}

fn main() {
    tauri::Builder::default()
        .manage(Mutex::new(WindowSession::default()))
        .on_window_event(|window, event| {
            if window.label() == "main" && matches!(event, WindowEvent::Destroyed) {
                disconnect_gateway(window.state());
            }
        })
        .invoke_handler(tauri::generate_handler![
            connect_gateway,
            disconnect_gateway,
            gateway_address,
            gateway_proxies,
        ])
        .run(tauri::generate_context!())
        .expect("failed to run OCA Router");
}
