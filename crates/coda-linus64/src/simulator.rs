use std::{
    io,
    net::{Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use gateway_core::MacAddress;
use native_io::{Codec, UdpTransport};
use serde_json::{Map, Value, json};

use crate::{
    GET_DEVICE_INFO,
    codec::JsonDatagramCodec,
    controls::{MAX_FREQ_HZ, MAX_THRESHOLD_DBFS, MAX_TIMER_MS, MIN_THRESHOLD_DBFS},
    network::{ipv4_field, validate_static_ipv4},
    profile::{MAX_CHANNEL_DELAY_SECONDS, MAX_GAIN_DB, MIN_GAIN_DB, MODEL, OUTPUTS},
    simulator_telemetry::validate_sample,
};

const SNAPSHOTS: [(u8, &str, f64, bool); 2] = [
    (1, "House Left", -6.0, false),
    (17, "Delay Rack", -12.0, true),
];

#[derive(Clone, Default, PartialEq)]
struct Output {
    gain: f64,
    mute: bool,
    delay: f64,
    impedance_points: Vec<Value>,
    sine_enabled: bool,
}

#[derive(Clone, PartialEq)]
struct Settings {
    outputs: [Output; OUTPUTS as usize],
    fallback_enabled: bool,
    standby: bool,
    pilot_freq: f64,
    pilot_threshold: f64,
    pilot_off_time: f64,
    pilot_on_time: f64,
    pilot_source: u64,
    bridges: [bool; 2],
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            outputs: Default::default(),
            fallback_enabled: false,
            standby: false,
            pilot_freq: 18_000.0,
            pilot_threshold: -50.0,
            pilot_off_time: 900.0,
            pilot_on_time: 900.0,
            pilot_source: 1,
            bridges: [false, false],
        }
    }
}

#[derive(Default)]
struct State {
    settings: Settings,
    last_snapshot: Option<(String, Settings)>,
    secondary_source: bool,
    identify_until: Option<Instant>,
    group_assigned: bool,
    readback_sample: Map<String, Value>,
    drop_next_write: bool,
}

/// Front-panel changes and one-shot faults can be applied while the Simulator runs.
#[derive(Clone, Default)]
pub struct SimulatorControls(Arc<Mutex<State>>);

impl SimulatorControls {
    pub fn set_gain(&self, channel: u8, db: f64) -> io::Result<()> {
        let index =
            output_index(u64::from(channel)).ok_or_else(|| invalid_input("invalid channel"))?;
        if !valid_gain(db) {
            return Err(invalid_input("gain outside LINUS6.4 Simulator range"));
        }
        self.0.lock().unwrap().settings.outputs[index].gain = db;
        Ok(())
    }

    pub fn set_mute(&self, channel: u8, mute: bool) -> io::Result<()> {
        let index =
            output_index(u64::from(channel)).ok_or_else(|| invalid_input("invalid channel"))?;
        self.0.lock().unwrap().settings.outputs[index].mute = mute;
        Ok(())
    }

    pub fn set_group_assigned(&self, assigned: bool) {
        self.0.lock().unwrap().group_assigned = assigned;
    }

    pub fn group_assigned(&self) -> bool {
        self.0.lock().unwrap().group_assigned
    }

    pub fn identifying(&self) -> bool {
        self.0
            .lock()
            .unwrap()
            .identify_until
            .is_some_and(|end| end > Instant::now())
    }

    pub fn set_bridge_modes(&self, bridged_12: bool, bridged_34: bool) {
        self.0.lock().unwrap().settings.bridges = [bridged_12, bridged_34];
    }

    /// Replace the optional telemetry sample supplied by the test or operator.
    pub fn set_readback_sample(&self, sample: Map<String, Value>) -> io::Result<()> {
        validate_sample(&sample).map_err(|detail| invalid_input(&detail))?;
        // Reserve room for the derived fields and reply envelope.
        if serde_json::to_vec(&sample)?.len() > UdpTransport::MAX_IPV4_PAYLOAD - 256 {
            return Err(invalid_input(
                "readback sample exceeds the UDP reply budget",
            ));
        }
        self.0.lock().unwrap().readback_sample = sample;
        Ok(())
    }

    pub fn drop_next_write(&self) {
        self.0.lock().unwrap().drop_next_write = true;
    }
}

pub struct NativeSimulator {
    transport: UdpTransport,
    mac: MacAddress,
    netmask: Ipv4Addr,
    controls: SimulatorControls,
}

impl NativeSimulator {
    pub async fn bind(address: SocketAddr, mac: MacAddress) -> io::Result<Self> {
        if !matches!(address, SocketAddr::V4(address) if address.ip().is_loopback()) {
            return Err(invalid_input(
                "LINUS6.4 Simulator requires an IPv4 loopback address",
            ));
        }
        Ok(Self {
            transport: UdpTransport::bind(address).await?,
            mac,
            netmask: Ipv4Addr::new(255, 0, 0, 0),
            controls: SimulatorControls::default(),
        })
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.transport.local_addr()
    }

