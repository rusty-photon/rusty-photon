//! `open_tcp_stream` and the stream transport over a TCP connection.
//!
//! Against a listener on the loopback address, dialled by its address
//! literal, so the connection reaches this test's listener and nothing
//! else. On real time: the verdicts need the sockets' replies, which a
//! paused clock can outrun (docs/skills/testing.md §6.12).

// Curated test-scope allow list — documented in the root Cargo.toml [workspace.lints] block.
#![allow(
    clippy::needless_pass_by_ref_mut,
    clippy::needless_pass_by_value,
    clippy::unused_async,
    clippy::unused_async_trait_impl,
    clippy::used_underscore_binding,
    clippy::significant_drop_tightening,
    clippy::significant_drop_in_scrutinee,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    clippy::cast_possible_wrap,
    clippy::suboptimal_flops,
    clippy::too_many_lines,
    clippy::option_if_let_else,
    clippy::match_same_arms,
    clippy::float_cmp,
    clippy::similar_names,
    clippy::struct_excessive_bools
)]

use std::io;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rusty_photon_shared_transport::{
    open_tcp_stream, Codec, FrameTransport, Hooks, Reply, ReplyShape, ReplySpec,
    SerialFrameTransport, SessionError, SharedTransport, Silence, TransportError, TransportFactory,
};
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::sync::mpsc;

/// The bound on every open here: generous, since nothing here should
/// come near it.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a test waits for the supervisor to recover the link.
const RECOVERY: Duration = Duration::from_secs(10);

/// The `after` of a slew's silence: well past a loopback round trip.
const AFTER: Duration = Duration::from_millis(300);

/// The `settle` after a slew's silence.
const SETTLE: Duration = Duration::from_millis(100);

#[derive(Debug, Error)]
#[error("never")]
struct NeverFails;

/// A GTO-shaped codec: a command starting `slew` has `:MS#`'s reply,
/// every other one frame. Decodes a silence to `<silent>`.
#[derive(Clone)]
struct Gto;

impl Codec for Gto {
    type Command = Vec<u8>;
    type Response = Vec<u8>;
    type Error = NeverFails;

    fn encode(&self, cmd: &Self::Command) -> Vec<u8> {
        cmd.clone()
    }

    fn decode(&self, bytes: &[u8]) -> Result<Self::Response, Self::Error> {
        Ok(bytes.to_vec())
    }

    /// Keeps what waits on the line, so the line feed after a reply
    /// reaches the next exchange and the reply filler is what drops it.
    fn discard_before_send(&self, _cmd: &Self::Command) -> bool {
        false
    }

    fn reply(&self, cmd: &Self::Command) -> ReplySpec {
        if cmd.starts_with(b"slew") {
            ReplySpec::Expect {
                shape: ReplyShape::FirstDecides { alone: b"0" },
                silence: Silence::Answer {
                    after: AFTER,
                    settle: SETTLE,
                },
            }
        } else {
            ReplySpec::FRAME
        }
    }

    fn decode_reply(
        &self,
        _cmd: &Self::Command,
        reply: Reply<'_>,
    ) -> Result<Self::Response, Self::Error> {
        Ok(match reply {
            Reply::Silent => b"<silent>".to_vec(),
            other => other.bytes().to_vec(),
        })
    }
}

/// Opens a TCP connection to `port` on the loopback address and wraps
/// it as a TCP factory does, with `filler` as the reply filler.
struct TcpFactory {
    port: u16,
    filler: &'static [u8],
}

#[async_trait]
impl TransportFactory for TcpFactory {
    async fn open(&self) -> Result<Box<dyn FrameTransport>, TransportError> {
        let stream = open_tcp_stream("127.0.0.1", self.port, CONNECT_TIMEOUT).await?;
        Ok(Box::new(
            SerialFrameTransport::new(stream, b'#', 64)
                .with_read_timeout(Duration::from_secs(2))
                .with_reply_filler(self.filler),
        ))
    }
}

/// A listener on the loopback address, its port, and each connection it
/// accepts, in order.
#[expect(
    clippy::unwrap_used,
    reason = "a test fixture that cannot be set up fails the test that needs it"
)]
async fn listen() -> (u16, mpsc::UnboundedReceiver<TcpStream>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (accepted, connections) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            if accepted.send(stream).is_err() {
                break;
            }
        }
    });
    (port, connections)
}

/// A started transport over `port`, whose supervisor retries every
/// 50 ms.
#[expect(
    clippy::unwrap_used,
    reason = "a test fixture that cannot be set up fails the test that needs it"
)]
async fn started(port: u16, filler: &'static [u8]) -> Arc<SharedTransport<Gto>> {
    let st = SharedTransport::new(Arc::new(TcpFactory { port, filler }), Gto, Hooks::noop());
    st.set_reconnect_interval(Duration::from_millis(50)).await;
    st.start().await.unwrap();
    st
}

/// The next connection the listener accepts.
#[expect(
    clippy::expect_used,
    reason = "a test fixture that cannot be set up fails the test that needs it"
)]
async fn next_connection(connections: &mut mpsc::UnboundedReceiver<TcpStream>) -> TcpStream {
    tokio::time::timeout(RECOVERY, connections.recv())
        .await
        .expect("a connection within the recovery bound")
        .expect("the listener is still accepting")
}

