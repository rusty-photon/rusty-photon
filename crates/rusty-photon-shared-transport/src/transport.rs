//! Frame-oriented transport abstractions.
//!
//! [`FrameTransport`] is the low-level interface a single open conduit
//! satisfies: send one frame, receive one frame. Framing (terminator
//! buffering for serial, datagram boundaries for UDP) lives on the
//! implementor. The shared crate provides two ready-made implementations
//! ([`SerialFrameTransport`] for any `AsyncRead + AsyncWrite + Unpin`
//! stream, [`UdpFrameTransport`] for `tokio::net::UdpSocket`) and services
//! plug in additional ones as needed.
//!
//! [`TransportFactory`] is the "open me a transport" trait. The
//! [`SharedTransport`] core holds a factory and calls `open()` once per
//! open: a lazy 0→1 `acquire`, a cold `start`, and each reconnect
//! attempt.
//!
//! [`SharedTransport`]: crate::SharedTransport

use std::future::Future;
use std::io;
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpStream, UdpSocket};
use tokio::time::{timeout, Instant};
use tokio_serial::SerialPortBuilderExt;
use tracing::{debug, trace};

use crate::error::TransportError;
use crate::reply::{Reply, ReplyShape, ReplySpec, Silence};

/// One open send/receive conduit.
///
/// All frame-by-frame I/O lives behind this trait. The connection layer
/// holds a [`Box<dyn FrameTransport>`] under a mutex (the request
/// arbitration lock); `&mut self` is therefore sufficient and no
/// internal locking is required.
///
/// # Implementations must bound their own I/O
///
/// Every `send_frame`, `recv_frame`, `recv_reply` and `discard_input`
/// MUST complete or fail within a bounded time, whatever the device
/// does. This is a contract, not a
/// suggestion: the arbitration lock is what
/// [`Connection::close`](crate::Connection) takes to release a conduit,
/// so an implementation that can block forever on a silent device
/// blocks the reconnect and the shutdown that need the port back —
/// which on Windows is the exclusive-handle failure this crate exists
/// to avoid. Timing out the *lock* instead would not help: it would
/// leave the old handle alive, which is the thing being released.
///
/// Both implementations here wrap each operation in a
/// [`tokio::time::timeout`] and report [`TransportError::Timeout`],
/// defaulting to [`DEFAULT_IO_TIMEOUT`]. What a conduit teardown waits
/// for is one whole *request*, not one operation: a request writes once
/// and then reads until a frame matches or the codec's
/// [`max_skip`](crate::Codec::max_skip) budget runs out, all under the
/// same lock. The bound is therefore the write timeout plus
/// `max_skip + 1` read timeouts — with `qhy-focuser`'s budget of 5, six
/// reads. Bounded, which is what matters here, but a codec that skips
/// generously is choosing a slower teardown.
#[async_trait]
pub trait FrameTransport: Send {
    /// Send one whole frame.
    ///
    /// For [`SerialFrameTransport`], writes `bytes` verbatim with no
    /// explicit flush (see [`SerialFrameTransport::send_frame`] for
    /// why) — any in-frame terminator the protocol requires is the
    /// caller's responsibility. For [`UdpFrameTransport`], emits
    /// exactly one `send` call (one datagram on the wire). The
    /// bytes-on-the-wire are the same as the bytes passed in.
    async fn send_frame(&mut self, bytes: &[u8]) -> Result<(), TransportError>;

    /// Receive one whole frame, overwriting `buf`.
    ///
    /// For [`SerialFrameTransport`], reads bytes until the configured
    /// terminator is seen; the terminator is **included** in the result,
    /// which is what [`Codec::decode`](crate::Codec::decode) receives.
    /// For [`UdpFrameTransport`], reads exactly one datagram; the buffer
    /// is resized to the datagram's length.
    async fn recv_frame(&mut self, buf: &mut Vec<u8>) -> Result<(), TransportError>;

    /// Receive one reply as `spec` describes, overwriting `buf`, and say
    /// which outcome it was ([§ Reply shapes](../../../docs/crates/rusty-photon-shared-transport.md#reply-shapes)).
    ///
    /// The default treats each frame [`Self::recv_frame`] returns as one
    /// unit of reply: `Frames(n)` is `n` units, `Bytes(n)` one unit of
    /// exactly `n` bytes (another length is [`TransportError::Framing`]),
    /// and
    /// [`ReplyShape::FirstDecides`] one unit. Under
    /// [`Silence::Answer`] the first unit is awaited for the shorter of
    /// `after` and the read timeout, and the settle reads units until
    /// none has arrived for `settle`, failing with `Framing` if the
    /// line has not gone quiet within `settle` plus
    /// [`DEFAULT_IO_TIMEOUT`], since the default cannot see the
    /// transport's own read timeout. Under [`ReplySpec::FRAME`] it is a
    /// plain `recv_frame`. That is right for a datagram transport and
    /// for a test double that scripts whole replies; a byte-stream
    /// transport overrides it, as [`SerialFrameTransport`] does.
    ///
    /// Bounded like every operation here: for a silence that answers,
    /// `after` for the first byte and, when none comes, the settle's
    /// bound after it.
    async fn recv_reply<'b>(
        &mut self,
        spec: ReplySpec,
        buf: &'b mut Vec<u8>,
    ) -> Result<Reply<'b>, TransportError> {
        recv_reply_by_units(self, spec, buf).await
    }

    /// Drop whatever input has arrived on this conduit and not been read,
    /// so that the next `recv_frame` returns only bytes that land after
    /// this call.
    ///
    /// The connection calls it right before `send_frame` when the codec's
    /// [`discard_before_send`](crate::Codec::discard_before_send) says so,
    /// which by default is before every command: a frame waiting there,
    /// one an earlier exchange left on the line or one a device sent
    /// unasked, would otherwise answer the command. It must return
    /// without waiting for the device — an empty input is the common
    /// case — and within the same bound every other operation here
    /// honours.
    ///
    /// Default: a no-op, which a test double that scripts its replies
    /// keeps, and so does [`UdpFrameTransport`]: on UDP a datagram that
    /// waits is read as the next reply. A byte-stream transport
    /// overrides it, as [`SerialFrameTransport`] does.
    async fn discard_input(&mut self) -> Result<(), TransportError> {
        Ok(())
    }
}

/// Constructs a fresh [`FrameTransport`] on every open: a lazy 0→1
/// [`acquire`](crate::SharedTransport::acquire), a cold
/// [`start`](crate::SharedTransport::start), and each reconnect attempt.
///
/// The factory carries the configuration — port path, baud rate, peer
/// address, etc. — captured at service-startup time. Per-call
/// parameters belong on the [`crate::Codec`] or on hooks.
#[async_trait]
pub trait TransportFactory: Send + Sync + 'static {
    /// Open the underlying device and return a ready-to-use transport.
    ///
    /// On error, no resources are leaked: the transport core leaves
    /// `count` and `available` as they were, and the error reaches the
    /// caller of [`crate::SharedTransport::acquire`] or
    /// [`crate::SharedTransport::start`], or fails the reconnect attempt.
    async fn open(&self) -> Result<Box<dyn FrameTransport>, TransportError>;
}

/// Default I/O timeout applied when a transport is built without one.
///
/// Every driver's factory sets both timeouts from its own config, so
/// this is the timeout of a transport built with
/// [`SerialFrameTransport::new`] / [`UdpFrameTransport::new`] alone, as
/// in tests.
pub const DEFAULT_IO_TIMEOUT: Duration = Duration::from_secs(5);

/// [`FrameTransport::recv_reply`]'s default: each frame
/// [`FrameTransport::recv_frame`] returns is one unit of reply.
async fn recv_reply_by_units<'b, T>(
    transport: &mut T,
    spec: ReplySpec,
    buf: &'b mut Vec<u8>,
) -> Result<Reply<'b>, TransportError>
where
    T: FrameTransport + ?Sized,
{
    buf.clear();
    let ReplySpec::Expect { shape, silence } = spec else {
        return Ok(Reply::Nothing);
    };
    let units = units_of(shape);
    if units == 0 {
        return Ok(Reply::Read(buf));
    }

    // The first unit straight into `buf`, so one frame whose absence is
    // a failure is exactly a `recv_frame`.
    match silence {
        Silence::Failure => transport.recv_frame(buf).await?,
        Silence::Answer { after, settle } => {
            match timeout(after, transport.recv_frame(buf)).await {
                Ok(Ok(())) => {}
                // The transport's own read timeout, shorter than
                // `after`, is the same silence.
                Ok(Err(TransportError::Timeout(_))) | Err(_) => {
                    return settle_by_units(transport, settle, buf).await;
                }
                Ok(Err(e)) => return Err(e),
            }
        }
    }
    let mut unit = Vec::new();
    for _ in 1..units {
        transport.recv_frame(&mut unit).await?;
        buf.extend_from_slice(&unit);
    }
    if let ReplyShape::Bytes(n) = shape {
        if buf.len() != n {
            return Err(TransportError::Framing(format!(
                "expected a reply of {n} bytes, read {}",
                buf.len()
            )));
        }
    }
    Ok(Reply::Read(buf))
}

/// How many units a reply of `shape` is read in: a frame each for
/// `Frames`, and one for the rest, but none for an empty `Bytes`.
const fn units_of(shape: ReplyShape) -> usize {
    match shape {
        ReplyShape::Frames(n) => n,
        ReplyShape::Bytes(0) => 0,
        ReplyShape::Bytes(_) | ReplyShape::FirstDecides { .. } => 1,
    }
}

