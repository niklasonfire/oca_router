use std::{
    collections::{BTreeMap, btree_map::Entry},
    io,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use oca_device::{oca_core::Topology, oca_types::ONo};
use oca_factory::{DeviceSpec, RuntimeError, with_device};
use serde::{Deserialize, Serialize};

use crate::{
    AdapterSettings, Gateway, MacAddress, NativeCommandError, ObjectAddress, ProfileProperty,
    PropertyClass, ProxyError,
};

/// Native Device values. Writes use f64 for numeric values to preserve decimal rounding before
/// the Adapter converts to native units. Samples retain their f32 representation.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum PropertyValue<Float = f32> {
    Gain(Float),
    Mute(bool),
    PanBalance { pan_balance: Float },
    Switch { switch: u16 },
    Float { number: Float },
    Boolean { boolean: bool },
    Text(String),
    Json { json: serde_json::Value },
}

/// Control API input. The target object interprets the scalar or structured value.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(untagged)]
pub enum PropertySetting {
    Number(f64),
    Boolean(bool),
    Text(String),
    Json(serde_json::Value),
}

const VALUE_FRESHNESS: Duration = Duration::from_millis(100);

#[derive(Default)]
pub(super) struct ValueCache(Mutex<CachedValues>);

#[derive(Default)]
struct CachedValues {
    source: CacheSource,
    entries: BTreeMap<ObjectAddress, CachedValue>,
    publishing: Option<(ObjectAddress, PropertyValue)>,
    actions: BTreeMap<ObjectAddress, PropertyValue>,
}

#[derive(Default)]
enum CacheSource {
    #[default]
    Polled,
    PushConnected,
    PushDisconnected,
}

struct CachedValue {
    value: Option<PropertyValue>,
    sampled_at: Instant,
    valid: bool,
    needs_publication: bool,
}

impl ValueCache {
    pub fn for_get(&self, address: &ObjectAddress) -> Option<Option<PropertyValue>> {
        let cache = self.0.lock().unwrap();
        let entry = cache.entries.get(address)?;
        let usable = match cache.source {
            CacheSource::Polled => entry.valid && entry.sampled_at.elapsed() < VALUE_FRESHNESS,
            CacheSource::PushConnected => entry.valid,
            CacheSource::PushDisconnected => true,
        };
        usable.then(|| entry.value.clone())
    }

    pub fn set_push_connection(&self, connected: bool) {
        let mut cache = self.0.lock().unwrap();
        cache.source = if connected {
            CacheSource::PushConnected
        } else {
            CacheSource::PushDisconnected
        };
        cache.invalidate_entries();
    }

    pub fn backing_value(&self, address: &ObjectAddress) -> Option<PropertyValue> {
        let cached = self.0.lock().unwrap();
        if let Some((publishing, value)) = &cached.publishing
            && publishing == address
        {
            return Some(value.clone());
        }
        cached
            .entries
            .get(address)
            .filter(|entry| entry.valid)
            .and_then(|entry| entry.value.clone())
    }

    pub fn action(&self, address: &ObjectAddress) -> PropertyValue {
        self.0
            .lock()
            .unwrap()
            .actions
            .get(address)
            .cloned()
            .unwrap_or(PropertyValue::Json {
                json: serde_json::Value::Null,
            })
    }

    pub fn record_action(&self, address: &ObjectAddress, value: PropertyValue) {
        self.0
            .lock()
            .unwrap()
            .actions
            .insert(address.clone(), value);
    }

    // The Native Device's queue serializes publication. A concurrent Scan can still
    // clear the cache for Gets while the OCA stack reads the confirmed sample.
    pub fn publish(&self, address: &ObjectAddress, value: PropertyValue) -> Publication<'_> {
        let mut cached = self.0.lock().unwrap();
        debug_assert!(cached.publishing.is_none());
        cached.publishing = Some((address.clone(), value));
        Publication { cache: self }
    }

    pub fn record(
        &self,
        address: &ObjectAddress,
        value: PropertyValue,
        sampled_at: Instant,
    ) -> bool {
        self.record_sample(address, value, sampled_at, false)
    }

    pub fn record_push(
        &self,
        address: &ObjectAddress,
        value: PropertyValue,
        sampled_at: Instant,
    ) -> bool {
        self.record_sample(address, value, sampled_at, true)
    }

    fn record_sample(
        &self,
        address: &ObjectAddress,
        value: PropertyValue,
        sampled_at: Instant,
        publish_first: bool,
    ) -> bool {
        self.0
            .lock()
            .unwrap()
            .record(address, Some(value), sampled_at, publish_first)
    }

    pub fn record_batch(
        &self,
        sample: &crate::PropertySample,
        sampled_at: Instant,
    ) -> Vec<ObjectAddress> {
        let mut cache = self.0.lock().unwrap();
        sample
            .iter()
            .filter(|&(address, value)| cache.record(address, value.clone(), sampled_at, false))
            .map(|(address, _)| address.clone())
            .collect()
    }

    pub fn retry_publication(&self, address: &ObjectAddress) {
        if let Some(entry) = self.0.lock().unwrap().entries.get_mut(address) {
            entry.valid = false;
            entry.needs_publication = true;
        }
    }

    pub fn invalidate(&self, address: &ObjectAddress) {
        if let Some(entry) = self.0.lock().unwrap().entries.get_mut(address) {
            entry.valid = false;
        }
    }

    pub fn invalidate_all(&self) {
        self.0.lock().unwrap().invalidate_entries();
    }
}

