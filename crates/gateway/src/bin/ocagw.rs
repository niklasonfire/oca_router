#[path = "ocagw/lifecycle.rs"]
mod lifecycle;
#[path = "ocagw/remote_management.rs"]
mod remote_management;
#[path = "ocagw/startup_ui.rs"]
mod startup_ui;
#[path = "ocagw/web_ui.rs"]
mod web_ui;

use std::{
    error::Error,
    io::{self, IsTerminal, Write},
    net::{Ipv4Addr, SocketAddr},
    path::PathBuf,
    process::ExitCode,
    time::Duration,
};

use clap::{CommandFactory, FromArgMatches, Parser, Subcommand, parser::ValueSource};
use gateway::{
    AddProxyByEndpoint, AddProxyDevice, ControlApiError, DEFAULT_CONFIG_DIR, NativeCommand,
    NativeCommandResult, SetProxyValue, StaticIpv4Request, StaticIpv4Result,
    read_control_api_token,
};
use gateway_core::{
    AdapterSettings, DeviceStatus, MacAddress, NativeDevice, PropertySetting, PropertyValue,
    ProxyDevice, ProxyObject, ProxyTree,
};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use ureq::{
    Agent, Body, RequestBuilder,
    http::{Response, StatusCode, header},
};

#[derive(Parser)]
#[command(about = "Manage the Gateway through the Control API")]
struct Args {
    /// Control API address
    #[arg(
        long,
        global = true,
        env = "OCAGW_ADDRESS",
        default_value = "127.0.0.1:8080",
        value_name = "IP:PORT"
    )]
    address: SocketAddr,
    /// Bearer token for the Control API
    #[arg(long, global = true, env = "OCAGW_TOKEN", hide_env_values = true)]
    token: Option<String>,
    #[arg(long, global = true, help = "Use JSON output, including on a terminal")]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Manage the local or remote Gateway daemon
    Daemon(DaemonArgs),
    /// Open the Gateway WebUI
    Ui {
        /// Development daemon configuration directory
        #[arg(long, value_name = "DIR")]
        config_dir: Option<PathBuf>,
        /// Keep local lifecycle controls available in headless mode
        #[arg(long)]
        serve: bool,
    },
    /// Manage the Control API bearer token
    #[command(subcommand)]
    Token(TokenOperation),
    /// Find Native Devices on the network
    Scan,
    /// Manage Proxy Devices
    #[command(subcommand)]
    Device(DeviceOperation),
    /// Send Native commands that bypass cache and confirmation
    #[command(subcommand)]
    Native(NativeOperation),
    /// Read a live value by role path
    Get {
        /// Native Device MAC address or exact Proxy Device name
        device: String,
        role_path: String,
    },
    /// Set a live value by role path and wait for confirmation
    Set {
        /// Native Device MAC address or exact Proxy Device name
        device: String,
        role_path: String,
        /// A number, Boolean, Switch position name, or a JSON object or array
        #[arg(allow_negative_numbers = true)]
        value: String,
    },
}

#[derive(clap::Args)]
struct DaemonArgs {
    /// Address of the independently enabled remote management service
    #[arg(long, global = true, value_name = "HOST[:PORT]")]
    management_address: Option<String>,
    #[command(subcommand)]
    operation: DaemonOperation,
}

#[derive(Subcommand)]
enum DaemonOperation {
    /// Start the local Gateway and wait for its Control API
    Start(StartupArgs),
    /// Stop the local Gateway and wait for shutdown
    Stop {
        #[command(flatten)]
        target: TargetConfig,
        /// Require that this Gateway instance is still running
        #[arg(long)]
        expected_instance: Option<String>,
    },
    /// Restart with last effective options and apply any supplied overrides
    Restart {
        #[command(flatten)]
        target: TargetConfig,
        #[command(flatten)]
        options: StartupArgs,
        /// Require that this Gateway instance is still running
        #[arg(long)]
        expected_instance: Option<String>,
        /// Require that no Gateway instance is running
        #[arg(long, conflicts_with = "expected_instance")]
        expect_stopped: bool,
    },
    /// Show the observed local Gateway state
    Status(TargetConfig),
    /// Inspect effective startup options and optionally save defaults
    Settings(StartupArgs),
}

