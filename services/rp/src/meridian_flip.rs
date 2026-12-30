//! The Meridian Flip Watch (rp.md § Meridian Flip Watch).
//!
//! When a slew puts a German equatorial mount on the other pier side is
//! its driver's decision, so rp, which talks to the driver, owns the
//! flip. The watch reads the mount every `poll_interval` and finds the
//! flip due by the rule in [`due`]; it then emits `meridian_flip_due`
//! every pass until an orchestrator calls `acknowledge_meridian_flip`,
//! and [`run_flip`] moves the mount to the other side the way its driver
//! can. A flip nobody acknowledges by `ack_by`, and one that fails, is
//! unsafe: [`MeridianFlip::is_unsafe`] is what the `meridian-flip`
//! safety source reads, and the safety enforcer parks the mount.
//!
//! What the passes, the acknowledgement and the flip's outcome do to the
//! state lives in [`Core`], a state machine over `(pass, now)` with no
//! clock or device of its own.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ascom_alpaca::api::telescope::PierSide;
use ascom_alpaca::api::Telescope;
use ascom_alpaca::{ASCOMError, ASCOMErrorCode, ASCOMResult};
use jiff::Timestamp;
use serde::Serialize;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::config::MeridianFlipConfig;
use crate::equipment::EquipmentRegistry;
use crate::events::{EventBus, EventEnvelope};
use crate::mcp::inflight::Cancel;
use crate::mcp::internals::{poll_slewing_until_idle, PollIdleError};
use crate::motion_gate::MotionGate;
use jiff::SignedDuration;

/// How long one read of the mount has to answer.
const READ_BOUND: Duration = Duration::from_secs(5);

/// How long the flip waits for the guider to confirm its stop before it
/// moves the mount regardless — the bound the safety stop uses.
const STOP_GUIDING_BOUND: Duration = Duration::from_secs(15);

/// How many times the flip tries one of its reads before the read fails
/// the flip: a mount that misses one read is not one whose flip failed,
/// as the flip's `Slewing` poll tolerates a transient error too.
const FLIP_READ_ATTEMPTS: u32 = 3;

/// The pause between two tries of one of the flip's reads.
const FLIP_READ_RETRY_PAUSE: Duration = Duration::from_millis(100);

/// The flip's floor deadline, as a park's (rp.md § Event Envelope).
const MIN_FLIP_DEADLINE: Duration = Duration::from_secs(60);

/// The flip's deadline when the slew rate makes the predicted one
/// overflow.
const FLIP_DEADLINE_FALLBACK: Duration = Duration::from_secs(300);

/// A half turn of the right ascension axis, in degrees: the traverse the
/// flip's deadline is sized for.
const FLIP_TRAVERSE_DEG: f64 = 180.0;

/// A pier side the mount reports.
///
/// ASCOM's `PierSide` names the pointing state by the side of the pier
/// the mount is on: `East` "Normal pointing state - Mount on the East
/// side of pier (looking West)", `West` "Through the pole pointing state
/// - Mount on the West side of pier (looking East)".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    East,
    West,
}

impl Side {
    /// The side the flip takes the mount to.
    #[must_use]
    pub const fn other(self) -> Self {
        match self {
            Self::East => Self::West,
            Self::West => Self::East,
        }
    }

    /// The side `pier` names, `None` for `Unknown`.
    #[must_use]
    pub const fn of(pier: PierSide) -> Option<Self> {
        match pier {
            PierSide::East => Some(Self::East),
            PierSide::West => Some(Self::West),
            PierSide::Unknown => None,
        }
    }

    const fn pier(self) -> PierSide {
        match self {
            Self::East => PierSide::East,
            Self::West => PierSide::West,
        }
    }

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::East => "east",
            Self::West => "west",
        }
    }
}

/// What a driver says of a slew: the side it would land on, or nothing
/// (`DestinationSideOfPier` answered `NOT_IMPLEMENTED` or `Unknown`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prediction {
    Side(Side),
    CannotPredict,
}

