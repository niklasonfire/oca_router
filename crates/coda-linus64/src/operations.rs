use std::{io, net::Ipv4Addr};

use gateway_core::{
    ConfirmedWrite, Endpoint, MacAddress, ObjectAddress, PropertyValue, StaticIpv4Setting,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    CodaLinus64, LinusExchange,
    channel::{ChannelKind, ChannelProperty},
    controls::{fits_json_property, invalid, same_number},
    invalid_reply,
    network::validate_static_ipv4,
    profile::{GAIN_STEPS_PER_DB, MAX_GAIN_DB, MIN_GAIN_DB, OUTPUTS, PROFILE},
};

pub(crate) const SNAPSHOT_CATALOGUE: &str = "snapshot-catalogue";
pub(crate) const SNAPSHOT_LAST: &str = "snapshot-last";
pub(crate) const SNAPSHOT_CONFORMS: &str = "snapshot-conforms";
pub(crate) const ALL_MUTE_STATE: &str = "all-mute-state";

pub(crate) struct WireRequest {
    pub body: Value,
    command: &'static str,
    channel: Option<u8>,
}

impl WireRequest {
    pub fn new(command: &'static str, channel: Option<u8>) -> Self {
        let mut body = json!({"command": command});
        if let Some(channel) = channel {
            body["channel"] = json!(channel);
        }
        Self {
            body,
            command,
            channel,
        }
    }

    pub fn matches(&self, reply: &Value) -> bool {
        reply["command"].as_str() == Some(self.command)
            && self
                .channel
                .is_none_or(|channel| reply["channel"].as_u64() == Some(channel.into()))
    }