#[derive(clap::Args)]
struct TargetConfig {
    /// Configuration directory of a directly launched Gateway
    #[arg(long, value_name = "DIR")]
    target_config_dir: Option<PathBuf>,
}

#[derive(clap::Args)]
struct StartupArgs {
    /// Gateway configuration directory
    #[arg(long, value_name = "DIR")]
    config_dir: Option<PathBuf>,
    /// Control API port (0 selects an available port)
    #[arg(long)]
    port: Option<u16>,
    /// Listen on all IPv4 interfaces and require bearer authentication
    #[arg(long, conflicts_with = "loopback_only")]
    expose_lan: bool,
    /// Listen only on localhost
    #[arg(long)]
    loopback_only: bool,
    /// CODA Legacy Scan target, repeatable
    #[arg(long, value_name = "IP:PORT")]
    scan_target: Vec<std::net::SocketAddrV4>,
    /// Clear configured CODA Legacy Scan targets
    #[arg(long, conflicts_with = "scan_target")]
    clear_scan_targets: bool,
    /// Turn Native Device transaction logging on or off
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    log_native_queue: Option<bool>,
    /// Turn Proxy Device startup logging on or off
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    log_proxy_startup: Option<bool>,
    /// LINUS6.4 Scan subnet on daemon builds that support it
    #[arg(long, value_name = "CIDR")]
    linus64_scan_subnet: Option<String>,
    /// Save these options as defaults for subsequent starts
    #[arg(long)]
    save_defaults: bool,
}

impl From<StartupArgs> for gateway::startup::StartupOptions {
    fn from(args: StartupArgs) -> Self {
        Self {
            config_dir: args.config_dir,
            port: args.port,
            expose_lan: (args.expose_lan || args.loopback_only).then_some(args.expose_lan),
            scan_targets: (args.clear_scan_targets || !args.scan_target.is_empty())
                .then_some(args.scan_target),
            log_native_queue: args.log_native_queue,
            log_proxy_startup: args.log_proxy_startup,
            linus64_scan_subnet: args.linus64_scan_subnet,
        }
    }
}

#[derive(Subcommand)]
enum DeviceOperation {
    /// Set up a Native Device by MAC after a Scan or directly by Endpoint
    Add {
        #[arg(required_unless_present = "adapter", conflicts_with_all = ["adapter", "endpoint", "profile"])]
        mac: Option<MacAddress>,
        /// Adapter id for setup by Endpoint
        #[arg(long, requires = "endpoint")]
        adapter: Option<String>,
        /// Host and port, or just a host when the Adapter has a default port
        #[arg(long, requires = "adapter")]
        endpoint: Option<String>,
        /// Explicit Device Profile id for setup by Endpoint
        #[arg(long, requires_all = ["adapter", "endpoint"])]
        profile: Option<String>,
        /// Per-device Adapter setting, repeatable
        #[arg(long = "setting", requires_all = ["adapter", "endpoint"], value_name = "KEY=VALUE")]
        settings: Vec<String>,
        /// Name shown to Controllers
        #[arg(long)]
        name: Option<String>,
    },
    /// List set-up Proxy Devices and Native Device reachability
    List,
    /// Show the full Proxy Device tree with live values
    Show {
        /// Native Device MAC address or exact Proxy Device name
        device: String,
    },
    /// Configure and verify a Native Device's static IPv4 address and netmask
    SetIpStatic {
        /// Native Device MAC address or exact Proxy Device name
        device: String,
        #[arg(value_name = "IPV4_ADDRESS")]
        ip: Ipv4Addr,
        netmask: Ipv4Addr,
    },
    /// Stop presenting the Proxy Device for this Native Device
    Remove {
        /// Native Device MAC address or exact Proxy Device name
        device: String,
    },
}

