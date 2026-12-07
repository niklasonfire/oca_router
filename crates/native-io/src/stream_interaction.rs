use std::{
    collections::VecDeque,
    future::Future,
    io,
    pin::Pin,
    time::{Duration, Instant},
};

use tokio::{
    sync::{mpsc, oneshot, watch},
    time::{Instant as Deadline, sleep, sleep_until, timeout},
};

use crate::{
    Codec, Endpoint, StreamEvents, Transport,
    stream_events::{self, EventSender},
};

pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(1);

const MIN_BACKOFF: Duration = Duration::from_millis(100);
const MAX_BACKOFF: Duration = Duration::from_secs(2);
const PROBE_IDLE: Duration = Duration::from_secs(5);
const MISSED_PROBES: u32 = 3;

pub type ReplyKey = u16;

pub struct Probe {
    pub key: ReplyKey,
    pub bytes: Vec<u8>,
}

/// Supplies ordered request/reply keys and distinct liveness requests.
pub struct StreamConfig<M> {
    pub reply_timeout: Duration,
    pub reply_key: fn(&M) -> Option<ReplyKey>,
    pub probes: [Probe; MISSED_PROBES as usize + 1],
}

/// The Gateway can verify a connected peer and supply a different Endpoint
/// after an unsuccessful attempt.
pub struct EndpointResolver {
    initial: Endpoint,
    after_failure: Box<ResolveEndpoint>,
    verify: Box<VerifyEndpoint>,
}

type ResolveEndpoint =
    dyn Fn(Endpoint) -> Pin<Box<dyn Future<Output = Option<Endpoint>> + Send>> + Send;

type VerifyEndpoint =
    dyn Fn(Endpoint, Endpoint) -> Pin<Box<dyn Future<Output = bool> + Send>> + Send;

