use std::{
    fmt, io,
    net::{Ipv4Addr, SocketAddr},
    str::FromStr,
};

use serde::{Deserialize, Deserializer, Serialize};

/// Where a Transport reaches a Native Device. The Adapter chooses the Transport.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[non_exhaustive]
pub enum Endpoint {
    HostPort {
        #[serde(deserialize_with = "deserialize_host")]
        host: String,
        port: u16,
    },
}

impl Endpoint {
    /// Parse a host and port, using the Adapter's port when the input omits it.
    pub fn parse_host_port(input: &str, default_port: Option<u16>) -> Result<Self, &'static str> {
        let (host, port, ipv6) = if let Some(bracketed) = input.strip_prefix('[') {
            let (host, suffix) = bracketed
                .split_once(']')
                .ok_or("missing closing IPv6 bracket")?;
            let port = if suffix.is_empty() {
                None
            } else {
                Some(
                    suffix
                        .strip_prefix(':')
                        .ok_or("expected a port after the IPv6 bracket")?,
                )
            };
            (host, port, true)
        } else if let Some((host, port)) = input.split_once(':') {
            if port.contains(':') {
                return Err("put IPv6 addresses in brackets");
            }
            (host, Some(port), false)
        } else {
            (input, None, false)
        };
        let port = match port {
            Some(port) if port.bytes().all(|byte| byte.is_ascii_digit()) => port.parse().ok(),
            Some(_) => None,
            None => Some(default_port.ok_or("a port is required for this Adapter")?),
        }
        .filter(|&port| port != 0)
        .ok_or("port must be a number from 1 to 65535")?;
        if ipv6 {
            return format!("[{host}]:{port}")
                .parse::<std::net::SocketAddrV6>()
                .map(|address| Self::from(SocketAddr::V6(address)))
                .map_err(|_| "invalid IPv6 address");
        }
        if let Some(address) = parse_decimal_ipv4(host) {
            return Ok(Self::HostPort {
                host: address.to_string(),
                port,
            });
        }
        // A resolver may interpret legacy inet_aton spellings as addresses. Only
        // accept IPv4 through the dotted-quad parser above.
        let labels = host.trim_end_matches('.').split('.');
        if labels.clone().take(5).count() <= 4 && labels.clone().all(ipv4_number) {
            return Err("invalid IPv4 address");
        }
        if !valid_hostname(host) {
            return Err("expected an IPv4 address or hostname");
        }
        Ok(Self::HostPort {
            host: host.to_owned(),
            port,
        })
    }

    pub async fn socket_addresses(&self) -> io::Result<impl Iterator<Item = SocketAddr>> {
        tokio::net::lookup_host(self.to_string()).await
    }
}

impl FromStr for Endpoint {
    type Err = &'static str;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        Self::parse_host_port(input, None)
    }
}

fn ipv4_number(label: &str) -> bool {
    let hex = label
        .strip_prefix("0x")
        .or_else(|| label.strip_prefix("0X"));
    match hex {
        Some(hex) => !hex.is_empty() && hex.bytes().all(|byte| byte.is_ascii_hexdigit()),
        None => !label.is_empty() && label.bytes().all(|byte| byte.is_ascii_digit()),
    }
}

fn valid_hostname(host: &str) -> bool {
    let name = host.strip_suffix('.').unwrap_or(host);
    name.len() <= 253
        && !name.rsplit('.').next().is_some_and(ipv4_number)
        && name.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

impl From<SocketAddr> for Endpoint {
    fn from(address: SocketAddr) -> Self {
        Self::HostPort {
            host: socket_host(address),
            port: address.port(),
        }
    }
}

fn socket_host(address: SocketAddr) -> String {
    match address {
        SocketAddr::V6(address) if address.scope_id() != 0 => {
            format!("{}%{}", address.ip(), address.scope_id())
        }
        _ => address.ip().to_string(),
    }
}

fn deserialize_host<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let host = String::deserialize(deserializer)?;
    let canonical = if host.contains(':') {
        // SocketAddr parses IPv6 literals with optional numeric scope IDs.
        format!("[{host}]:0").parse().ok().map(socket_host)
    } else {
        parse_decimal_ipv4(&host).map(|address| address.to_string())
    };
    Ok(canonical.unwrap_or(host))
}

fn parse_decimal_ipv4(host: &str) -> Option<Ipv4Addr> {
    // Ipv4Addr::from_str rejects leading zeros. Read padded octets as decimal.
    let mut parts = host.split('.');
    let mut octets = [0; 4];
    for octet in &mut octets {
        let part = parts.next()?;
        if !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        *octet = part.parse().ok()?;
    }
    parts.next().is_none().then_some(octets.into())
}