#[derive(Subcommand)]
enum NativeOperation {
    /// Send a raw Native command, bypassing cache and confirmation
    Send {
        mac: MacAddress,
        #[arg(value_name = "RAW")]
        request: String,
    },
}

#[derive(Subcommand)]
enum TokenOperation {
    /// Show the Control API bearer token from the local configuration directory
    Show {
        /// Local configuration directory used by the daemon
        #[arg(long, default_value = DEFAULT_CONFIG_DIR, value_name = "DIR")]
        config_dir: PathBuf,
    },
}

struct CliError {
    code: u8,
    message: String,
}

impl<E: Error> From<E> for CliError {
    fn from(error: E) -> Self {
        Self {
            code: 1,
            message: error.to_string(),
        }
    }
}

fn main() -> ExitCode {
    let mut command = Args::command();
    let mut matches = command.get_matches_mut();
    let token_from_env = matches.value_source("token") == Some(ValueSource::EnvVariable);
    let address_is_default = matches.value_source("address") == Some(ValueSource::DefaultValue);
    let args = Args::from_arg_matches_mut(&mut matches)
        .unwrap_or_else(|error| error.format(&mut command).exit());
    match run(args, token_from_env, address_is_default) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("ocagw: {}", error.message);
            ExitCode::from(error.code)
        }
    }
}

