use std::{
    io,
    sync::{Arc, OnceLock, Weak},
};

use oca_device::{
    oca_classes::{OCA_GAIN, OCA_MUTE, OCA_PAN_BALANCE, OCA_SWITCH},
    oca_codec::{Decode, Encode, OcaList, OcaString, SliceWriter, Writer},
    oca_core::{
        BackingResult, Completion, CompletionTicket, MethodError, PendingProperty, PropertyBacking,
    },
    oca_types::{ONo, OcaMuteState, OcaStatus, PropertyId},
};
use oca_factory::{CompletionHandle, DeviceRuntime, InjectionHandle};
use tokio::{runtime::Handle, task::JoinHandle};

use crate::{
    Gateway, KnownDevice, MacAddress, NativeCommandError, ObjectAddress, ProfileProperty,
    PropertyClass, PropertyValue,
    device_profile::MAX_PROPERTY_TEXT,
    native_devices::WriteOutcome,
    proxy_values::ValueCache,
    transaction_queue::{Priority, TransactionQueue},
};

const GAIN_PROPERTY_ID: PropertyId = PropertyId::new(OCA_GAIN.def_level, 1);
const MUTE_STATE_PROPERTY_ID: PropertyId = PropertyId::new(OCA_MUTE.def_level, 1);
const PAN_BALANCE_POSITION_ID: PropertyId = PropertyId::new(OCA_PAN_BALANCE.def_level, 1);
const SWITCH_POSITION_ID: PropertyId = PropertyId::new(OCA_SWITCH.def_level, 1);
// Switch position names are fixed by the Device Profile.
const SWITCH_NAMES_ID: PropertyId = PropertyId::new(OCA_SWITCH.def_level, 2);

pub(super) struct ProxyPropertySource {
    gateway: Weak<Gateway>,
    executor: Handle,
    mac: MacAddress,
    adapter: usize,
    values: Arc<ValueCache>,
    queue: Arc<TransactionQueue>,
    handles: OnceLock<(CompletionHandle, InjectionHandle)>,
}

impl ProxyPropertySource {
    pub(super) fn new(gateway: &Arc<Gateway>, mac: MacAddress, device: &KnownDevice) -> Arc<Self> {
        Arc::new(Self {
            gateway: Arc::downgrade(gateway),
            executor: Handle::current(),
            mac,
            adapter: device.adapter,
            values: Arc::clone(&device.values),
            queue: Arc::clone(&device.transactions),
            handles: OnceLock::new(),
        })
    }

    pub(super) fn backing(
        self: &Arc<Self>,
        property: ProfileProperty,
    ) -> Box<dyn PropertyBacking + Send> {
        Box::new(ObjectBacking {
            source: Arc::clone(self),
            property,
        })
    }

    pub(super) fn attach_runtime(&self, runtime: &DeviceRuntime) {
        self.handles
            .set((runtime.completion_handle(), runtime.injection_handle()))
            .unwrap();
    }

    // Called with the Native Device's queue held until the stack verifies the sample.
    pub(super) async fn publish_read(
        self: Arc<Self>,
        ono: ONo,
        address: ObjectAddress,
        class: PropertyClass,
        value: PropertyValue,
    ) {
        let _ = tokio::task::spawn_blocking(move || {
            let _publication = self.values.publish(&address, value.clone());
            if let Some((_, injection)) = self.handles.get() {
                self.inject_change(injection, ono, &address, class, value);
            } else {
                self.values.retry_publication(&address);
            }
        })
        .await;
    }