    pub fn controls(&self) -> SimulatorControls {
        self.controls.clone()
    }

    pub async fn run(mut self) -> io::Result<()> {
        let mut codec = JsonDatagramCodec;
        let mut packet = vec![0; UdpTransport::MAX_IPV4_PAYLOAD];
        loop {
            let (len, peer) = self.transport.receive_from(&mut packet).await?;
            let Some(request) = codec.decode(&packet[..len]) else {
                continue;
            };
            let request = &request.value;
            let Some(command) = request["command"].as_str() else {
                continue;
            };
            if command.starts_with("set_")
                && std::mem::take(&mut self.controls.0.lock().unwrap().drop_next_write)
            {
                continue;
            }

            let (body, network) = if command == "set_ip_static" {
                match self.prepare_network(request).await {
                    Ok((body, change)) => (body, Some(change)),
                    Err(error) => (error_reply(error), None),
                }
            } else {
                (self.reply(command, request)?, None)
            };
            let mut reply = body;
            reply["command"] = json!(command);
            if let Some(channel) = request.get("channel")
                && command.contains("_channel_")
            {
                reply["channel"] = channel.clone();
            }
            // The documented ACK comes from the original endpoint. Switch sockets
            // only after sending it, with the replacement socket already bound.
            let reply = reply.into();
            let bytes = codec.encode(&reply)?;
            if bytes.len() > UdpTransport::MAX_IPV4_PAYLOAD {
                // A malformed request can contain a huge command or channel value.
                continue;
            }
            self.transport.send_to(&bytes, peer).await?;
            if let Some((new_transport, mask)) = network {
                if let Some(transport) = new_transport {
                    self.transport = transport;
                }
                self.netmask = mask;
            }
        }
    }

    async fn prepare_network(
        &self,
        request: &Value,
    ) -> Result<(Value, (Option<UdpTransport>, Ipv4Addr)), &'static str> {
        let ip = ipv4_field(request, "ip_address")?;
        let mask = ipv4_field(request, "netmask")?;
        validate_static_ipv4(ip, mask)?;
        if !ip.is_loopback() {
            return Err("Simulator only supports IPv4 loopback addresses");
        }
        let current = self
            .local_addr()
            .map_err(|_| "cannot read current endpoint")?;
        let requested = SocketAddr::from((ip, current.port()));
        let transport = if requested == current {
            None
        } else {
            Some(
                UdpTransport::bind(requested)
                    .await
                    .map_err(|_| "cannot bind requested endpoint")?,
            )
        };
        let reply = ok(json!({"ip_address": current.ip(), "netmask": self.netmask}));
        Ok((reply, (transport, mask)))
    }

    fn reply(&self, command: &str, request: &Value) -> io::Result<Value> {
        if command == GET_DEVICE_INFO {
            return Ok(json!({
                "hw_addr": self.mac, "model": MODEL, "ip_addr": self.local_addr()?.ip(),
                "ip_mask": self.netmask, "desc": "LINUS6.4 Native Simulator",
                "serial": "SIM-LINUS64", "sw_version": "V4.20", "hw_version": "SIM"
            }));
        }
        let mut state = self.controls.0.lock().unwrap();
        Ok(state.request(command, request).unwrap_or_else(error_reply))
    }
}