    pub fn check_status(&self, reply: &Value) -> io::Result<()> {
        // Snapshot getters omit status in the published protocol.
        let status_optional = matches!(
            self.command,
            "get_snapshot_folders" | "get_snapshot_files" | "get_snapshot_last_loaded"
        );
        if reply["status"].as_str() == Some("OK")
            || (status_optional && reply.get("status").is_none())
        {
            return Ok(());
        }
        Err(invalid_reply(format!(
            "LINUS6.4 {} failed: {reply}",
            self.command
        )))
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Action {
    ApplyStaticIpv4,
    RecallSnapshot,
    MuteAll,
    AdjustGain(u8),
    SelectPrimary,
    SelectSecondary,
    SelectDante,
    Identify,
    ClearGroup,
}

impl Action {
    pub fn from_address(address: &ObjectAddress) -> Option<Self> {
        Some(match address.as_str() {
            "apply-static-ipv4" => Self::ApplyStaticIpv4,
            "recall-snapshot" => Self::RecallSnapshot,
            "mute-all" => Self::MuteAll,
            "select-primary" => Self::SelectPrimary,
            "select-secondary" => Self::SelectSecondary,
            "select-dante-source" => Self::SelectDante,
            "identify" => Self::Identify,
            "clear-group" => Self::ClearGroup,
            other => {
                let channel = other.strip_prefix("adjust-gain/")?.parse().ok()?;
                if !(1..=OUTPUTS).contains(&channel) {
                    return None;
                }
                Self::AdjustGain(channel)
            }
        })
    }

    pub fn prepare(self, setting: &PropertyValue<f64>) -> io::Result<PreparedAction> {
        let PropertyValue::Json { json } = setting else {
            return Err(invalid("Expected a typed JSON action request"));
        };
        let request = match self {
            Self::ApplyStaticIpv4 => {
                let StaticIpv4 { address, netmask } = arguments(json)?;
                validate_static_ipv4(address, netmask).map_err(invalid)?;
                return Ok(PreparedAction::Relocate(StaticIpv4Setting {
                    address,
                    netmask,
                }));
            }
            Self::RecallSnapshot => {
                let Recall { path } = arguments(json)?;
                if !path
                    .split_once('/')
                    .is_some_and(|(folder, file)| !folder.is_empty() && !file.is_empty())
                    || path.chars().any(char::is_control)
                {
                    return Err(invalid("Expected an exact snapshot folder/file path"));
                }
                let mut request = WireRequest::new("set_snapshot", None);
                request.body["path"] = json!(path);
                request
            }
            Self::MuteAll => {
                let Enable { enabled } = arguments(json)?;
                let mut request = WireRequest::new("set_mute_all", None);
                request.body["enable"] = json!(enabled);
                request
            }
            Self::AdjustGain(channel) => {
                let AdjustGain { delta_db } = arguments(json)?;
                let step = (delta_db.abs() * GAIN_STEPS_PER_DB).round() / GAIN_STEPS_PER_DB;
                let maximum = f64::from(MAX_GAIN_DB - MIN_GAIN_DB);
                if !(0.1..=maximum).contains(&step) || delta_db.abs() > maximum {
                    return Err(invalid(
                        "Gain adjustment must round to at least 0.1 dB and fit the channel's gain span",
                    ));
                }
                let command = if delta_db > 0.0 {
                    "set_channel_gain_up"
                } else {
                    "set_channel_gain_down"
                };
                let mut request = WireRequest::new(command, Some(channel));
                request.body["step"] = json!(step);
                request
            }
            Self::Identify => {
                let Identify {
                    enabled,
                    duration_seconds,
                } = arguments(json)?;
                if !(0.0..=f64::from(u32::MAX)).contains(&duration_seconds)
                    || (enabled && duration_seconds <= 0.0)
                {
                    return Err(invalid(
                        "Identify needs a nonnegative duration in seconds, positive when enabled",
                    ));
                }
                let mut request = WireRequest::new("set_identify", None);
                request.body["enable"] = json!(enabled);
                request.body["time"] = json!(duration_seconds);
                request
            }
            Self::SelectDante => {
                let Dante { input } = arguments(json)?;
                if !(1..=8).contains(&input) {
                    return Err(invalid("Expected a Dante input number from 1 to 8"));
                }
                let mut request = WireRequest::new("set_pilot_source", None);
                request.body["source"] = json!(300 + u16::from(input));
                request
            }
            Self::SelectPrimary | Self::SelectSecondary | Self::ClearGroup => {
                let Empty {} = arguments(json)?;
                let command = match self {
                    Self::SelectPrimary => "set_fall_back_revert_to_primary_source",
                    Self::SelectSecondary => "set_fall_back_revert_to_secondary_source",
                    _ => "set_group_clear",
                };
                WireRequest::new(command, None)
            }
        };
        Ok(PreparedAction::Send(request))
    }

    pub async fn confirm(
        self,
        adapter: &CodaLinus64,
        exchange: &mut LinusExchange,
        request: WireRequest,
        accepted: Value,
    ) -> io::Result<ConfirmedWrite> {
        if matches!(self, Self::SelectDante) {
            adapter.verify_dante_input(exchange).await?;
        }
        let reply = adapter.domain_request(exchange, &request).await?;
        let mut confirmed = ConfirmedWrite::from(PropertyValue::Json { json: accepted });
        match self {
            Self::RecallSnapshot => {
                let (path, conforms) = adapter.last_snapshot(exchange).await?;
                if !matches!(&path, Some(PropertyValue::Text(actual)) if Some(actual.as_str()) == request.body["path"].as_str())
                {
                    return Err(invalid_reply(
                        "LINUS6.4 did not confirm the requested snapshot path",
                    ));
                }
                confirmed
                    .updates
                    .insert(ObjectAddress::new(SNAPSHOT_LAST), path);
                confirmed
                    .updates
                    .insert(ObjectAddress::new(SNAPSHOT_CONFORMS), conforms);
                confirmed.refresh = PROFILE
                    .polled_addresses()
                    .into_iter()
                    .filter(|address| {
                        !matches!(
                            address.as_str(),
                            SNAPSHOT_LAST | SNAPSHOT_CONFORMS | SNAPSHOT_CATALOGUE
                        )
                    })
                    .collect();
            }
            Self::MuteAll => {
                let mute = confirmed_enable(&request, &reply, "mute")?;
                for channel in 1..=OUTPUTS {
                    confirmed.updates.insert(
                        ObjectAddress::new(format!("mute/{channel}")),
                        Some(PropertyValue::Mute(mute)),
                    );
                }
                let text = if mute { "Muted" } else { "Unmuted" };
                confirmed.updates.insert(
                    ObjectAddress::new(ALL_MUTE_STATE),
                    Some(PropertyValue::Text(text.into())),
                );
                confirmed.refresh = vec![ObjectAddress::new(SNAPSHOT_CONFORMS)];
            }
            Self::AdjustGain(channel) => {
                let matching_step = reply["step"]
                    .as_f64()
                    .zip(request.body["step"].as_f64())
                    .is_some_and(|(actual, expected)| same_number(expected, actual));
                if !matching_step {
                    return Err(invalid_reply("LINUS6.4 acknowledged a different gain step"));
                }
                let value = ChannelKind::Gain.decode(&reply)?.sample();
                confirmed
                    .updates
                    .insert(ObjectAddress::new(format!("gain/{channel}")), Some(value));
                confirmed.refresh = vec![ObjectAddress::new(SNAPSHOT_CONFORMS)];
            }
            Self::Identify => {
                confirmed_enable(&request, &reply, "identify")?;
            }
            Self::SelectPrimary | Self::SelectSecondary => {
                confirmed.refresh = vec![
                    ObjectAddress::new("fallback-active"),
                    ObjectAddress::new("readback/ACTIVESOURCE"),
                ];
            }
            Self::SelectDante => {
                let source = reply["source"]
                    .as_u64()
                    .ok_or_else(|| invalid_reply("Missing pilot source ACK"))?;
                if Some(source) != request.body["source"].as_u64() {
                    return Err(invalid_reply(
                        "LINUS6.4 acknowledged a different pilot source",
                    ));
                }
                confirmed.updates = crate::switch::pilot_source_sample(source);
                confirmed
                    .refresh
                    .push(ObjectAddress::new(SNAPSHOT_CONFORMS));
            }
            Self::ClearGroup => {}
            Self::ApplyStaticIpv4 => unreachable!("static relocation is handled by the Gateway"),
        }
        Ok(confirmed)
    }
}

fn confirmed_enable(request: &WireRequest, reply: &Value, field: &str) -> io::Result<bool> {
    reply[field]
        .as_bool()
        .filter(|enabled| request.body["enable"].as_bool() == Some(*enabled))
        .ok_or_else(|| invalid_reply(format!("LINUS6.4 acknowledged a different {field}")))
}

pub(crate) enum PreparedAction {
    Send(WireRequest),
    Relocate(StaticIpv4Setting),
}

fn arguments<'a, T: Deserialize<'a>>(json: &'a Value) -> io::Result<T> {
    T::deserialize(json).map_err(invalid)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StaticIpv4 {
    address: Ipv4Addr,
    netmask: Ipv4Addr,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Recall {
    path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Enable {
    enabled: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Identify {
    enabled: bool,
    duration_seconds: f64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AdjustGain {
    delta_db: f64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Dante {
    input: u8,
}

impl CodaLinus64 {
    pub(crate) async fn snapshot_catalogue(
        &self,
        endpoint: &Endpoint,
        mac: MacAddress,
    ) -> io::Result<PropertyValue> {
        let mut exchange = self.verified_exchange(endpoint, mac).await?;
        let folders = self
            .domain_request(
                &mut exchange,
                &WireRequest::new("get_snapshot_folders", None),
            )
            .await?;
        let folders = strings(&folders, "folders")?;
        let entries: Vec<_> = folders
            .iter()
            .map(|folder| json!({"folder": folder, "files": []}))
            .collect();
        let mut json = json!({"folders": entries});
        if !fits_json_property(&json) {
            return Err(invalid_reply(
                "Snapshot folders exceed the JSON property's size limit",
            ));
        }
        let mut completed = Vec::with_capacity(folders.len());
        for (index, folder) in folders.into_iter().enumerate() {
            let mut query = WireRequest::new("get_snapshot_files", None);
            query.body["folder"] = json!(folder);
            // Files replies do not echo the folder. Reserve each verified socket
            // until the catalogue is complete so delayed replies cannot be reused.
            let mut folder_exchange = self.verified_exchange(endpoint, mac).await?;
            let files = self.domain_request(&mut folder_exchange, &query).await?;
            json["folders"][index]["files"] = json!(strings(&files, "files")?);
            completed.push(folder_exchange);
        }
        if !fits_json_property(&json) {
            return Err(invalid_reply(
                "Snapshot catalogue exceeds the JSON property's size limit",
            ));
        }
        Ok(PropertyValue::Json { json })
    }

    pub(crate) async fn last_snapshot(
        &self,
        exchange: &mut LinusExchange,
    ) -> io::Result<(Option<PropertyValue>, Option<PropertyValue>)> {
        let reply = self
            .domain_request(
                exchange,
                &WireRequest::new("get_snapshot_last_loaded", None),
            )
            .await?;
        // Each reading is independently unavailable if its field is omitted or
        // malformed. A vendor error is rejected before recording either reading.
        let path = reply["snapshot_last_loaded"]
            .as_str()
            .map(|path| PropertyValue::Text(path.to_owned()));
        let conforms = reply["conform running state"]
            .as_bool()
            .map(|boolean| PropertyValue::Boolean { boolean });
        Ok((path, conforms))
    }

    pub(crate) async fn all_mute_state(
        &self,
        exchange: &mut LinusExchange,
    ) -> io::Result<PropertyValue> {
        let mut muted = 0;
        for channel in 1..=OUTPUTS {
            let property = ChannelProperty {
                channel,
                kind: ChannelKind::Mute,
            };
            let command = property.kind.read_command();
            let request = json!({"command": command, "channel": channel});
            let value = self
                .exchange_channel(exchange, property, command, request)
                .await?;
            if matches!(value, crate::channel::ChannelValue::Mute(true)) {
                muted += 1;
            }
        }
        let state = match muted {
            0 => "Unmuted",
            OUTPUTS => "Muted",
            _ => "Mixed",
        };
        Ok(PropertyValue::Text(state.into()))
    }
}

fn strings<'a>(reply: &'a Value, field: &str) -> io::Result<Vec<&'a str>> {
    reply[field]
        .as_array()
        .and_then(|values| values.iter().map(Value::as_str).collect())
        .ok_or_else(|| invalid_reply(format!("LINUS6.4 reply has no {field} string array")))
}
