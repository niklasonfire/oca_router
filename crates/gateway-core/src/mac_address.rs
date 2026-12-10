use std::{borrow::Cow, fmt, str::FromStr};

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct MacAddress([u8; 6]);

impl MacAddress {
    pub fn is_unicast(self) -> bool {
        !self.is_zero() && self.0[0] & 1 == 0
    }

    pub(crate) fn is_zero(self) -> bool {
        self.0 == [0; 6]
    }

    pub(crate) fn suffix(self) -> String {
        let [.., high, low] = self.0;
        format!("{high:02X}{low:02X}")
    }
}

impl FromStr for MacAddress {
    type Err = &'static str;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        const INVALID_MAC: &str =
            "expected a MAC address of 12 hex digits or six colon-separated octets";
        let hex = if text.len() == 17
            && text
                .as_bytes()
                .iter()
                .skip(2)
                .step_by(3)
                .all(|&b| b == b':')
        {
            Cow::Owned(text.replace(':', ""))
        } else {
            Cow::Borrowed(text)
        };
        if hex.len() != 12 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(INVALID_MAC);
        }

        let mut octets = [0; 6];
        for (index, octet) in octets.iter_mut().enumerate() {
            let start = 2 * index;
            *octet = u8::from_str_radix(&hex[start..start + 2], 16).map_err(|_| INVALID_MAC)?;
        }
        Ok(Self(octets))
    }
}

impl TryFrom<String> for MacAddress {
    type Error = &'static str;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

impl From<MacAddress> for String {
    fn from(mac: MacAddress) -> Self {
        mac.to_string()
    }
}

impl fmt::Display for MacAddress {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [a, b, c, d, e, f] = self.0;
        write!(out, "{a:02X}:{b:02X}:{c:02X}:{d:02X}:{e:02X}:{f:02X}")
    }
}
