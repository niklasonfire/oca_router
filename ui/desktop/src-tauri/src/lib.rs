pub mod discovery;

use std::str::FromStr;
use std::time::Duration;

use serde::Serialize;
use ureq::Agent;
use ureq::http::{HeaderValue, Method, header, uri::Authority};

#[derive(Clone)]
pub struct Gateway {
    host: String,
    address: String,
    authorization: HeaderValue,
    client: Agent,
}

#[derive(Serialize)]
pub struct ApiResponse {
    pub status: u16,
    pub body: String,
}

impl Gateway {
    pub fn new(address: &str, token: &str) -> Result<Self, String> {
        Self::at(address, token, 8080, Duration::from_secs(8))
    }

    pub fn management(address: &str, token: &str) -> Result<Self, String> {
        Self::at(address, token, 8081, Duration::from_secs(65))
    }

    fn at(
        address: &str,
        token: &str,
        default_port: u16,
        timeout: Duration,
    ) -> Result<Self, String> {
        let address = address.trim();
        let authority = address.strip_prefix("http://").unwrap_or(address);
        let authority = authority.strip_suffix('/').unwrap_or(authority);
        let invalid_address =
            || "Enter a Gateway hostname or IP address, with an optional port.".to_owned();
        if authority.contains('@') {
            return Err(invalid_address());
        }

        let authority = Authority::from_str(authority).map_err(|_| invalid_address())?;
        let port = match authority.port_u16() {
            Some(0) => return Err(invalid_address()),
            Some(port) => port,
            None if authority.as_str() == authority.host() => default_port,
            None => return Err(invalid_address()),
        };
        let host = authority.host().to_owned();
        let address = format!("{host}:{port}");
        let target =
            tauri::Url::parse(&format!("http://{address}")).map_err(|_| invalid_address())?;
        if !target.has_host() {
            return Err(invalid_address());
        }

        let token = token.trim();
        if token.is_empty() {
            return Err("Enter the Gateway token.".to_owned());
        }
        let mut authorization = HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| "Enter a valid Gateway token.".to_owned())?;
        authorization.set_sensitive(true);
        Ok(Self {
            host,
            address,
            authorization,
            client: client(timeout),
        })
    }

    pub fn address(&self) -> &str {
        &self.address
    }

    pub fn control_at(&self, port: u16) -> Self {
        Self {
            host: self.host.clone(),
            address: format!("{}:{port}", self.host),
            authorization: self.authorization.clone(),
            client: client(Duration::from_secs(8)),
        }
    }

    pub fn proxies(&self) -> Result<ApiResponse, String> {
        self.control_request("GET", "/proxies", None)
    }

    pub fn control_request(
        &self,
        method: &str,
        path: &str,
        body: Option<&str>,
    ) -> Result<ApiResponse, String> {
        let by_mac = path.strip_prefix("/proxies/").is_some_and(|mac| {
            let mac = mac.replace("%3A", ":").replace("%3a", ":");
            let octets: Vec<_> = mac.split(':').collect();
            let hex = |part: &str| part.bytes().all(|byte| byte.is_ascii_hexdigit());
            match octets.as_slice() {
                [compact] => compact.len() == 12 && hex(compact),
                octets => {
                    octets.len() == 6 && octets.iter().all(|part| part.len() == 2 && hex(part))
                }
            }
        });
        match (method, path, body) {
            ("GET", "/proxies", None) => self.send(Method::GET, path, None),
            ("POST", "/scan", None) => self.send(Method::POST, path, None),
            ("POST", "/proxies", Some(body)) => self.send(Method::POST, path, Some(body)),
            ("POST", _, Some(body)) if by_mac => self.send(Method::POST, path, Some(body)),
            ("DELETE", _, None) if by_mac => self.send(Method::DELETE, path, None),
            _ => Err("This Control API operation is unavailable in the desktop app.".to_owned()),
        }
    }

    pub fn management_request(
        &self,
        operation: &str,
        body: Option<&serde_json::Value>,
    ) -> Result<serde_json::Value, String> {
        let path = match operation {
            "status" => "/management/status",
            "settings" => "/management/settings",
            "start" => "/management/start",
            "stop" => "/management/stop",
            "restart" => "/management/restart",
            _ => return Err("Unknown Gateway lifecycle action.".to_owned()),
        };
        let body = body.map(serde_json::Value::to_string);
        let method = if body.is_some() {
            Method::POST
        } else {
            Method::GET
        };
        let response = self.send(method, path, body.as_deref())?;
        let details = serde_json::from_str::<serde_json::Value>(&response.body).ok();
        match response.status {
            200 => {
                details.ok_or_else(|| "The management service returned invalid JSON.".to_owned())
            }
            401 => Err("The Gateway rejected the token.".to_owned()),
            status => Err(details
                .as_ref()
                .and_then(|json| json["error"].as_str())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("The management service returned HTTP {status}."))),
        }
    }

    fn send(&self, method: Method, path: &str, body: Option<&str>) -> Result<ApiResponse, String> {
        use ureq::http::Request;
        let mut request = Request::builder()
            .method(method)
            .uri(format!("http://{}{path}", self.address))
            .header(header::AUTHORIZATION, self.authorization.clone());
        if body.is_some() {
            request = request.header(header::CONTENT_TYPE, "application/json");
        }
        let request = request
            .body(body.unwrap_or(""))
            .map_err(|_| "The Gateway request is invalid.".to_owned())?;
        let mut response = self
            .client
            .run(request)
            .map_err(|_| format!("Could not reach the Gateway at {}.", self.address))?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(|_| "Could not read the Gateway response.".to_owned())?;
        Ok(ApiResponse { status, body })
    }
}

fn client(timeout: Duration) -> Agent {
    Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(timeout))
        .build()
        .into()
}
