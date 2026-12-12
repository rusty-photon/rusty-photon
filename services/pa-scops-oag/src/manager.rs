//! Thin manager wrapping `SharedTransport<ScopsCodec>` plus the cached focuser
//! state the ASCOM device reads from.
//!
//! Refcount, slot, open/close transitions, command-lock arbitration, and
//! poll-task lifetime all live in
//! [`rusty_photon_shared_transport::SharedTransport`]. What stays here:
//!
//! * The Scops handshake (`#` identity check → `A` status to seed the cache).
//! * The polling-interval loop body that refreshes position + moving state from
//!   the `A` report.
//! * The cached state the ASCOM `Focuser` properties read (`position`,
//!   `is_moving`).
//!
//! Each `A` report is stored with the instant it was read off the wire, and
//! the cache keeps the report read last ([`ReadStamp`]). Requests take turns
//! on the wire, but each stores what it read after its turn ends, so a
//! poll's report can land after a newer one, or after a move this driver
//! has since sent. A report read before the cached one is dropped; one read
//! before a move was answered says nothing about that move, so it cannot
//! clear it.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use rusty_photon_shared_transport::{
    Connection, Hooks, ReadStamp, Session, SessionError, SharedTransport, StateAssertion,
    TransportFactory, WhileOpen,
};
use tokio::sync::RwLock;
use tokio::time::{interval, Instant};
use tracing::{debug, warn};

use crate::codec::{ScopsCodec, ScopsCodecError, ScopsResponse};
use crate::config::Config;
use crate::error::{Result, ScopsOagError};
use crate::protocol::{validate_echo, Command, ScopsStatus};

/// Cached state from the Scops OAG device.
#[derive(Debug, Clone, Default)]
pub struct CachedState {
    /// Current focuser position.
    pub position: Option<i64>,
    /// Target position for the in-flight move.
    pub target_position: Option<i64>,
    /// True between move start and the poll/refresh that observes the device
    /// reporting idle (or a successful Halt).
    pub is_moving: bool,
    /// When the position and the moving state were last brought up to date:
    /// the read of the report they came from, or the answer to a move or a
    /// halt. A report read before it is dropped.
    pub status_read: ReadStamp,
    /// Moves sent and not yet answered. While one is, a report cannot clear
    /// `is_moving`: it may have been read before the move reached the
    /// device. Counted by [`MoveInFlight`], which takes a move off the count
    /// however its request ends.
    pub moves_in_flight: Arc<AtomicU32>,
    /// Firmware version reported by the handshake's status report.
    pub firmware_version: Option<String>,
}

/// One move sent and not yet answered, on [`CachedState::moves_in_flight`]
/// for as long as it lives.
///
/// Dropping it takes the move off the count: on the echo, on a failure, or
/// with the caller's future when a client hangs up mid-request. A move
/// nobody waits for any more therefore cannot keep reports from clearing
/// `is_moving`.
struct MoveInFlight(Arc<AtomicU32>);

impl MoveInFlight {
    fn start(count: &Arc<AtomicU32>) -> Self {
        count.fetch_add(1, Ordering::SeqCst);
        Self(Arc::clone(count))
    }
}

impl Drop for MoveInFlight {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Manager that wraps the shared transport plus Scops-specific cached state.
/// One instance per process; the ASCOM device holds `Arc<FocuserManager>`.
pub struct FocuserManager {
    transport: Arc<SharedTransport<ScopsCodec>>,
    cached_state: Arc<RwLock<CachedState>>,
    /// The configured serial port, which a start that fails names.
    port: String,
}

impl FocuserManager {
    pub fn new(config: &Config, factory: Arc<dyn TransportFactory>) -> Arc<Self> {
        let cached_state = Arc::new(RwLock::new(CachedState::default()));
        let hooks = build_hooks(&cached_state, config.serial.polling_interval);
        let transport = SharedTransport::new(factory, ScopsCodec, hooks);
        Arc::new(Self {
            transport,
            cached_state,
            port: config.serial.port.clone(),
        })
    }