/// What one pass read of a mount that tracks and reports its side.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pointing {
    pub side: Side,
    /// `SiderealTime − RightAscension`, folded into `[0 h, 24 h)`.
    pub hour_angle: f64,
    /// `DestinationSideOfPier` where the mount points.
    pub prediction: Prediction,
    /// `CanSetPierSide`. Read only when the rule needs it: on pier West
    /// past the meridian with the driver predicting pier West.
    pub can_set_pier_side: bool,
}

/// The due rule (rp.md § Meridian Flip Watch, "When the flip is due").
///
/// The driver predicts the other side for a slew to where the mount
/// points, or the mount is on pier West past the meridian and its driver
/// either cannot predict its slews or can set its pier side.
#[must_use]
pub fn due(pointing: &Pointing) -> bool {
    let predicts_other =
        matches!(pointing.prediction, Prediction::Side(side) if side != pointing.side);
    let past_meridian_on_west = pointing.side == Side::West
        && (0.0..12.0).contains(&pointing.hour_angle)
        && (pointing.prediction == Prediction::CannotPredict || pointing.can_set_pier_side);
    predicts_other || past_meridian_on_west
}

/// How the flip moves the mount.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    /// A slew to where the mount points.
    Slew,
    /// `SideOfPier` set to the other side.
    SetSideOfPier,
}

/// Choose how to take the mount from `from` to the other side.
///
/// A slew when the driver predicts the other side for it; else
/// `SideOfPier` when the driver can set it; else a slew when the driver
/// cannot predict. A driver that predicts the same side and cannot set
/// it has no flip to offer.
///
/// # Errors
///
/// Names the driver's refusal when it has no way to flip.
pub fn choose_method(
    from: Side,
    prediction: Prediction,
    can_set_pier_side: bool,
) -> Result<Method, String> {
    let to = from.other();
    if prediction == Prediction::Side(to) {
        return Ok(Method::Slew);
    }
    if can_set_pier_side {
        return Ok(Method::SetSideOfPier);
    }
    if prediction == Prediction::CannotPredict {
        return Ok(Method::Slew);
    }
    Err(format!(
        "the driver keeps pier {} for a slew to where the mount points and cannot set its pier \
         side",
        from.name()
    ))
}

/// Judge the flip from what the mount reports after it.
///
/// The flip has happened when the mount reports the side the flip took
/// it to and its driver, if it predicts, predicts that side too. A
/// driver whose prediction disagrees with the side it reports would read
/// due again at once, and flip back.
///
/// # Errors
///
/// Names the side the mount reports, or the disagreement.
pub fn verify(to: Side, reported: Option<Side>, prediction: Prediction) -> Result<(), String> {
    match reported {
        Some(side) if side == to => {}
        Some(side) => {
            return Err(format!(
                "the mount still reports pier {} after the move",
                side.name()
            ))
        }
        None => {
            return Err("the mount reports no pier side after the move".to_string());
        }
    }
    match prediction {
        Prediction::Side(side) if side != to => Err(format!(
            "the driver reports pier {} but predicts pier {} for a slew to where the mount points",
            to.name(),
            side.name()
        )),
        _ => Ok(()),
    }
}

/// What a pass of the watch found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pass {
    /// Parked, not tracking, no side, or a pointing the rule does not
    /// find due.
    NotDue,
    /// The flip is due; the mount is on this side.
    Due(Side),
    /// The mount slews: where it points is moving, so the pass decides
    /// nothing.
    Slewing,
    /// A read failed: the pass decides nothing.
    ReadFailed(String),
}

/// The watch's state (rp.md § Meridian Flip Watch, the state table).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlipState {
    Idle,
    Due { side: Side, ack_by: Timestamp },
    Flipping,
    Overdue,
    Failed,
}

impl FlipState {
    /// The state as `get_meridian_status` and an unacknowledged answer
    /// name it.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Due { .. } => "due",
            Self::Flipping => "flipping",
            Self::Overdue => "overdue",
            Self::Failed => "failed",
        }
    }

    /// Overdue or failed: the `meridian-flip` safety source reads unsafe.
    #[must_use]
    pub const fn is_unsafe(&self) -> bool {
        matches!(self, Self::Overdue | Self::Failed)
    }
}

