use std::{future::Future, io, time::Duration};

use tokio::time::sleep;

use crate::{Codec, Transport};

/// A request/reply exchange of vendor messages with a Native Device.
pub trait Interaction {
    type Message;

    fn send(&self, message: &Self::Message) -> impl Future<Output = io::Result<()>> + Send;

    /// Send a request, then wait up to `reply_timeout` for a matching message.
    /// The Adapter returns `None` for unrelated messages and `Some` for a matched
    /// result, which may be an error when the matching reply contains invalid data.
    fn request<T: Send>(
        &mut self,
        message: &Self::Message,
        reply_timeout: Duration,
        accept: impl Fn(Self::Message) -> Option<io::Result<T>> + Send,
    ) -> impl Future<Output = io::Result<T>> + Send;
}

/// A sequential request/reply Interaction without push.
///
/// It discards undecodable and unmatched messages. Once it finds a match, it
/// drops the rest of the received chunk. A stream or push Interaction must
/// keep undelivered messages for later handling.
pub struct RequestReply<T, C> {
    transport: T,
    codec: C,
    receive_capacity: usize,
}

impl<T: Transport, C: Codec> RequestReply<T, C> {
    /// Set the maximum bytes to read from the Transport at a time.
    pub fn new(transport: T, codec: C, receive_capacity: usize) -> Self {
        Self {
            transport,
            codec,
            receive_capacity,
        }
    }
}

impl<T: Transport, C: Codec> Interaction for RequestReply<T, C> {
    type Message = C::Message;

    async fn send(&self, message: &Self::Message) -> io::Result<()> {
        let bytes = self.codec.encode(message)?;
        self.transport.send(&bytes).await
    }

    async fn request<R: Send>(
        &mut self,
        message: &Self::Message,
        reply_timeout: Duration,
        accept: impl Fn(Self::Message) -> Option<io::Result<R>> + Send,
    ) -> io::Result<R> {
        self.send(message).await?;
        let deadline = sleep(reply_timeout);
        tokio::pin!(deadline);
        let mut buffer = vec![0; self.receive_capacity];
        loop {
            let len = tokio::select! {
                biased;
                _ = &mut deadline => return Err(io::Error::new(io::ErrorKind::TimedOut, "Native command timed out")),
                received = self.transport.receive(&mut buffer) => received?,
            };
            if let Some(result) = self
                .codec
                .decode(&buffer[..len])
                .into_iter()
                .find_map(&accept)
            {
                return result;
            }
        }
    }
}