fn run(args: Args, token_from_env: bool, address_is_default: bool) -> Result<(), CliError> {
    if token_from_env
        && !args.address.ip().to_canonical().is_loopback()
        && !matches!(
            args.command,
            Command::Token(_) | Command::Daemon(_) | Command::Ui { .. }
        )
    {
        eprintln!(
            "ocagw: warning: sending the OCAGW_TOKEN bearer token to {} over cleartext HTTP",
            args.address
        );
    }

    let stdout = io::stdout();
    let json = args.json || !stdout.is_terminal();
    let mut out = stdout.lock();
    if let Command::Token(TokenOperation::Show { config_dir }) = &args.command {
        let token = read_control_api_token(config_dir)?;
        if json {
            write_json(&mut out, &serde_json::json!({ "token": token }))?;
        } else {
            writeln!(out, "{token}")?;
        }
        return Ok(());
    }

    if let Command::Daemon(daemon) = args.command {
        if let Some(address) = daemon.management_address {
            let token = args.token.as_deref().ok_or_else(|| CliError {
                code: 2,
                message: "Remote management requires --token or OCAGW_TOKEN.".to_owned(),
            })?;
            let result = remote_management::run(&address, token, daemon.operation)?;
            if json {
                write_json(&mut out, &result)?;
            } else {
                writeln!(out, "{result:#}")?;
            }
            return Ok(());
        }
        let mut gateway = lifecycle::LocalGateway::new(args.address, address_is_default, None)?;
        match daemon.operation {
            DaemonOperation::Start(options) => {
                let save = options.save_defaults;
                if !json {
                    writeln!(out, "Waiting for the Control API…")?;
                    out.flush()?;
                }
                let gateway = gateway.start(options.into(), save)?;
                write_daemon_status(&mut out, json, lifecycle::DaemonStatus::Running { gateway })?;
            }
            DaemonOperation::Restart {
                target,
                options,
                expected_instance,
                expect_stopped,
            } => {
                gateway.select_config_dir(target.target_config_dir)?;
                let save = options.save_defaults;
                if !json {
                    writeln!(out, "Restarting the local Gateway…")?;
                    out.flush()?;
                }
                let target = if expect_stopped {
                    lifecycle::RestartTarget::Stopped
                } else {
                    expected_instance.as_deref().map_or(
                        lifecycle::RestartTarget::Any,
                        lifecycle::RestartTarget::Instance,
                    )
                };
                let gateway = gateway.restart(options.into(), save, target)?;
                write_daemon_status(&mut out, json, lifecycle::DaemonStatus::Running { gateway })?;
            }
            DaemonOperation::Stop {
                target,
                expected_instance,
            } => {
                gateway.select_config_dir(target.target_config_dir)?;
                let status = gateway.stop(expected_instance.as_deref())?;
                write_daemon_status(&mut out, json, status)?;
            }
            DaemonOperation::Status(target) => {
                gateway.select_config_dir(target.target_config_dir)?;
                write_daemon_status(&mut out, json, gateway.status()?)?;
            }
            DaemonOperation::Settings(options) => {
                let settings = if options.save_defaults {
                    gateway.save_defaults(options.into())?
                } else {
                    gateway.settings(options.into())?
                };
                let mut details = serde_json::to_value(&settings)?;
                details["address"] = serde_json::to_value(settings.address())?;
                if json {
                    write_json(&mut out, &details)?;
                } else {
                    writeln!(out, "{details:#}")?;
                }
            }
        }
        return Ok(());
    }

    if let Command::Ui { config_dir, serve } = args.command {
        if !matches!(
            args.address.ip(),
            std::net::IpAddr::V4(Ipv4Addr::LOCALHOST)
                | std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST)
        ) {
            return Err(CliError {
                code: 2,
                message: "the WebUI runs on the Gateway host. Run ocagw ui there with a loopback address."
                    .into(),
            });
        }
        drop(out);
        let show = |url: &str| open_ui(url, json);
        let gateway = lifecycle::LocalGateway::new(args.address, address_is_default, config_dir)?;
        if !serve
            && !web_ui::is_graphical()
            && let Some(running) = gateway.running()
        {
            show(&format!("http://{}/ui/", running.address))?;
        } else {
            startup_ui::serve(gateway, show)?;
        }
        return Ok(());
    }

    // A tree can wait for a Native timeout and address Scan on each mapped property.
    let response_timeout = match args.command {
        Command::Device(DeviceOperation::Show { .. }) | Command::Scan => Duration::from_secs(10),
        _ => Duration::from_secs(5),
    };
    let client = Agent::config_builder()
        .proxy(None)
        .timeout_global(Some(response_timeout))
        .http_status_as_error(false)
        .build()
        .new_agent();
    let base = format!("http://{}", args.address);
    let token = args.token.as_deref();
    let response = match &args.command {
        Command::Token(_) | Command::Daemon(_) | Command::Ui { .. } => {
            unreachable!("local command handled above")
        }
        Command::Scan => authorized(client.post(format!("{base}/scan")), token).send_empty()?,
        Command::Device(DeviceOperation::Add {
            mac: Some(mac),
            name,
            ..
        }) => authorized(client.post(format!("{base}/proxies/{mac}")), token)
            .send_json(AddProxyDevice { name: name.clone() })?,
        Command::Device(DeviceOperation::Add {
            adapter,
            endpoint,
            profile,
            name,
            settings,
            ..
        }) => authorized(client.post(format!("{base}/proxies")), token).send_json(
            AddProxyByEndpoint {
                adapter: adapter
                    .clone()
                    .expect("clap requires an Adapter for setup by Endpoint"),
                endpoint: endpoint
                    .clone()
                    .expect("clap requires an Endpoint when given an Adapter"),
                profile: profile.clone(),
                name: name.clone(),
                settings: parse_settings(settings)?,
            },
        )?,
        Command::Device(DeviceOperation::List) => {
            authorized(client.get(format!("{base}/proxies")), token).call()?
        }
        Command::Device(DeviceOperation::Show { device }) => {
            let mac = resolve_device(device, &client, &base, token)?;
            authorized(client.get(format!("{base}/proxies/{mac}")), token).call()?
        }
        Command::Device(DeviceOperation::SetIpStatic {
            device,
            ip,
            netmask,
        }) => {
            let mac = resolve_device(device, &client, &base, token)?;
            authorized(
                client.post(format!("{base}/proxies/{mac}/static-ipv4")),
                token,
            )
            .send_json(StaticIpv4Request {
                address: *ip,
                netmask: *netmask,
            })?
        }
        Command::Device(DeviceOperation::Remove { device }) => {
            let mac = resolve_device(device, &client, &base, token)?;
            authorized(client.delete(format!("{base}/proxies/{mac}")), token).call()?
        }
        Command::Get { device, role_path } => {
            let mac = resolve_device(device, &client, &base, token)?;
            let role_path = utf8_percent_encode(role_path, NON_ALPHANUMERIC);
            authorized(
                client.get(format!("{base}/proxies/{mac}/values/{role_path}")),
                token,
            )
            .call()?
        }
        Command::Set {
            device,
            role_path,
            value,
        } => {
            let value = parse_setting(value)?;
            let mac = resolve_device(device, &client, &base, token)?;
            let role_path = utf8_percent_encode(role_path, NON_ALPHANUMERIC);
            authorized(
                client.put(format!("{base}/proxies/{mac}/values/{role_path}")),
                token,
            )
            .send_json(SetProxyValue { value })?
        }
        Command::Native(NativeOperation::Send { mac, request }) => {
            authorized(client.post(format!("{base}/native/{mac}/send")), token).send_json(
                NativeCommand {
                    request: request.clone(),
                },
            )?
        }
    };
    let mut body = response_body(response)?;

    match args.command {
        Command::Token(_) | Command::Daemon(_) | Command::Ui { .. } => {
            unreachable!("local command handled above")
        }
        Command::Scan => {
            let devices: Vec<NativeDevice> = body.read_json()?;
            if json {
                write_json(&mut out, &devices)?;
            } else if devices.is_empty() {
                writeln!(out, "No Native Devices found.")?;
            } else {
                for device in devices {
                    let status = match device.status {
                        DeviceStatus::Controllable => "can be set up",
                        DeviceStatus::NotControllable => "not controllable",
                        DeviceStatus::NoDeviceProfile => "no Device Profile",
                    };
                    writeln!(
                        out,
                        "{}  {}  {}  {}",
                        device.model, device.mac, device.address, status
                    )?;
                }
            }
        }
        Command::Device(DeviceOperation::Add { .. } | DeviceOperation::Remove { .. }) => {
            let proxy: ProxyDevice = body.read_json()?;
            if json {
                write_json(&mut out, &proxy)?;
            } else if matches!(args.command, Command::Device(DeviceOperation::Add { .. })) {
                writeln!(
                    out,
                    "Added {} ({}) on port {}. Device Profile: {}",
                    proxy.name, proxy.mac, proxy.port, proxy.device_profile
                )?;
                if let Some(warning) = proxy.profile_warning {
                    writeln!(out, "Warning: {warning}")?;
                }
            } else {
                writeln!(out, "Removed {} ({}).", proxy.name, proxy.mac)?;
            }
        }
        Command::Device(DeviceOperation::SetIpStatic { .. }) => {
            let result: StaticIpv4Result = body.read_json()?;
            if json {
                write_json(&mut out, &result)?;
            } else {
                writeln!(out, "Verified Native Device Endpoint {}", result.endpoint)?;
            }
        }
        Command::Device(DeviceOperation::List) => {
            let proxies: Vec<ProxyDevice> = body.read_json()?;
            if json {
                write_json(&mut out, &proxies)?;
            } else if proxies.is_empty() {
                writeln!(out, "No Proxy Devices set up.")?;
            } else {
                for proxy in proxies {
                    let reachability = if proxy.reachable {
                        "reachable"
                    } else {
                        "unreachable"
                    };
                    write!(
                        out,
                        "{}  {}  {}  {}  {reachability}",
                        proxy.mac, proxy.name, proxy.port, proxy.device_profile
                    )?;
                    for (key, value) in proxy.settings {
                        write!(
                            out,
                            "  {key}={}",
                            value
                                .as_str()
                                .map_or_else(|| value.to_string(), str::to_owned)
                        )?;
                    }
                    if let Some(error) = proxy.error {
                        write!(out, "  not presented ({error})")?;
                    }
                    if let Some(warning) = proxy.profile_warning {
                        write!(out, "  Warning: {warning}")?;
                    }
                    writeln!(out)?;
                }
            }
        }
        Command::Native(_) => {
            let result: NativeCommandResult = body.read_json()?;
            if json {
                write_json(&mut out, &result)?;
            } else {
                writeln!(out, "Native command bypasses cache and confirmation.")?;
                writeln!(out, "{}", result.reply)?;
            }
        }
        Command::Device(DeviceOperation::Show { .. }) => {
            let tree: ProxyTree = body.read_json()?;
            let failures = tree
                .objects
                .iter()
                .filter(|object| object.error.is_some())
                .count();
            if json {
                write_json(&mut out, &tree)?;
            } else {
                writeln!(out, "{} ({}) on port {}", tree.name, tree.mac, tree.port)?;
                if let Some(endpoint) = tree.endpoint {
                    writeln!(out, "Native Device Endpoint: {endpoint}")?;
                }
                writeln!(out, "Device Profile: {}", tree.device_profile)?;
                if let Some(revision) = tree.device_revision {
                    writeln!(out, "Device Revision: {revision}")?;
                }
                for (key, value) in tree.settings {
                    let value = value
                        .as_str()
                        .map_or_else(|| value.to_string(), str::to_owned);
                    writeln!(out, "Setting {key} = {value}")?;
                }
                if let Some(warning) = tree.profile_warning {
                    writeln!(out, "Warning: {warning}")?;
                }
                for object in tree.objects {
                    let path = if object.path.is_empty() {
                        "/"
                    } else {
                        &object.path
                    };
                    write!(out, "{}  {}  {path}", object.ono, object.class)?;
                    if let Some(error) = object.error {
                        write!(out, "  error: {error}")?;
                    } else if object.value.is_some() {
                        write!(out, "  ")?;
                        write_value(&mut out, &object)?;
                    }
                    writeln!(out)?;
                }
            }
            if failures != 0 {
                return Err(CliError {
                    code: 1,
                    message: format!("{failures} live values unavailable"),
                });
            }
        }
        Command::Get { .. } | Command::Set { .. } => {
            let object: ProxyObject = body.read_json()?;
            if json {
                write_json(&mut out, &object)?;
            } else {
                write_value(&mut out, &object)?;
                writeln!(out)?;
            }
        }
    }
    Ok(())
}