/// Answer each `#`-terminated frame on `stream` with what `answer`
/// gives for it, written as it is.
fn serve(stream: TcpStream, answer: fn(&[u8]) -> &'static [u8]) {
    tokio::spawn(async move {
        let mut stream = BufReader::new(stream);
        let mut frame = Vec::new();
        loop {
            frame.clear();
            match stream.read_until(b'#', &mut frame).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let reply = answer(&frame);
            if stream.get_mut().write_all(reply).await.is_err() {
                break;
            }
        }
    });
}

/// Wait for the supervisor to have recovered the link.
#[expect(
    clippy::expect_used,
    reason = "a link that does not recover fails the test waiting on it"
)]
async fn wait_until_available(st: &SharedTransport<Gto>) {
    tokio::time::timeout(RECOVERY, async {
        while !st.is_available() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the transport recovers within the recovery bound");
}

#[tokio::test]
async fn the_opened_stream_has_tcp_nodelay_set() {
    let (port, mut connections) = listen().await;

    let stream = open_tcp_stream("127.0.0.1", port, CONNECT_TIMEOUT)
        .await
        .unwrap();

    assert!(
        stream.nodelay().unwrap(),
        "each frame goes out when it is written"
    );
    let _peer = next_connection(&mut connections).await;
}

#[tokio::test]
async fn a_refused_connect_is_an_open_error() {
    // The local port of a connection this test holds: the port stays
    // this test's while the connection stands, and nothing listens on
    // it, so every connect to it is refused. A port that is only bound
    // is not refused on macOS, whose TCP drops a SYN that reaches a
    // socket neither listening nor connected and sends no reset. Bound
    // before it connects, because Linux never hands a port bound that
    // way to an outgoing connect as its source, so the connect below
    // cannot be given this port and reach itself.
    let (peer_port, _connections) = listen().await;
    let socket = TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let held = socket
        .connect(format!("127.0.0.1:{peer_port}").parse().unwrap())
        .await
        .unwrap();
    let port = held.local_addr().unwrap().port();

    let err = open_tcp_stream("127.0.0.1", port, CONNECT_TIMEOUT)
        .await
        .unwrap_err();

    match err {
        TransportError::Open(e) => assert_eq!(e.kind(), io::ErrorKind::ConnectionRefused),
        other => panic!("expected Open, got {other:?}"),
    }
}

#[tokio::test]
async fn an_eof_wakes_the_supervisor_which_connects_afresh() {
    let (port, mut connections) = listen().await;
    let st = started(port, b"").await;
    let mut first = next_connection(&mut connections).await;
    let client = st.acquire().await.unwrap();

    // The controller closes its end, and keeps reading.
    first.shutdown().await.unwrap();
    let err = client.request(b"ping#".to_vec()).await.unwrap_err();

    assert!(
        matches!(err, SessionError::Transport(TransportError::Eof)),
        "got {err:?}"
    );
    let second = next_connection(&mut connections).await;
    serve(second, |_| b"pong#");
    wait_until_available(&st).await;
    assert_eq!(client.request(b"ping#".to_vec()).await.unwrap(), b"pong#");

    drop(first);
    client.close().await.unwrap();
    st.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_reset_wakes_the_supervisor_which_connects_afresh() {
    let (port, mut connections) = listen().await;
    let st = started(port, b"").await;
    let first = next_connection(&mut connections).await;
    let client = st.acquire().await.unwrap();

    // A controller that restarted and no longer knows the connection.
    first.set_zero_linger().unwrap();
    drop(first);
    let err = client.request(b"ping#".to_vec()).await.unwrap_err();

    assert!(
        matches!(err, SessionError::Transport(TransportError::Io(_))),
        "got {err:?}"
    );
    let second = next_connection(&mut connections).await;
    serve(second, |_| b"pong#");
    wait_until_available(&st).await;
    assert_eq!(client.request(b"ping#".to_vec()).await.unwrap(), b"pong#");

    client.close().await.unwrap();
    st.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_silence_bounded_exchange_and_the_filler_on_a_live_socket() {
    // The controller adds a line feed after each reply, as the GTOCP4
    // does over TCP, and answers the second slew with nothing.
    let (port, mut connections) = listen().await;
    let st = started(port, b"\n").await;
    let slews = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let connection = next_connection(&mut connections).await;
    let counted = Arc::clone(&slews);
    tokio::spawn(async move {
        let mut stream = BufReader::new(connection);
        let mut frame = Vec::new();
        loop {
            frame.clear();
            match stream.read_until(b'#', &mut frame).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let reply: &[u8] = if frame.starts_with(b"slew") {
                let nth = counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if nth == 0 {
                    b"0\n"
                } else {
                    b""
                }
            } else {
                b"pong#\n"
            };
            if stream.get_mut().write_all(reply).await.is_err() {
                break;
            }
        }
    });
    let client = st.acquire().await.unwrap();

    assert_eq!(client.request(b"ping#".to_vec()).await.unwrap(), b"pong#");
    assert_eq!(
        client.request(b"slew#".to_vec()).await.unwrap(),
        b"0",
        "the line feed after the ping's reply is not the slew's answer"
    );
    assert_eq!(
        client.request(b"slew#".to_vec()).await.unwrap(),
        b"<silent>",
        "the line feed after the first slew's reply does not end the silence"
    );
    assert_eq!(client.request(b"ping#".to_vec()).await.unwrap(), b"pong#");
    assert!(
        st.is_available() && !st.is_reconnecting(),
        "a silence that answers is no wire failure"
    );

    client.close().await.unwrap();
    st.shutdown().await.unwrap();
}
