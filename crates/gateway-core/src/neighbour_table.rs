use std::net::Ipv4Addr;

use crate::MacAddress;

fn complete_entries(table: &str) -> impl Iterator<Item = (Ipv4Addr, MacAddress)> {
    // Linux /proc/net/arp, with ATF_COM (0x2) set for complete entries.
    table.lines().filter_map(|line| {
        let mut fields = line.split_ascii_whitespace();
        let ip = fields.next()?.parse().ok()?;
        let _hardware_type = fields.next()?;
        let flags = u32::from_str_radix(fields.next()?.strip_prefix("0x")?, 16).ok()?;
        let mac: MacAddress = fields.next()?.parse().ok()?;
        (flags & 0x2 != 0 && !mac.is_zero()).then_some((ip, mac))
    })
}

pub(super) fn find_mac(table: &str, address: Ipv4Addr) -> Option<MacAddress> {
    let mut matching =
        complete_entries(table).filter_map(|(ip, mac)| (ip == address).then_some(mac));
    let mac = matching.next()?;
    // One IP can have entries on multiple interfaces. Only accept an unambiguous MAC.
    matching.all(|other| other == mac).then_some(mac)
}

pub(super) fn permits_peer(
    table: &str,
    address: Ipv4Addr,
    target: MacAddress,
    require_match: bool,
) -> bool {
    let mut matching = complete_entries(table)
        .filter(|(ip, _)| *ip == address)
        .peekable();
    (!require_match || matching.peek().is_some()) && matching.all(|(_, mac)| mac == target)
}

pub(super) fn find_ip(table: &str, target: MacAddress) -> Option<Ipv4Addr> {
    let mut matching =
        complete_entries(table).filter_map(|(ip, mac)| (mac == target).then_some(ip));
    let ip = matching.next()?;
    (matching.all(|other| other == ip) && find_mac(table, ip) == Some(target)).then_some(ip)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arp_lookup_uses_only_complete_nonzero_entries_for_the_requested_ip() {
        let table = "\
IP address       HW type     Flags       HW address            Mask     Device
192.0.2.1        0x1         0x2         02:00:00:00:00:AA     *        eth0
192.0.2.10       0x1         0x0         02:00:00:00:00:AB     *        eth0
192.0.2.10       0x1         0x2         00:00:00:00:00:00     *        eth0
192.0.2.10       0x1         0x2         bad                  *        eth0
192.0.2.10\t0x1\t0x6\t02:00:00:00:00:ac\t*\teth0";
        assert_eq!(
            find_mac(table, Ipv4Addr::new(192, 0, 2, 10)),
            Some("02:00:00:00:00:AC".parse().unwrap())
        );
        assert_eq!(find_mac(table, Ipv4Addr::new(192, 0, 2, 2)), None);
        let without_complete = table.rsplit_once('\n').unwrap().0;
        assert_eq!(
            find_mac(without_complete, Ipv4Addr::new(192, 0, 2, 10)),
            None
        );
        let ambiguous = format!("{table}\n192.0.2.10 0x1 0x2 02:00:00:00:00:AD * eth1");
        assert_eq!(find_mac(&ambiguous, Ipv4Addr::new(192, 0, 2, 10)), None);
    }
}