/// What a transition asks the task to report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notice {
    /// Emit `meridian_flip_due`; `first` on the pass that found it due.
    Due {
        side: Side,
        ack_by: Timestamp,
        first: bool,
    },
    /// Emit `meridian_flip_overdue`.
    Overdue { side: Side, ack_by: Timestamp },
    /// The flip is no longer needed; the state was `from`.
    Cleared { from: &'static str },
}

/// The state machine over passes, acknowledgements and flip outcomes.
///
/// Every acknowledgement and every flip outcome moves `generation` on, so
/// a pass that began reading before one of them, and reports after it,
/// is dropped: what it read was the mount before the change.
#[derive(Debug)]
pub struct Core {
    state: FlipState,
    ack_timeout: SignedDuration,
    generation: u64,
    last_flip: Option<LastFlip>,
}

/// How the last acknowledged flip ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Complete,
    Failed,
}

/// The last acknowledged flip since rp started.
///
/// Its `operation_id`, which the acknowledgement answered, and how it
/// ended. `get_meridian_status` reports it, so an orchestrator learns the
/// outcome of its own flip from a read, whatever events it missed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LastFlip {
    pub operation_id: String,
    pub outcome: Outcome,
}

/// What `get_meridian_status` reports of the watch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlipStatus {
    pub state: FlipState,
    pub last_flip: Option<LastFlip>,
}

impl Core {
    #[must_use]
    pub fn new(ack_timeout: Duration) -> Self {
        Self {
            state: FlipState::Idle,
            ack_timeout: SignedDuration::try_from(ack_timeout).unwrap_or(SignedDuration::MAX),
            generation: 0,
            last_flip: None,
        }
    }

    #[must_use]
    pub const fn state(&self) -> &FlipState {
        &self.state
    }

    /// The generation a pass starting now reads under.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// One pass, read under `generation`, at `now`.
    pub fn observe(&mut self, pass: &Pass, generation: u64, now: Timestamp) -> Option<Notice> {
        if generation != self.generation {
            return None;
        }
        match (&self.state, pass) {
            // A flip still due at its deadline is overdue whatever the
            // pass read: a mount that cannot be read, or that another
            // client slews, is no reason to hold off the park.
            (FlipState::Due { side, ack_by }, Pass::ReadFailed(_) | Pass::Slewing)
                if now >= *ack_by =>
            {
                let (side, ack_by) = (*side, *ack_by);
                self.state = FlipState::Overdue;
                Some(Notice::Overdue { side, ack_by })
            }
            (_, Pass::ReadFailed(_) | Pass::Slewing)
            | (FlipState::Flipping, _)
            | (FlipState::Idle, Pass::NotDue)
            | (FlipState::Overdue | FlipState::Failed, Pass::Due(_)) => None,
            (FlipState::Idle, Pass::Due(side)) => {
                // A deadline past the calendar's end is a deadline never
                // reached, not one already passed.
                let ack_by = now.checked_add(self.ack_timeout).unwrap_or(Timestamp::MAX);
                self.state = FlipState::Due {
                    side: *side,
                    ack_by,
                };
                Some(Notice::Due {
                    side: *side,
                    ack_by,
                    first: true,
                })
            }
            (FlipState::Due { side, ack_by }, Pass::Due(_)) => {
                let (side, ack_by) = (*side, *ack_by);
                if now >= ack_by {
                    self.state = FlipState::Overdue;
                    Some(Notice::Overdue { side, ack_by })
                } else {
                    Some(Notice::Due {
                        side,
                        ack_by,
                        first: false,
                    })
                }
            }
            (FlipState::Due { .. } | FlipState::Overdue | FlipState::Failed, Pass::NotDue) => {
                let from = self.state.name();
                self.state = FlipState::Idle;
                Some(Notice::Cleared { from })
            }
        }
    }

