//! The handshake, the start's own work, the poll and the safety work, on
//! the shared transport's hooks.
//!
//! - The **handshake** reads, on every open (the start and each
//!   reconnect): the buffer clear, `:V#` and the firmware gate, `:GR#`
//!   (on a short reply `:U#` once and `:GR#` again), and the reads that
//!   fill the state; then it judges the controller.
//! - **`on_cold_start`** runs at a start alone, never at a reconnect or a
//!   client's connect. On a mount that does not read parked it stops a
//!   move with no end of its own (`:Q#`), and on a controller judged
//!   uninitialized that is not parked it stops the blind tracking
//!   (`:RT9#`), each only after a fresh status read still shows it, and
//!   each confirmed by the status within `mount.start_stop_wait`.
//! - **The poll** reads every `transport.polling_interval`, the site and
//!   the clock every `transport.slow_read_interval`, judges the controller
//!   again, and runs the safety work: on a controller judged
//!   uninitialized that is not parked and tracks, `:RT9#` under the motion
//!   lock after a fresh status read, confirmed by the next tick. A tick
//!   that completes stamps the safety work's heartbeat; with none for
//!   `mount.safety_work_stall` while the transport serves, the safety work
//!   counts as stopped, which the device gates motion on.
//! - **A client's exchanges** go through the manager too, so that what a
//!   request reads is stored as the poll's reads are.
//!
//! Nothing here writes the site, the time, a rate or anything that ends a
//! park (`docs/services/ap-mount.md` § The tenet-3 contract).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ap_gto_protocol::status::MountCondition;
use ap_gto_protocol::{
    Command, Link as LinkCommand, ParkState, Precision, Read, Reply, StatusString, Stop,
    SupportedController,
};
use rusty_photon_shared_transport::{
    Connection, Hooks, Session, SessionError, SharedTransport, StateAssertion, TransportFactory,
    WhileOpen, WireTiming,
};
use tokio::sync::Mutex as AsyncMutex;
use tokio::time::{sleep, Instant};
use tracing::{debug, warn};

use crate::codec::{GtoCodec, GtoError};
use crate::config::Config;
use crate::controller::{ControllerCell, Identity};
use crate::error::ApMountError;
use crate::state_record::Verdict;

/// What every tick reads.
const TICK_READS: [Read; 7] = [
    Read::Status,
    Read::RightAscension,
    Read::Declination,
    Read::SiderealTime,
    Read::PierSide,
    Read::Altitude,
    Read::Azimuth,
];

/// What every slow read reads: the site and the clock.
const SLOW_READS: [Read; 5] = [
    Read::Latitude,
    Read::Longitude,
    Read::Date,
    Read::LocalTime,
    Read::UtcOffset,
];

/// What the handshake reads after the right ascension, which fills the
/// state.
const HANDSHAKE_READS: [Read; 12] = [
    Read::Declination,
    Read::Status,
    Read::Features,
    Read::SiderealTime,
    Read::PierSide,
    Read::Altitude,
    Read::Azimuth,
    Read::Latitude,
    Read::Longitude,
    Read::Date,
    Read::LocalTime,
    Read::UtcOffset,
];

/// The gap between two status reads that wait for a stop to show.
const CONFIRM_GAP: Duration = Duration::from_millis(200);

