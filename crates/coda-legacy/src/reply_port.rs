//! CODA Legacy amplifiers can reply to port 3000 regardless of the request's
//! source port. Route discovery by message type and direct exchanges by peer.

use std::{
    collections::HashMap,
    io,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    sync::{Arc, Mutex, Weak},
    time::Duration,
};

use native_io::{Interaction, RequestReply, TextLineCodec, Transport, UdpTransport};
use tokio::{
    sync::{Mutex as AsyncMutex, OwnedMutexGuard, mpsc},
    task::JoinHandle,
};

use crate::{DEVICE_INFO_PREFIX, DISCOVERY_PORT};

pub(crate) type Datagram = (Vec<u8>, SocketAddr);

#[derive(Default)]
pub(crate) struct FixedReplyPorts(AsyncMutex<HashMap<Ipv4Addr, Arc<ReplyRouter>>>);

impl FixedReplyPorts {
    pub(crate) async fn on(&self, ip: Ipv4Addr) -> io::Result<Arc<ReplyRouter>> {
        let mut sockets = self.0.lock().await;
        if let Some(socket) = sockets.get(&ip) {
            return Ok(Arc::clone(socket));
        }
        let socket = Arc::new(ReplyRouter::bind(ip).await?);
        sockets.insert(ip, Arc::clone(&socket));
        Ok(socket)
    }
}

#[derive(Default)]
struct Recipients {
    direct: HashMap<SocketAddr, mpsc::Sender<Vec<u8>>>,
    scan: Option<mpsc::Sender<Datagram>>,
}

pub(crate) struct ReplyRouter {
    socket: Arc<UdpTransport>,
    recipients: Arc<Mutex<Recipients>>,
    peers: Mutex<HashMap<SocketAddr, Weak<AsyncMutex<()>>>>,
    receive_task: JoinHandle<()>,
}

impl ReplyRouter {
    async fn bind(ip: Ipv4Addr) -> io::Result<Self> {
        let socket = Arc::new(UdpTransport::bind(SocketAddrV4::new(ip, DISCOVERY_PORT)).await?);
        let recipients = Arc::new(Mutex::new(Recipients::default()));
        let receive_task = tokio::spawn({
            let socket = Arc::clone(&socket);
            let recipients = Arc::clone(&recipients);
            async move {
                let mut packet = vec![0; UdpTransport::MAX_IPV4_PAYLOAD];
                while let Ok((len, peer)) = socket.receive_from(&mut packet).await {
                    let recipients = recipients.lock().unwrap();
                    if let Some(scan) = &recipients.scan
                        && packet[..len].starts_with(DEVICE_INFO_PREFIX.as_bytes())
                    {
                        let _ = scan.try_send((packet[..len].to_vec(), peer));
                    } else if let Some(waiter) = recipients.direct.get(&peer) {
                        let _ = waiter.try_send(packet[..len].to_vec());
                    }
                }
                // Close the outstanding receivers if the socket stops receiving.
                *recipients.lock().unwrap() = Recipients::default();
            }
        });
        Ok(Self {
            socket,
            recipients,
            peers: Mutex::default(),
            receive_task,
        })
    }

    pub(crate) async fn transaction(self: Arc<Self>, peer: SocketAddr) -> FixedPortExchange {
        // Replies such as *MUTE=1 carry no channel or request identifier.
        let gate = {
            let mut peers = self.peers.lock().unwrap();
            peers.retain(|_, gate| gate.strong_count() > 0);
            if let Some(gate) = peers.get(&peer).and_then(Weak::upgrade) {
                gate
            } else {
                let gate = Arc::new(AsyncMutex::new(()));
                peers.insert(peer, Arc::downgrade(&gate));
                gate
            }
        };
        let guard = gate.lock_owned().await;
        let (sender, receiver) = mpsc::channel(32);
        self.recipients.lock().unwrap().direct.insert(peer, sender);
        FixedPortExchange {
            router: self,
            peer,
            receiver: AsyncMutex::new(receiver),
            guard: Some(guard),
            drain_for: None,
        }
    }

    pub(crate) fn scan(self: Arc<Self>, sender: mpsc::Sender<Datagram>) -> ScanReceiver {
        self.recipients.lock().unwrap().scan = Some(sender);
        ScanReceiver(self)
    }
}

impl Drop for ReplyRouter {
    fn drop(&mut self) {
        self.receive_task.abort();
    }
}

pub(crate) struct ScanReceiver(Arc<ReplyRouter>);

impl Drop for ScanReceiver {
    fn drop(&mut self) {
        self.0.recipients.lock().unwrap().scan = None;
    }
}

pub(crate) struct FixedPortExchange {
    router: Arc<ReplyRouter>,
    peer: SocketAddr,
    receiver: AsyncMutex<mpsc::Receiver<Vec<u8>>>,
    guard: Option<OwnedMutexGuard<()>>,
    drain_for: Option<Duration>,
}

impl Drop for FixedPortExchange {
    fn drop(&mut self) {
        self.router
            .recipients
            .lock()
            .unwrap()
            .direct
            .remove(&self.peer);
        if let Some(duration) = self.drain_for {
            // Drop orphaned datagrams for one reply interval before the next request.
            // Some replies carry neither a request ID nor the channel.
            let guard = self.guard.take();
            tokio::spawn(async move {
                let _guard = guard;
                tokio::time::sleep(duration).await;
            });
        }
    }
}

impl Interaction for FixedPortExchange {
    type Message = String;

    async fn send(&self, message: &String) -> io::Result<()> {
        RequestReply::new(self, TextLineCodec, UdpTransport::MAX_IPV4_PAYLOAD)
            .send(message)
            .await
    }

    async fn request<T: Send>(
        &mut self,
        message: &String,
        reply_timeout: Duration,
        accept: impl Fn(String) -> Option<io::Result<T>> + Send,
    ) -> io::Result<T> {
        self.drain_for = Some(reply_timeout);
        let result = RequestReply::new(&*self, TextLineCodec, UdpTransport::MAX_IPV4_PAYLOAD)
            .request(message, reply_timeout, accept)
            .await;
        if !result
            .as_ref()
            .is_err_and(|error| error.kind() == io::ErrorKind::TimedOut)
        {
            self.drain_for = None;
        }
        result
    }
}

impl Transport for &FixedPortExchange {
    async fn send(&self, bytes: &[u8]) -> io::Result<()> {
        self.router.socket.send_to(bytes, self.peer).await
    }

    async fn receive(&self, buffer: &mut [u8]) -> io::Result<usize> {
        let packet = self
            .receiver
            .lock()
            .await
            .recv()
            .await
            .ok_or(io::ErrorKind::BrokenPipe)?;
        let len = buffer.len().min(packet.len());
        buffer[..len].copy_from_slice(&packet[..len]);
        Ok(len)
    }
}
