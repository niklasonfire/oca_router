use std::{borrow::Cow, io};

use native_io::Codec;
use serde_json::Value;

pub(crate) struct JsonDatagram {
    text: String,
    pub value: Value,
}

impl From<Value> for JsonDatagram {
    fn from(value: Value) -> Self {
        Self {
            text: value.to_string(),
            value,
        }
    }
}

pub(crate) struct JsonDatagramCodec;

impl Codec for JsonDatagramCodec {
    type Message = JsonDatagram;
    type Messages = Option<JsonDatagram>;

    fn encode<'a>(&self, message: &'a JsonDatagram) -> io::Result<Cow<'a, [u8]>> {
        Ok(Cow::Borrowed(message.text.as_bytes()))
    }

    fn decode(&mut self, bytes: &[u8]) -> Option<JsonDatagram> {
        self.parse_native_command(str::from_utf8(bytes).ok()?).ok()
    }

    fn parse_native_command(&self, text: &str) -> io::Result<JsonDatagram> {
        Ok(JsonDatagram {
            value: serde_json::from_str(text)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?,
            text: text.to_owned(),
        })
    }

    fn render_native_reply(&self, message: JsonDatagram) -> String {
        message.text
    }
}