/// The conduit a hook or the poll speaks on.
#[derive(Clone, Copy)]
enum Wire<'a> {
    Hook(&'a Connection<GtoCodec>),
    Poll(&'a WhileOpen<GtoCodec>),
    Client(&'a Session<GtoCodec>),
}

impl Wire<'_> {
    async fn ask(&self, cmd: Command) -> Result<(Reply, WireTiming), SessionError<GtoError>> {
        match self {
            Self::Hook(c) => c.request_timed(cmd).await,
            Self::Poll(p) => p.request_timed(cmd).await,
            Self::Client(s) => s.request_timed(cmd).await,
        }
    }
}

/// What the hooks and the poll share.
#[derive(Debug)]
struct Context {
    controller: ControllerCell,
    motion: Arc<AsyncMutex<()>>,
    polling_interval: Duration,
    slow_read_interval: Duration,
    start_stop_wait: Duration,
    safety_work_stall: Duration,
    /// When the last tick completed, or the last handshake ended.
    heartbeat: Mutex<Instant>,
    /// Whether the safety work's stop has been logged since it last ran.
    stall_logged: AtomicBool,
}

impl Context {
    fn beat(&self) {
        *self
            .heartbeat
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Instant::now();
        if self.stall_logged.swap(false, Ordering::SeqCst) {
            debug!("the safety work runs again: motion is served");
        }
    }

    fn since_beat(&self) -> Duration {
        self.heartbeat
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .elapsed()
    }

    /// Asks `read` and stores the reply with the instant it arrived.
    async fn read(&self, wire: Wire<'_>, read: Read) -> Result<Reply, SessionError<GtoError>> {
        let (reply, timing) = wire.ask(Command::Read(read)).await?;
        let refused = self
            .controller
            .lock()
            .readings
            .store(&reply, timing.received_at);
        if refused {
            debug!(
                read = Command::Read(read).mnemonic(),
                "a reply older than the value held is not stored"
            );
        }
        Ok(reply)
    }

    /// A status read of its own, stored.
    async fn fresh_status(&self, wire: Wire<'_>) -> Result<StatusString, GtoError> {
        match self.read(wire, Read::Status).await? {
            Reply::Status(s) => Ok(s),
            _ => Err(GtoError::Mismatch { command: ":GOS#" }),
        }
    }

    fn cached_status(&self) -> Option<StatusString> {
        self.controller.lock().readings.status.get().cloned()
    }
}

/// A move with no end of its own: an axis moving with no goto in flight, on
/// a mount that does not read parked.
const fn move_without_end(s: &StatusString) -> bool {
    matches!(s.park_state(), ParkState::Unparked) && s.is_moving() && !s.is_slewing()
}

/// Tracking on a mount that does not read parked.
const fn tracking_unparked(s: &StatusString) -> bool {
    matches!(s.park_state(), ParkState::Unparked) && s.is_tracking()
}

/// The transport, the controller it reads into, and the motion lock.
pub struct MountManager {
    transport: Arc<SharedTransport<GtoCodec>>,
    controller: ControllerCell,
    motion: Arc<AsyncMutex<()>>,
    context: Arc<Context>,
    goto_silence: Duration,
}

impl MountManager {
    /// A manager whose transport opens through `factory`, reading into
    /// `controller`.
    #[must_use]
    pub fn new(
        config: &Config,
        factory: Arc<dyn TransportFactory>,
        controller: ControllerCell,
    ) -> Arc<Self> {
        let motion = Arc::new(AsyncMutex::new(()));
        let context = Arc::new(Context {
            controller: controller.clone(),
            motion: Arc::clone(&motion),
            polling_interval: config.transport.polling_interval,
            slow_read_interval: config.transport.slow_read_interval,
            start_stop_wait: config.mount.start_stop_wait,
            safety_work_stall: config.mount.safety_work_stall,
            heartbeat: Mutex::new(Instant::now()),
            stall_logged: AtomicBool::new(false),
        });
        let codec = GtoCodec::new(config.transport.goto_silence, config.transport.goto_settle);
        let transport = SharedTransport::new(factory, codec, hooks(&context));
        Arc::new(Self {
            transport,
            controller,
            motion,
            context,
            goto_silence: config.transport.goto_silence,
        })
    }

    /// `transport.polling_interval`.
    #[must_use]
    pub fn polling_interval(&self) -> Duration {
        self.context.polling_interval
    }

    /// `transport.goto_silence`, which also spaces a silent goto's two
    /// confirming reads.
    #[must_use]
    pub const fn goto_silence(&self) -> Duration {
        self.goto_silence
    }

    /// Whether the safety work counts as stopped: no completed tick for
    /// `mount.safety_work_stall` while the transport serves. The stop is
    /// logged once at `warn!`, until the next completed tick.
    #[must_use]
    pub fn safety_work_stopped(&self) -> bool {
        let serving = self.transport.is_available() && !self.transport.is_reconnecting();
        let stopped = serving && self.context.since_beat() >= self.context.safety_work_stall;
        if stopped && !self.context.stall_logged.swap(true, Ordering::SeqCst) {
            warn!(
                "the safety work has stopped: no poll completed within {:?}; no motion but Park \
                 and AbortSlew is served until it runs again",
                self.context.safety_work_stall
            );
        }
        stopped
    }

    /// Sends `cmd` on a client's session, storing a read's reply.
    ///
    /// # Errors
    ///
    /// The exchange's failure: the transport's, or a reply that does not
    /// decode.
    pub async fn ask(
        &self,
        session: &Session<GtoCodec>,
        cmd: Command,
    ) -> Result<(Reply, WireTiming), ApMountError> {
        let (reply, timing) = Wire::Client(session).ask(cmd).await?;
        if let Command::Read(read) = cmd {
            if self
                .controller
                .lock()
                .readings
                .store(&reply, timing.received_at)
            {
                debug!(
                    read = Command::Read(read).mnemonic(),
                    "a reply older than the value held is not stored"
                );
            }
        }
        Ok((reply, timing))
    }

    /// A status read of its own on a client's session, stored.
    ///
    /// # Errors
    ///
    /// The exchange's failure.
    pub async fn fresh_status(
        &self,
        session: &Session<GtoCodec>,
    ) -> Result<StatusString, ApMountError> {
        match self.ask(session, Command::Read(Read::Status)).await?.0 {
            Reply::Status(s) => Ok(s),
            _ => Err(ApMountError::Controller(GtoError::Mismatch {
                command: ":GOS#",
            })),
        }
    }

    /// Reads the status on a client's session until `shown` holds, within
    /// `mount.start_stop_wait`, and says whether it did.
    ///
    /// # Errors
    ///
    /// A status read's failure.
    pub async fn confirm(
        &self,
        session: &Session<GtoCodec>,
        shown: impl Fn(&StatusString) -> bool + Send + Sync,
    ) -> Result<bool, ApMountError> {
        let deadline = Instant::now().checked_add(self.context.start_stop_wait);
        loop {
            if shown(&self.fresh_status(session).await?) {
                return Ok(true);
            }
            if deadline.is_none_or(|d| Instant::now() >= d) {
                return Ok(false);
            }
            sleep(CONFIRM_GAP).await;
        }
    }

    /// The shared transport.
    #[must_use]
    pub const fn transport(&self) -> &Arc<SharedTransport<GtoCodec>> {
        &self.transport
    }

    /// The controller as the driver knows it.
    #[must_use]
    pub const fn controller(&self) -> &ControllerCell {
        &self.controller
    }

    /// The motion lock every request that moves or stops the mount takes.
    #[must_use]
    pub const fn motion_lock(&self) -> &Arc<AsyncMutex<()>> {
        &self.motion
    }
}

impl std::fmt::Debug for MountManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MountManager")
            .field("available", &self.transport.is_available())
            .field("reconnecting", &self.transport.is_reconnecting())
            .finish_non_exhaustive()
    }
}

