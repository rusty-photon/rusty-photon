//! Test helpers shared across `rusty-photon-shared-transport` integration tests.
//!
//! Each integration test file (`race.rs`, `rollback.rs`, etc.) declares
//! `mod common;` to pull these in: a stub codec and transport to build a
//! [`SharedTransport`] over, a programmable factory that counts its opens,
//! an exclusive one that refuses a second open as a Windows COM port does,
//! and hook sets that count, park, fail or panic on cue.

// The failure-injection helpers panic *inside closures* rather than inside a
// `#[test]` fn, which is what `allow-panic-in-tests` recognises.
#![allow(dead_code, clippy::panic)]

use std::io;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rusty_photon_shared_transport::{
    BoxFuture, Codec, FrameTransport, Hooks, SharedTransport, StateAssertion, TransportError,
    TransportFactory, WhileOpen,
};
use thiserror::Error;
use tokio::sync::Mutex;

/// Codec used by tests: command and response are both `Vec<u8>`, decode
/// is identity, and `matches` is always true by default (override in
/// individual tests if needed).
#[derive(Clone, Default)]
pub struct EchoCodec;

#[derive(Debug, Error)]
#[error("echo codec error: {0}")]
pub struct EchoCodecError(pub String);

impl Codec for EchoCodec {
    type Command = Vec<u8>;
    type Response = Vec<u8>;
    type Error = EchoCodecError;

    fn encode(&self, cmd: &Self::Command) -> Vec<u8> {
        cmd.clone()
    }

    /// Identity decode, with one poke-able failure path: bytes
    /// starting with the `b"BAD"` prefix decode to `Err(EchoCodecError)`,
    /// exercising the `SessionError::Codec` arm. Tests that need to
    /// hit codec-error paths (e.g. `tests/reconnect.rs::codec_error_does_not_trigger_reconnect`)
    /// send a `b"BAD..."` payload; the `EchoTransport` echoes it back
    /// and decode fails on the response.
    fn decode(&self, bytes: &[u8]) -> Result<Self::Response, Self::Error> {
        if bytes.starts_with(b"BAD") {
            return Err(EchoCodecError(
                "decode rejected BAD prefix (test-only sentinel)".into(),
            ));
        }
        Ok(bytes.to_vec())
    }
}

/// An in-memory [`FrameTransport`] that echoes any sent frame back on
/// the next `recv_frame`. Sufficient for tests that only need to verify
/// connection setup / teardown — the request/response semantics are
/// trivial.
///
/// An optional `fail_recvs` flag lets a test inject a one-shot recv
/// failure (cleared on observation) to simulate mid-stream transport
/// loss without tearing down the underlying socket. The supervisor-
/// recovery tests use this to drive the end-to-end flow where
/// `Connection::request` fires the reconnect signal in response to a
/// real `TransportError`.
pub struct EchoTransport {
    last_sent: Option<Vec<u8>>,
    /// Marks whether `drop` has run. Useful to assert teardown closed
    /// the transport.
    pub dropped_flag: Option<Arc<AtomicBool>>,
    /// If `Some(_)`, `recv_frame` checks the flag at the top of the
    /// next call. When set, the flag is cleared and the call returns
    /// `TransportError::Io` — exactly the shape `Connection::request`
    /// pattern-matches on to fire the reconnect signal.
    fail_recvs: Option<Arc<AtomicBool>>,
}

impl EchoTransport {
    pub const fn new() -> Self {
        Self {
            last_sent: None,
            dropped_flag: None,
            fail_recvs: None,
        }
    }

    pub fn with_drop_flag(mut self, flag: Arc<AtomicBool>) -> Self {
        self.dropped_flag = Some(flag);
        self
    }

    pub fn with_fail_recvs(mut self, flag: Arc<AtomicBool>) -> Self {
        self.fail_recvs = Some(flag);
        self
    }
}

#[async_trait]
impl FrameTransport for EchoTransport {
    async fn send_frame(&mut self, bytes: &[u8]) -> Result<(), TransportError> {
        self.last_sent = Some(bytes.to_vec());
        Ok(())
    }

    async fn recv_frame(&mut self, buf: &mut Vec<u8>) -> Result<(), TransportError> {
        buf.clear();
        // Test-injected failure: simulates a mid-stream transport
        // drop. `swap(false, …)` makes the failure one-shot — the
        // next `recv` after recovery succeeds.
        if let Some(flag) = self.fail_recvs.as_ref() {
            if flag.swap(false, Ordering::SeqCst) {
                return Err(TransportError::Io(io::Error::other(
                    "test-injected recv failure",
                )));
            }
        }
        if let Some(b) = self.last_sent.take() {
            buf.extend_from_slice(&b);
            Ok(())
        } else {
            Err(TransportError::Eof)
        }
    }
}

impl Drop for EchoTransport {
    fn drop(&mut self) {
        if let Some(flag) = self.dropped_flag.take() {
            flag.store(true, Ordering::SeqCst);
        }
    }
}

/// Configurable behaviour of [`ProgrammableFactory::open`].
#[derive(Clone, Default)]
pub struct FactoryConfig {
    /// While `true`, every `open` call fails with [`TransportError::Eof`]
    /// (chosen because it can't be confused with a real network failure).
    /// Tests flip this from outside to simulate a recovering peer.
    pub fail: Arc<AtomicBool>,
    /// Number of times `open` was called.
    pub open_calls: Arc<AtomicU32>,
    /// Each opened transport's drop flag — pushed onto this when the
    /// factory creates a transport.
    pub drop_flags: Arc<Mutex<Vec<Arc<AtomicBool>>>>,
    /// One-shot recv-failure flag shared with every [`EchoTransport`]
    /// the factory builds. Tests set this to inject a mid-stream
    /// `TransportError::Io` into the very next `Session::request`,
    /// which routes through `Connection::request`'s signal-fire path
    /// and notifies the supervisor.
    pub fail_recvs: Arc<AtomicBool>,
}

impl FactoryConfig {
    pub fn opens(&self) -> u32 {
        self.open_calls.load(Ordering::SeqCst)
    }