    /// The orchestrator's acknowledgement: the side the mount is on when
    /// the flip was due, or the name of the state when it was not.
    ///
    /// # Errors
    ///
    /// The state's name when no flip is due.
    pub const fn acknowledge(&mut self) -> Result<Side, &'static str> {
        match self.state {
            FlipState::Due { side, .. } => {
                self.state = FlipState::Flipping;
                self.generation = self.generation.wrapping_add(1);
                Ok(side)
            }
            ref other => Err(other.name()),
        }
    }

    /// The outcome of the flip acknowledged under `operation_id`.
    pub fn finish(&mut self, operation_id: &str, flipped: bool) {
        let outcome = if flipped {
            self.state = FlipState::Idle;
            Outcome::Complete
        } else {
            self.state = FlipState::Failed;
            Outcome::Failed
        };
        self.last_flip = Some(LastFlip {
            operation_id: operation_id.to_owned(),
            outcome,
        });
        self.generation = self.generation.wrapping_add(1);
    }

    /// The last acknowledged flip's outcome, `None` before the first.
    #[must_use]
    pub const fn last_flip(&self) -> Option<&LastFlip> {
        self.last_flip.as_ref()
    }
}

/// The watch's state, shared by the polling task, the acknowledgement,
/// `get_meridian_status` and the `meridian-flip` safety source.
#[derive(Debug)]
pub struct MeridianFlip {
    poll_interval: Duration,
    core: Mutex<Core>,
}

impl MeridianFlip {
    #[must_use]
    pub fn new(config: &MeridianFlipConfig) -> Self {
        Self {
            poll_interval: config.poll_interval,
            core: Mutex::new(Core::new(config.ack_timeout)),
        }
    }

    fn core(&self) -> MutexGuard<'_, Core> {
        self.core.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[must_use]
    pub fn state(&self) -> FlipState {
        self.core().state().clone()
    }

    /// The state and the last acknowledged flip's outcome, read together.
    #[must_use]
    pub fn status(&self) -> FlipStatus {
        let core = self.core();
        FlipStatus {
            state: core.state().clone(),
            last_flip: core.last_flip().cloned(),
        }
    }

    /// Overdue or failed.
    #[must_use]
    pub fn is_unsafe(&self) -> bool {
        self.core().state().is_unsafe()
    }

    /// See [`Core::acknowledge`].
    ///
    /// # Errors
    ///
    /// The state's name when no flip is due.
    pub fn acknowledge(&self) -> Result<Side, &'static str> {
        self.core().acknowledge()
    }

    /// See [`Core::finish`].
    pub fn finish(&self, operation_id: &str, flipped: bool) {
        self.core().finish(operation_id, flipped);
    }

    /// Put the watch where a pass that found the flip due would leave it.
    #[cfg(test)]
    pub(crate) fn mark_due(&self, side: Side) {
        let mut core = self.core();
        let generation = core.generation();
        core.observe(&Pass::Due(side), generation, Timestamp::now());
    }
}

/// The polling task.
pub struct MeridianFlipWatch {
    flip: Arc<MeridianFlip>,
    equipment: Arc<EquipmentRegistry>,
    event_bus: Arc<EventBus>,
}

impl MeridianFlipWatch {
    #[must_use]
    pub const fn new(
        flip: Arc<MeridianFlip>,
        equipment: Arc<EquipmentRegistry>,
        event_bus: Arc<EventBus>,
    ) -> Self {
        Self {
            flip,
            equipment,
            event_bus,
        }
    }