fn hooks(context: &Arc<Context>) -> Hooks<GtoCodec> {
    let handshake_context = Arc::clone(context);
    let cold_start_context = Arc::clone(context);
    let poll_context = Arc::clone(context);
    Hooks {
        handshake: Box::new(move |conn| {
            let context = Arc::clone(&handshake_context);
            Box::pin(async move { handshake(&context, Wire::Hook(conn)).await })
        }),
        // No client's departure sends the mount anything.
        on_last_disconnect: Box::new(|_| Box::pin(async { StateAssertion::Asserted })),
        on_cold_start: Some(Box::new(move |conn| {
            let context = Arc::clone(&cold_start_context);
            Box::pin(async move { cold_start(&context, Wire::Hook(conn)).await })
        })),
        // A shutdown sends nothing: the mount goes on doing what it does.
        shutdown: Box::new(|_| Box::pin(async {})),
        while_open: Some(Box::new(move |poll| {
            let context = Arc::clone(&poll_context);
            Box::pin(async move { run_poll(&context, &poll).await })
        })),
    }
}

/// The handshake: reads, and `:U#` once where the port answers short.
async fn handshake(context: &Context, wire: Wire<'_>) -> Result<(), GtoError> {
    wire.ask(Command::Link(LinkCommand::ClearBuffer)).await?;
    let Reply::Version(version) = wire.ask(Command::Read(Read::Version)).await?.0 else {
        return Err(GtoError::Mismatch { command: ":V#" });
    };
    let firmware = SupportedController::try_from(version).map_err(|why| GtoError::Unsupported {
        reply: version.to_string(),
        reason: why.to_string(),
    })?;
    if right_ascension_precision(context, wire).await? == Precision::Short {
        debug!("the connection answers in short format; sending :U#");
        wire.ask(Command::Link(LinkCommand::LongFormat)).await?;
        if right_ascension_precision(context, wire).await? == Precision::Short {
            let reply = context
                .controller
                .lock()
                .readings
                .right_ascension
                .value()
                .map_or_else(String::new, |ra| ra.format(Precision::Short));
            return Err(GtoError::ShortAfterLongFormat { reply });
        }
    }
    let mut features = None;
    for read in HANDSHAKE_READS {
        if let Reply::Features(mask) = context.read(wire, read).await? {
            features = Some(mask);
        }
    }
    context.controller.lock().identity = Some(Identity {
        version,
        firmware,
        features,
    });
    let verdict = context.controller.judge();
    context.beat();
    debug!(%version, ?verdict, "handshake read the controller");
    Ok(())
}