    pub(super) fn write(
        self: &Arc<Self>,
        ono: ONo,
        property: &ProfileProperty,
        setting: PropertyValue<f64>,
        ticket: Option<CompletionTicket>,
    ) -> Result<JoinHandle<Result<PropertyValue, NativeCommandError>>, NativeCommandError> {
        let gateway = self.gateway.upgrade().ok_or_else(|| {
            NativeCommandError::Transport(io::Error::other("the Gateway is shutting down").into())
        })?;
        let relocation = gateway.adapters[self.adapter]
            .adapter
            .prepare_property_write(&property.address, &setting)?;
        let (completion, injection) = self.handles.get().cloned().ok_or_else(|| {
            NativeCommandError::Transport(io::Error::other("Proxy Device is starting").into())
        })?;
        let source = Arc::clone(self);
        let mac = self.mac;
        let property = property.clone();
        let transaction = gateway.reserve_transaction(self.mac, &self.queue, Priority::Write);
        Ok(self.executor.spawn(async move {
            let transaction = transaction.acquire().await;
            let WriteOutcome {
                result,
                rediscover_with,
                updates,
                refresh,
            } = gateway
                .write_native_property(mac, &property, setting, relocation)
                .await;
            if result.is_ok() || ticket.is_some() {
                let confirmed = result.as_ref().ok().cloned();
                // Keep the queue held until the stack has read the confirmed value.
                let source = Arc::clone(&source);
                let _ = tokio::task::spawn_blocking(move || {
                    let _publication = confirmed
                        .as_ref()
                        .map(|value| source.values.publish(&property.address, value.clone()));
                    match ticket {
                        // The stack publishes the effective value on successful Set completion.
                        Some(ticket) => {
                            let status = if confirmed.is_some() {
                                OcaStatus::Ok
                            } else {
                                OcaStatus::DeviceError
                            };
                            if let Ok(receipt) =
                                completion.complete(ticket, Completion::Status(status))
                            {
                                let _ = receipt.recv();
                            }
                        }
                        None => {
                            if let Some(value) = confirmed {
                                source.inject_change(
                                    &injection,
                                    ono,
                                    &property.address,
                                    property.class,
                                    value,
                                );
                            }
                        }
                    }
                })
                .await;
            }
            for (ono, address, class, value) in updates {
                Arc::clone(&source)
                    .publish_read(ono, address, class, value)
                    .await;
            }
            if !refresh.is_empty() {
                gateway.schedule_followup(mac, refresh).await;
            }
            if let Some(adapter) = rediscover_with {
                gateway.rediscover_after_write(mac, adapter, transaction);
            }
            result
        }))
    }

    fn inject_change(
        &self,
        injection: &InjectionHandle,
        ono: ONo,
        address: &ObjectAddress,
        class: PropertyClass,
        value: PropertyValue,
    ) {
        let inject = || -> Result<(), String> {
            let mut buffer = [0; MAX_PROPERTY_TEXT as usize + 2];
            let mut out = SliceWriter::new(&mut buffer);
            encode_value(&value, &mut out).map_err(|error| format!("{:?}", error.status()))?;
            let receipt = injection
                .inject_property_changed(ono, property_id(class), out.written())
                .map_err(|error| error.to_string())?;
            receipt
                .recv()
                .map_err(|error| error.to_string())?
                .map_err(|status| format!("{status:?}"))?;
            Ok(())
        };
        if let Err(error) = inject() {
            self.values.retry_publication(address);
            eprintln!("Injecting {address} for {} failed: {error}", self.mac);
        }
    }
}

struct ObjectBacking {
    source: Arc<ProxyPropertySource>,
    property: ProfileProperty,
}

impl PropertyBacking for ObjectBacking {
    fn backs(&self, _: ONo, property: PropertyId) -> bool {
        property == property_id(self.property.class)
            || (property == SWITCH_NAMES_ID
                && matches!(self.property.class, PropertyClass::Switch { .. }))
    }

    fn read(&self, _: ONo, id: PropertyId, out: &mut dyn Writer) -> Result<(), MethodError> {
        if id == SWITCH_NAMES_ID
            && let PropertyClass::Switch { positions, .. } = self.property.class
        {
            let names: Vec<_> = positions.iter().map(|name| OcaString::new(name)).collect();
            OcaList::new(&names).encode(out)?;
            return Ok(());
        }
        if self.property.class.is_action() {
            return encode_value(&self.source.values.action(&self.property.address), out);
        }
        let value = self
            .source
            .values
            .backing_value(&self.property.address)
            .ok_or(MethodError::DEVICE_ERROR)?;
        encode_value(&value, out)
    }

    fn read_command(
        &self,
        ono: ONo,
        id: PropertyId,
        out: &mut dyn Writer,
    ) -> Result<BackingResult, MethodError> {
        if id == SWITCH_NAMES_ID || self.property.class.is_action() {
            self.read(ono, id, out)?;
            return Ok(BackingResult::Ready);
        }
        if let Some(value) = self.source.values.for_get(&self.property.address) {
            encode_value(&value.ok_or(MethodError::DEVICE_ERROR)?, out)?;
            Ok(BackingResult::Ready)
        } else {
            Ok(BackingResult::Pending)
        }
    }

    fn write_command(
        &mut self,
        _: ONo,
        id: PropertyId,
        _: &[u8],
    ) -> Result<BackingResult, MethodError> {
        if id == SWITCH_NAMES_ID || self.property.class.is_read_only() {
            return Err(MethodError::NOT_IMPLEMENTED);
        }
        Ok(BackingResult::Pending)
    }

