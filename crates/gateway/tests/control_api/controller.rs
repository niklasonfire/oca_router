use std::net::Ipv4Addr;

use oca_device::{
    oca_codec::{
        Decode, Encode, FrameReader, Message, OcaBlob, OcaEvent, Ocp1Body, Ocp1Command,
        Ocp1KeepAlive, Ocp1Parameters, PduRef, Reader,
    },
    oca_types::{
        EventId, Handle, MethodId, ONo, OcaMuteState, OcaNotificationDeliveryMode,
        OcaPropertyChangeType, OcaStatus, PropertyId,
    },
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

use super::PROCESS_TIMEOUT;

const PROPERTY_CHANGED: EventId = EventId::new(1, 1);

pub(super) struct Controller<'a> {
    stream: TcpStream,
    frames: FrameReader<'a>,
    handle: u32,
}

impl<'a> Controller<'a> {
    pub(super) async fn connect(port: u16, storage: &'a mut [u8]) -> Self {
        let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
            .await
            .unwrap();
        let mut controller = Self {
            stream,
            frames: FrameReader::new(storage),
            handle: 0,
        };
        controller.send(&Ocp1KeepAlive::from_millis(30_000)).await;
        controller
            .read(|message| matches!(message, Message::KeepAlive(_)).then_some(()))
            .await;
        controller
    }

    pub(super) async fn send(&mut self, message: &impl Ocp1Body) {
        let wire = PduRef::single(message).encode_to_vec().unwrap();
        self.stream.write_all(&wire).await.unwrap();
    }

    pub(super) async fn read<T>(&mut self, mut inspect: impl FnMut(Message<'_>) -> Option<T>) -> T {
        timeout(PROCESS_TIMEOUT, async {
            let mut buffer = [0; 1024];
            loop {
                while let Some(pdu) = self.frames.next_pdu().unwrap() {
                    for message in pdu.messages() {
                        if let Some(result) = inspect(message.unwrap()) {
                            return result;
                        }
                    }
                }
                let read = self.stream.read(&mut buffer).await.unwrap();
                assert_ne!(read, 0, "Proxy Device closed its Controller session");
                assert_eq!(self.frames.push(&buffer[..read]), read);
            }
        })
        .await
        .expect("timed out waiting for the Proxy Device")
    }

    pub(super) fn next_handle(&mut self) -> Handle {
        self.handle += 1;
        Handle::new(self.handle)
    }

    pub(super) async fn command(
        &mut self,
        target: ONo,
        method: MethodId,
        count: u8,
        parameters: &[u8],
    ) -> (OcaStatus, Vec<u8>) {
        let handle = self.next_handle();
        self.send(&Ocp1Command::new(
            true,
            handle,
            target,
            method,
            Ocp1Parameters::new(count, parameters).unwrap(),
        ))
        .await;
        self.read(|message| match message {
            Message::Response(response) if response.handle == handle => {
                Some((response.status, response.parameters.data().to_vec()))
            }
            _ => None,
        })
        .await
    }

    pub(super) async fn subscribe_property_changes(&mut self, target: ONo) {
        let mut parameters = OcaEvent {
            emitter_o_no: target.0,
            event_id: PROPERTY_CHANGED,
        }
        .encode_to_vec()
        .unwrap();
        OcaNotificationDeliveryMode::Normal
            .encode(&mut parameters)
            .unwrap();
        OcaBlob(&[]).encode(&mut parameters).unwrap();
        let (status, _) = self
            .command(ONo::new(4), MethodId::new(3, 8), 3, &parameters)
            .await;
        assert_eq!(status, OcaStatus::Ok);
    }

    pub(super) async fn mute_changes(&mut self, count: usize) -> Vec<(ONo, OcaMuteState)> {
        let mut changes = Vec::new();
        self.read(|message| {
            let Message::Notification2(event) = message else {
                return None;
            };
            assert_eq!(event.event, PROPERTY_CHANGED);
            let mut reader = Reader::new(event.data);
            assert_eq!(
                PropertyId::decode(&mut reader).unwrap(),
                PropertyId::new(4, 1)
            );
            let value = OcaMuteState::decode(&mut reader).unwrap();
            assert_eq!(
                OcaPropertyChangeType::decode(&mut reader).unwrap(),
                OcaPropertyChangeType::CurrentChanged
            );
            reader.expect_exhausted().unwrap();
            changes.push((event.emitter, value));
            (changes.len() == count).then(|| std::mem::take(&mut changes))
        })
        .await
    }
}