    /// Start the transport at service startup: open the port, run the
    /// handshake, and spawn the poll and the reconnect supervisor.
    ///
    /// A start that fails is logged and leaves the transport unstarted, so
    /// the service serves the focuser as not connected until a client's
    /// connect runs the start again ([`ensure_serving`](Self::ensure_serving)).
    /// The Scops OAG may be off whenever its rig is idle, and a service that
    /// exited here would be restarted every few seconds until it answered,
    /// which no restart brings.
    pub async fn start(&self) {
        if let Err(e) = self.transport.start().await {
            let error = ScopsOagError::from(e);
            warn!(
                port = %self.port,
                %error,
                "the Scops OAG did not start; serving it as not connected until a client connects"
            );
        }
    }

    /// Make the transport ready for the focuser's `Connected = true`: run
    /// the start on a transport no start has published, and refuse while
    /// the supervisor recovers a lost Scops OAG. The device calls it before
    /// it takes a session.
    ///
    /// The start at startup fails while the Scops OAG is absent, so a
    /// connect runs it again, through the transport's
    /// [`start_at_connect`](SharedTransport::start_at_connect), which
    /// serialises the starts and never starts a transport whose supervisor
    /// owns the recovery of a lost Scops OAG.
    ///
    /// # Errors
    ///
    /// [`ScopsOagError::Unavailable`], naming the port, with the start's own
    /// error when the start fails (the transport stays unstarted for the
    /// next connect), or with `transport is reconnecting` while the
    /// supervisor recovers the Scops OAG.
    pub async fn ensure_serving(&self) -> Result<()> {
        self.transport.start_at_connect().await.map_err(|e| {
            let source = ScopsOagError::from(e);
            debug!(port = %self.port, error = %source, "refusing a connect to the Scops OAG");
            ScopsOagError::Unavailable {
                port: self.port.clone(),
                source: Box::new(source),
            }
        })
    }

    /// Access the shared transport so the device can acquire sessions.
    #[must_use]
    pub const fn transport(&self) -> &Arc<SharedTransport<ScopsCodec>> {
        &self.transport
    }

    /// Cheap, non-blocking snapshot — true from a successful open to the start
    /// of a teardown or a reconnect.
    #[must_use]
    pub fn is_available(&self) -> bool {
        self.transport.is_available()
    }

    /// Clone the current cached state for read-only consumers.
    pub async fn get_cached_state(&self) -> CachedState {
        self.cached_state.read().await.clone()
    }

    /// Issue an absolute-move command and update the cached `is_moving` /
    /// `target_position`. The poll loop clears these once the device reports
    /// idle.
    ///
    /// On transport / echo failure the cache is rolled back to its pre-move
    /// state so a transient wire failure doesn't wedge ASCOM `IsMoving` at
    /// `true`. The rollback is gated by [`rollback_move_if_ours`] so a concurrent
    /// later call that committed a different target isn't clobbered.
    ///
    /// # Errors
    ///
    /// Returns the [`Session::request`] failure as a [`ScopsOagError`] — a
    /// transport error, a response the codec cannot decode, or an exhausted
    /// skip budget — or [`ScopsOagError::InvalidResponse`] if the echoed body
    /// is not `M:<pos>`. On every failure the cache is rolled back — unless
    /// a later concurrent call has already committed a different target, which
    /// the ownership-gated rollback leaves in place.
    pub async fn move_absolute(&self, session: &Session<ScopsCodec>, position: i64) -> Result<()> {
        // Set cache state before sending so a racing `is_moving` read can't
        // observe `is_moving == false` while the move is in flight.
        let in_flight = {
            let mut state = self.cached_state.write().await;
            state.target_position = Some(position);
            state.is_moving = true;
            MoveInFlight::start(&state.moves_in_flight)
        };
        let cmd = Command::MoveAbsolute { position };
        let outcome = session.request_timed(cmd.clone()).await;
        let mut state = self.cached_state.write().await;
        match outcome {
            Ok((ScopsResponse::Echo(echo), timing)) => {
                if let Err(e) = validate_echo(&cmd, &echo) {
                    rollback_move_if_ours(&mut state, position);
                    return Err(e);
                }
                // Date the move by its echo, so a report read before it —
                // one that may show the focuser idle before the move began —
                // cannot clear it.
                if !state.status_read.admit(timing.received_at) {
                    debug!("a report read after the move's echo is already cached");
                }
                // Off the count only now, with the cache still held: a report
                // read before the echo meets the echo's date, never a moment
                // with neither guard up.
                drop(in_flight);
            }
            Ok((other, _)) => {
                rollback_move_if_ours(&mut state, position);
                return Err(ScopsOagError::InvalidResponse(format!(
                    "MoveAbsolute returned non-echo frame: {other:?}"
                )));
            }
            Err(e) => {
                rollback_move_if_ours(&mut state, position);
                return Err(ScopsOagError::from(e));
            }
        }
        drop(state);
        debug!(position, "move command sent");
        Ok(())
    }