impl fmt::Display for Endpoint {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HostPort { host, port } if host.contains(':') => write!(out, "[{host}]:{port}"),
            Self::HostPort { host, port } => write!(out, "{host}:{port}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rejects_numeric_host_labels_and_legacy_ipv4_spellings() {
        for host in [
            "1234",
            "127.1",
            "017700000001",
            "0x7f.1",
            "0X7F.0x1",
            "0x7f000001",
            "amp.example.123",
            "amp.example.0x7f",
            "amp.example.0177",
        ] {
            assert!(
                Endpoint::parse_host_port(host, Some(3000)).is_err(),
                "{host}"
            );
            assert!(
                format!("{host}:3000").parse::<Endpoint>().is_err(),
                "{host}"
            );
        }
        for host in [
            "amp123",
            "amp.123rack.example",
            "0x7f.example",
            "amp.123.example",
            "123.example",
            "0x",
            "amp.example.0x",
        ] {
            assert!(
                Endpoint::parse_host_port(host, Some(3000)).is_ok(),
                "{host}"
            );
            assert!(format!("{host}:3000").parse::<Endpoint>().is_ok(), "{host}");
        }
    }

    #[test]
    fn parses_hostnames_ip_literals_and_adapter_default_ports() {
        for (input, expected) in [
            ("192.0.2.10:3001", "192.0.2.10:3001"),
            ("192.0.2.001:3001", "192.0.2.1:3001"),
            ("Amp.Example:3000", "Amp.Example:3000"),
            ("[2001:0DB8::1]:3000", "[2001:db8::1]:3000"),
            ("[fe80::1%7]:3000", "[fe80::1%7]:3000"),
        ] {
            assert_eq!(input.parse::<Endpoint>().unwrap().to_string(), expected);
        }
        for (input, expected) in [
            ("192.0.2.10", "192.0.2.10:3000"),
            ("amp.example.", "amp.example.:3000"),
            ("[::1]", "[::1]:3000"),
        ] {
            assert_eq!(
                Endpoint::parse_host_port(input, Some(3000))
                    .unwrap()
                    .to_string(),
                expected
            );
        }
    }

    #[test]
    fn rejects_bad_ports_hosts_and_ambiguous_ipv6() {
        for (input, error) in [
            ("amp.example", "a port is required"),
            ("amp:", "port must be a number"),
            ("amp:0", "port must be a number"),
            ("amp:+1", "port must be a number"),
            ("amp:65536", "port must be a number"),
            (":3000", "expected an IPv4 address or hostname"),
            ("amp/other:3000", "expected an IPv4 address or hostname"),
            ("192.168.1.999:3000", "invalid IPv4 address"),
            ("[::1:3000", "missing closing IPv6 bracket"),
            ("[amp]:3000", "invalid IPv6 address"),
            ("::1:3000", "put IPv6 addresses in brackets"),
        ] {
            assert!(
                input.parse::<Endpoint>().unwrap_err().contains(error),
                "{input}"
            );
        }
    }

    #[test]
    fn socket_endpoints_display_as_round_trippable_addresses() {
        for text in ["192.0.2.10:3000", "[2001:db8::1]:3000", "[fe80::1%7]:3000"] {
            let address: SocketAddr = text.parse().unwrap();
            let display = Endpoint::from(address).to_string();
            assert_eq!(display, text);
            assert_eq!(display.parse::<SocketAddr>().unwrap(), address);
        }
    }

    #[test]
    fn endpoint_round_trips_through_serde() {
        let endpoint = Endpoint::from("[fe80::1%7]:3000".parse::<SocketAddr>().unwrap());
        let encoded = serde_json::to_value(&endpoint).unwrap();
        assert_eq!(
            encoded,
            json!({"kind": "host_port", "host": "fe80::1%7", "port": 3000})
        );
        assert_eq!(
            serde_json::from_value::<Endpoint>(encoded).unwrap(),
            endpoint
        );
    }

    #[test]
    fn deserialized_ip_literals_match_socket_endpoints() {
        for (host, address) in [
            ("127.0.0.01", "127.0.0.1:3000"),
            ("2001:0DB8:0:0:0:0:0:1", "[2001:db8::1]:3000"),
            ("FE80:0000:0:0:0:0:0:1%7", "[fe80::1%7]:3000"),
            ("FE80::1%0", "[fe80::1]:3000"),
        ] {
            let endpoint: Endpoint =
                serde_json::from_value(json!({"kind": "host_port", "host": host, "port": 3000}))
                    .unwrap();
            assert_eq!(
                endpoint,
                Endpoint::from(address.parse::<SocketAddr>().unwrap()),
                "{host}"
            );
        }
    }

    #[test]
    fn deserialized_hostname_keeps_its_spelling() {
        let endpoint: Endpoint = serde_json::from_value(
            json!({"kind": "host_port", "host": "Amp.Example", "port": 3000}),
        )
        .unwrap();
        assert_eq!(endpoint.to_string(), "Amp.Example:3000");
    }
}
