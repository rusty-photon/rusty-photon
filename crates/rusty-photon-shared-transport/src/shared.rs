//! Core lifecycle: refcounted multi-client sharing of one duplex transport.
//!
//! [`SharedTransport`] owns the open-state lock, the refcount, the slot
//! holding the current [`Connection`], the while-open task, the
//! reconnect supervisor and the safety debt. Clients come in through
//! [`SharedTransport::acquire`] and leave through the internal
//! `release_inline` / `release_detached` paths called by
//! [`Session::close`] and `Session::drop`; [`SharedTransport::start`]
//! and [`SharedTransport::shutdown`] bound a service's lifetime.
//!
//! Two lifecycle modes coexist
//! ([§ Lifecycles](../../../docs/crates/rusty-photon-shared-transport.md#lifecycles)):
//!
//! - **`LazyAcquire`** (the default, what a transport gets when nothing
//!   calls [`SharedTransport::start`], as in a driver's unit tests): the
//!   port opens on the 0→1 `acquire()` and closes on the 1→0 release.
//!   `Hooks::on_last_disconnect` runs on 1→0; `Hooks::shutdown` never
//!   runs.
//! - **`ServiceLifetime`** (opt-in via [`SharedTransport::start`], and
//!   what every driver runs): the port opens at `start()` and stays open
//!   until [`SharedTransport::shutdown`] is called. `acquire()` is a
//!   refcount bump. `Hooks::on_last_disconnect` runs on every 1→0 and
//!   the port stays open, and once more on the cold `start()` itself —
//!   nothing is attached there either, and the device on the other end
//!   remembers a previous lifecycle this one cannot. `Hooks::shutdown`
//!   runs once on `shutdown()` before the port closes.
//!
//! The mode is a single [`AtomicBool`], set only by `start()` and never
//! cleared. `start`, `shutdown`, `acquire` and the last release read it
//! under [`acquire_lock`](SharedTransport::acquire_lock), which spans
//! the whole 0→1 and the whole 1→0, so one transition sees one mode.
//! The reconnect attempt cannot take that lock — `shutdown()` holds it
//! while joining the supervisor that runs the attempt — and reads the
//! mode once, at its replay decision.
//!
//! [`Session::close`]: crate::Session::close

use std::io;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Mutex, Notify, RwLock};
use tokio::task::JoinHandle;
// `tokio`'s Instant, not `std`'s, so the cadence floor honours paused
// time in tests the same way the sleeps around it do.
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::codec::Codec;
use crate::connection::Connection;
use crate::error::{SessionError, TransportError};
use crate::session::{ConnectionCell, Hooks, Session, StateAssertion, WhileOpen};
use crate::transport::TransportFactory;

/// Bounded join timeout for the while-open task, and for the reconnect
/// supervisor, at teardown.
///
/// If the task ignores cancellation it gets `abort()`-ed and teardown
/// proceeds. The abort does not cut short an exchange the task started:
/// that runs on a task of its own and holds the command lock until its
/// reply or its I/O timeout.
const WHILE_OPEN_TEARDOWN_TIMEOUT: Duration = Duration::from_secs(5);

/// Smallest cadence the reconnect supervisor will honour.
///
/// The interval is what bounds how often a failing transport may be
/// reopened, so zero — or anything close to it — is not a fast retry
/// but the absence of one: a permanently dead device would have its
/// port opened as fast as the factory can run. Fifty milliseconds is
/// far below any real device's recovery time and still leaves the
/// bound a bound.
pub const MIN_RECONNECT_INTERVAL: Duration = Duration::from_millis(50);

/// Default cadence for the reconnect supervisor's periodic retry while
/// the transport is in the `Reconnecting` state.
///
/// Five seconds is fast enough that a brief USB unplug/replug recovers
/// within one or two attempts and slow enough that a device that stays
/// off is not reopened needlessly often. However long it stays off, its
/// outage logs one warning ([`Outage`]). Configurable per service via
/// [`SharedTransport::set_reconnect_interval`].
pub const DEFAULT_RECONNECT_INTERVAL: Duration = Duration::from_secs(5);

/// The reconnect supervisor's count of one outage, which decides how
/// loudly each attempt is logged.
///
/// A device switched off for the day fails an attempt every interval:
/// at the 5 s default that is over ten thousand failures in sixteen
/// hours. Only the first is a warning, since the link going down is
/// news and staying down is not; the rest are `debug!`. A recovery that
/// follows such a warning is logged at `info!`, so the log shows the
/// outage ended. A link that recovers on its first attempt was never
/// warned about and logs nothing at default verbosity.
#[derive(Debug, Default)]
struct Outage {
    /// Attempts that failed since the link was last recovered.
    failed_attempts: u32,
}

impl Outage {
    /// Count a failed attempt, returning how many have failed in this
    /// outage; `1` is its first.
    const fn attempt_failed(&mut self) -> u32 {
        self.failed_attempts = self.failed_attempts.saturating_add(1);
        self.failed_attempts
    }

    /// End the outage, returning how many attempts failed in it, or
    /// `None` when none did and nothing was warned about.
    fn recovered(&mut self) -> Option<u32> {
        Some(std::mem::take(&mut self.failed_attempts)).filter(|&failed| failed > 0)
    }
}

/// Clears the retry promise if a cold start does not finish.
///
/// A cold open cancels the supervisor before asking for the conduit, so
/// between that and spawning the next one there is no retry owner. If
/// the open or the handshake fails in between, `reconnecting` would be
/// left saying a retry is coming with nothing alive to make one, and
/// the transport would answer every later acquire with the defensive
/// empty-slot error.
struct ColdStartGuard<'a> {
    reconnecting: &'a AtomicBool,
    available: &'a AtomicBool,
    armed: bool,
}

impl Drop for ColdStartGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        // `debug!`: a start that fails returns its error to the caller,
        // which reports it. A driver that serves on without its device
        // runs a start at each client's connect while the device is off
        // (`dsd-fp2`), where a warning per start would log a powered-off
        // device on every try.
        debug!("start did not complete; withdrawing the transport it was publishing");
        self.reconnecting.store(false, Ordering::SeqCst);

        // Also withdraw availability. The publish sets it before the
        // supervisor is registered, and that registration is an await
        // — so a start dropped there would otherwise leave a transport
        // that reads as healthy with nothing watching it for wire
        // failures. Unavailable, it reads as not serving and the next
        // `start()` cold-starts, whose quiesce closes the conduit this
        // one published.
        self.available.store(false, Ordering::SeqCst);
    }
}

/// Stops the poll task if the rest of an attempt does not return.
///
/// After the publish, the attempt still awaits the safety replay. A
/// panic there, or a cancelled `reconnect_now`, unwinds without
/// reaching the failure path that tears the replacement down — leaving
/// a poll task hitting the device on its cadence for a transport the
/// caller has already been told is unavailable.
///
/// Cancelling a token is synchronous, so `Drop` can do it. Closing the
/// conduit is not, and is left to whoever next touches the slot: the
/// 1→0 cleanup, the next open's quiesce, or a shutdown. The conduit is
/// published by this point, so all three can find it.
struct PostPublishGuard {
    cancel: Option<CancellationToken>,
    armed: bool,
}

impl Drop for PostPublishGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if let Some(cancel) = self.cancel.as_ref() {
            warn!("reconnect did not finish after publishing; stopping the poll task it started");
            cancel.cancel();
        }
    }
}

/// Records the pessimistic answer if a safety hook does not return.
///
/// The bookkeeping after `on_last_disconnect` decides, from what the
/// connection saw, whether the state landed. A hook that panics never
/// reaches it, and the honest answer for a hook that did not finish is
/// the same as for one whose commands failed: the state did not land.
/// Everything needed to say so is an atomic, so it can be said from
/// `Drop` — which the close and the slot cannot be, and which is why
/// those are left to the next open to sort out.
struct UnlandedStateGuard<'a> {
    owed: &'a AtomicU32,
    reconnecting: &'a AtomicBool,
    available: &'a AtomicBool,
    service_lifetime: bool,
    armed: bool,
}

impl Drop for UnlandedStateGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        warn!("last-disconnect hook did not return; assuming its state did not land");
        self.owed.fetch_add(1, Ordering::SeqCst);
        if self.service_lifetime {
            self.reconnecting.store(true, Ordering::SeqCst);
            self.available.store(false, Ordering::SeqCst);
        }
    }
}

/// Stops a `while_open` task that a dropped teardown would otherwise
/// leave detached.
///
/// The teardown takes the handle out of the lifecycle's state before
/// it joins, so from that point the local is the only way to reach the
/// task. A caller's future dropped at that join — a cancelled request
/// driving `reconnect_now`, a `shutdown` whose caller went away —
/// drops the handle, and dropping a handle detaches rather than stops:
/// a task that ignores its cancellation token then goes on issuing
/// requests on a conduit its owner has moved on from, with nothing
/// left that can reach it. No later lifecycle can, either — the state
/// it would look in is already empty.
///
/// Aborting is what `Drop` can do about that. Joining the abort is not,
/// so a task mid-request may still finish that request.
struct AbortDetachedGuard {
    handle: JoinHandle<()>,
    armed: bool,
}

impl Drop for AbortDetachedGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        warn!("a teardown was abandoned mid-join; aborting the poll task it took");
        self.handle.abort();
    }
}

/// Restores the "nothing will retry this" state if a manual reconnect
/// does not return.
///
/// `reconnect_now` sets `reconnecting` before the attempt and answers
/// for it afterwards. A panic in a service's hook skips that answer,
/// and left set with nobody to clear it the flag short-circuits every
/// later request on a retry nobody is going to make.
///
/// Whether anybody would is the supervisor question, not the mode
/// question — `LazyAcquire` never has one, and `ServiceLifetime` keeps
/// the mode flag set after `shutdown()` has taken its supervisor away.
/// That is what the returning path asks too; a `Drop` cannot take the
/// async mutex the handle lives behind, which is what the mirrored
/// flag is for.
#[cfg(feature = "test-util")]
struct ManualReconnectGuard<'a> {
    reconnecting: &'a AtomicBool,
    supervisor_live: &'a AtomicBool,
    armed: bool,
}

#[cfg(feature = "test-util")]
impl Drop for ManualReconnectGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if !self.supervisor_live.load(Ordering::SeqCst) {
            warn!("manual reconnect did not return; clearing the retry nobody would make");
            self.reconnecting.store(false, Ordering::SeqCst);
        }
    }
}

/// Refcounted multi-client lifecycle wrapper around a single duplex
/// transport.
///
/// Constructed once at service startup and shared across all device
/// types that need the same wire. Every device calls
/// [`SharedTransport::acquire`] to get a [`Session`]. In
/// `ServiceLifetime`, which every driver runs, [`start`](Self::start)
/// opens the conduit, runs [`Hooks::handshake`] and spawns
/// [`Hooks::while_open`], [`shutdown`](Self::shutdown) runs
/// [`Hooks::shutdown`] and closes it, and the 1→0 runs only
/// [`Hooks::on_last_disconnect`]. In `LazyAcquire` the 0→1 opens, and
/// the 1→0 cancels the while-open task, runs
/// [`Hooks::on_last_disconnect`] and closes.
pub struct SharedTransport<C: Codec> {
    factory: Arc<dyn TransportFactory>,
    codec: C,
    hooks: Hooks<C>,

    /// External session refcount. Incremented on every [`acquire`], decremented
    /// on every [`Session::close`] / [`Session::drop`]. The while-open task
    /// does NOT participate.
    ///
    /// [`acquire`]: SharedTransport::acquire
    /// [`Session::close`]: crate::Session::close
    /// [`Session::drop`]: crate::Session
    count: AtomicU32,
    /// `true` while the transport serves: from the publish of a conduit
    /// to the start of a teardown, and not while a reconnect is under
    /// way. Distinct from `count > 0`: a lazy connect in flight has
    /// `count == 1` but `available == false`, and a `ServiceLifetime`
    /// transport serves with `count == 0`.
    available: AtomicBool,
    /// `false` until [`SharedTransport::start`] succeeds, `true` from
    /// then on: [`SharedTransport::shutdown`] leaves it set, so a later
    /// `acquire` refuses and a later `start` cold-starts. Selects
    /// `LazyAcquire` or `ServiceLifetime`; see the module docs for the
    /// two modes' behaviour.
    service_lifetime: AtomicBool,
    /// `true` from a [`SharedTransport::shutdown`], whether or not a
    /// start had published, until a [`SharedTransport::start`] publishes
    /// again. [`SharedTransport::start_at_connect`] refuses while it is
    /// set, so a connect's start that reaches the lock after the
    /// service's shutdown opens nothing: a transport opened then would
    /// have no shutdown left to close it.
    retired: AtomicBool,
    /// `true` while a recovery is owed: from a wire failure the
    /// supervisor hears, or a `ServiceLifetime` 1→0 whose stop did not
    /// land, until a recovery is advertised or the lifecycle ends.
    /// Sessions that observe this short-circuit with
    /// [`TransportError::Reconnecting`] so callers don't drive requests
    /// against the dying transport.
    reconnecting: AtomicBool,
    /// `Some` while a conduit is published: from a lazy 0→1 open to its
    /// 1→0 close, or from a cold `start()` to `shutdown()`. Cloned out
    /// for every new [`Session`]. The cell layer ([`ConnectionCell`])
    /// lets the supervisor swap the inner `Arc<Connection<C>>`
    /// atomically so live `Session`s follow the swap on their next
    /// request — see [`session::ConnectionCell`].
    ///
    /// [`session::ConnectionCell`]: crate::session::ConnectionCell
    slot: Mutex<Option<ConnectionCell<C>>>,
    /// Serialises [`acquire`], `start`, `shutdown` and the inline /
    /// detached cleanup paths. Held across the entire 0→1 transition
    /// and the entire 1→0 transition; the fast path (acquire when
    /// `count > 0`) takes it just long enough to increment and read the
    /// slot.
    ///
    /// [`acquire`]: SharedTransport::acquire
    acquire_lock: Mutex<()>,
    /// When the last reconnect attempt started, from either entry
    /// point. The supervisor's cadence floor reads it; a manual
    /// attempt (`reconnect_now`, a `test-util` hook) stamps it without
    /// waiting on it. Keeping it here rather than local to the
    /// supervisor is what makes the first retry after a manual attempt
    /// observe the interval like every other one.
    last_attempt: Mutex<Option<Instant>>,
    /// Incurred when an `on_last_disconnect` did not land — a command
    /// failed on the wire (as on the dead or closed conduit a 1→0
    /// during a reconnect runs against), the hook answered
    /// [`StateAssertion::NotAsserted`], or it panicked — and by every
    /// assertion on a fresh conduit before its hook runs. The refcount
    /// alone cannot carry that: a new client can acquire before the
    /// next attempt reads it, and the obligation would be dropped on
    /// the floor with the mount still moving.
    ///
    /// Recorded in both modes; what discharges it differs. A reconnect
    /// pays it where a supervisor exists, the next 0→1 open where one
    /// does not, and a cold `start` either way — the handshake those
    /// run is not a substitute, because it is not the safety hook.
    /// Without any one of those replays, a session handed out while a
    /// debt stands is a session on a conduit whose safety state never
    /// reached the device.
    ///
    /// A sequence pair rather than a flag, because a payer cannot hold
    /// the cleanup out while it runs: it reads the incurred count,
    /// replays, and then records *that* count as paid. A cleanup whose
    /// own stop failed in between has already moved the incurred
    /// count past it, so its debt survives a payment that knew nothing
    /// about it. A flag could only be cleared, which loses it.
    /// Outstanding means the two differ.
    safety_debt_incurred: AtomicU32,
    safety_debt_paid: AtomicU32,
    while_open_state: Mutex<Option<(JoinHandle<()>, CancellationToken)>>,
    /// Reconnect-supervisor task handle + cancel token. `Some` between
    /// `start()` and `shutdown()` in `ServiceLifetime` mode; `None` in
    /// `LazyAcquire` mode (no supervisor exists).
    supervisor_state: Mutex<Option<(JoinHandle<()>, CancellationToken)>>,
    /// Whether [`supervisor_state`](Self::supervisor_state) holds a
    /// supervisor. Written only while that mutex is held, so it cannot
    /// drift from it, and read where the mutex cannot be taken: a sync
    /// `Drop` answering "is anything going to retry this?" on an
    /// unwind.
    supervisor_live: AtomicBool,
    /// Fired by [`Connection::request`] on every `TransportError` that
    /// came off the wire, and by a `ServiceLifetime` last-client cleanup
    /// whose stop did not land. The supervisor
    /// `tokio::select!`s between this and its periodic ticker.
    reconnect_signal: Arc<Notify>,
    /// Woken, every waiter at once, each time the transport publishes a
    /// conduit as serving: a cold start, a lazy 0→1 and a recovery the
    /// publish gate lets through. [`wait_until_serving`](Self::wait_until_serving)
    /// waits on it.
    serving: Notify,
    /// Period between reconnect attempts while in the `Reconnecting`
    /// state. Configurable per service via
    /// [`SharedTransport::set_reconnect_interval`]. Default
    /// [`DEFAULT_RECONNECT_INTERVAL`] = 5s.
    reconnect_interval: Mutex<Duration>,
    /// Serialises [`attempt_reconnect`](Self::attempt_reconnect) so
    /// the supervisor's periodic / signal-driven tick can't race
    /// `reconnect_now`, the `test-util` hook (or two concurrent
    /// `reconnect_now` callers). Without this both paths would call
    /// `attempt_reconnect` directly and could run overlapping
    /// `factory.open` → handshake → cell swap → `while_open` respawn
    /// sequences, producing extra `open()` calls and orphaned poll
    /// tasks. With the mutex, at most one attempt runs at a time;
    /// the second caller blocks, then runs its own attempt (rare
    /// redundant work, but never inconsistent state).
    attempt_reconnect_lock: Mutex<()>,
}