impl CachedValues {
    fn record(
        &mut self,
        address: &ObjectAddress,
        value: Option<PropertyValue>,
        sampled_at: Instant,
        publish_first: bool,
    ) -> bool {
        let sample = CachedValue {
            value,
            sampled_at,
            valid: true,
            needs_publication: false,
        };
        match self.entries.entry(address.clone()) {
            Entry::Occupied(mut entry) => {
                if entry.get().sampled_at > sampled_at {
                    return false;
                }
                let changed = sample.value.is_some()
                    && (entry.get().needs_publication || entry.get().value != sample.value);
                entry.insert(sample);
                changed
            }
            Entry::Vacant(entry) => {
                let publish = publish_first && sample.value.is_some();
                entry.insert(sample);
                publish
            }
        }
    }

    fn invalidate_entries(&mut self) {
        // Keep the last observation for offline reads and change detection.
        for entry in self.entries.values_mut() {
            entry.valid = false;
        }
    }
}

pub(super) struct Publication<'a> {
    cache: &'a ValueCache,
}

impl Drop for Publication<'_> {
    fn drop(&mut self) {
        self.cache.0.lock().unwrap().publishing = None;
    }
}

pub(super) type PropertyBindings = BTreeMap<ONo, ProfileProperty>;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ProxyObject {
    pub role: String,
    pub path: String,
    pub class: String,
    pub ono: u32,
    pub value: Option<PropertyValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ProxyTree {
    pub mac: MacAddress,
    pub name: String,
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    pub device_profile: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_revision: Option<String>,
    pub profile_warning: Option<String>,
    #[serde(default, skip_serializing_if = "AdapterSettings::is_empty")]
    pub settings: AdapterSettings,
    pub objects: Vec<ProxyObject>,
}

pub(super) struct MappedObject {
    pub object: ProxyObject,
    pub property: Option<ProfileProperty>,
}

pub(super) fn describe(
    spec: &DeviceSpec,
    bindings: &PropertyBindings,
) -> Result<Vec<MappedObject>, RuntimeError> {
    with_device(spec, |device| {
        let tree = device.tree().topology();
        let mut objects: Vec<_> = tree
            .nodes()
            .iter()
            .map(|node| {
                let ono = node.object_number();
                MappedObject {
                    object: ProxyObject {
                        role: node.role().as_str().to_owned(),
                        path: role_path(tree, ono),
                        class: node.class().name.to_owned(),
                        ono: ono.0,
                        value: None,
                        position_name: None,
                        error: None,
                    },
                    property: bindings.get(&ono).cloned(),
                }
            })
            .collect();
        objects.sort_unstable_by_key(|mapped| mapped.object.ono);
        objects
    })
    .map_err(RuntimeError::Build)
}

fn role_path(tree: Topology<'_>, ono: ONo) -> String {
    let mut roles = Vec::new();
    let mut parent = ono;
    while let Some(node) = tree.get(parent) {
        if node.is_root_block() {
            break;
        }
        roles.push(node.role());
        parent = node.owner();
    }
    roles.reverse();
    roles
        .iter()
        .map(|role| role.as_str())
        .collect::<Vec<_>>()
        .join("/")
}

impl Gateway {
    pub async fn show_proxy(self: &Arc<Self>, mac: MacAddress) -> Result<ProxyTree, ProxyError> {
        let (proxy, mapped_objects, _) = self.presented_proxy(mac).await?;
        let mut objects = Vec::with_capacity(mapped_objects.len());
        for mapped in mapped_objects.iter() {
            let object = match self.read_proxy_object(mac, mapped).await {
                Ok(object) => object,
                Err(error) => ProxyObject {
                    error: Some(error.to_string()),
                    ..mapped.object.clone()
                },
            };
            objects.push(object);
        }
        let endpoint = {
            let state = self.state.lock().await;
            let device = &state.devices[&mac];
            device.session.as_ref().map(|_| device.endpoint.to_string())
        };
        Ok(ProxyTree {
            mac,
            name: proxy.name,
            port: proxy.port,
            endpoint,
            device_profile: proxy.device_profile,
            device_revision: proxy.device_revision,
            profile_warning: proxy.profile_warning,
            settings: proxy.settings,
            objects,
        })
    }

    pub async fn get_proxy_value(
        self: &Arc<Self>,
        mac: MacAddress,
        path: &str,
    ) -> Result<ProxyObject, ProxyError> {
        let (_, objects, _) = self.presented_proxy(mac).await?;
        let (mapped, _) = resolve_property(&objects, path)?;
        self.read_proxy_object(mac, mapped)
            .await
            .map_err(ProxyError::Read)
    }

    pub async fn set_proxy_value(
        self: &Arc<Self>,
        mac: MacAddress,
        path: &str,
        input: PropertySetting,
    ) -> Result<ProxyObject, ProxyError> {
        let (_, objects, source) = self.presented_proxy(mac).await?;
        let (mapped, property) = resolve_property(&objects, path)?;
        let setting = property.class.setting(input)?;
        let value = source
            .write(ONo(mapped.object.ono), property, setting, None)
            .map_err(|error| {
                if let NativeCommandError::Transport(detail) = &error
                    && detail.kind() == io::ErrorKind::InvalidInput
                {
                    return ProxyError::InvalidValue(detail.to_string());
                }
                ProxyError::Write(error)
            })?
            .await
            .map_err(|error| {
                ProxyError::Write(NativeCommandError::Transport(
                    io::Error::other(error).into(),
                ))
            })?
            .map_err(ProxyError::Write)?;
        Ok(mapped.with_value(Some(value)))
    }

    async fn read_proxy_object(
        self: &Arc<Self>,
        mac: MacAddress,
        mapped: &MappedObject,
    ) -> Result<ProxyObject, NativeCommandError> {
        let value = match &mapped.property {
            Some(property) if property.class.is_action() => {
                let state = self.state.lock().await;
                let device = state
                    .devices
                    .get(&mac)
                    .ok_or(NativeCommandError::UnknownMac)?;
                Some(device.values.action(&property.address))
            }
            Some(property) => Some(self.read_native_property(mac, &property.address).await?),
            None => None,
        };
        Ok(mapped.with_value(value))
    }
}

impl MappedObject {
    fn with_value(&self, value: Option<PropertyValue>) -> ProxyObject {
        let position_name = match (
            value.as_ref(),
            self.property.as_ref().map(|property| property.class),
        ) {
            (
                Some(PropertyValue::Switch { switch }),
                Some(PropertyClass::Switch { positions, .. }),
            ) => switch
                .checked_sub(1)
                .and_then(|index| positions.get(usize::from(index)))
                .map(|&name| name.to_owned()),
            _ => None,
        };
        ProxyObject {
            value,
            position_name,
            ..self.object.clone()
        }
    }
}

fn resolve_property<'a>(
    objects: &'a [MappedObject],
    path: &str,
) -> Result<(&'a MappedObject, &'a ProfileProperty), ProxyError> {
    objects
        .iter()
        .filter(|mapped| mapped.object.path == path)
        .find_map(|mapped| mapped.property.as_ref().map(|property| (mapped, property)))
        .ok_or_else(|| ProxyError::UnknownRolePath(path.to_owned()))
}