/// The settle of [`recv_reply_by_units`]: read units until none has
/// arrived for `settle`, within `settle` plus [`DEFAULT_IO_TIMEOUT`].
async fn settle_by_units<'b, T>(
    transport: &mut T,
    settle: Duration,
    buf: &'b mut Vec<u8>,
) -> Result<Reply<'b>, TransportError>
where
    T: FrameTransport + ?Sized,
{
    buf.clear();
    let mut quiet = Quiet::new(settle, DEFAULT_IO_TIMEOUT);
    let mut unit = Vec::new();
    loop {
        let wait = quiet.next_wait();
        match timeout(wait.duration, transport.recv_frame(&mut unit)).await {
            Err(_) if wait.ends_quiet => break,
            Err(_) => return Err(quiet.unsettled()),
            Ok(Err(TransportError::Timeout(_))) => {
                if quiet.has_settled() {
                    break;
                }
            }
            Ok(Err(e)) => return Err(e),
            Ok(Ok(())) => {
                buf.extend_from_slice(&unit);
                quiet.heard();
            }
        }
    }
    Ok(if buf.is_empty() {
        Reply::Silent
    } else {
        Reply::Late(buf)
    })
}

/// The clock of a settle: the line must stay quiet for `settle`, and
/// must do so within `settle` plus one read timeout of the silence.
struct Quiet {
    settle: Duration,
    bound: Duration,
    started: Instant,
    last_heard: Instant,
}

/// How long a settle's next read waits, and whether its running out
/// means the line has settled or that the bound has passed first.
struct QuietWait {
    duration: Duration,
    ends_quiet: bool,
}

impl Quiet {
    fn new(settle: Duration, read_timeout: Duration) -> Self {
        let now = Instant::now();
        Self {
            settle,
            bound: settle.saturating_add(read_timeout),
            started: now,
            last_heard: now,
        }
    }

    fn next_wait(&self) -> QuietWait {
        let until_quiet = self.settle.saturating_sub(self.last_heard.elapsed());
        let until_bound = self.bound.saturating_sub(self.started.elapsed());
        QuietWait {
            duration: until_quiet.min(until_bound),
            ends_quiet: until_quiet <= until_bound,
        }
    }

    fn has_settled(&self) -> bool {
        self.last_heard.elapsed() >= self.settle
    }

    fn heard(&mut self) {
        self.last_heard = Instant::now();
    }

    fn unsettled(&self) -> TransportError {
        TransportError::Framing(format!(
            "the line did not stay quiet for {:?} within {:?} of a silence",
            self.settle, self.bound
        ))
    }
}

/// Classify an [`io::Error`] surfaced by a wrapped stream / socket into
/// the right [`TransportError`] variant.
///
/// Maps [`io::ErrorKind::TimedOut`] to [`TransportError::Timeout`] so
/// any underlying timeout (e.g. a port-level `VTIME` set on a serial
/// driver, an OS recv timer, a future async runtime's deadline) is
/// classified as a timeout — not collapsed into the generic
/// [`TransportError::Io`] bucket that other I/O errors land in. The
/// reported `Duration` is the transport's own configured timeout
/// (`read_timeout` for reads, `write_timeout` for writes), since the
/// underlying timer's actual duration isn't recoverable from
/// `io::Error`; callers branch on the variant rather than the
/// duration, so this is honest enough.
///
/// All other [`io::Error`] kinds (`BrokenPipe`, `ConnectionReset`, write
/// errors, etc.) become [`TransportError::Io`] verbatim.
fn classify_io_error(e: io::Error, on_timeout: Duration) -> TransportError {
    if e.kind() == io::ErrorKind::TimedOut {
        TransportError::Timeout(on_timeout)
    } else {
        TransportError::Io(e)
    }
}

/// Generic serial-stream frame transport.
///
/// Wraps any `AsyncRead + AsyncWrite + Unpin + Send` (most commonly
/// `tokio_serial::SerialStream`) in a [`BufReader`] for efficient
/// read-until-terminator handling. Constructed via a factory that
/// owns the per-call configuration (port path, baud rate, terminator
/// byte, max frame size).
///
/// Writes go straight to the wrapped stream with no [`BufWriter`]
/// layer and no explicit flush — see the
/// [`send_frame`](Self::send_frame) impl below for why.
///
/// [`BufWriter`]: tokio::io::BufWriter
pub struct SerialFrameTransport<S>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send,
{
    stream: BufReader<S>,
    terminator: u8,
    max_frame_size: usize,
    read_timeout: Duration,
    write_timeout: Duration,
    /// Bytes that never begin a reply, dropped where a reply's first
    /// byte is awaited. Never holds the terminator.
    filler: Vec<u8>,
}

impl<S> SerialFrameTransport<S>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send,
{
    /// Wrap `stream` with `terminator`-based framing and a frame-size
    /// guard. Timeouts default to [`DEFAULT_IO_TIMEOUT`]; override with
    /// [`with_read_timeout`](Self::with_read_timeout) /
    /// [`with_write_timeout`](Self::with_write_timeout).
    pub fn new(stream: S, terminator: u8, max_frame_size: usize) -> Self {
        Self {
            stream: BufReader::new(stream),
            terminator,
            max_frame_size,
            read_timeout: DEFAULT_IO_TIMEOUT,
            write_timeout: DEFAULT_IO_TIMEOUT,
            filler: Vec::new(),
        }
    }

    /// Override the per-`recv_frame` timeout. Default is
    /// [`DEFAULT_IO_TIMEOUT`].
    #[must_use]
    pub const fn with_read_timeout(mut self, d: Duration) -> Self {
        self.read_timeout = d;
        self
    }

    /// Override the per-`send_frame` timeout. Default is
    /// [`DEFAULT_IO_TIMEOUT`].
    #[must_use]
    pub const fn with_write_timeout(mut self, d: Duration) -> Self {
        self.write_timeout = d;
        self
    }

    /// Name bytes that never begin a reply, which
    /// [`recv_reply`](FrameTransport::recv_reply) drops where a reply's
    /// first byte is awaited — before each frame of
    /// [`ReplyShape::Frames`] included — and nowhere inside a reply. The
    /// terminator is never filler, so it is left out of `filler`, and
    /// an empty frame stays a frame.
    ///
    /// Default: none. The GTOCP4 adds a line feed after its replies over
    /// TCP, which a `Bytes(1)` or `FirstDecides` read could not tell from
    /// its byte unless it is dropped before the reply begins
    /// ([§ Reply shapes](../../../docs/crates/rusty-photon-shared-transport.md#reply-shapes)).
    #[must_use]
    pub fn with_reply_filler(mut self, filler: &[u8]) -> Self {
        self.filler = filler
            .iter()
            .copied()
            .filter(|&b| b != self.terminator)
            .collect();
        self
    }

    /// Read into `buf` until the terminator is seen, EOF, or the
    /// in-progress frame would exceed `max_frame_size`.
    ///
    /// The size check fires **during** the read by consuming the
    /// `BufReader`'s buffered chunks incrementally rather than calling
    /// `read_until` (which has no internal bound). A peer that streams
    /// indefinitely without a terminator therefore errors out as soon
    /// as the would-be frame crosses `max_frame_size`, instead of
    /// growing `buf` unboundedly first.
    ///
    /// The frame is appended to `buf` from `start`, which is where the
    /// size guard counts from, so a reply of several frames guards each.
    async fn read_frame_bounded(
        &mut self,
        buf: &mut Vec<u8>,
        start: usize,
    ) -> Result<(), TransportError> {
        loop {
            let chunk = self
                .stream
                .fill_buf()
                .await
                .map_err(|e| classify_io_error(e, self.read_timeout))?;
            let read = buf.len().saturating_sub(start);
            if chunk.is_empty() {
                if read == 0 {
                    return Err(TransportError::Eof);
                }
                return Err(TransportError::Framing(format!(
                    "stream ended without terminator after {read} bytes"
                )));
            }

            let budget = self.max_frame_size.saturating_sub(read);
            let scan_end = chunk.len().min(budget);
            let terminator_pos = chunk
                .iter()
                .take(scan_end)
                .position(|&b| b == self.terminator);

            if let Some(pos) = terminator_pos {
                // `pos` indexes into `chunk`, so `..=pos` is in bounds.
                let Some(frame) = chunk.get(..=pos) else {
                    return Err(TransportError::Framing(
                        "terminator position out of bounds".to_string(),
                    ));
                };
                let n = frame.len();
                buf.extend_from_slice(frame);
                self.stream.consume(n);
                return Ok(());
            }

            if scan_end < chunk.len() {
                // Remaining budget exhausted with no terminator in
                // sight — the frame is already over the limit.
                return Err(TransportError::Framing(format!(
                    "frame exceeded max size {} bytes without terminator",
                    self.max_frame_size
                )));
            }

            let consumed = chunk.len();
            buf.extend_from_slice(chunk);
            self.stream.consume(consumed);
        }
    }

    /// Drop filler at the front of the stream until a byte that is not
    /// filler is buffered, and return that byte without consuming it.
    async fn await_reply_start(&mut self) -> Result<u8, TransportError> {
        loop {
            let chunk = self
                .stream
                .fill_buf()
                .await
                .map_err(|e| classify_io_error(e, self.read_timeout))?;
            if chunk.is_empty() {
                return Err(TransportError::Eof);
            }
            let filler = chunk.iter().take_while(|b| self.filler.contains(b)).count();
            let first = chunk.get(filler).copied();
            if filler > 0 {
                trace!(len = filler, "reply filler dropped");
            }
            self.stream.consume(filler);
            if let Some(first) = first {
                return Ok(first);
            }
        }
    }

    /// Append exactly `n` bytes to `buf`.
    async fn read_exact_bytes(
        &mut self,
        buf: &mut Vec<u8>,
        n: usize,
    ) -> Result<(), TransportError> {
        let mut read = 0_usize;
        while read < n {
            let chunk = self
                .stream
                .fill_buf()
                .await
                .map_err(|e| classify_io_error(e, self.read_timeout))?;
            if chunk.is_empty() {
                if read == 0 {
                    return Err(TransportError::Eof);
                }
                return Err(TransportError::Framing(format!(
                    "stream ended after {read} of a {n}-byte reply"
                )));
            }
            let take = chunk.len().min(n.saturating_sub(read));
            buf.extend(chunk.iter().take(take));
            self.stream.consume(take);
            read = read.saturating_add(take);
        }
        Ok(())
    }