impl<C: Codec> SharedTransport<C> {
    /// Build the shared transport. Returns an [`Arc`] because every
    /// device handle stores one, plus the [`Session`]s the devices hold.
    pub fn new(factory: Arc<dyn TransportFactory>, codec: C, hooks: Hooks<C>) -> Arc<Self> {
        Arc::new(Self {
            factory,
            codec,
            hooks,
            count: AtomicU32::new(0),
            available: AtomicBool::new(false),
            service_lifetime: AtomicBool::new(false),
            retired: AtomicBool::new(false),
            reconnecting: AtomicBool::new(false),
            slot: Mutex::new(None),
            acquire_lock: Mutex::new(()),
            last_attempt: Mutex::new(None),
            safety_debt_incurred: AtomicU32::new(0),
            safety_debt_paid: AtomicU32::new(0),
            while_open_state: Mutex::new(None),
            supervisor_state: Mutex::new(None),
            supervisor_live: AtomicBool::new(false),
            reconnect_signal: Arc::new(Notify::new()),
            serving: Notify::new(),
            reconnect_interval: Mutex::new(DEFAULT_RECONNECT_INTERVAL),
            attempt_reconnect_lock: Mutex::new(()),
        })
    }

    /// Override the reconnect supervisor's periodic retry interval.
    /// Takes effect on the next supervisor wake-up — services that need
    /// a non-default cadence should call this before [`start`](Self::start).
    ///
    /// Clamped to [`MIN_RECONNECT_INTERVAL`] rather than taken
    /// literally. The interval is what bounds how often a failing
    /// transport may be reopened, and zero turns that bound off: a
    /// device that never comes back would have its port opened as fast
    /// as the factory can run, which is a busy loop against hardware
    /// rather than a retry cadence. A config that asks for zero gets
    /// the floor and a warning, not a spin.
    pub async fn set_reconnect_interval(&self, interval: Duration) {
        let interval = if interval < MIN_RECONNECT_INTERVAL {
            warn!(
                requested = ?interval,
                floor = ?MIN_RECONNECT_INTERVAL,
                "reconnect interval below the floor; using the floor"
            );
            MIN_RECONNECT_INTERVAL
        } else {
            interval
        };
        *self.reconnect_interval.lock().await = interval;
    }

    /// Returns `true` from a successful open to the start of a teardown
    /// or a reconnect.
    ///
    /// Cheap, non-blocking. A `true` from this method is a moment-in-time
    /// snapshot — by the time the caller acts on it the transport may
    /// have started teardown. Use [`acquire`](Self::acquire) to obtain
    /// a guarantee.
    pub fn is_available(&self) -> bool {
        self.available.load(Ordering::SeqCst)
    }

    /// Returns `true` while the reconnect supervisor is mid-recovery.
    /// Used by [`Session::request`] to short-circuit requests against
    /// a dying transport with [`TransportError::Reconnecting`].
    pub fn is_reconnecting(&self) -> bool {
        self.reconnecting.load(Ordering::SeqCst)
    }

    /// Returns `true` while a session's request goes on the wire rather
    /// than being refused: the transport is available, not reconnecting,
    /// and owes no safety stop — what [`Session::request`] checks. The
    /// flags alone can read healthy while a stop is owed, for as long
    /// as a publish takes to see the debt and withdraw itself, so this
    /// reads the debt too.
    ///
    /// Cheap, non-blocking, and a moment-in-time snapshot like
    /// [`is_available`](Self::is_available).
    pub fn is_serving(&self) -> bool {
        self.is_available() && !self.is_reconnecting() && !self.safety_debt_outstanding()
    }

    /// Resolves once [`is_serving`](Self::is_serving) reads `true`: at
    /// once on a serving transport, and otherwise at the publication
    /// that makes it serve — a cold [`start`](Self::start), a lazy 0→1
    /// [`acquire`](Self::acquire) or a recovery. A transport that never
    /// serves again never resolves it, so a caller selects it against
    /// whatever else ends its wait.
    ///
    /// Like `is_serving`, it says nothing about the moment after: the
    /// transport can be out of service again by the time the caller's
    /// request goes out.
    pub async fn wait_until_serving(&self) {
        loop {
            // Registered before the read: `notify_waiters` wakes every
            // `Notified` created before it, polled or not, so a
            // publication between the read and the wait still ends it.
            let published = self.serving.notified();
            if self.is_serving() {
                return;
            }
            published.await;
        }
    }

    /// Whether the transport is in `ServiceLifetime` mode: set once a
    /// [`start`](Self::start) publishes, and never cleared. Only there
    /// can [`shutdown`](Self::shutdown) have run, which is what lets
    /// [`Session::request`] tell a service going down from a
    /// `LazyAcquire` conduit that merely failed to reopen.
    ///
    /// [`start_at_connect`](Self::start_at_connect) reads it to run the
    /// start at a client's connect: `false` is a transport no start has
    /// published, and `true` one whose supervisor owns its recovery,
    /// which a fresh start would take away.
    pub fn is_service_lifetime(&self) -> bool {
        self.service_lifetime.load(Ordering::SeqCst)
    }

    /// Opt in to `ServiceLifetime` mode: open the port, run the
    /// handshake (which is the identity-probe checkpoint), and spawn
    /// the while-open task. The port stays open until
    /// [`shutdown`](Self::shutdown) is called, regardless of how many
    /// clients are connected.
    ///
    /// Intended call site: service startup, before the Alpaca HTTP
    /// listener binds, as every driver's `ServerBuilder::build()` does.
    /// A start that fails leaves the transport unstarted: the driver
    /// serves its device as not connected and runs
    /// [`start_at_connect`](Self::start_at_connect) at a client's
    /// connect.
    ///
    /// Idempotent on a serving transport: a second call that finds
    /// `service_lifetime` and `available` both set returns `Ok(())`
    /// immediately.
    ///
    /// **A cold start asserts the no-client safety state.** After the
    /// handshake and before the conduit is published,
    /// [`Hooks::on_last_disconnect`] runs on it — every time, not only
    /// when an earlier stop is recorded as missed. A driver does not
    /// get to assume the device it has just opened is idle: the
    /// instance that would have remembered an unlanded stop is gone
    /// across a reload, and the process itself is gone across a
    /// restart, while the device goes on doing whatever it was doing.
    /// The hook is stop-class by contract, so this is a halt and
    /// nothing more — tenet 3 permits that on a start path, and for a
    /// hook that does nothing it costs nothing. The promote branch
    /// does not do this: there the conduit is already live and may
    /// have a client on it.
    ///
    /// **Then the start's own work.** [`Hooks::on_cold_start`], when the
    /// driver sets one, runs next on the same unpublished conduit: what
    /// a start does that the no-client state does not. Nothing else
    /// runs it: not a promotion, an acquire, a reconnect, a release or
    /// a shutdown.
    ///
    /// A cold start publishes a *new* connection cell, so [`Session`]s
    /// handed out before it keep pointing at the old one and do not
    /// follow the conduit this call opens — their requests fail with
    /// the closed-conduit error until they are released and re-acquired.
    /// That is the same contract as after [`shutdown`](Self::shutdown),
    /// which likewise does not force-close live sessions. Only a
    /// reconnect swaps a conduit *within* the existing cell, which is
    /// what lets sessions survive one.
    ///
    /// # Errors
    ///
    /// Returns a [`SessionError`] if opening the transport or running
    /// the handshake hook fails, or if the safety state above or the
    /// cold-start hook's state did not reach the device. Refusing to start beats advertising a device
    /// whose safety state is unknown; the conduit is closed on the way
    /// out, so the port is free for whoever tries next.
    pub async fn start(self: &Arc<Self>) -> Result<(), SessionError<C::Error>> {
        let _guard = self.acquire_lock.lock().await;
        self.start_locked().await
    }

    /// Make the transport ready for a client's `Connected = true`: a
    /// [`start`](Self::start) on a transport no start has published,
    /// nothing on one whose start has, and a refusal while its
    /// supervisor recovers a lost link. A device calls it before it
    /// takes a session.
    ///
    /// The start at boot fails while the device is absent, so a connect
    /// runs it again; once the device is present, the transport serves
    /// as though the boot start had succeeded, its supervisor included.
    /// The check and the start run under one hold of the lock every
    /// start takes, so a connect that waited on another's start reads
    /// the mode that start left. A transport that has started is never
    /// started again here: its supervisor owns the recovery of a lost
    /// link, and a fresh start would take the supervisor away and,
    /// failing, leave nothing to retry. While that recovery runs the
    /// connect is refused, as [the request gate](Session::request)
    /// refuses a session's requests, so a `Connected = true` that
    /// succeeds is one that `Connected` reads back as true.
    ///
    /// After a [`shutdown`](Self::shutdown) it opens nothing, whether or
    /// not a start had published. A caller that runs it in a task of its
    /// own, so that a client hanging up does not drop the start, can
    /// reach the lock after the service's shutdown has taken and released
    /// it; a start then would open a transport no shutdown is left to
    /// close. Whichever of the two takes the lock first, the transport
    /// ends closed.
    ///
    /// # Errors
    ///
    /// The start's own [`SessionError`] when it fails, the transport
    /// staying unstarted for the next connect;
    /// [`TransportError::Reconnecting`] while the supervisor recovers
    /// the link; and the I/O error "transport has been shut down" after
    /// a shutdown.
    pub async fn start_at_connect(self: &Arc<Self>) -> Result<(), SessionError<C::Error>> {
        let _guard = self.acquire_lock.lock().await;
        if self.retired.load(Ordering::SeqCst) {
            return Err(SessionError::Transport(TransportError::Io(
                io::Error::other("transport has been shut down"),
            )));
        }
        if !self.service_lifetime.load(Ordering::SeqCst) {
            return self.start_locked().await;
        }
        if self.reconnecting.load(Ordering::SeqCst) {
            return Err(SessionError::Transport(TransportError::Reconnecting));
        }
        Ok(())
    }