fn parse_setting(value: &str) -> Result<PropertySetting, CliError> {
    match value {
        "true" => Ok(PropertySetting::Boolean(true)),
        "false" => Ok(PropertySetting::Boolean(false)),
        _ if value.trim_start().starts_with(['{', '[']) => serde_json::from_str(value)
            .map(PropertySetting::Json)
            .map_err(|error| CliError {
                code: 2,
                message: format!("invalid JSON setting: {error}"),
            }),
        _ => match value.parse::<f64>() {
            Ok(number) if number.is_finite() => Ok(PropertySetting::Number(number)),
            Ok(_) => Err(CliError {
                code: 2,
                message:
                    "expected a finite Gain in dB, a finite Pan/Balance position, or a Switch index"
                        .into(),
            }),
            Err(_) => Ok(PropertySetting::Text(value.to_owned())),
        },
    }
}

fn write_value(out: &mut impl Write, object: &ProxyObject) -> io::Result<()> {
    match &object.value {
        Some(PropertyValue::Gain(db)) => write!(out, "{db} dB"),
        Some(PropertyValue::Mute(muted)) => {
            write!(out, "{}", if *muted { "muted" } else { "unmuted" })
        }
        Some(PropertyValue::PanBalance { pan_balance }) => write!(out, "{pan_balance}"),
        Some(PropertyValue::Switch { switch }) => match &object.position_name {
            Some(name) => write!(out, "{name}"),
            None => write!(out, "{switch}"),
        },
        Some(PropertyValue::Float { number }) => write!(out, "{number}"),
        Some(PropertyValue::Boolean { boolean }) => write!(out, "{boolean}"),
        Some(PropertyValue::Text(text)) => write!(out, "{text}"),
        Some(PropertyValue::Json { json }) => write!(out, "{json}"),
        None => Ok(()),
    }
}

