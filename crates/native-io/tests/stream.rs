use std::{borrow::Cow, io, time::Duration};

use native_io::{
    Codec, Endpoint, EndpointResolver, Probe, ReplyMatch, StreamConfig, StreamEvent, StreamEvents,
    StreamInteraction, TcpTransport, Transport,
};
use tokio::{net::TcpListener, time::timeout};

const TEST_TIMEOUT: Duration = Duration::from_secs(3);

struct Lines(Vec<u8>);

impl Codec for Lines {
    type Message = String;
    type Messages = Vec<String>;

    fn encode<'a>(&self, message: &'a String) -> io::Result<Cow<'a, [u8]>> {
        Ok(Cow::Owned(format!("{message}\n").into_bytes()))
    }

    fn decode(&mut self, bytes: &[u8]) -> Vec<String> {
        self.0.extend_from_slice(bytes);
        let mut lines = Vec::new();
        while let Some(end) = self.0.iter().position(|&b| b == b'\n') {
            let mut line: Vec<_> = self.0.drain(..=end).collect();
            line.pop();
            lines.push(String::from_utf8(line).unwrap());
        }
        lines
    }

    fn parse_native_command(&self, text: &str) -> io::Result<String> {
        Ok(text.to_owned())
    }

    fn render_native_reply(&self, message: String) -> String {
        message
    }
}

fn start(
    endpoint: Endpoint,
    reply_timeout: Duration,
    slots: usize,
    push_key: impl Fn(&String) -> Option<usize> + Send + Sync + 'static,
) -> (StreamInteraction<String>, StreamEvents<String>) {
    StreamInteraction::start(
        EndpointResolver::new(endpoint, |_| async { None }, |_, _| async { true }),
        |endpoint| async move {
            let stream = TcpTransport::connect_to(&endpoint).await?;
            let peer = stream.peer_endpoint()?;
            Ok((stream, peer))
        },
        || Lines(Vec::new()),
        stream_config(reply_timeout),
        slots,
        push_key,
    )
}

fn stream_config(reply_timeout: Duration) -> StreamConfig<String> {
    StreamConfig {
        reply_timeout,
        reply_key: |line| match line.as_str() {
            "probe-a" => Some(10),
            "probe-b" => Some(11),
            "probe-c" => Some(12),
            "probe-d" => Some(13),
            _ => Some(1),
        },
        probes: [b'a', b'b', b'c', b'd'].map(|byte| Probe {
            key: 10 + u16::from(byte - b'a'),
            bytes: vec![byte],
        }),
    }
}

async fn next(events: &mut StreamEvents<String>) -> Option<StreamEvent<String>> {
    loop {
        match events.recv().await? {
            StreamEvent::Proven(..) => continue,
            event => return Some(event),
        }
    }
}