    /// [`start`](Self::start)'s body. The caller holds `acquire_lock`.
    async fn start_locked(self: &Arc<Self>) -> Result<(), SessionError<C::Error>> {
        if self.service_lifetime.load(Ordering::SeqCst) && self.available.load(Ordering::SeqCst) {
            // Already in ServiceLifetime mode with an open transport
            // — idempotent.
            return Ok(());
        }

        if self.available.load(Ordering::SeqCst) {
            // A client already opened the transport lazily via
            // `acquire()` before `start()` was called. Promote the
            // existing transport to ServiceLifetime mode in place —
            // the slot is populated, while_open is running, the
            // handshake already ran. No I/O needed; just flip the flag
            // so the next 1→0 transition keeps the port open instead
            // of tearing it down. The lazy `acquire()` cold-start
            // path already attaches the reconnect signal to the
            // Connection it published, so spawning the supervisor
            // here wires up listener+notifier correctly.
            // Supervisor first, mode second. The other order leaves an
            // `.await` between claiming `ServiceLifetime` and having
            // anything to recover a wire failure: a start dropped
            // there would leave both flags set with no supervisor, and
            // the *next* `start()` would read those flags as "already
            // started" and return without fixing it. This way a drop
            // leaves the transport lazy, which is the state it was in
            // and which a later promotion can still repair.
            //
            // Registration is itself atomic — `spawn_supervisor` holds
            // the state lock across the spawn and the assignment — so
            // there is no window where a supervisor exists unowned.
            self.spawn_supervisor().await;
            self.service_lifetime.store(true, Ordering::SeqCst);
            self.retired.store(false, Ordering::SeqCst);
            return Ok(());
        }

        // Cold start covers both first-ever start and start-after-shutdown.
        // Falls through to the open / handshake / publish sequence below.

        // Cold start: open the transport, run the handshake, spawn
        // while_open + supervisor. Structurally identical to the 0→1
        // path inside `acquire()` but the refcount stays at 0 — the
        // service holds the transport open via the `service_lifetime`
        // flag, not via a refcount slot.
        //
        // Armed before the quiesce, not after it. The quiesce is what
        // takes the supervisor away, and it awaits while doing so — so
        // a start dropped inside it has already lost the retry owner
        // while `reconnecting` may still be set, which is the state
        // that strands every live session on a retry nobody will make.
        // The next one is not spawned until the publish, so this covers
        // the whole span where nothing would retry a failure.
        let mut cold_start = ColdStartGuard {
            reconnecting: &self.reconnecting,
            available: &self.available,
            armed: true,
        };

        // Drop any reconnect notification still pending. There is no
        // live conduit at this point, so nothing pending can be about
        // one: it was raised by a previous lifecycle's teardown, or by
        // an earlier start whose handshake or safety replay failed on
        // the wire and left before any supervisor existed to hear it.
        // Inherited, it makes the supervisor spawned below tear down
        // the conduit this call is about to open. Not done on the
        // promote branch above, where the conduit *is* live and a
        // pending wake is about it.
        //
        // Release first, then drain: closing the inherited conduit can
        // itself raise a notification, and that one is as stale as the
        // rest.
        self.release_any_held_conduit().await;

        self.drop_pending_reconnect_signal("left by an earlier lifecycle");
        let raw_transport = self.factory.open().await.map_err(SessionError::Transport)?;
        let connection = Arc::new(
            Connection::new(raw_transport, self.codec.clone())
                .with_reconnect_signal(self.reconnect_signal.clone()),
        );

        (self.hooks.handshake)(&connection)
            .await
            .map_err(SessionError::Codec)?;

        self.drop_pending_reconnect_signal("tolerated by the handshake");

        // Assert the no-client state on the conduit before anyone can
        // reach it. Unconditional, not gated on a debt: the debt is
        // this instance's memory of a stop that did not land, and the
        // case this covers is the one where that memory does not exist
        // — a reload builds a new `SharedTransport`, and a process
        // restart does not even keep the process. The mount on the
        // other end remembers what it was doing regardless, so a start
        // that assumes it is idle is a start that can serve clients a
        // moving mount.
        //
        // The refcount is zero here by construction — a cold start
        // publishes nothing until below — so this is the same
        // no-client state the reconnect path re-asserts on a fresh
        // conduit, arrived at from the other direction. Paying any
        // standing debt falls out of it: the hook is the same one,
        // run on a conduit no client has commanded on.
        //
        // Stop-class only, which is the hook's own contract, so tenet
        // 3 permits it on a start path. For every hook in the
        // workspace but the mount's it puts nothing on the wire at
        // all.
        self.assert_no_client_state(&connection, "on a cold start")
            .await?;

        // Then what a start does beyond the no-client state, on the same
        // unpublished conduit. A start's alone: no promotion, acquire,
        // reconnect or release runs it.
        self.assert_cold_start_state(&connection).await?;

        // Build the while_open future BEFORE publishing so a panic in
        // the closure body doesn't leave the slot populated. Mirrors
        // the same precaution in `acquire()`.
        let while_open_pending = self.hooks.while_open.as_ref().map(|while_open_fn| {
            let cancel = CancellationToken::new();
            let ctx = WhileOpen::new(connection.clone(), cancel.clone());
            let fut = while_open_fn(ctx);
            (fut, cancel)
        });

        // Both locks first, in the order the teardown paths take them,
        // so the publish itself runs without yielding. An `.await`
        // between the stores is a point this task can be dropped at,
        // and a drop there would leave the transport advertising a
        // conduit with no poll task watching it. Same reasoning as the
        // lazy 0→1 publish.
        let mut while_open_slot = self.while_open_state.lock().await;
        let mut conduit_slot = self.slot.lock().await;

        let cell: ConnectionCell<C> = Arc::new(RwLock::new(connection));
        *conduit_slot = Some(cell);
        self.available.store(true, Ordering::SeqCst);
        self.reconnecting.store(false, Ordering::SeqCst);
        self.service_lifetime.store(true, Ordering::SeqCst);
        self.retired.store(false, Ordering::SeqCst);
        self.serving.notify_waiters();

        if let Some((fut, cancel)) = while_open_pending {
            let handle = tokio::spawn(fut);
            *while_open_slot = Some((handle, cancel));
        }
        drop(conduit_slot);
        drop(while_open_slot);

        // Spawn the reconnect supervisor. Owns transient transport-loss
        // recovery for the lifetime of the ServiceLifetime cycle;
        // cancelled by `shutdown()`.
        self.spawn_supervisor().await;
        cold_start.armed = false;

        Ok(())
    }

    /// Take the supervisor out, clearing the flag that mirrors it
    /// under the same mutex. Cancelling and joining what comes back is
    /// the caller's business — this only unregisters it.
    async fn take_supervisor(&self) -> Option<(JoinHandle<()>, CancellationToken)> {
        let mut sup = self.supervisor_state.lock().await;
        // Cleared before the take rather than after it, so the pair is
        // never "no supervisor live" while the state still holds one.
        // A reader catching the other order — the flag already false
        // with the handle still in place — reads the state this call
        // is in the middle of producing, which is the safe way round.
        self.supervisor_live.store(false, Ordering::SeqCst);
        sup.take()
    }

    /// Spawn the reconnect supervisor. Idempotent: a supervisor task
    /// already registered is cancelled and replaced. No caller leaves
    /// one there — a cold start has taken it, and the lazy transport a
    /// promotion starts from never had one — so this only keeps a
    /// second supervisor from leaking.
    async fn spawn_supervisor(self: &Arc<Self>) {
        let mut sup = self.supervisor_state.lock().await;
        if let Some((mut old_handle, old_cancel)) = sup.take() {
            old_cancel.cancel();
            if tokio::time::timeout(WHILE_OPEN_TEARDOWN_TIMEOUT, &mut old_handle)
                .await
                .is_err()
            {
                // A supervisor loop that ignores its cancellation token
                // would leak indefinitely (and potentially fight a
                // replacement spawned right after). Abort and warn so
                // operators see the misbehaving hook in logs.
                old_handle.abort();
                warn!(
                    timeout = ?WHILE_OPEN_TEARDOWN_TIMEOUT,
                    "previous supervisor task did not respond to cancellation; aborted"
                );
            }
        }
        let cancel = CancellationToken::new();
        let cancel_for_task = cancel.clone();
        let st_for_task = Arc::clone(self);
        let handle = tokio::spawn(async move {
            st_for_task.supervisor_loop(cancel_for_task).await;
        });
        // Set before the registration, for the same reason the take
        // clears before its own: a reader catching the flag true a
        // moment early leaves `reconnecting` for a supervisor that is
        // about to exist, where the other order would clear it for one
        // that already does.
        self.supervisor_live.store(true, Ordering::SeqCst);
        *sup = Some((handle, cancel));
    }

    /// Drop a pending reconnect notification, if there is one.
    ///
    /// Two callers, and both are about a wake that is not evidence the
    /// conduit in hand is bad. Before a cold open there is no live
    /// conduit at all, so anything pending was raised by a previous
    /// lifecycle. After a handshake, a hook is allowed to treat a probe
    /// as optional and ignore its error — but the request still fired
    /// the signal, and left armed that permit is spent the moment a
    /// supervisor exists, tearing down the conduit the handshake just
    /// accepted. Every open path needs it for that reason, not only the
    /// reconnect.
    ///
    /// Scoped tightly on purpose: `enable()` registers the future as a
    /// waiter when nothing is pending, and one left alive would catch a
    /// later notification meant for the supervisor.
    fn drop_pending_reconnect_signal(&self, reason: &'static str) {
        let pending = self.reconnect_signal.notified();
        tokio::pin!(pending);
        if pending.as_mut().enable() {
            debug!(reason, "dropped a reconnect notification");
        }
    }

    /// Cancel the while-open task and wait for it, bounded. `context`
    /// names the caller in the warning a task that ignores its
    /// cancellation earns, since its callers — replacing a conduit,
    /// abandoning a replacement, opening over one left behind, the
    /// shutdown and the lazy 1→0 — are told apart only by that.
    async fn cancel_while_open(&self, context: &'static str) {
        let while_open = self.while_open_state.lock().await.take();
        let Some((handle, cancel)) = while_open else {
            return;
        };
        cancel.cancel();
        // Held from here on, so an abandoned teardown does not leave
        // the task it took out of the lifecycle's state running.
        let mut task = AbortDetachedGuard {
            handle,
            armed: true,
        };
        match tokio::time::timeout(WHILE_OPEN_TEARDOWN_TIMEOUT, &mut task.handle).await {
            Ok(Ok(())) => {}
            Ok(Err(join_err)) => {
                warn!(
                    error = %join_err,
                    context,
                    "while_open task panicked or was cancelled before its teardown"
                );
            }
            Err(_) => {
                // A stubborn task that ignores the cancellation token
                // would keep firing requests against a conduit its
                // owner has moved on from. Abort it rather than let
                // one misbehaving hook outlive what it was watching.
                task.handle.abort();
                // `abort()` only asks, and every caller here goes on
                // to take the command lock — so a task still
                // finishing a poll would interleave its request with
                // whatever the caller does next.
                let _ = (&mut task.handle).await;
                warn!(
                    timeout = ?WHILE_OPEN_TEARDOWN_TIMEOUT,
                    context,
                    "while_open task did not respond to cancellation; aborted"
                );
            }
        }
        task.armed = false;
    }

    /// Quiesce whatever the previous lifecycle left running, before
    /// opening another conduit.
    ///
    /// A cold open assumes the slot is empty, and usually it is —
    /// teardown empties it. It is not after a cleanup that ended
    /// early: a `ServiceLifetime` 1→0 whose safety stop did not land
    /// leaves the conduit open by design and only marks the transport
    /// unavailable, and a hook that panics leaves the slot populated
    /// from either mode. Opening on top of that asks the factory for a
    /// port this process still holds, which on Windows is the
    /// `Access is denied` this crate exists to avoid, and orphans the
    /// poll task watching the old conduit.
    ///
    /// The supervisor is part of that. `start()`'s cold path also runs
    /// with `service_lifetime` still true and `available` false, which
    /// is the state a failed last-disconnect stop leaves — and there
    /// the supervisor is alive and may be mid-attempt. Two opens would
    /// then race for the same port, one of them refused, and the older
    /// attempt could publish over the lifecycle this one is building.
    ///
    /// So the invariant is the open's, not the teardown's: never ask
    /// for a conduit while still holding one, or while anything else
    /// is still trying to replace it.
    async fn release_any_held_conduit(&self) {
        let supervisor = self.take_supervisor().await;
        if let Some((mut handle, cancel)) = supervisor {
            cancel.cancel();
            if tokio::time::timeout(WHILE_OPEN_TEARDOWN_TIMEOUT, &mut handle)
                .await
                .is_err()
            {
                handle.abort();
                // `abort()` only asks. Waiting is the point here: a
                // supervisor still inside an attempt is holding, or
                // about to open, the very port this open is for.
                let _ = handle.await;
                warn!(
                    timeout = ?WHILE_OPEN_TEARDOWN_TIMEOUT,
                    "supervisor did not respond to cancellation before a fresh open; aborted"
                );
            }
        }

        self.cancel_while_open("opening over a conduit left behind")
            .await;

        // The cadence clock belongs to the supervisor just cancelled,
        // not to whichever one this open is about to spawn. Left
        // standing — a failed `reconnect_now()` stamps it even when
        // there was no slot to reconnect — the new supervisor would
        // treat the first real failure of the new lifecycle as part of
        // that old attempt and hold off recovery for the rest of the
        // interval.
        *self.last_attempt.lock().await = None;

        let cell = self.slot.lock().await.take();
        if let Some(cell) = cell {
            debug!("releasing a conduit left behind before opening another");
            cell.read().await.close().await;
        }
    }

    /// Advertise a recovered transport, unless a stop is owed.
    ///
    /// The last thing between a successful attempt and clients being
    /// let back in. [`commit_replacement`](Self::commit_replacement)
    /// already reads the debt, but it reads it *inside* the attempt,
    /// and a 1→0 can land in the gap between that read and this
    /// publish — `attempt_reconnect` does not hold `acquire_lock`, and
    /// cannot, because `shutdown` holds it while joining the
    /// supervisor that runs the attempt. Such a cleanup records the
    /// debt and takes the transport out of service, and publishing
    /// over the top of it would hand the next client a conduit to a
    /// device whose stop never landed.
    ///
    /// Returns whether it published. A refusal leaves `reconnecting`
    /// as the attempt found it — set — so the supervisor comes back
    /// round and replays the stop before anything is advertised.
    fn publish_recovery(&self) -> bool {
        if self.safety_debt_outstanding() {
            warn!(
                "a safety stop came due while the transport was recovering; \
                 not advertising it as recovered"
            );
            return false;
        }
        // Order matters: `Session::request` reads `reconnecting` and
        // then `available`, so clearing the first while the second is
        // still false gives a racing request the terminal shutdown
        // error — for a reconnect that just succeeded. Published this
        // way round, the worst it sees is `Reconnecting`, which is
        // transient and retryable.
        self.available.store(true, Ordering::SeqCst);
        self.reconnecting.store(false, Ordering::SeqCst);

        // The check above is not atomic with those stores, and no lock
        // can make it so: `shutdown` waits on the supervisor while
        // holding `acquire_lock`, so taking that lock here would stall
        // every shutdown that coincides with a publish for the whole
        // teardown timeout. A 1→0 cleanup landing in the gap records
        // the debt and takes the transport out of service, and the
        // stores above would then be written straight over the top of
        // it.
        //
        // So read it once more and undo the publication if it moved.
        // This is sound because of an ordering the cleanup guarantees:
        // it increments the debt *before* it touches either flag, all
        // `SeqCst`. A cleanup whose flag writes this method overwrote
        // therefore incremented before those writes, hence before this
        // read — so every overwrite this could have caused is one this
        // sees.
        //
        // Back to exactly what the early return leaves, and in the
        // reverse order of the publish, so a request racing the undo
        // sees `Reconnecting` rather than the terminal error.
        if self.safety_debt_outstanding() {
            self.reconnecting.store(true, Ordering::SeqCst);
            self.available.store(false, Ordering::SeqCst);
            warn!(
                "a safety stop came due as the transport was being advertised \
                 as recovered; withdrawing it"
            );
            return false;
        }
        self.serving.notify_waiters();
        true
    }

