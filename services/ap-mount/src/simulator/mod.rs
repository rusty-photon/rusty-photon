//! The GTO controller in software, behind the `mock` feature.
//!
//! The simulator sits at the far end of an in-memory byte stream
//! ([`tokio::io::duplex`]), and the driver reaches it through its real
//! stream transport, [`SerialFrameTransport`], the one every TCP and serial
//! link uses ([`SimulatorFactory`]). So the reply shapes, the silence of a
//! refused goto and its settle, the late reply and the line-feed filler are
//! met where the driver meets them on a wire. Each frame it receives is
//! parsed with [`Command::from_wire`], never by matching text, and answered
//! by the [`model`]; every reply names its source ([`replies`]), and every
//! frame is logged with its time ([`Simulator::commands`]).
//!
//! A mock binary serves it in place of its configured link, and mounts
//! [`routes`] beside the Alpaca API: a scenario seeds and changes the state
//! through `/debug/v1/mock-state` while the service runs, and reads every
//! frame through `/debug/v1/mock-commands`. The binary takes the state to
//! start in with `--simulator-state <file>`, a [`StatePatch`] as JSON, so a
//! scenario seeds what the start's handshake reads. The simulator lives as
//! long as the process, so a reload's new transport opens a new connection
//! to the same controller.
//!
//! See `docs/services/ap-mount.md` § The simulator.

pub mod model;
pub mod replies;
pub mod routes;
pub mod state;