    pub async fn dropped_count(&self) -> usize {
        let flags = self.drop_flags.lock().await;
        flags.iter().filter(|f| f.load(Ordering::SeqCst)).count()
    }

    pub fn set_fail(&self, value: bool) {
        self.fail.store(value, Ordering::SeqCst);
    }

    pub fn failing() -> Self {
        Self {
            fail: Arc::new(AtomicBool::new(true)),
            ..Self::default()
        }
    }
}

/// [`TransportFactory`] with configurable success/error behaviour and an
/// open-call counter. Used by every integration test in this crate.
pub struct ProgrammableFactory {
    config: FactoryConfig,
    fail_after_succeeds: Option<u32>,
}

impl ProgrammableFactory {
    pub const fn new(config: FactoryConfig) -> Self {
        Self {
            config,
            fail_after_succeeds: None,
        }
    }

    /// After `n` successful opens, every subsequent `open` fails.
    pub const fn fail_after(mut self, n: u32) -> Self {
        self.fail_after_succeeds = Some(n);
        self
    }
}

#[async_trait]
impl TransportFactory for ProgrammableFactory {
    async fn open(&self) -> Result<Box<dyn FrameTransport>, TransportError> {
        let prior = self.config.open_calls.fetch_add(1, Ordering::SeqCst);
        if self.config.fail.load(Ordering::SeqCst) {
            return Err(TransportError::Eof);
        }
        if let Some(n) = self.fail_after_succeeds {
            if prior >= n {
                return Err(TransportError::Eof);
            }
        }
        let drop_flag = Arc::new(AtomicBool::new(false));
        self.config.drop_flags.lock().await.push(drop_flag.clone());
        let transport = EchoTransport::new()
            .with_drop_flag(drop_flag)
            .with_fail_recvs(self.config.fail_recvs.clone());
        Ok(Box::new(transport))
    }
}

/// [`TransportFactory`] that models an exclusively-held OS handle: it
/// refuses to open while a transport it handed out earlier is still
/// alive.
///
/// A Windows COM port behaves exactly this way — a second `CreateFile`
/// on a port the process still holds fails with `Access is denied` —
/// and [`ProgrammableFactory`] does not, which is why it cannot catch
/// an open-before-drop ordering bug. Any test that asserts "the old
/// conduit was released before the new one was asked for" needs this
/// factory; with `ProgrammableFactory` such a test passes whether the
/// ordering is right or wrong.
pub struct ExclusiveFactory {
    live: Arc<AtomicBool>,
    open_calls: Arc<AtomicU32>,
    refusals: Arc<AtomicU32>,
    fail_recvs: Arc<AtomicBool>,
    gate: Option<OpenGate>,
}

/// Holds every `open()` past the first inside the call, so a test can
/// run something else while an attempt is in flight.
#[derive(Clone)]
struct OpenGate {
    entered: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
}

/// Handles onto an [`ExclusiveFactory`]'s counters.
#[derive(Clone)]
pub struct ExclusiveFactoryHandle {
    live: Arc<AtomicBool>,
    open_calls: Arc<AtomicU32>,
    refusals: Arc<AtomicU32>,
    fail_recvs: Arc<AtomicBool>,
    gate: Option<OpenGate>,
}

impl ExclusiveFactoryHandle {
    /// The one-shot recv-failure flag shared with every transport this
    /// factory hands out, so a test can make a hook fail on the wire
    /// while still holding the factory to one conduit at a time.
    pub fn fail_recvs(&self) -> Arc<AtomicBool> {
        self.fail_recvs.clone()
    }

    /// Number of `open()` calls, refused ones included.
    pub fn opens(&self) -> u32 {
        self.open_calls.load(Ordering::SeqCst)
    }

    /// Number of `open()` calls refused because the previous transport
    /// was still alive.
    pub fn refusals(&self) -> u32 {
        self.refusals.load(Ordering::SeqCst)
    }

    /// Whether a transport handed out by this factory is still alive.
    pub fn is_held(&self) -> bool {
        self.live.load(Ordering::SeqCst)
    }

    /// Wait until a gated `open()` has been entered. Panics if the
    /// factory was built without a gate.
    pub async fn wait_inside_open(&self) {
        let Some(gate) = self.gate.as_ref() else {
            panic!("wait_inside_open on a factory built without a gate");
        };
        gate.entered.notified().await;
    }

    /// Let the waiting `open()` finish.
    pub fn release_open(&self) {
        let Some(gate) = self.gate.as_ref() else {
            panic!("release_open on a factory built without a gate");
        };
        gate.release.notify_one();
    }
}

impl ExclusiveFactory {
    pub fn new() -> (Self, ExclusiveFactoryHandle) {
        Self::build(None)
    }

    /// Like [`ExclusiveFactory::new`], but every `open()` past the
    /// first parks until the test calls
    /// [`ExclusiveFactoryHandle::release_open`].
    pub fn gated() -> (Self, ExclusiveFactoryHandle) {
        Self::build(Some(OpenGate {
            entered: Arc::new(tokio::sync::Notify::new()),
            release: Arc::new(tokio::sync::Notify::new()),
        }))
    }

    fn build(gate: Option<OpenGate>) -> (Self, ExclusiveFactoryHandle) {
        let live = Arc::new(AtomicBool::new(false));
        let open_calls = Arc::new(AtomicU32::new(0));
        let refusals = Arc::new(AtomicU32::new(0));
        let fail_recvs = Arc::new(AtomicBool::new(false));
        let handle = ExclusiveFactoryHandle {
            live: live.clone(),
            open_calls: open_calls.clone(),
            refusals: refusals.clone(),
            fail_recvs: fail_recvs.clone(),
            gate: gate.clone(),
        };
        (
            Self {
                live,
                open_calls,
                refusals,
                fail_recvs,
                gate,
            },
            handle,
        )
    }
}

/// An [`EchoTransport`] that marks the factory's port free again when
/// it drops.
pub struct ExclusiveTransport {
    inner: EchoTransport,
    live: Arc<AtomicBool>,
}

