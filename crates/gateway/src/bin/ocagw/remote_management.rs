use std::{net::IpAddr, time::Duration};

use gateway::startup::StartupOptions;
use serde_json::{Value, json};
use ureq::{Agent, http::uri::Authority};

use super::{CliError, DaemonOperation, StartupArgs, authorized, response_body};

pub(super) fn run(
    address: &str,
    token: &str,
    operation: DaemonOperation,
) -> Result<Value, CliError> {
    let invalid_address = || CliError {
        code: 2,
        message: "Enter a management hostname or IP address, with an optional port.".to_owned(),
    };
    let address: Authority = address.parse().map_err(|_| invalid_address())?;
    if address.as_str().contains('@') {
        return Err(invalid_address());
    }
    let port = match address.port_u16() {
        Some(0) => return Err(invalid_address()),
        Some(port) => port,
        None if address.as_str() == address.host() => 8081,
        None => return Err(invalid_address()),
    };
    if !address
        .host()
        .trim_matches(['[', ']'])
        .parse::<IpAddr>()
        .is_ok_and(|ip| ip.to_canonical().is_loopback())
        && !address.host().eq_ignore_ascii_case("localhost")
    {
        eprintln!(
            "ocagw: warning: sending the Gateway bearer token to {}:{port} over cleartext HTTP",
            address.host()
        );
    }

    let remote = RemoteManagement {
        base: format!("http://{}:{port}/management", address.host()),
        token,
        client: Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(65)))
            .http_status_as_error(false)
            .build()
            .into(),
    };
    match operation {
        DaemonOperation::Start(options) => remote.post("start", startup_form(options)?),
        DaemonOperation::Settings(options) => remote.post("settings", startup_form(options)?),
        DaemonOperation::Status => remote.get("status"),
        DaemonOperation::Stop { expected_instance } => {
            remote.confirm("stop", expected_instance, json!({}))
        }
        DaemonOperation::Restart {
            options,
            expected_instance,
        } => remote.confirm("restart", expected_instance, startup_form(options)?),
    }
}

fn startup_form(args: StartupArgs) -> Result<Value, CliError> {
    let save = args.save_defaults;
    let options: StartupOptions = args.into();
    let mut form = serde_json::to_value(options)?;
    form["save_defaults"] = Value::Bool(save);
    Ok(form)
}

struct RemoteManagement<'a> {
    base: String,
    token: &'a str,
    client: Agent,
}

impl RemoteManagement<'_> {
    fn get(&self, operation: &str) -> Result<Value, CliError> {
        let response = authorized(
            self.client.get(format!("{}/{operation}", self.base)),
            Some(self.token),
        )
        .call()?;
        Ok(response_body(response)?.read_json()?)
    }

    fn post(&self, operation: &str, form: Value) -> Result<Value, CliError> {
        let response = authorized(
            self.client.post(format!("{}/{operation}", self.base)),
            Some(self.token),
        )
        .send_json(form)?;
        Ok(response_body(response)?.read_json()?)
    }

    fn confirm(
        &self,
        operation: &str,
        expected_instance: Option<String>,
        mut form: Value,
    ) -> Result<Value, CliError> {
        let status = self.get("status")?;
        if expected_instance.is_none() && status["status"] == "stopped" {
            return if operation == "stop" {
                Ok(status)
            } else {
                self.post("start", form)
            };
        }

        let instance = expected_instance
            .or_else(|| status["instance"].as_str().map(str::to_owned))
            .ok_or_else(|| CliError {
                code: 2,
                message: "The running Gateway is managed by another process.".to_owned(),
            })?;
        form["confirmed"] = Value::Bool(true);
        form["expected_instance"] = instance.into();
        self.post(operation, form)
    }
}