async fn right_ascension_precision(
    context: &Context,
    wire: Wire<'_>,
) -> Result<Precision, GtoError> {
    match context.read(wire, Read::RightAscension).await? {
        Reply::RightAscension(r) => Ok(r.precision),
        _ => Err(GtoError::Mismatch { command: ":GR#" }),
    }
}

/// The start's own work: the stops the state the handshake read calls for,
/// each after a fresh read still shows it and each confirmed. A parked
/// controller is sent nothing.
async fn cold_start(context: &Context, wire: Wire<'_>) -> StateAssertion {
    let Some(status) = context.cached_status() else {
        warn!("the start found no status read by the handshake");
        return StateAssertion::NotAsserted;
    };
    let mut verdict = StateAssertion::Asserted;
    if move_without_end(&status) {
        verdict = verdict.and(
            stop_and_confirm(context, wire, Stop::Quit, move_without_end, |s| {
                !s.is_moving()
            })
            .await,
        );
    }
    let tracks = context
        .cached_status()
        .is_some_and(|s| tracking_unparked(&s));
    if tracks && context.controller.verdict() == Verdict::Uninitialized {
        verdict = verdict.and(
            stop_and_confirm(context, wire, Stop::TrackingOff, tracking_unparked, |s| {
                !s.is_tracking()
            })
            .await,
        );
    }
    verdict
}

/// Reads the status; where `calls_for` still holds and the stop is
/// stop-class on the park state just read, sends `stop` and reads the
/// status until `stopped` holds, within `mount.start_stop_wait`.
async fn stop_and_confirm(
    context: &Context,
    wire: Wire<'_>,
    stop: Stop,
    calls_for: fn(&StatusString) -> bool,
    stopped: fn(&StatusString) -> bool,
) -> StateAssertion {
    let command = Command::Stop(stop);
    let status = match context.fresh_status(wire).await {
        Ok(s) => s,
        Err(e) => {
            warn!("the start's status read failed: {e}");
            return StateAssertion::NotAsserted;
        }
    };
    if !calls_for(&status) || !command.is_stop_class_on(status.park_state()) {
        debug!(
            stop = command.mnemonic(),
            "a fresh status no longer calls for the stop"
        );
        return StateAssertion::Asserted;
    }
    debug!(stop = command.mnemonic(), "the start stops the mount");
    if let Err(e) = wire.ask(command).await {
        warn!(stop = command.mnemonic(), "the start's stop failed: {e}");
        return StateAssertion::NotAsserted;
    }
    let deadline = Instant::now().checked_add(context.start_stop_wait);
    loop {
        match context.fresh_status(wire).await {
            Ok(s) if stopped(&s) => {
                debug!(stop = command.mnemonic(), "the start's stop is confirmed");
                return StateAssertion::Asserted;
            }
            Ok(_) => {}
            Err(e) => {
                warn!(
                    stop = command.mnemonic(),
                    "the status after the start's stop failed: {e}"
                );
                return StateAssertion::NotAsserted;
            }
        }
        if deadline.is_none_or(|d| Instant::now() >= d) {
            warn!(
                stop = command.mnemonic(),
                "the start's stop was not confirmed by the status within {:?}",
                context.start_stop_wait
            );
            return StateAssertion::NotAsserted;
        }
        sleep(CONFIRM_GAP).await;
    }
}

/// What a tick carries over to the next.
#[derive(Debug, Default)]
struct PollMemory {
    /// The blind tracking's stop was sent at the last tick.
    stop_sent: bool,
    /// The fault the last status reported.
    fault: Option<MountCondition>,
}

async fn run_poll(context: &Context, poll: &WhileOpen<GtoCodec>) {
    let wire = Wire::Poll(poll);
    let mut last_slow = Instant::now();
    let mut memory = PollMemory::default();
    loop {
        let slow = last_slow.elapsed() >= context.slow_read_interval;
        if slow {
            last_slow = Instant::now();
        }
        if tick(context, wire, slow, &mut memory).await {
            context.beat();
        }
        tokio::select! {
            () = poll.cancelled() => return,
            () = sleep(context.polling_interval) => {}
        }
    }
}