#[async_trait]
impl FrameTransport for ExclusiveTransport {
    async fn send_frame(&mut self, bytes: &[u8]) -> Result<(), TransportError> {
        self.inner.send_frame(bytes).await
    }

    async fn recv_frame(&mut self, buf: &mut Vec<u8>) -> Result<(), TransportError> {
        self.inner.recv_frame(buf).await
    }
}

impl Drop for ExclusiveTransport {
    fn drop(&mut self) {
        self.live.store(false, Ordering::SeqCst);
    }
}

#[async_trait]
impl TransportFactory for ExclusiveFactory {
    async fn open(&self) -> Result<Box<dyn FrameTransport>, TransportError> {
        let prior = self.open_calls.fetch_add(1, Ordering::SeqCst);
        if prior > 0 {
            if let Some(gate) = self.gate.as_ref() {
                gate.entered.notify_one();
                gate.release.notified().await;
            }
        }
        if self.live.swap(true, Ordering::SeqCst) {
            self.refusals.fetch_add(1, Ordering::SeqCst);
            return Err(TransportError::Open(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Access is denied.",
            )));
        }
        Ok(Box::new(ExclusiveTransport {
            inner: EchoTransport::new().with_fail_recvs(self.fail_recvs.clone()),
            live: self.live.clone(),
        }))
    }
}

/// Build a [`SharedTransport`] with the [`EchoCodec`] and
/// [`Hooks::noop`]: no while-open task, and hooks that do nothing.
/// Returns the transport plus a handle to the factory config so tests
/// can read `opens()`/`dropped_count()`.
pub fn build_noop_transport() -> (Arc<SharedTransport<EchoCodec>>, FactoryConfig) {
    let cfg = FactoryConfig::default();
    let factory: Arc<dyn TransportFactory> = Arc::new(ProgrammableFactory::new(cfg.clone()));
    let st = SharedTransport::new(factory, EchoCodec, Hooks::noop());
    (st, cfg)
}

/// Hooks builder with one counter per lifecycle hook. Useful to assert
/// the right hook fired the right number of times across N connect /
/// disconnect / start / shutdown cycles.
///
/// `teardown_calls` counts `on_last_disconnect`.
#[expect(
    clippy::struct_field_names,
    reason = "the shared `_calls` postfix is the point: one counter per hook"
)]
pub struct CountingHooks {
    pub handshake_calls: Arc<AtomicU32>,
    pub teardown_calls: Arc<AtomicU32>,
    pub shutdown_calls: Arc<AtomicU32>,
}

impl Default for CountingHooks {
    fn default() -> Self {
        Self {
            handshake_calls: Arc::new(AtomicU32::new(0)),
            teardown_calls: Arc::new(AtomicU32::new(0)),
            shutdown_calls: Arc::new(AtomicU32::new(0)),
        }
    }
}

impl CountingHooks {
    pub fn hooks(&self) -> Hooks<EchoCodec> {
        let hs = self.handshake_calls.clone();
        let td = self.teardown_calls.clone();
        let sd = self.shutdown_calls.clone();
        Hooks {
            handshake: Box::new(move |_conn| {
                let hs = hs.clone();
                Box::pin(async move {
                    hs.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                })
            }),
            on_last_disconnect: Box::new(move |_conn| {
                let td = td.clone();
                Box::pin(async move {
                    td.fetch_add(1, Ordering::SeqCst);
                    StateAssertion::Asserted
                })
            }),
            on_cold_start: None,
            shutdown: Box::new(move |_conn| {
                let sd = sd.clone();
                Box::pin(async move {
                    sd.fetch_add(1, Ordering::SeqCst);
                })
            }),
            while_open: None,
        }
    }
}

/// Convenience: short delay used in async tests to let spawned tasks
/// make progress without the test having to know exactly when.
pub async fn yield_briefly() {
    tokio::task::yield_now().await;
    tokio::time::sleep(Duration::from_millis(10)).await;
}

/// Hooks where the handshake always errors. Useful for rollback tests.
pub fn failing_handshake_hooks() -> Hooks<EchoCodec> {
    Hooks {
        handshake: Box::new(|_conn| {
            Box::pin(async { Err(EchoCodecError("handshake refused".into())) })
        }),
        on_last_disconnect: Box::new(|_| Box::pin(async { StateAssertion::Asserted })),
        on_cold_start: None,
        shutdown: Box::new(|_| Box::pin(async {})),
        while_open: None,
    }
}

/// Hooks where the handshake panics. Used to verify the rollback guard
/// covers unwind paths, not just `Err` returns.
pub fn panicking_handshake_hooks() -> Hooks<EchoCodec> {
    Hooks {
        handshake: Box::new(|_conn| Box::pin(async { panic!("handshake panic for test") })),
        on_last_disconnect: Box::new(|_| Box::pin(async { StateAssertion::Asserted })),
        on_cold_start: None,
        shutdown: Box::new(|_| Box::pin(async {})),
        while_open: None,
    }
}

/// Hooks where the while-open closure panics during construction
/// (before it can return a future). Verifies the rollback guard stays
/// armed until after `slot` / `available` would be published.
pub fn panicking_while_open_constructor_hooks() -> Hooks<EchoCodec> {
    Hooks {
        handshake: Box::new(|_| Box::pin(async { Ok(()) })),
        on_last_disconnect: Box::new(|_| Box::pin(async { StateAssertion::Asserted })),
        on_cold_start: None,
        shutdown: Box::new(|_| Box::pin(async {})),
        while_open: Some(Box::new(|_ctx| panic!("while_open closure panic for test"))),
    }
}

/// Hooks with a configurable while-open closure. The closure is given
/// access to `started` (set once the task body begins) and `exited`
/// (set when the task body returns).
pub struct WhileOpenHooks {
    pub started: Arc<AtomicBool>,
    pub exited: Arc<AtomicBool>,
    /// Set by the task's own destructor, so a test can tell a task
    /// that was stopped from one that was merely let go of. Only
    /// [`WhileOpenHooks::stubborn_hooks_recording_their_drop`] carries
    /// the value that sets it.
    pub dropped: Arc<AtomicBool>,
}

