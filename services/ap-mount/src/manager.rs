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
//!   lock after a fresh status read, confirmed by the next tick; then the
//!   guard, which on an initialized controller that tracks, is not parked
//!   or slewing and has no claim of the driver's on the slew slot, with no
//!   grace open, stops tracking past a limit (`crate::guard`): `:RT9#`
//!   under the motion lock after fresh reads still show it past one, every
//!   pulse chain ended, confirmed by the next tick and sent again until it
//!   is; then the park record's watch, which voids a holding record on any
//!   motion a tick shows, or on a reading of an initialized controller away
//!   from the recorded pose, each confirmed by fresh reads under the motion
//!   lock.
//!   The handshake voids it on the same readings. Voiding writes the state
//!   record and sends nothing. A tick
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
use tracing::{debug, info, warn};

use crate::codec::{GtoCodec, GtoError};
use crate::config::{Config, SiteConfig};
use crate::controller::{ControllerCell, Identity};
use crate::error::ApMountError;
use crate::guard::{Breach, GuardLimits};
use crate::motion::Motion;
use crate::park::{ParkSettings, PoseReading};
use crate::state_record::{ParkRecord, ParkRecordState, Verdict};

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

/// The reads a pose is judged from.
const POSE_READS: [Read; 4] = [
    Read::SiderealTime,
    Read::RightAscension,
    Read::Declination,
    Read::PierSide,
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
    /// The driver's own motion: the slot the guard holds off for, the
    /// pulse chains it ends and its grace.
    driver_motion: Arc<Motion>,
    park: ParkSettings,
    guard: GuardLimits,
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

    /// Why what has been read voids the park record, while it holds.
    fn park_record_void_reason(&self, verdict: Verdict) -> Option<String> {
        let record = self
            .controller
            .record()
            .park_record()
            .filter(|r| r.state == ParkRecordState::Holds)?;
        let (status, reading) = {
            let c = self.controller.lock();
            (
                c.readings.status.get().cloned(),
                PoseReading::from_readings(&c.readings),
            )
        };
        void_reason(&self.park, &record, &status?, reading.as_ref(), verdict)
    }
}

/// Why the readings void a park record that holds: any motion the status
/// shows, or, on an initialized controller, a reading away from the
/// recorded pose. `None` while they leave it holding.
///
/// Tracking is motion only on a mount that is not parked: a parked
/// controller's status can name a tracking rate, as rig2's power-up
/// capture reads `P2…`, and a parked mount does not track.
fn void_reason(
    park: &ParkSettings,
    record: &ParkRecord,
    status: &StatusString,
    reading: Option<&PoseReading>,
    verdict: Verdict,
) -> Option<String> {
    if shows_motion(status) {
        return Some("the mount read not parked, slewing or moving".to_owned());
    }
    if verdict == Verdict::Uninitialized {
        return None;
    }
    let pose = record.pose.and_then(|p| park.pose(p).ok())?;
    let reading = reading?;
    (!pose.holds(reading, &park.tolerance))
        .then(|| format!("the mount read away from the recorded pose {pose}: {reading}"))
}