    /// Read the mount every interval until cancelled (rp shutdown). The
    /// first pass is one full interval out, so nothing runs on the
    /// connect path.
    pub async fn run(self, cancel: CancellationToken) {
        info!(
            interval = ?self.flip.poll_interval,
            "meridian flip watch started"
        );
        let start = tokio::time::Instant::now()
            .checked_add(self.flip.poll_interval)
            .unwrap_or_else(tokio::time::Instant::now);
        let mut ticker = tokio::time::interval_at(start, self.flip.poll_interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = cancel.cancelled() => {
                    debug!("meridian flip watch stopped");
                    return;
                }
                _ = ticker.tick() => {}
            }
            self.pass_once().await;
        }
    }

    /// One pass: read the mount unless a flip is running, and report what
    /// the transition asks for.
    pub async fn pass_once(&self) {
        let generation = {
            let core = self.flip.core();
            if *core.state() == FlipState::Flipping {
                return;
            }
            core.generation()
        };
        let pass = match self
            .equipment
            .find_mount()
            .and_then(crate::equipment::MountEntry::device)
        {
            Some(mount) => read_pass(mount.as_ref()).await,
            None => Pass::ReadFailed("the mount has no device session".to_string()),
        };
        if let Pass::ReadFailed(e) = &pass {
            debug!(error = %e, "meridian flip watch: read failed; state kept");
        }
        let notice = self
            .flip
            .core()
            .observe(&pass, generation, Timestamp::now());
        if let Some(notice) = notice {
            self.report(notice);
        }
    }

    fn report(&self, notice: Notice) {
        match notice {
            Notice::Due {
                side,
                ack_by,
                first,
            } => {
                if first {
                    info!(
                        side_of_pier = side.name(),
                        %ack_by,
                        "meridian flip due; waiting for an orchestrator to acknowledge it"
                    );
                }
                self.event_bus.emit(
                    "meridian_flip_due",
                    serde_json::json!({
                        "side_of_pier": side,
                        "flip_to": side.other(),
                        "ack_by": rfc3339(ack_by),
                    }),
                );
            }
            Notice::Overdue { side, ack_by } => {
                warn!(
                    side_of_pier = side.name(),
                    %ack_by,
                    "meridian flip not acknowledged in time; rp parks the mount"
                );
                self.event_bus.emit(
                    "meridian_flip_overdue",
                    serde_json::json!({
                        "side_of_pier": side,
                        "ack_by": rfc3339(ack_by),
                    }),
                );
            }
            Notice::Cleared { from } => {
                debug!(from, "meridian flip no longer needed; watch idle");
            }
        }
    }
}

fn rfc3339(at: Timestamp) -> String {
    format!("{at:.0}")
}

/// One bounded read.
async fn bounded<T>(
    what: &str,
    read: impl std::future::Future<Output = ASCOMResult<T>>,
) -> Result<ASCOMResult<T>, String> {
    tokio::time::timeout(READ_BOUND, read)
        .await
        .map_err(|_| format!("{what} read timed out"))
}

/// A bounded read that must answer.
async fn must<T>(
    what: &str,
    read: impl std::future::Future<Output = ASCOMResult<T>>,
) -> Result<T, String> {
    bounded(what, read)
        .await?
        .map_err(|e| format!("{what} read failed: {e}"))
}

/// One of the reads a flip or a centring decides on, tried up to
/// [`FLIP_READ_ATTEMPTS`] times.
async fn retried<T, F, Fut>(mut read: F) -> Result<T, String>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, String>>,
{
    let mut attempt = 1;
    loop {
        match read().await {
            Ok(value) => return Ok(value),
            Err(e) if attempt >= FLIP_READ_ATTEMPTS => return Err(e),
            Err(e) => {
                debug!(attempt, error = %e, "a pier side read failed; trying again");
                attempt = attempt.saturating_add(1);
                tokio::time::sleep(FLIP_READ_RETRY_PAUSE).await;
            }
        }
    }
}

/// What `DestinationSideOfPier` says, `NOT_IMPLEMENTED` and `Unknown` as
/// [`Prediction::CannotPredict`].
fn prediction_of(answer: ASCOMResult<PierSide>) -> Result<Prediction, ASCOMError> {
    match answer {
        Ok(pier) => Ok(Side::of(pier).map_or(Prediction::CannotPredict, Prediction::Side)),
        Err(e) if e.code == ASCOMErrorCode::NOT_IMPLEMENTED => Ok(Prediction::CannotPredict),
        Err(e) => Err(e),
    }
}

