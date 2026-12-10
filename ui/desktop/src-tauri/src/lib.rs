use std::str::FromStr;
use std::time::Duration;

use serde::Serialize;
use ureq::Agent;
use ureq::http::{HeaderValue, header, uri::Authority};

#[derive(Clone)]
pub struct Gateway {
    address: String,
    authorization: HeaderValue,
    client: Agent,
}

#[derive(Serialize)]
pub struct OverviewResponse {
    pub status: u16,
    pub body: String,
}

impl Gateway {
    pub fn new(address: &str, token: &str) -> Result<Self, String> {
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
            None if authority.as_str() == authority.host() => 8080,
            None => return Err(invalid_address()),
        };
        let address = format!("{}:{port}", authority.host());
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
        let client = Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(8)))
            .build()
            .into();

        Ok(Self {
            address,
            authorization,
            client,
        })
    }

    pub fn address(&self) -> &str {
        &self.address
    }

    pub fn proxies(&self) -> Result<OverviewResponse, String> {
        let mut response = self
            .client
            .get(format!("http://{}/proxies", self.address))
            .header(header::AUTHORIZATION, self.authorization.clone())
            .call()
            .map_err(|_| "Could not reach the Control API at the Gateway address.".to_owned())?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(|_| "Could not read the Gateway response.".to_owned())?;
        Ok(OverviewResponse { status, body })
    }
}