/// Sets a flag when it is dropped. Held by a while-open task so the
/// end of that task is observable from outside it: an aborted task is
/// dropped, a detached one goes on running and never is.
struct DropRecorder(Arc<AtomicBool>);

impl Drop for DropRecorder {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

impl Default for WhileOpenHooks {
    fn default() -> Self {
        Self {
            started: Arc::new(AtomicBool::new(false)),
            exited: Arc::new(AtomicBool::new(false)),
            dropped: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl WhileOpenHooks {
    /// Hook where the while-open task immediately marks `started`, then
    /// loops on `select! { cancel.cancelled() | tick }` and exits when
    /// cancelled.
    pub fn cooperative_hooks(&self) -> Hooks<EchoCodec> {
        let started = self.started.clone();
        let exited = self.exited.clone();
        Hooks {
            handshake: Box::new(|_| Box::pin(async { Ok(()) })),
            on_last_disconnect: Box::new(|_| Box::pin(async { StateAssertion::Asserted })),
            on_cold_start: None,
            shutdown: Box::new(|_| Box::pin(async {})),
            while_open: Some(Box::new(move |ctx: WhileOpen<EchoCodec>| {
                let started = started.clone();
                let exited = exited.clone();
                Box::pin(async move {
                    started.store(true, Ordering::SeqCst);
                    let mut interval = tokio::time::interval(Duration::from_millis(20));
                    loop {
                        tokio::select! {
                            () = ctx.cancelled() => break,
                            _ = interval.tick() => {},
                        }
                    }
                    exited.store(true, Ordering::SeqCst);
                })
            })),
        }
    }

    /// Hook where the while-open task ignores cancellation entirely.
    /// Used to verify the bounded-timeout abort path. `exited` is
    /// intentionally never set — the test asserts that `abort()` is
    /// what stops this task, so the cooperative-exit flag must stay
    /// false.
    pub fn stubborn_hooks(&self) -> Hooks<EchoCodec> {
        let started = self.started.clone();
        Hooks {
            handshake: Box::new(|_| Box::pin(async { Ok(()) })),
            on_last_disconnect: Box::new(|_| Box::pin(async { StateAssertion::Asserted })),
            on_cold_start: None,
            shutdown: Box::new(|_| Box::pin(async {})),
            while_open: Some(Box::new(move |_ctx: WhileOpen<EchoCodec>| {
                let started = started.clone();
                Box::pin(async move {
                    started.store(true, Ordering::SeqCst);
                    // Sleep forever, ignoring cancellation.
                    loop {
                        tokio::time::sleep(Duration::from_hours(1)).await;
                    }
                })
            })),
        }
    }

    /// Like [`WhileOpenHooks::stubborn_hooks`], but the task holds a
    /// value whose destructor sets `dropped`. That is what separates
    /// the two ends a teardown can come to: a task it aborted is
    /// dropped and sets the flag, while one it only detached sleeps on
    /// and never does.
    pub fn stubborn_hooks_recording_their_drop(&self) -> Hooks<EchoCodec> {
        let started = self.started.clone();
        let dropped = self.dropped.clone();
        Hooks {
            handshake: Box::new(|_| Box::pin(async { Ok(()) })),
            on_last_disconnect: Box::new(|_| Box::pin(async { StateAssertion::Asserted })),
            on_cold_start: None,
            shutdown: Box::new(|_| Box::pin(async {})),
            while_open: Some(Box::new(move |_ctx: WhileOpen<EchoCodec>| {
                let started = started.clone();
                let dropped = dropped.clone();
                Box::pin(async move {
                    let _recorder = DropRecorder(dropped);
                    started.store(true, Ordering::SeqCst);
                    // Sleep forever, ignoring cancellation.
                    loop {
                        tokio::time::sleep(Duration::from_hours(1)).await;
                    }
                })
            })),
        }
    }

    /// Hook where the while-open task marks `started`, yields once so
    /// it's observably alive, then panics. Used to exercise the
    /// `Ok(Err(join_err))` join-error arm of the poll task's teardown,
    /// which `shutdown()` and `run_cleanup_locked()` both reach — tokio
    /// catches the panic at the task boundary and surfaces it via
    /// `JoinHandle::await`, which both teardown paths log and continue
    /// past.
    pub fn panicking_hooks(&self) -> Hooks<EchoCodec> {
        let started = self.started.clone();
        Hooks {
            handshake: Box::new(|_| Box::pin(async { Ok(()) })),
            on_last_disconnect: Box::new(|_| Box::pin(async { StateAssertion::Asserted })),
            on_cold_start: None,
            shutdown: Box::new(|_| Box::pin(async {})),
            while_open: Some(Box::new(move |_ctx: WhileOpen<EchoCodec>| {
                let started = started.clone();
                Box::pin(async move {
                    started.store(true, Ordering::SeqCst);
                    tokio::task::yield_now().await;
                    panic!("while_open panic for test");
                })
            })),
        }
    }
}

/// Hooks with a counter for while-open spawn invocations. Distinct from
/// [`WhileOpenHooks`], whose `started` flag says whether a task ran,
/// not how many did. Used by the reconnect respawn test to assert the
/// closure was invoked twice (once at start, once at
/// `attempt_reconnect`).
pub struct CountingWhileOpenHooks {
    pub spawns: Arc<AtomicU32>,
    pub cancelled: Arc<AtomicU32>,
}

impl Default for CountingWhileOpenHooks {
    fn default() -> Self {
        Self {
            spawns: Arc::new(AtomicU32::new(0)),
            cancelled: Arc::new(AtomicU32::new(0)),
        }
    }
}

impl CountingWhileOpenHooks {
    /// Cooperative task that bumps `spawns` on entry and `cancelled` on
    /// exit-via-cancellation. Used to verify reconnect cancels the old
    /// `while_open` task and spawns a fresh one.
    pub fn hooks(&self) -> Hooks<EchoCodec> {
        let spawns = self.spawns.clone();
        let cancelled = self.cancelled.clone();
        Hooks {
            handshake: Box::new(|_| Box::pin(async { Ok(()) })),
            on_last_disconnect: Box::new(|_| Box::pin(async { StateAssertion::Asserted })),
            on_cold_start: None,
            shutdown: Box::new(|_| Box::pin(async {})),
            while_open: Some(Box::new(move |ctx: WhileOpen<EchoCodec>| {
                let spawns = spawns.clone();
                let cancelled = cancelled.clone();
                Box::pin(async move {
                    spawns.fetch_add(1, Ordering::SeqCst);
                    let mut interval = tokio::time::interval(Duration::from_millis(20));
                    loop {
                        tokio::select! {
                            () = ctx.cancelled() => {
                                cancelled.fetch_add(1, Ordering::SeqCst);
                                break;
                            }
                            _ = interval.tick() => {},
                        }
                    }
                })
            })),
        }
    }
}

/// Hooks whose `on_last_disconnect` behaves like a real safety stop:
/// it puts a command on the connection it was handed instead of only
/// counting the call, so a test can tell whether the hook reached a
/// live conduit or a closed one. [`CountingHooks`] ignores its
/// `Connection` argument, which makes it blind to exactly the failure
/// the reconnect re-assert exists to prevent.
///
/// [`SafetyStopHooks::parking_after`] additionally holds later
/// invocations open after their request until a test releases them,
/// which is enough to run an `acquire()` against a reconnect whose
/// safety stop is still in flight.
pub struct SafetyStopHooks {
    pub calls: Arc<AtomicU32>,
    /// Incremented only when the hook's request came back `Ok` — that
    /// is, when the connection it was handed was still open.
    pub reached_the_wire: Arc<AtomicU32>,
    entered: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
    /// Invocations past this count park before returning. `u32::MAX`
    /// (the default) never parks.
    parks_after: u32,
    /// The nth invocation panics instead of returning, which is how a
    /// cleanup leaves its debt recorded by the unwind guard rather
    /// than by a failed command. Zero (the default) never panics.
    panics_on: u32,
    /// When set, `fail_first` invocations from `fail_from` on arm this
    /// flag before their request, so the request fails on the wire the
    /// way a stop command would on a link that came back bad — which
    /// routes through `Connection::request`'s signal-fire path.
    fail_recvs: Option<Arc<AtomicBool>>,
    fail_first: u32,
    /// Invocations from this one on answer `NotAsserted` while their
    /// request still succeeds — the shape of a device that answered
    /// and refused. Nothing fails on the wire, so the counter the
    /// runtime watches stays clean and only the verdict says no. Zero
    /// (the default) never refuses.
    refuse_from: u32,
    /// How many invocations from `refuse_from` on refuse. Zero means
    /// all of them.
    refuse_count: u32,
    /// First invocation the failing window covers. One by default; a
    /// `ServiceLifetime` test that wants its *1→0* stop to fail sets
    /// this past the cold start's own assertion of the same hook.
    fail_from: u32,
}

impl Default for SafetyStopHooks {
    fn default() -> Self {
        Self {
            calls: Arc::new(AtomicU32::new(0)),
            reached_the_wire: Arc::new(AtomicU32::new(0)),
            entered: Arc::new(tokio::sync::Notify::new()),
            release: Arc::new(tokio::sync::Notify::new()),
            parks_after: u32::MAX,
            panics_on: 0,
            fail_recvs: None,
            fail_first: 0,
            fail_from: 1,
            refuse_from: 0,
            refuse_count: 0,
        }
    }
}

impl SafetyStopHooks {
    /// Let the first `free` invocations run straight through, then park
    /// every later one after its request until
    /// [`SafetyStopHooks::release_hook`] is called. Parking the very
    /// first one would wedge the `Session::close` that triggers it, so
    /// a test that needs a parked *reconnect* re-assert lets the 1→0
    /// through first.
    pub fn parking_after(free: u32) -> Self {
        Self {
            parks_after: free,
            ..Self::default()
        }
    }

    /// Make the first `n` invocations fail on the wire, by arming the
    /// factory's shared recv-failure flag just before each request.
    /// That is the shape of a safety stop that does not land on a link
    /// which handshook cleanly and then went bad again.
    pub fn failing_first(n: u32, fail_recvs: Arc<AtomicBool>) -> Self {
        Self {
            fail_recvs: Some(fail_recvs),
            fail_first: n,
            ..Self::default()
        }
    }

    /// Open the failing window at the nth invocation rather than the
    /// first. A cold `start()` asserts the no-client state before any
    /// client can attach, so it is invocation 1 in every
    /// `ServiceLifetime` test; `failing_from(2)` is how a test says it
    /// wants the *1→0* stop to be the one that misses the wire.
    pub const fn failing_from(mut self, nth: u32) -> Self {
        self.fail_from = nth;
        self
    }

    /// Answer `NotAsserted` from the nth invocation on, without
    /// failing anything on the wire. That is a device that answers and
    /// refuses: the request completes, `wire_failures` does not move,
    /// and the hook is the only witness to the refusal.
    pub const fn refusing_from(mut self, nth: u32) -> Self {
        self.refuse_from = nth;
        self
    }

    /// Refuse exactly the nth invocation and no other, so a test can
    /// let the recovery that answers it succeed.
    pub const fn refusing_once(mut self, nth: u32) -> Self {
        self.refuse_from = nth;
        self.refuse_count = 1;
        self
    }

    /// Park invocations past `free`, combinable with
    /// [`SafetyStopHooks::failing_first`] so a test can have the first
    /// call fail on the wire and hold the replay that answers it open.
    pub const fn parking_from(mut self, free: u32) -> Self {
        self.parks_after = free;
        self
    }

    /// Panic on exactly the nth invocation, before issuing anything.
    pub const fn panicking_on(mut self, nth: u32) -> Self {
        self.panics_on = nth;
        self
    }

    /// Wait until a parking invocation has issued its request and parked.
    pub async fn wait_inside_hook(&self) {
        self.entered.notified().await;
    }

    /// Let one parked hook return. Called before the hook parks, this
    /// stores the permit, so a test can hand out releases in advance.
    pub fn release_hook(&self) {
        self.release.notify_one();
    }

    pub fn hooks(&self) -> Hooks<EchoCodec> {
        let calls = self.calls.clone();
        let reached = self.reached_the_wire.clone();
        let entered = self.entered.clone();
        let release = self.release.clone();
        let parks_after = self.parks_after;
        let fail_recvs = self.fail_recvs.clone();
        let fail_first = self.fail_first;
        let fail_from = self.fail_from;
        let refuse_from = self.refuse_from;
        let refuse_count = self.refuse_count;
        let panics_on = self.panics_on;
        Hooks {
            handshake: Box::new(|_| Box::pin(async { Ok(()) })),
            on_last_disconnect: Box::new(move |conn| {
                let calls = calls.clone();
                let reached = reached.clone();
                let entered = entered.clone();
                let release = release.clone();
                let fail_recvs = fail_recvs.clone();
                Box::pin(async move {
                    let nth = calls.fetch_add(1, Ordering::SeqCst).saturating_add(1);
                    assert!(
                        nth != panics_on,
                        "last-disconnect panic for test (call {nth})"
                    );
                    if nth >= fail_from && nth < fail_from.saturating_add(fail_first) {
                        if let Some(flag) = fail_recvs.as_ref() {
                            flag.store(true, Ordering::SeqCst);
                        }
                    }
                    // A real safety stop is best-effort — it logs the
                    // outcome and continues. Here the outcome is the
                    // assertion.
                    if conn.request(b"HALT".to_vec()).await.is_ok() {
                        reached.fetch_add(1, Ordering::SeqCst);
                    }
                    if nth > parks_after {
                        entered.notify_one();
                        release.notified().await;
                    }
                    let refusing = refuse_from != 0
                        && nth >= refuse_from
                        && (refuse_count == 0 || nth < refuse_from.saturating_add(refuse_count));
                    if refusing {
                        StateAssertion::NotAsserted
                    } else {
                        StateAssertion::Asserted
                    }
                })
            }),
            on_cold_start: None,
            shutdown: Box::new(|_| Box::pin(async {})),
            while_open: None,
        }
    }
}

/// Hooks whose `on_last_disconnect` panics on exactly the nth call,
/// inside the future. The cleanup awaits that hook inline, so the
/// panic unwinds the cleanup itself — past the close and the
/// bookkeeping that follow it.
pub fn last_disconnect_panicking_on(nth_call: u32) -> (Hooks<EchoCodec>, Arc<AtomicU32>) {
    let calls = Arc::new(AtomicU32::new(0));
    let observed = calls.clone();
    let hooks = Hooks {
        handshake: Box::new(|_| Box::pin(async { Ok(()) })),
        on_last_disconnect: Box::new(move |_conn| {
            let calls = calls.clone();
            Box::pin(async move {
                let nth = calls.fetch_add(1, Ordering::SeqCst).saturating_add(1);
                assert!(
                    nth != nth_call,
                    "last-disconnect panic for test (call {nth})"
                );
                StateAssertion::Asserted
            })
        }),
        on_cold_start: None,
        shutdown: Box::new(|_| Box::pin(async {})),
        while_open: None,
    };
    (hooks, observed)
}

/// Hooks whose handshake parks, from the nth call on, until released.
/// Parking *before* the publish is what distinguishes a conduit the
/// lifecycle can still reach from one only the attempt itself holds:
/// `shutdown()` closes what is in the cell, so a replacement that has
/// not been published there is released by nothing but the attempt
/// ending.
pub struct ParkingHandshake {
    pub calls: Arc<AtomicU32>,
    entered: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
    parks_after: u32,
    fail_the_stop: Option<Arc<AtomicBool>>,
    /// Which stop invocation fails. The cold `start()` runs the hook
    /// once before any client exists, so a test that wants the 1→0
    /// stop to fail names the second.
    fail_the_stop_at: u32,
}

impl ParkingHandshake {
    pub fn after(free: u32) -> Self {
        Self {
            calls: Arc::new(AtomicU32::new(0)),
            entered: Arc::new(tokio::sync::Notify::new()),
            release: Arc::new(tokio::sync::Notify::new()),
            parks_after: free,
            fail_the_stop: None,
            fail_the_stop_at: 1,
        }
    }

    /// Also fail the last-disconnect stop on the wire, which is what
    /// puts a `ServiceLifetime` transport into recovery — and so what
    /// gets the *supervisor* as far as the handshake that parks.
    /// `nth` is which invocation of the hook fails; the cold `start()`
    /// is invocation 1, so a failing *1→0* stop is invocation 2.
    pub fn with_a_failing_stop(mut self, nth: u32, fail_recvs: Arc<AtomicBool>) -> Self {
        self.fail_the_stop = Some(fail_recvs);
        self.fail_the_stop_at = nth;
        self
    }

    /// Wait until a parking handshake has been entered.
    pub async fn wait_inside_handshake(&self) {
        self.entered.notified().await;
    }

    /// Let one parked handshake return.
    pub fn release_handshake(&self) {
        self.release.notify_one();
    }

    pub fn hooks(&self) -> Hooks<EchoCodec> {
        let calls = self.calls.clone();
        let entered = self.entered.clone();
        let release = self.release.clone();
        let parks_after = self.parks_after;
        let fail_the_stop = self.fail_the_stop.clone();
        let fail_the_stop_at = self.fail_the_stop_at;
        let stop_calls = Arc::new(AtomicU32::new(0));
        Hooks {
            handshake: Box::new(move |_conn| {
                let calls = calls.clone();
                let entered = entered.clone();
                let release = release.clone();
                Box::pin(async move {
                    let nth = calls.fetch_add(1, Ordering::SeqCst).saturating_add(1);
                    if nth > parks_after {
                        entered.notify_one();
                        release.notified().await;
                    }
                    Ok(())
                })
            }),
            on_last_disconnect: Box::new(move |conn| {
                let fail_the_stop = fail_the_stop.clone();
                let stops = stop_calls.clone();
                Box::pin(async move {
                    // Only the named one fails: the later replays are
                    // what the transport does about it, and they have
                    // to be able to succeed.
                    let nth = stops.fetch_add(1, Ordering::SeqCst).saturating_add(1);
                    if let Some(flag) = fail_the_stop.as_ref() {
                        if nth == fail_the_stop_at {
                            flag.store(true, Ordering::SeqCst);
                        }
                        let _ = conn.request(b"HALT".to_vec()).await;
                    }
                    StateAssertion::Asserted
                })
            }),
            on_cold_start: None,
            shutdown: Box::new(|_| Box::pin(async {})),
            while_open: None,
        }
    }
}

/// Hooks whose `shutdown` hook panics. The teardown awaits it inline,
/// so the panic unwinds past the explicit close — which is what makes
/// the conduit's findability during that hook load-bearing.
pub fn shutdown_panicking() -> Hooks<EchoCodec> {
    Hooks {
        handshake: Box::new(|_| Box::pin(async { Ok(()) })),
        on_last_disconnect: Box::new(|_| Box::pin(async { StateAssertion::Asserted })),
        on_cold_start: None,
        shutdown: Box::new(|_| Box::pin(async { panic!("shutdown panic for test") })),
        while_open: None,
    }
}

/// Hooks whose `shutdown` hook fails on the wire, by arming the
/// factory's shared recv-failure flag before its request. That is the
/// shape of a teardown reaching a device that has already gone: the
/// request fires the reconnect signal, and it does so after
/// `shutdown()` has joined the supervisor, so nobody is waiting on it.
///
/// The returned counter records invocations whose request came back
/// `Ok` — that is, whose stop reached the device. A test whose subject
/// is a *lost* shutdown stop can then assert the loss actually
/// happened, rather than trusting the injection to have worked.
pub fn shutdown_failing_on_the_wire(
    fail_recvs: Arc<AtomicBool>,
) -> (Hooks<EchoCodec>, Arc<AtomicU32>) {
    let reached_the_wire = Arc::new(AtomicU32::new(0));
    let reached = Arc::clone(&reached_the_wire);
    let hooks = Hooks {
        handshake: Box::new(|_| Box::pin(async { Ok(()) })),
        on_last_disconnect: Box::new(|_| Box::pin(async { StateAssertion::Asserted })),
        on_cold_start: None,
        shutdown: Box::new(move |conn| {
            let fail_recvs = fail_recvs.clone();
            let reached = reached.clone();
            Box::pin(async move {
                fail_recvs.store(true, Ordering::SeqCst);
                // Best-effort by contract: the hook swallows the
                // result, so the counter is where the outcome is kept.
                if conn.request(b"BYE".to_vec()).await.is_ok() {
                    reached.fetch_add(1, Ordering::SeqCst);
                }
            })
        }),
        while_open: None,
    };
    (hooks, reached_the_wire)
}

/// Hooks whose handshake probes the wire and *tolerates* a failure —
/// the shape of an identity read a driver treats as optional. The
/// request still fires the reconnect signal, which is the part the
/// attempt has to account for rather than the ignored `Result`.
pub fn handshake_tolerating_a_wire_failure(fail_recvs: Arc<AtomicBool>) -> Hooks<EchoCodec> {
    Hooks {
        handshake: Box::new(move |conn| {
            let fail_recvs = fail_recvs.clone();
            Box::pin(async move {
                fail_recvs.store(true, Ordering::SeqCst);
                // Deliberately ignored: the handshake has decided this
                // probe is not worth failing the connect over.
                let _ = conn.request(b"PROBE".to_vec()).await;
                Ok(())
            })
        }),
        on_last_disconnect: Box::new(|_| Box::pin(async { StateAssertion::Asserted })),
        on_cold_start: None,
        shutdown: Box::new(|_| Box::pin(async {})),
        while_open: None,
    }
}

/// Hooks whose handshake panics inside its *future* on exactly the nth
/// call. Distinct from [`panicking_handshake_hooks`], which panics
/// every time: panicking once and not again is what lets a test show
/// the supervisor survived and went on to recover.
pub fn handshake_panicking_on(nth_call: u32) -> Hooks<EchoCodec> {
    let calls = Arc::new(AtomicU32::new(0));
    Hooks {
        handshake: Box::new(move |_conn| {
            let calls = calls.clone();
            Box::pin(async move {
                let nth = calls.fetch_add(1, Ordering::SeqCst).saturating_add(1);
                assert!(nth != nth_call, "handshake panic for test (call {nth})");
                Ok(())
            })
        }),
        on_last_disconnect: Box::new(|_| Box::pin(async { StateAssertion::Asserted })),
        on_cold_start: None,
        shutdown: Box::new(|_| Box::pin(async {})),
        while_open: None,
    }
}

/// Hooks whose `shutdown` never returns, and whose handshake panics on
/// exactly the nth call.
///
/// A `shutdown()` dropped inside that parked hook leaves a state no
/// single path produces on its own: the supervisor cancelled and
/// taken, the slot still populated, and the mode flag still set. That
/// is the one state where a manual reconnect finds a conduit to work
/// on and nothing left to answer for the retry flag it sets, so it is
/// where an attempt that unwinds has to clear the flag itself.
pub fn shutdown_parking_with_a_handshake_panicking_on(nth_call: u32) -> Hooks<EchoCodec> {
    let calls = Arc::new(AtomicU32::new(0));
    Hooks {
        handshake: Box::new(move |_conn| {
            let calls = calls.clone();
            Box::pin(async move {
                let nth = calls.fetch_add(1, Ordering::SeqCst).saturating_add(1);
                assert!(nth != nth_call, "handshake panic for test (call {nth})");
                Ok(())
            })
        }),
        on_last_disconnect: Box::new(|_| Box::pin(async { StateAssertion::Asserted })),
        on_cold_start: None,
        shutdown: Box::new(|_| Box::pin(std::future::pending::<()>())),
        while_open: None,
    }
}

/// Hooks whose `while_open` *constructor* panics on exactly the nth
/// call — the closure itself, not the future it returns. The lazy 0→1
/// path builds that future before publishing precisely because a panic
/// there must not leave a conduit installed with nothing watching it;
/// these hooks are how the reconnect path gets held to the same rule.
/// Panicking on one call and not the next is what lets a test show the
/// transport still recovers afterwards.
pub fn while_open_constructor_panicking_on(nth_call: u32) -> Hooks<EchoCodec> {
    let calls = Arc::new(AtomicU32::new(0));
    Hooks {
        handshake: Box::new(|_| Box::pin(async { Ok(()) })),
        on_last_disconnect: Box::new(|_| Box::pin(async { StateAssertion::Asserted })),
        on_cold_start: None,
        shutdown: Box::new(|_| Box::pin(async {})),
        while_open: Some(Box::new(move |_ctx: WhileOpen<EchoCodec>| {
            let nth = calls.fetch_add(1, Ordering::SeqCst).saturating_add(1);
            assert!(
                nth != nth_call,
                "while_open constructor panic for test (call {nth})"
            );
            Box::pin(async {})
        })),
    }
}

/// Hooks with a cold-start hook, journalling the order in which the
/// no-client assertion, the cold-start hook and the poll task run.
///
/// The cold-start hook puts a command on the connection it is handed,
/// so a test can tell whether it reached a live conduit, and can be
/// made to fail on the wire, to refuse or to panic. The poll task
/// journals `poll` when it starts, which is after the publish, so the
/// journal also says whether the hook ran before it.
pub struct ColdStartHooks {
    pub journal: Arc<std::sync::Mutex<Vec<&'static str>>>,
    pub cold_starts: Arc<AtomicU32>,
    pub last_disconnects: Arc<AtomicU32>,
    /// Cold-start requests that came back `Ok`.
    pub reached_the_wire: Arc<AtomicU32>,
    fail_recvs: Option<Arc<AtomicBool>>,
    refuses: bool,
    panics: bool,
}

impl Default for ColdStartHooks {
    fn default() -> Self {
        Self {
            journal: Arc::default(),
            cold_starts: Arc::new(AtomicU32::new(0)),
            last_disconnects: Arc::new(AtomicU32::new(0)),
            reached_the_wire: Arc::new(AtomicU32::new(0)),
            fail_recvs: None,
            refuses: false,
            panics: false,
        }
    }
}

impl ColdStartHooks {
    /// The cold-start hook's request fails on the wire, by arming the
    /// factory's shared recv-failure flag just before it.
    pub fn failing_on_the_wire(fail_recvs: Arc<AtomicBool>) -> Self {
        Self {
            fail_recvs: Some(fail_recvs),
            ..Self::default()
        }
    }

    /// The cold-start hook's request succeeds and its verdict is
    /// `NotAsserted`: a device that answered and refused.
    pub const fn refusing(mut self) -> Self {
        self.refuses = true;
        self
    }

    /// The cold-start hook panics before issuing anything.
    pub const fn panicking(mut self) -> Self {
        self.panics = true;
        self
    }

    /// What has run, in order.
    pub fn journal(&self) -> Vec<&'static str> {
        self.journal
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn hooks(&self) -> Hooks<EchoCodec> {
        let record = |journal: &Arc<std::sync::Mutex<Vec<&'static str>>>, entry| {
            journal
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(entry);
        };
        let ld_journal = self.journal.clone();
        let ld_calls = self.last_disconnects.clone();
        let cs_journal = self.journal.clone();
        let cs_calls = self.cold_starts.clone();
        let reached = self.reached_the_wire.clone();
        let fail_recvs = self.fail_recvs.clone();
        let refuses = self.refuses;
        let panics = self.panics;
        let poll_journal = self.journal.clone();
        Hooks {
            handshake: Box::new(|_| Box::pin(async { Ok(()) })),
            on_last_disconnect: Box::new(move |_conn| {
                record(&ld_journal, "last-disconnect");
                ld_calls.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { StateAssertion::Asserted })
            }),
            on_cold_start: Some(Box::new(move |conn| {
                record(&cs_journal, "cold-start");
                cs_calls.fetch_add(1, Ordering::SeqCst);
                let reached = reached.clone();
                let fail_recvs = fail_recvs.clone();
                Box::pin(async move {
                    assert!(!panics, "cold-start panic for test");
                    if let Some(flag) = fail_recvs.as_ref() {
                        flag.store(true, Ordering::SeqCst);
                    }
                    if conn.request(b"COLD".to_vec()).await.is_ok() {
                        reached.fetch_add(1, Ordering::SeqCst);
                    }
                    if refuses {
                        StateAssertion::NotAsserted
                    } else {
                        StateAssertion::Asserted
                    }
                })
            })),
            shutdown: Box::new(|_| Box::pin(async {})),
            // Journalled from inside the task, which is spawned after the
            // publish; the future itself is built before it.
            while_open: Some(Box::new(move |ctx| {
                let journal = poll_journal.clone();
                Box::pin(async move {
                    record(&journal, "poll");
                    ctx.cancelled().await;
                })
            })),
        }
    }
}

/// Build a shared transport using the supplied hooks; reuse the
/// no-op factory.
pub fn build_with_hooks(
    hooks: Hooks<EchoCodec>,
) -> (Arc<SharedTransport<EchoCodec>>, FactoryConfig) {
    let cfg = FactoryConfig::default();
    let factory: Arc<dyn TransportFactory> = Arc::new(ProgrammableFactory::new(cfg.clone()));
    (SharedTransport::new(factory, EchoCodec, hooks), cfg)
}

/// Use a custom factory + hooks combo.
pub fn build_with_factory_and_hooks(
    factory: Arc<dyn TransportFactory>,
    hooks: Hooks<EchoCodec>,
) -> Arc<SharedTransport<EchoCodec>> {
    SharedTransport::new(factory, EchoCodec, hooks)
}

// Silence the "BoxFuture is unused" warning on test files that don't
// reference it directly — keeping the import here so per-test `use`
// statements stay tidy.
const _: fn() -> BoxFuture<'static, ()> = || Box::pin(async {});