/// One tick: the reads, the judgement and the safety work. Says whether it
/// completed, which takes its status read decoded: a wire failure ends a
/// tick uncompleted, and a status that did not decode leaves the safety
/// work judging the last one, which is no heartbeat.
async fn tick(context: &Context, wire: Wire<'_>, slow: bool, memory: &mut PollMemory) -> bool {
    let reads = TICK_READS.iter().chain(SLOW_READS.iter().filter(|_| slow));
    let mut status_read = false;
    for read in reads {
        match context.read(wire, *read).await {
            Ok(_) => status_read |= *read == Read::Status,
            // A wire failure wakes the supervisor, which cancels the poll.
            Err(SessionError::Transport(e)) => {
                debug!(
                    "the poll's {} failed on the wire: {e}",
                    Command::Read(*read).mnemonic()
                );
                return false;
            }
            Err(e) => debug!(
                "the poll's {} failed; the last good value is kept: {e}",
                Command::Read(*read).mnemonic()
            ),
        }
    }
    if !status_read {
        debug!("the poll's status did not decode; the tick does not complete");
        return false;
    }
    let verdict = context.controller.judge();
    let Some(status) = context.cached_status() else {
        return true;
    };
    let fault = status.fault();
    if fault.is_some() && fault != memory.fault {
        warn!(?fault, "the controller's status reports a fault");
    }
    memory.fault = fault;
    if verdict == Verdict::Uninitialized && tracking_unparked(&status) {
        stop_blind_tracking(context, wire, memory).await;
    } else {
        memory.stop_sent = false;
    }
    true
}

/// The uninitialized watch: `:RT9#` under the motion lock, after a fresh
/// status read still shows the controller unparked and tracking.
async fn stop_blind_tracking(context: &Context, wire: Wire<'_>, memory: &mut PollMemory) {
    if memory.stop_sent {
        warn!("the stop of an uninitialized controller's tracking was not confirmed; sending it again");
    }
    let _motion = context.motion.lock().await;
    let status = match context.fresh_status(wire).await {
        Ok(s) => s,
        Err(e) => {
            debug!("the safety work's status read failed: {e}");
            return;
        }
    };
    let command = Command::Stop(Stop::TrackingOff);
    if !tracking_unparked(&status) || !command.is_stop_class_on(status.park_state()) {
        memory.stop_sent = false;
        return;
    }
    match wire.ask(command).await {
        Ok(_) => {
            debug!("the safety work stopped an uninitialized controller's tracking");
            memory.stop_sent = true;
        }
        Err(e) => debug!("the safety work's :RT9# failed: {e}"),
    }
}

