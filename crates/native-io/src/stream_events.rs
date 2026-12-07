use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

use tokio::sync::mpsc;

use crate::{ConnectionId, Endpoint, Received, StreamEvent};

/// Connection transitions and the latest pending message for each push key.
pub struct StreamEvents<M> {
    buffer: Arc<Mutex<Buffer<M>>>,
    wake: mpsc::Receiver<()>,
}

type PushKey<M> = dyn Fn(&M) -> Option<usize> + Send + Sync;

pub(super) struct EventSender<M> {
    buffer: Arc<Mutex<Buffer<M>>>,
    wake: mpsc::Sender<()>,
    slots: usize,
    key: Box<PushKey<M>>,
}

struct Buffer<M> {
    disconnected: bool,
    connected: Option<ConnectionId>,
    proven: Option<(ConnectionId, Endpoint)>,
    messages: VecDeque<(usize, Received<M>)>,
}

pub(super) fn channel<M>(
    slots: usize,
    key: impl Fn(&M) -> Option<usize> + Send + Sync + 'static,
) -> (EventSender<M>, StreamEvents<M>) {
    let (wake, ready) = mpsc::channel(1);
    let buffer = Arc::new(Mutex::new(Buffer {
        disconnected: false,
        connected: None,
        proven: None,
        messages: VecDeque::new(),
    }));
    (
        EventSender {
            buffer: buffer.clone(),
            wake,
            slots,
            key: Box::new(key),
        },
        StreamEvents {
            buffer,
            wake: ready,
        },
    )
}

impl<M> EventSender<M> {
    pub async fn closed(&self) {
        self.wake.closed().await;
    }

    pub fn connected(&self, id: ConnectionId) {
        self.buffer.lock().unwrap().connected = Some(id);
        let _ = self.wake.try_send(());
    }

    pub fn proven(&self, id: ConnectionId, endpoint: Endpoint) {
        self.buffer.lock().unwrap().proven = Some((id, endpoint));
        let _ = self.wake.try_send(());
    }

    pub fn disconnected(&self) {
        let mut buffer = self.buffer.lock().unwrap();
        buffer.disconnected = true;
        buffer.connected = None;
        buffer.proven = None;
        // Drop undelivered pushes from the dead connection. The consumer
        // recovers the Native Device state by resync, which observes current values
        // and does not replay intermediate changes.
        buffer.messages.clear();
        let _ = self.wake.try_send(());
    }

    pub fn push(&self, message: Received<M>) {
        let Some(key) = (self.key)(&message.message).filter(|&key| key < self.slots) else {
            return;
        };
        let mut buffer = self.buffer.lock().unwrap();
        if let Some(position) = buffer.messages.iter().position(|&(slot, _)| slot == key) {
            buffer.messages.remove(position);
        }
        buffer.messages.push_back((key, message));
        let _ = self.wake.try_send(());
    }
}

impl<M> StreamEvents<M> {
    /// This receive is cancellation-safe. Connection transitions precede
    /// updates from the new connection.
    pub async fn recv(&mut self) -> Option<StreamEvent<M>> {
        loop {
            let event = {
                let mut buffer = self.buffer.lock().unwrap();
                if std::mem::take(&mut buffer.disconnected) {
                    Some(StreamEvent::Disconnected)
                } else if let Some(id) = buffer.connected.take() {
                    Some(StreamEvent::Connected(id))
                } else if let Some((id, endpoint)) = buffer.proven.take() {
                    Some(StreamEvent::Proven(id, endpoint))
                } else {
                    buffer
                        .messages
                        .pop_front()
                        .map(|(_, message)| StreamEvent::Message(message))
                }
            };
            if event.is_some() {
                return event;
            }
            self.wake.recv().await?;
        }
    }
}
