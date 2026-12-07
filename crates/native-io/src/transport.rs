use std::{
    future::Future,
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
};

use tokio::{
    net::{TcpStream, UdpSocket},
    sync::Mutex,
};

use crate::Endpoint;

/// A connected byte channel. An Interaction decides how long to keep it open.
pub trait Transport: Send + Sync {
    /// Send all the supplied bytes.
    fn send(&self, bytes: &[u8]) -> impl Future<Output = io::Result<()>> + Send;

    /// Receive one datagram or a chunk of a stream without consuming bytes on
    /// cancellation. Stream EOF is an I/O error.
    fn receive(&self, buffer: &mut [u8]) -> impl Future<Output = io::Result<usize>> + Send;
}

/// UDP byte I/O for a connected peer, a server, or a broadcast.
/// Connect before using the connected Transport methods.
pub struct UdpTransport(UdpSocket);

impl UdpTransport {
    pub const MAX_IPV4_PAYLOAD: usize = 65_507;

    pub async fn bind(local: impl Into<SocketAddr>) -> io::Result<Self> {
        Ok(Self(UdpSocket::bind(local.into()).await?))
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.0.local_addr()
    }

    pub fn peer_addr(&self) -> io::Result<SocketAddr> {
        self.0.peer_addr()
    }

    pub async fn connect_to(endpoint: &Endpoint) -> io::Result<Self> {
        let address = preferred_address(endpoint).await?;
        let local = match address {
            SocketAddr::V4(_) => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            SocketAddr::V6(_) => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
        };
        let transport = Self::bind(SocketAddr::new(local, 0)).await?;
        transport.0.connect(address).await?;
        Ok(transport)
    }

    pub async fn connect(self, endpoint: &Endpoint) -> io::Result<Self> {
        self.0.connect(endpoint.to_string().as_str()).await?;
        Ok(self)
    }

    pub fn set_broadcast(&self, enabled: bool) -> io::Result<()> {
        self.0.set_broadcast(enabled)
    }

    pub async fn send_to(&self, bytes: &[u8], peer: impl Into<SocketAddr>) -> io::Result<()> {
        self.0.send_to(bytes, peer.into()).await?;
        Ok(())
    }

    pub async fn receive_from(&self, buffer: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        self.0.recv_from(buffer).await
    }
}

impl Transport for UdpTransport {
    async fn send(&self, bytes: &[u8]) -> io::Result<()> {
        self.0.send(bytes).await?;
        Ok(())
    }

    async fn receive(&self, buffer: &mut [u8]) -> io::Result<usize> {
        self.0.recv(buffer).await
    }
}

async fn preferred_address(endpoint: &Endpoint) -> io::Result<SocketAddr> {
    endpoint
        .socket_addresses()
        .await?
        .min_by_key(SocketAddr::is_ipv6)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::AddrNotAvailable,
                "Endpoint has no IP address",
            )
        })
}

/// TCP byte I/O for a connected peer. A cancelled send can leave a partial
/// write, so an Interaction must close the stream if sending times out.
pub struct TcpTransport {
    stream: TcpStream,
    write: Mutex<()>,
}

impl TcpTransport {
    pub async fn connect_to(endpoint: &Endpoint) -> io::Result<Self> {
        Self::from_stream(TcpStream::connect(preferred_address(endpoint).await?).await?)
    }

    pub fn peer_endpoint(&self) -> io::Result<Endpoint> {
        self.stream.peer_addr().map(Endpoint::from)
    }

    pub fn from_stream(stream: TcpStream) -> io::Result<Self> {
        stream.set_nodelay(true)?;
        Ok(Self {
            stream,
            write: Mutex::new(()),
        })
    }
}

impl Transport for TcpTransport {
    async fn send(&self, mut bytes: &[u8]) -> io::Result<()> {
        let _write = self.write.lock().await;
        while !bytes.is_empty() {
            self.stream.writable().await?;
            match self.stream.try_write(bytes) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(sent) => bytes = &bytes[sent..],
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    async fn receive(&self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            self.stream.readable().await?;
            match self.stream.try_read(buffer) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "TCP peer closed the stream",
                    ));
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
                result => return result,
            }
        }
    }
}
