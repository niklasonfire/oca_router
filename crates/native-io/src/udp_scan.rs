use std::{
    io,
    net::{Ipv4Addr, SocketAddrV4},
};

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::{
        io::{IoSlice, IoSliceMut},
        os::fd::AsRawFd,
    };

    use nix::{
        ifaddrs::getifaddrs,
        libc::{in_addr, in_pktinfo},
        net::if_::{InterfaceFlags, if_nametoindex},
        sys::socket::{
            ControlMessage, ControlMessageOwned, MsgFlags, SockaddrIn, recvmsg, sendmsg,
            setsockopt,
            sockopt::{DontRoute, Ipv4PacketInfo},
        },
    };
    use tokio::{io::Interest, net::UdpSocket};

    /// Ephemeral UDP socket for one directly attached IPv4 scan network.
    pub struct Ipv4UdpScan {
        socket: UdpSocket,
        interface: i32,
        source: Ipv4Addr,
    }

    impl Ipv4UdpScan {
        /// Select the most specific local network covering the whole scan range.
        pub async fn bind(first: Ipv4Addr, last: Ipv4Addr) -> io::Result<Self> {
            let (source, interface) = scan_interface(first, last)?;
            let socket = UdpSocket::bind(SocketAddrV4::new(source, 0)).await?;
            setsockopt(&socket, DontRoute, &true).map_err(io::Error::from)?;
            setsockopt(&socket, Ipv4PacketInfo, &true).map_err(io::Error::from)?;
            Ok(Self {
                socket,
                interface,
                source,
            })
        }

        pub async fn send_to(&self, bytes: &[u8], peer: SocketAddrV4) -> io::Result<()> {
            // IP_PKTINFO pins the output interface even if another interface has
            // a more-specific on-link route. It needs no socket capabilities.
            let info = in_pktinfo {
                ipi_ifindex: self.interface,
                ipi_spec_dst: in_addr {
                    s_addr: u32::from_ne_bytes(self.source.octets()),
                },
                ipi_addr: in_addr { s_addr: 0 },
            };
            self.socket
                .async_io(Interest::WRITABLE, || {
                    sendmsg(
                        self.socket.as_raw_fd(),
                        &[IoSlice::new(bytes)],
                        &[ControlMessage::Ipv4PacketInfo(&info)],
                        MsgFlags::empty(),
                        Some(&SockaddrIn::from(peer)),
                    )
                    .map(|_| ())
                    .map_err(io::Error::from)
                })
                .await
        }

        pub async fn receive_from(&self, buffer: &mut [u8]) -> io::Result<(usize, SocketAddrV4)> {
            loop {
                let packet = self
                    .socket
                    .async_io(Interest::READABLE, || {
                        let mut iov = [IoSliceMut::new(buffer)];
                        let mut control = nix::cmsg_space!(in_pktinfo);
                        let packet = recvmsg::<SockaddrIn>(
                            self.socket.as_raw_fd(),
                            &mut iov,
                            Some(&mut control),
                            MsgFlags::empty(),
                        )
                        .map_err(io::Error::from)?;
                        let on_interface =
                            packet.cmsgs().map_err(io::Error::from)?.any(|message| {
                                matches!(message, ControlMessageOwned::Ipv4PacketInfo(info)
                            if info.ipi_ifindex == self.interface)
                            });
                        Ok(packet
                            .address
                            .filter(|_| on_interface)
                            .map(|peer| (packet.bytes, peer.into())))
                    })
                    .await?;
                if let Some(packet) = packet {
                    return Ok(packet);
                }
                // Yield even if datagrams for the wrong interface keep arriving.
                tokio::task::consume_budget().await;
            }
        }
    }

    fn scan_interface(first: Ipv4Addr, last: Ipv4Addr) -> io::Result<(Ipv4Addr, i32)> {
        let mut selected = None;
        let mut ambiguous = false;
        for interface in getifaddrs().map_err(io::Error::from)? {
            if !interface.flags.contains(InterfaceFlags::IFF_UP) {
                continue;
            }
            let Some(source) = interface
                .address
                .and_then(|address| address.as_sockaddr_in().map(SockaddrIn::ip))
            else {
                continue;
            };
            let Some(mask) = interface
                .netmask
                .and_then(|address| address.as_sockaddr_in().map(SockaddrIn::ip))
            else {
                continue;
            };
            let mask = u32::from(mask);
            let network = u32::from(source) & mask;
            if network != u32::from(first) & mask || network != u32::from(last) & mask {
                continue;
            }
            let prefix = mask.count_ones();
            let name = interface.interface_name;
            match &selected {
                Some((best, _, device)) if *best >= prefix => {
                    ambiguous |= *best == prefix && device != &name;
                }
                _ => {
                    selected = Some((prefix, source, name));
                    ambiguous = false;
                }
            }
        }
        let (_, source, name) = selected.filter(|_| !ambiguous).ok_or_else(|| {
            let message = if ambiguous {
                "multiple local interfaces cover the IPv4 Scan subnet"
            } else {
                "no local interface covers the IPv4 Scan subnet"
            };
            io::Error::new(io::ErrorKind::AddrNotAvailable, message)
        })?;
        let interface = if_nametoindex(name.as_str()).map_err(io::Error::from)?;
        Ok((source, interface as i32))
    }
}

#[cfg(target_os = "linux")]
pub use linux::Ipv4UdpScan;

#[cfg(not(target_os = "linux"))]
pub enum Ipv4UdpScan {}

#[cfg(not(target_os = "linux"))]
impl Ipv4UdpScan {
    pub async fn bind(_first: Ipv4Addr, _last: Ipv4Addr) -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "interface-scoped IPv4 Scan requires Linux",
        ))
    }

    pub async fn send_to(&self, _bytes: &[u8], _peer: SocketAddrV4) -> io::Result<()> {
        match *self {}
    }

    pub async fn receive_from(&self, _buffer: &mut [u8]) -> io::Result<(usize, SocketAddrV4)> {
        match *self {}
    }
}
