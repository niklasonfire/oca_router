use std::{
    io,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    time::Duration,
};

use gateway_core::{Adapter, Endpoint, MacAddress};
use native_io::Interaction;
use serde_json::{Value, json};
use tokio::time::{sleep, timeout};

use crate::{CodaLinus64, GET_DEVICE_INFO, invalid_reply, verify_identity_reply};

pub(crate) fn ipv4_field(reply: &Value, field: &str) -> Result<Ipv4Addr, &'static str> {
    reply[field]
        .as_str()
        .and_then(|value| value.parse().ok())
        .ok_or("expected IPv4 address and netmask")
}

pub(crate) fn validate_static_ipv4(ip: Ipv4Addr, mask: Ipv4Addr) -> Result<(), &'static str> {
    if ip.is_unspecified() || ip.is_multicast() || ip.is_broadcast() {
        return Err("invalid static IPv4 address");
    }
    let mask = u32::from(mask);
    if mask.leading_ones() != mask.count_ones() {
        return Err("invalid IPv4 netmask");
    }
    let host = u32::from(ip) & !mask;
    if mask.leading_ones() < 31 && (host == 0 || host == !mask) {
        return Err("static IPv4 address must identify a host in the subnet");
    }
    Ok(())
}

const SET_IP_STATIC: &str = "set_ip_static";
const SETTLE_TIMEOUT: Duration = Duration::from_secs(2);
const VERIFY_INTERVAL: Duration = Duration::from_millis(50);

impl CodaLinus64 {
    pub(super) async fn change_static_ipv4(
        &self,
        original: &Endpoint,
        mac: MacAddress,
        target: SocketAddrV4,
        netmask: Ipv4Addr,
    ) -> io::Result<()> {
        let address = *target.ip();
        validate_static_ipv4(address, netmask)
            .map_err(|detail| io::Error::new(io::ErrorKind::InvalidInput, detail))?;

        let destination = Endpoint::from(SocketAddr::V4(target));
        // The Gateway already holds the original Endpoint's gate. Protect the
        // destination across preflight and verification when it is different.
        let _destination_probe = match (destination != *original)
            .then(|| self.scan_probe_gate(&destination))
            .flatten()
        {
            Some(gate) => Some(gate.lock_owned().await),
            None => None,
        };
        // A previous attempt may have moved the amplifier without saving the Endpoint.
        // Query the destination before sending anything to the recorded address.
        let source = match self
            .probe_static_ipv4(&destination, mac, address, netmask)
            .await?
        {
            Some(true) => return Ok(()),
            Some(false) => &destination,
            None => original,
        };

        let mut exchange = self
            .within_deadline(async {
                let mut exchange = self.transaction(source).await?;
                self.verify_identity(&mut exchange, mac).await?;
                Ok(exchange)
            })
            .await?;

        let request =
            json!({"command": SET_IP_STATIC, "ip_address": address, "netmask": netmask}).into();
        let reply = self
            .within_deadline(exchange.request(&request, self.reply_timeout, |reply| {
                (reply.value["command"].as_str() == Some(SET_IP_STATIC)).then_some(Ok(reply))
            }))
            .await;
        // An ACK can be lost when the old address disappears. An explicit error,
        // however, ends this attempt even if the destination subsequently answers.
        if let Ok(reply) = reply
            && let Some(status) = reply.value["status"].as_str()
            && status != "OK"
        {
            return Err(invalid_reply(format!(
                "LINUS6.4 rejected static IPv4: {}",
                reply.value
            )));
        }

        // Every operation in this window is read-only. The ACK can report the old
        // settings, so only identity and settings at the destination prove success.
        timeout(SETTLE_TIMEOUT, async {
            loop {
                if self
                    .probe_static_ipv4(&destination, mac, address, netmask)
                    .await?
                    == Some(true)
                {
                    return Ok(());
                }
                sleep(VERIFY_INTERVAL).await;
            }
        })
        .await
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::TimedOut,
                format!("LINUS6.4 at {destination} did not confirm the requested IPv4 settings"),
            )
        })?
    }

    async fn probe_static_ipv4(
        &self,
        destination: &Endpoint,
        mac: MacAddress,
        address: Ipv4Addr,
        netmask: Ipv4Addr,
    ) -> io::Result<Option<bool>> {
        let reply = match self
            .within_deadline(async {
                let mut exchange = self.transaction(destination).await?;
                let request = json!({"command": GET_DEVICE_INFO}).into();
                self.request_identity(&mut exchange, &request).await
            })
            .await
        {
            Ok(reply) => reply,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::ConnectionRefused
                ) =>
            {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        verify_identity_reply(&reply.value, mac).map_err(|error| {
            io::Error::new(
                io::ErrorKind::AddrInUse,
                format!("destination {destination}: {error}"),
            )
        })?;
        Ok(Some(
            ipv4_field(&reply.value, "ip_addr") == Ok(address)
                && ipv4_field(&reply.value, "ip_mask") == Ok(netmask),
        ))
    }
}