#[tokio::test]
async fn stream_keeps_unmatched_messages_and_resets_framing_after_disconnect() {
    timeout(TEST_TIMEOUT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint: native_io::Endpoint =
            format!("localhost:{}", listener.local_addr().unwrap().port())
                .parse()
                .unwrap();
        let (interaction, mut events) =
            start(endpoint, Duration::from_secs(1), 3, |line: &String| {
                ["before", "after", "fresh"]
                    .iter()
                    .position(|&key| line == key)
            });
        let peer = TcpTransport::from_stream(listener.accept().await.unwrap().0).unwrap();
        let Some(StreamEvent::Connected(epoch)) = next(&mut events).await else {
            panic!("expected connection");
        };
        let request = interaction.request(epoch, 1, b"?", |line| line == "reply");
        let answer = async {
            let mut byte = [0];
            peer.receive(&mut byte).await.unwrap();
            assert_eq!(byte, *b"?");
            peer.send(b"before\nrep").await.unwrap();
            peer.send(b"ly\nafter\n").await.unwrap();
        };
        let (reply, ()) = tokio::join!(request, answer);
        assert_eq!(reply.unwrap().message, "reply");
        for expected in ["before", "after"] {
            let Some(StreamEvent::Message(message)) = next(&mut events).await else {
                panic!("expected pushed message");
            };
            assert_eq!(message.message, expected);
        }

        let request = interaction.request(epoch, 1, b"?", |line| line == "reply");
        let drop_peer = async {
            let mut byte = [0];
            peer.receive(&mut byte).await.unwrap();
            peer.send(b"unfinished").await.unwrap();
            drop(peer);
        };
        let (failed, ()) = tokio::join!(request, drop_peer);
        assert_eq!(failed.unwrap_err().kind(), io::ErrorKind::NotConnected);
        assert!(matches!(
            next(&mut events).await,
            Some(StreamEvent::Disconnected)
        ));
        let (peer, new_connection) = tokio::join!(listener.accept(), next(&mut events),);
        let Some(StreamEvent::Connected(new_epoch)) = new_connection else {
            panic!("expected reconnection");
        };
        assert_ne!(epoch, new_epoch);
        let peer = TcpTransport::from_stream(peer.unwrap().0).unwrap();
        peer.send(b"fresh\n").await.unwrap();
        let Some(StreamEvent::Message(message)) = next(&mut events).await else {
            panic!("expected pushed message after reconnect");
        };
        assert_eq!(message.message, "fresh");
        assert_eq!(
            interaction
                .request(epoch, 1, b"?", |_| true)
                .await
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotConnected
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn late_reply_to_cancelled_request_cannot_confirm_the_next_request() {
    timeout(TEST_TIMEOUT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = native_io::Endpoint::from(listener.local_addr().unwrap());
        let (interaction, mut events) =
            start(endpoint, Duration::from_secs(2), 1, |line: &String| {
                (line == "key=old").then_some(0)
            });
        let peer = TcpTransport::from_stream(listener.accept().await.unwrap().0).unwrap();
        let Some(StreamEvent::Connected(epoch)) = next(&mut events).await else {
            panic!("expected connection");
        };
        let (first, ()) = tokio::join!(
            timeout(
                Duration::from_millis(50),
                interaction.request(epoch, 1, b"1", |line| line.starts_with("key="))
            ),
            async {
                let mut byte = [0];
                peer.receive(&mut byte).await.unwrap();
                assert_eq!(byte, *b"1");
            },
        );
        assert!(first.is_err(), "the caller's shorter timeout should expire");

        let answer = async {
            let mut byte = [0];
            peer.send(b"key=old\n").await.unwrap();
            peer.receive(&mut byte).await.unwrap();
            assert_eq!(byte, *b"2");
            peer.send(b"key=fresh\n").await.unwrap();
        };
        let (reply, ()) = tokio::try_join!(
            interaction.request(epoch, 1, b"2", |line| line.starts_with("key=")),
            async {
                answer.await;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(reply.message, "key=fresh");
        let Some(StreamEvent::Message(late)) = next(&mut events).await else {
            panic!("expected the orphan reply as a push");
        };
        assert_eq!(late.message, "key=old");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn push_flood_keeps_only_the_latest_update_for_each_key() {
    timeout(TEST_TIMEOUT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = native_io::Endpoint::from(listener.local_addr().unwrap());
        let (interaction, mut events) = start(
            endpoint,
            Duration::from_secs(2),
            2,
            |line: &String| match line.as_bytes()[0] {
                b'a' => Some(0),
                b'b' => Some(1),
                _ => None,
            },
        );
        let peer = TcpTransport::from_stream(listener.accept().await.unwrap().0).unwrap();
        let Some(StreamEvent::Connected(epoch)) = next(&mut events).await else {
            panic!("expected connection");
        };

        // Don't consume any pushes until the stream has decoded the whole flood.
        // The reply follows them on the same stream and acts as a barrier.
        let mut flood = String::new();
        for value in 0..10_000 {
            use std::fmt::Write as _;
            writeln!(flood, "a={value}\nb={value}").unwrap();
        }
        flood.push_str("reply\n");
        let (reply, ()) = tokio::join!(
            interaction.request(epoch, 1, b"?", |line| line == "reply"),
            async {
                let mut byte = [0];
                peer.receive(&mut byte).await.unwrap();
                peer.send(flood.as_bytes()).await.unwrap();
            },
        );
        assert_eq!(reply.unwrap().message, "reply");
        for expected in ["a=9999", "b=9999"] {
            let Some(StreamEvent::Message(update)) = next(&mut events).await else {
                panic!("expected latest update for {expected}");
            };
            assert_eq!(update.message, expected);
        }
        assert!(
            timeout(Duration::from_millis(10), next(&mut events))
                .await
                .is_err()
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn unanswered_orphan_expires_without_sending_the_queued_request() {
    timeout(TEST_TIMEOUT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = native_io::Endpoint::from(listener.local_addr().unwrap());
        let reply_timeout = Duration::from_millis(150);
        let (interaction, mut events) = start(endpoint, reply_timeout, 0, |_| None);
        let peer = TcpTransport::from_stream(listener.accept().await.unwrap().0).unwrap();
        let Some(StreamEvent::Connected(epoch)) = next(&mut events).await else {
            panic!("expected connection");
        };
        let started = tokio::time::Instant::now();
        let mut byte = [0];
        let (first, received) = tokio::join!(
            timeout(
                Duration::from_millis(30),
                interaction.request(epoch, 1, b"1", |_| true)
            ),
            peer.receive(&mut byte),
        );
        received.unwrap();
        assert_eq!(byte, *b"1");
        assert!(first.is_err());

        let silent = async {
            for probe in b"abc" {
                peer.receive(&mut byte).await.unwrap();
                assert_eq!(byte[0], *probe);
            }
            peer.receive(&mut byte).await.unwrap_err()
        };
        let (queued, eof) = tokio::join!(interaction.request(epoch, 1, b"2", |_| true), silent);
        assert_eq!(queued.unwrap_err().kind(), io::ErrorKind::NotConnected);
        assert_eq!(eof.kind(), io::ErrorKind::UnexpectedEof);
        assert!(started.elapsed() >= reply_timeout);
        assert!(matches!(
            next(&mut events).await,
            Some(StreamEvent::Disconnected)
        ));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn mismatch_waits_for_the_deadline_and_keeps_the_connection() {
    timeout(TEST_TIMEOUT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = native_io::Endpoint::from(listener.local_addr().unwrap());
        let reply_timeout = Duration::from_millis(100);
        let (interaction, mut events) = start(endpoint, reply_timeout, 1, |line: &String| {
            (line == "key=wrong").then_some(0)
        });
        let peer = TcpTransport::from_stream(listener.accept().await.unwrap().0).unwrap();
        let Some(StreamEvent::Connected(epoch)) = next(&mut events).await else {
            panic!("expected connection");
        };

        let started = tokio::time::Instant::now();
        let (rejected, ()) = tokio::join!(
            interaction.request_matching(epoch, 1, b"1", |line| match line.as_str() {
                "key=expected" => ReplyMatch::Accepted,
                "key=wrong" => ReplyMatch::Mismatch(io::Error::other("unexpected value")),
                _ => ReplyMatch::Unrelated,
            }),
            async {
                let mut byte = [0];
                peer.receive(&mut byte).await.unwrap();
                assert_eq!(byte, *b"1");
                peer.send(b"key=wrong\n").await.unwrap();
            },
        );
        assert_eq!(rejected.unwrap_err().to_string(), "unexpected value");
        assert!(started.elapsed() >= reply_timeout);
        let Some(StreamEvent::Message(posted)) = next(&mut events).await else {
            panic!("expected the mismatched value as a push");
        };
        assert_eq!(posted.message, "key=wrong");

        let (reply, ()) = tokio::try_join!(
            interaction.request(epoch, 1, b"2", |line| line == "key=expected"),
            async {
                let mut byte = [0];
                peer.receive(&mut byte).await?;
                assert_eq!(byte, *b"a");
                peer.send(b"probe-a\n").await?;
                peer.receive(&mut byte).await?;
                assert_eq!(byte, *b"2");
                peer.send(b"key=expected\n").await
            },
        )
        .unwrap();
        assert_eq!(reply.connection, epoch);
        assert_eq!(reply.message, "key=expected");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn cancelled_queued_command_does_not_block_the_next_request() {
    timeout(TEST_TIMEOUT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = native_io::Endpoint::from(listener.local_addr().unwrap());
        let (interaction, mut events) = start(
            endpoint,
            Duration::from_secs(2),
            1,
            |line: &String| (line == "key=old").then_some(0),
        );
        let peer = TcpTransport::from_stream(listener.accept().await.unwrap().0).unwrap();
        let Some(StreamEvent::Connected(epoch)) = next(&mut events).await else {
            panic!("expected connection");
        };

        // Cancel the first request after it reaches the peer, leaving an orphan.
        {
            let mut first = std::pin::pin!(interaction.request(epoch, 1, b"1", |line| line.starts_with("key=")));
            let mut byte = [0];
            tokio::select! {
                biased;
                result = &mut first => panic!("the orphan must still be waiting: {result:?}"),
                received = peer.receive(&mut byte) => {
                    received.unwrap();
                    assert_eq!(byte, *b"1");
                }
            }
        }

        // Poll once to enqueue the command, then cancel its waiter before
        // the orphan resolves.
        {
            let mut queued = std::pin::pin!(interaction.request(epoch, 1, b"2", |_| true));
            tokio::select! {
                biased;
                result = &mut queued => panic!("the queued command must still be waiting: {result:?}"),
                _ = std::future::ready(()) => {}
            }
        }

        let (reply, ()) = tokio::try_join!(
            biased;
            interaction.request(epoch, 1, b"3", |line| line.starts_with("key=")),
            async {
                peer.send(b"key=old\n").await?;
                let mut byte = [0];
                peer.receive(&mut byte).await?;
                assert_eq!(byte, *b"3");
                peer.send(b"key=fresh\n").await
            },
        ).unwrap();
        assert_eq!(reply.message, "key=fresh");
        let Some(StreamEvent::Message(late)) = next(&mut events).await else {
            panic!("expected the orphan reply as a push");
        };
        assert_eq!(late.message, "key=old");
    }).await.unwrap();
}

#[tokio::test]
async fn late_reply_after_timeout_is_pushed_and_cannot_answer_the_next_same_key_request() {
    timeout(TEST_TIMEOUT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = native_io::Endpoint::from(listener.local_addr().unwrap());
        let (interaction, mut events) =
            start(endpoint, Duration::from_millis(100), 1, |line: &String| {
                (line == "key=old").then_some(0)
            });
        let peer = TcpTransport::from_stream(listener.accept().await.unwrap().0).unwrap();
        let Some(StreamEvent::Connected(epoch)) = next(&mut events).await else {
            panic!("expected connection");
        };
        let mut byte = [0];
        let (first, received) = tokio::join!(
            interaction.request(epoch, 1, b"1", |line| line.starts_with("key=")),
            peer.receive(&mut byte),
        );
        received.unwrap();
        assert_eq!(byte, *b"1");
        assert_eq!(first.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert_eq!(interaction.connection(), Some(epoch));
        let (reply, ()) = tokio::try_join!(
            interaction.request(epoch, 1, b"2", |line| line.starts_with("key=")),
            async {
                peer.receive(&mut byte).await?;
                assert_eq!(byte, *b"a");
                peer.receive(&mut byte).await?;
                assert_eq!(byte, *b"b");
                peer.send(b"key=old\nprobe-a\n").await?;
                assert!(
                    timeout(Duration::from_millis(20), peer.receive(&mut byte))
                        .await
                        .is_err()
                );
                peer.send(b"probe-b\n").await?;
                peer.receive(&mut byte).await?;
                assert_eq!(byte, *b"2");
                peer.send(b"key=fresh\n").await
            },
        )
        .unwrap();
        assert_eq!(reply.message, "key=fresh");
        let Some(StreamEvent::Message(late)) = next(&mut events).await else {
            panic!("expected late reply as a push");
        };
        assert_eq!(late.message, "key=old");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn idle_peer_with_open_socket_disconnects_after_three_unanswered_probes() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = Endpoint::from(listener.local_addr().unwrap());
    let (_interaction, mut events) = start(endpoint, Duration::from_millis(200), 0, |_| None);
    let started = tokio::time::Instant::now();
    timeout(Duration::from_secs(12), async {
        let peer = TcpTransport::from_stream(listener.accept().await.unwrap().0).unwrap();
        assert!(matches!(
            next(&mut events).await,
            Some(StreamEvent::Connected(_))
        ));
        let mut previous = started;
        for expected in b"abc" {
            let mut byte = [0];
            peer.receive(&mut byte).await.unwrap();
            assert_eq!(byte[0], *expected);
            if *expected == b'a' {
                assert!(started.elapsed() >= Duration::from_secs(5));
            } else {
                assert!(previous.elapsed() <= Duration::from_secs(1));
            }
            previous = tokio::time::Instant::now();
        }
        assert!(matches!(
            next(&mut events).await,
            Some(StreamEvent::Disconnected)
        ));
        assert!(started.elapsed() <= Duration::from_secs(10));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn accepting_but_mute_peer_does_not_reset_reconnect_backoff() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = Endpoint::from(listener.local_addr().unwrap());
    let reply_timeout = Duration::from_millis(60);
    let (interaction, mut events) = start(endpoint, reply_timeout, 0, |_| None);
    timeout(Duration::from_secs(7), async {
        let mut previous = None::<tokio::time::Instant>;
        for minimum_backoff in [0, 100, 200, 400, 800, 1600] {
            let peer = TcpTransport::from_stream(listener.accept().await.unwrap().0).unwrap();
            if let Some(previous) = previous {
                let request_and_probes = reply_timeout * 4;
                assert!(
                    previous.elapsed()
                        >= request_and_probes + Duration::from_millis(minimum_backoff - 20)
                );
            }
            let Some(StreamEvent::Connected(epoch)) = next(&mut events).await else {
                panic!("expected a new TCP connection");
            };
            // Measure from before the request triggers the fence. Observing
            // Disconnected can happen after the next backoff has already started.
            previous = Some(tokio::time::Instant::now());
            // Request immediately so this test exercises backoff without
            // also waiting for the idle period on each connection.
            assert_eq!(
                interaction
                    .request(epoch, 1, b"?", |_| true)
                    .await
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::TimedOut
            );
            let mut byte = [0];
            peer.receive(&mut byte).await.unwrap();
            assert_eq!(byte, *b"?");
            assert!(matches!(
                next(&mut events).await,
                Some(StreamEvent::Disconnected)
            ));
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn continuous_pushes_cannot_keep_an_unanswered_probe_fence_open() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = Endpoint::from(listener.local_addr().unwrap());
    let (interaction, mut events) = start(endpoint, Duration::from_millis(200), 0, |_| None);
    let peer = TcpTransport::from_stream(listener.accept().await.unwrap().0).unwrap();
    let Some(StreamEvent::Connected(epoch)) = next(&mut events).await else {
        panic!("expected connection");
    };
    let mut byte = [0];
    let (reply, ()) = tokio::join!(
        interaction.request(epoch, 1, b"?", |line| line == "reply"),
        async {
            peer.receive(&mut byte).await.unwrap();
            assert_eq!(byte, *b"?");
            peer.send(b"reply\n").await.unwrap();
        }
    );
    reply.unwrap();
    let pushing = tokio::spawn(async move {
        loop {
            if peer.send(b"surface\n").await.is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });

    let started = tokio::time::Instant::now();
    assert_eq!(
        interaction
            .request(epoch, 1, b"?", |line| line == "reply")
            .await
            .unwrap_err()
            .kind(),
        io::ErrorKind::TimedOut
    );
    let event = timeout(Duration::from_secs(3), next(&mut events)).await;
    pushing.abort();
    assert!(matches!(event, Ok(Some(StreamEvent::Disconnected))));
    assert!(started.elapsed() <= Duration::from_secs(10));
}

#[tokio::test]
async fn unsolicited_message_before_eof_does_not_reset_backoff() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = Endpoint::from(listener.local_addr().unwrap());
    let (_interaction, mut events) = start(endpoint, Duration::from_millis(200), 0, |_| None);
    timeout(Duration::from_secs(7), async {
        let mut closed_at = None::<tokio::time::Instant>;
        for minimum_wait in [0, 80, 175, 375, 775, 1575] {
            let peer = TcpTransport::from_stream(listener.accept().await.unwrap().0).unwrap();
            assert!(matches!(
                next(&mut events).await,
                Some(StreamEvent::Connected(_))
            ));
            if let Some(closed_at) = closed_at {
                assert!(closed_at.elapsed() >= Duration::from_millis(minimum_wait));
            }
            peer.send(b"surface\n").await.unwrap();
            closed_at = Some(tokio::time::Instant::now());
            drop(peer);
            assert!(matches!(
                events.recv().await,
                Some(StreamEvent::Disconnected)
            ));
        }
    })
    .await
    .unwrap();
}

struct DeadlinePeer {
    ready: tokio::sync::watch::Sender<Option<tokio::time::Instant>>,
    reply_timeout: Duration,
}

impl Transport for DeadlinePeer {
    async fn send(&self, bytes: &[u8]) -> io::Result<()> {
        if bytes == b"?" {
            self.ready
                .send_replace(Some(tokio::time::Instant::now() + self.reply_timeout));
        }
        Ok(())
    }

    async fn receive(&self, buffer: &mut [u8]) -> io::Result<usize> {
        let mut ready = self.ready.subscribe();
        let reply_at = ready.wait_for(Option::is_some).await.unwrap().unwrap();
        if reply_at > tokio::time::Instant::now() {
            tokio::time::sleep_until(reply_at).await;
        }
        self.ready.send_replace(None);
        let reply = b"reply\n";
        buffer[..reply.len()].copy_from_slice(reply);
        Ok(reply.len())
    }
}

#[tokio::test(start_paused = true)]
async fn readable_reply_at_deadline_wins_over_timeout() {
    let endpoint: Endpoint = "127.0.0.1:51325".parse().unwrap();
    let reply_timeout = Duration::from_millis(200);
    let (interaction, mut events) = StreamInteraction::start(
        EndpointResolver::new(endpoint, |_| async { None }, |_, _| async { true }),
        move |endpoint| async move {
            let ready = tokio::sync::watch::channel(None).0;
            Ok((
                DeadlinePeer {
                    ready,
                    reply_timeout,
                },
                endpoint,
            ))
        },
        || Lines(Vec::new()),
        stream_config(reply_timeout),
        0,
        |_| None,
    );
    timeout(TEST_TIMEOUT, async {
        let Some(StreamEvent::Connected(epoch)) = next(&mut events).await else {
            panic!("expected connection");
        };
        let reply = interaction
            .request(epoch, 1, b"?", |line| line == "reply")
            .await
            .unwrap();
        assert_eq!(reply.message, "reply");
    })
    .await
    .unwrap();
}

#[tokio::test(start_paused = true)]
async fn healthy_peer_verification_can_outlast_the_reply_timeout() {
    let endpoint: Endpoint = "127.0.0.1:51325".parse().unwrap();
    let reply_timeout = Duration::from_millis(200);
    let (_interaction, mut events) = StreamInteraction::start(
        EndpointResolver::new(
            endpoint,
            |_| async { None },
            |_, _| async {
                tokio::time::sleep(Duration::from_millis(350)).await;
                true
            },
        ),
        move |endpoint| async move {
            let ready = tokio::sync::watch::channel(None).0;
            Ok((
                DeadlinePeer {
                    ready,
                    reply_timeout,
                },
                endpoint,
            ))
        },
        || Lines(Vec::new()),
        stream_config(reply_timeout),
        0,
        |_| None,
    );
    let event = timeout(Duration::from_secs(1), events.recv()).await;
    assert!(matches!(event, Ok(Some(StreamEvent::Connected(_)))));
}

#[tokio::test]
async fn timed_out_batch_reserves_earlier_reply_keys_until_fenced() {
    timeout(TEST_TIMEOUT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = Endpoint::from(listener.local_addr().unwrap());
        let (interaction, mut events) = start(endpoint, Duration::from_millis(150), 1, |line| {
            (line == "probe-a").then_some(0)
        });
        let peer = TcpTransport::from_stream(listener.accept().await.unwrap().0).unwrap();
        let Some(StreamEvent::Connected(epoch)) = next(&mut events).await else {
            panic!("expected connection");
        };
        let mut byte = [0];
        let (batch, received) = tokio::join!(
            interaction.request_batch(epoch, b"m", vec![10, 1]),
            peer.receive(&mut byte),
        );
        received.unwrap();
        assert_eq!(byte, *b"m");
        assert_eq!(batch.unwrap_err().kind(), io::ErrorKind::TimedOut);
        let (next_reply, ()) = tokio::try_join!(
            interaction.request(epoch, 1, b"?", |line| line.starts_with("key=")),
            async {
                peer.receive(&mut byte).await?;
                // The earlier Get used the first probe's key.
                assert_eq!(byte, *b"b");
                peer.send(b"probe-a\nkey=old\n").await?;
                assert!(
                    timeout(Duration::from_millis(20), peer.receive(&mut byte))
                        .await
                        .is_err()
                );
                peer.send(b"probe-b\n").await?;
                peer.receive(&mut byte).await?;
                assert_eq!(byte, *b"?");
                peer.send(b"key=fresh\n").await
            },
        )
        .unwrap();
        assert_eq!(next_reply.message, "key=fresh");
        let Some(StreamEvent::Message(late)) = next(&mut events).await else {
            panic!("expected the earlier Get's reply as a push");
        };
        assert_eq!(late.message, "probe-a");
    })
    .await
    .unwrap();
}