use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ap_gto_protocol::{Command, EscapedBytes};
use async_trait::async_trait;
use rusty_photon_shared_transport::{
    FrameTransport, SerialFrameTransport, TransportError, TransportFactory,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::sync::watch;
use tokio::time::Instant;
use tracing::debug;

use model::Model;
pub use state::{LoggedFrame, StatePatch, StateView};

/// The bytes each direction of a connection buffers.
const PIPE_CAPACITY: usize = 4_096;

/// The longest frame the driver's transport reads: `:MS#`'s refusal and
/// `:CM#`'s match are 32 characters.
pub const MAX_FRAME: usize = 64;

/// The controller, shared by every connection and by the debug routes.
#[derive(Debug, Clone)]
pub struct Simulator {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    model: Mutex<Model>,
    log: Mutex<Vec<LoggedFrame>>,
    /// Bumped each time the link drops, which closes every connection.
    epoch: watch::Sender<u64>,
    start: Instant,
    connections: AtomicU64,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Default for Simulator {
    fn default() -> Self {
        Self::new()
    }
}

impl Simulator {
    /// A controller in rig2's captured state: initialized, parked at Park 3.
    #[must_use]
    pub fn new() -> Self {
        let (epoch, _) = watch::channel(0);
        Self {
            inner: Arc::new(Inner {
                model: Mutex::new(Model::default()),
                log: Mutex::new(Vec::new()),
                epoch,
                start: Instant::now(),
                connections: AtomicU64::new(0),
            }),
        }
    }

    /// A controller in rig2's captured state changed by `patch`.
    #[must_use]
    pub fn with_state(patch: &StatePatch) -> Self {
        let simulator = Self::new();
        simulator.apply(patch);
        simulator
    }

    fn now(&self) -> Duration {
        self.inner.start.elapsed()
    }

    /// Changes the state, as `PUT /debug/v1/mock-state` does. A link that
    /// drops closes every open connection.
    pub fn apply(&self, patch: &StatePatch) {
        let now = self.now();
        let dropped = {
            let mut model = lock(&self.inner.model);
            let before = model.link();
            model.apply(now, patch);
            before == state::Link::Up && model.link() == state::Link::Dropped
        };
        if dropped {
            debug!("simulator: the link drops");
            self.inner.epoch.send_modify(|e| *e = e.wrapping_add(1));
        }
    }

    /// The state as a scenario reads it.
    #[must_use]
    pub fn view(&self) -> StateView {
        let now = self.now();
        let mut model = lock(&self.inner.model);
        model.advance(now);
        model.view(now)
    }

    /// Every frame received, in order.
    #[must_use]
    pub fn commands(&self) -> Vec<LoggedFrame> {
        lock(&self.inner.log).clone()
    }

    /// Opens a connection: the near end of a new byte stream, whose far end
    /// this simulator serves until the link drops or the near end closes.
    ///
    /// # Errors
    ///
    /// `ConnectionRefused` while the link is down or the power is cut.
    pub fn connect(&self) -> io::Result<DuplexStream> {
        let format = {
            let model = lock(&self.inner.model);
            if model.link() == state::Link::Dropped {
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionRefused,
                    "the simulated controller's link is down",
                ));
            }
            model.connections_answer()
        };
        let id = self
            .inner
            .connections
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        let (near, far) = tokio::io::duplex(PIPE_CAPACITY);
        let simulator = self.clone();
        let epoch = self.inner.epoch.subscribe();
        tokio::spawn(async move {
            simulator
                .serve(id, far, format == state::Format::Long, epoch)
                .await;
        });
        debug!("simulator: connection {id} opens");
        Ok(near)
    }

    /// Answers one frame on connection `id`, logging it.
    fn exchange(&self, id: u64, frame: &[u8], long: &mut bool) -> Reply {
        let now = self.now();
        let parsed = Command::from_wire(frame);
        let (answer, line_feed) = {
            let mut model = lock(&self.inner.model);
            let answer = model.exchange(now, &parsed, long);
            (answer, model.line_feed())
        };
        let entry = LoggedFrame {
            at_ms: u64::try_from(now.as_millis()).unwrap_or(u64::MAX),
            connection: id,
            frame: EscapedBytes::new(frame).as_str().to_owned(),
            command: parsed.as_ref().ok().map(|c| c.mnemonic().to_owned()),
            refused: parsed.as_ref().err().map(ToString::to_string),
            reply: EscapedBytes::new(&answer.reply).as_str().to_owned(),
            reply_source: answer.source.to_string(),
        };
        debug!(
            "simulator: {} -> {} ({})",
            entry.frame, entry.reply, entry.reply_source
        );
        lock(&self.inner.log).push(entry);
        let mut bytes = answer.reply;
        if line_feed && !bytes.is_empty() {
            bytes.push(b'\n');
        }
        Reply {
            bytes,
            delay: answer.delay,
            late: answer.late,
        }
    }

    /// Serves connection `id` until the link drops or the near end closes.
    ///
    /// A reply with a delay holds the line, as a slow controller does. A
    /// late reply does not: it waits beside the loop, which goes on
    /// answering the frames that follow, and is written once its time has
    /// come, between two exchanges. A frame already received is answered
    /// before a late reply whose time comes with it.
    async fn serve(
        &self,
        id: u64,
        mut stream: DuplexStream,
        mut long: bool,
        mut epoch: watch::Receiver<u64>,
    ) {
        let mut pending: Vec<u8> = Vec::new();
        let mut chunk = [0_u8; 256];
        let mut late: Option<(Instant, Vec<u8>)> = None;
        loop {
            let due = late.as_ref().map(|(at, _)| *at);
            let read = tokio::select! {
                biased;
                _ = epoch.changed() => break,
                read = stream.read(&mut chunk) => Some(read),
                () = sleep_until_due(due) => None,
            };
            let n = match read {
                None => {
                    if let Some((_, bytes)) = late.take() {
                        if stream.write_all(&bytes).await.is_err() {
                            return;
                        }
                    }
                    continue;
                }
                Some(Ok(0) | Err(_)) => break,
                Some(Ok(n)) => n,
            };
            pending.extend(chunk.iter().take(n));
            while let Some(end) = pending.iter().position(|b| *b == b'#') {
                let frame: Vec<u8> = pending.drain(..=end).collect();
                let reply = self.exchange(id, &frame, &mut long);
                if !reply.late.is_zero() {
                    let at = Instant::now()
                        .checked_add(reply.late)
                        .unwrap_or_else(Instant::now);
                    late = Some((at, reply.bytes));
                    continue;
                }
                if !reply.delay.is_zero() {
                    tokio::select! {
                        () = tokio::time::sleep(reply.delay) => {}
                        _ = epoch.changed() => return,
                    }
                }
                if !reply.bytes.is_empty() && stream.write_all(&reply.bytes).await.is_err() {
                    return;
                }
            }
        }
        debug!("simulator: connection {id} closes");
    }
}