    /// Whether a safety stop recorded as missed has yet to be replayed
    /// onto a live conduit.
    ///
    /// This is the authority on whether the device may be commanded,
    /// and [`Session::request`](crate::Session::request) reads it
    /// directly rather than trusting `available`/`reconnecting` to
    /// agree with it. Those two are a *publication* of this fact,
    /// written by whoever finishes last; this is the fact.
    pub(crate) fn safety_debt_outstanding(&self) -> bool {
        self.safety_debt_incurred.load(Ordering::SeqCst)
            != self.safety_debt_paid.load(Ordering::SeqCst)
    }

    /// Pay a safety stop an earlier cleanup could not land, on a
    /// conduit that has just handshaken and is not yet published.
    ///
    /// Used by the lazy 0→1 open, which is a chance to discharge the
    /// debt and, while no reconnect is running, the only one that path
    /// gets. A cold `start` does not go through here — it asserts the
    /// state whether or not a debt stands, see
    /// [`assert_no_client_state`](Self::assert_no_client_state). The
    /// reconnect keeps its own replay: it also fires on a zero
    /// refcount, and it verifies across the whole attempt rather than
    /// around this one call.
    ///
    /// # Errors
    ///
    /// Returns a [`SessionError`] when the replay did not reach the
    /// device. The conduit is closed and the debt left standing — the
    /// caller must abandon this conduit rather than expose one whose
    /// safety state is still unknown.
    async fn discharge_owed_state(
        &self,
        connection: &Connection<C>,
    ) -> Result<(), SessionError<C::Error>> {
        if !self.safety_debt_outstanding() {
            return Ok(());
        }
        self.assert_no_client_state(
            connection,
            "to discharge one owed from an earlier lifecycle",
        )
        .await
    }

    /// Run the stop-class last-disconnect hook on a conduit that has
    /// just handshaken and is not yet published, and record that any
    /// standing debt is paid.
    ///
    /// `context` says why, for the log line; the callers are the debt
    /// discharge above and the cold `start`.
    ///
    /// Safe whatever the refcount says: a client cannot have commanded
    /// anything on a conduit that has not been published, so the state
    /// this asserts cannot be one a client is driving away from. That
    /// is what lets a cold start assert it unconditionally — the
    /// refcount is zero there in any case, but the guarantee does not
    /// rest on reading it.
    ///
    /// Two things can go wrong and they are read two different ways.
    /// A command that never completed on the wire bumped the
    /// connection's failure counter, which this compares across the
    /// hook. A command the device *answered* completes whatever the
    /// answer was, so that counter stays clean — the hook is the only
    /// witness, and says so by returning
    /// [`StateAssertion::NotAsserted`]. Either answer means the same
    /// thing to this method: the safety state is not known to hold.
    /// Neither says why, and this does not ask; a hook reports the
    /// concrete error where it sees it.
    ///
    /// # Errors
    ///
    /// Returns a [`SessionError`] when the state did not reach the
    /// device, or reached it and was not asserted anyway. The conduit
    /// is closed and the debt left standing — the caller must abandon
    /// this conduit rather than expose one whose safety state is still
    /// unknown, and whoever opens the next one owes the assertion this
    /// one could not make.
    async fn assert_no_client_state(
        &self,
        connection: &Connection<C>,
        context: &str,
    ) -> Result<(), SessionError<C::Error>> {
        // Owed until proven landed, the way the reconnect replay does
        // it. Incurring *before* the hook rather than reading the
        // count is what leaves a record when this does not return
        // cleanly, and a cold start is where that matters most: its
        // failure path has nothing else to write to. `start()` sets
        // `service_lifetime` only after the publish, so a first cold
        // start that fails here leaves the transport lazy — and a
        // caller that handles the error and calls `acquire()` would
        // otherwise take the 0→1 path, find nothing outstanding, and
        // hand out a session on a conduit whose safety state was
        // never asserted. With the debt standing, that open replays
        // it or fails.
        //
        // It covers an unwind too: a hook that panics takes the rest
        // of this method with it, and the honest answer for a stop
        // that did not finish is the same as for one whose commands
        // failed.
        let paying = self
            .safety_debt_incurred
            .fetch_add(1, Ordering::SeqCst)
            .saturating_add(1);

        debug!(
            context,
            "asserting the last-disconnect state on the fresh conduit"
        );
        let before = connection.wire_failures();
        let verdict = (self.hooks.on_last_disconnect)(connection).await;
        // Two ways to miss, and they are not the same failure. The
        // counter catches a command that never reached the device; the
        // verdict catches one that did, and left the state unasserted
        // anyway — which the counter cannot see, because such a
        // request completed. Naming them apart is what an operator
        // reads at 3am: one says the link is gone, the other says the
        // device is there and answering.
        //
        // What the second may say is bounded by what is known here,
        // and that is only the counter: no request failed on the wire.
        // Not that the device answered — a hook may return
        // `NotAsserted` having issued nothing at all — and not which
        // failure it was, since a refusal, an undecodable reply and a
        // device that is not the expected one arrive identically. The
        // hook is where the concrete error is known, and where it is
        // logged; this points there rather than guessing.
        let reason = if connection.wire_failures() != before {
            Some("the last-disconnect state did not land on the fresh conduit")
        } else if !verdict.is_asserted() {
            Some(
                "the last-disconnect state was not asserted on the fresh conduit \
                 and no request failed on the wire; see the hook's own log for the cause",
            )
        } else {
            None
        };
        if let Some(reason) = reason {
            connection.close().await;
            return Err(SessionError::Transport(TransportError::Io(
                io::Error::other(reason),
            )));
        }

        self.safety_debt_paid.fetch_max(paying, Ordering::SeqCst);
        Ok(())
    }

    /// Run the driver's cold-start hook, if it has one, on a conduit
    /// that has just handshaken, has had the no-client state asserted,
    /// and is not yet published.
    ///
    /// Read the two ways [`Self::assert_no_client_state`] reads its
    /// hook, and worded the same with "the cold-start state". Unlike it,
    /// this records no debt: the debt is the no-client state's, which
    /// the assertion before this has paid or left owed, and a start that
    /// fails here publishes nothing.
    ///
    /// # Errors
    ///
    /// Returns a [`SessionError`] when a command of the hook failed on
    /// the wire or its verdict is [`StateAssertion::NotAsserted`]. The
    /// conduit is closed.
    async fn assert_cold_start_state(
        &self,
        connection: &Connection<C>,
    ) -> Result<(), SessionError<C::Error>> {
        let Some(on_cold_start) = self.hooks.on_cold_start.as_ref() else {
            return Ok(());
        };
        debug!("asserting the cold-start state on the fresh conduit");
        let before = connection.wire_failures();
        let verdict = on_cold_start(connection).await;
        let reason = if connection.wire_failures() != before {
            Some("the cold-start state did not land on the fresh conduit")
        } else if !verdict.is_asserted() {
            Some(
                "the cold-start state was not asserted on the fresh conduit \
                 and no request failed on the wire; see the hook's own log for the cause",
            )
        } else {
            None
        };
        if let Some(reason) = reason {
            connection.close().await;
            return Err(SessionError::Transport(TransportError::Io(
                io::Error::other(reason),
            )));
        }
        Ok(())
    }

    /// Hold off until at least `interval` has passed since the last
    /// attempt from *either* entry point, re-reading the timestamp each
    /// time round rather than sleeping once against a snapshot: a
    /// `reconnect_now()` can stamp it while this sleep is in progress,
    /// and the guarantee is one attempt per interval, not one sleep.
    ///
    /// Returns `false` if cancelled while waiting.
    async fn wait_out_cadence(&self, interval: Duration, cancel: &CancellationToken) -> bool {
        loop {
            let Some(previous) = *self.last_attempt.lock().await else {
                return true;
            };
            let waited = previous.elapsed();
            if waited >= interval {
                return true;
            }
            tokio::select! {
                () = cancel.cancelled() => return false,
                () = tokio::time::sleep(interval.saturating_sub(waited)) => {}
            }
        }
    }

    /// Supervisor body. Waits on the reconnect signal or the periodic
    /// ticker; on wake, attempts a reconnect if the transport is in the
    /// `Reconnecting` state. Loops until cancelled by `shutdown()`.
    ///
    /// At most one attempt per `reconnect_interval`, however the wake
    /// arrived — see the floor below for why the signal alone is not a
    /// safe trigger.
    ///
    /// An outage is logged once, however long it lasts ([`Outage`]): a
    /// warning at its first failed attempt, `debug!` for each later one,
    /// and an `info!` when the link comes back after that warning.
    async fn supervisor_loop(self: Arc<Self>, cancel: CancellationToken) {
        let mut outage = Outage::default();
        loop {
            let interval = *self.reconnect_interval.lock().await;

            let mut signaled = false;
            tokio::select! {
                () = cancel.cancelled() => break,
                () = self.reconnect_signal.notified() => {
                    signaled = true;
                }
                () = tokio::time::sleep(interval) => {}
            }

            if signaled {
                // Either a connection observed a transport error, or a
                // 1→0 cleanup recorded a stop the device answered
                // without asserting — that one completes on the wire,
                // so it raises the signal itself rather than through
                // `request`. Flip into Reconnecting (clients
                // short-circuit immediately) and attempt recovery.
                self.reconnecting.store(true, Ordering::SeqCst);
                self.available.store(false, Ordering::SeqCst);
            }

            if !self.reconnecting.load(Ordering::SeqCst) {
                continue;
            }

            // Floor between attempts. An attempt raises the signal from
            // inside itself whenever one of its own requests fails on
            // the wire — the handshake's, or the no-client safety
            // replay's. `Notify::notify_one` keeps that permit, so the
            // next `notified()` returns at once and the loop starts
            // another attempt with no delay at all: a stop command that
            // keeps failing on a freshly handshaken link would cycle
            // the port as fast as it can be opened, which on Windows is
            // the pathology this crate's retry ladder exists to ride
            // out. The `retry_in` the failure arm logs is only true
            // with this floor in place.
            if !self.wait_out_cadence(interval, &cancel).await {
                break;
            }

            // Re-read after the wait: the state that justified this
            // attempt is from before it, and a `reconnect_now()` can
            // have recovered the transport in the meantime. Attempting
            // anyway would close the connection that call just
            // published and open another for nothing.
            if !self.reconnecting.load(Ordering::SeqCst) {
                continue;
            }

            // Run the attempt as a task rather than inline. It awaits
            // the service's own handshake and safety hooks, and a
            // panic inside either would unwind this loop — the one
            // task that retries — leaving `reconnecting` set with
            // nothing left to clear it. As a task the panic comes back
            // as a join error, the same way a panicking `while_open`
            // task already does, and the attempt is simply a failed
            // one. `reconnect_now` keeps propagating its own: there
            // the caller asked, and sees it.
            let attempting = Arc::clone(&self);
            let mut attempt = tokio::spawn(async move { attempting.attempt_reconnect().await });
            let joined = tokio::select! {
                joined = &mut attempt => joined,
                () = cancel.cancelled() => {
                    // Dropping a `JoinHandle` does not stop the task.
                    // `shutdown()` is waiting on this loop's own join
                    // and gives it a bounded time, so an attempt left
                    // running would go on holding the port it just
                    // opened — and could publish into a lifecycle that
                    // is already gone. Abort, then wait for it to
                    // actually be gone before leaving.
                    attempt.abort();
                    let _ = attempt.await;
                    break;
                }
            };
            let outcome = match joined {
                Ok(result) => result,
                Err(join_err) => {
                    warn!(
                        error = %join_err,
                        "reconnect attempt panicked; treating it as a failed attempt"
                    );
                    Err(SessionError::Transport(TransportError::Io(
                        io::Error::other("reconnect attempt panicked"),
                    )))
                }
            };

            match outcome {
                Ok(()) => {
                    if self.publish_recovery() {
                        if let Some(failed_attempts) = outage.recovered() {
                            info!(failed_attempts, "transport link recovered");
                        } else {
                            debug!("transport reconnected successfully");
                        }
                    } else {
                        // `reconnecting` is still set, so the next turn
                        // round this loop attempts again and replays
                        // the stop that came due.
                        debug!("recovery withheld; a stop is owed on the fresh conduit");
                    }
                }
                Err(e) => {
                    let failed_attempts = outage.attempt_failed();
                    if failed_attempts == 1 {
                        warn!(
                            error = %e,
                            retry_in = ?interval,
                            "transport reconnect attempt failed; will retry, and log further \
                             failures at debug until the link recovers"
                        );
                    } else {
                        debug!(
                            error = %e,
                            retry_in = ?interval,
                            failed_attempts,
                            "transport reconnect attempt failed; will retry"
                        );
                    }
                }
            }
        }
    }