    /// Halt the in-flight move and clear `is_moving` / `target_position`.
    ///
    /// # Errors
    ///
    /// Returns the [`Session::request`] failure as a [`ScopsOagError`] — a
    /// transport error, a response the codec cannot decode, or an exhausted
    /// skip budget — with the cached move state left as it was.
    pub async fn abort(&self, session: &Session<ScopsCodec>) -> Result<()> {
        let (_, timing) = session
            .request_timed(Command::Halt)
            .await
            .map_err(ScopsOagError::from)?;
        let mut state = self.cached_state.write().await;
        // Date the halt by its answer, so a report read before it cannot
        // mark the focuser moving again.
        if !state.status_read.admit(timing.received_at) {
            debug!("a report read after the halt's answer is already cached");
        }
        state.is_moving = false;
        state.target_position = None;
        drop(state);
        debug!("halt command sent");
        Ok(())
    }

    /// Force-refresh the cached position + moving state by issuing an `A` status
    /// report — used by `is_moving` to avoid waiting up to one polling interval
    /// for move-completion detection.
    ///
    /// # Errors
    ///
    /// Returns the [`Session::request`] failure as a [`ScopsOagError`] — a
    /// transport error, a response the codec cannot decode (malformed `A`
    /// data included), or an exhausted skip budget; a decoded frame of the
    /// wrong variant is consumed by the skip budget rather than returned.
    /// The cache is left untouched on failure.
    pub async fn refresh_status(&self, session: &Session<ScopsCodec>) -> Result<()> {
        let (resp, timing) = session
            .request_timed(Command::Status)
            .await
            .map_err(ScopsOagError::from)?;
        let status = match resp {
            ScopsResponse::Status(s) => s,
            other => {
                return Err(ScopsOagError::InvalidResponse(format!(
                    "Status returned non-status frame: {other:?}"
                )));
            }
        };
        let mut state = self.cached_state.write().await;
        apply_status(&mut state, &status, timing.received_at);
        Ok(())
    }
}

fn build_hooks(
    cached_state: &Arc<RwLock<CachedState>>,
    poll_interval: Duration,
) -> Hooks<ScopsCodec> {
    let cs_handshake = Arc::clone(cached_state);
    let cs_poll = Arc::clone(cached_state);
    Hooks {
        handshake: Box::new(move |conn| {
            let cs = Arc::clone(&cs_handshake);
            Box::pin(handshake(conn, cs))
        }),
        on_last_disconnect: Box::new(|_| {
            // Nothing to assert: no device state has to hold while no
            // client is attached, so the answer is trivially yes.
            Box::pin(async { StateAssertion::Asserted })
        }),
        on_cold_start: None,
        shutdown: Box::new(|_| Box::pin(async {})),
        while_open: Some(Box::new(move |ctx| {
            let cs = Arc::clone(&cs_poll);
            Box::pin(poll_loop(ctx, cs, poll_interval))
        })),
    }
}

async fn handshake(
    conn: &Connection<ScopsCodec>,
    cached_state: Arc<RwLock<CachedState>>,
) -> std::result::Result<(), ScopsCodecError> {
    match conn.request(Command::Handshake).await? {
        ScopsResponse::Handshake => {}
        other => {
            return Err(ScopsCodecError::InvalidResponse(format!(
                "handshake returned non-handshake frame: {other:?}"
            )));
        }
    }

    let (status, read_at) = match conn.request_timed(Command::Status).await? {
        (ScopsResponse::Status(s), timing) => (s, timing.received_at),
        (other, _) => {
            return Err(ScopsCodecError::InvalidResponse(format!(
                "Status returned non-status frame: {other:?}"
            )));
        }
    };
    debug!(
        firmware = %status.firmware_version,
        position = status.position,
        "Scops OAG handshake"
    );

    let mut state = cached_state.write().await;
    // The cache outlives the conduit, so a reconnect after a link lost
    // mid-move finds a stale target; the device's `A` report is
    // authoritative for `is_moving`, so re-seed from it and drop the target.
    state.target_position = None;
    apply_status(&mut state, &status, read_at);
    state.firmware_version = Some(status.firmware_version);
    drop(state);
    Ok(())
}

async fn poll_loop(
    ctx: WhileOpen<ScopsCodec>,
    cached_state: Arc<RwLock<CachedState>>,
    poll_interval: Duration,
) {
    let mut ticker = interval(poll_interval);
    // Skip the immediate first tick — the handshake just populated the cache.
    ticker.tick().await;

    loop {
        tokio::select! {
            _ = ticker.tick() => {}
            () = ctx.cancelled() => {
                debug!("Scops OAG poll loop received cancellation");
                return;
            }
        }

        match ctx.request_timed(Command::Status).await {
            Ok((ScopsResponse::Status(s), timing)) => {
                let mut state = cached_state.write().await;
                apply_status(&mut state, &s, timing.received_at);
            }
            Ok((other, _)) => warn!("poll: Status returned unexpected variant: {other:?}"),
            Err(e) => session_err_to_warn("Status", &e),
        }
    }
}

fn session_err_to_warn(op: &str, err: &SessionError<ScopsCodecError>) {
    warn!(op, error = %err, "Scops OAG poll request failed");
}

/// Roll back the cache from `move_absolute`'s pre-send commit ONLY if the cache
/// still claims this caller's target (protects concurrent `move_absolute` calls
/// from clobbering each other).
fn rollback_move_if_ours(state: &mut CachedState, our_target: i64) {
    if state.target_position == Some(our_target) {
        state.is_moving = false;
        state.target_position = None;
    }
}

/// Apply an `A` status report read at `read_at` to the cache: position +
/// moving state come from the device, and a not-moving report clears the
/// target. The Scops reports `is_moving` directly (unlike qhy-focuser, which
/// infers it from position == target), so completion is read straight from
/// the device.
///
/// A report read before the cached state was brought up to date is
/// dropped. While a move is unanswered, a report updates the position only:
/// read before the move reached the device, its idle flag would clear a
/// move that is about to start, and `is_moving` would answer false without
/// asking the device again.
fn apply_status(state: &mut CachedState, status: &ScopsStatus, read_at: Instant) {
    if !state.status_read.admit(read_at) {
        debug!(
            position = status.position,
            "dropping a report read before the cached state"
        );
        return;
    }
    state.position = Some(status.position);
    if state.moves_in_flight.load(Ordering::SeqCst) > 0 {
        return;
    }
    state.is_moving = status.is_moving;
    if !status.is_moving {
        state.target_position = None;
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    //! Behaviour-level tests for the manager, driven through the mock transport
    //! factory. Race / refcount / rollback / while-open invariants are tested
    //! once for everyone in `rusty-photon-shared-transport`.

    use super::*;
    use crate::mock::MockScopsTransportFactory;

    fn make_manager() -> Arc<FocuserManager> {
        let factory = Arc::new(MockScopsTransportFactory::default());
        FocuserManager::new(&Config::default(), factory)
    }

    /// A manager over a mock Scops OAG powered by a file in `dir`, which
    /// does not exist yet: the Scops OAG starts unpowered.
    fn manager_unpowered_in(dir: &tempfile::TempDir) -> (Arc<FocuserManager>, std::path::PathBuf) {
        let power = dir.path().join("power");
        let factory = MockScopsTransportFactory::default().with_power_file(&power);
        (
            FocuserManager::new(&Config::default(), Arc::new(factory)),
            power,
        )
    }

    #[tokio::test]
    async fn a_start_that_fails_leaves_the_transport_unstarted() {
        let dir = tempfile::tempdir().unwrap();
        let (manager, _power) = manager_unpowered_in(&dir);

        manager.start().await;

        assert!(!manager.transport().is_service_lifetime());
        assert!(!manager.is_available());
    }

    #[tokio::test]
    async fn a_connect_to_an_absent_scops_oag_is_unavailable_naming_the_port() {
        let dir = tempfile::tempdir().unwrap();
        let (manager, _power) = manager_unpowered_in(&dir);
        manager.start().await;

        let err = manager.ensure_serving().await.unwrap_err();

        let ScopsOagError::Unavailable { port, source } = &err else {
            panic!("expected Unavailable, got {err:?}");
        };
        assert_eq!(port, &Config::default().serial.port);
        assert!(
            matches!(**source, ScopsOagError::ConnectionFailed(_)),
            "the start's own error, got {source:?}"
        );
        assert!(!manager.transport().is_service_lifetime());
    }

    #[tokio::test]
    async fn a_connect_once_the_scops_oag_is_present_starts_the_transport() {
        let dir = tempfile::tempdir().unwrap();
        let (manager, power) = manager_unpowered_in(&dir);
        manager.start().await;
        std::fs::write(&power, "").unwrap();

        manager.ensure_serving().await.unwrap();

        assert!(manager.transport().is_service_lifetime());
        assert!(manager.is_available());
        let state = manager.get_cached_state().await;
        assert_eq!(state.firmware_version.as_deref(), Some("1.2"));
        assert_eq!(state.position, Some(0));
        manager.transport().shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn acquire_runs_handshake_and_seeds_cache() {
        let manager = make_manager();
        let session = manager.transport().acquire().await.unwrap();
        assert!(manager.is_available());

        let state = manager.get_cached_state().await;
        assert_eq!(state.firmware_version.as_deref(), Some("1.2"));
        assert_eq!(state.position, Some(0));
        assert!(!state.is_moving);

        session.close().await.unwrap();
    }

    #[tokio::test]
    async fn handshake_resets_stale_move_state_from_prior_session() {
        let manager = make_manager();
        {
            let mut state = manager.cached_state.write().await;
            state.is_moving = true;
            state.target_position = Some(12345);
        }

        let session = manager.transport().acquire().await.unwrap();

        let state = manager.get_cached_state().await;
        assert!(!state.is_moving, "handshake must clear stale is_moving");
        assert_eq!(state.target_position, None);

        session.close().await.unwrap();
    }

    #[tokio::test]
    async fn move_absolute_sets_target_and_is_moving() {
        let manager = make_manager();
        let session = manager.transport().acquire().await.unwrap();

        manager.move_absolute(&session, 20000).await.unwrap();
        let state = manager.get_cached_state().await;
        assert_eq!(state.target_position, Some(20000));
        assert!(state.is_moving);

        session.close().await.unwrap();
    }

    #[tokio::test]
    async fn refresh_status_detects_move_completion_when_target_reached() {
        let manager = make_manager();
        let session = manager.transport().acquire().await.unwrap();

        // Mock snaps to target when within 1000 on each `A`; a 500-step move
        // completes on the first refresh.
        manager.move_absolute(&session, 500).await.unwrap();
        manager.refresh_status(&session).await.unwrap();

        let state = manager.get_cached_state().await;
        assert_eq!(state.position, Some(500));
        assert!(!state.is_moving);
        assert_eq!(state.target_position, None);

        session.close().await.unwrap();
    }

    #[tokio::test]
    async fn refresh_status_advances_but_stays_moving_when_target_unreached() {
        let manager = make_manager();
        let session = manager.transport().acquire().await.unwrap();

        manager.move_absolute(&session, 20000).await.unwrap();
        manager.refresh_status(&session).await.unwrap();

        let state = manager.get_cached_state().await;
        assert_eq!(state.position, Some(1000));
        assert!(state.is_moving);
        assert_eq!(state.target_position, Some(20000));

        session.close().await.unwrap();
    }

    #[tokio::test]
    async fn abort_clears_move_state() {
        let manager = make_manager();
        let session = manager.transport().acquire().await.unwrap();

        manager.move_absolute(&session, 50000).await.unwrap();
        manager.abort(&session).await.unwrap();

        let state = manager.get_cached_state().await;
        assert!(!state.is_moving);
        assert_eq!(state.target_position, None);

        session.close().await.unwrap();
    }

    #[tokio::test]
    async fn close_releases_transport() {
        let manager = make_manager();
        let session = manager.transport().acquire().await.unwrap();
        assert!(manager.is_available());
        session.close().await.unwrap();
        assert!(!manager.is_available());
    }

    #[test]
    fn rollback_move_if_ours_clears_when_target_matches() {
        let mut state = CachedState {
            target_position: Some(5000),
            is_moving: true,
            ..Default::default()
        };
        rollback_move_if_ours(&mut state, 5000);
        assert_eq!(state.target_position, None);
        assert!(!state.is_moving);
    }

    #[test]
    fn rollback_move_if_ours_skips_when_target_differs() {
        let mut state = CachedState {
            target_position: Some(9000),
            is_moving: true,
            ..Default::default()
        };
        rollback_move_if_ours(&mut state, 5000);
        assert_eq!(state.target_position, Some(9000));
        assert!(state.is_moving);
    }

    #[test]
    fn session_err_to_warn_logs_without_panicking() {
        session_err_to_warn(
            "Status",
            &SessionError::Transport(rusty_photon_shared_transport::TransportError::Eof),
        );
    }

    // ---- transport-failure rollback via a failing factory ------------------

    use rusty_photon_shared_transport::Codec as _;
    use transport_doubles::FailingFactory;

    fn make_manager_with_factory(
        factory: Arc<FailingFactory<MockScopsTransportFactory>>,
    ) -> Arc<FocuserManager> {
        let mut config = Config::default();
        config.serial.polling_interval = Duration::from_mins(5);
        FocuserManager::new(&config, factory)
    }

    #[tokio::test]
    async fn move_absolute_rolls_cache_back_on_transport_failure() {
        let factory = Arc::new(FailingFactory::new(MockScopsTransportFactory::default()));
        let manager = make_manager_with_factory(Arc::clone(&factory));
        let session = manager.transport().acquire().await.unwrap();

        factory.fail_next_send();
        let err = manager
            .move_absolute(&session, 5000)
            .await
            .expect_err("move_absolute should propagate the transport failure");
        assert!(
            matches!(err, ScopsOagError::Communication(_)),
            "expected Communication (Eof maps to it), got {err:?}"
        );

        let state = manager.get_cached_state().await;
        assert!(!state.is_moving, "cache should be rolled back");
        assert_eq!(state.target_position, None);

        session.close().await.unwrap();
    }

    #[tokio::test]
    async fn acquire_returns_err_and_keeps_cache_empty_when_handshake_fails() {
        let factory = Arc::new(FailingFactory::new(MockScopsTransportFactory::default()));
        let manager = make_manager_with_factory(Arc::clone(&factory));

        factory.fail_next_send();
        let err = manager
            .transport()
            .acquire()
            .await
            .expect_err("handshake failure should propagate out of acquire");
        let mapped = ScopsOagError::from(err);
        assert!(
            matches!(mapped, ScopsOagError::Communication(_)),
            "expected Communication, got {mapped:?}"
        );

        assert!(!manager.is_available(), "RollbackGuard should have fired");
        let state = manager.get_cached_state().await;
        assert_eq!(state.firmware_version, None);
        assert_eq!(state.position, None);
    }

    // ---- a poll against a move or a refresh -----------------------------

    use transport_doubles::HoldingFactory;

    /// How long a test waits for the cache to show a move before declaring
    /// the code under test stuck: a failure deadline, not a duration.
    const CACHE_DEADLINE: Duration = Duration::from_secs(10);

    fn make_manager_polling_fast(
        factory: &Arc<HoldingFactory<MockScopsTransportFactory>>,
    ) -> Arc<FocuserManager> {
        let mut config = Config::default();
        config.serial.polling_interval = Duration::from_millis(20);
        FocuserManager::new(&config, Arc::clone(factory) as Arc<dyn TransportFactory>)
    }

    #[tokio::test]
    async fn a_poll_read_before_a_move_does_not_clear_it() {
        let factory = Arc::new(HoldingFactory::new(MockScopsTransportFactory::default()));
        let manager = make_manager_polling_fast(&factory);
        let session = manager.transport().acquire().await.unwrap();
        assert!(!manager.get_cached_state().await.is_moving, "idle at start");

        // A poll's report is on the wire: the focuser idle at 0. The next
        // poll's is held too, so that its report — read after the move —
        // never reaches the cache before the assertion.
        factory.hold_next_reply_to(ScopsCodec.encode(&Command::Status));
        factory.reply_held().await;
        factory.hold_next_reply_to(ScopsCodec.encode(&Command::Status));

        // The move commits to the cache and waits for the wire; once the
        // commit shows, the poll's idle report goes on to be stored.
        let (moved, ()) = tokio::join!(manager.move_absolute(&session, 50000), async {
            tokio::time::timeout(CACHE_DEADLINE, async {
                while manager.get_cached_state().await.target_position != Some(50000) {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("the move never committed to the cache");
            factory.release_reply();
        });
        moved.unwrap();

        // The poll stores before its next request, which is now held.
        factory.reply_held().await;

        let state = manager.get_cached_state().await;
        assert!(
            state.is_moving,
            "a poll's report read before the move cleared it"
        );
        assert_eq!(state.target_position, Some(50000));

        factory.release_reply();
        session.close().await.unwrap();
    }

    #[tokio::test]
    async fn a_move_whose_caller_hangs_up_mid_request_does_not_hold_is_moving_up() {
        let factory = Arc::new(HoldingFactory::new(MockScopsTransportFactory::default()));
        let manager = make_manager_polling_fast(&factory);
        let session = manager.transport().acquire().await.unwrap();

        // The move's echo is held, and the caller goes away while it waits
        // — an HTTP client hanging up mid-request. The mock steps 1000 per
        // report, so the move to 1500 ends at the second report.
        let move_command = Command::MoveAbsolute { position: 1500 };
        factory.hold_next_reply_to(ScopsCodec.encode(&move_command));
        let mut moving = Box::pin(manager.move_absolute(&session, 1500));
        tokio::select! {
            result = &mut moving => panic!("the move ended with its echo held: {result:?}"),
            () = factory.reply_held() => {}
        }
        drop(moving);
        assert!(
            manager.get_cached_state().await.is_moving,
            "the move committed before its caller went away"
        );
        factory.release_reply();

        // Reports clear the move once the focuser says it is idle.
        tokio::time::timeout(CACHE_DEADLINE, async {
            while manager.get_cached_state().await.is_moving {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("is_moving stayed up after the move's caller went away");
        assert_eq!(manager.get_cached_state().await.position, Some(1500));

        session.close().await.unwrap();
    }

    #[tokio::test]
    async fn a_report_read_before_a_move_was_answered_does_not_clear_it_once_answered() {
        // A poll interval long enough that no poll runs during the test.
        let mut config = Config::default();
        config.serial.polling_interval = Duration::from_mins(5);
        let manager = FocuserManager::new(&config, Arc::new(MockScopsTransportFactory::default()));
        let session = manager.transport().acquire().await.unwrap();

        let read_before_the_move = Instant::now();
        manager.move_absolute(&session, 50000).await.unwrap();

        // The idle report a poll read before the move, stored only now.
        let idle_at_start = ScopsStatus {
            firmware_version: "1.2".to_string(),
            position: 0,
            is_moving: false,
        };
        let mut state = manager.cached_state.write().await;
        apply_status(&mut state, &idle_at_start, read_before_the_move);
        assert!(state.is_moving, "a report read before the move cleared it");
        assert_eq!(state.target_position, Some(50000));
        drop(state);

        session.close().await.unwrap();
    }

    #[tokio::test]
    async fn a_poll_read_before_a_refresh_does_not_replace_the_refreshed_arrival() {
        let factory = Arc::new(HoldingFactory::new(MockScopsTransportFactory::default()));
        let manager = make_manager_polling_fast(&factory);
        let session = manager.transport().acquire().await.unwrap();

        // The mock steps 1000 per report: the poll's read lands at 1000,
        // still moving, and the next read arrives at 1500.
        manager.move_absolute(&session, 1500).await.unwrap();
        factory.hold_next_reply_to(ScopsCodec.encode(&Command::Status));
        factory.reply_held().await;

        // With the cache held, the poll reads its report and cannot store
        // it; `is_moving`'s refresh goes on the wire behind it, reads the
        // arrival and lands first — what a poll task slow to run again on a
        // loaded host does.
        let mut cache = manager.cached_state.write().await;
        factory.release_reply();
        let (refreshed, timing) = session.request_timed(Command::Status).await.unwrap();
        let ScopsResponse::Status(refreshed) = refreshed else {
            panic!("A answered by {refreshed:?}");
        };
        assert_eq!(refreshed.position, 1500, "the refresh read the arrival");
        assert!(!refreshed.is_moving);
        apply_status(&mut cache, &refreshed, timing.received_at);

        // The poll stores next, and its next report is the sign it has.
        factory.hold_next_reply_to(ScopsCodec.encode(&Command::Status));
        drop(cache);
        factory.reply_held().await;

        let state = manager.get_cached_state().await;
        assert_eq!(
            state.position,
            Some(1500),
            "a poll's report read before the refresh replaced the arrival"
        );
        assert!(!state.is_moving, "a stale report marked the focuser moving");

        factory.release_reply();
        session.close().await.unwrap();
    }
}