    /// Read one unit of a reply of `shape` into `buf` — a frame of
    /// `Frames`, or the whole of `Bytes` and `FirstDecides` — dropping
    /// filler before it, within one read timeout.
    async fn read_unit(
        &mut self,
        shape: ReplyShape,
        buf: &mut Vec<u8>,
    ) -> Result<(), TransportError> {
        let read_timeout = self.read_timeout;
        let read = async {
            let first = self.await_reply_start().await?;
            match shape {
                ReplyShape::FirstDecides { alone } if alone.contains(&first) => {
                    buf.push(first);
                    self.stream.consume(1);
                    Ok(())
                }
                ReplyShape::Bytes(n) => self.read_exact_bytes(buf, n).await,
                ReplyShape::Frames(_) | ReplyShape::FirstDecides { .. } => {
                    let start = buf.len();
                    self.read_frame_bounded(buf, start).await
                }
            }
        };
        timeout(read_timeout, read)
            .await
            .unwrap_or(Err(TransportError::Timeout(read_timeout)))
    }

    /// Read a reply of `shape`, unit by unit, each within one read
    /// timeout.
    async fn read_shape(
        &mut self,
        shape: ReplyShape,
        buf: &mut Vec<u8>,
    ) -> Result<(), TransportError> {
        for _ in 0..units_of(shape) {
            self.read_unit(shape, buf).await?;
        }
        Ok(())
    }

    /// After a silence, hold the line until no byte, filler included,
    /// has arrived for `settle`, within `settle` plus one read timeout.
    async fn settle<'b>(
        &mut self,
        settle: Duration,
        buf: &'b mut Vec<u8>,
    ) -> Result<Reply<'b>, TransportError> {
        buf.clear();
        let mut quiet = Quiet::new(settle, self.read_timeout);
        loop {
            let wait = quiet.next_wait();
            match timeout(wait.duration, self.stream.fill_buf()).await {
                Err(_) if wait.ends_quiet => break,
                Err(_) => return Err(quiet.unsettled()),
                Ok(Err(e)) => return Err(classify_io_error(e, self.read_timeout)),
                Ok(Ok([])) => return Err(TransportError::Eof),
                Ok(Ok(chunk)) => {
                    let n = chunk.len();
                    if buf.len().saturating_add(n) > self.max_frame_size {
                        return Err(TransportError::Framing(format!(
                            "a late reply exceeded max size {} bytes",
                            self.max_frame_size
                        )));
                    }
                    buf.extend_from_slice(chunk);
                    self.stream.consume(n);
                    quiet.heard();
                }
            }
        }
        let filler = buf.iter().take_while(|b| self.filler.contains(b)).count();
        buf.drain(..filler);
        Ok(if buf.is_empty() {
            Reply::Silent
        } else {
            Reply::Late(buf)
        })
    }
}

#[async_trait]
impl<S> FrameTransport for SerialFrameTransport<S>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send,
{
    async fn send_frame(&mut self, bytes: &[u8]) -> Result<(), TransportError> {
        // Deliberately no `.flush()` after `write_all`: on Unix,
        // `tokio_serial::SerialStream::poll_flush` issues a `tcdrain(2)`
        // ioctl that blocks until the peer's UART hardware confirms
        // transmission — a block that happens synchronously inside a
        // single `poll()` call, so `tokio::time::timeout` below cannot
        // preempt it once entered. A peer that enumerates but never
        // services its endpoints (e.g. a bus-powered USB-CDC device
        // whose firmware is dead) wedges the write forever instead of
        // surfacing the honest `TransportError::Timeout` that wakes
        // the reconnect supervisor. `write_all` alone hands the
        // bytes to the kernel's non-blocking write path; a
        // non-responding peer is instead caught by `recv_frame`'s
        // bounded read timeout.
        match timeout(self.write_timeout, self.stream.get_mut().write_all(bytes)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err(classify_io_error(e, self.write_timeout)),
            Err(_) => Err(TransportError::Timeout(self.write_timeout)),
        }
    }

    async fn recv_frame(&mut self, buf: &mut Vec<u8>) -> Result<(), TransportError> {
        buf.clear();
        match timeout(self.read_timeout, self.read_frame_bounded(buf, 0)).await {
            Ok(result) => result,
            Err(_) => Err(TransportError::Timeout(self.read_timeout)),
        }
    }

    /// Reads each shape byte by byte. The first byte is awaited for
    /// `after` under [`Silence::Answer`], and each unit of the reply — a
    /// frame of `Frames`, the whole of `Bytes` and `FirstDecides` — within
    /// the read timeout, its first byte included under
    /// [`Silence::Failure`]. Filler is dropped where each unit's first
    /// byte is awaited and kept inside a unit. Under
    /// [`ReplySpec::FRAME`] with no filler this reads what
    /// [`Self::recv_frame`] reads, within the same timeout.
    async fn recv_reply<'b>(
        &mut self,
        spec: ReplySpec,
        buf: &'b mut Vec<u8>,
    ) -> Result<Reply<'b>, TransportError> {
        buf.clear();
        let ReplySpec::Expect { shape, silence } = spec else {
            return Ok(Reply::Nothing);
        };
        if units_of(shape) == 0 {
            return Ok(Reply::Read(buf));
        }
        if let Silence::Answer { after, settle } = silence {
            match timeout(after, self.await_reply_start()).await {
                Err(_) => return self.settle(settle, buf).await,
                Ok(Err(e)) => return Err(e),
                Ok(Ok(_)) => {}
            }
        }
        self.read_shape(shape, buf).await?;
        Ok(Reply::Read(buf))
    }

    /// Drops the [`BufReader`]'s buffered bytes — which can hold whole
    /// frames, not only the tail of one, since it fills by the chunk —
    /// then reads the stream dry without waiting: each read is polled
    /// once, and the first `Pending` ends it. A frame whose first byte is
    /// still on the wire is therefore not caught here, and is not meant to
    /// be; the codec's skip budget is what covers it.
    ///
    /// Bounded in bytes as well as in waiting, so a peer that streams
    /// faster than this loop reads cannot keep it here: after
    /// [`DISCARD_CHUNKS`] reads of a frame's worth each, the rest is left
    /// to the skip budget too.
    async fn discard_input(&mut self) -> Result<(), TransportError> {
        let buffered = self.stream.buffer().len();
        self.stream.consume(buffered);

        let mut scratch = vec![0_u8; self.max_frame_size.max(1)];
        for _ in 0..DISCARD_CHUNKS {
            let stream = self.stream.get_mut();
            let drained = std::future::poll_fn(|cx| {
                let mut read_buf = tokio::io::ReadBuf::new(&mut scratch);
                match std::pin::Pin::new(&mut *stream).poll_read(cx, &mut read_buf) {
                    std::task::Poll::Pending => std::task::Poll::Ready(Ok(None)),
                    std::task::Poll::Ready(Ok(())) => {
                        std::task::Poll::Ready(Ok(Some(read_buf.filled().len())))
                    }
                    std::task::Poll::Ready(Err(e)) => std::task::Poll::Ready(Err(e)),
                }
            })
            .await
            .map_err(|e| classify_io_error(e, self.read_timeout))?;
            match drained {
                // Nothing waiting, or the peer has gone: either way there
                // is nothing more to drop. EOF is left for the next
                // `recv_frame` to report.
                None | Some(0) => break,
                Some(n) => trace!(len = n, "discarded buffered input"),
            }
        }
        Ok(())
    }
}

/// How many frame-sized reads [`SerialFrameTransport::discard_input`]
/// makes before it stops draining: a bound on bytes, since the loop
/// already never waits.
const DISCARD_CHUNKS: usize = 16;

/// UDP-datagram frame transport.
///
/// Backed by a `connect()`-ed [`UdpSocket`] so `send`/`recv` are
/// peer-bound. Each [`FrameTransport::send_frame`] is one `send` call;
/// each [`FrameTransport::recv_frame`] is one `recv` call. Datagram
/// boundaries are preserved by construction — this is the whole reason
/// the trait is frame-oriented instead of `AsyncRead`/`AsyncWrite`-based.
pub struct UdpFrameTransport {
    socket: UdpSocket,
    max_frame_size: usize,
    read_timeout: Duration,
    write_timeout: Duration,
}

impl UdpFrameTransport {
    /// Wrap an already-`connect()`-ed [`UdpSocket`].
    ///
    /// The caller is responsible for binding to the correct local
    /// address and calling `socket.connect(peer).await` before handing
    /// the socket over; this constructor is intentionally low-level so
    /// services can apply their own bind-address rules
    /// (e.g. SAG-GTI requires binding inside the mount's subnet).
    pub const fn new(socket: UdpSocket, max_frame_size: usize) -> Self {
        Self {
            socket,
            max_frame_size,
            read_timeout: DEFAULT_IO_TIMEOUT,
            write_timeout: DEFAULT_IO_TIMEOUT,
        }
    }

    /// Override the per-`recv_frame` timeout.
    #[must_use]
    pub const fn with_read_timeout(mut self, d: Duration) -> Self {
        self.read_timeout = d;
        self
    }

    /// Override the per-`send_frame` timeout.
    #[must_use]
    pub const fn with_write_timeout(mut self, d: Duration) -> Self {
        self.write_timeout = d;
        self
    }
}

#[async_trait]
impl FrameTransport for UdpFrameTransport {
    async fn send_frame(&mut self, bytes: &[u8]) -> Result<(), TransportError> {
        if bytes.len() > self.max_frame_size {
            return Err(TransportError::Framing(format!(
                "datagram exceeds max size {} (got {})",
                self.max_frame_size,
                bytes.len()
            )));
        }
        match timeout(self.write_timeout, self.socket.send(bytes)).await {
            Ok(Ok(sent)) if sent == bytes.len() => Ok(()),
            Ok(Ok(short)) => Err(TransportError::Io(io::Error::other(format!(
                "udp send wrote {short} of {} bytes",
                bytes.len()
            )))),
            Ok(Err(e)) => Err(classify_io_error(e, self.write_timeout)),
            Err(_) => Err(TransportError::Timeout(self.write_timeout)),
        }
    }