async fn predict(mount: &dyn Telescope, ra: f64, dec: f64) -> Result<Prediction, String> {
    prediction_of(
        bounded(
            "DestinationSideOfPier",
            mount.destination_side_of_pier(ra, dec),
        )
        .await?,
    )
    .map_err(|e| format!("DestinationSideOfPier read failed: {e}"))
}

/// The side `SideOfPier` reports, `None` for `Unknown` or
/// `NOT_IMPLEMENTED`.
async fn reported_side(mount: &dyn Telescope) -> Result<Option<Side>, String> {
    match bounded("SideOfPier", mount.side_of_pier()).await? {
        Ok(pier) => Ok(Side::of(pier)),
        Err(e) if e.code == ASCOMErrorCode::NOT_IMPLEMENTED => Ok(None),
        Err(e) => Err(format!("SideOfPier read failed: {e}")),
    }
}

/// The sides a slew to `(ra, dec)` would take the mount from and to, or
/// `None` when it would stay on its side.
///
/// Compares `DestinationSideOfPier` for the target with `SideOfPier`. A
/// mount that reports no side, or whose driver cannot predict its slews,
/// leaves nothing to compare and answers `None` too.
///
/// # Errors
///
/// Names the read that kept failing.
pub async fn side_change_of_slew(
    mount: &dyn Telescope,
    ra: f64,
    dec: f64,
) -> Result<Option<(Side, Side)>, String> {
    let (reported, prediction) = tokio::try_join!(
        retried(|| reported_side(mount)),
        retried(|| predict(mount, ra, dec)),
    )?;
    Ok(match (reported, prediction) {
        (Some(from), Prediction::Side(to)) if from != to => Some((from, to)),
        _ => None,
    })
}

/// Read one pass (rp.md § Meridian Flip Watch, "What the watch reads").
pub async fn read_pass(mount: &dyn Telescope) -> Pass {
    match read_pointing(mount).await {
        Ok(Reading::Pointing(pointing)) if due(&pointing) => Pass::Due(pointing.side),
        Ok(Reading::Pointing(_) | Reading::NoFlip) => Pass::NotDue,
        Ok(Reading::Slewing) => Pass::Slewing,
        Err(e) => Pass::ReadFailed(e),
    }
}

/// What a pass read of the mount.
enum Reading {
    /// Parked, not tracking or reporting no side: no flip it could need.
    NoFlip,
    Slewing,
    Pointing(Pointing),
}

/// The pointing of a mount that could need a flip.
///
/// `Slewing` is read before `Tracking`: a driver that turns tracking off
/// as its park slew starts still reads as slewing, so an overdue flip
/// stays unsafe until the mount is parked.
async fn read_pointing(mount: &dyn Telescope) -> Result<Reading, String> {
    if must("AtPark", mount.at_park()).await? {
        return Ok(Reading::NoFlip);
    }
    if must("Slewing", mount.slewing()).await? {
        return Ok(Reading::Slewing);
    }
    if !must("Tracking", mount.tracking()).await? {
        return Ok(Reading::NoFlip);
    }
    let Some(side) = reported_side(mount).await? else {
        return Ok(Reading::NoFlip);
    };
    let ra = must("RightAscension", mount.right_ascension()).await?;
    let dec = must("Declination", mount.declination()).await?;
    let lst = must("SiderealTime", mount.sidereal_time()).await?;
    let hour_angle = (lst - ra).rem_euclid(24.0);
    if !hour_angle.is_finite() {
        return Err(format!(
            "no hour angle from SiderealTime {lst} and RightAscension {ra}"
        ));
    }
    let prediction = predict(mount, ra, dec).await?;
    let needs_can_set = side == Side::West
        && (0.0..12.0).contains(&hour_angle)
        && prediction == Prediction::Side(Side::West);
    let can_set_pier_side =
        needs_can_set && must("CanSetPierSide", mount.can_set_pier_side()).await?;
    Ok(Reading::Pointing(Pointing {
        side,
        hour_angle,
        prediction,
        can_set_pier_side,
    }))
}

