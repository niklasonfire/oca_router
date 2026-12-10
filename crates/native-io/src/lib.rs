//! Transport, Codec and Interaction pieces shared by Native Device Adapters.

mod codec;
mod endpoint;
mod interaction;
mod stream_events;
mod stream_interaction;
mod transport;
mod udp_scan;

pub use codec::{Codec, TextLineCodec};
pub use endpoint::Endpoint;
pub use interaction::{Interaction, RequestReply};
pub use stream_events::StreamEvents;
pub use stream_interaction::{
    ConnectionId, DEFAULT_CONNECT_TIMEOUT, EndpointResolver, Probe, Received, ReplyKey, ReplyMatch,
    StreamConfig, StreamEvent, StreamInteraction,
};
pub use transport::{TcpTransport, Transport, UdpTransport};
pub use udp_scan::Ipv4UdpScan;
