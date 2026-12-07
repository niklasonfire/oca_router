use std::{borrow::Cow, io};

/// Frames vendor messages and defines their Native command representation.
pub trait Codec: Send + Sync {
    type Message: Send + Sync;
    type Messages: IntoIterator<Item = Self::Message> + Send;

    fn encode<'a>(&self, message: &'a Self::Message) -> io::Result<Cow<'a, [u8]>>;

    /// Consume a chunk of bytes, yielding any complete, decodable messages.
    /// A stream Codec can keep unfinished frames for the next chunk.
    fn decode(&mut self, bytes: &[u8]) -> Self::Messages;

    fn parse_native_command(&self, text: &str) -> io::Result<Self::Message>;
    fn render_native_reply(&self, message: Self::Message) -> String;
}

/// Treats each datagram as one UTF-8 message, preserving newlines as text.
pub struct TextLineCodec;

impl Codec for TextLineCodec {
    type Message = String;
    type Messages = Option<String>;

    fn encode<'a>(&self, message: &'a String) -> io::Result<Cow<'a, [u8]>> {
        Ok(Cow::Borrowed(message.as_bytes()))
    }

    fn decode(&mut self, bytes: &[u8]) -> Option<String> {
        str::from_utf8(bytes).ok().map(str::to_owned)
    }

    fn parse_native_command(&self, text: &str) -> io::Result<String> {
        Ok(text.to_owned())
    }

    fn render_native_reply(&self, message: String) -> String {
        message
    }
}