#[cfg(all(test, feature = "mock"))]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::simulator::state::{MountSeed, StatePatch};
    use crate::simulator::{Simulator, SimulatorFactory};
    use crate::state_record::StateRecord;

    fn config() -> Config {
        serde_json::from_value(json!({
            "transport": {"kind": "tcp", "host": "simulator.invalid", "port": 23,
                          "polling_interval": "200ms", "slow_read_interval": "5s"},
            "mount": {"site": {"latitude_degrees": 31.5475, "longitude_degrees": -99.3833},
                      "safety_work_stall": "5s"}
        }))
        .unwrap()
    }

    fn manager(sim: &Simulator, dir: &tempfile::TempDir) -> Arc<MountManager> {
        let (record, _) = StateRecord::open(dir.path().join("r.json"));
        let controller = ControllerCell::new(Arc::new(record), false);
        let factory = Arc::new(SimulatorFactory::new(sim.clone(), Duration::from_secs(2)));
        MountManager::new(&config(), factory, controller)
    }

    fn frames(sim: &Simulator) -> Vec<String> {
        sim.commands().into_iter().map(|f| f.frame).collect()
    }

    fn patch(mount: MountSeed, initialized: bool) -> StatePatch {
        StatePatch {
            mount: Some(mount),
            initialized: Some(initialized),
            auto_park: Some(false),
            ..StatePatch::default()
        }
    }

    #[tokio::test]
    async fn test_start_handshake_reads_the_firmware_and_judges_initialized() {
        let sim = Simulator::new();
        let dir = tempfile::tempdir().unwrap();
        let m = manager(&sim, &dir);
        m.transport().start().await.unwrap();
        let identity = m.controller().lock().identity.unwrap();
        assert_eq!(identity.firmware.revision(), 22);
        assert_eq!(m.controller().verdict(), Verdict::Initialized);
        m.transport().shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn test_start_short_connection_draws_one_long_format() {
        let sim = Simulator::with_state(&StatePatch {
            connections_answer: Some(crate::simulator::state::Format::Short),
            ..StatePatch::default()
        });
        let dir = tempfile::tempdir().unwrap();
        let m = manager(&sim, &dir);
        m.transport().start().await.unwrap();
        m.transport().shutdown().await.unwrap();
        let f = frames(&sim);
        assert_eq!(f.iter().filter(|x| *x == ":U#").count(), 1, "{f:?}");
    }

    #[tokio::test]
    async fn test_start_refuses_firmware_off_the_p02_line_naming_it() {
        let sim = Simulator::with_state(&StatePatch {
            firmware: Some("VCP4-P01-14".to_owned()),
            ..StatePatch::default()
        });
        let dir = tempfile::tempdir().unwrap();
        let m = manager(&sim, &dir);
        let err = m.transport().start().await.unwrap_err();
        assert!(err.to_string().contains("VCP4-P01-14"), "{err}");
    }

    #[tokio::test]
    async fn test_start_parked_mount_is_sent_only_reads() {
        let sim = Simulator::new();
        let dir = tempfile::tempdir().unwrap();
        let m = manager(&sim, &dir);
        m.transport().start().await.unwrap();
        m.transport().shutdown().await.unwrap();
        for f in sim.commands() {
            let c = Command::from_wire(f.frame.as_bytes()).unwrap();
            assert!(c.class().changes_nothing_on_the_mount(), "{}", f.frame);
        }
    }

    #[tokio::test]
    async fn test_start_stops_a_move_with_no_end_of_its_own() {
        let sim = Simulator::with_state(&patch(MountSeed::Moving, true));
        let dir = tempfile::tempdir().unwrap();
        let m = manager(&sim, &dir);
        m.transport().start().await.unwrap();
        m.transport().shutdown().await.unwrap();
        assert!(frames(&sim).contains(&":Q#".to_owned()));
        assert!(!sim.view().motion.moving);
    }

    #[tokio::test]
    async fn test_start_leaves_a_goto_in_flight() {
        let sim = Simulator::with_state(&patch(MountSeed::Slewing, true));
        let dir = tempfile::tempdir().unwrap();
        let m = manager(&sim, &dir);
        m.transport().start().await.unwrap();
        m.transport().shutdown().await.unwrap();
        assert!(!frames(&sim).contains(&":Q#".to_owned()));
    }

    #[tokio::test]
    async fn test_start_stops_an_uninitialized_controller_tracking() {
        let sim = Simulator::with_state(&patch(MountSeed::Tracking, false));
        let dir = tempfile::tempdir().unwrap();
        let m = manager(&sim, &dir);
        m.transport().start().await.unwrap();
        m.transport().shutdown().await.unwrap();
        assert_eq!(m.controller().verdict(), Verdict::Uninitialized);
        assert!(
            frames(&sim).contains(&":RT9#".to_owned()),
            "{:?}",
            sim.commands()
        );
        assert!(sim.view().tracking.is_none());
    }

    #[tokio::test]
    async fn test_start_keeps_an_initialized_mount_tracking() {
        let sim = Simulator::with_state(&patch(MountSeed::Tracking, true));
        let dir = tempfile::tempdir().unwrap();
        let m = manager(&sim, &dir);
        m.transport().start().await.unwrap();
        m.transport().shutdown().await.unwrap();
        assert!(!frames(&sim).contains(&":RT9#".to_owned()));
        assert!(sim.view().tracking.is_some());
    }

    #[tokio::test]
    async fn test_poll_stops_blind_tracking_found_mid_run() {
        let sim = Simulator::with_state(&patch(MountSeed::Tracking, true));
        let dir = tempfile::tempdir().unwrap();
        let m = manager(&sim, &dir);
        m.transport().start().await.unwrap();
        sim.apply(&patch(MountSeed::Tracking, false));
        let until = Instant::now() + Duration::from_secs(10);
        while sim.view().tracking.is_some() {
            assert!(Instant::now() < until, "the poll did not stop the tracking");
            sleep(Duration::from_millis(50)).await;
        }
        m.transport().shutdown().await.unwrap();
        assert!(frames(&sim).contains(&":RT9#".to_owned()));
    }
}