    fn deferred(
        &mut self,
        ono: ONo,
        _: PropertyId,
        operation: PendingProperty<'_>,
        ticket: CompletionTicket,
    ) -> Result<(), MethodError> {
        if let PendingProperty::Set(bytes) = operation {
            let setting = match self.property.class {
                PropertyClass::Delay { .. }
                | PropertyClass::Frequency { .. }
                | PropertyClass::FloatActuator { .. } => PropertyValue::Float {
                    // Preserve decimal values when converting seconds to milliseconds.
                    number: f32::decode_exact(bytes)?
                        .to_string()
                        .parse()
                        .map_err(|_| MethodError::BAD_FORMAT)?,
                },
                PropertyClass::JsonActuator | PropertyClass::JsonAction => PropertyValue::Json {
                    json: oca_factory::decode_json_value(bytes, MAX_PROPERTY_TEXT)?,
                },
                class if class.is_read_only() => return Err(MethodError::NOT_IMPLEMENTED),
                PropertyClass::Gain { .. } => {
                    let db = f32::decode_exact(bytes)?;
                    // Preserve the shortest decimal for the Controller's f32.
                    // Widening the binary value directly can move a decimal halfway value.
                    PropertyValue::Gain(
                        db.to_string()
                            .parse()
                            .map_err(|_| MethodError::DEVICE_ERROR)?,
                    )
                }
                PropertyClass::Mute { .. } => {
                    PropertyValue::Mute(OcaMuteState::decode_exact(bytes)? == OcaMuteState::Muted)
                }
                PropertyClass::PanBalance { .. } => PropertyValue::PanBalance {
                    pan_balance: f64::from(f32::decode_exact(bytes)?),
                },
                PropertyClass::Switch { positions, .. } => {
                    let switch = u16::decode_exact(bytes)?;
                    if switch == 0 || usize::from(switch) > positions.len() {
                        return Err(MethodError::OUT_OF_RANGE);
                    }
                    PropertyValue::Switch { switch }
                }
                _ => return Err(MethodError::NOT_IMPLEMENTED),
            };
            self.source
                .write(ono, &self.property, setting, Some(ticket))
                .map_err(|error| match error {
                    NativeCommandError::Transport(error)
                        if error.kind() == io::ErrorKind::InvalidInput =>
                    {
                        MethodError::BAD_FORMAT
                    }
                    _ => MethodError::DEVICE_ERROR,
                })?;
            return Ok(());
        }
        let source = Arc::clone(&self.source);
        let (completion, _) = source.handles.get().cloned().ok_or_else(|| {
            eprintln!(
                "Proxy Device for {} has no property completion handle",
                source.mac
            );
            MethodError::DEVICE_ERROR
        })?;
        let gateway = source.gateway.upgrade().ok_or(MethodError::DEVICE_ERROR)?;
        let address = self.property.address.clone();
        self.source.executor.spawn(async move {
            let value = gateway.read_native_property(source.mac, &address).await;
            let mut bytes = [0; MAX_PROPERTY_TEXT as usize + 2];
            let mut out = SliceWriter::new(&mut bytes);
            let result = match value {
                Ok(value) => match encode_value(&value, &mut out) {
                    Ok(()) => Completion::Value(out.written()),
                    Err(error) => Completion::Status(error.status()),
                },
                Err(_) => Completion::Status(OcaStatus::DeviceError),
            };
            let _ = completion.complete(ticket, result);
        });
        Ok(())
    }
}

fn property_id(class: PropertyClass) -> PropertyId {
    match class {
        PropertyClass::Gain { .. } => GAIN_PROPERTY_ID,
        PropertyClass::Mute { .. } => MUTE_STATE_PROPERTY_ID,
        PropertyClass::PanBalance { .. } => PAN_BALANCE_POSITION_ID,
        PropertyClass::Switch { .. } => SWITCH_POSITION_ID,
        PropertyClass::Delay { .. } | PropertyClass::Frequency { .. } => PropertyId::new(4, 1),
        _ => PropertyId::new(5, 1),
    }
}

fn encode_value(value: &PropertyValue, out: &mut dyn Writer) -> Result<(), MethodError> {
    match value {
        PropertyValue::Gain(db) => db.encode(out)?,
        PropertyValue::Mute(true) => OcaMuteState::Muted.encode(out)?,
        PropertyValue::Mute(false) => OcaMuteState::Unmuted.encode(out)?,
        PropertyValue::PanBalance { pan_balance } => pan_balance.encode(out)?,
        PropertyValue::Switch { switch } => switch.encode(out)?,
        PropertyValue::Float { number } => number.encode(out)?,
        PropertyValue::Boolean { boolean } => boolean.encode(out)?,
        PropertyValue::Text(text) => {
            if text.len() > usize::from(MAX_PROPERTY_TEXT) {
                return Err(MethodError::OUT_OF_RANGE);
            }
            OcaString::new(text).encode(out)?;
        }
        PropertyValue::Json { json } => {
            let bytes = oca_factory::encode_json_value(json, MAX_PROPERTY_TEXT)?;
            out.write_bytes(&bytes)?;
        }
    }
    Ok(())
}