    /// Run one reconnect attempt: quiesce and close the connection
    /// being replaced, open a fresh transport, run the handshake
    /// against it, swap it into the slot's [`ConnectionCell`], and
    /// respawn `while_open` against the new connection. Live sessions
    /// resume on the new transport on their next `request()` call.
    ///
    /// The old connection is closed **before** the new one is opened.
    /// That order matters for an exclusive conduit: a Windows COM port
    /// refuses a second `CreateFile` while the process still holds the
    /// first handle, so opening first means the open that would have
    /// released the old handle is the one that fails — and the
    /// transport never recovers, however many times the supervisor
    /// retries. Nothing is lost by closing early: `attempt_reconnect`
    /// only runs on a transport already marked unavailable, and live
    /// sessions short-circuit on [`TransportError::Reconnecting`]
    /// before they reach the connection.
    ///
    /// Serialised via [`attempt_reconnect_lock`](Self::attempt_reconnect_lock):
    /// the supervisor loop and `reconnect_now()` both go through this
    /// method, and the lock prevents them from running
    /// `factory.open` / handshake / cell swap concurrently. A second
    /// caller blocks until the first completes (typically tens of
    /// milliseconds; longer if `factory.open` is slow on the
    /// platform), then runs its own attempt against the now-fresh
    /// state — wasteful in the rare collision case, but never
    /// inconsistent.
    async fn attempt_reconnect(self: &Arc<Self>) -> Result<(), SessionError<C::Error>> {
        let _attempt_guard = self.attempt_reconnect_lock.lock().await;

        // Stamped here rather than in the supervisor so a manual
        // `reconnect_now()` feeds the cadence floor too: otherwise the
        // supervisor's first retry after one — which a failed replay
        // signals for immediately — would start with no delay.
        *self.last_attempt.lock().await = Some(Instant::now());

        // Whether this is a no-client reconnect is settled here, not at
        // the replay below. Read there, a first client arriving
        // mid-attempt would make it false and the fresh conduit would
        // be advertised without the no-client state ever being
        // re-asserted — and that client could then command a mount
        // whose halt was never replayed. Deciding it up front is safe
        // for the same reason the replay itself is: a client that
        // arrives during an attempt cannot command anything until the
        // attempt returns.
        let started_with_no_client = self.count.load(Ordering::SeqCst) == 0;

        // Cancel the old while_open task first: it holds its own
        // `Arc<Connection<C>>` and may be mid-request on the dying
        // transport, so it has to be gone before the close below can
        // take the command lock, and before its poll iterations could
        // race the cell swap.
        self.cancel_while_open("replacing a conduit").await;

        // Clone the cell `Arc` out under the slot mutex and drop the
        // guard before awaiting the cell's `RwLock`, so the slot lock
        // isn't held across the cell await (avoids needless contention
        // and removes a fragile lock-ordering between `slot` and the
        // cell). Read here rather than after the open so the conduit
        // can be released first.
        let cell = self
            .slot
            .lock()
            .await
            .as_ref()
            .map(Arc::clone)
            .ok_or_else(|| {
                SessionError::Transport(TransportError::Io(io::Error::other(
                    "slot empty during reconnect attempt",
                )))
            })?;

        // Release the conduit the replacement is about to ask for. An
        // aborted while_open task or a live `Session` can still hold an
        // `Arc` to this connection, so dropping the cell's reference
        // would not be enough — see `Connection::close`.
        cell.read().await.close().await;

        let raw_transport = self.factory.open().await.map_err(SessionError::Transport)?;
        let new_conn = Arc::new(
            Connection::new(raw_transport, self.codec.clone())
                .with_reconnect_signal(self.reconnect_signal.clone()),
        );

        // Run the handshake against the fresh connection in isolation —
        // it owns its own command lock; no contention with live sessions
        // (which are still pointing at the old, closed cell value).
        (self.hooks.handshake)(&new_conn)
            .await
            .map_err(SessionError::Codec)?;

        // Everything this conduit carries from here on has to land for
        // the attempt to count as a recovery — see the check at the end
        // of this method. Snapshotted after the handshake rather than
        // from zero so a handshake that tolerates a failed probe of its
        // own is not held against it.
        let failures_at_handshake = new_conn.wire_failures();

        // Drained here rather than later so a failure in the replay or
        // the poll task still gets its wake.
        self.drop_pending_reconnect_signal("tolerated by the handshake");

        // Build the while-open future BEFORE publishing, for the same
        // reason the lazy 0→1 path does: the closure is user-supplied
        // and can panic, and a panic after the publish would leave the
        // replacement installed in the slot with no poll task watching
        // it.
        //
        // Caught rather than propagated, so this one failure mode
        // closes the replacement conduit explicitly instead of leaving
        // it to a drop — which on Windows is not a release.
        //
        // That is all it covers, and the boundary is narrower than it
        // looks. The supervisor running the attempt as a task catches a
        // panic in a hook the attempt *awaits* — the handshake's, the
        // safety replay's. The poll future below is spawned and not
        // awaited, so a panic in its body is not seen here at all: it
        // surfaces as a join error at the next teardown, and until then
        // the transport is available with nothing polling it.
        let mut while_open_pending = None;
        if let Some(while_open_fn) = self.hooks.while_open.as_ref() {
            let cancel = CancellationToken::new();
            let ctx = WhileOpen::new(new_conn.clone(), cancel.clone());
            if let Ok(fut) = catch_unwind(AssertUnwindSafe(|| while_open_fn(ctx))) {
                while_open_pending = Some((fut, cancel));
            } else {
                // The panic hook has already printed it; this is about
                // what the transport does next.
                warn!("while_open constructor panicked; treating the attempt as failed");
                new_conn.close().await;
                return Err(SessionError::Transport(TransportError::Io(
                    io::Error::other("while_open constructor panicked during reconnect"),
                )));
            }
        }

        // Atomic cell swap: live `Session<C>` references see the new
        // connection on their next `request()` call.
        //
        // Publish under the slot guard, and only into the cell still in
        // the slot. `shutdown()` (once its hook has run) and the
        // `LazyAcquire` 1→0 cleanup both take the slot, and neither is
        // excluded from this path —
        // taking `acquire_lock` here instead would deadlock against
        // `shutdown()`, which holds it while joining the supervisor
        // that is running this very attempt. So an attempt in flight
        // can find the transport torn down underneath it, and
        // publishing anyway would hide the replacement in a cell
        // nothing reads again, holding a port nothing will close.
        //
        // The slot → cell lock order this introduces cannot invert:
        // nothing holds a cell lock while taking the slot.
        let slot = self.slot.lock().await;
        let still_in_slot = slot
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &cell));
        if still_in_slot {
            *cell.write().await = new_conn.clone();
        }
        // Explicit, and last: the guard has to outlive the write above,
        // which is the point of taking it here at all.
        drop(slot);

        if !still_in_slot {
            new_conn.close().await;
            return Err(SessionError::Transport(TransportError::Io(
                io::Error::other("transport was torn down during the reconnect attempt"),
            )));
        }

        // Respawn `while_open` against the fresh connection. Only the
        // spawn is left here; everything that could panic ran above.
        let mut post_publish = PostPublishGuard {
            cancel: None,
            armed: false,
        };
        if let Some((fut, cancel)) = while_open_pending {
            // Lock first, spawn second. The other order leaves an
            // `.await` between a task existing and anything owning its
            // handle: a cancellation there detaches a task nothing can
            // join or abort, and one that ignores its token would go
            // on issuing requests against a conduit the transport has
            // already given up on. Same reasoning as the two publish
            // phases, which take their locks up front for it.
            let mut while_open_slot = self.while_open_state.lock().await;
            let handle = tokio::spawn(fut);
            post_publish.cancel = Some(cancel.clone());
            post_publish.armed = true;
            *while_open_slot = Some((handle, cancel));
        }

        // Re-assert the no-client state on the replacement.
        //
        // `on_last_disconnect` is where a service puts what must hold
        // while nothing is attached — for the mount, halting both axes
        // and stopping tracking. Its commands go out on whatever
        // connection was live when the 1→0 landed, and during a
        // reconnect that connection is dead or, since this method
        // closes it first, closed: the hook runs and every command
        // fails. Without a replay here, a mount that was moving when
        // its link dropped would stay moving with no client attached
        // and nothing left to stop it.
        //
        // So run it again: when the refcount was zero at the top of the
        // attempt, and also when a 1→0 already tried and failed — the
        // refcount is a snapshot, so a client that acquires between
        // that failure and this line would otherwise bury the
        // obligation. Tenet 3 permits it on a reconnect path: the hook
        // is the last-disconnect one, which is stop-class by
        // construction — and it is a no-op for every service whose
        // hook is empty.
        //
        // An owed stop is replayed in either mode. The no-client
        // re-assert is a `ServiceLifetime` idea — there the conduit
        // outlives its clients, so "nobody attached" is a state to
        // hold; `LazyAcquire` tears the conduit down at zero instead.
        // A *debt* has no such split: it is recorded in both modes,
        // and a `LazyAcquire` reconnect that published without paying
        // it would hand the session a conduit whose safety state is
        // still unknown.
        //
        // The count is read without `acquire_lock`, so a client can
        // acquire between the check and the hook's last command. That
        // is safe, and not because the hook is best-effort: `acquire()`
        // lets a first client in during a reconnect precisely so its
        // first `request()` can answer `Reconnecting` rather than a
        // misleading shutdown error, and `reconnecting` stays set until
        // this method returns. So a client arriving inside this window
        // holds a session that cannot put a command on the wire until
        // the halt below has already gone out. It cannot be mid-slew
        // here, because it has not been able to command one.
        let mut paying = None;
        // Asserted by default: an attempt that does not replay has no
        // verdict to carry, and must not be failed for the lack of one.
        let mut replay_verdict = StateAssertion::Asserted;
        let owed = self.safety_debt_outstanding();
        let replayed =
            owed || (self.service_lifetime.load(Ordering::SeqCst) && started_with_no_client);
        if replayed {
            debug!(
                owed,
                "re-asserting the last-disconnect state on the fresh conduit"
            );
            // Owed until proven landed. Incurring first covers the
            // no-client replay too: if the check below fails, the debt
            // stands and the next attempt replays regardless of who is
            // attached by then.
            paying = Some(
                self.safety_debt_incurred
                    .fetch_add(1, Ordering::SeqCst)
                    .saturating_add(1),
            );
            replay_verdict = (self.hooks.on_last_disconnect)(&new_conn).await;
        }

        // Everything past the publish has returned, so the poll task
        // is the lifecycle's to cancel from here rather than this
        // attempt's.
        post_publish.armed = false;

        self.commit_replacement(&new_conn, failures_at_handshake, paying, replay_verdict)
            .await?;

        Ok(())
    }

    /// Decide whether a freshly published replacement can be reported
    /// as a recovery, and tear it down if it cannot.
    ///
    /// `failures_at_handshake` is the conduit's wire-failure count from
    /// before the attempt put anything on it; `paying` is `Some` when
    /// the attempt replayed the last-disconnect state, carrying the
    /// incurred count that replay covers; `replay_verdict` is what that
    /// replay said about the state (always `Asserted` when none ran).
    ///
    /// Two things disqualify a replacement.
    ///
    /// A request it failed to carry. The safety hook stays
    /// best-effort about its own errors — it logs and continues rather
    /// than propagating — so a request that died on the wire is not
    /// something its verdict speaks to. The connection answers that
    /// one: a request that did not complete bumped its wire-failure
    /// counter. Reporting such an attempt as a success would clear
    /// `reconnecting` and set `available`, and a client could then
    /// acquire and drive a mount that is still moving, because the halt
    /// meant to stop it never reached the device. Compared across the
    /// whole attempt rather than just around the replay, because the
    /// refcount the replay decision reads is a snapshot: a client still
    /// attached at that line can release during the rest of the
    /// attempt, and its 1→0 runs the same hook on this same connection
    /// from [`run_cleanup_locked`](Self::run_cleanup_locked).
    ///
    /// And a safety stop still owed once that replay is paid for. That
    /// is the 1→0 landing later still, after the comparison above,
    /// where its own failed stop is invisible to it. The cleanup
    /// records the debt and takes the transport out of service, and a
    /// success reported from here would put it straight back in — the
    /// supervisor answers success by setting `available` and clearing
    /// `reconnecting`. Read at the commit point instead, the debt makes
    /// this a failed attempt: the flags stay as the cleanup left them,
    /// and the next attempt replays the stop before anything is
    /// advertised.
    ///
    /// A third thing disqualifies it, and the counter cannot see it: a
    /// stop the device *answered*, without the state ending up
    /// asserted. `request_typed`-style callers decode above
    /// [`Connection::request`], so such a request completes and the
    /// wire counter reads clean. Only the hook knows, and it says so —
    /// a [`StateAssertion::NotAsserted`] from the replay fails the
    /// attempt exactly as a dropped request does. What it does not say
    /// is *why*: a refusal, an unparseable reply and a device that is
    /// not the expected one all arrive as the same verdict, and the
    /// hook is where the specific error was logged.
    ///
    /// None of the three sees the respawned `while_open` task, which is
    /// detached: its first request may land either side of them. A
    /// failure there raises the reconnect signal like any other, so the
    /// supervisor comes back round to it; what these guarantee is only
    /// what the attempt itself put on the wire.
    ///
    /// # Errors
    ///
    /// Returns a [`SessionError`] when the replacement is unusable. It
    /// is closed and its poll task cancelled first: the conduit is
    /// published by the time this runs, so failing without that would
    /// leave a task issuing requests at its cadence, on a conduit
    /// holding the port and carrying a safety state nobody can vouch
    /// for. A supervisor would clear that on its next attempt, but
    /// `LazyAcquire` has none, and its documented failed-reconnect
    /// state is a closed conduit that reopens once sessions are
    /// released. Leave that state, in either mode.
    async fn commit_replacement(
        &self,
        new_conn: &Connection<C>,
        failures_at_handshake: u32,
        paying: Option<u32>,
        replay_verdict: StateAssertion,
    ) -> Result<(), SessionError<C::Error>> {
        let dropped_a_request = new_conn.wire_failures() != failures_at_handshake;
        let not_asserted = !replay_verdict.is_asserted();

        // A conduit that dropped something pays for nothing: the
        // replay is exactly what may have gone missing on it. Neither
        // does one whose replay the device answered without the state
        // landing — the commands completed, so the counter above reads
        // clean, and only the verdict says the device never stopped.
        if !dropped_a_request && !not_asserted {
            if let Some(paying) = paying {
                // Records what the replay actually covered. A cleanup
                // whose own stop failed after it has already pushed the
                // incurred count past this, so its debt survives.
                self.safety_debt_paid.fetch_max(paying, Ordering::SeqCst);
            }
            if !self.safety_debt_outstanding() {
                return Ok(());
            }
        }

        let reason = if dropped_a_request {
            "a request was dropped while recovering; the conduit is not usable"
        } else if not_asserted {
            "the safety stop was not asserted while recovering and no request failed on \
             the wire; see the hook's own log for the cause. The conduit is not usable"
        } else {
            "a safety stop was missed while recovering; the conduit is not usable"
        };

        self.cancel_while_open("abandoning a replacement").await;
        new_conn.close().await;
        Err(SessionError::Transport(TransportError::Io(
            io::Error::other(reason),
        )))
    }

    /// Trigger an immediate reconnect attempt outside the supervisor's
    /// usual cadence. Returns once the attempt completes (success or
    /// failure).
    ///
    /// A test hook, compiled only with the `test-util` feature, which
    /// this crate's own tests turn on through a dev-dependency on
    /// itself. No production build has it, and none may grow a caller:
    /// unlike the supervisor's attempts, nothing joins this one, so a
    /// teardown cannot wait it out. An attempt it starts can publish a
    /// conduit, respawn a poll task or report the transport available
    /// after `shutdown()` has torn the lifecycle down. Never call it
    /// from a hook, a `while_open` body, or a task either of them
    /// spawns.
    ///
    /// Replacing the conduit means closing the current one first (see
    /// [`attempt_reconnect`](Self::attempt_reconnect)), so calling this
    /// on a healthy transport does interrupt it, and a failed attempt
    /// leaves it closed rather than leaving the old one in place.
    ///
    /// What happens after a failure depends on the mode. In
    /// `ServiceLifetime` the transport stays `Reconnecting` and the
    /// supervisor's next tick retries. `LazyAcquire` has no supervisor,
    /// so the flag is cleared instead and the closed conduit is what
    /// callers see: requests fail as closed rather than waiting on a
    /// retry that will never come, and the next 0→1 `acquire()` opens a
    /// fresh one.
    ///
    /// Success has a mode split too, and it is the same one. This
    /// reports what the attempt itself put on the wire; the poll task
    /// it respawns is detached, so a conduit that fails on that task's
    /// first request fails after this has returned `Ok`. In
    /// `ServiceLifetime` the supervisor hears that and recovers. In
    /// `LazyAcquire` nothing is listening, so recovery is the mode's
    /// ordinary one: every session is released and the next acquire
    /// opens a fresh conduit. A caller that needs a retry instead of
    /// that wants `start()`.
    ///
    /// # Errors
    ///
    /// Returns a [`SessionError`] if the reconnect attempt fails to
    /// open the transport or re-run the handshake — and also when the
    /// conduit came up fine but its safety state did not. Two shapes of
    /// that: the attempt's own replay did not land, which
    /// [`commit_replacement`](Self::commit_replacement) turns into a
    /// failed attempt; and a stop that came due between that check and
    /// the publish, which [`publish_recovery`](Self::publish_recovery)
    /// catches. The second is the one to know about, because opening
    /// and handshaking both succeeded: `Err` here means the transport
    /// is deliberately not being advertised, not that the link is bad.
    #[cfg(feature = "test-util")]
    pub async fn reconnect_now(self: &Arc<Self>) -> Result<(), SessionError<C::Error>> {
        self.reconnecting.store(true, Ordering::SeqCst);
        self.available.store(false, Ordering::SeqCst);

        let mut manual = ManualReconnectGuard {
            reconnecting: &self.reconnecting,
            supervisor_live: &self.supervisor_live,
            armed: true,
        };
        let mut result = self.attempt_reconnect().await;
        if result.is_ok() && !self.publish_recovery() {
            // The attempt itself was fine; something else left a stop
            // owed while it ran. Saying `Ok` here would tell the caller
            // the transport is serving when it deliberately is not.
            result = Err(SessionError::Transport(TransportError::Io(
                io::Error::other(
                    "a safety stop came due while recovering; the conduit is not usable",
                ),
            )));
        }
        if result.is_err() && !self.supervisor_live.load(Ordering::SeqCst) {
            // `reconnecting` means "something is going to retry this",
            // and the supervisor is that something. Asking whether one
            // exists is the whole test: `LazyAcquire` never has one, a
            // `ServiceLifetime` transport has one until `shutdown()`
            // takes it, and the mode flag distinguishes neither — it
            // stays true after a shutdown, so asking it instead would
            // leave the flag set for good after a `reconnect_now()` on a
            // torn-down transport.
            //
            // Left set with nobody to clear it, live sessions
            // short-circuit on `Reconnecting` forever and the next
            // `acquire()` skips the terminal check that would have told
            // its caller the transport is not serving, reporting the
            // defensive empty-slot error instead.
            //
            // Clearing it makes the state honest: the conduit is
            // closed, requests say so, and where a fresh open is still
            // possible the next one does it.
            self.reconnecting.store(false, Ordering::SeqCst);
        }
        // Disarmed only now: the branch above ends in a lock await, so
        // disarming before it would leave a cancellation there with
        // nothing to clear the flag.
        manual.armed = false;
        result
    }

    /// End a `ServiceLifetime` lifecycle: stop the supervisor, cancel
    /// the while-open task, run [`Hooks::shutdown`], close the
    /// connection (releasing the port). The mode stays set. A driver
    /// calls it once its HTTP server has stopped, on a shutdown and a
    /// reload alike, and when anything after `start()` fails while the
    /// server is being built.
    ///
    /// What gets closed is whatever the slot holds once the hook has
    /// run, as well as the conduit the hook ran on, so a replacement a
    /// reconnect attempt published while the hook ran does not keep its
    /// port.
    ///
    /// Live sessions are not force-closed; their requests fail from
    /// here on. The port is released regardless of how many of them
    /// are still outstanding, so a reload that re-opens the same port
    /// finds it free. The service is still responsible for ordering —
    /// stop accepting new HTTP requests and wait for in-flight clients
    /// to disconnect before calling `shutdown()`.
    ///
    /// That ordering is a precondition, not advice, and this is what
    /// it buys. Clearing `available` stops a session's *next* request
    /// at the check; it cannot stop one already past it. Such a
    /// request goes on to wait for the command lock, which
    /// [`Hooks::shutdown`] releases between each of its own commands —
    /// so it can reach the device *after* the final safety stop, on a
    /// conduit that is about to close and with nothing left to
    /// re-assert anything. For a mount that is a halt followed by a
    /// client's move, and then the port going away.
    ///
    /// Making that impossible from inside would mean gating every
    /// request on lifecycle state held across the request itself,
    /// which is the lock
    /// [`attempt_reconnect`](Self::attempt_reconnect) cannot take —
    /// `shutdown()` holds it while joining the supervisor that runs
    /// the attempt. Draining first is the cheaper and stronger answer,
    /// and it is what every driver here does: the router owns the
    /// device that owns the session, and the driver's serve future
    /// drops all three before this is called.
    ///
    /// In either mode it retires the transport: a later
    /// [`start_at_connect`](Self::start_at_connect) refuses, so a
    /// connect's start that comes after the shutdown opens nothing. A
    /// [`start`](Self::start) that publishes lifts the retirement.
    ///
    /// After the shutdown of a `ServiceLifetime` transport the slot is
    /// empty and `acquire` refuses; a fresh [`start`](Self::start)
    /// cold-starts it. In `LazyAcquire` mode it sends nothing and closes
    /// nothing: a conduit a client opened lazily stays open for the
    /// sessions that hold it, and `acquire` still opens one on a 0→1,
    /// as it did before the shutdown.
    ///
    /// # Errors
    ///
    /// Infallible — teardown steps that misbehave (a task that ignores
    /// cancellation) are logged and absorbed, and the transport close
    /// cannot fail. The `Result` keeps the signature ready for
    /// transports whose close can.
    ///
    /// The conduit is closed explicitly rather than left to the last
    /// `Arc` drop, so this waits for an in-flight request to finish —
    /// bounded by the transport's own I/O timeout, per the contract on
    /// [`FrameTransport`](crate::FrameTransport).
    pub async fn shutdown(&self) -> Result<(), TransportError> {
        let _guard = self.acquire_lock.lock().await;
        self.retired.store(true, Ordering::SeqCst);

        if !self.service_lifetime.load(Ordering::SeqCst) {
            return Ok(());
        }

        self.available.store(false, Ordering::SeqCst);

        // Cancel the supervisor first so it doesn't fight with
        // shutdown's own teardown by trying to reconnect mid-shutdown.
        let supervisor = self.take_supervisor().await;
        if let Some((mut handle, cancel)) = supervisor {
            cancel.cancel();
            if tokio::time::timeout(WHILE_OPEN_TEARDOWN_TIMEOUT, &mut handle)
                .await
                .is_err()
            {
                // What this does *not* reach: the supervisor runs each
                // attempt as its own task, and a supervisor stuck long
                // enough to be aborted is usually stuck awaiting one.
                // Aborting the parent drops that child's handle without
                // stopping it, so an attempt wedged in `open()` or a
                // hook outlives this teardown and can still be holding
                // a conduit the next lifecycle wants. Reaching it needs
                // the attempt handle to be lifecycle state rather than
                // a local of the loop that spawned it.
                handle.abort();
                warn!(
                    timeout = ?WHILE_OPEN_TEARDOWN_TIMEOUT,
                    "supervisor task did not respond to cancellation; aborted, \
                     and an attempt it was awaiting may still be running"
                );
            }
        }

        // Re-assert it, now that the supervisor is joined. The store
        // above is what stops clients promptly, but an attempt already
        // in flight when this call arrived runs to completion inside
        // that join, and a successful one ends by setting
        // `available = true` — after the store, undoing it. A later
        // `start()` would then see an available transport and promote
        // in place rather than cold-starting, leaving the slot this
        // method is about to empty, and every `acquire()` failing on
        // an empty slot for the rest of the process.
        //
        // Deterministic here because the supervisor is *joined*, not
        // merely cancelled. A `reconnect_now()` from another task is
        // not joined by anything and can still land after this; that
        // one needs the attempt itself to know whether the lifecycle it
        // started in is still current.
        self.available.store(false, Ordering::SeqCst);

        // Cancel while_open BEFORE running the shutdown hook so the
        // poll loop doesn't race the final cleanup commands on the
        // wire (the shutdown hook holds the command lock via its
        // `request` calls; while_open holding the same lock would
        // serialise but could time out depending on the poll cadence).
        self.cancel_while_open("shutting the transport down").await;

        // Read the cell without taking it, so the slot still names this
        // conduit while the hook runs. The hook is user-supplied: if it
        // panics, the close below never happens, and a conduit that no
        // slot names is one no later open can find — live `Session`s
        // keep their own `Arc` to it, so the port stays held and the
        // reload on the way back up meets `Access is denied`. Left in
        // the slot, the next open's quiesce closes it.
        let cell = {
            let slot = self.slot.lock().await;
            slot.as_ref().map(Arc::clone)
        };
        if let Some(cell) = cell {
            let conn = cell.read().await.clone();
            (self.hooks.shutdown)(&conn).await;
            // Close explicitly rather than leaving it to the last
            // `Arc<Connection<C>>` drop. A `Session` handed out before
            // shutdown keeps its own clone of the cell alive (its
            // requests already refuse, but its reference does not), so
            // waiting for the refcount would leave the conduit open for
            // as long as some device holds a session it never closed —
            // and a service that re-opens the same port on the way back
            // up would find it taken.
            conn.close().await;
            drop(conn);
            drop(cell);
        }

        // Only now, with the hook done, take the slot, and close what
        // its cell holds at this moment rather than only the conduit
        // the hook ran on. They differ when a replacement was published
        // while the hook ran: an attempt the supervisor's join did not
        // reach, one abandoned when that join timed out, still finds
        // this cell in the slot and so passes the publish guard. Closing
        // only the hook's conduit would leave the replacement holding
        // its port, with no slot left to find it by.
        //
        // Read and taken under one guard, so that is the last publish:
        // one after it finds the slot empty and closes its own conduit.
        // The close itself runs after the guard is released, because it
        // waits for any exchange still on the wire.
        let held = {
            let mut slot = self.slot.lock().await;
            match slot.take() {
                Some(cell) => Some(cell.read().await.clone()),
                None => None,
            }
        };
        if let Some(held) = held {
            held.close().await;
        }

        self.reconnecting.store(false, Ordering::SeqCst);

        // The obligation belongs to the lifecycle that incurred it, and
        // this ends that lifecycle: `Hooks::shutdown` has just made its
        // own terminal safety assertion on the way past. Carrying the
        // debt into a later `start()` would be worse than losing it —
        // that start publishes a fresh conduit and clears
        // `reconnecting`, so the debt would sit outstanding while
        // clients command freely, and then fire a stale halt at the
        // first reconnect, under a live client, which is the one thing
        // the replay must never do.
        //
        // Losing it here is not losing the obligation. A shutdown whose
        // own stop did not land is exactly what a reload runs into,
        // and the debt could not carry it across one anyway — the
        // reload builds a new `SharedTransport` and this one goes
        // away. What answers for it is the next cold `start`, which
        // asserts the no-client state on its fresh conduit whether or
        // not anything says a stop is owed. That covers a process
        // restart too, which no state on an instance can.
        self.safety_debt_paid.fetch_max(
            self.safety_debt_incurred.load(Ordering::SeqCst),
            Ordering::SeqCst,
        );

        // The cadence clock is lifecycle state as well. Left
        // standing, a `start()` that reuses this transport hands its
        // new supervisor a timestamp from the previous lifecycle, and
        // the first recovery it needs waits out the remainder of a
        // cadence nobody is observing any more.
        *self.last_attempt.lock().await = None;

        // Leave `service_lifetime = true` so subsequent `acquire()` calls
        // observe `service_lifetime && !available` and refuse. The next
        // `start()` will see `!available` and do a fresh cold-start.
        // Only tests start a transport again: a driver's shutdown ends
        // the process, and its reload builds a new transport.
        Ok(())
    }

    /// Hand out a [`Session`]. In `LazyAcquire` mode (default), the 0→1
    /// transition opens the transport, runs the handshake, and starts
    /// the while-open task. In `ServiceLifetime` mode (after
    /// [`start`](Self::start)), every `acquire` is a fast refcount-bump
    /// and slot-clone — the port is already open.
    ///
    /// In `ServiceLifetime` mode after [`shutdown`](Self::shutdown) has
    /// been called, returns `TransportError::Io("transport has been shut
    /// down")`.
    ///
    /// # Errors
    ///
    /// Returns a [`SessionError`] if the 0→1 open or handshake fails
    /// (`LazyAcquire`), or the transport-shut-down I/O error described
    /// above (`ServiceLifetime` after shutdown).
    pub async fn acquire(self: &Arc<Self>) -> Result<Session<C>, SessionError<C::Error>> {
        let _guard = self.acquire_lock.lock().await;
        let prev = self.count.fetch_add(1, Ordering::SeqCst);

        let service_lifetime = self.service_lifetime.load(Ordering::SeqCst);

        if service_lifetime
            && !self.available.load(Ordering::SeqCst)
            && !self.reconnecting.load(Ordering::SeqCst)
        {
            // ServiceLifetime mode but `shutdown()` already ran. Roll
            // back the speculative increment and refuse — the service
            // is going down and acquiring a new session would defeat
            // the orderly teardown.
            //
            // Not gated on `prev == 0`: `shutdown()` does not
            // force-close live sessions, so a second client arriving
            // after it finds a refcount above zero and an empty slot.
            // Gated, it would fall through to the reuse path and get
            // the defensive "refcount > 0 but slot empty" error, which
            // reads as a bug in this crate rather than as the service
            // going down.
            //
            // The `!reconnecting` guard distinguishes terminal shutdown
            // (return `Io("transport has been shut down")`) from the
            // transient reconnect window (where `available=false` too)
            // so a first-client acquire during a reconnect falls through
            // into the ServiceLifetime slot-clone path below. The
            // resulting session's first `request()` then short-circuits
            // on `is_reconnecting()` and returns
            // `TransportError::Reconnecting`, which is the correct UX
            // ("try again") rather than a misleading shutdown error.
            self.count.fetch_sub(1, Ordering::SeqCst);
            return Err(SessionError::Transport(TransportError::Io(
                io::Error::other("transport has been shut down"),
            )));
        }

        if prev == 0 && !service_lifetime {
            // LazyAcquire 0→1 path: drop-guarded so any error or panic
            // through the handshake rolls the count back.
            let mut rollback = RollbackGuard {
                count: &self.count,
                armed: true,
            };

            self.release_any_held_conduit().await;

            let raw_transport = self.factory.open().await.map_err(SessionError::Transport)?;
            let connection = Arc::new(
                Connection::new(raw_transport, self.codec.clone())
                    .with_reconnect_signal(self.reconnect_signal.clone()),
            );

            (self.hooks.handshake)(&connection)
                .await
                .map_err(SessionError::Codec)?;

            // Even with no supervisor of its own to wake, this permit
            // outlives the acquire — and a later `start()` promoting
            // this very slot would spawn one that spends it on a
            // healthy live conduit.
            self.drop_pending_reconnect_signal("tolerated by the handshake");

            // Pay any outstanding safety stop before this conduit is
            // exposed. Failing the acquire beats handing back a session
            // on a transport whose mount the halt may not have stopped;
            // the drop guard rolls the refcount back and the next 0→1
            // tries again.
            self.discharge_owed_state(&connection).await?;

            // Build the while-open future BEFORE publishing slot /
            // available — a panic in the user-supplied closure body
            // must roll back without leaving the slot populated. The
            // future itself is `Send` and we keep it local until the
            // publish phase below.
            let while_open_pending = self.hooks.while_open.as_ref().map(|while_open_fn| {
                let cancel = CancellationToken::new();
                let ctx = WhileOpen::new(connection.clone(), cancel.clone());
                let fut = while_open_fn(ctx);
                (fut, cancel)
            });

            // Publish phase. Every step in it is infallible — atomic
            // stores, `tokio::spawn` inside an established runtime —
            // but "infallible" is not "uninterruptible": an `.await`
            // here is a point this task can be dropped at, and a
            // caller's cancelled HTTP request drops it. Disarming the
            // rollback and *then* awaiting a lock would leave the
            // refcount incremented with no session handed out and no
            // conduit in the slot, which no later acquire recovers
            // from — they all take the reuse path on the non-zero
            // count and find nothing there.
            //
            // So take the locks first, in the order the teardown paths
            // use them, and disarm only once what is left runs to
            // completion without yielding.
            let mut while_open_slot = self.while_open_state.lock().await;
            let mut conduit_slot = self.slot.lock().await;

            rollback.armed = false;
            let cell: ConnectionCell<C> = Arc::new(RwLock::new(connection));
            *conduit_slot = Some(cell.clone());
            self.available.store(true, Ordering::SeqCst);
            // This open *is* the recovery, so clear any reconnecting
            // state it lands on — as `start()` does on its own cold
            // start. `LazyAcquire` has no supervisor to clear the flag
            // later: a failed `reconnect_now()` clears it on its own way
            // out, and this covers the open that races one still in
            // flight. Either way the fresh connection must not inherit a
            // flag that would short-circuit every request on it with
            // `Reconnecting` for the rest of the process's life.
            self.reconnecting.store(false, Ordering::SeqCst);
            self.serving.notify_waiters();

            if let Some((fut, cancel)) = while_open_pending {
                let handle = tokio::spawn(fut);
                *while_open_slot = Some((handle, cancel));
            }
            drop(conduit_slot);
            drop(while_open_slot);

            return Ok(Session::new(Arc::clone(self), cell));
        }

        // Reuse / ServiceLifetime fast path: clone the slot's cell Arc.
        // Both flavours land here — LazyAcquire when count was already
        // > 0 (another caller already opened the transport), and
        // ServiceLifetime where `start()` populated the slot with
        // count == 0.
        let slot = self.slot.lock().await;
        let Some(cell) = slot.as_ref().cloned() else {
            // In LazyAcquire mode this is impossible by construction —
            // the 0→1 path populates `slot` before releasing
            // `acquire_lock`. In ServiceLifetime mode the post-shutdown
            // case is caught above, whatever the refcount, and a
            // successful `start()` populates the slot before it sets
            // the flag; what is left here is a flag outliving the slot
            // it described — `reconnecting` or `available` set over a
            // slot a teardown has emptied, as a `reconnect_now()`
            // racing a shutdown, or a `shutdown()` dropped part-way,
            // can leave. Roll back the speculative increment and
            // surface an I/O error rather than panicking.
            drop(slot);
            self.count.fetch_sub(1, Ordering::SeqCst);
            return Err(SessionError::Transport(TransportError::Io(
                io::Error::other("transport refcount > 0 but slot empty"),
            )));
        };
        Ok(Session::new(Arc::clone(self), cell))
    }

    /// Inline release path. Called by [`Session::close`]. If we're the
    /// last live session, runs the cleanup body and returns its result.
    /// Otherwise just decrements and returns.
    ///
    /// [`Session::close`]: crate::Session::close
    pub(crate) async fn release_inline(&self) -> Result<(), TransportError> {
        let _guard = self.acquire_lock.lock().await;
        let prev = self.count.fetch_sub(1, Ordering::SeqCst);
        if prev > 1 {
            return Ok(());
        }
        // prev == 1 → we were the last; or prev == 0 → bug (caller
        // released twice). The latter is asserted out so it fails fast
        // in development; in release builds a stray fetch_sub on 0
        // wraps to u32::MAX and we'd still pass the prev > 1 check above.
        debug_assert_eq!(prev, 1, "release_inline called with refcount=0");
        self.run_cleanup_locked().await
    }

    /// Detached release path. Called by [`Session::drop`]. Spawns the
    /// inline release as a fire-and-forget task on the current tokio
    /// runtime. If no runtime is available the refcount is **not**
    /// decremented and teardown is **not** run; this matches the
    /// documented Drop-is-fallback contract.
    ///
    /// [`Session::drop`]: crate::Session
    pub(crate) fn release_detached(self: Arc<Self>) {
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                handle.spawn(async move {
                    if let Err(e) = self.release_inline().await {
                        warn!(
                            error = %e,
                            "detached transport cleanup failed (Session::drop fallback path)"
                        );
                    }
                });
            }
            Err(_) => {
                warn!(
                    "no tokio runtime available for Session::drop cleanup; \
                     refcount stuck and teardown skipped — call Session::close().await \
                     from inside a tokio runtime instead"
                );
            }
        }
    }

    /// 1→0 cleanup body. The caller must hold [`acquire_lock`](Self::acquire_lock).
    ///
    /// In `LazyAcquire` mode: cancel/join `while_open` first (so the
    /// poll loop doesn't race the safety commands on the wire),
    /// then run [`Hooks::on_last_disconnect`], then close the slot's
    /// connection and empty the slot. This ordering matches the
    /// contract documented on [`Hooks::on_last_disconnect`] in
    /// `session.rs`.
    ///
    /// In `ServiceLifetime` mode: only run [`Hooks::on_last_disconnect`];
    /// `while_open`, the supervisor, and the port all stay live for
    /// the next client. Transport teardown belongs to the explicit
    /// [`shutdown`](Self::shutdown) call from the service binary.
    async fn run_cleanup_locked(&self) -> Result<(), TransportError> {
        // Re-check count: a new acquire could not have raced in while we
        // held the lock, but the symmetric check makes the invariant
        // explicit and is a cheap sanity net.
        if self.count.load(Ordering::SeqCst) > 0 {
            return Ok(());
        }

        let service_lifetime = self.service_lifetime.load(Ordering::SeqCst);

        if !service_lifetime {
            // LazyAcquire mode: cancel while_open BEFORE running
            // on_last_disconnect so the poll loop's in-flight requests
            // don't interleave with the safety commands. The command
            // lock would arbitrate the bytes-on-the-wire, but the
            // resulting interleaving (one teardown command, one
            // routine poll, one teardown command, …) is not what the
            // hook author wrote against — clean wire access matters.
            self.available.store(false, Ordering::SeqCst);

            self.cancel_while_open("releasing the last client's conduit")
                .await;
        }
        // In ServiceLifetime mode, while_open keeps running across this
        // transition by design (the port stays open for the next client).

        // Safety teardown: run `on_last_disconnect` against the live
        // connection. In LazyAcquire mode while_open is now quiet so
        // the hook has exclusive command-lock access. In ServiceLifetime
        // mode while_open still runs but the hook's writes still
        // arbitrate through the command lock — same per-command
        // serialisation Sessions use.
        //
        // Clone the cell `Arc` out under the slot mutex and drop the
        // guard before awaiting either the cell's `RwLock` or the hook
        // itself. The hook can issue wire I/O via the connection's
        // command lock, so holding the slot mutex through the hook
        // would block any concurrent `slot.lock()` caller for the full
        // hook duration — and would establish a `slot → command_lock`
        // ordering that nothing else respects.
        let cell_opt = {
            let slot_guard = self.slot.lock().await;
            slot_guard.as_ref().map(Arc::clone)
        };
        if let Some(cell) = cell_opt {
            let conn = cell.read().await.clone();
            let before = conn.wire_failures();

            let mut unlanded = UnlandedStateGuard {
                owed: &self.safety_debt_incurred,
                reconnecting: &self.reconnecting,
                available: &self.available,
                service_lifetime,
                armed: true,
            };
            let verdict = (self.hooks.on_last_disconnect)(&conn).await;
            unlanded.armed = false;

            // A 1→0 that lands mid-reconnect runs against a conduit
            // that is dead, or closed by the attempt itself, so every
            // command fails and the safety state never reaches the
            // device. Record that it is owed, in both modes: what
            // discharges it differs — a reconnect in `ServiceLifetime`,
            // the next 0→1 open in `LazyAcquire` — but losing it is not
            // one of the options. The handshake that open runs is not a
            // substitute; it is not the safety hook.
            //
            // The verdict is the other way this fails, and the one that
            // matters most here. A refusal leaves the counter clean, so
            // without it a mount that answered "no" to the halt would
            // read exactly like one that halted — and in
            // `ServiceLifetime` the next `acquire()` is a refcount bump
            // that runs no handshake, so the next client would command
            // a mount still in motion. This is the site no startup
            // assertion can stand in for: the mount is far likelier to
            // be moving when its last client leaves than when the
            // process starts.
            let not_asserted = !verdict.is_asserted();
            if conn.wire_failures() != before || not_asserted {
                debug!(
                    not_asserted,
                    "last-disconnect state did not land; owed to the next open"
                );
                self.safety_debt_incurred.fetch_add(1, Ordering::SeqCst);

                // Recording the debt is not enough on its own in
                // `ServiceLifetime`, where the conduit stays open and
                // the next client could command a mount the halt did
                // not stop. Declare the recovery so requests
                // short-circuit from this moment rather than from
                // whenever the supervisor gets to the notification —
                // and for the closed-conduit case there is no
                // notification at all. The supervisor picks it up on
                // its next tick either way, since the flag is what it
                // loops on.
                //
                // `LazyAcquire` needs none of that: this path closes
                // the conduit and empties the slot on its way out, so
                // there is nothing left to command, and setting
                // `reconnecting` would strand every later request on a
                // retry no supervisor exists to make.
                if service_lifetime {
                    self.reconnecting.store(true, Ordering::SeqCst);
                    self.available.store(false, Ordering::SeqCst);
                    // And make sure something is coming. A stop that
                    // failed on the *wire* raised this signal from
                    // inside `Connection::request`; a stop the device
                    // answered and refused raised nothing, because the
                    // request completed. Without a permit here, a
                    // cleanup landing in the narrow gap after
                    // `publish_recovery` has read the debt would have
                    // its flags overwritten by that publish and no
                    // wake left to undo it: the supervisor only
                    // attempts while `reconnecting` says to, so it
                    // would sit idle on an available transport with a
                    // stop still owed. `Notify` keeps the permit, so
                    // the next turn round the loop sets the flags back
                    // and replays.
                    self.reconnect_signal.notify_one();
                }
            }
        }

        if service_lifetime {
            // Port stays open; next acquire reuses the slot connection.
            return Ok(());
        }

        // LazyAcquire mode: close the conduit, then drop the slot's
        // cell. The close is what releases the OS handle — an aborted
        // while_open task can still hold an `Arc<Connection<C>>`, so
        // the cell drop alone does not prove the conduit is gone, and
        // the next `acquire()` opens the same port again.
        let cell = self.slot.lock().await.take();
        if let Some(cell) = cell {
            cell.read().await.close().await;
            drop(cell);
        }
        Ok(())
    }
}