impl EndpointResolver {
    /// The verifier receives the attempted Endpoint and actual connected
    /// peer Endpoint before the Interaction exposes the connection.
    pub fn new<F, V>(
        initial: Endpoint,
        after_failure: impl Fn(Endpoint) -> F + Send + 'static,
        verify: impl Fn(Endpoint, Endpoint) -> V + Send + 'static,
    ) -> Self
    where
        F: Future<Output = Option<Endpoint>> + Send + 'static,
        V: Future<Output = bool> + Send + 'static,
    {
        Self {
            initial,
            after_failure: Box::new(move |endpoint| Box::pin(after_failure(endpoint))),
            verify: Box::new(move |attempt, peer| Box::pin(verify(attempt, peer))),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ConnectionId(u64);

impl ConnectionId {
    pub fn get(self) -> u64 {
        self.0
    }
}

#[derive(Debug)]
pub struct Received<M> {
    pub connection: ConnectionId,
    pub message: M,
    pub sampled_at: Instant,
}

pub enum StreamEvent<M> {
    Connected(ConnectionId),
    Proven(ConnectionId, Endpoint),
    Disconnected,
    Message(Received<M>),
}

/// Owns the sole byte stream and its Codec. The caller serializes its Native
/// Device transactions. One command can wait while a previous command settles.
/// The worker keeps reading even when no request is pending.
pub struct StreamInteraction<M> {
    commands: mpsc::Sender<Command<M>>,
    connection: watch::Receiver<Option<ConnectionId>>,
    reply_timeout: Duration,
    probe_keys: [ReplyKey; MISSED_PROBES as usize + 1],
}

/// Classifies a message against the pending request.
pub enum ReplyMatch {
    Unrelated,
    Accepted,
    /// Keep waiting for a matching value and deliver this message as a push.
    /// At the deadline, return this error and fence the outstanding reply
    /// before sending the next command.
    Mismatch(io::Error),
}

type Match<M> = Box<dyn Fn(&M) -> ReplyMatch + Send>;

struct ReplyKeys {
    last: ReplyKey,
    earlier: Vec<ReplyKey>,
}

impl ReplyKeys {
    fn contains(&self, key: ReplyKey) -> bool {
        self.last == key || self.earlier.binary_search(&key).is_ok()
    }
}

struct ExpectedReply<M> {
    keys: ReplyKeys,
    accept: Match<M>,
}

struct Command<M> {
    connection: ConnectionId,
    bytes: Vec<u8>,
    expected: Option<ExpectedReply<M>>,
    started: oneshot::Sender<()>,
    result: oneshot::Sender<io::Result<Option<Received<M>>>>,
}

struct Pending<M> {
    expected: ExpectedReply<M>,
    deadline: Deadline,
    mismatch: Option<io::Error>,
    result: oneshot::Sender<io::Result<Option<Received<M>>>>,
}

impl<M: Send + 'static> StreamInteraction<M> {
    /// The connector returns the Transport and its actual peer Endpoint.
    /// The Codec factory provides fresh framing state for each connection.
    /// Unmatched messages with a key in `0..push_slots` are pushed. The
    /// receiver retains the most recent pending message per key while the
    /// connection is active, even if the consumer falls behind. Disconnecting
    /// discards those pending pushes. The Adapter recovers the current values
    /// by resynchronizing on reconnect. Unmapped messages have no push destination.
    pub fn start<T, C, F>(
        resolver: EndpointResolver,
        mut connect: impl FnMut(Endpoint) -> F + Send + 'static,
        codec: impl Fn() -> C + Send + 'static,
        config: StreamConfig<M>,
        push_slots: usize,
        push_key: impl Fn(&M) -> Option<usize> + Send + Sync + 'static,
    ) -> (Self, StreamEvents<M>)
    where
        T: Transport + 'static,
        C: Codec<Message = M> + 'static,
        F: Future<Output = io::Result<(T, Endpoint)>> + Send,
    {
        for (index, probe) in config.probes.iter().enumerate() {
            assert!(
                config.probes[..index]
                    .iter()
                    .all(|other| other.key != probe.key)
            );
        }
        let reply_timeout = config.reply_timeout;
        let probe_keys = config.probes.each_ref().map(|probe| probe.key);
        let (commands, mut incoming) = mpsc::channel(1);
        let (events, receiver) = stream_events::channel(push_slots, push_key);
        let (state, connection) = watch::channel(None);
        tokio::spawn(async move {
            let mut backoff = MIN_BACKOFF;
            let mut generation = 0;
            let mut known_endpoint = resolver.initial;
            let mut endpoint = known_endpoint.clone();
            loop {
                let connected = tokio::select! {
                    _ = events.closed() => return,
                    connected = timeout(DEFAULT_CONNECT_TIMEOUT, connect(endpoint.clone())) => connected,
                };
                let verified = if let Ok(Ok((transport, peer))) = connected {
                    let check = (resolver.verify)(endpoint.clone(), peer);
                    tokio::select! {
                        _ = events.closed() => return,
                        verified = timeout(DEFAULT_CONNECT_TIMEOUT, check) => {
                            matches!(verified, Ok(true)).then_some(transport)
                        }
                    }
                } else {
                    None
                };
                let proven = if let Some(transport) = verified {
                    generation += 1;
                    let id = ConnectionId(generation);
                    state.send_replace(Some(id));
                    events.connected(id);
                    let mut proof = Some(endpoint.clone());
                    serve(
                        transport,
                        codec(),
                        id,
                        &mut incoming,
                        &events,
                        &config,
                        &mut proof,
                    )
                    .await;
                    state.send_replace(None);
                    events.disconnected();
                    proof.is_none()
                } else {
                    false
                };
                if proven {
                    known_endpoint = endpoint.clone();
                    backoff = MIN_BACKOFF;
                }
                let retry = sleep(backoff);
                tokio::pin!(retry);
                loop {
                    tokio::select! {
                        _ = events.closed() => return,
                        command = incoming.recv() => {
                            if command.is_none() { return; }
                        }
                        _ = &mut retry => break,
                    }
                }
                backoff = (backoff * 2).min(MAX_BACKOFF);
                if !proven {
                    let resolve = (resolver.after_failure)(endpoint);
                    let candidate = tokio::select! {
                        _ = events.closed() => return,
                        candidate = timeout(reply_timeout, resolve) => candidate.ok().flatten(),
                    };
                    endpoint = candidate.unwrap_or_else(|| known_endpoint.clone());
                }
            }
        });
        (
            Self {
                commands,
                connection,
                reply_timeout,
                probe_keys,
            },
            receiver,
        )
    }

    pub fn connection(&self) -> Option<ConnectionId> {
        *self.connection.borrow()
    }

    pub async fn request(
        &self,
        connection: ConnectionId,
        key: ReplyKey,
        bytes: &[u8],
        accept: impl Fn(&M) -> bool + Send + 'static,
    ) -> io::Result<Received<M>> {
        self.request_matching(connection, key, bytes, move |message| {
            if accept(message) {
                ReplyMatch::Accepted
            } else {
                ReplyMatch::Unrelated
            }
        })
        .await
    }

    pub async fn request_matching(
        &self,
        connection: ConnectionId,
        key: ReplyKey,
        bytes: &[u8],
        accept: impl Fn(&M) -> ReplyMatch + Send + 'static,
    ) -> io::Result<Received<M>> {
        let keys = ReplyKeys {
            last: key,
            earlier: Vec::new(),
        };
        self.request_expecting(connection, bytes, keys, Box::new(accept))
            .await
    }

    /// Sends one Native command with several distinct reply keys. Replies are
    /// ordered. Earlier replies are pushes, and the final reply completes the
    /// command. A timeout reserves every key until a distinct probe fences it,
    /// so the batch must leave a probe key free.
    pub async fn request_batch(
        &self,
        connection: ConnectionId,
        bytes: &[u8],
        mut keys: Vec<ReplyKey>,
    ) -> io::Result<Received<M>> {
        let last = keys.pop().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "Native command requires a reply key",
            )
        })?;
        keys.sort_unstable();
        let keys = ReplyKeys {
            last,
            earlier: keys,
        };
        if keys.earlier.binary_search(&last).is_ok()
            || keys.earlier.windows(2).any(|pair| pair[0] == pair[1])
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Native command contains a repeated reply key",
            ));
        }
        if self.probe_keys.iter().all(|&key| keys.contains(key)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Native command must leave at least one probe key free",
            ));
        }
        self.request_expecting(connection, bytes, keys, Box::new(|_| ReplyMatch::Accepted))
            .await
    }

    async fn request_expecting(
        &self,
        connection: ConnectionId,
        bytes: &[u8],
        keys: ReplyKeys,
        accept: Match<M>,
    ) -> io::Result<Received<M>> {
        self.exchange(connection, bytes, Some(ExpectedReply { keys, accept }))
            .await
            .map(|reply| reply.expect("a request completes with a matching reply"))
    }

    pub async fn send(&self, connection: ConnectionId, bytes: &[u8]) -> io::Result<()> {
        self.exchange(connection, bytes, None).await.map(|_| ())
    }

    async fn exchange(
        &self,
        connection: ConnectionId,
        bytes: &[u8],
        expected: Option<ExpectedReply<M>>,
    ) -> io::Result<Option<Received<M>>> {
        if self.connection() != Some(connection) {
            return Err(disconnected());
        }
        let (result, reply) = oneshot::channel();
        let (started, ready) = oneshot::channel();
        // Probes run solely in the Interaction and take no Gateway transaction
        // slot. Allow at most one preceding wire deadline plus three probe
        // deadlines for dispatch, then one wire deadline under the slot.
        // At the SQ default that is 800 ms + 200 ms per transaction. A
        // Controller write behind one current transaction can therefore spend
        // up to 2 s on their combined dispatch and native I/O, before other
        // queue holders or publication time.
        timeout(self.reply_timeout * (MISSED_PROBES + 1), async {
            self.commands
                .send(Command {
                    connection,
                    bytes: bytes.to_vec(),
                    expected,
                    started,
                    result,
                })
                .await
                .map_err(|_| disconnected())?;
            ready.await.map_err(|_| disconnected())
        })
        .await
        .map_err(|_| timed_out())??;
        reply.await.map_err(|_| disconnected())?
    }
}