impl State {
    fn request(&mut self, command: &str, request: &Value) -> Result<Value, &'static str> {
        let settings = &mut self.settings;
        let response = match command {
            "get_snapshot_folders" => {
                return Ok(json!({
                    "folders": (1..=21).map(|folder| folder.to_string()).collect::<Vec<_>>(),
                }));
            }
            "get_snapshot_files" => {
                let folder = request["folder"].as_str().ok_or("invalid folder")?;
                if !(1..=21).any(|slot| slot.to_string() == folder) {
                    return Err("unknown folder");
                }
                let files: Vec<_> = SNAPSHOTS
                    .iter()
                    .filter(|(slot, ..)| slot.to_string() == folder)
                    .map(|&(slot, name, ..)| snapshot_file(slot, name))
                    .collect();
                return Ok(json!({"files": files}));
            }
            "get_snapshot_last_loaded" => {
                let (path, conforms) = self
                    .last_snapshot
                    .as_ref()
                    .map_or(("", false), |(path, saved)| {
                        (path.as_str(), settings == saved)
                    });
                return Ok(
                    json!({"snapshot_last_loaded": path, "conform running state": conforms}),
                );
            }
            "set_snapshot" => {
                let path = request["path"].as_str().ok_or("invalid path")?;
                let (_, _, gain, mute) = SNAPSHOTS
                    .iter()
                    .copied()
                    .find(|&(slot, name, ..)| {
                        path == format!("{slot}/{}", snapshot_file(slot, name))
                    })
                    .ok_or("unknown snapshot")?;
                *settings = Settings::default();
                settings.outputs[0].gain = gain;
                settings.outputs[0].mute = mute;
                self.secondary_source = false;
                self.last_snapshot = Some((path.to_owned(), settings.clone()));
                json!({})
            }
            "set_mute_all" => {
                let mute = enable(request)?;
                for output in &mut settings.outputs {
                    output.mute = mute;
                }
                json!({"mute": mute})
            }
            "set_fall_back_enabled" => {
                settings.fallback_enabled = enable(request)?;
                if !settings.fallback_enabled {
                    self.secondary_source = false;
                }
                json!({"enabled": settings.fallback_enabled})
            }
            "get_fall_back_enabled" => json!({"fall_back_enabled": settings.fallback_enabled}),
            "get_fall_back_active" => json!({"fall_back_active": self.secondary_source}),
            "get_fall_back_time" => json!({"fall_back_time": 2}),
            "set_fall_back_revert_to_primary_source" => {
                self.secondary_source = false;
                json!({})
            }
            "set_fall_back_revert_to_secondary_source" => {
                if !settings.fallback_enabled {
                    return Err("fallback is disabled");
                }
                self.secondary_source = true;
                json!({})
            }
            "get_standby" => json!({"standby": settings.standby}),
            "set_standby" => {
                settings.standby = enable(request)?;
                json!({"standby": settings.standby})
            }
            "set_group_clear" => {
                self.group_assigned = false;
                json!({})
            }
            "set_identify" => {
                let enabled = enable(request)?;
                let seconds = number(request, "time")?;
                let duration =
                    Duration::try_from_secs_f64(seconds).map_err(|_| "invalid identify time")?;
                let until = Instant::now()
                    .checked_add(duration)
                    .ok_or("invalid identify time")?;
                if enabled && duration.is_zero() {
                    return Err("identify time must be positive when enabled");
                }
                self.identify_until = enabled.then_some(until);
                json!({"identify": enabled})
            }
            "get_bridge_mode_12" => json!({"bridge_mode_12": settings.bridges[0]}),
            "get_bridge_mode_34" => json!({"bridge_mode_34": settings.bridges[1]}),
            "get_bridge_mode_56" | "get_bridge_mode_78" => return Err("unsupported on LINUS6.4"),
            "get_pilot_freq" => json!({"pilot_freq": settings.pilot_freq}),
            "set_pilot_freq" => {
                let freq = number(request, "freq")?;
                if !(0.0..=f64::from(MAX_FREQ_HZ)).contains(&freq) {
                    return Err("invalid pilot frequency");
                }
                settings.pilot_freq = freq;
                json!({"freq": settings.pilot_freq})
            }
            "get_pilot_threshold" => json!({"pilot_threshold": settings.pilot_threshold}),
            "set_pilot_threshold" => {
                let threshold = number(request, "threshold")?;
                if !(f64::from(MIN_THRESHOLD_DBFS)..=f64::from(MAX_THRESHOLD_DBFS))
                    .contains(&threshold)
                {
                    return Err("invalid pilot threshold");
                }
                settings.pilot_threshold = threshold;
                json!({"threshold": settings.pilot_threshold})
            }
            "get_pilot_timer_edge_down" => {
                json!({"pilot_timer_edge_down": settings.pilot_off_time})
            }
            "set_pilot_timer_edge_down" => {
                settings.pilot_off_time = pilot_timer(request)?;
                json!({"time": settings.pilot_off_time})
            }
            "get_pilot_timer_edge_up" => json!({"pilot_timer_edge_up": settings.pilot_on_time}),
            "set_pilot_timer_edge_up" => {
                settings.pilot_on_time = pilot_timer(request)?;
                json!({"time": settings.pilot_on_time})
            }
            "get_pilot_source" => json!({"pilot_source": settings.pilot_source}),
            "set_pilot_source" => {
                settings.pilot_source = request["source"]
                    .as_u64()
                    .filter(|source| crate::switch::known_source(*source))
                    .ok_or("invalid pilot source")?;
                json!({"source": settings.pilot_source})
            }
            "get_readback" => {
                let mut sample = self.readback_sample.clone();
                sample.insert("AMPON".into(), json!(!settings.standby));
                let source = if self.secondary_source {
                    "source_sec"
                } else {
                    "source_pri"
                };
                sample.insert("ACTIVESOURCE".into(), json!(source));
                sample.entry("PILOTPRESENT").or_insert(json!(false));
                Value::Object(sample)
            }
            "get_channel_gain"
            | "set_channel_gain"
            | "set_channel_gain_up"
            | "set_channel_gain_down"
            | "get_channel_mute"
            | "set_channel_mute"
            | "get_channel_delay"
            | "set_channel_delay"
            | "get_channel_impedance_points_list"
            | "set_channel_impedance_points_list"
            | "get_channel_sine_impedance_measurement_enable"
            | "set_channel_sine_impedance_measurement_enable" => {
                let index = request["channel"]
                    .as_u64()
                    .and_then(output_index)
                    .ok_or("invalid channel")?;
                settings.outputs[index].request(command, request)?
            }
            _ => return Err("unknown command"),
        };
        Ok(ok(response))
    }
}