fn resolve_device(
    device: &str,
    client: &Agent,
    base: &str,
    token: Option<&str>,
) -> Result<MacAddress, CliError> {
    if let Ok(mac) = device.parse() {
        return Ok(mac);
    }

    let response = authorized(client.get(format!("{base}/proxies")), token).call()?;
    let proxies: Vec<ProxyDevice> = response_body(response)?.read_json()?;
    let candidates: Vec<MacAddress> = proxies
        .into_iter()
        .filter(|proxy| proxy.name == device)
        .map(|proxy| proxy.mac)
        .collect();
    let message = match candidates.as_slice() {
        [mac] => return Ok(*mac),
        [] => format!("no Proxy Device named {device:?}"),
        _ => {
            let macs = candidates
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>();
            format!(
                "ambiguous Proxy Device name {device:?}. Candidate MACs: {}",
                macs.join(", ")
            )
        }
    };
    Err(CliError { code: 2, message })
}

fn response_body(response: Response<Body>) -> Result<Body, CliError> {
    let status = response.status();
    let mut body = response.into_body();
    if status.is_success() {
        return Ok(body);
    }
    let message = if status == StatusCode::UNAUTHORIZED {
        "a valid Control API bearer token is required".to_owned()
    } else {
        body.read_json::<ControlApiError>().map_or_else(
            |_| format!("Control API returned HTTP {status}"),
            |error| error.error,
        )
    };
    Err(CliError {
        code: if status.is_client_error() { 2 } else { 1 },
        message,
    })
}