async fn serve<T: Transport, C: Codec>(
    transport: T,
    mut codec: C,
    connection: ConnectionId,
    incoming: &mut mpsc::Receiver<Command<C::Message>>,
    events: &EventSender<C::Message>,
    config: &StreamConfig<C::Message>,
    proof: &mut Option<Endpoint>,
) {
    let mut buffer = [0; 4096];
    let mut pending: Option<Pending<C::Message>> = None;
    let mut liveness = Liveness::new();
    loop {
        let deadline = pending
            .as_ref()
            .map_or(liveness.deadline, |request| request.deadline);
        let received = tokio::select! {
            biased;
            _ = events.closed() => return,
            _ = sleep_until(deadline) => tokio::select! {
                // Check one available chunk before expiring the timer. A
                // continuous stream of pushes cannot starve the deadline.
                biased;
                received = transport.receive(&mut buffer) => Some(received),
                _ = std::future::ready(()) => None,
            },
            command = incoming.recv(), if pending.is_none() && !liveness.probe_in_progress => {
                let Some(command) = command else { return };
                if command.result.is_closed() || command.started.send(()).is_err() { continue; }
                if command.connection != connection {
                    let _ = command.result.send(Err(disconnected()));
                    continue;
                }
                let deadline = Deadline::now() + config.reply_timeout;
                match tokio::time::timeout_at(deadline, transport.send(&command.bytes)).await {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => {
                        let _ = command.result.send(Err(error));
                        return;
                    }
                    Err(_) => {
                        let _ = command.result.send(Err(timed_out()));
                        return;
                    }
                }
                if let Some(expected) = command.expected {
                    pending = Some(Pending {
                        expected,
                        deadline,
                        mismatch: None,
                        result: command.result,
                    });
                } else {
                    let _ = command.result.send(Ok(None));
                }
                continue;
            }
            received = transport.receive(&mut buffer) => Some(received),
        };
        if let Some(received) = received {
            let Ok(len) = received else { return };
            for message in codec.decode(&buffer[..len]) {
                let received = Received {
                    connection,
                    message,
                    sampled_at: Instant::now(),
                };
                let key = (config.reply_key)(&received.message);
                let probe_answered = liveness.received(key);
                let matched = pending
                    .as_ref()
                    .filter(|request| Some(request.expected.keys.last) == key)
                    .map(|request| (request.expected.accept)(&received.message));
                if (probe_answered || matches!(matched, Some(ReplyMatch::Accepted)))
                    && let Some(endpoint) = proof.take()
                {
                    events.proven(connection, endpoint);
                }
                match matched {
                    Some(ReplyMatch::Accepted) => {
                        // A cancelled caller's reply becomes a push.
                        if let Err(Ok(Some(message))) =
                            pending.take().unwrap().result.send(Ok(Some(received)))
                        {
                            events.push(message);
                        }
                    }
                    Some(ReplyMatch::Mismatch(error)) => {
                        pending.as_mut().unwrap().mismatch = Some(error);
                        events.push(received);
                    }
                    Some(ReplyMatch::Unrelated) | None => events.push(received),
                }
            }
        }

        // A ready reply can complete the request or fence and move its deadline.
        let current_deadline = pending
            .as_ref()
            .map_or(liveness.deadline, |request| request.deadline);
        if Deadline::now() < current_deadline {
            continue;
        }
        if let Some(request) = pending.take() {
            let _ = request
                .result
                .send(Err(request.mismatch.unwrap_or_else(timed_out)));
            liveness.orphan = Some(request.expected.keys);
        } else if liveness.probe_in_progress {
            liveness.missed += 1;
            if liveness.missed == MISSED_PROBES {
                return;
            }
        }
        let deadline = Deadline::now() + config.reply_timeout;
        if let Some(probe) = liveness.next_probe(&config.probes) {
            if !matches!(
                tokio::time::timeout_at(deadline, transport.send(&probe.bytes)).await,
                Ok(Ok(()))
            ) {
                // A partial send can corrupt framing.
                return;
            }
            liveness.probes.push_back(probe.key);
        }
        liveness.probe_in_progress = true;
        liveness.deadline = deadline;
    }
}