/// Motion that voids the park record on the status alone: the mount not
/// parked, slewing or moving.
const fn shows_motion(s: &StatusString) -> bool {
    !matches!(s.park_state(), ParkState::Parked) || s.is_slewing() || s.is_moving()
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

/// The site difference at which a start warns: `rp`'s own fixed check.
const SITE_WARN_DEGREES: f64 = 0.01;

/// The transport, the controller it reads into, and the motion lock.
pub struct MountManager {
    transport: Arc<SharedTransport<GtoCodec>>,
    controller: ControllerCell,
    motion: Arc<AsyncMutex<()>>,
    context: Arc<Context>,
    goto_silence: Duration,
    /// The configured link, which a start that fails names.
    link: String,
    /// The configured site, which a start checks the controller's against.
    site: SiteConfig,
}

impl MountManager {
    /// A manager whose transport opens through `factory`, reading into
    /// `controller`, its guard judging `driver_motion`'s slot and ending its
    /// pulse chains.
    #[must_use]
    pub fn new(
        config: &Config,
        factory: Arc<dyn TransportFactory>,
        controller: ControllerCell,
        driver_motion: Arc<Motion>,
    ) -> Arc<Self> {
        let motion = Arc::new(AsyncMutex::new(()));
        let context = Arc::new(Context {
            controller: controller.clone(),
            motion: Arc::clone(&motion),
            driver_motion,
            park: ParkSettings::from_config(config),
            guard: GuardLimits::from(config.mount.guard.clone()),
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
            link: config.transport.link.to_string(),
            site: config.mount.site,
        })
    }

    /// Start the transport at service startup: open the link, run the
    /// handshake and the start's own work, and spawn the poll and the
    /// reconnect supervisor.
    ///
    /// A start that fails is logged and leaves the transport unstarted, so
    /// the service serves the mount as not connected until a client's
    /// connect runs the start again ([`ensure_serving`](Self::ensure_serving)).
    /// The controller may be off whenever its rig is idle, and a service
    /// that exited here would be restarted every few seconds until it
    /// answered, which no restart brings.
    pub async fn start(&self) {
        match self.transport.start().await {
            Ok(()) => self.report_serving(),
            Err(e) => {
                let error = ApMountError::from(e);
                warn!(
                    link = %self.link,
                    %error,
                    "the controller did not start; serving the mount as not connected until a client connects"
                );
            }
        }
    }

    /// Make the transport ready for the device's `Connected = true`: run
    /// the start on a transport no start has published, and refuse while
    /// the supervisor recovers a lost controller. The device calls it
    /// before it takes a session.
    ///
    /// The start at startup fails while the controller is unreachable, so
    /// a connect runs it again, its own work included, through the
    /// transport's [`start_at_connect`](SharedTransport::start_at_connect),
    /// which serialises the starts and never starts a transport whose
    /// supervisor owns the recovery of a lost controller.
    ///
    /// # Errors
    ///
    /// [`ApMountError::ControllerUnavailable`], naming the link, with the
    /// start's own error when the start fails (the transport stays
    /// unstarted for the next connect), or with `transport is reconnecting`
    /// while the supervisor recovers the controller.
    pub async fn ensure_serving(&self) -> Result<(), ApMountError> {
        let unstarted = !self.transport.is_service_lifetime();
        // The start runs in a task of its own, as a request's wire sequence
        // does: a client that hangs up drops its wait for the answer, never
        // the start and the stops its own work confirms.
        let transport = Arc::clone(&self.transport);
        let start = tokio::spawn(async move { transport.start_at_connect().await });
        let failed = match start.await {
            Ok(Ok(())) => None,
            Ok(Err(e)) => Some(ApMountError::from(e)),
            Err(e) => Some(ApMountError::Refused(format!(
                "the start did not finish: {e}"
            ))),
        };
        if let Some(source) = failed {
            debug!(link = %self.link, error = %source, "refusing a connect to the controller");
            return Err(ApMountError::ControllerUnavailable {
                link: self.link.clone(),
                source: Box::new(source),
            });
        }
        if unstarted {
            self.report_serving();
        }
        Ok(())
    }

    /// Logs the controller a start has just read, its firmware and the
    /// link it is served over, and warns on a site that differs from the
    /// configured one, which the start does not correct.
    fn report_serving(&self) {
        let (identity, site) = {
            let controller = self.controller.lock();
            (
                controller.identity,
                (
                    controller.readings.latitude.value(),
                    controller.readings.longitude.value(),
                ),
            )
        };
        if let Some(identity) = identity {
            info!(
                "serving an Astro-Physics {:?} on firmware {} over {}",
                identity.firmware.generation(),
                identity.version,
                self.link
            );
        }
        if let (Some(lat), Some(lon)) = site {
            let (lat, lon) = (lat.degrees(), lon.east_degrees());
            let want = self.site;
            let dlat = (lat - want.latitude_degrees).abs();
            let dlon = (lon - want.longitude_degrees + 180.0).rem_euclid(360.0) - 180.0;
            if dlat > SITE_WARN_DEGREES || dlon.abs() > SITE_WARN_DEGREES {
                warn!(
                    "the controller's site ({lat:.5}°, {lon:.5}°) differs from the configured site \
                     ({:.5}°, {:.5}°) by more than {SITE_WARN_DEGREES}°; nothing is written to the \
                     controller: correct the configuration, or initialize the controller after a \
                     power cycle",
                    want.latitude_degrees, want.longitude_degrees
                );
            }
        }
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
        // The poll goes past the request gate, so the stall counts while
        // its conduit is up — the two flags — and not only while clients'
        // requests are served: a stop owed under healthy flags still
        // leaves a poll that should be ticking.
        let conduit_up = self.transport.is_available() && !self.transport.is_reconnecting();
        let stopped = conduit_up && self.context.since_beat() >= self.context.safety_work_stall;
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

    /// The driver's own motion, which the guard shares with the device.
    #[must_use]
    pub fn driver_motion(&self) -> &Arc<Motion> {
        &self.context.driver_motion
    }

    /// The guard's limits.
    #[must_use]
    pub fn guard(&self) -> &GuardLimits {
        &self.context.guard
    }

    /// What the park and the park record are kept against.
    #[must_use]
    pub fn park(&self) -> &ParkSettings {
        &self.context.park
    }

    /// `mount.start_stop_wait`, which also bounds how long a request reads
    /// the status for its own stop to show.
    #[must_use]
    pub fn stop_wait(&self) -> Duration {
        self.context.start_stop_wait
    }

    /// A fresh reading of where the mount points, on a client's session:
    /// the sidereal time, the right ascension, the declination and the
    /// side, each stored.
    ///
    /// # Errors
    ///
    /// A read's failure.
    pub async fn fresh_reading(
        &self,
        session: &Session<GtoCodec>,
    ) -> Result<Option<PoseReading>, ApMountError> {
        for read in POSE_READS {
            self.ask(session, Command::Read(read)).await?;
        }
        Ok(PoseReading::from_readings(&self.controller.lock().readings))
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
    // A right ascension still short after :U# can be the controller's
    // rather than the port's: VCP4-P02-08 answers it short beside a long
    // declination until it is initialized, and whether it stays short after
    // :U# is not on record. The declination, read next, tells the two apart:
    // on a port still short it is short too.
    let mut right_ascension_short = false;
    if right_ascension_precision(context, wire).await? == Precision::Short {
        debug!("the connection answers in short format; sending :U#");
        wire.ask(Command::Link(LinkCommand::LongFormat)).await?;
        if right_ascension_precision(context, wire).await? == Precision::Short {
            debug!("the right ascension still reads short after :U#; the declination decides");
            right_ascension_short = true;
        }
    }
    let mut features = None;
    for read in HANDSHAKE_READS {
        match context.read(wire, read).await? {
            Reply::Features(mask) => features = Some(mask),
            Reply::Declination(dec)
                if right_ascension_short && dec.precision == Precision::Short =>
            {
                return Err(short_after_long_format(context));
            }
            _ => {}
        }
    }
    context.controller.lock().identity = Some(Identity {
        version,
        firmware,
        features,
    });
    let verdict = context.controller.judge();
    // Nothing moves the mount between the handshake's reads and this: no
    // client request is served while the conduit opens.
    if let Some(why) = context.park_record_void_reason(verdict) {
        context.controller.record().void_park_record(&why);
    }
    context.beat();
    debug!(%version, ?verdict, "handshake read the controller");
    Ok(())
}

/// The open's refusal of a port still short after its `:U#`, naming the
/// right ascension it read.
fn short_after_long_format(context: &Context) -> GtoError {
    let reply = context
        .controller
        .lock()
        .readings
        .right_ascension
        .value()
        .map_or_else(String::new, |ra| ra.format(Precision::Short));
    GtoError::ShortAfterLongFormat { reply }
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
    /// The guard's stop was sent at the last tick.
    guard_stop_sent: bool,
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
    if verdict == Verdict::Initialized {
        run_guard(context, wire, &status, memory).await;
    } else {
        memory.guard_stop_sent = false;
    }
    if context.park_record_void_reason(verdict).is_some() {
        void_park_record(context, wire).await;
    }
    true
}

/// The park record's watch: a tick whose readings void the record reads
/// them again under the motion lock, where a park, a resume or an
/// initialization writes a holding record, and voids it only if the fresh
/// readings still do. A tick's reads taken before a park's `:KA#` so never
/// void the record that park writes after them.
///
/// A status that shows motion voids the record on its own, so the position
/// is not read for it, and no position read that fails holds that void
/// back. Only a parked, still mount has its position read, and whole: the
/// hour angle is the sidereal time less the right ascension, and a parked
/// mount's right ascension advances with the sidereal time, so a right
/// ascension kept from an earlier read places the mount away from a pose
/// it never left. A read that fails ends the attempt, and the next tick
/// tries again.
async fn void_park_record(context: &Context, wire: Wire<'_>) {
    let _motion = context.motion.lock().await;
    let status = match context.fresh_status(wire).await {
        Ok(s) => s,
        Err(e) => {
            debug!("the park record's status read failed: {e}");
            return;
        }
    };
    if !shows_motion(&status) {
        for read in POSE_READS {
            if let Err(e) = context.read(wire, read).await {
                debug!("the park record's fresh read failed: {e}");
                return;
            }
        }
    }
    let verdict = context.controller.verdict();
    if let Some(why) = context.park_record_void_reason(verdict) {
        context.controller.record().void_park_record(&why);
    }
}

/// What the guard watches: a mount that is not parked, tracks and is not
/// slewing, with no claim of the driver's (a slew through its settle, or a
/// park) holding the slot.
fn guarded(context: &Context, status: &StatusString) -> bool {
    tracking_unparked(status) && !status.is_slewing() && !context.driver_motion.slot.is_claimed()
}

/// The guard, on an initialized controller: a tick whose readings are past
/// a limit, with no grace open, has the motion lock taken, the readings
/// read again, every pulse chain ended and `:RT9#` sent. The next tick
/// confirms the stop; one not confirmed is sent again, logged at `warn!`
/// each time. It sends nothing else: no park, no flip, no slew.
async fn run_guard(
    context: &Context,
    wire: Wire<'_>,
    status: &StatusString,
    memory: &mut PollMemory,
) {
    let breach = guarded(context, status)
        .then(|| {
            context
                .guard
                .breach_of(&context.controller.lock().readings, Instant::now())
        })
        .flatten();
    let Some(breach) = breach else {
        if memory.guard_stop_sent {
            debug!("the guard's stop is confirmed: tracking stopped");
        }
        memory.guard_stop_sent = false;
        return;
    };
    if context.driver_motion.grace.is_open(Instant::now()) {
        debug!(%breach, "the guard holds off: a grace after Tracking true is open");
        memory.guard_stop_sent = false;
        return;
    }
    let _motion = context.motion.lock().await;
    let Some((status, breach)) = guard_fresh_read(context, wire).await else {
        return;
    };
    let command = Command::Stop(Stop::TrackingOff);
    if !guarded(context, &status)
        || context.driver_motion.grace.is_open(Instant::now())
        || !command.is_stop_class_on(status.park_state())
    {
        debug!("the guard's fresh read no longer calls for its stop");
        memory.guard_stop_sent = false;
        return;
    }
    let Some(breach) = breach else {
        debug!("the guard's fresh read clears both limits");
        memory.guard_stop_sent = false;
        return;
    };
    context.driver_motion.pulses.end_all();
    if memory.guard_stop_sent {
        warn!(%breach, "the guard's stop of tracking was not confirmed; sending :RT9# again");
    } else {
        warn!("the guard stops tracking: {breach}");
    }
    match wire.ask(command).await {
        Ok(_) => {
            debug!("the guard sent :RT9#");
            memory.guard_stop_sent = true;
        }
        Err(e) => debug!("the guard's :RT9# failed: {e}"),
    }
}

/// The guard's read again under the motion lock: the status, the pointing,
/// the altitude and, under a horizon profile, the azimuth, each stored, and
/// the limit they are past. The azimuth is read with the altitude so that a
/// profile judges the altitude at the azimuth it was read at.
///
/// A reading whose reply does not decode keeps its last good value, as at
/// the tick, and the guard stands in for it (`GuardLimits::breach_of`), so
/// that no stop waits on a reading it plays no part in: the meridian limits
/// are judged on the pointing, and the horizon on the altitude and azimuth,
/// or on the position where they did not decode. A status that does not
/// decode ends the
/// attempt, since the status decides whether the stop may be sent at all,
/// and so does a failure on the wire, on which no stop reaches the mount;
/// the next tick tries again.
async fn guard_fresh_read(
    context: &Context,
    wire: Wire<'_>,
) -> Option<(StatusString, Option<Breach>)> {
    let status = match context.fresh_status(wire).await {
        Ok(s) => s,
        Err(e) => {
            debug!("the guard's status read failed: {e}");
            return None;
        }
    };
    let azimuth = context.guard.judges_azimuth().then_some(Read::Azimuth);
    for read in POSE_READS
        .into_iter()
        .chain(std::iter::once(Read::Altitude))
        .chain(azimuth)
    {
        match context.read(wire, read).await {
            Ok(_) => {}
            Err(SessionError::Transport(e)) => {
                debug!(
                    "the guard's fresh {} failed on the wire: {e}",
                    Command::Read(read).mnemonic()
                );
                return None;
            }
            Err(e) => debug!(
                "the guard's fresh {} failed; the last good value is kept: {e}",
                Command::Read(read).mnemonic()
            ),
        }
    }
    let breach = context
        .guard
        .breach_of(&context.controller.lock().readings, Instant::now());
    Some((status, breach))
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
        let controller = ControllerCell::new(Arc::new(record));
        let factory = Arc::new(SimulatorFactory::new(sim.clone(), Duration::from_secs(2)));
        let motion = Arc::new(Motion::new(Arc::new(Mutex::new(
            crate::motion::Choices::default(),
        ))));
        MountManager::new(&config(), factory, controller, motion)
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

    /// The AP1100's VCP4-P02-08 at a power-up: parked, uninitialized, on a
    /// connection that answers short until its `:U#`.
    fn ap1100_power_up() -> StatePatch {
        StatePatch {
            firmware: Some(crate::simulator::replies::AP1100_FIRMWARE.to_owned()),
            initialized: Some(false),
            mount: Some(MountSeed::Parked),
            connections_answer: Some(crate::simulator::state::Format::Short),
            ..StatePatch::default()
        }
    }

    #[tokio::test]
    async fn test_start_short_advancing_right_ascension_after_long_format_is_served_uninitialized()
    {
        let sim = Simulator::with_state(&StatePatch {
            mount: Some(MountSeed::Still),
            ra_when_uninitialized_and_still: Some(crate::simulator::state::RaWhenStill::Advances),
            // Two hours from the sidereal time, so the advancing right
            // ascension reads well away from 00:00.0.
            hour_angle_hours: Some(2.0),
            ..ap1100_power_up()
        });
        let dir = tempfile::tempdir().unwrap();
        let m = manager(&sim, &dir);
        m.transport().start().await.unwrap();
        assert_eq!(m.controller().verdict(), Verdict::Uninitialized);
        m.transport().shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn test_start_short_zero_right_ascension_after_long_format_is_served_uninitialized() {
        let sim = Simulator::with_state(&ap1100_power_up());
        let dir = tempfile::tempdir().unwrap();
        let m = manager(&sim, &dir);
        m.transport().start().await.unwrap();
        assert_eq!(m.controller().verdict(), Verdict::Uninitialized);
        m.transport().shutdown().await.unwrap();
        let f = frames(&sim);
        assert_eq!(f.iter().filter(|x| *x == ":U#").count(), 1, "{f:?}");
    }

    #[tokio::test]
    async fn test_start_refuses_a_port_short_after_long_format_reading_zero() {
        let sim = Simulator::with_state(&StatePatch {
            long_format_ignored: Some(true),
            ..ap1100_power_up()
        });
        let dir = tempfile::tempdir().unwrap();
        let m = manager(&sim, &dir);
        let err = m.transport().start().await.unwrap_err();
        assert!(err.to_string().contains("short format (00:00.0)"), "{err}");
    }

    #[tokio::test]
    async fn test_start_refuses_a_port_short_after_long_format() {
        let sim = Simulator::with_state(&StatePatch {
            connections_answer: Some(crate::simulator::state::Format::Short),
            long_format_ignored: Some(true),
            ..StatePatch::default()
        });
        let dir = tempfile::tempdir().unwrap();
        let m = manager(&sim, &dir);
        let err = m.transport().start().await.unwrap_err();
        assert!(err.to_string().contains("after :U#"), "{err}");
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

    /// A simulator whose controller holds `mount` behind a link that is
    /// down: every open is refused.
    fn unreachable(mount: MountSeed) -> Simulator {
        Simulator::with_state(&StatePatch {
            link: Some(crate::simulator::state::Link::Dropped),
            ..patch(mount, true)
        })
    }

    #[tokio::test]
    async fn test_a_start_that_fails_leaves_the_transport_unstarted() {
        let sim = unreachable(MountSeed::Tracking);
        let dir = tempfile::tempdir().unwrap();
        let m = manager(&sim, &dir);

        m.start().await;

        assert!(!m.transport().is_service_lifetime());
        assert!(!m.transport().is_available());
        assert!(frames(&sim).is_empty(), "{:?}", frames(&sim));
    }

    #[tokio::test]
    async fn test_a_connect_to_an_unreachable_controller_is_unavailable_naming_the_link() {
        let sim = unreachable(MountSeed::Tracking);
        let dir = tempfile::tempdir().unwrap();
        let m = manager(&sim, &dir);
        m.start().await;

        let err = m.ensure_serving().await.unwrap_err();

        let ApMountError::ControllerUnavailable { link, source } = &err else {
            panic!("expected ControllerUnavailable, got {err:?}");
        };
        assert_eq!(link, "tcp://simulator.invalid:23");
        assert!(
            matches!(**source, ApMountError::ConnectionFailed(_)),
            "the start's own error, got {source:?}"
        );
        assert!(!m.transport().is_service_lifetime());
    }

    #[tokio::test]
    async fn test_a_connect_once_the_controller_answers_runs_the_start_and_its_own_work() {
        let sim = unreachable(MountSeed::Moving);
        let dir = tempfile::tempdir().unwrap();
        let m = manager(&sim, &dir);
        m.start().await;
        sim.apply(&StatePatch {
            link: Some(crate::simulator::state::Link::Up),
            ..StatePatch::default()
        });

        m.ensure_serving().await.unwrap();

        assert!(m.transport().is_service_lifetime());
        assert!(m.controller().lock().identity.is_some());
        let f = frames(&sim);
        assert_eq!(
            f.iter().filter(|x| *x == ":Q#").count(),
            1,
            "the start's own work stops the move and sends nothing else: {f:?}"
        );
        assert!(!sim.view().motion.moving);
        m.transport().shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn test_a_connect_after_the_services_shutdown_opens_nothing() {
        let sim = unreachable(MountSeed::Moving);
        let dir = tempfile::tempdir().unwrap();
        let m = manager(&sim, &dir);
        m.start().await;
        m.transport().shutdown().await.unwrap();
        sim.apply(&StatePatch {
            link: Some(crate::simulator::state::Link::Up),
            ..StatePatch::default()
        });

        let err = m.ensure_serving().await.unwrap_err();

        assert!(
            matches!(err, ApMountError::ControllerUnavailable { .. }),
            "{err:?}"
        );
        assert!(err.to_string().contains("shut down"), "{err}");
        assert!(frames(&sim).is_empty(), "{:?}", frames(&sim));
        assert!(!m.transport().is_available());
    }

    #[tokio::test]
    async fn test_a_connect_dropped_mid_start_does_not_drop_the_start() {
        let sim = unreachable(MountSeed::Moving);
        let dir = tempfile::tempdir().unwrap();
        let m = manager(&sim, &dir);
        m.start().await;
        sim.apply(&StatePatch {
            link: Some(crate::simulator::state::Link::Up),
            ..StatePatch::default()
        });

        // The client hangs up once the connect has begun: one poll, then the
        // connect is dropped.
        {
            let mut connect = std::pin::pin!(m.ensure_serving());
            let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
            assert!(std::future::Future::poll(connect.as_mut(), &mut cx).is_pending());
        }

        tokio::time::timeout(Duration::from_secs(10), async {
            while !m.transport().is_service_lifetime() {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the start a dropped connect began never finished");
        assert!(frames(&sim).contains(&":Q#".to_owned()));
        assert!(!sim.view().motion.moving);
        m.transport().shutdown().await.unwrap();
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

    /// An initialized mount tracking at hour angle `ha` on the west side.
    fn tracking_west(ha: f64) -> StatePatch {
        StatePatch {
            hour_angle_hours: Some(ha),
            declination_degrees: Some(20.0),
            pier_side: Some(crate::simulator::state::Side::West),
            ..patch(MountSeed::Tracking, true)
        }
    }

    /// Waits until the simulator's mount stops tracking, within 10 s.
    async fn tracking_stops(sim: &Simulator) {
        let until = Instant::now() + Duration::from_secs(10);
        while sim.view().tracking.is_some() {
            assert!(
                Instant::now() < until,
                "the guard did not stop the tracking"
            );
            sleep(Duration::from_millis(50)).await;
        }
    }

    /// The frames that are not reads, by the protocol crate's class.
    fn non_reads(sim: &Simulator) -> Vec<String> {
        sim.commands()
            .into_iter()
            .filter(|f| {
                !Command::from_wire(f.frame.as_bytes())
                    .is_ok_and(|c| c.class().changes_nothing_on_the_mount())
            })
            .map(|f| f.frame)
            .collect()
    }

    #[tokio::test]
    async fn test_guard_stops_tracking_past_the_west_limit_with_rt9_alone() {
        let sim = Simulator::with_state(&tracking_west(1.0));
        let dir = tempfile::tempdir().unwrap();
        let m = manager(&sim, &dir);
        m.transport().start().await.unwrap();
        tracking_stops(&sim).await;
        m.transport().shutdown().await.unwrap();
        let sent = non_reads(&sim);
        assert!(!sent.is_empty(), "nothing but reads was sent");
        assert!(sent.iter().all(|f| f == ":RT9#"), "{sent:?}");
    }

    #[tokio::test]
    async fn test_guard_ends_every_pulse_chain_with_its_stop() {
        let sim = Simulator::with_state(&tracking_west(-1.0));
        let dir = tempfile::tempdir().unwrap();
        let m = manager(&sim, &dir);
        m.transport().start().await.unwrap();
        let now = Instant::now();
        let id = m
            .driver_motion()
            .pulses
            .start(
                crate::motion::Axis::Declination,
                now,
                now + Duration::from_secs(60),
            )
            .unwrap();
        sim.apply(&tracking_west(1.0));
        tracking_stops(&sim).await;
        m.transport().shutdown().await.unwrap();
        assert!(!m
            .driver_motion()
            .pulses
            .holds(crate::motion::Axis::Declination, id));
    }

    #[tokio::test]
    async fn test_guard_stops_tracking_below_the_floor() {
        let sim = Simulator::with_state(&StatePatch {
            hour_angle_hours: Some(-6.0),
            declination_degrees: Some(-20.0),
            ..patch(MountSeed::Tracking, true)
        });
        let dir = tempfile::tempdir().unwrap();
        let m = manager(&sim, &dir);
        m.transport().start().await.unwrap();
        tracking_stops(&sim).await;
        m.transport().shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn test_guard_holds_off_while_a_grace_is_open() {
        let sim = Simulator::with_state(&tracking_west(-1.0));
        let dir = tempfile::tempdir().unwrap();
        let m = manager(&sim, &dir);
        m.driver_motion().grace.open(Duration::from_secs(60));
        m.transport().start().await.unwrap();
        sim.apply(&tracking_west(1.0));
        sleep(Duration::from_secs(1)).await;
        m.transport().shutdown().await.unwrap();
        assert!(sim.view().tracking.is_some());
        assert!(!frames(&sim).contains(&":RT9#".to_owned()));
    }

    #[tokio::test]
    async fn test_guard_holds_off_while_a_claim_holds_the_slot() {
        let sim = Simulator::with_state(&tracking_west(-1.0));
        let dir = tempfile::tempdir().unwrap();
        let m = manager(&sim, &dir);
        let _claim = m.driver_motion().slot.try_claim().unwrap();
        m.transport().start().await.unwrap();
        sim.apply(&tracking_west(1.0));
        sleep(Duration::from_secs(1)).await;
        m.transport().shutdown().await.unwrap();
        assert!(sim.view().tracking.is_some());
        assert!(!frames(&sim).contains(&":RT9#".to_owned()));
    }

    #[tokio::test]
    async fn test_guard_leaves_a_counterweight_down_mount_west_of_the_meridian() {
        let sim = Simulator::with_state(&StatePatch {
            pier_side: Some(crate::simulator::state::Side::East),
            ..tracking_west(1.0)
        });
        let dir = tempfile::tempdir().unwrap();
        let m = manager(&sim, &dir);
        m.transport().start().await.unwrap();
        sleep(Duration::from_secs(1)).await;
        m.transport().shutdown().await.unwrap();
        assert!(sim.view().tracking.is_some());
    }

    /// A manager whose state record holds a park record at `park_3` that
    /// holds for its configuration.
    fn manager_with_record(sim: &Simulator, dir: &tempfile::TempDir) -> Arc<MountManager> {
        let settings = ParkSettings::from_config(&config());
        let reading = PoseReading {
            hour_angle_hours: -6.0,
            declination_degrees: 89.98,
            side: ap_gto_protocol::PierSide::West,
        };
        let record = crate::state_record::Record {
            park_record: Some(settings.holding_record(&reading, std::time::SystemTime::now())),
            ..crate::state_record::Record::default()
        };
        std::fs::write(
            dir.path().join("r.json"),
            serde_json::to_string(&record).unwrap(),
        )
        .unwrap();
        manager(sim, dir)
    }

    fn record_state(m: &MountManager) -> Option<ParkRecordState> {
        m.controller().record().park_record().map(|r| r.state)
    }

    #[tokio::test]
    async fn test_park_record_holds_through_a_start_at_the_pose() {
        let sim = Simulator::new();
        let dir = tempfile::tempdir().unwrap();
        let m = manager_with_record(&sim, &dir);
        m.transport().start().await.unwrap();
        sleep(Duration::from_millis(600)).await;
        assert_eq!(record_state(&m), Some(ParkRecordState::Holds));
        m.transport().shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn test_park_record_is_voided_by_a_start_away_from_the_pose() {
        let sim = Simulator::with_state(&StatePatch {
            mount: Some(MountSeed::Parked),
            hour_angle_hours: Some(2.0),
            declination_degrees: Some(30.0),
            ..StatePatch::default()
        });
        let dir = tempfile::tempdir().unwrap();
        let m = manager_with_record(&sim, &dir);
        m.transport().start().await.unwrap();
        let record = m.controller().record().park_record().unwrap();
        assert_eq!(record.state, ParkRecordState::Void);
        assert!(
            record.void_reason.unwrap().contains("away from"),
            "the handshake's reading voided it"
        );
        m.transport().shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn test_park_record_is_voided_by_motion_a_tick_shows() {
        let sim = Simulator::new();
        let dir = tempfile::tempdir().unwrap();
        let m = manager_with_record(&sim, &dir);
        m.transport().start().await.unwrap();
        sim.apply(&StatePatch {
            keypad_move: Some(crate::simulator::state::Direction::East),
            ..StatePatch::default()
        });
        let until = Instant::now() + Duration::from_secs(10);
        while record_state(&m) == Some(ParkRecordState::Holds) {
            assert!(Instant::now() < until, "the tick did not void the record");
            sleep(Duration::from_millis(50)).await;
        }
        m.transport().shutdown().await.unwrap();
        assert!(
            frames(&sim).iter().all(|f| {
                Command::from_wire(f.as_bytes())
                    .unwrap()
                    .class()
                    .changes_nothing_on_the_mount()
            }),
            "voiding sends nothing"
        );
    }

    #[tokio::test]
    async fn test_park_record_holds_through_a_power_up_parked_at_the_pose() {
        let sim = Simulator::new();
        let dir = tempfile::tempdir().unwrap();
        let m = manager_with_record(&sim, &dir);
        m.transport().start().await.unwrap();
        sim.apply(&StatePatch {
            power: Some(crate::simulator::state::Power::Cut),
            ..StatePatch::default()
        });
        sim.apply(&StatePatch {
            power: Some(crate::simulator::state::Power::On),
            link: Some(crate::simulator::state::Link::Up),
            ..StatePatch::default()
        });
        let until = Instant::now() + Duration::from_secs(20);
        while m.controller().verdict() == Verdict::Initialized {
            assert!(Instant::now() < until, "the power-up was not seen");
            sleep(Duration::from_millis(100)).await;
        }
        sleep(Duration::from_millis(600)).await;
        assert_eq!(
            record_state(&m),
            Some(ParkRecordState::Holds),
            "a parked controller's power-up status names a tracking rate and is no motion"
        );
        m.transport().shutdown().await.unwrap();
    }
}