/// On drop, decrements `count` unless explicitly disarmed. Used by
/// [`SharedTransport::acquire`] so an error or panic between
/// `count.fetch_add(1)` and a successful `Session` return rolls the
/// count back to its prior value.
struct RollbackGuard<'a> {
    count: &'a AtomicU32,
    armed: bool,
}

impl Drop for RollbackGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.count.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::time::Duration;

    use async_trait::async_trait;
    use tokio::sync::Notify;

    use std::sync::atomic::AtomicU32;

    use super::{
        Arc, Codec, Hooks, Ordering, Outage, SharedTransport, TransportError, TransportFactory,
    };
    use crate::transport::FrameTransport;
    use crate::{Connection, SessionError};

    /// The publish gate does no I/O, so a factory that refuses to open
    /// is all a transport needs to exist for these tests.
    struct NeverOpens;

    /// The request gate, by contrast, has to be reached through a live
    /// session, so one test needs a conduit that actually opens and
    /// answers. It answers nothing in particular — `NoCodec` discards
    /// the bytes either way.
    struct AlwaysOpens;

    #[async_trait]
    impl TransportFactory for AlwaysOpens {
        async fn open(&self) -> Result<Box<dyn FrameTransport>, TransportError> {
            Ok(Box::new(Echo))
        }
    }

    struct Echo;

    #[async_trait]
    impl FrameTransport for Echo {
        async fn send_frame(&mut self, _bytes: &[u8]) -> Result<(), TransportError> {
            Ok(())
        }

        async fn recv_frame(&mut self, buf: &mut Vec<u8>) -> Result<(), TransportError> {
            buf.clear();
            buf.push(b'\n');
            Ok(())
        }
    }

    #[async_trait]
    impl TransportFactory for NeverOpens {
        async fn open(&self) -> Result<Box<dyn FrameTransport>, TransportError> {
            Err(TransportError::Io(std::io::Error::other(
                "not opened in this test",
            )))
        }
    }

    #[derive(Debug, thiserror::Error)]
    #[error("unused")]
    struct NoError;

    #[derive(Clone)]
    struct NoCodec;

    impl Codec for NoCodec {
        type Command = ();
        type Response = ();
        type Error = NoError;

        fn encode(&self, (): &Self::Command) -> Vec<u8> {
            Vec::new()
        }

        fn decode(&self, _bytes: &[u8]) -> Result<Self::Response, Self::Error> {
            Ok(())
        }
    }

    fn transport() -> Arc<SharedTransport<NoCodec>> {
        SharedTransport::new(Arc::new(NeverOpens), NoCodec, Hooks::noop())
    }

    /// The invariant the whole safety scheme rests on, asserted where
    /// it is enforced: while a stop is owed, no request reaches the
    /// device — *whatever* `available` and `reconnecting` happen to
    /// say.
    ///
    /// That qualifier is the point. `publish_recovery` reads the debt
    /// and then writes those two flags, and it cannot hold
    /// `acquire_lock` across the pair: `shutdown` waits on the
    /// supervisor while holding that lock, so taking it here would
    /// stall every shutdown that coincided with a publish for the
    /// whole teardown timeout. A 1→0 cleanup landing in the gap
    /// records the debt and clears the flags, and the publish then
    /// writes healthy flags over the top of it. The publish undoes
    /// that when it sees the debt move, but a request arriving inside
    /// that window would read only the flags.
    ///
    /// So the flags are set here by hand to exactly what that window
    /// leaves — healthy, with the debt standing — rather than through
    /// an interleaving no caller can schedule. The state is the
    /// reachable part; asserting the gate against it is what makes the
    /// window harmless.
    #[tokio::test]
    async fn a_request_is_refused_while_a_stop_is_owed_whatever_the_flags_say() {
        let st = SharedTransport::new(Arc::new(AlwaysOpens), NoCodec, Hooks::noop());
        st.start().await.unwrap();
        let session = st.acquire().await.unwrap();

        // The premise, not an aside: this session works when nothing
        // is owed. Without it the assertion below would hold just as
        // well for a session that was broken from the start, and would
        // be testing nothing about the debt.
        session.request(()).await.unwrap();

        // Now the window's state, written directly: a cleanup recorded
        // the stop as owed, and a publish that had already read the
        // debt put both flags back to healthy over the top of it.
        st.safety_debt_incurred.fetch_add(1, Ordering::SeqCst);
        st.available.store(true, Ordering::SeqCst);
        st.reconnecting.store(false, Ordering::SeqCst);
        assert!(
            st.is_available() && !st.is_reconnecting(),
            "the flags must read healthy, or this is not the window under test"
        );

        let err = session.request(()).await.unwrap_err();
        assert!(
            matches!(err, SessionError::Transport(TransportError::Reconnecting)),
            "a stop is owed, so the request must be refused as retryable, got: {err}"
        );

        // And it clears the moment the stop is paid, so the gate is a
        // gate and not a latch.
        st.safety_debt_paid.fetch_add(1, Ordering::SeqCst);
        session.request(()).await.unwrap();

        session.close().await.unwrap();
        st.shutdown().await.unwrap();
    }

    // ----- Outage: how loudly the supervisor logs an attempt -----------
    //
    // The supervisor's log hangs off these counts (warn at the first
    // failure, debug after it, info on a recovery that follows a warning),
    // so the counts are what is asserted, not the log
    // (docs/skills/testing.md §6.8).

    #[test]
    fn an_outages_first_failed_attempt_is_counted_as_its_first() {
        let mut outage = Outage::default();
        assert_eq!(
            outage.attempt_failed(),
            1,
            "the first failure of an outage is the one that warns"
        );
        assert_eq!(outage.attempt_failed(), 2);
        assert_eq!(outage.attempt_failed(), 3);
    }

    #[test]
    fn a_recovery_reports_the_attempts_that_failed_before_it() {
        let mut outage = Outage::default();
        outage.attempt_failed();
        outage.attempt_failed();
        assert_eq!(outage.recovered(), Some(2));
    }

    #[test]
    fn the_failure_after_a_recovery_starts_a_new_outage() {
        let mut outage = Outage::default();
        outage.attempt_failed();
        outage.recovered();
        assert_eq!(
            outage.attempt_failed(),
            1,
            "a link lost again must warn again"
        );
    }

    #[test]
    fn a_recovery_with_no_failed_attempt_reports_nothing() {
        let mut outage = Outage::default();
        assert_eq!(
            outage.recovered(),
            None,
            "a link that came back on its first attempt was never warned about"
        );
        outage.attempt_failed();
        outage.recovered();
        assert_eq!(outage.recovered(), None, "a recovery is reported once");
    }

    /// The invariant `publish_recovery`'s refusal rests on, tested
    /// where it lives rather than through a race no caller can
    /// schedule.
    ///
    /// `commit_replacement` reads the debt inside the attempt;
    /// `publish_recovery` is the last look before clients are let back
    /// in, and it exists for the cleanup that lands in between. That
    /// ordering cannot be
    /// forced through the public API — `attempt_reconnect` cannot take
    /// `acquire_lock` (shutdown holds it while joining the supervisor
    /// that runs the attempt), and there is no seam between the
    /// attempt returning and the publish — so the gate is asserted
    /// directly.
    #[test]
    fn a_recovery_is_withheld_while_a_stop_is_owed() {
        let st = transport();

        // A cleanup landed behind the attempt's own check.
        st.safety_debt_incurred.fetch_add(1, Ordering::SeqCst);

        assert!(
            !st.publish_recovery(),
            "a transport with a stop owed must not be advertised as recovered"
        );
        assert!(
            !st.is_available(),
            "and the flag must be left as the attempt found it"
        );
    }

    #[test]
    fn a_recovery_is_published_once_the_stop_has_landed() {
        let st = transport();
        st.safety_debt_incurred.fetch_add(1, Ordering::SeqCst);
        st.reconnecting.store(true, Ordering::SeqCst);

        // The replay paid it.
        st.safety_debt_paid.fetch_max(1, Ordering::SeqCst);

        assert!(
            st.publish_recovery(),
            "a paid debt must not withhold recovery"
        );
        assert!(st.is_available());
        assert!(
            !st.is_reconnecting(),
            "and the recovering flag is cleared only by a publish that happened"
        );
    }

    /// Hooks whose shutdown hook parks until released, so a test can
    /// act while `shutdown` is inside it.
    fn parking_shutdown(entered: Arc<Notify>, release: Arc<Notify>) -> Hooks<NoCodec> {
        Hooks {
            on_cold_start: None,
            shutdown: Box::new(move |_| {
                let entered = Arc::clone(&entered);
                let release = Arc::clone(&release);
                Box::pin(async move {
                    entered.notify_one();
                    release.notified().await;
                })
            }),
            ..Hooks::noop()
        }
    }

    /// Hooks whose handshake parks on its `nth` call only, until
    /// released; every other call returns at once.
    fn handshake_parking_on(
        nth: u32,
        entered: Arc<Notify>,
        release: Arc<Notify>,
    ) -> Hooks<NoCodec> {
        let calls = Arc::new(AtomicU32::new(0));
        Hooks {
            handshake: Box::new(move |_| {
                let calls = Arc::clone(&calls);
                let entered = Arc::clone(&entered);
                let release = Arc::clone(&release);
                Box::pin(async move {
                    if calls.fetch_add(1, Ordering::SeqCst).saturating_add(1) == nth {
                        entered.notify_one();
                        release.notified().await;
                    }
                    Ok(())
                })
            }),
            ..Hooks::noop()
        }
    }

    /// A replacement published while the shutdown hook runs is what an
    /// attempt the supervisor's join did not reach would leave behind.
    /// It is written into the cell directly, under the slot guard as a
    /// publish would, because the attempt that would do it has to have
    /// outlived an aborted supervisor, which no test can schedule.
    #[tokio::test]
    async fn shutdown_closes_the_conduit_the_cell_holds_when_it_empties_the_slot() {
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let st = SharedTransport::new(
            Arc::new(AlwaysOpens),
            NoCodec,
            parking_shutdown(Arc::clone(&entered), Arc::clone(&release)),
        );
        st.start().await.unwrap();
        let stopping = tokio::spawn({
            let st = Arc::clone(&st);
            async move { st.shutdown().await }
        });
        entered.notified().await;

        let replacement = Arc::new(Connection::new(Box::new(Echo), NoCodec));
        {
            let slot = st.slot.lock().await;
            let cell = slot.as_ref().unwrap();
            *cell.write().await = Arc::clone(&replacement);
        }
        // The premise: the replacement is open and answering.
        replacement.request(()).await.unwrap();
        release.notify_one();
        stopping.await.unwrap().unwrap();

        let err = replacement.request(()).await.unwrap_err();
        assert!(
            err.to_string().contains("transport closed"),
            "the replacement keeps its port unless shutdown closes it, got: {err}"
        );
    }

    /// `shutdown` clears `available` before it joins the supervisor and
    /// again after. An attempt that finishes in between publishes a
    /// recovery over the first store, and only the second withdraws it.
    /// Left standing, a later `start()` would find the transport
    /// available and promote in place onto the slot `shutdown` emptied,
    /// and every `acquire()` would then fail for the rest of the process.
    #[tokio::test]
    async fn a_recovery_published_inside_the_shutdown_join_is_withdrawn_after_it() {
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        // The cold start's handshake is the first; the attempt's parks.
        let st = SharedTransport::new(
            Arc::new(AlwaysOpens),
            NoCodec,
            handshake_parking_on(2, Arc::clone(&entered), Arc::clone(&release)),
        );
        st.start().await.unwrap();

        // A failure on the wire wakes the supervisor into an attempt.
        st.reconnect_signal.notify_one();
        entered.notified().await;

        // Holding the supervisor's slot stops `shutdown` in
        // `take_supervisor`: past its first store, before its join.
        let supervisor = st.supervisor_state.lock().await;
        let stopping = tokio::spawn({
            let st = Arc::clone(&st);
            async move { st.shutdown().await }
        });
        while st.acquire_lock.try_lock().is_ok() {
            tokio::task::yield_now().await;
        }

        release.notify_one();
        while !st.is_available() {
            tokio::task::yield_now().await;
        }
        drop(supervisor);
        stopping.await.unwrap().unwrap();

        assert!(
            !st.is_available(),
            "the recovery published during shutdown must be withdrawn"
        );
        assert!(!st.is_reconnecting());
        st.start().await.unwrap();
        let session = st.acquire().await.unwrap();
        session.request(()).await.unwrap();
        session.close().await.unwrap();
        st.shutdown().await.unwrap();
    }

    /// The cold open drains a pending reconnect notification by
    /// enabling a `Notified` and dropping it without awaiting. That
    /// relies on `enable()` consuming the stored permit rather than
    /// handing it back on drop, which is the difference between a
    /// drain and a no-op — worth pinning here rather than trusting a
    /// reading of someone else's documentation.
    #[tokio::test]
    async fn enabling_and_dropping_a_notified_consumes_the_permit() {
        let signal = Notify::new();
        signal.notify_one();

        {
            let taken = signal.notified();
            tokio::pin!(taken);
            assert!(
                taken.as_mut().enable(),
                "the stored permit is there to take"
            );
        }

        assert!(
            tokio::time::timeout(Duration::from_millis(50), signal.notified())
                .await
                .is_err(),
            "nothing should be left for the next waiter"
        );
    }

    /// And the other half: a `Notified` that found no permit
    /// deregisters on drop, rather than staying in the wait list to
    /// catch a later notification meant for someone else.
    #[tokio::test]
    async fn dropping_an_unfilled_notified_leaves_the_next_one_to_it() {
        let signal = Notify::new();

        {
            let empty = signal.notified();
            tokio::pin!(empty);
            assert!(!empty.as_mut().enable(), "nothing stored yet");
        }

        signal.notify_one();

        assert!(
            tokio::time::timeout(Duration::from_millis(50), signal.notified())
                .await
                .is_ok(),
            "the notification must still be waiting for a real listener"
        );
    }

    /// `wait_until_serving` registers its `Notified` before it reads the
    /// state and awaits it only after, so a publication in between must
    /// still wake a future that has never been polled.
    #[tokio::test]
    async fn notify_waiters_wakes_a_notified_created_before_it_and_not_yet_polled() {
        let signal = Notify::new();
        let registered = signal.notified();
        signal.notify_waiters();
        assert!(
            tokio::time::timeout(Duration::from_millis(50), registered)
                .await
                .is_ok(),
            "a publication between the read and the wait would be lost"
        );
    }

    /// `is_serving` answers what the request gate does, including for a
    /// stop owed under flags that read healthy: the state the request
    /// gate's own test builds by hand.
    #[tokio::test]
    async fn the_transport_does_not_serve_while_a_stop_is_owed_whatever_the_flags_say() {
        let st = SharedTransport::new(Arc::new(AlwaysOpens), NoCodec, Hooks::noop());
        st.start().await.unwrap();
        let session = st.acquire().await.unwrap();
        assert!(
            st.is_serving(),
            "a started transport with nothing owed serves"
        );
        session.request(()).await.unwrap();

        st.safety_debt_incurred.fetch_add(1, Ordering::SeqCst);
        assert!(
            st.is_available() && !st.is_reconnecting(),
            "the flags must read healthy, or this is not the window under test"
        );
        assert!(
            !st.is_serving(),
            "a stop is owed, so the transport must not read as serving"
        );
        assert!(session.request(()).await.is_err(), "and the gate agrees");

        st.safety_debt_paid.fetch_add(1, Ordering::SeqCst);
        assert!(st.is_serving());
        session.request(()).await.unwrap();

        session.close().await.unwrap();
        st.shutdown().await.unwrap();
    }

    /// A recovery the publish gate withholds wakes nobody and leaves a
    /// wait for the transport to serve waiting; the recovery it lets
    /// through ends the wait.
    #[tokio::test]
    async fn a_withheld_recovery_wakes_nobody_and_leaves_a_wait_waiting() {
        let st = transport();
        st.reconnecting.store(true, Ordering::SeqCst);
        st.safety_debt_incurred.fetch_add(1, Ordering::SeqCst);
        let waiting = Arc::clone(&st);
        let waiter = tokio::spawn(async move { waiting.wait_until_serving().await });
        // Over a window that also lets the waiter reach its wait.
        let still_waiting = async |waiter: &tokio::task::JoinHandle<()>| {
            for _ in 0..20 {
                assert!(
                    !waiter.is_finished(),
                    "the wait ended on a transport that does not serve"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        still_waiting(&waiter).await;

        let woken = st.serving.notified();
        assert!(!st.publish_recovery(), "precondition: a stop is owed");
        tokio::time::timeout(Duration::from_millis(50), woken)
            .await
            .expect_err("a withheld recovery woke the waiters");
        still_waiting(&waiter).await;

        st.safety_debt_paid.fetch_add(1, Ordering::SeqCst);
        assert!(st.publish_recovery());
        tokio::time::timeout(Duration::from_secs(10), waiter)
            .await
            .expect("the published recovery never ended the wait")
            .unwrap();
    }
}