#[cfg(test)]
mod serialization_tests {
    use serde_json::json;

    use super::{PropertySetting, PropertyValue, ProxyObject};

    #[test]
    fn proxy_object_values_round_trip_as_distinct_kinds() {
        for (class, value, json) in [
            ("OcaGain", PropertyValue::Gain(0.5), json!(0.5)),
            ("OcaMute", PropertyValue::Mute(false), json!(false)),
            (
                "OcaPanBalance",
                PropertyValue::PanBalance { pan_balance: 0.5 },
                json!({"pan_balance": 0.5}),
            ),
            (
                "OcaSwitch",
                PropertyValue::Switch { switch: 1 },
                json!({"switch": 1}),
            ),
        ] {
            let object = ProxyObject {
                role: "Test".into(),
                path: "Block/Test".into(),
                class: class.into(),
                ono: 4096,
                value: Some(value.clone()),
                position_name: None,
                error: None,
            };
            let encoded = serde_json::to_value(object).unwrap();
            assert_eq!(encoded["value"], json);
            let decoded: ProxyObject = serde_json::from_value(encoded).unwrap();
            assert_eq!(decoded.value, Some(value));
        }
    }

    #[test]
    fn settings_round_trip_as_json_scalars_for_the_target_class() {
        for (value, json) in [
            (PropertySetting::Number(-6.05), json!(-6.05)),
            (PropertySetting::Number(0.5), json!(0.5)),
            (PropertySetting::Number(2.0), json!(2.0)),
            (PropertySetting::Boolean(true), json!(true)),
            (PropertySetting::Text("On".into()), json!("On")),
        ] {
            assert_eq!(serde_json::to_value(value).unwrap(), json);
            let decoded: PropertySetting = serde_json::from_value(json.clone()).unwrap();
            assert_eq!(serde_json::to_value(decoded).unwrap(), json);
        }
    }
}