fn authorized<B>(request: RequestBuilder<B>, token: Option<&str>) -> RequestBuilder<B> {
    match token {
        Some(token) => request.header(header::AUTHORIZATION, format!("Bearer {token}")),
        None => request,
    }
}

fn write_json(out: &mut impl Write, value: &impl serde::Serialize) -> Result<(), CliError> {
    serde_json::to_writer(&mut *out, value)?;
    writeln!(out)?;
    Ok(())
}

fn parse_settings(arguments: &[String]) -> Result<AdapterSettings, CliError> {
    let mut settings = AdapterSettings::new();
    for argument in arguments {
        let (key, value) = argument
            .split_once('=')
            .filter(|(key, value)| !key.is_empty() && !value.is_empty())
            .ok_or_else(|| CliError {
                code: 2,
                message: format!("expected --setting KEY=VALUE, got {argument:?}"),
            })?;
        let value = serde_json::from_str(value).unwrap_or_else(|_| value.into());
        if settings.insert(key.to_owned(), value).is_some() {
            return Err(CliError {
                code: 2,
                message: format!("duplicate Adapter setting {key:?}"),
            });
        }
    }
    Ok(settings)
}

fn open_ui(url: &str, json: bool) -> io::Result<()> {
    let mut out = io::stdout().lock();
    if json {
        writeln!(out, "{}", serde_json::json!({ "url": url }))?;
    } else {
        writeln!(out, "{url}")?;
    }
    out.flush()?;
    if let Err(error) = web_ui::open(url) {
        eprintln!("ocagw: could not open browser: {error}");
    }
    Ok(())
}

fn write_daemon_status(
    out: &mut impl Write,
    json: bool,
    status: lifecycle::DaemonStatus,
) -> Result<(), CliError> {
    if json {
        write_json(out, &status)?;
    } else {
        match status {
            lifecycle::DaemonStatus::Running { gateway } => {
                writeln!(out, "Gateway is running at {}.", gateway.address)?;
            }
            lifecycle::DaemonStatus::Stopped => writeln!(out, "Gateway is stopped.")?,
        }
    }
    Ok(())
}