/// What the flip needs of rp: the mount, the event bus, the motion gate
/// and the guider.
pub struct FlipContext {
    pub equipment: Arc<EquipmentRegistry>,
    pub event_bus: Arc<EventBus>,
    pub motion_gate: Arc<MotionGate>,
    pub guider: Option<Arc<dyn rp_guider::GuiderClient>>,
}

/// A flip that happened.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Flipped {
    pub side: Side,
    pub method: Method,
    pub ra: f64,
    pub dec: f64,
}

/// Run an acknowledged flip under `operation_id` and record its outcome
/// in `flip`: `meridian_flip_complete` and idle, or `meridian_flip_failed`
/// and failed, which the `meridian-flip` safety source reads as unsafe.
pub async fn run_flip(
    ctx: &FlipContext,
    flip: &MeridianFlip,
    from: Side,
    operation_id: &str,
    acknowledged_at: Timestamp,
    cancel: &Cancel,
) {
    let mut started_at = acknowledged_at;
    match flip_mount(ctx, from, operation_id, &mut started_at, cancel).await {
        Ok(flipped) => {
            info!(
                side_of_pier = flipped.side.name(),
                method = ?flipped.method,
                "meridian flip complete"
            );
            // The state first, so a client that reads it on the event
            // sees the outcome the event reports.
            flip.finish(operation_id, true);
            ctx.event_bus.emit_operation(EventEnvelope::complete(
                "meridian_flip",
                operation_id,
                started_at,
                serde_json::json!({
                    "side_of_pier": flipped.side,
                    "method": flipped.method,
                    "ra": flipped.ra,
                    "dec": flipped.dec,
                }),
            ));
        }
        Err(e) => {
            warn!(error = %e, "meridian flip failed; rp parks the mount");
            flip.finish(operation_id, false);
            ctx.event_bus.emit_operation(EventEnvelope::failed(
                "meridian_flip",
                operation_id,
                started_at,
                &e,
            ));
        }
    }
}

/// The flip's steps (rp.md § Meridian Flip Watch, "The flip").
async fn flip_mount(
    ctx: &FlipContext,
    from: Side,
    operation_id: &str,
    started_at: &mut Timestamp,
    cancel: &Cancel,
) -> Result<Flipped, String> {
    let _motion_permit = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(cancel.error()),
        permit = ctx.motion_gate.exclusive("meridian_flip") => permit,
    };
    stop_guiding(ctx).await;

    let entry = ctx
        .equipment
        .find_mount()
        .ok_or_else(|| "no mount configured".to_string())?;
    let mount = entry
        .device()
        .ok_or_else(|| "mount not connected".to_string())?;
    let settle = entry.config.settle_after_slew.unwrap_or_default();
    let (deadline, predicted_ms, max_ms) =
        flip_deadline(entry.config.slew_rate_arcsec_per_sec.value(), settle);

    let to = from.other();
    *started_at = Timestamp::now();
    ctx.event_bus.emit_operation(
        EventEnvelope::started(
            "meridian_flip",
            operation_id,
            *started_at,
            serde_json::json!({ "side_of_pier": from, "flip_to": to }),
        )
        .with_deadlines(predicted_ms, max_ms),
    );

    let ra = retried(|| must("RightAscension", mount.right_ascension())).await?;
    let dec = retried(|| must("Declination", mount.declination())).await?;
    let prediction = retried(|| predict(mount.as_ref(), ra, dec)).await?;
    let can_set_pier_side = if prediction == Prediction::Side(to) {
        false
    } else {
        retried(|| must("CanSetPierSide", mount.can_set_pier_side())).await?
    };
    let method = choose_method(from, prediction, can_set_pier_side)?;
    // The unsafe transition may have cancelled the flip while it stopped
    // guiding or read the mount; a move issued now would land on the park
    // the transition commands.
    if cancel.is_cancelled() {
        return Err(cancel.error());
    }
    debug!(
        ?method,
        from = from.name(),
        to = to.name(),
        "flipping the mount"
    );
    match method {
        Method::Slew => mount.slew_to_coordinates_async(ra, dec).await,
        Method::SetSideOfPier => mount.set_side_of_pier(to.pier()).await,
    }
    .map_err(|e| format!("failed to start the flip ({method:?}): {e}"))?;

    match poll_slewing_until_idle(mount.as_ref(), deadline, None, cancel).await {
        Ok(()) => {}
        Err(PollIdleError::Cancelled) => {
            if let Err(e) = mount.abort_slew().await {
                debug!(error = %e, "abort_slew after a cancelled flip failed");
            }
            return Err(cancel.error());
        }
        Err(PollIdleError::Timeout) => {
            if let Err(e) = mount.abort_slew().await {
                debug!(error = %e, "abort_slew after a flip past its deadline failed");
            }
            return Err(format!("the flip did not end within {deadline:?}"));
        }
        Err(PollIdleError::Read(e)) => {
            // The mount may still be moving; stop it rather than leave a
            // half-turn running that nothing watches.
            if let Err(abort) = mount.abort_slew().await {
                debug!(error = %abort, "abort_slew after a failed Slewing read failed");
            }
            return Err(format!("error polling mount slewing: {e}"));
        }
    }
    if !settle.is_zero() {
        tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(cancel.error()),
            () = tokio::time::sleep(settle) => {}
        }
    }

    let reported = retried(|| reported_side(mount.as_ref())).await?;
    let ra = retried(|| must("RightAscension", mount.right_ascension())).await?;
    let dec = retried(|| must("Declination", mount.declination())).await?;
    let prediction = retried(|| predict(mount.as_ref(), ra, dec)).await?;
    verify(to, reported, prediction)?;
    Ok(Flipped {
        side: to,
        method,
        ra,
        dec,
    })
}