impl Output {
    fn request(&mut self, command: &str, request: &Value) -> Result<Value, &'static str> {
        let reply = match command {
            "get_channel_gain" => json!({"gain": self.gain}),
            "set_channel_gain" => {
                self.gain = checked_gain(number(request, "gain")?)?;
                json!({"gain": self.gain})
            }
            "set_channel_gain_up" | "set_channel_gain_down" => {
                let step = nonnegative(request, "step")?;
                let delta = if command == "set_channel_gain_up" {
                    step
                } else {
                    -step
                };
                self.gain = checked_gain(self.gain + delta)?;
                json!({"step": step, "gain": self.gain})
            }
            "get_channel_mute" => json!({"mute": self.mute}),
            "set_channel_mute" => {
                self.mute = enable(request)?;
                json!({"mute": self.mute})
            }
            "get_channel_delay" => json!({"delay": self.delay}),
            "set_channel_delay" => {
                let delay = nonnegative(request, "delay")?;
                if delay > f64::from(MAX_CHANNEL_DELAY_SECONDS) * 1000.0 {
                    return Err("channel delay out of range");
                }
                self.delay = delay;
                json!({"delay": self.delay})
            }
            "get_channel_impedance_points_list" => {
                json!({"impedance_points_list": self.impedance_points})
            }
            "set_channel_impedance_points_list" => {
                let points = request["impedance_points_list"]
                    .as_array()
                    .ok_or("invalid impedance points list")?;
                for point in points {
                    let freq = number(point, "freq")?;
                    let min = nonnegative(point, "min")?;
                    let max = nonnegative(point, "max")?;
                    nonnegative(point, "level")?;
                    if freq <= 0.0 || min > max {
                        return Err("invalid impedance point frequency or bounds");
                    }
                }
                // Both the setter and getter echo the entire list in one datagram.
                if request["impedance_points_list"].to_string().len()
                    > UdpTransport::MAX_IPV4_PAYLOAD - 256
                {
                    return Err("impedance points list exceeds the UDP reply budget");
                }
                self.impedance_points.clone_from(points);
                json!({"impedance_points_list": self.impedance_points})
            }
            "get_channel_sine_impedance_measurement_enable" => {
                json!({"impedance_sine_measurement_enable": self.sine_enabled})
            }
            "set_channel_sine_impedance_measurement_enable" => {
                self.sine_enabled = enable(request)?;
                json!({"enable": self.sine_enabled})
            }
            _ => return Err("unknown output command"),
        };
        Ok(reply)
    }
}

fn snapshot_file(slot: u8, name: &str) -> String {
    format!("{slot} {name:<20}")
}

fn enable(request: &Value) -> Result<bool, &'static str> {
    request["enable"].as_bool().ok_or("invalid enable")
}

fn number(request: &Value, field: &'static str) -> Result<f64, &'static str> {
    request[field]
        .as_f64()
        .filter(|value| value.is_finite())
        .ok_or(match field {
            "gain" => "invalid gain",
            _ => "invalid numeric parameter",
        })
}

fn pilot_timer(request: &Value) -> Result<f64, &'static str> {
    let ms = nonnegative(request, "time")?;
    if ms > f64::from(MAX_TIMER_MS) {
        return Err("pilot timer out of range");
    }
    Ok(ms.trunc())
}

fn nonnegative(request: &Value, field: &'static str) -> Result<f64, &'static str> {
    let value = number(request, field)?;
    if value < 0.0 {
        return Err("numeric parameter must be nonnegative");
    }
    Ok(value)
}

fn output_index(channel: u64) -> Option<usize> {
    (1..=u64::from(OUTPUTS))
        .contains(&channel)
        .then(|| channel as usize - 1)
}

fn checked_gain(db: f64) -> Result<f64, &'static str> {
    valid_gain(db).then_some(db).ok_or("invalid gain")
}

fn valid_gain(db: f64) -> bool {
    (f64::from(MIN_GAIN_DB)..=f64::from(MAX_GAIN_DB)).contains(&db)
}

fn ok(mut reply: Value) -> Value {
    reply["status"] = json!("OK");
    reply
}

fn error_reply(message: &str) -> Value {
    json!({"status": "Error", "response": message})
}

fn invalid_input(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}