    async fn recv_frame(&mut self, buf: &mut Vec<u8>) -> Result<(), TransportError> {
        buf.clear();
        buf.resize(self.max_frame_size, 0);
        match timeout(self.read_timeout, self.socket.recv(buf)).await {
            Ok(Ok(n)) => {
                buf.truncate(n);
                Ok(())
            }
            Ok(Err(e)) => {
                buf.clear();
                Err(classify_io_error(e, self.read_timeout))
            }
            Err(_) => {
                buf.clear();
                Err(TransportError::Timeout(self.read_timeout))
            }
        }
    }
}

/// Delays between the attempts [`open_serial_port`] makes before it
/// reports the open as failed. One entry per retry, so the call makes
/// `len() + 1` attempts and adds at most their sum to a genuine
/// failure.
///
/// Sized for the Windows handle-release described on
/// [`open_serial_port`]: the pending read's cancellation completes on
/// the next reactor poll, and each `sleep` here parks the runtime,
/// which is what lets that poll happen. The first delay is therefore
/// the one that normally does the work; the rest are headroom on a
/// loaded box. The whole ladder is short enough that an operator
/// waiting on a genuinely absent port still gets told inside half a
/// second.
const SERIAL_OPEN_RETRY_DELAYS: [Duration; 4] = [
    Duration::from_millis(20),
    Duration::from_millis(50),
    Duration::from_millis(100),
    Duration::from_millis(200),
];

/// Open `port` at `baud_rate` in async mode, retrying briefly while the
/// previous handle on the same port is still going away.
///
/// Every serial [`TransportFactory`] in the workspace opens through
/// this, because re-opening a port this process just closed is a normal
/// event — the reconnect supervisor does it after a USB glitch, and an
/// in-process reload does it when the service rebuilds itself — and on
/// Windows that re-open races the close it follows.
///
/// The race is in how the handle is released. A COM port is exclusive
/// per handle there, and `tokio-serial` drives it through mio's
/// named-pipe type, which owns the handle inside a refcounted cell.
/// Dropping the stream cancels the pending overlapped read but leaves
/// one reference outstanding for the cancellation's completion packet,
/// so `CloseHandle` runs only once the reactor has processed it. A
/// re-open issued in the same breath as the drop therefore finds the
/// port still held and fails with `Access is denied`, microseconds
/// after the code that owned it let go. Unix closes at drop, which is
/// why this only ever bites on Windows.
///
/// Retrying is the honest fix: there is no API that waits for the
/// handle to be gone. [`SERIAL_OPEN_RETRY_DELAYS`] bounds the wait, and
/// a port held by another process — the case that must still be
/// reported — surfaces the OS's error half a second later.
///
/// # Errors
///
/// Returns [`TransportError::Open`] carrying the last attempt's
/// failure, with the underlying `tokio_serial::Error` preserved as its
/// source.
pub async fn open_serial_port(
    port: &str,
    baud_rate: u32,
) -> Result<tokio_serial::SerialStream, TransportError> {
    // No `.timeout(...)` on the builder: `SerialFrameTransport`'s
    // read/write timeouts already enforce the per-call deadline via
    // `tokio::time::timeout`, and a port-level (termios `VTIME`) timer
    // set to the same value would give two answers to "which fired".
    // If some future runtime does need one, `classify_io_error` still
    // maps the resulting `io::ErrorKind::TimedOut` to
    // `TransportError::Timeout`, so adding it would not change how
    // callers read the failure.
    //
    // `io::Error::other(e)` takes the `tokio_serial::Error` itself
    // rather than its `to_string()`, so the cause chain survives into
    // `TransportError::Open`'s `source()`.
    open_with_retries(&SERIAL_OPEN_RETRY_DELAYS, || async {
        tokio_serial::new(port, baud_rate)
            .open_native_async()
            .map_err(|e| TransportError::Open(io::Error::other(e)))
    })
    .await
}

/// Run `open` until it succeeds or `delays` is exhausted, sleeping the
/// matching delay between attempts. Returns the last attempt's error.
///
/// Split out from [`open_serial_port`] so the retry ladder is testable
/// without a real port.
async fn open_with_retries<T, F, Fut>(delays: &[Duration], mut open: F) -> Result<T, TransportError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, TransportError>>,
{
    let mut attempt = 0usize;
    loop {
        let error = match open().await {
            Ok(transport) => return Ok(transport),
            Err(e) => e,
        };
        let Some(delay) = delays.get(attempt) else {
            return Err(error);
        };
        attempt = attempt.saturating_add(1);
        // Deliberately cause-neutral. The ladder exists for a handle
        // that has not finished closing, but it runs on every open
        // error — naming that cause here would put "the previous
        // handle may still be closing" in the log for a port that does
        // not exist or settings the driver rejected.
        debug!(
            attempt,
            error = %error,
            retry_in = ?delay,
            "transport open failed; retrying"
        );
        tokio::time::sleep(*delay).await;
    }
}

/// Open a TCP connection to `host:port` for a device whose command port
/// is a byte stream, bounded as a whole by `connect_timeout`.
///
/// A TCP factory wraps what this returns in [`SerialFrameTransport`],
/// which is generic over any byte stream, adding the reply filler its
/// device sends ([§ Opening a TCP connection](../../../docs/crates/rusty-photon-shared-transport.md#opening-a-tcp-connection)):
///
/// - `host`, a name or an address literal, is resolved through the
///   operating system's resolver on every call, so a reconnect follows a
///   controller whose address has changed. The addresses are tried in
///   the order returned until one connects.
/// - `connect_timeout` bounds the resolution and every connect together.
///   A connect to a host that drops the SYN would otherwise wait out the
///   OS's retries.
/// - `TCP_NODELAY` is set: command frames are a few bytes, and Nagle's
///   algorithm would hold one back behind the device's delayed ACK of
///   the frame before it.
/// - No keepalive, and no retry: a poll's reads find a dead peer, and
///   the reconnect supervisor's interval is the retry.
///
/// # Errors
///
/// Returns [`TransportError::Open`] for a name that does not resolve or
/// resolves to nothing, for the last address's refused or unreachable
/// connect, for a failure to set `TCP_NODELAY`, and, with an
/// [`io::ErrorKind::TimedOut`] naming the bound, for an open that has
/// not completed within `connect_timeout`.
pub async fn open_tcp_stream(
    host: &str,
    port: u16,
    connect_timeout: Duration,
) -> Result<TcpStream, TransportError> {
    within_connect_bound(connect_timeout, connect_in_turn(host, port)).await
}

/// Resolve `host` and connect to each address in turn until one takes.
async fn connect_in_turn(host: &str, port: u16) -> Result<TcpStream, TransportError> {
    let addresses = tokio::net::lookup_host((host, port))
        .await
        .map_err(TransportError::Open)?;
    let mut last_error = None;
    for address in addresses {
        match TcpStream::connect(address).await {
            Ok(stream) => {
                stream.set_nodelay(true).map_err(TransportError::Open)?;
                debug!(%address, "TCP connection opened");
                return Ok(stream);
            }
            Err(e) => {
                debug!(%address, error = %e, "TCP connect failed");
                last_error = Some(e);
            }
        }
    }
    Err(TransportError::Open(last_error.unwrap_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("{host} resolved to no address"),
        )
    })))
}