/// Best-effort stop of guiding before the mount moves (rp.md § Meridian
/// Flip Watch, "The flip", step 2).
async fn stop_guiding(ctx: &FlipContext) {
    let Some(guider) = &ctx.guider else {
        return;
    };
    match tokio::time::timeout(STOP_GUIDING_BOUND, guider.stop_guiding()).await {
        Ok(Ok(_)) => {
            debug!("guiding stopped for the meridian flip");
            ctx.event_bus.emit(
                "guide_stopped",
                serde_json::json!({ "reason": "meridian_flip", "stop_reason": null }),
            );
        }
        Ok(Err(e)) => debug!(error = %e, "stop_guiding failed before the meridian flip"),
        Err(_) => debug!(
            bound = ?STOP_GUIDING_BOUND,
            "stop_guiding did not confirm before the meridian flip; flipping"
        ),
    }
}

/// The flip's deadline, sized as a park's.
///
/// `predicted = 180° / rate + settle`, `max = max(predicted × 2, 60 s)`.
/// Returns the poll deadline and the `(predicted_ms, max_ms)` pair for
/// `meridian_flip_started`; a rate that makes it overflow falls back to
/// 300 s.
#[must_use]
pub fn flip_deadline(rate_arcsec_per_sec: f64, settle: Duration) -> (Duration, u64, u64) {
    let predicted_secs = FLIP_TRAVERSE_DEG * 3600.0 / rate_arcsec_per_sec + settle.as_secs_f64();
    let max_secs = (predicted_secs * 2.0).max(MIN_FLIP_DEADLINE.as_secs_f64());
    let Ok(deadline) = Duration::try_from_secs_f64(max_secs) else {
        let fallback_ms = u64::try_from(FLIP_DEADLINE_FALLBACK.as_millis()).unwrap_or(u64::MAX);
        return (FLIP_DEADLINE_FALLBACK, fallback_ms, fallback_ms);
    };
    let predicted = Duration::try_from_secs_f64(predicted_secs).unwrap_or(deadline);
    (
        deadline,
        u64::try_from(predicted.as_millis()).unwrap_or(u64::MAX),
        u64::try_from(deadline.as_millis()).unwrap_or(u64::MAX),
    )
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