/// One frame's reply as it reaches the wire.
struct Reply {
    bytes: Vec<u8>,
    /// How long the reply holds the line before it is written.
    delay: Duration,
    /// How long after the frame the reply is written, the line left free.
    late: Duration,
}

/// Resolves at `due`, or never when there is nothing due.
async fn sleep_until_due(due: Option<Instant>) {
    match due {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// Opens each conduit onto the simulator: what a mock binary's transport
/// opens in place of its TCP or serial link, the controller's line feed
/// taken as reply filler as the TCP link takes it.
#[derive(Debug, Clone)]
pub struct SimulatorFactory {
    simulator: Simulator,
    read_timeout: Duration,
}

impl SimulatorFactory {
    /// A factory whose transports wait `read_timeout` for a reply.
    #[must_use]
    pub const fn new(simulator: Simulator, read_timeout: Duration) -> Self {
        Self {
            simulator,
            read_timeout,
        }
    }
}

#[async_trait]
impl TransportFactory for SimulatorFactory {
    async fn open(&self) -> Result<Box<dyn FrameTransport>, TransportError> {
        let stream = self.simulator.connect().map_err(TransportError::Open)?;
        Ok(Box::new(
            SerialFrameTransport::new(stream, b'#', MAX_FRAME)
                .with_read_timeout(self.read_timeout)
                .with_reply_filler(b"\n"),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::state::{Link, MountSeed, Power};
    use super::*;

    async fn write(stream: &mut DuplexStream, bytes: &[u8]) {
        stream.write_all(bytes).await.unwrap();
    }

    async fn read_until_hash(stream: &mut DuplexStream) -> Vec<u8> {
        let mut out = Vec::new();
        let mut byte = [0_u8; 1];
        while !out.ends_with(b"#") {
            stream.read_exact(&mut byte).await.unwrap();
            out.push(byte[0]);
        }
        out
    }

    #[tokio::test]
    async fn test_connection_answers_reads_and_logs_them() {
        let sim = Simulator::new();
        let mut s = sim.connect().unwrap();
        write(&mut s, b"#:GOS#").await;
        assert_eq!(read_until_hash(&mut s).await, b"P99000261P000039#");
        let log = sim.commands();
        assert_eq!(log.len(), 2);
        assert_eq!(log[0].frame, "#");
        assert_eq!(log[1].command.as_deref(), Some(":GOS#"));
        assert_eq!(log[1].connection, 1);
        assert!(log[1].reply_source.starts_with("modelled"));
    }

    #[tokio::test]
    async fn test_long_format_is_per_connection() {
        let sim = Simulator::new();
        let mut a = sim.connect().unwrap();
        write(&mut a, b":U#:GD#").await;
        assert_eq!(read_until_hash(&mut a).await, b"+89*59:58.9#");
        let mut b = sim.connect().unwrap();
        write(&mut b, b":GD#").await;
        assert_eq!(read_until_hash(&mut b).await, b"+90*00#");
    }

    #[tokio::test]
    async fn test_line_feed_follows_each_reply() {
        let sim = Simulator::with_state(&StatePatch {
            line_feed_after_reply: Some(true),
            ..StatePatch::default()
        });
        let mut s = sim.connect().unwrap();
        write(&mut s, b":pS#:pS#").await;
        let mut buf = [0_u8; 12];
        s.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"West#\nWest#\n");
    }

    #[tokio::test]
    async fn test_unparsed_frame_is_logged_with_its_refusal() {
        let sim = Simulator::new();
        let mut s = sim.connect().unwrap();
        write(&mut s, b":RG2#:pS#").await;
        assert_eq!(read_until_hash(&mut s).await, b"West#");
        let log = sim.commands();
        assert_eq!(log[0].command, None);
        assert!(log[0].refused.is_some());
        assert_eq!(log[0].reply, "");
    }

    #[tokio::test]
    async fn test_dropped_link_closes_connections_and_refuses_opens() {
        let sim = Simulator::new();
        let mut s = sim.connect().unwrap();
        sim.apply(&StatePatch {
            link: Some(Link::Dropped),
            ..StatePatch::default()
        });
        let mut buf = [0_u8; 1];
        assert_eq!(s.read(&mut buf).await.unwrap(), 0);
        assert_eq!(
            sim.connect().unwrap_err().kind(),
            io::ErrorKind::ConnectionRefused
        );
        sim.apply(&StatePatch {
            link: Some(Link::Up),
            ..StatePatch::default()
        });
        sim.connect().unwrap();
    }

    #[tokio::test]
    async fn test_power_cut_drops_link_and_power_up_is_uninitialized() {
        let sim = Simulator::with_state(&StatePatch {
            mount: Some(MountSeed::Tracking),
            ..StatePatch::default()
        });
        sim.apply(&StatePatch {
            power: Some(Power::Cut),
            ..StatePatch::default()
        });
        sim.connect().unwrap_err();
        sim.apply(&StatePatch {
            power: Some(Power::On),
            ..StatePatch::default()
        });
        let view = sim.view();
        assert!(!view.initialized);
        assert!(view.parked);
        let mut s = sim.connect().unwrap();
        write(&mut s, b":U#:GD#").await;
        assert_eq!(read_until_hash(&mut s).await, b"+90*00:00#");
    }

    #[tokio::test(start_paused = true)]
    async fn test_late_zero_arrives_after_its_delay() {
        let sim = Simulator::with_state(&StatePatch {
            mount: Some(MountSeed::Tracking),
            goto_reply_delay_ms: Some(1_500),
            ..StatePatch::default()
        });
        let mut s = sim.connect().unwrap();
        write(&mut s, b":Sh-01:00:00.00#:Sd+45*00:00.0#").await;
        let mut ones = [0_u8; 2];
        s.read_exact(&mut ones).await.unwrap();
        assert_eq!(&ones, b"11");
        write(&mut s, b":MS#").await;
        let started = Instant::now();
        let mut zero = [0_u8; 1];
        s.read_exact(&mut zero).await.unwrap();
        assert_eq!(&zero, b"0");
        assert!(started.elapsed() >= Duration::from_millis(1_500));
    }

    #[tokio::test(start_paused = true)]
    async fn test_frames_during_a_late_zero_are_answered_before_it() {
        let sim = Simulator::with_state(&StatePatch {
            mount: Some(MountSeed::Tracking),
            goto_reply_delay_ms: Some(3_000),
            ..StatePatch::default()
        });
        let mut s = sim.connect().unwrap();
        write(&mut s, b":Sh-01:00:00.00#:Sd+45*00:00.0#").await;
        let mut ones = [0_u8; 2];
        s.read_exact(&mut ones).await.unwrap();
        write(&mut s, b":MS#").await;
        tokio::time::sleep(Duration::from_millis(1_250)).await;
        write(&mut s, b":GOS#").await;
        let status = read_until_hash(&mut s).await;
        assert_eq!(status.get(3), Some(&b'S'), "{status:?}");
        let started = Instant::now();
        let mut zero = [0_u8; 1];
        s.read_exact(&mut zero).await.unwrap();
        assert_eq!(&zero, b"0");
        assert!(started.elapsed() >= Duration::from_millis(1_700));
    }

    fn spec(command: &[u8]) -> rusty_photon_shared_transport::ReplySpec {
        use ap_gto_protocol::{ReplyShape, Silence};
        use rusty_photon_shared_transport::{ReplyShape as Shape, ReplySpec, Silence as Quiet};
        let command = Command::from_wire(command).unwrap();
        let shape = match command.reply_shape() {
            ReplyShape::Nothing => return ReplySpec::Nothing,
            ReplyShape::Frames(n) => Shape::Frames(usize::from(n)),
            ReplyShape::Bytes(n) => Shape::Bytes(usize::from(n)),
            ReplyShape::FirstDecides { alone } => Shape::FirstDecides { alone },
        };
        let silence = match command.silence() {
            Silence::Failure => Quiet::Failure,
            Silence::Answer => Quiet::Answer {
                after: Duration::from_secs(1),
                settle: Duration::from_millis(250),
            },
        };
        ReplySpec::Expect { shape, silence }
    }

    async fn exchange(transport: &mut Box<dyn FrameTransport>, command: &[u8]) -> String {
        use rusty_photon_shared_transport::Reply;
        transport.send_frame(command).await.unwrap();
        let mut buf = Vec::new();
        match transport.recv_reply(spec(command), &mut buf).await.unwrap() {
            Reply::Read(b) => String::from_utf8_lossy(b).into_owned(),
            Reply::Late(b) => format!("late {}", String::from_utf8_lossy(b)),
            Reply::Nothing => "nothing".to_owned(),
            Reply::Silent => "silent".to_owned(),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn test_reply_shapes_through_the_real_transport_with_line_feeds() {
        let sim = Simulator::with_state(&StatePatch {
            mount: Some(MountSeed::Tracking),
            line_feed_after_reply: Some(true),
            ..StatePatch::default()
        });
        let factory = SimulatorFactory::new(sim.clone(), Duration::from_secs(2));
        let mut t = factory.open().await.unwrap();
        assert_eq!(exchange(&mut t, b":U#").await, "nothing");
        assert_eq!(exchange(&mut t, b":Sh-01:00:00.00#").await, "1");
        assert_eq!(exchange(&mut t, b":Sd+45*00:00.0#").await, "1");
        assert_eq!(exchange(&mut t, b":MS#").await, "0");
        assert_eq!(exchange(&mut t, b":pS#").await, "West#");
        assert_eq!(
            exchange(&mut t, b":SC11/29/26#").await.matches('#').count(),
            2
        );
    }

    #[tokio::test(start_paused = true)]
    async fn test_silent_and_late_gotos_through_the_real_transport() {
        let sim = Simulator::with_state(&StatePatch {
            mount: Some(MountSeed::Tracking),
            goto_answer: Some(state::GotoAnswer::RefuseSilently),
            ..StatePatch::default()
        });
        let factory = SimulatorFactory::new(sim.clone(), Duration::from_secs(2));
        let mut t = factory.open().await.unwrap();
        exchange(&mut t, b":Sh-01:00:00.00#").await;
        exchange(&mut t, b":Sd+45*00:00.0#").await;
        assert_eq!(exchange(&mut t, b":MS#").await, "silent");
        sim.apply(&StatePatch {
            goto_answer: Some(state::GotoAnswer::Accept),
            goto_reply_delay_ms: Some(1_100),
            ..StatePatch::default()
        });
        assert_eq!(exchange(&mut t, b":MS#").await, "late 0");
    }

    #[tokio::test]
    async fn test_factory_opens_a_frame_transport_onto_the_simulator() {
        let sim = Simulator::new();
        let factory = SimulatorFactory::new(sim.clone(), Duration::from_secs(1));
        let mut transport = factory.open().await.unwrap();
        transport.send_frame(b":GOS#").await.unwrap();
        let mut buf = Vec::new();
        transport.recv_frame(&mut buf).await.unwrap();
        assert_eq!(buf, b"P99000261P000039#");
        sim.apply(&StatePatch {
            link: Some(Link::Dropped),
            ..StatePatch::default()
        });
        assert!(matches!(factory.open().await, Err(TransportError::Open(_))));
    }
}