/// Run `open` within `bound`, failing with [`TransportError::Open`] and
/// an [`io::ErrorKind::TimedOut`] that names it when the bound passes
/// first.
///
/// Split out from [`open_tcp_stream`] so the bound is testable on a
/// paused clock without a host that drops the SYN.
async fn within_connect_bound<T, F>(bound: Duration, open: F) -> Result<T, TransportError>
where
    F: Future<Output = Result<T, TransportError>>,
{
    timeout(bound, open).await.unwrap_or_else(|_| {
        Err(TransportError::Open(io::Error::new(
            io::ErrorKind::TimedOut,
            format!("TCP open did not complete within {bound:?}"),
        )))
    })
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use std::io::Cursor;
    use tokio::io::duplex;

    #[tokio::test]
    async fn serial_frame_transport_round_trips_terminated_frames() {
        let (mut server, client) = duplex(64);
        let mut transport = SerialFrameTransport::new(client, b'\n', 32);

        tokio::spawn(async move {
            tokio::io::AsyncWriteExt::write_all(&mut server, b"hello\n")
                .await
                .unwrap();
        });

        let mut buf = Vec::new();
        transport.recv_frame(&mut buf).await.unwrap();
        assert_eq!(buf, b"hello\n");
    }

    #[tokio::test]
    async fn serial_frame_transport_recv_frame_propagates_eof() {
        // A closed peer produces an immediate read of zero bytes.
        let reader = Cursor::new(Vec::<u8>::new());
        let writer = Vec::<u8>::new();
        let stream = tokio::io::join(reader, writer);
        let mut transport =
            SerialFrameTransport::new(stream, b'\n', 32).with_read_timeout(Duration::from_secs(1));

        let mut buf = Vec::new();
        let err = transport.recv_frame(&mut buf).await.unwrap_err();
        assert!(matches!(err, TransportError::Eof), "got {err:?}");
    }

    #[tokio::test]
    async fn serial_frame_transport_recv_frame_rejects_oversized_frame() {
        // Stream emits 16 bytes with no terminator, max_frame_size is 8.
        // The frame passes the cap before a terminator is seen, which
        // surfaces as Framing.
        let reader = Cursor::new(b"0123456789ABCDEF".to_vec());
        let writer = Vec::<u8>::new();
        let stream = tokio::io::join(reader, writer);
        let mut transport = SerialFrameTransport::new(stream, b'\n', 8);

        let mut buf = Vec::new();
        let err = transport.recv_frame(&mut buf).await.unwrap_err();
        assert!(matches!(err, TransportError::Framing(_)), "got {err:?}");
    }

    #[tokio::test]
    async fn serial_frame_transport_recv_frame_bounds_buf_under_runaway_writer() {
        // A peer that streams indefinitely without a terminator must
        // not be able to push `buf` past `max_frame_size`. Without the
        // incremental bound this would grow `buf` to ~1 KiB before the
        // post-check fired; with the bound, the error surfaces as soon
        // as the would-be frame crosses the cap and `buf` never
        // exceeds `max_frame_size`.
        const CAP: usize = 16;
        let (mut server, client) = duplex(1024);
        let mut transport =
            SerialFrameTransport::new(client, b'\n', CAP).with_read_timeout(Duration::from_secs(1));

        tokio::spawn(async move {
            let _ = tokio::io::AsyncWriteExt::write_all(&mut server, &[b'A'; 1024]).await;
        });

        let mut buf = Vec::new();
        let err = transport.recv_frame(&mut buf).await.unwrap_err();
        assert!(matches!(err, TransportError::Framing(_)), "got {err:?}");
        assert!(
            buf.len() <= CAP,
            "buf grew to {} bytes, exceeds max_frame_size {}",
            buf.len(),
            CAP
        );
    }

    // ============================================================================
    // discard_input: what arrived before the call is gone, what arrives
    // after it is the next frame.
    // ============================================================================

    #[tokio::test]
    async fn serial_frame_transport_discard_input_drops_frames_the_reader_has_not_touched() {
        // The common case on the Gemini hub: a streamed frame sits in the
        // OS buffer when a request is about to go out.
        let (mut server, client) = duplex(256);
        let mut transport = SerialFrameTransport::new(client, b'#', 64);
        tokio::io::AsyncWriteExt::write_all(&mut server, b"*Gstale#*Gstale too#tail")
            .await
            .unwrap();

        transport.discard_input().await.unwrap();

        tokio::io::AsyncWriteExt::write_all(&mut server, b"*Hreply#")
            .await
            .unwrap();
        let mut buf = Vec::new();
        transport.recv_frame(&mut buf).await.unwrap();
        assert_eq!(buf, b"*Hreply#");
    }

    #[tokio::test]
    async fn serial_frame_transport_discard_input_drops_a_frame_already_buffered_by_the_reader() {
        // `BufReader` reads by the chunk, so a whole second frame can be
        // sitting in its buffer after the first was returned. Dropping only
        // the OS side would leave it there to answer the next request.
        let (mut server, client) = duplex(256);
        let mut transport = SerialFrameTransport::new(client, b'#', 64);
        tokio::io::AsyncWriteExt::write_all(&mut server, b"*Gone#*Gtwo#")
            .await
            .unwrap();
        let mut buf = Vec::new();
        transport.recv_frame(&mut buf).await.unwrap();
        assert_eq!(buf, b"*Gone#");
        assert!(
            !transport.stream.buffer().is_empty(),
            "the second frame must be in the reader's buffer for this test to mean anything"
        );

        transport.discard_input().await.unwrap();

        tokio::io::AsyncWriteExt::write_all(&mut server, b"*Gthree#")
            .await
            .unwrap();
        transport.recv_frame(&mut buf).await.unwrap();
        assert_eq!(buf, b"*Gthree#");
    }

    #[tokio::test(start_paused = true)]
    async fn serial_frame_transport_discard_input_does_not_wait_on_a_quiet_line() {
        // The discard runs before every poll and every write; it must cost
        // nothing when there is nothing to drop, and must never wait for a
        // byte that is not coming.
        let (_server, client) = duplex(64);
        let mut transport =
            SerialFrameTransport::new(client, b'#', 32).with_read_timeout(Duration::from_secs(5));
        let started = tokio::time::Instant::now();

        transport.discard_input().await.unwrap();

        assert_eq!(started.elapsed(), Duration::ZERO);
    }

    #[tokio::test]
    async fn serial_frame_transport_discard_input_leaves_eof_for_the_next_read() {
        // A closed peer is reported by the read that needs a frame, not by
        // the discard, which has nothing to drop.
        let reader = Cursor::new(Vec::<u8>::new());
        let writer = Vec::<u8>::new();
        let stream = tokio::io::join(reader, writer);
        let mut transport = SerialFrameTransport::new(stream, b'#', 32);

        transport.discard_input().await.unwrap();

        let mut buf = Vec::new();
        let err = transport.recv_frame(&mut buf).await.unwrap_err();
        assert!(matches!(err, TransportError::Eof), "got {err:?}");
    }

    #[tokio::test]
    async fn serial_frame_transport_discard_input_is_bounded_under_a_firehose() {
        // A peer writing faster than the drain reads must not keep the
        // discard — and the command lock it runs under — busy; past the
        // bound the rest is the skip budget's.
        const CAP: usize = 8;
        let (mut server, client) = duplex(64 * 1024);
        let mut transport = SerialFrameTransport::new(client, b'#', CAP);
        tokio::io::AsyncWriteExt::write_all(&mut server, &[b'A'; 4096])
            .await
            .unwrap();

        transport.discard_input().await.unwrap();

        // At most DISCARD_CHUNKS reads of CAP bytes were dropped; the rest
        // is still there, so the next read runs into the frame-size guard
        // rather than finding the line empty.
        let mut buf = Vec::new();
        let err = transport.recv_frame(&mut buf).await.unwrap_err();
        assert!(matches!(err, TransportError::Framing(_)), "got {err:?}");
    }

    #[tokio::test]
    async fn serial_frame_transport_send_frame_writes_bytes_verbatim() {
        // Caller-supplied terminator stays in the frame; the transport
        // does not strip or add anything.
        let (mut server, client) = duplex(64);
        let mut transport = SerialFrameTransport::new(client, b'\n', 32);

        transport.send_frame(b"ping\n").await.unwrap();

        let mut out = [0u8; 5];
        tokio::io::AsyncReadExt::read_exact(&mut server, &mut out)
            .await
            .unwrap();
        assert_eq!(&out, b"ping\n");
    }

    // ============================================================================
    // send_frame never flushes the wrapped stream (the comment in
    // `send_frame` above, and docs/crates/rusty-photon-shared-transport.md
    // § Writing without a flush).
    // ============================================================================

    /// Test-only AsyncRead/AsyncWrite whose `poll_flush` panics — standing
    /// in for a stream where flushing would hang or block indefinitely
    /// (e.g. a `tcdrain`-class ioctl against a dead peer). `poll_write`
    /// always succeeds.
    #[derive(Default)]
    struct FlushPanicsStream;

    impl tokio::io::AsyncRead for FlushPanicsStream {
        fn poll_read(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            _buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    impl tokio::io::AsyncWrite for FlushPanicsStream {
        fn poll_write(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            buf: &[u8],
        ) -> std::task::Poll<io::Result<usize>> {
            std::task::Poll::Ready(Ok(buf.len()))
        }

        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<io::Result<()>> {
            panic!("send_frame must not flush the wrapped stream");
        }

        fn poll_shutdown(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn serial_frame_transport_send_frame_never_flushes_the_underlying_stream() {
        let mut transport = SerialFrameTransport::new(FlushPanicsStream, b'\n', 32);
        transport.send_frame(b"ping\n").await.unwrap();
    }

    #[tokio::test]
    async fn udp_frame_transport_round_trips_against_local_echo() {
        // Bind two sockets that send to each other. The "server"
        // echoes; the "client" runs through UdpFrameTransport.
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let server_addr = server.local_addr().unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let client_addr = client.local_addr().unwrap();
        client.connect(server_addr).await.unwrap();

        tokio::spawn(async move {
            let mut buf = [0u8; 64];
            let (n, peer) = server.recv_from(&mut buf).await.unwrap();
            assert_eq!(peer, client_addr);
            server.send_to(&buf[..n], peer).await.unwrap();
        });

        let mut transport = UdpFrameTransport::new(client, 64);
        transport.send_frame(b"hello").await.unwrap();
        let mut reply = Vec::new();
        transport.recv_frame(&mut reply).await.unwrap();
        assert_eq!(reply, b"hello");
    }

    #[tokio::test]
    async fn udp_frame_transport_rejects_oversized_send() {
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        client.connect(server.local_addr().unwrap()).await.unwrap();

        let mut transport = UdpFrameTransport::new(client, 8);
        let err = transport
            .send_frame(b"way-too-long-payload")
            .await
            .unwrap_err();
        assert!(matches!(err, TransportError::Framing(_)), "got {err:?}");
    }

    #[tokio::test]
    async fn udp_frame_transport_recv_times_out_when_silent() {
        let _server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let server_addr = _server.local_addr().unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        client.connect(server_addr).await.unwrap();

        let mut transport =
            UdpFrameTransport::new(client, 64).with_read_timeout(Duration::from_millis(50));
        let mut buf = Vec::new();
        let err = transport.recv_frame(&mut buf).await.unwrap_err();
        assert!(matches!(err, TransportError::Timeout(_)), "got {err:?}");
    }

    // ============================================================================
    // classify_io_error: TimedOut from a wrapped stream surfaces as Timeout,
    // not Io. This is the structural guarantee that lets services build
    // factories without worrying about which timeout layer fires first
    // (port-level VTIME, async runtime deadline, OS recv timer, …) — every
    // io::Error with kind TimedOut from the wrapped stream gets reclassified
    // here, so a caller never has to branch on which layer fired.
    // ============================================================================

    /// Test-only AsyncRead/AsyncWrite that returns
    /// `io::ErrorKind::TimedOut` on the next read or write, simulating
    /// what a port-level (termios `VTIME`) timeout looks like through
    /// tokio-serial's `AsyncRead` impl.
    struct TimedOutStream {
        fail_next_read: bool,
        fail_next_write: bool,
    }

    impl tokio::io::AsyncRead for TimedOutStream {
        fn poll_read(
            mut self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            _buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<io::Result<()>> {
            if self.fail_next_read {
                self.fail_next_read = false;
                std::task::Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "simulated port-level read timeout",
                )))
            } else {
                std::task::Poll::Ready(Ok(()))
            }
        }
    }

    impl tokio::io::AsyncWrite for TimedOutStream {
        fn poll_write(
            mut self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            buf: &[u8],
        ) -> std::task::Poll<io::Result<usize>> {
            if self.fail_next_write {
                self.fail_next_write = false;
                std::task::Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "simulated port-level write timeout",
                )))
            } else {
                std::task::Poll::Ready(Ok(buf.len()))
            }
        }

        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }

        fn poll_shutdown(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn classify_io_error_maps_timed_out_to_timeout_variant() {
        let e = io::Error::new(io::ErrorKind::TimedOut, "x");
        let t = classify_io_error(e, Duration::from_secs(2));
        assert!(matches!(t, TransportError::Timeout(d) if d == Duration::from_secs(2)));
    }

    #[tokio::test]
    async fn classify_io_error_passes_through_non_timeout_kinds() {
        let e = io::Error::new(io::ErrorKind::BrokenPipe, "broken");
        let t = classify_io_error(e, Duration::from_secs(2));
        match t {
            TransportError::Io(inner) => assert_eq!(inner.kind(), io::ErrorKind::BrokenPipe),
            other => panic!("expected Io, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn serial_frame_transport_read_timed_out_io_surfaces_as_timeout() {
        // Wrap a stream whose underlying read returns ErrorKind::TimedOut.
        // Without the classification, this would surface as
        // TransportError::Io(TimedOut), and a port-level timer would not
        // read as a timeout.
        let stream = TimedOutStream {
            fail_next_read: true,
            fail_next_write: false,
        };
        let mut transport =
            SerialFrameTransport::new(stream, b'\n', 32).with_read_timeout(Duration::from_secs(3));
        let mut buf = Vec::new();
        let err = transport.recv_frame(&mut buf).await.unwrap_err();
        match err {
            TransportError::Timeout(d) => assert_eq!(d, Duration::from_secs(3)),
            other => panic!("expected Timeout, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn serial_frame_transport_write_timed_out_io_surfaces_as_timeout() {
        let stream = TimedOutStream {
            fail_next_read: false,
            fail_next_write: true,
        };
        let mut transport =
            SerialFrameTransport::new(stream, b'\n', 32).with_write_timeout(Duration::from_secs(4));
        let err = transport.send_frame(b"ping\n").await.unwrap_err();
        match err {
            TransportError::Timeout(d) => assert_eq!(d, Duration::from_secs(4)),
            other => panic!("expected Timeout, got {other:?}"),
        }
    }

    // -----------------------------------------------------------------
    // open_serial_port's retry ladder
    // -----------------------------------------------------------------

    /// Counts attempts and fails until `fail_until` of them have run.
    ///
    /// Each failure names its own attempt, so a test can tell which
    /// one's error came back — an opener that returned one error for
    /// every attempt could not distinguish "returns the last failure"
    /// from "returns the first".
    fn flaky_opener(
        attempts: &std::cell::Cell<usize>,
        fail_until: usize,
    ) -> impl Fn() -> std::future::Ready<Result<usize, TransportError>> + '_ {
        move || {
            let n = attempts.get().saturating_add(1);
            attempts.set(n);
            std::future::ready(if n > fail_until {
                Ok(n)
            } else {
                Err(TransportError::Open(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("Access is denied. (attempt {n})"),
                )))
            })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn open_with_retries_takes_the_first_success_and_waits_for_nothing() {
        let attempts = std::cell::Cell::new(0);
        let started = tokio::time::Instant::now();

        let opened = open_with_retries(&SERIAL_OPEN_RETRY_DELAYS, flaky_opener(&attempts, 0))
            .await
            .unwrap();

        assert_eq!(opened, 1);
        assert_eq!(attempts.get(), 1, "a working port must be opened once");
        assert_eq!(
            started.elapsed(),
            Duration::ZERO,
            "the common case must not pay for the ladder"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn open_with_retries_recovers_when_the_handle_is_released_late() {
        // The Windows case this exists for: the previous handle is
        // still closing on the first attempts and gone by a later one.
        let attempts = std::cell::Cell::new(0);
        let started = tokio::time::Instant::now();

        let opened = open_with_retries(&SERIAL_OPEN_RETRY_DELAYS, flaky_opener(&attempts, 2))
            .await
            .unwrap();

        assert_eq!(opened, 3);
        assert_eq!(attempts.get(), 3);
        // The waiting is the mechanism, not an accident of it: each
        // sleep is what parks the runtime long enough for the reactor
        // to run the handle's release. A ladder of zero-length delays
        // would attempt three times and recover nothing.
        let waited: Duration = SERIAL_OPEN_RETRY_DELAYS.iter().take(2).sum();
        assert_eq!(
            started.elapsed(),
            waited,
            "the two failed attempts must each have waited their delay"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn open_with_retries_reports_the_last_failure_once_the_ladder_runs_out() {
        // A port held by another process must still be reported, with
        // the error the OS gave, not swallowed by the retry.
        let attempts = std::cell::Cell::new(0);

        let err = open_with_retries(
            &SERIAL_OPEN_RETRY_DELAYS,
            flaky_opener(&attempts, usize::MAX),
        )
        .await
        .unwrap_err();

        let total_attempts = SERIAL_OPEN_RETRY_DELAYS.len() + 1;
        assert_eq!(
            attempts.get(),
            total_attempts,
            "one attempt per delay, plus the first"
        );
        // The *last* attempt's error, not the first one's: the caller
        // is told what the OS said when the retries finally gave up.
        assert!(
            err.to_string()
                .contains(&format!("Access is denied. (attempt {total_attempts})")),
            "expected the final attempt's error, got: {err}"
        );
    }

    #[test]
    fn the_serial_open_retry_ladder_stays_under_half_a_second() {
        // The ladder is also the delay an operator waits to be told a
        // port is missing or taken. Keep it short enough that the
        // answer still feels immediate.
        let total: Duration = SERIAL_OPEN_RETRY_DELAYS.iter().sum();
        assert!(
            total < Duration::from_millis(500),
            "retry ladder grew to {total:?}"
        );
    }

    #[tokio::test]
    #[cfg_attr(miri, ignore)] // tokio-serial uses syscalls Miri doesn't model
    async fn open_serial_port_reports_a_missing_port_with_its_cause_intact() {
        let err = open_serial_port("/dev/nonexistent_shared_transport_99999", 9600)
            .await
            .unwrap_err();

        match err {
            TransportError::Open(io_err) => {
                // Downcast rather than ask whether *some* payload is
                // there: `io::Error::other(e.to_string())` also carries
                // one, so a check for its presence passes for the
                // stringified shape this exists to catch. Naming the
                // type is the only assertion that fails on that
                // regression.
                let cause = io_err
                    .get_ref()
                    .and_then(|source| source.downcast_ref::<tokio_serial::Error>());
                assert!(
                    cause.is_some(),
                    "the tokio_serial::Error itself must survive, not its text: {io_err:?}"
                );
            }
            other => panic!("expected TransportError::Open, got {other:?}"),
        }
    }

    /// The assertion above is only worth making if it can fail. The
    /// regression it guards is `io::Error::other(e.to_string())`, which
    /// cannot be produced by calling the opener, so the two shapes are
    /// built side by side here: both carry a payload, and only the
    /// typed one answers to the downcast.
    #[test]
    fn a_stringified_cause_is_not_mistaken_for_the_error_itself() {
        let refused = tokio_serial::new("/dev/nonexistent_shared_transport_99999", 9600)
            .open_native_async()
            .expect_err("this port does not exist");
        let text = refused.to_string();

        let stringified = io::Error::other(text);
        assert!(
            stringified.get_ref().is_some(),
            "the weak check passes for the shape it was meant to catch"
        );
        assert!(
            stringified
                .get_ref()
                .and_then(|source| source.downcast_ref::<tokio_serial::Error>())
                .is_none(),
            "and the downcast does not"
        );

        let typed = io::Error::other(refused);
        assert!(
            typed
                .get_ref()
                .and_then(|source| source.downcast_ref::<tokio_serial::Error>())
                .is_some(),
            "while the shape the opener produces still answers to it"
        );
    }

    // ============================================================================
    // recv_reply on a byte stream: each shape, the filler, silence and the
    // settle. Over `duplex`, which needs no reactor, so the silence tests run
    // on paused time.
    // ============================================================================

    /// The `after` of the silence-bounded spec in these tests.
    const AFTER: Duration = Duration::from_millis(400);
    /// The `settle` of the silence-bounded spec in these tests.
    const SETTLE: Duration = Duration::from_millis(250);
    /// The read timeout of the transports in these tests.
    const READ: Duration = Duration::from_secs(2);

    /// A reply of `shape` whose absence is a failure.
    const fn expect(shape: ReplyShape) -> ReplySpec {
        ReplySpec::Expect {
            shape,
            silence: Silence::Failure,
        }
    }

    /// `:MS#`'s reply: `0` alone, `1` and a reason to `#`, or a silence
    /// that answers.
    const fn slew() -> ReplySpec {
        ReplySpec::Expect {
            shape: ReplyShape::FirstDecides { alone: b"0" },
            silence: Silence::Answer {
                after: AFTER,
                settle: SETTLE,
            },
        }
    }

    /// A `#`-terminated stream transport, as a GTO controller's is.
    fn gto(client: tokio::io::DuplexStream) -> SerialFrameTransport<tokio::io::DuplexStream> {
        SerialFrameTransport::new(client, b'#', 64).with_read_timeout(READ)
    }

    async fn write(server: &mut tokio::io::DuplexStream, bytes: &[u8]) {
        tokio::io::AsyncWriteExt::write_all(server, bytes)
            .await
            .unwrap();
    }

    /// Write `bytes` once `delay` has passed, and keep the stream open.
    fn write_after(
        mut server: tokio::io::DuplexStream,
        delay: Duration,
        bytes: &'static [u8],
    ) -> tokio::task::JoinHandle<tokio::io::DuplexStream> {
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            write(&mut server, bytes).await;
            server
        })
    }

    #[tokio::test]
    async fn frames_n_reads_n_frames_back_to_back() {
        let (mut server, client) = duplex(64);
        let mut transport = gto(client);
        write(&mut server, b"1#Updating Planetary Data#").await;

        let mut buf = Vec::new();
        let reply = transport
            .recv_reply(expect(ReplyShape::Frames(2)), &mut buf)
            .await
            .unwrap();

        assert_eq!(reply, Reply::Read(b"1#Updating Planetary Data#"));
    }

    #[tokio::test]
    async fn frames_n_guards_the_size_of_each_frame_alone() {
        let (mut server, client) = duplex(64);
        let mut transport = SerialFrameTransport::new(client, b'#', 4);
        write(&mut server, b"abc#def#").await;

        let mut buf = Vec::new();
        let reply = transport
            .recv_reply(expect(ReplyShape::Frames(2)), &mut buf)
            .await
            .unwrap();

        assert_eq!(reply, Reply::Read(b"abc#def#"));
    }

    #[tokio::test]
    async fn bytes_n_reads_exactly_n_bytes_and_leaves_the_rest() {
        let (mut server, client) = duplex(64);
        let mut transport = gto(client);
        write(&mut server, b"1next#").await;

        let mut buf = Vec::new();
        let reply = transport
            .recv_reply(expect(ReplyShape::Bytes(1)), &mut buf)
            .await
            .unwrap();
        assert_eq!(reply, Reply::Read(b"1"));

        transport.recv_frame(&mut buf).await.unwrap();
        assert_eq!(buf, b"next#");
    }

    #[tokio::test]
    async fn bytes_n_cut_short_by_a_closed_peer_is_framing() {
        let (mut server, client) = duplex(64);
        let mut transport = gto(client);
        write(&mut server, b"12").await;
        drop(server);

        let mut buf = Vec::new();
        let err = transport
            .recv_reply(expect(ReplyShape::Bytes(3)), &mut buf)
            .await
            .unwrap_err();

        assert!(matches!(err, TransportError::Framing(_)), "got {err:?}");
    }

    #[tokio::test]
    async fn first_decides_takes_a_byte_listed_alone_as_the_whole_reply() {
        let (mut server, client) = duplex(64);
        let mut transport = gto(client);
        write(&mut server, b"0next#").await;

        let mut buf = Vec::new();
        let reply = transport.recv_reply(slew(), &mut buf).await.unwrap();
        assert_eq!(reply, Reply::Read(b"0"));

        transport.recv_frame(&mut buf).await.unwrap();
        assert_eq!(buf, b"next#", "nothing past the lone byte was read");
    }

    #[tokio::test]
    async fn first_decides_reads_any_other_first_byte_to_the_terminator() {
        let (mut server, client) = duplex(64);
        let mut transport = gto(client);
        write(&mut server, b"1Object Below Horizon#").await;

        let mut buf = Vec::new();
        let reply = transport.recv_reply(slew(), &mut buf).await.unwrap();

        assert_eq!(reply, Reply::Read(b"1Object Below Horizon#"));
    }

    #[tokio::test]
    async fn nothing_reads_nothing() {
        let (mut server, client) = duplex(64);
        let mut transport = gto(client);
        write(&mut server, b"left#").await;

        let mut buf = Vec::new();
        let reply = transport
            .recv_reply(ReplySpec::Nothing, &mut buf)
            .await
            .unwrap();
        assert_eq!(reply, Reply::Nothing);

        transport.recv_frame(&mut buf).await.unwrap();
        assert_eq!(buf, b"left#", "what was on the line is still there");
    }

    #[tokio::test]
    async fn with_no_filler_a_frame_reads_as_recv_frame_reads_it() {
        // Every adopter's exchange: a line feed is part of the frame.
        let (mut server, client) = duplex(64);
        let mut transport = gto(client);
        write(&mut server, b"\nA#").await;

        let mut buf = Vec::new();
        let reply = transport
            .recv_reply(ReplySpec::FRAME, &mut buf)
            .await
            .unwrap();

        assert_eq!(reply, Reply::Read(b"\nA#"));
    }

    #[tokio::test(start_paused = true)]
    async fn with_no_filler_a_frame_times_out_as_recv_frame_does() {
        let (_server, client) = duplex(64);
        let mut transport = gto(client);
        let started = tokio::time::Instant::now();

        let mut buf = Vec::new();
        let err = transport
            .recv_reply(ReplySpec::FRAME, &mut buf)
            .await
            .unwrap_err();

        assert!(
            matches!(err, TransportError::Timeout(d) if d == READ),
            "got {err:?}"
        );
        assert_eq!(started.elapsed(), READ);
    }

    #[tokio::test]
    async fn the_filler_is_dropped_where_a_reply_begins() {
        let (mut server, client) = duplex(64);
        let mut transport = gto(client).with_reply_filler(b"\n");
        write(&mut server, b"\n\n1").await;

        let mut buf = Vec::new();
        let reply = transport
            .recv_reply(expect(ReplyShape::Bytes(1)), &mut buf)
            .await
            .unwrap();

        assert_eq!(reply, Reply::Read(b"1"));
    }

    #[tokio::test]
    async fn the_filler_is_dropped_before_each_frame_of_frames_n() {
        let (mut server, client) = duplex(64);
        let mut transport = gto(client).with_reply_filler(b"\n");
        write(&mut server, b"\n1#\nUpdating Planetary Data#").await;

        let mut buf = Vec::new();
        let reply = transport
            .recv_reply(expect(ReplyShape::Frames(2)), &mut buf)
            .await
            .unwrap();

        assert_eq!(reply, Reply::Read(b"1#Updating Planetary Data#"));
    }

    #[tokio::test]
    async fn the_filler_is_kept_inside_a_reply() {
        let (mut server, client) = duplex(64);
        let mut transport = gto(client).with_reply_filler(b"\n");
        write(&mut server, b"\nA\nB#").await;

        let mut buf = Vec::new();
        let reply = transport
            .recv_reply(ReplySpec::FRAME, &mut buf)
            .await
            .unwrap();

        assert_eq!(reply, Reply::Read(b"A\nB#"));
    }

    #[tokio::test]
    async fn the_terminator_is_never_filler_so_an_empty_frame_stays_a_frame() {
        let (mut server, client) = duplex(64);
        let mut transport = gto(client).with_reply_filler(b"#\n");
        write(&mut server, b"\n#").await;

        let mut buf = Vec::new();
        let reply = transport
            .recv_reply(ReplySpec::FRAME, &mut buf)
            .await
            .unwrap();

        assert_eq!(reply, Reply::Read(b"#"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_reply_within_the_silence_bound_is_read() {
        let (server, client) = duplex(64);
        let mut transport = gto(client);
        let _server = write_after(
            server,
            AFTER.checked_sub(Duration::from_millis(1)).unwrap(),
            b"0",
        );

        let mut buf = Vec::new();
        let reply = transport.recv_reply(slew(), &mut buf).await.unwrap();

        assert_eq!(reply, Reply::Read(b"0"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_silence_answers_once_the_line_has_stayed_quiet_for_the_settle() {
        let (_server, client) = duplex(64);
        let mut transport = gto(client);
        let started = tokio::time::Instant::now();

        let mut buf = Vec::new();
        let reply = transport.recv_reply(slew(), &mut buf).await.unwrap();

        assert_eq!(reply, Reply::Silent);
        assert_eq!(started.elapsed(), AFTER.checked_add(SETTLE).unwrap());
    }

    #[tokio::test(start_paused = true)]
    async fn a_reply_after_the_bound_is_late_and_the_settle_runs_on_after_it() {
        let (server, client) = duplex(64);
        let mut transport = gto(client);
        let lands = AFTER.checked_add(Duration::from_millis(100)).unwrap();
        let _server = write_after(server, lands, b"0");
        let started = tokio::time::Instant::now();

        let mut buf = Vec::new();
        let reply = transport.recv_reply(slew(), &mut buf).await.unwrap();

        assert_eq!(reply, Reply::Late(b"0"));
        assert_eq!(
            started.elapsed(),
            lands.checked_add(SETTLE).unwrap(),
            "the line is quiet for a whole settle after the late reply"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_late_reply_has_the_filler_dropped_from_its_start_only() {
        let (server, client) = duplex(64);
        let mut transport = gto(client).with_reply_filler(b"\n");
        let lands = AFTER.checked_add(Duration::from_millis(100)).unwrap();
        let _server = write_after(server, lands, b"\n0\n");

        let mut buf = Vec::new();
        let reply = transport.recv_reply(slew(), &mut buf).await.unwrap();

        assert_eq!(reply, Reply::Late(b"0\n"));
    }

    #[tokio::test(start_paused = true)]
    async fn filler_alone_during_the_settle_holds_the_line_and_answers_silent() {
        let (server, client) = duplex(64);
        let mut transport = gto(client).with_reply_filler(b"\n");
        let lands = AFTER.checked_add(Duration::from_millis(100)).unwrap();
        let _server = write_after(server, lands, b"\n");
        let started = tokio::time::Instant::now();

        let mut buf = Vec::new();
        let reply = transport.recv_reply(slew(), &mut buf).await.unwrap();

        assert_eq!(reply, Reply::Silent);
        assert_eq!(
            started.elapsed(),
            lands.checked_add(SETTLE).unwrap(),
            "filler is a byte on the line, so the settle waits it out"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_line_that_will_not_settle_fails_with_framing_within_its_bound() {
        let (mut server, client) = duplex(64 * 1024);
        let mut transport = gto(client);
        tokio::spawn(async move {
            tokio::time::sleep(AFTER).await;
            loop {
                tokio::time::sleep(SETTLE.checked_div(2).unwrap()).await;
                if tokio::io::AsyncWriteExt::write_all(&mut server, b"x")
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });
        let started = tokio::time::Instant::now();

        let mut buf = Vec::new();
        let err = transport.recv_reply(slew(), &mut buf).await.unwrap_err();

        assert!(matches!(err, TransportError::Framing(_)), "got {err:?}");
        assert_eq!(
            started.elapsed(),
            AFTER
                .checked_add(SETTLE)
                .unwrap()
                .checked_add(READ)
                .unwrap(),
            "the settle gives up at its bound, settle plus one read timeout"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_closed_peer_within_the_silence_bound_is_eof_not_silence() {
        let (server, client) = duplex(64);
        let mut transport = gto(client);
        drop(server);

        let mut buf = Vec::new();
        let err = transport.recv_reply(slew(), &mut buf).await.unwrap_err();

        assert!(matches!(err, TransportError::Eof), "got {err:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_closed_peer_during_the_settle_is_eof_not_silence() {
        let (server, client) = duplex(64);
        let mut transport = gto(client);
        tokio::spawn(async move {
            tokio::time::sleep(AFTER.checked_add(Duration::from_millis(100)).unwrap()).await;
            drop(server);
        });

        let mut buf = Vec::new();
        let err = transport.recv_reply(slew(), &mut buf).await.unwrap_err();

        assert!(matches!(err, TransportError::Eof), "got {err:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_reply_whose_silence_is_a_failure_times_out_at_the_read_timeout() {
        let (_server, client) = duplex(64);
        let mut transport = gto(client);
        let started = tokio::time::Instant::now();

        let mut buf = Vec::new();
        let err = transport
            .recv_reply(expect(ReplyShape::Bytes(1)), &mut buf)
            .await
            .unwrap_err();

        assert!(
            matches!(err, TransportError::Timeout(d) if d == READ),
            "got {err:?}"
        );
        assert_eq!(started.elapsed(), READ);
    }

    // ============================================================================
    // recv_reply's default, over a transport whose every recv_frame is one unit
    // ============================================================================

    /// Hands out each scripted unit once its arrival time, counted from the
    /// transport's creation, has come, the way datagrams arrive whether or not
    /// a read is waiting; a read with nothing arrived times out at `READ`.
    struct Units {
        created: tokio::time::Instant,
        arrivals: std::collections::VecDeque<(Duration, Vec<u8>)>,
        reads: usize,
    }

    impl Units {
        fn new(arrivals: &[(Duration, &[u8])]) -> Self {
            Self {
                created: tokio::time::Instant::now(),
                arrivals: arrivals
                    .iter()
                    .map(|(at, unit)| (*at, unit.to_vec()))
                    .collect(),
                reads: 0,
            }
        }
    }

    #[async_trait]
    impl FrameTransport for Units {
        async fn send_frame(&mut self, _bytes: &[u8]) -> Result<(), TransportError> {
            Ok(())
        }

        async fn recv_frame(&mut self, buf: &mut Vec<u8>) -> Result<(), TransportError> {
            self.reads = self.reads.saturating_add(1);
            let next = async {
                match self.arrivals.front() {
                    Some((at, _)) => {
                        tokio::time::sleep_until(self.created.checked_add(*at).unwrap()).await;
                    }
                    None => std::future::pending::<()>().await,
                }
                self.arrivals.pop_front()
            };
            match timeout(READ, next).await {
                Ok(Some((_, unit))) => {
                    buf.clear();
                    buf.extend_from_slice(&unit);
                    Ok(())
                }
                Ok(None) | Err(_) => Err(TransportError::Timeout(READ)),
            }
        }
    }

    #[tokio::test]
    async fn the_default_reads_frames_n_as_n_units() {
        let mut transport = Units::new(&[(Duration::ZERO, b"1#"), (Duration::ZERO, b"data#")]);

        let mut buf = Vec::new();
        let reply = transport
            .recv_reply(expect(ReplyShape::Frames(2)), &mut buf)
            .await
            .unwrap();

        assert_eq!(reply, Reply::Read(b"1#data#"));
    }

    #[tokio::test]
    async fn the_default_reads_one_frame_as_a_plain_recv_frame() {
        let mut transport = Units::new(&[(Duration::ZERO, b"A"), (Duration::ZERO, b"B")]);

        let mut buf = Vec::new();
        let reply = transport
            .recv_reply(ReplySpec::FRAME, &mut buf)
            .await
            .unwrap();

        assert_eq!(reply, Reply::Read(b"A"));
        assert_eq!(transport.reads, 1, "one unit read, the next left");
    }

    #[tokio::test]
    async fn the_default_takes_bytes_n_as_one_unit_of_exactly_n_bytes() {
        let mut exact = Units::new(&[(Duration::ZERO, b"1")]);
        let mut buf = Vec::new();
        let reply = exact
            .recv_reply(expect(ReplyShape::Bytes(1)), &mut buf)
            .await
            .unwrap();
        assert_eq!(reply, Reply::Read(b"1"));

        let mut long = Units::new(&[(Duration::ZERO, b"12")]);
        let err = long
            .recv_reply(expect(ReplyShape::Bytes(1)), &mut buf)
            .await
            .unwrap_err();
        assert!(matches!(err, TransportError::Framing(_)), "got {err:?}");
    }

    #[tokio::test]
    async fn the_default_reads_nothing_for_a_command_with_no_reply() {
        let mut transport = Units::new(&[(Duration::ZERO, b"A")]);

        let mut buf = Vec::new();
        let reply = transport
            .recv_reply(ReplySpec::Nothing, &mut buf)
            .await
            .unwrap();

        assert_eq!(reply, Reply::Nothing);
        assert_eq!(transport.reads, 0);
    }

    #[tokio::test(start_paused = true)]
    async fn the_default_answers_silent_after_the_bound_and_a_quiet_settle() {
        let mut transport = Units::new(&[]);
        let started = tokio::time::Instant::now();

        let mut buf = Vec::new();
        let reply = transport.recv_reply(slew(), &mut buf).await.unwrap();

        assert_eq!(reply, Reply::Silent);
        assert_eq!(started.elapsed(), AFTER.checked_add(SETTLE).unwrap());
    }

    #[tokio::test(start_paused = true)]
    async fn the_default_takes_a_read_timeout_shorter_than_after_as_the_silence() {
        let mut transport = Units::new(&[]);
        let long_after = ReplySpec::Expect {
            shape: ReplyShape::FirstDecides { alone: b"0" },
            silence: Silence::Answer {
                after: READ.checked_mul(10).unwrap(),
                settle: SETTLE,
            },
        };
        let started = tokio::time::Instant::now();

        let mut buf = Vec::new();
        let reply = transport.recv_reply(long_after, &mut buf).await.unwrap();

        assert_eq!(reply, Reply::Silent);
        assert_eq!(started.elapsed(), READ.checked_add(SETTLE).unwrap());
    }

    #[tokio::test(start_paused = true)]
    async fn the_default_answers_late_with_the_units_of_the_settle() {
        let lands = AFTER.checked_add(Duration::from_millis(100)).unwrap();
        let mut transport = Units::new(&[(lands, b"0")]);
        let started = tokio::time::Instant::now();

        let mut buf = Vec::new();
        let reply = transport.recv_reply(slew(), &mut buf).await.unwrap();

        assert_eq!(reply, Reply::Late(b"0"));
        assert_eq!(started.elapsed(), lands.checked_add(SETTLE).unwrap());
    }

    #[tokio::test(start_paused = true)]
    async fn the_default_fails_a_settle_that_will_not_go_quiet_with_framing() {
        let half = SETTLE.checked_div(2).unwrap();
        let arrivals: Vec<(Duration, &[u8])> = (1..1000_u32)
            .map(|k| {
                (
                    AFTER.checked_add(half.checked_mul(k).unwrap()).unwrap(),
                    &b"x"[..],
                )
            })
            .collect();
        let mut transport = Units::new(&arrivals);
        let started = tokio::time::Instant::now();

        let mut buf = Vec::new();
        let err = transport.recv_reply(slew(), &mut buf).await.unwrap_err();

        assert!(matches!(err, TransportError::Framing(_)), "got {err:?}");
        assert_eq!(
            started.elapsed(),
            AFTER
                .checked_add(SETTLE)
                .unwrap()
                .checked_add(DEFAULT_IO_TIMEOUT)
                .unwrap()
        );
    }

    // -----------------------------------------------------------------
    // open_tcp_stream's connect bound
    // -----------------------------------------------------------------

    #[tokio::test(start_paused = true)]
    async fn an_open_that_has_not_connected_by_the_bound_fails_as_open() {
        let bound = Duration::from_secs(3);
        let started = tokio::time::Instant::now();

        let err = within_connect_bound(bound, std::future::pending::<Result<(), TransportError>>())
            .await
            .unwrap_err();

        assert_eq!(started.elapsed(), bound, "no longer than the bound");
        match err {
            TransportError::Open(e) => {
                assert_eq!(e.kind(), io::ErrorKind::TimedOut);
                assert!(e.to_string().contains("3s"), "names the bound: {e}");
            }
            other => panic!("expected Open, got {other:?}"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_open_that_completes_within_the_bound_is_its_own_answer() {
        assert_eq!(
            within_connect_bound(Duration::from_secs(3), async { Ok(7) })
                .await
                .unwrap(),
            7
        );
        let refused = within_connect_bound(Duration::from_secs(3), async {
            Err::<(), _>(TransportError::Open(io::Error::from(
                io::ErrorKind::ConnectionRefused,
            )))
        })
        .await
        .unwrap_err();
        assert!(
            matches!(&refused, TransportError::Open(e) if e.kind() == io::ErrorKind::ConnectionRefused),
            "got {refused:?}"
        );
    }
}