struct Liveness {
    deadline: Deadline,
    missed: u32,
    probe_in_progress: bool,
    orphan: Option<ReplyKeys>,
    probes: VecDeque<ReplyKey>,
}

impl Liveness {
    fn new() -> Self {
        Self {
            deadline: Deadline::now() + PROBE_IDLE,
            missed: 0,
            probe_in_progress: false,
            orphan: None,
            probes: VecDeque::new(),
        }
    }

    fn next_probe<'a>(&self, probes: &'a [Probe]) -> Option<&'a Probe> {
        probes.iter().find(|probe| {
            !self
                .orphan
                .as_ref()
                .is_some_and(|keys| keys.contains(probe.key))
                && !self.probes.contains(&probe.key)
        })
    }

    fn received(&mut self, key: Option<ReplyKey>) -> bool {
        // Replies are emitted in request order. Each probe uses a key distinct
        // from the orphan and all outstanding probes. Its reply therefore fences
        // every earlier request, including lost replies. No later request can
        // consume an old reply: dispatch resumes only once the final probe has
        // answered. Probe and orphan messages enter the ordinary push path.
        let probe = self.probes.iter().position(|&probe| Some(probe) == key);
        if let Some(index) = probe {
            self.probes.drain(..=index);
            self.orphan = None;
            self.probe_in_progress = !self.probes.is_empty();
        }
        // Pushes defer idle probing. Once a fence is open, its deadline
        // continues to run until the final probe answers, even during pushes.
        // Outstanding probes can exhaust the available keys. The bounded
        // window still applies while waiting for a reply.
        if !self.probe_in_progress {
            self.missed = 0;
            self.deadline = Deadline::now() + PROBE_IDLE;
        }
        probe.is_some()
    }
}

fn disconnected() -> io::Error {
    io::Error::new(
        io::ErrorKind::NotConnected,
        "Native Device stream is disconnected",
    )
}

fn timed_out() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "Native command timed out")
}
