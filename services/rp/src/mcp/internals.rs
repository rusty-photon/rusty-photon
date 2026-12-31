//! Cross-category helper methods on `McpHandler` that more than one
//! tool category needs, plus the small private types and free
//! functions they share.
//!
//! Kept in one file so changes that touch the capture/measure pipeline
//! land in one place.
//!
//! `pub(crate)` is the visibility we use for items called from sibling
//! `built_in/<category>.rs` files (e.g. `do_capture` is called from
//! both `built_in/camera.rs` and `built_in/center_on_target.rs`). The
//! `crate::mcp` module is private to the
//! crate, so `pub(crate)` does not widen the public API.

use std::sync::Arc;
use std::time::Duration;

use ascom_alpaca::api::camera::{CameraState, ImageArray};
use ascom_alpaca::api::{Camera, Focuser};
use jiff::SignedDuration;
use jiff::Timestamp;
use ndarray::ArrayView2;
use rp_exposure_model::Adu;
use rp_fits::writer::Keyword;
use tokio::sync::{oneshot, OwnedRwLockReadGuard};
use tokio::time::Instant;
use tracing::{debug, warn};
use uuid::Uuid;

use rp_vocabulary::{Binning, FrameType};

use crate::config::naming_template;
use crate::equipment::camera::{optional_read, reportable_temperature, CameraInvariants};
use crate::equipment::trains::TrainDeviceKind;
use crate::equipment::{DeviceSlot, SlotGuard};
use crate::events::{EventBus, EventEnvelope};
use crate::exposure_model::CameraIdentity;
use crate::imaging::tools::center_on_target::{SlewFailure, SolveFailure};
use crate::imaging::{self, BackgroundStats, DetectionParams, Star};
use crate::meridian_flip::Side;
use crate::persistence::fits_header;
use crate::persistence::{
    self, CachedImage, CachedPixels, ExposureDocument, MountPointing, ResolvedDocument,
};
use crate::train_lease::{Admission, LeaseCall, Reach, CAMERA};

use super::built_in::camera::ReadoutModeRequest;
use super::frame_writes::{AfterDownload, AnswerAt, FrameKey, MeasurePolicy, WrittenFrame};
use super::gate;
use super::handler::McpHandler;
use super::inflight::Cancel;
use super::progress::{ProgressEmitter, PROGRESS_INTERVAL};
use super::rig_state::{self, Framing, GuidingStartRead, RigState};
use super::slew_travel;
use super::target_locks::Together;

/// What a move, rotation or filter change holds while it runs (see
/// [`McpHandler::device_hold`]); dropping it gives the slot back and
/// ends the call under a lease. Empty for a device rp has no entry for.
#[must_use = "dropping it gives the device's slot back"]
pub(crate) struct DeviceHold {
    _slot: Option<SlotGuard>,
    _call: Option<LeaseCall>,
}

/// The tool that moves a device of `kind`, which leads a lease's
/// refusal of the move.
fn device_tool(kind: &str) -> &'static str {
    match kind {
        "focuser" => "move_focuser",
        "filter wheel" => "set_filter",
        "rotator" => "move_rotator",
        _ => "the call",
    }
}

/// Backstop grace added to the requested exposure `duration` to bound
/// `do_capture`'s readout wait. An Alpaca camera can *fail* an exposure
/// — transition `CameraState` to `Error` and leave `ImageReady` false
/// (e.g. `sky-survey-camera` when its follow-mode mount read or survey
/// fetch times out) — or, more rarely, wedge in `Exposing`. The poll
/// loop treats `Error` as terminal; this grace caps the wait even when a
/// camera never reports either readiness or error. 120 s matches the
/// `move_focuser` fallback ceiling ([`FOCUSER_DEADLINE_FALLBACK`]) and
/// comfortably covers real readout/download latency on top of the
/// exposure itself.
const CAPTURE_READOUT_GRACE: Duration = Duration::from_mins(2);

/// Default per-camera readout + download estimate used to size the
/// predictive exposure deadline (rp.md § Event Envelope) when
/// `camera.readout_time_estimate` is omitted. Conservative (slow side)
/// so the advertised `predicted` over-estimates rather than
/// under-estimates — the Sentinel watchdog must not flag a
/// healthy-but-slow readout. A fast USB-3 CMOS reads out in well
/// under a second; this 15 s default is sized for an unconfigured slow
/// USB-2 CCD, and a real rig sets a tighter value per camera.
const DEFAULT_READOUT_TIME_ESTIMATE: Duration = Duration::from_secs(15);

/// Additive slack over the exposure `predicted` for the advertised
/// hard-ceiling `max`: `max = duration + readout_time_estimate +
/// EXPOSURE_READOUT_HEADROOM`. Covers a slow USB-2 download tail beyond the
/// per-camera estimate. This sizes only the deadline carried on the
/// `exposure_started` envelope (which the Sentinel watchdog tracks) — rp's
/// own readout backstop is the separate, deliberately more generous
/// [`CAPTURE_READOUT_GRACE`]; the camera driver owns enforcement.
const EXPOSURE_READOUT_HEADROOM: Duration = Duration::from_secs(30);

/// Size the predictive exposure deadline for the `exposure_started`
/// envelope: `predicted = duration + readout_estimate`, `max = predicted +
/// EXPOSURE_READOUT_HEADROOM`. Pure millisecond math returning the
/// `(predicted_ms, max_ms)` envelope pair. Unlike the slew/park/focuser
/// helpers it takes no `&self` and never fails: the camera is already
/// resolved at the `do_capture` call site, there is no pre-op device read,
/// and rp does not enforce this deadline (so it returns no poll `Duration`).
/// Saturating arithmetic keeps an absurd operator-supplied `duration` from
/// overflowing rather than panicking.
pub(crate) fn exposure_deadlines(duration: Duration, readout_estimate: Duration) -> (u64, u64) {
    let predicted = duration.saturating_add(readout_estimate);
    let max = predicted.saturating_add(EXPOSURE_READOUT_HEADROOM);
    (
        u64::try_from(predicted.as_millis()).unwrap_or(u64::MAX),
        u64::try_from(max.as_millis()).unwrap_or(u64::MAX),
    )
}

/// Size the predictive `center_on_target` deadline for the
/// `centering_started` envelope. The Sentinel watchdog tracks only the
/// outer loop (each per-iteration `slew`/`capture` carries its own
/// deadline), so: `per_iter = capture_duration + solve_time_estimate +
/// slew_overhead_estimate`, `predicted = per_iter` (optimistic single-pass
/// convergence), `max = max_attempts × per_iter` (every attempt used).
/// Pure millisecond math returning the `(predicted_ms, max_ms)` envelope
/// pair; saturating arithmetic guards against overflow from an absurd
/// `duration` or `max_attempts`. Like [`exposure_deadlines`], this is
/// advisory only — rp does not enforce it (the inner ops do).
pub(crate) fn centering_deadlines(
    max_attempts: usize,
    capture_duration: Duration,
    solve_time_estimate: Duration,
    slew_overhead_estimate: Duration,
) -> (u64, u64) {
    let per_iter = capture_duration
        .saturating_add(solve_time_estimate)
        .saturating_add(slew_overhead_estimate);
    let predicted_ms = u64::try_from(per_iter.as_millis()).unwrap_or(u64::MAX);
    let max_ms = predicted_ms.saturating_mul(u64::try_from(max_attempts).unwrap_or(u64::MAX));
    (predicted_ms, max_ms)
}

/// Floor on the predictive slew deadline. A short slew still gets at
/// least this long before it's considered overrun, covering fixed
/// overheads that `travel / rate` ignores: acceleration ramps and
/// controller/`IsSlewing` latency. The binding constraint is the
/// `OmniSim` BDD simulator — it slews at 20°/s with a fixed
/// deceleration tail, so a from-rest slew (its physical axes reset to a
/// startup position each scenario, while `sync_mount` only moves the
/// *reported* coordinates) takes up to ~12 s regardless of the small
/// reported travel rp sizes the deadline from. A real mount's tiny slew
/// is far quicker, so this floor is slack in production. 30 s is ~2.5×
/// `OmniSim`'s ~12 s worst case — margin for a contended CI runner dropping
/// timer ticks (the goto-slew advances a fixed angle per tick, so a stalled
/// timer stretches wall-clock time) — while still surfacing a wedged slew
/// ~10× sooner than the 300 s [`SLEW_DEADLINE_FALLBACK`].
const MIN_SLEW_DEADLINE: Duration = Duration::from_secs(30);

/// Slew deadline used when the predicted deadline can't be computed — the
/// mount isn't resolvable yet, or the pre-slew pointing read failed. A
/// prediction is an optimization, not a precondition for slewing, so the
/// deadline degrades to a fixed 300 s ceiling rather than failing the
/// slew.
const SLEW_DEADLINE_FALLBACK: Duration = Duration::from_mins(5);

/// Worst-case axis traverse used to size the park deadline, and the
/// deadline of a slew whose path round the pier rp cannot tell. The
/// generic Alpaca `Telescope` trait exposes no park-position getter, so rp
/// cannot compute the axis travel to the park position the way `slew`
/// does. 180° is a half turn, as far apart as two points on the sky lie:
/// the travel rp sizes a move to a position it cannot read by.
const PARK_WORST_CASE_TRAVERSE_DEG: f64 = 180.0;

/// Headroom multiplier over the worst-case park `predicted`. Smaller than
/// slew's ×3 (which sits over a *measured* small distance): park's
/// `predicted` is already a worst-case 180° traverse, so ×3 would approach
/// the 300 s [`PARK_DEADLINE_FALLBACK`] and defeat the point.
const PARK_DEADLINE_HEADROOM: f64 = 2.0;

/// Floor on the predictive park deadline. More generous than
/// [`MIN_SLEW_DEADLINE`] — park traverses to a fixed mechanical position
/// that can be a long way off, and `OmniSim`'s BDD park is a from-rest
/// physical traverse.
const MIN_PARK_DEADLINE: Duration = Duration::from_mins(1);

/// Park deadline used when no mount is configured (the only case in which
/// the park deadline can't be sized). Park would fail immediately without a
/// mount anyway; the fallback keeps the poll loop bounded for symmetry with
/// the slew path.
const PARK_DEADLINE_FALLBACK: Duration = Duration::from_mins(5);

/// Headroom multiplier over the focuser `predicted`: `max =
/// max(predicted × 2, MIN_FOCUSER_DEADLINE)`.
const FOCUSER_DEADLINE_HEADROOM: f64 = 2.0;

/// Floor on the predictive `move_focuser` deadline — a tiny move still gets
/// at least this long, covering fixed controller/`IsMoving` latency.
const MIN_FOCUSER_DEADLINE: Duration = Duration::from_secs(5);

/// Move-focuser deadline used when the predicted deadline can't be computed
/// — the focuser isn't resolvable, or the pre-move position read failed. A
/// prediction is an optimization, not a precondition for moving, so the
/// deadline degrades to a fixed 120 s ceiling rather than failing the
/// move.
const FOCUSER_DEADLINE_FALLBACK: Duration = Duration::from_mins(2);

/// A planned focuser move: the legs to command in order (one, or
/// overshoot-then-target under backlash compensation), each bounded by
/// its own predictive deadline, and the envelope's sums over the legs.
pub(crate) struct FocuserMovePlan {
    pub(crate) legs: Vec<FocuserLeg>,
    pub(crate) backlash_compensated: bool,
    pub(crate) predicted_ms: u64,
    pub(crate) max_ms: u64,
}

impl FocuserMovePlan {
    /// The move's ceiling: its legs' deadlines summed. Each leg runs on
    /// its own deadline from its own start, so counted from the first
    /// leg's start this bounds them all.
    fn ceiling(&self) -> Duration {
        self.legs
            .iter()
            .map(|leg| leg.deadline)
            .fold(Duration::ZERO, Duration::saturating_add)
    }
}

/// One leg of a planned focuser move: the position to command and the
/// settle budget for that leg alone, sized like a single move so a leg
/// that stalls to its deadline leaves the next one its full budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FocuserLeg {
    pub(crate) target: i32,
    pub(crate) deadline: Duration,
}

/// What a settled focuser move reports back: the read-back position and
/// whether the move ran as an overshoot-then-target pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FocuserMoveOutcome {
    pub(crate) position: i32,
    pub(crate) backlash_compensated: bool,
}

/// The legs of a move from `current` to `target` under optional backlash
/// compensation (rp.md § Focuser Tool Details): a move travelling against
/// `approach` first overshoots the target by `steps` on the far side, then
/// closes on it in the `approach` direction. The overshoot is clamped to
/// `bounds`; when the clamp leaves no room on the far side of the target
/// the move stays single-leg. Returns the legs in command order and
/// whether an overshoot leg was inserted.
pub(crate) fn plan_focuser_legs(
    current: i32,
    target: i32,
    backlash: Option<&crate::config::focuser::BacklashConfig>,
    bounds: (Option<i32>, Option<i32>),
) -> (Vec<i32>, bool) {
    use crate::config::focuser::BacklashApproach;

    let Some(backlash) = backlash else {
        return (vec![target], false);
    };
    // `BacklashSteps` is validated at load to fit an `i32`, so the
    // conversion cannot fail; the fallback only keeps the planner total.
    let steps = i32::try_from(backlash.steps.value()).unwrap_or(i32::MAX);
    let overshoot = match backlash.approach {
        // The final leg must travel outward, so an inward move first
        // passes below the target.
        BacklashApproach::Out if target < current => {
            let raw = target.saturating_sub(steps);
            let clamped = bounds.0.map_or(raw, |min| raw.max(min));
            (clamped < target).then_some(clamped)
        }
        // The final leg must travel inward, so an outward move first
        // passes above the target.
        BacklashApproach::In if target > current => {
            let raw = target.saturating_add(steps);
            let clamped = bounds.1.map_or(raw, |max| raw.min(max));
            (clamped > target).then_some(clamped)
        }
        _ => None,
    };
    overshoot.map_or_else(
        || (vec![target], false),
        |overshoot| (vec![overshoot, target], true),
    )
}

// ---------------------------------------------------------------------------
// Private helper types shared across imaging tool bodies. All
// `pub(crate)` so individual category files can construct them.
// ---------------------------------------------------------------------------

/// `MeasureBasicParams` after schema-level optionals are validated by the
/// tool body. Pure data, no `Option`s — passed to the imaging composer.
#[derive(Clone, Copy)]
pub(crate) struct ResolvedParams {
    pub(crate) threshold_sigma: f64,
    pub(crate) min_area: usize,
    pub(crate) max_area: usize,
}

/// A frame's target as its highlight is measured: the footprint on the
/// frame, and where the mode's usable well ends when that is known.
struct TargetOnFrame {
    footprint: imaging::Footprint,
    usable_well: Option<Adu>,
}

impl TargetOnFrame {
    fn highlight<T: imaging::Pixel>(
        &self,
        view: &ArrayView2<T>,
        stars: &imaging::FrameStars,
    ) -> Option<imaging::TargetHighlight> {
        self.footprint.highlight(view, stars, self.usable_well)
    }
}

/// `measure_basic` on a frame, and the highlight of the `target` on it.
fn measure_frame<T: imaging::Pixel>(
    view: &ArrayView2<T>,
    params: ResolvedParams,
    max_adu: Option<u32>,
    target: Option<&TargetOnFrame>,
) -> crate::error::Result<imaging::MeasureBasicResult> {
    let mut measured = imaging::measure_basic(
        view,
        params.threshold_sigma,
        params.min_area,
        params.max_area,
        max_adu,
    )?;
    measured.target_highlight = target.and_then(|target| target.highlight(view, &measured.stars));
    Ok(measured)
}

/// `EstimateBackgroundParams` after sign/range validation. Same pattern as
/// `ResolvedParams`: schema-level optionals, validated in the tool body.
pub(crate) struct ResolvedClipParams {
    pub(crate) k: f64,
    pub(crate) max_iters: usize,
}

/// Background stats paired with the input pixel area (rows × cols). The
/// kernel's `BackgroundStats.n_pixels` is the *surviving* count after
/// sigma-clipping; `total_pixels` is what we report as `pixel_count` in
/// the tool's JSON contract — consistent with `measure_basic`.
pub(crate) struct BackgroundOutcome {
    pub(crate) stats: BackgroundStats,
    pub(crate) total_pixels: u64,
}

/// `DetectStarsParams` after schema-level optionals are validated by the
/// tool body. Pure data, no `Option`s — passed to the imaging composer.
pub(crate) struct ResolvedDetectParams {
    pub(crate) threshold_sigma: f64,
    pub(crate) min_area: usize,
    pub(crate) max_area: usize,
}

/// Detection outcome: the star list paired with the background stats used
/// to set the threshold. The tool's JSON contract surfaces both.
pub(crate) struct DetectStarsOutcome {
    pub(crate) stars: Vec<Star>,
    pub(crate) background: BackgroundStats,
}

/// `MeasureStarsParams` after schema-level optionals are validated by the
/// tool body.
#[derive(Debug, Clone)]
pub(crate) struct ResolvedMeasureStarsParams {
    pub(crate) threshold_sigma: f64,
    pub(crate) stars: MeasureStarsTarget,
    pub(crate) max_area: usize,
    pub(crate) stamp_half_size: usize,
}

/// Which stars `measure_stars` measures: the ones detection finds above
/// `min_area`, or a list already known, where it was last seen.
#[derive(Debug, Clone)]
pub(crate) enum MeasureStarsTarget {
    Detected { min_area: usize },
    Listed(Vec<imaging::Listed>),
}

/// `measure_stars` over `view`: detection, or the listed stars.
fn measure_stars_on<T: imaging::Pixel>(
    view: &ndarray::ArrayView2<T>,
    params: &ResolvedMeasureStarsParams,
    max_adu: Option<u32>,
) -> crate::error::Result<imaging::MeasureStarsResult> {
    match &params.stars {
        MeasureStarsTarget::Detected { min_area } => imaging::measure_stars(
            view,
            params.threshold_sigma,
            *min_area,
            params.max_area,
            max_adu,
            params.stamp_half_size,
        ),
        MeasureStarsTarget::Listed(listed) => imaging::measure_listed_stars(
            view,
            params.threshold_sigma,
            params.max_area,
            listed,
            params.stamp_half_size,
        ),
    }
}

/// The JSON sidecar carries fixed-width dimensions, so this is where
/// the frame geometry stops being a buffer length (the FITS writer
/// takes the lengths directly).
fn sidecar_dims(width: usize, height: usize) -> std::result::Result<(u32, u32), String> {
    match (u32::try_from(width), u32::try_from(height)) {
        (Ok(w), Ok(h)) => Ok((w, h)),
        _ => Err(format!(
            "captured frame {width}x{height} is too large to record in a sidecar"
        )),
    }
}

/// A fresh exposure-document id plus its UUID-8 — the on-disk
/// reverse-lookup key the cache's disk-fallback resolution re-derives
/// from the id (`rp.md` Persistence), so both sides go through
/// [`naming_template::uuid8_of`].
fn new_document_ids() -> (String, String) {
    let document_uuid = Uuid::new_v4();
    let document_id = document_uuid.to_string();
    let uuid8 = naming_template::uuid8_of(&document_uuid);
    (document_id, uuid8)
}

/// What a capture's one filter-wheel read found (rp.md § Core Fields,
/// `filter`): the filter in the beam, `Ok(None)` when no filter
/// applies — a `Dark`/`Bias` frame, or no wheel in the camera's train —
/// and `Err` when the wheel failed the read, reported itself moving, or
/// (for a capture whose filename does not depend on it) did not answer
/// within [`AUXILIARY_READ_TIMEOUT`]. A templated capture fails on the
/// `Err`; the document only drops its filter fields.
type FilterRead = std::result::Result<Option<FilterInBeam>, String>;

/// The filter one wheel read found in the beam: its configured name
/// (`"Filter <n>"` for an unnamed slot), the slot it sits in, and the
/// slot's configured wavelength, all from the config in force at the
/// read, and the wheel's own name, as the session read went to reported
/// it when established.
#[derive(Debug, PartialEq)]
pub(super) struct FilterInBeam {
    pub(super) name: String,
    pub(super) position: u32,
    pub(super) wavelength_nm: Option<f64>,
    pub(super) wheel_name: Option<String>,
}

/// How long a capture waits on one of its auxiliary device reads — the
/// camera's temperature, gain, offset and start time, and the filter
/// wheel where the filename does not depend on it — before counting it
/// as failed (rp.md § Core Fields). A healthy read answers in
/// milliseconds; the bound
/// keeps a wedged device from adding its whole Alpaca timeout to every
/// frame. The reads started with the exposure, the mount's and the
/// guider's, are bounded by [`START_READ_GRACE`] instead.
const AUXILIARY_READ_TIMEOUT: Duration = Duration::from_secs(3);

/// How long a frame that is ready waits for a read started with its
/// exposure that is still out, the mount's or the guider's, in parallel
/// with the camera's own reads, so a healthy device costs nothing. Past
/// it the read is dropped rather than let the device delay the frame
/// (rp.md § Core Fields, `pointing`, and § Rig state, `guiding`).
const START_READ_GRACE: Duration = Duration::from_secs(1);

/// Slack on each side of the exposure window `rp` observed, within
/// which a driver's `LastExposureStartTime` is believed: clocks on the
/// camera's host and `rp`'s rarely agree to the millisecond, and some
/// drivers report whole seconds (rp.md § Core Fields,
/// `exposure_started_at`).
const EXPOSURE_START_SLACK_SECS: i64 = 2;

/// `rp`'s own clock around one exposure: just before `StartExposure`
/// was sent, the moment it returned, and the moment `ImageReady` came
/// back.
#[derive(Clone, Copy, Debug)]
struct ExposureWindow {
    requested: Timestamp,
    start_returned: Timestamp,
    ready: Timestamp,
}

impl ExposureWindow {
    /// The latest the exposure can physically have begun: `ImageReady`
    /// less the exposure itself, since one begun later could not have
    /// finished. Never before `requested`, so a camera that reports ready
    /// a hair early cannot empty the window. A driver that flushes its
    /// sensor or locks its mirror up after `StartExposure` returns begins
    /// later than that return, and is still inside this bound.
    fn latest_start(self, exposure: Duration) -> Timestamp {
        SignedDuration::try_from(exposure)
            .ok()
            .and_then(|exposure| self.ready.checked_sub(exposure).ok())
            .unwrap_or(self.ready)
            .max(self.requested)
    }

    /// `rp`'s own estimate of the start: the moment `StartExposure`
    /// returned for the usual asynchronous driver, and
    /// [`Self::latest_start`] for one whose `StartExposure` blocks
    /// through the exposure — never the end of the exposure.
    fn fallback_start(self, exposure: Duration) -> Timestamp {
        self.latest_start(exposure).min(self.start_returned)
    }
}

/// The exposure-start instant the document records: the driver's own
/// `LastExposureStartTime` when it lies between `requested` and
/// [`ExposureWindow::latest_start`], widened by
/// [`EXPOSURE_START_SLACK_SECS`] each side but never past `ready` — a
/// value outside is stale, from a skewed clock, or (once the exposure
/// outlasts the readout plus the slack) stamped at the end of the
/// exposure or at readout. Else
/// [`ExposureWindow::fallback_start`].
fn exposure_start(
    driver: Option<Timestamp>,
    window: ExposureWindow,
    exposure: Duration,
) -> Timestamp {
    let slack = SignedDuration::from_secs(EXPOSURE_START_SLACK_SECS);
    let earliest = window
        .requested
        .checked_sub(slack)
        .unwrap_or(window.requested);
    let latest_start = window.latest_start(exposure);
    let latest = latest_start
        .checked_add(slack)
        .unwrap_or(latest_start)
        .min(window.ready);
    match driver {
        Some(at) if (earliest..=latest).contains(&at) => at,
        Some(at) => {
            debug!(driver = %at, %earliest, %latest, "LastExposureStartTime lies outside the observed exposure window; using rp's clock");
            window.fallback_start(exposure)
        }
        None => window.fallback_start(exposure),
    }
}

/// What the frame's one mount read found (rp.md § Core Fields,
/// `pointing`, and § Rig state): where it pointed, its pier side,
/// whether it tracked, and its altitude and azimuth, each `None` when
/// unknown.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct MountReading {
    pub(super) pointing: Option<MountPointing>,
    pub(super) pier_side: Option<persistence::PierSide>,
    pub(super) tracking: Option<bool>,
    pub(super) altitude_degrees: Option<f64>,
    pub(super) azimuth_degrees: Option<f64>,
}

/// Attempts the frame's mount read makes while RA, Dec or `Slewing`
/// fails to read.
const MOUNT_READ_ATTEMPTS: u32 = 3;

/// Which side of the pier a slew may land on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PierSide {
    /// The one the mount's driver chooses.
    Any,
    /// The one the mount is on; a slew that would change it is not made.
    Keep,
}

/// A pier side read that sizes a slew (rp.md § Slew Tool Details):
/// `None` when the mount names no side or the read fails, either of which
/// leaves the slew's path to the other reads.
fn pier_side_read(
    what: &str,
    read: ascom_alpaca::ASCOMResult<ascom_alpaca::api::telescope::PierSide>,
) -> Option<Side> {
    match read {
        Ok(pier) => Side::of(pier),
        Err(e) => {
            debug!(read = what, error = %e, "pier side read failed; slew sized without it");
            None
        }
    }
}

/// The frame's one mount read (rp.md § Core Fields, `pointing`, and
/// § Rig state): RA, Dec, `SideOfPier`, `Tracking`, `Altitude`,
/// `Azimuth` and `Slewing` together. Untimed of its own: it runs on its own task while the
/// camera exposes, and [`finished_spawned_read`] bounds how long a
/// ready frame waits for it. A mount that is slewing, or cannot say
/// whether it is, gives nothing: the motion gate only holds the mount
/// still under an imaging-train exposure, and a mid-slew read names
/// nowhere the frame saw. A driver without `Slewing` (`NOT_IMPLEMENTED`,
/// a mount that cannot slew) counts as still. Otherwise each reading
/// stands on its own: one that fails, a non-finite position, altitude
/// or azimuth, or an `Unknown` pier side is left out.
///
/// A failed RA, Dec or `Slewing` read is retried, up to
/// [`MOUNT_READ_ATTEMPTS`] in all with a short backoff (100 ms, then
/// 200 ms): the recorded `pointing` is what `plate_solve` hints with, so
/// a one-off device hiccup must not cost `center_on_target`'s next
/// solve its position. The last attempt's reading stands.
pub(super) async fn read_mount(mount: Arc<dyn ascom_alpaca::api::Telescope>) -> MountReading {
    let mut reading = MountReading::default();
    for attempt in 1..=MOUNT_READ_ATTEMPTS {
        let (found, read_failed) = read_mount_once(mount.as_ref()).await;
        reading = found;
        if !read_failed {
            break;
        }
        if attempt < MOUNT_READ_ATTEMPTS {
            let delay = Duration::from_millis(100u64 << attempt.saturating_sub(1));
            debug!(attempt, ?delay, "a mount read failed; retrying it");
            tokio::time::sleep(delay).await;
        }
    }
    reading
}

/// One attempt at [`read_mount`]: the reading, and whether RA, Dec or
/// `Slewing` failed to read, which a retry may cure. A mount that says
/// it is slewing, a non-finite position or a failed pier-side,
/// tracking, altitude or azimuth read is an answer, not a failure.
async fn read_mount_once(mount: &dyn ascom_alpaca::api::Telescope) -> (MountReading, bool) {
    let (ra, dec, side_of_pier, tracking, altitude, azimuth, slewing) = tokio::join!(
        mount.right_ascension(),
        mount.declination(),
        mount.side_of_pier(),
        mount.tracking(),
        mount.altitude(),
        mount.azimuth(),
        mount.slewing()
    );
    match slewing {
        Ok(false) => {}
        Err(e) if e.code == ascom_alpaca::ASCOMErrorCode::NOT_IMPLEMENTED => {}
        Ok(true) => {
            debug!("mount slewing; omitting pointing, pier side, tracking, altitude and azimuth");
            return (MountReading::default(), false);
        }
        Err(e) => {
            debug!(error = %e, "mount unable to say whether it slews; omitting pointing, pier side, tracking, altitude and azimuth");
            return (MountReading::default(), true);
        }
    }
    let position_read_failed = ra.is_err() || dec.is_err();
    let pointing = match (ra, dec) {
        (Ok(ra_hours), Ok(dec_degrees)) if ra_hours.is_finite() && dec_degrees.is_finite() => {
            Some(MountPointing {
                ra_hours,
                dec_degrees,
            })
        }
        (ra, dec) => {
            debug!(?ra, ?dec, "mount pointing unavailable; omitting it");
            None
        }
    };
    let pier_side = match side_of_pier {
        Ok(ascom_alpaca::api::telescope::PierSide::East) => Some(persistence::PierSide::East),
        Ok(ascom_alpaca::api::telescope::PierSide::West) => Some(persistence::PierSide::West),
        other => {
            debug!(side_of_pier = ?other, "mount pier side unknown; omitting it");
            None
        }
    };
    let tracking = match tracking {
        Ok(tracking) => Some(tracking),
        Err(e) => {
            debug!(error = %e, "mount tracking unavailable; omitting it");
            None
        }
    };
    (
        MountReading {
            pointing,
            pier_side,
            tracking,
            altitude_degrees: finite_mount_angle("altitude", altitude),
            azimuth_degrees: finite_mount_angle("azimuth", azimuth),
        },
        position_read_failed,
    )
}

/// A mount altitude or azimuth read, or `None`, logged, when it failed
/// or is not finite.
fn finite_mount_angle(what: &str, read: ascom_alpaca::ASCOMResult<f64>) -> Option<f64> {
    match read {
        Ok(degrees) if degrees.is_finite() => Some(degrees),
        other => {
            debug!(reading = what, value = ?other, "mount reading unavailable; omitting it");
            None
        }
    }
}

/// A device read spawned on its own task: one a capture starts with its
/// exposure, or one of its per-device rig-state reads. Dropping it (a
/// failed, cancelled or abandoned capture, or a read past its grace)
/// aborts the read, so a capture never leaves one running behind it.
pub(super) struct SpawnedRead<T>(pub(super) tokio::task::JoinHandle<T>);

impl<T> Drop for SpawnedRead<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// A read started with the exposure, once the frame is ready: what it
/// found if it answers within [`START_READ_GRACE`], else `None`. The
/// device, named `device` in the log, never delays a frame by more than
/// the grace.
pub(super) async fn finished_spawned_read<T>(
    read: Option<SpawnedRead<T>>,
    device: &str,
) -> Option<T> {
    let mut read = read?;
    match tokio::time::timeout(START_READ_GRACE, &mut read.0).await {
        Ok(Ok(found)) => Some(found),
        Ok(Err(e)) => {
            debug!(device, error = %e, "read started with the exposure failed to finish; the frame omits what it gives");
            None
        }
        Err(_elapsed) => {
            debug!(device, "read started with the exposure still out after the frame was ready; the frame omits what it gives");
            None
        }
    }
}

/// The reads a capture starts as its exposure starts, each on its own
/// task: the mount's and the guider's. Dropping them aborts both.
struct StartReads {
    mount: Option<SpawnedRead<MountReading>>,
    guiding: Option<GuidingStartRead>,
}

/// What a frame's reads found once it was ready: the mount's, the
/// camera's, the filter wheel's and the rest of the rig's.
struct ReadyReads {
    mount: MountReading,
    conditions: CaptureConditions,
    filter_read: FilterRead,
    rig: RigState,
}

/// The deadline a finished frame's bounded reads share:
/// [`AUXILIARY_READ_TIMEOUT`] from now. One instant for every read and
/// for [`cancelled_past_read_bound`], so a read that gives up at its
/// bound and a cancel waiting on that bound are never ordered by timer
/// jitter.
pub(super) fn auxiliary_read_deadline() -> tokio::time::Instant {
    let now = tokio::time::Instant::now();
    now.checked_add(AUXILIARY_READ_TIMEOUT).unwrap_or(now)
}

/// Resolves once `cancel` fires *and* a finished frame's reads have run
/// to their shared `deadline` ([`auxiliary_read_deadline`]). A cancel
/// that lands while healthy reads finish keeps the finished frame — the
/// exposure is over, so the cancel stops nothing physical — and so does
/// one behind a bounded read that gives up at the deadline (the capture
/// `select!`s the reads first). Only a read the deadline does not bound
/// — a templated capture waiting a slow wheel out — loses the frame,
/// releasing the camera at the deadline (rp.md § In-Flight Tool Calls).
async fn cancelled_past_read_bound(cancel: &Cancel, deadline: tokio::time::Instant) {
    cancel.cancelled().await;
    tokio::time::sleep_until(deadline).await;
}

/// One auxiliary device read bounded by `deadline` (see
/// [`auxiliary_read_deadline`]), so a slow property costs only its own
/// field.
pub(super) async fn bounded_read<T, E: std::fmt::Display>(
    deadline: tokio::time::Instant,
    read: impl std::future::Future<Output = std::result::Result<T, E>>,
) -> std::result::Result<T, String> {
    match tokio::time::timeout_at(deadline, read).await {
        Ok(result) => result.map_err(|e| e.to_string()),
        Err(_elapsed) => Err(format!("no answer within {AUXILIARY_READ_TIMEOUT:?}")),
    }
}

/// A capture's `CCDTemperature` read, bounded by `deadline` like the
/// frame's other reads: the reading, or `None` when the camera has no
/// sensor or the read gave none ([`CaptureConditions`]'s
/// `sensor_temperature_c`).
async fn capture_sensor_temperature(
    camera_id: &str,
    cam: &Arc<dyn Camera>,
    deadline: tokio::time::Instant,
) -> Option<f64> {
    let read = bounded_read(deadline, async {
        reportable_temperature(cam.ccd_temperature().await)
    });
    optional_read(
        read.await,
        camera_id,
        "sensor temperature unavailable; the frame omits it, and {sensor_temp} renders NA",
    )
}

/// What `capture_conditions` reads once the frame is ready, while the
/// capture still holds the camera.
struct CaptureConditions {
    captured_at: Timestamp,
    exposure_started_at: Timestamp,
    cooler_setpoint_c: Option<i32>,
    /// The sensor's `CCDTemperature`, °C: the document's
    /// `sensor_temperature_c` and the frame's `{sensor_temp}`. `None` for
    /// a camera with no sensor and for a read that failed, did not answer
    /// within [`AUXILIARY_READ_TIMEOUT`] or answered a temperature no
    /// sensor can have ([`reportable_temperature`]): the frame carries no
    /// temperature and `{sensor_temp}` renders `NA` (rp.md § Capture Tool
    /// Details, *Sensor temperature*).
    sensor_temperature_c: Option<f64>,
    cooler_power_pct: Option<f64>,
    gain: Option<i32>,
    offset: Option<i32>,
    readout_mode: Option<u32>,
    /// `readout_mode`'s entry in the `ReadoutModes` cached at connect.
    readout_mode_name: Option<String>,
    electrons_per_adu: Option<f64>,
    max_adu: Option<u32>,
}

impl CaptureConditions {
    /// A setting the capture named was read back before the exposure, so
    /// it stands for a read once the frame is ready that failed (rp.md §
    /// Core Fields, `gain`): a frame is never filed as `NA` for a value
    /// the capture set and confirmed.
    fn fill_named(&mut self, req: &CaptureRequest<'_>, readout_modes: Option<&[String]>) {
        self.gain = self.gain.or(req.gain);
        self.offset = self.offset.or(req.offset);
        if self.readout_mode.is_none() {
            self.readout_mode = req
                .readout_mode
                .as_ref()
                .and_then(|requested| resolve_readout_mode(requested, readout_modes).ok())
                .and_then(|index| u32::try_from(index).ok());
            self.readout_mode_name = readout_mode_name(self.readout_mode, readout_modes);
        }
    }
}

/// What a capture knows about its frame once the image is downloaded:
/// the inputs to its exposure document and FITS header. Owned, so a
/// write that runs after the call has answered can keep it (rp.md
/// § Capture Tool Details, Answering at download).
struct FrameRecord {
    document_id: String,
    image_path: String,
    camera_id: String,
    duration: Duration,
    binning: Binning,
    invariants: CameraInvariants,
    conditions: CaptureConditions,
    mount: MountReading,
    rig: RigState,
    filter_read: FilterRead,
    target: Option<persistence::ExposureTarget>,
    framing: Framing,
    frame_type: Option<FrameType>,
    light_source: Option<persistence::LightSource>,
}

impl FrameRecord {
    /// What the frame was taken as, for those who ask before its exposure
    /// document is written.
    fn taken_as(&self) -> persistence::TakenAs {
        let filter = self.filter_read.as_ref().ok().and_then(Option::as_ref);
        persistence::TakenAs {
            camera_id: self.camera_id.clone(),
            exposure_started_at: self.conditions.exposure_started_at,
            duration: self.duration,
            filter: filter.map(|filter| filter.name.clone()),
            binning: self.binning,
            readout_mode: self.conditions.readout_mode,
            readout_mode_name: self.conditions.readout_mode_name.clone(),
            gain: self.conditions.gain,
            offset: self.conditions.offset,
        }
    }
}

/// What one capture holds for its pipeline beside its camera
/// ([`CameraHold`]): the per-exposure snapshot of connect-time
/// invariants and, through a train's camera, the shared motion-gate
/// permit (rp.md § Mount Motion Gate). A capture under a train lease
/// holds the call under the lease instead, and no permit of its own:
/// the lease holds one (§ Train Lease). A capture of a frame that needs
/// no sky also holds the camera's indoor slot, which keeps the unsafe
/// transition's exposure abort off it (§ `SafetyMonitor` Polling).
///
/// The handle and the invariants come out of the session slot
/// together, so an exposure always runs against metadata read from the
/// session its handle belongs to, whatever the reconnect supervisor
/// does underneath it.
struct CameraClaim {
    cam: Arc<dyn Camera>,
    readout_time_estimate: Duration,
    invariants: CameraInvariants,
    motion_permit: Option<OwnedRwLockReadGuard<()>>,
    lease_call: Option<LeaseCall>,
    indoor_slot: Option<SlotGuard>,
}

/// What a capture holds of its camera: the capture slot (rp.md
/// § Capture Tool Details, Concurrency; under a train lease,
/// the lease's slot for the camera).
///
/// It is filled as the capture takes it, and [`Self::release`] gives
/// back whatever it holds by then.
#[derive(Default)]
struct CameraHold {
    slot: Option<SlotGuard>,
}

impl CameraHold {
    fn release(&mut self) {
        drop(self.slot.take());
    }

    /// Everything the hold has, leaving it empty.
    fn take(&mut self) -> Self {
        std::mem::take(self)
    }
}

/// How often an abandoned exposure's wind-down reads its camera's state.
const WIND_DOWN_POLL: Duration = Duration::from_millis(250);

/// What a capture or a camera check still held when it gave up on its
/// frame: its camera, its gate permit, and the call under a train lease.
type Abandoned = (
    CameraHold,
    Option<OwnedRwLockReadGuard<()>>,
    Option<LeaseCall>,
);

/// Wind down an exposure given up on while the camera may still be
/// exposing it — the call cancelled, the frame not ready by the readout
/// backstop, or `ImageReady` unreadable — once its abort is sent
/// (rp.md § Capture Tool Details, Concurrency): give the gate permit
/// back at once, and keep the camera's slot until the camera stops
/// exposing, and at most until its readout backstop (`duration` plus
/// the grace from `started`) or [`HALT_GRACE`] from now, whichever is
/// later. A driver that ignores the abort goes on exposing to the
/// frame's end, and the next exposure through the camera must not
/// start into it: the camera would refuse it as busy. `Idle` and
/// `Error` both mean the camera is not exposing. Under a train lease the
/// call under it is kept too, so the lease keeps the camera, and lives,
/// until then.
fn wind_down(
    cam: &Arc<dyn Camera>,
    camera_id: &str,
    abandoned: Abandoned,
    started: Instant,
    duration: Duration,
) {
    let (mut hold, permit, lease_call) = abandoned;
    drop(permit);
    let backstop = started
        .checked_add(duration.saturating_add(CAPTURE_READOUT_GRACE))
        .unwrap_or(started);
    let bound = wind_down_bound(backstop);
    let (cam, camera_id) = (cam.clone(), camera_id.to_string());
    tokio::spawn(async move {
        let _call = lease_call;
        loop {
            let state = match cam.camera_state().await {
                Ok(CameraState::Idle | CameraState::Error) => {
                    debug!(%camera_id, "an abandoned exposure's camera is no longer exposing; its slot is free");
                    break;
                }
                Ok(state) => format!("{state:?}"),
                Err(e) => format!("unreadable ({e})"),
            };
            if Instant::now() >= bound {
                warn!(%camera_id, %state, "an abandoned exposure's camera still was not idle at its bound; giving its slot back");
                break;
            }
            tokio::time::sleep(WIND_DOWN_POLL).await;
        }
        hold.release();
    });
}

/// How often a wind-down reads a focuser's or rotator's `IsMoving`.
const WIND_DOWN_POLL_IS_MOVING: Duration = Duration::from_millis(100);

/// The least a wind-down gives a device after it is told to stop, so a
/// `Halt` sent at a move's deadline, or an `AbortExposure` sent at an
/// exposure's readout backstop, has time to land.
pub(crate) const HALT_GRACE: Duration = Duration::from_secs(5);

/// Why a focuser or rotator move ended without settling.
#[derive(Debug)]
pub(crate) enum MoveError {
    /// The device may still be moving: the move was cancelled or ran
    /// past its deadline, both of which halt it, or `IsMoving` could not
    /// be read. A wind-down keeps the device until it stops.
    Unsettled(String),
    /// The move failed with nothing left moving.
    Failed(String),
}

impl From<String> for MoveError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

/// When a wind-down gives its device back at the latest: the
/// operation's `ceiling`, or [`HALT_GRACE`] from now when that is later.
pub(crate) fn wind_down_bound(ceiling: Instant) -> Instant {
    let now = Instant::now();
    ceiling.max(now.checked_add(HALT_GRACE).unwrap_or(now))
}

/// Read `is_moving` every [`WIND_DOWN_POLL_IS_MOVING`] until it reads
/// `false`, and say whether it did; at `bound` give up with a warning
/// naming the last reading. A read that fails counts as not yet idle.
pub(crate) async fn wait_until_still<F, Fut>(
    kind: &str,
    device_id: &str,
    bound: Instant,
    mut is_moving: F,
) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = ascom_alpaca::ASCOMResult<bool>>,
{
    loop {
        let state = match is_moving().await {
            Ok(false) => return true,
            Ok(true) => "moving".to_string(),
            Err(e) => format!("unreadable ({e})"),
        };
        if Instant::now() >= bound {
            warn!(kind, device_id, %state, "a move that may have left its device moving still was not idle at its bound; giving the slot back");
            return false;
        }
        tokio::time::sleep(WIND_DOWN_POLL_IS_MOVING).await;
    }
}

/// Halt a focuser whose move rp ends on `why`. A failed halt may have
/// left it moving, which the wind-down then waits out.
async fn halt_focuser(foc: &dyn Focuser, focuser_id: &str, why: &str) {
    if let Err(e) = foc.halt().await {
        warn!(focuser_id, why, error = %e, "focuser halt failed; the focuser may still be moving");
    }
}

/// What a focuser move that may have left the focuser moving reports
/// when its wind-down ends: the `move_focuser_failed` that closes the
/// move's triple, and the move's ceiling.
struct UnsettledMove {
    focuser_id: String,
    operation_id: String,
    started_at: Timestamp,
    error: String,
    ceiling: Instant,
}

/// Wind down a focuser move that may have left the focuser moving
/// (rp.md § Focuser Tool Details, Kept while a move that may still be
/// moving winds down): keep the focuser's slot, and under a train lease
/// the call under it, until the focuser reads not moving, and at most
/// until [`wind_down_bound`]. Then emit `move_focuser_failed` carrying
/// where the focuser came to rest, and give the slot back. A focuser
/// goes on moving for a moment after its `Halt` returns, and one that
/// does not implement `Halt` goes on to its leg's target; the next move
/// through it must not be commanded meanwhile, since a ZWO EAF refuses
/// a `Move` sent then, or answers one sent at once without an error and
/// never makes it.
fn wind_down_focuser(
    foc: Option<Arc<dyn Focuser>>,
    hold: DeviceHold,
    event_bus: Arc<EventBus>,
    unsettled: UnsettledMove,
) {
    let bound = wind_down_bound(unsettled.ceiling);
    tokio::spawn(async move {
        let position = match foc {
            Some(foc) => rest_position(&foc, &unsettled.focuser_id, bound).await,
            None => None,
        };
        let mut failed = EventEnvelope::failed(
            "move_focuser",
            &unsettled.operation_id,
            unsettled.started_at,
            &unsettled.error,
        );
        if let Some(payload) = failed.payload.as_object_mut() {
            payload.insert("position".to_string(), position.into());
        }
        // Emitted before the slot goes back, so it precedes the
        // `move_focuser_started` of a move queued behind this one.
        event_bus.emit_operation(failed);
        drop(hold);
    });
}

/// Wait for the focuser to stop, at most until `bound`, and read where
/// it came to rest. `None` when it did not read idle by the bound, or
/// when its position could not be read once it stopped.
async fn rest_position(foc: &Arc<dyn Focuser>, focuser_id: &str, bound: Instant) -> Option<i32> {
    let still = wait_until_still("focuser", focuser_id, bound, || {
        let foc = foc.clone();
        async move { foc.is_moving().await }
    })
    .await;
    if !still {
        return None;
    }
    match foc.position().await {
        Ok(position) => {
            debug!(
                focuser_id,
                position, "the focuser has stopped after its move; its slot is free"
            );
            Some(position)
        }
        Err(e) => {
            debug!(focuser_id, error = %e, "the focuser has stopped after its move, but its position could not be read");
            None
        }
    }
}

/// Why a wait for a frame ended without one.
enum ReadyWait {
    /// The frame was not ready by the readout backstop (`duration` plus
    /// [`CAPTURE_READOUT_GRACE`]). The wait has aborted the exposure.
    Backstop(String),
    /// The wait gave up on a frame the camera may still be exposing: the
    /// call was cancelled, or `ImageReady` could not be read. The wait has
    /// aborted the exposure.
    Abandoned(String),
    /// The exposure ended without a frame: the camera reads `Error`, or
    /// reads `Idle` with no image.
    Failed(String),
}

impl ReadyWait {
    /// Whether the camera may still be exposing, so that whoever holds it
    /// keeps it until the camera stops ([`wind_down`]).
    const fn may_still_expose(&self) -> bool {
        matches!(self, Self::Backstop(_) | Self::Abandoned(_))
    }

    fn into_message(self) -> String {
        match self {
            Self::Backstop(message) | Self::Abandoned(message) | Self::Failed(message) => message,
        }
    }
}

/// Abort an exposure a frame wait gives up on, `why` naming the reason.
/// A failed abort is logged, not raised: the wait's own reason is what
/// the caller is told, and [`wind_down`] keeps the camera until it stops
/// or its bound passes whether the abort landed or not.
async fn abort_given_up(cam: &Arc<dyn Camera>, why: &str) {
    if let Err(e) = cam.abort_exposure().await {
        debug!(why, error = %e, "abort_exposure of an exposure given up on failed");
    }
}

/// The margin past `duration` plus the camera's readout estimate that a
/// test frame may take before `check_camera` counts it late: `capture`'s
/// advisory maximum (rp.md § Capture Tool Details).
const CHECK_LATE_MARGIN: Duration = Duration::from_secs(30);

/// What `check_camera` says of a camera (rp.md § Checking a camera for
/// a wedge).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CheckVerdict {
    Ok,
    Wedged,
    Unavailable,
}

impl CheckVerdict {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Wedged => "wedged",
            Self::Unavailable => "unavailable",
        }
    }
}

/// What a `check_camera` came to: the verdict, the time from the camera
/// accepting the exposure to the frame ready (`None` when the exposure
/// never started), and the reason for `unavailable`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CameraCheck {
    pub(crate) verdict: CheckVerdict,
    pub(crate) elapsed: Option<Duration>,
    pub(crate) error: Option<String>,
}

impl CameraCheck {
    const fn unavailable(error: String) -> Self {
        Self {
            verdict: CheckVerdict::Unavailable,
            elapsed: None,
            error: Some(error),
        }
    }
}

/// The verdict on a frame that came back: `wedged` when it was ready
/// later than `duration` plus `readout_estimate` plus
/// [`CHECK_LATE_MARGIN`], or when every pixel reads 0; `ok` otherwise.
/// A wedged camera reads out for a minute or more and returns an
/// all-zero frame.
pub(crate) fn frame_verdict(
    elapsed: Duration,
    duration: Duration,
    readout_estimate: Duration,
    all_zero: bool,
) -> CheckVerdict {
    let late_after = duration
        .saturating_add(readout_estimate)
        .saturating_add(CHECK_LATE_MARGIN);
    if all_zero || elapsed > late_after {
        CheckVerdict::Wedged
    } else {
        CheckVerdict::Ok
    }
}

/// Download the finished frame and give up the camera's capture slot
/// (rp.md § Capture Tool Details, Concurrency). Nothing
/// a capture does after its download touches the camera, so the next
/// queued capture can start its exposure while this frame is still
/// being written (tenet 2 of rp.md § Tenets).
async fn download_frame(
    cam: &Arc<dyn Camera>,
    hold: &mut CameraHold,
) -> std::result::Result<ImageArray, String> {
    let image_array = cam
        .image_array()
        .await
        .map_err(|e| format!("failed to download image array: {e}"))?;
    hold.release();
    Ok(image_array)
}

/// Dispatch on `max_adu`, collecting pixels directly into the
/// narrowest type each path needs, writing the FITS file (with `header`
/// beside `DOC_ID`), and reusing the same buffer for the cache insert.
/// `None` when the cache insert is skipped (unknown `max_adu`).
///
/// Alpaca's `image_array` is width-major (`[x][y]`, `x` outermost);
/// FITS and the cache are row-major (rp.md § Capture Tool Details,
/// "Pixel geometry"). [`row_major_pixels`] walks the transposed plane,
/// so the one collection below yields the buffer in FITS order for
/// both consumers.
async fn write_pixels(
    image_path: &str,
    image_array: ImageArray,
    shape: (usize, usize),
    document_id: &str,
    header: &[Keyword],
    captured_max_adu: Option<u32>,
) -> std::result::Result<Option<CachedPixels>, String> {
    let (width, height) = shape;
    match captured_max_adu {
        Some(max_adu) if u16::try_from(max_adu).is_ok() => {
            let max_adu_i32 = max_adu.cast_signed();
            // Clamped into [0, max_adu] and the guard proved
            // max_adu fits u16, so the conversion cannot fail.
            let u16_pixels: Vec<u16> = row_major_pixels(&image_array)?
                .map(|p| u16::try_from(p.clamp(0, max_adu_i32)).unwrap_or(u16::MAX))
                .collect();
            drop(image_array);
            persistence::write_fits_u16(
                image_path,
                &u16_pixels,
                width,
                height,
                document_id,
                header,
            )
            .await
            .map_err(|e| format!("failed to write FITS file: {e}"))?;
            Ok(CachedPixels::from_u16_pixels(u16_pixels, width, height))
        }
        _ => {
            let i32_pixels: Vec<i32> = row_major_pixels(&image_array)?.collect();
            drop(image_array);
            persistence::write_fits_i32(
                image_path,
                &i32_pixels,
                width,
                height,
                document_id,
                header,
            )
            .await
            .map_err(|e| format!("failed to write FITS file: {e}"))?;
            Ok(captured_max_adu
                .and_then(|m| CachedPixels::from_i32_pixels(i32_pixels, width, height, m)))
        }
    }
}

/// Walk a monochrome `image_array` in FITS row-major order — `y`
/// outermost, `x` innermost — the transpose of Alpaca's width-major
/// layout.
///
/// A rank-3 (colour) array is refused rather than reduced to one
/// plane: a FITS written from a single plane would silently drop the
/// others.
fn row_major_pixels(
    image_array: &ImageArray,
) -> std::result::Result<impl Iterator<Item = i32> + '_, String> {
    let (_, _, planes) = image_array.dim();
    if planes != 1 {
        return Err(format!(
            "image_array has {planes} colour planes; only monochrome (rank-2) frames are supported"
        ));
    }
    Ok(image_array
        .index_axis(ndarray::Axis(2), 0)
        .reversed_axes()
        .into_iter()
        .copied())
}

/// A typed capture's frame type and its target resolved against the
/// store (rp.md § Capture Tool Details, Target linkage): the document's
/// `target` field, the slug the file-naming template renders, and the
/// framing the target asks for.
struct ResolvedTarget {
    frame_type: FrameType,
    target: persistence::ExposureTarget,
    slug: rp_targets::TargetSlug,
    framing: Framing,
}

impl ResolvedTarget {
    /// The slug the frame is filed under, as `exposure_started` names it.
    fn filed_under(&self) -> String {
        self.slug.as_str().to_owned()
    }
}

/// What a capture's `frame_type` makes of a frame (rp.md § Capture Tool
/// Details, Target linkage): the document's `target` and `frame_type`,
/// and the templated path when the rig names its files.
#[derive(Default)]
struct FrameNaming {
    target: Option<persistence::ExposureTarget>,
    framing: Framing,
    frame_type: Option<FrameType>,
    path: Option<String>,
}

/// The per-exposure inputs `render_templated_path` needs beyond the
/// camera handle and target slug.
struct TemplateRenderCtx<'a> {
    frame_type: FrameType,
    duration: Duration,
    /// The binning read back off the camera in `apply_frame_geometry`,
    /// which is also what the document records — so the `{binning}`
    /// token and the sidecar can never disagree.
    binning: Binning,
    captured_at: Timestamp,
    sensor_temperature_c: Option<f64>,
    /// The capture's one filter-wheel read — the same value the
    /// document's `filter` field records.
    filter: &'a FilterRead,
    /// `{readout_mode}`, `{gain}` and `{offset}`: the camera's reads the
    /// document records (rp.md § Capture Tool Details, *Camera settings*).
    settings: FrameSettings,
    uuid8: &'a str,
}

/// A frame's camera settings as its filename carries them.
struct FrameSettings {
    readout_mode: naming_template::CameraSetting<String>,
    gain: naming_template::CameraSetting<i32>,
    offset: naming_template::CameraSetting<i32>,
}

impl FrameSettings {
    /// The settings a capture read once its frame was ready; the readout
    /// mode by its name's filename form. A value that is not known is
    /// `NA`: such a frame counts toward no goal that names the setting.
    fn read(conditions: &CaptureConditions) -> Self {
        use naming_template::CameraSetting;
        let known = |value: Option<i32>| value.map_or(CameraSetting::Unknown, CameraSetting::Known);
        Self {
            readout_mode: conditions
                .readout_mode_name
                .as_deref()
                .and_then(rp_targets::readout_mode_filename_form)
                .map_or(CameraSetting::Unknown, CameraSetting::Known),
            gain: known(conditions.gain),
            offset: known(conditions.offset),
        }
    }
}

/// Everything `do_capture` needs about the frame it is being asked
/// for. Grouped rather than passed positionally: three of the five are
/// optional or defaulted, and at a call site they read as a run of
/// bare `None`s that is easy to transpose.
pub(crate) struct CaptureRequest<'a> {
    pub(crate) camera_id: &'a str,
    pub(crate) duration: Duration,
    /// The binning to write before the exposure. Callers resolve their
    /// own default; the tools all resolve an omitted parameter to
    /// `1x1` (rp.md § Capture Tool Details, "Binning").
    pub(crate) binning: Binning,
    /// The `Gain` and `Offset` to write after the geometry and read back;
    /// `None` leaves the camera's own (rp.md § Capture Tool Details,
    /// "Gain and offset").
    pub(crate) gain: Option<i32>,
    pub(crate) offset: Option<i32>,
    /// The readout mode to switch the camera into before anything else
    /// is written; `None` leaves it in its mode (rp.md § Capture Tool
    /// Details, *Readout mode*).
    pub(crate) readout_mode: Option<ReadoutModeRequest>,
    pub(crate) target: Option<&'a str>,
    pub(crate) frame_type: Option<FrameType>,
    /// What lights the frame, recorded on the document verbatim (rp.md
    /// § Capture Tool Details, *Light source*).
    pub(crate) light_source: Option<persistence::LightSource>,
    /// A held train lease the capture runs under (rp.md § Train Lease);
    /// `None` for an ordinary capture, which waits out any lease that
    /// reserves the camera.
    pub(crate) lease_id: Option<&'a str>,
}

/// The `Light` a capture starts its exposure with: false for a `Dark` or
/// a `Bias`, so a camera with a mechanical shutter keeps it closed, and
/// true for a `Light`, a `Flat` and an untyped capture (rp.md § Capture
/// Tool Details, "Shutter").
const fn exposure_light(frame_type: Option<FrameType>) -> bool {
    !matches!(frame_type, Some(FrameType::Dark | FrameType::Bias))
}

/// One capture's `exposure` operation: the `operation_id` and start its
/// started and ending envelopes share, and what the ending one names of
/// the frame.
struct ExposureOperation {
    id: String,
    started_at: Timestamp,
    camera_id: String,
    frame_type: Option<FrameType>,
    /// The slug the frame is filed under: the store's slug of the target
    /// the capture names, a calibration frame's reserved slug when it
    /// names none, `None` for an untyped capture.
    target: Option<String>,
}

/// A frame a capture has downloaded, with everything its write needs:
/// the exposure operation whose ending event the write emits, and the
/// frame's record and pixels.
struct DownloadedFrame {
    exposure: ExposureOperation,
    record: FrameRecord,
    image_array: ImageArray,
}

/// Whether the call a frame is written for has answered: a write that
/// fails after it did reaches no caller, so it is reported otherwise
/// (rp.md § Capture Tool Details, Answering at download).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Answered {
    AfterTheWrite,
    AtDownload,
}

/// Write the frame geometry every exposure runs with, and return the
/// binning the camera reports afterwards (rp.md § Capture Tool
/// Details, "Binning").
///
/// `rp` never inherits the geometry it finds: a camera is shared
/// equipment, and another client's leftover binning or subframe would
/// otherwise decide what a night's frames look like. All four
/// properties are written in a fixed order — factors, then origin,
/// then size — because ASCOM does not require a driver to rescale its
/// subframe when the binning changes (the reference simulator does
/// not, and its next `StartExposure` fails outright), and a driver
/// validates the subframe size against the current origin, so a stale
/// origin would reject the full-frame width.
///
/// The binning is read back *before* the subframe is sized, and a
/// read-back that differs from the request fails the capture. Sizing
/// the subframe from the requested factors while the camera sat at
/// different ones would write a crop rather than a full frame, and a
/// goal is keyed by binning — so a frame at a binning nobody asked for
/// is worse than no frame. It is also the one moment that catches
/// another client re-binning the camera between these writes.
///
/// The subframe needs the sensor size, which is cached at connect
/// time; when that read failed it is re-read from the camera here
/// rather than skipped, because leaving the subframe alone would hand
/// back a frame still carrying a foreign crop.
async fn apply_frame_geometry(
    cam: &Arc<dyn Camera>,
    requested: Binning,
    invariants: &CameraInvariants,
) -> std::result::Result<Binning, String> {
    validate_binning(requested, invariants)?;

    cam.set_bin([requested.x, requested.y])
        .await
        .map_err(|e| format!("failed to set binning {requested}: {e}"))?;

    let read_back = cam
        .bin()
        .await
        .map_err(|e| format!("failed to read the binning back: {e}"))?;
    let applied = Binning {
        x: read_back[0],
        y: read_back[1],
    };
    if applied != requested {
        return Err(format!(
            "camera is at binning {applied} after being set to {requested}; refusing to expose \
             a frame at a binning that was not asked for"
        ));
    }

    let (sensor_width, sensor_height) = sensor_size(cam, invariants).await?;
    cam.set_start_x(0)
        .await
        .map_err(|e| format!("failed to reset the subframe origin: {e}"))?;
    cam.set_start_y(0)
        .await
        .map_err(|e| format!("failed to reset the subframe origin: {e}"))?;
    // `validate_binning` has already rejected a zero factor, so
    // neither division can trap; `checked_div` is how that is said
    // to the arithmetic lint.
    cam.set_num([
        sensor_width
            .checked_div(u32::from(applied.x))
            .unwrap_or(sensor_width),
        sensor_height
            .checked_div(u32::from(applied.y))
            .unwrap_or(sensor_height),
    ])
    .await
    .map_err(|e| format!("failed to set the full-frame subframe at binning {applied}: {e}"))?;

    debug!(%applied, "applied frame geometry");
    Ok(applied)
}

/// Write the frame geometry, then the gain and the offset `req` names,
/// and return the binning the camera reports (rp.md § Capture Tool
/// Details, "Binning" and "Gain and offset"). These are up to nine
/// device round-trips, thirteen with a gain and an offset. Abandoning
/// them half-done is safe: nothing has been exposed, and the next capture
/// writes all four geometry properties again from scratch; a gain or an
/// offset written before the abandon stays on the camera, as another
/// client's would.
async fn apply_capture_settings(
    cam: &Arc<dyn Camera>,
    req: &CaptureRequest<'_>,
    invariants: &CameraInvariants,
) -> std::result::Result<Binning, String> {
    let binning = apply_frame_geometry(cam, req.binning, invariants).await?;
    apply_exposure_settings(cam, req.gain, req.offset).await?;
    Ok(binning)
}

/// One of the two exposure settings a capture may name.
#[derive(Debug, Clone, Copy)]
enum ExposureSetting {
    Gain,
    Offset,
}

impl ExposureSetting {
    /// The ASCOM property's name, as an error names it.
    const fn property(self) -> &'static str {
        match self {
            Self::Gain => "Gain",
            Self::Offset => "Offset",
        }
    }

    /// The parameter's name, as an error names it.
    const fn parameter(self) -> &'static str {
        match self {
            Self::Gain => "gain",
            Self::Offset => "offset",
        }
    }

    async fn write(self, cam: &Arc<dyn Camera>, value: i32) -> ascom_alpaca::ASCOMResult<()> {
        match self {
            Self::Gain => cam.set_gain(value).await,
            Self::Offset => cam.set_offset(value).await,
        }
    }

    async fn read(self, cam: &Arc<dyn Camera>) -> ascom_alpaca::ASCOMResult<i32> {
        match self {
            Self::Gain => cam.gain().await,
            Self::Offset => cam.offset().await,
        }
    }
}

/// Write the gain and the offset a capture names, the gain first, then
/// read each back (rp.md § Capture Tool Details, "Gain and offset"). A
/// driver without the property, a value it refuses, a read that fails
/// and a read-back that differs each fail the capture: a frame at a gain
/// nobody asked for would be recorded as the one asked for. A setting
/// the capture does not name is neither written nor read here.
async fn apply_exposure_settings(
    cam: &Arc<dyn Camera>,
    gain: Option<i32>,
    offset: Option<i32>,
) -> std::result::Result<(), String> {
    let named: Vec<(ExposureSetting, i32)> = [
        gain.map(|value| (ExposureSetting::Gain, value)),
        offset.map(|value| (ExposureSetting::Offset, value)),
    ]
    .into_iter()
    .flatten()
    .collect();
    for &(setting, value) in &named {
        setting.write(cam, value).await.map_err(|e| {
            if e.code == ascom_alpaca::ASCOMErrorCode::NOT_IMPLEMENTED {
                format!(
                    "the camera does not implement {}; a capture that names {} needs one",
                    setting.property(),
                    setting.parameter()
                )
            } else {
                format!("failed to set {} {value}: {e}", setting.parameter())
            }
        })?;
    }
    for &(setting, value) in &named {
        let read_back = setting
            .read(cam)
            .await
            .map_err(|e| format!("failed to read the {} back: {e}", setting.parameter()))?;
        if read_back != value {
            return Err(format!(
                "camera reads {} {read_back} after being set to {value}; refusing to expose a \
                 frame at a {} that was not asked for",
                setting.parameter(),
                setting.parameter()
            ));
        }
    }
    if !named.is_empty() {
        debug!(
            ?gain,
            ?offset,
            "applied the exposure settings the capture names"
        );
    }
    Ok(())
}

/// The index a capture's `readout_mode` names, resolved against the
/// `ReadoutModes` list cached at connect time (rp.md § Capture Tool
/// Details, *Readout mode*). A name the list does not hold, an index
/// outside it, and a name while the list is unknown are parameter errors;
/// an index while the list is unknown is the driver's to judge.
pub(crate) fn resolve_readout_mode(
    requested: &ReadoutModeRequest,
    readout_modes: Option<&[String]>,
) -> std::result::Result<usize, String> {
    let listing = |modes: &[String]| {
        modes
            .iter()
            .enumerate()
            .map(|(index, name)| format!("{index}: {name}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    match (requested, readout_modes) {
        (ReadoutModeRequest::Index(index), modes) => {
            let index = usize::try_from(*index)
                .map_err(|_| format!("readout mode {index} is not an index"))?;
            match modes {
                Some(modes) if index >= modes.len() => Err(format!(
                    "readout mode {index} is outside this camera's readout modes ({})",
                    listing(modes)
                )),
                _ => Ok(index),
            }
        }
        (ReadoutModeRequest::Name(name), Some(modes)) => {
            modes.iter().position(|mode| mode == name).ok_or_else(|| {
                format!(
                    "readout mode {name:?} is not one of this camera's readout modes ({})",
                    listing(modes)
                )
            })
        }
        (ReadoutModeRequest::Name(name), None) => Err(format!(
            "readout mode {name:?} cannot be resolved: this camera's ReadoutModes could not be \
             read when it connected"
        )),
    }
}

/// The message for a `ReadoutMode` call that failed: a driver without
/// the property is named as such.
fn readout_mode_error(what: &str, e: &ascom_alpaca::ASCOMError) -> String {
    if e.code == ascom_alpaca::ASCOMErrorCode::NOT_IMPLEMENTED {
        "the camera does not implement ReadoutMode; a capture that names readout_mode needs one"
            .to_string()
    } else {
        format!("failed to {what}: {e}")
    }
}

/// The unbinned sensor size the full-frame subframe is derived from:
/// the connect-time cache, or a live read when that cache is empty
/// because the connect-time read failed. A camera whose size cannot be
/// established either way fails the capture — without it there is no
/// full frame to ask for, and writing nothing would silently keep
/// whatever crop the camera was left in.
///
/// The two axes are independent connect-time reads, so they resolve
/// independently: a cached axis is never re-read, and a transient
/// failure on the axis that *is* cached can therefore never fail a
/// capture whose size is already known.
async fn sensor_size(
    cam: &Arc<dyn Camera>,
    invariants: &CameraInvariants,
) -> std::result::Result<(u32, u32), String> {
    let width = if let Some(width) = invariants.sensor_width_px {
        width
    } else {
        debug!("sensor width missing from the connect-time cache; re-reading it");
        cam.camera_x_size()
            .await
            .map_err(|e| format!("failed to read the sensor width: {e}"))?
    };
    let height = if let Some(height) = invariants.sensor_height_px {
        height
    } else {
        debug!("sensor height missing from the connect-time cache; re-reading it");
        cam.camera_y_size()
            .await
            .map_err(|e| format!("failed to read the sensor height: {e}"))?
    };
    Ok((width, height))
}

/// Reject a binning the camera cannot do before anything is written,
/// using the capabilities cached at connect time. Each capability is
/// checked on its own, so one failed connect-time read only drops
/// *its* check — a missing capability read must not make an otherwise
/// legal capture impossible, and must not disable the checks that did
/// read. The driver is the backstop for whatever is left unchecked.
pub(crate) fn validate_binning(
    requested: Binning,
    invariants: &CameraInvariants,
) -> std::result::Result<(), String> {
    if requested.x == 0 || requested.y == 0 {
        return Err(format!(
            "invalid binning {requested}: both factors must be at least 1x1"
        ));
    }
    for (factor, max, axis) in [
        (requested.x, invariants.max_bin_x, 'x'),
        (requested.y, invariants.max_bin_y, 'y'),
    ] {
        let Some(max) = max else { continue };
        if factor > max {
            return Err(format!(
                "invalid binning {requested}: this camera bins at most {max} on {axis}"
            ));
        }
    }
    if requested.x != requested.y && invariants.can_asymmetric_bin == Some(false) {
        return Err(format!(
            "invalid binning {requested}: this camera reports CanAsymmetricBin false, so the two \
             factors must match"
        ));
    }
    Ok(())
}

/// A camera reading the sidecar records only when `usable` accepts it
/// (rp.md § Core Fields); one it rejects is dropped and logged.
fn recordable<T: Copy + tracing::Value>(
    camera_id: &str,
    field: &str,
    reading: Option<T>,
    usable: impl Fn(T) -> bool,
) -> Option<T> {
    let reading = reading?;
    if usable(reading) {
        Some(reading)
    } else {
        debug!(
            camera_id,
            field, reading, "camera reading is unusable; the frame omits it"
        );
        None
    }
}

/// The sidecar's `readout_mode_name` (rp.md § Core Fields): the
/// capture's `ReadoutMode` index looked up in the `ReadoutModes` read when
/// the session was established. `None` when either is unknown or the
/// index lies outside the list.
fn readout_mode_name(
    readout_mode: Option<u32>,
    readout_modes: Option<&[String]>,
) -> Option<String> {
    let index = usize::try_from(readout_mode?).ok()?;
    let name = readout_modes?.get(index).cloned();
    if name.is_none() {
        debug!(readout_mode = index, ?readout_modes, "readout mode lies outside the camera's ReadoutModes; the frame omits readout_mode_name");
    }
    name
}

/// The sidecar's `train_devices` (rp.md § Core Fields): the train's
/// devices in optical order, as `get_train_info` lists them.
fn exposure_train_devices(
    train: &crate::equipment::trains::Train,
) -> Vec<persistence::ExposureTrainDevice> {
    train
        .devices
        .iter()
        .map(|device| persistence::ExposureTrainDevice {
            id: device.id.clone(),
            kind: device.kind.name().to_string(),
        })
        .collect()
}

/// The sidecar's `optics` block (rp.md § Core Fields): the camera's
/// train facts, its cached pixel-size and sensor-dimension reads, and
/// the train's terminal focuser's step size, each recorded on its own
/// when it is usable, with what they derive.
fn derive_optics(
    camera_id: &str,
    train: Option<&crate::equipment::trains::Train>,
    invariants: &CameraInvariants,
    microns_per_step: Option<f64>,
) -> Option<persistence::Optics> {
    let inputs = persistence::OpticsInputs {
        focal_length_mm: train.and_then(|train| train.focal_length_mm),
        aperture_mm: train.and_then(|train| train.aperture_mm),
        obstruction_mm: train.and_then(|train| train.obstruction_mm),
        pixel_size_x_um: invariants.pixel_size_x_um,
        pixel_size_y_um: invariants.pixel_size_y_um,
        sensor_width_px: invariants.sensor_width_px,
        sensor_height_px: invariants.sensor_height_px,
        microns_per_step,
    };
    let optics = persistence::Optics::from_inputs(inputs);
    // Inputs and block side by side: an input present here but absent
    // from the block was unusable (non-positive or non-finite), as was
    // a derivation left out although its inputs are recorded.
    debug!(
        camera_id,
        ?inputs,
        ?optics,
        "built the frame's optics block"
    );
    optics
}

/// Counts existing `.fits` frames in `dir` whose filename (parsed via
/// `file_template`) shares this frame's sub-spec — its
/// `(filter, binning, exposure_duration)` triple and the camera settings
/// the template carries — and returns count + 1, the `{frame_number}`
/// value for a new frame in that sub-spec. Nothing is stored (rp-targets.md §
/// Progress derivation): a plain `read_dir` scan per capture, scoped
/// to `dir` (the frame's own rendered directory, e.g. one target's one
/// observing night) rather than the whole data directory. `Ok(1)`
/// when `dir` doesn't exist yet and nothing is being written into it —
/// this sub-spec's first frame here. Only `.fits` files count: a `.json`
/// sidecar shares its FITS file's stem, so counting both would
/// double-count. The frames being written into `dir` (`writing`) count
/// too, each once, so a frame taken while the previous one is still
/// being written takes the next number (rp.md § Capture Tool Details,
/// Answering at download).
pub(super) async fn next_frame_number(
    file_template: &naming_template::CompiledTemplate,
    dir: &std::path::Path,
    frame: &naming_template::TemplateFields,
    writing: &persistence::FramesBeingWritten,
) -> std::result::Result<u32, String> {
    let carried = file_template.setting_tokens();
    let same_spec = |path: &std::path::Path| {
        if path.extension().and_then(|e| e.to_str()) != Some("fits") {
            return false;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            return false;
        };
        file_template.parse(stem).is_some_and(|parsed| {
            parsed.filter == frame.filter
                && parsed.binning == frame.binning
                && parsed.exposure_duration == frame.exposure_duration
                && (!carried.readout_mode || parsed.readout_mode == frame.readout_mode)
                && (!carried.gain || parsed.gain == frame.gain)
                && (!carried.offset || parsed.offset == frame.offset)
        })
    };
    let mut on_disk = std::collections::HashSet::new();
    let mut count: u32 = 0;
    match tokio::fs::read_dir(dir).await {
        Ok(mut entries) => {
            while let Some(entry) = entries
                .next_entry()
                .await
                .map_err(|e| format!("capture: failed to scan '{}': {}", dir.display(), e))?
            {
                on_disk.insert(entry.file_name());
                if same_spec(&entry.path()) {
                    count = count.saturating_add(1);
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(format!(
                "capture: failed to scan '{}': {}",
                dir.display(),
                e
            ))
        }
    }
    for path in writing.paths_in(dir) {
        let written = path.file_name().is_some_and(|name| on_disk.contains(name));
        if !written && same_spec(&path) {
            count = count.saturating_add(1);
        }
    }
    Ok(count.saturating_add(1))
}

// ---------------------------------------------------------------------------
// `McpHandler` helper-method impl. Methods are `pub(crate)` so they're
// callable from sibling category files.
// ---------------------------------------------------------------------------

impl McpHandler {
    pub(crate) async fn stats_via_document(
        &self,
        doc_id: &str,
    ) -> crate::error::Result<imaging::ImageStats> {
        if let Some(cached) = self.image_cache.resolve(doc_id).await {
            return crate::dispatch_pixels!(&cached.pixels, |arr| stats_outcome(&arr));
        }

        debug!(document_id = %doc_id, "image cache miss, falling back to FITS");
        let resolved = self
            .image_cache
            .resolve_document(doc_id)
            .await
            .ok_or_else(|| {
                crate::error::RpError::Imaging(format!("document not found: {doc_id}"))
            })?;
        self.stats_via_path(&resolved.fits_path.to_string_lossy())
            .await
    }

    pub(crate) async fn stats_via_path(
        &self,
        path: &str,
    ) -> crate::error::Result<imaging::ImageStats> {
        // A frame being written to this path is read once it is on disk
        // (rp.md § Capture Tool Details, Answering at download).
        self.image_cache
            .writing()
            .wait_for_path(std::path::Path::new(path))
            .await;
        let path_owned = path.to_string();
        tokio::task::spawn_blocking(move || {
            let (mut pixels, _w, _h) = persistence::read_fits_pixels(&path_owned)?;
            imaging::compute_stats(&mut pixels)
                .ok_or_else(|| crate::error::RpError::Imaging("image has no pixels".into()))
        })
        .await
        .map_err(|e| crate::error::RpError::Imaging(format!("task join error: {e}")))?
    }

    /// `measure_basic`'s measurement of a document's frame, its target's
    /// highlight included, off the async workers: a frame of tens of
    /// megapixels takes seconds.
    pub(crate) async fn measure_via_document(
        &self,
        doc_id: &str,
        params: &ResolvedParams,
    ) -> crate::error::Result<imaging::MeasureBasicResult> {
        let params = *params;
        if let Some(cached) = self.image_cache.resolve(doc_id).await {
            let target = self.target_on_frame(&*cached.document.read().await);
            return tokio::task::spawn_blocking(move || {
                let max_adu = Some(cached.max_adu);
                crate::dispatch_pixels!(&cached.pixels, |arr| measure_frame(
                    &arr,
                    params,
                    max_adu,
                    target.as_ref()
                ))
            })
            .await
            .map_err(|e| crate::error::RpError::Imaging(format!("task join error: {e}")))?;
        }

        debug!(document_id = %doc_id, "image cache miss, falling back to FITS");
        let resolved = self
            .image_cache
            .resolve_document(doc_id)
            .await
            .ok_or_else(|| {
                crate::error::RpError::Imaging(format!("document not found: {doc_id}"))
            })?;
        let target = self.target_on_frame(&resolved.document);
        self.measure_file(
            &resolved.fits_path.to_string_lossy(),
            params,
            resolved.document.max_adu,
            target,
        )
        .await
    }

    /// The measurement of a FITS file named by its path. It names no
    /// document, so neither a camera's `max_adu` nor a target is known; the
    /// frame's own clip still sets its saturation level.
    pub(crate) async fn measure_via_path(
        &self,
        path: &str,
        params: &ResolvedParams,
    ) -> crate::error::Result<imaging::MeasureBasicResult> {
        self.measure_file(path, *params, None, None).await
    }

    async fn measure_file(
        &self,
        path: &str,
        params: ResolvedParams,
        max_adu: Option<u32>,
        target: Option<TargetOnFrame>,
    ) -> crate::error::Result<imaging::MeasureBasicResult> {
        // A frame being written to this path is read once it is on disk
        // (rp.md § Capture Tool Details, Answering at download).
        self.image_cache
            .writing()
            .wait_for_path(std::path::Path::new(path))
            .await;
        let path_owned = path.to_string();
        tokio::task::spawn_blocking(move || {
            let arr = persistence::read_fits_array(&path_owned)?;
            measure_frame(&arr.view(), params, max_adu, target.as_ref())
        })
        .await
        .map_err(|e| crate::error::RpError::Imaging(format!("task join error: {e}")))?
    }

    /// Where the target of `document`'s frame lies on it, and the usable
    /// well its highlight is held against (rp.md § The target's highlight).
    /// `None` when there is no footprint to measure.
    fn target_on_frame(&self, document: &persistence::ExposureDocument) -> Option<TargetOnFrame> {
        let footprint = match imaging::Footprint::on_frame(document) {
            Ok(footprint) => footprint,
            Err(reason) => {
                debug!(document_id = %document.id, %reason, "no target highlight");
                return None;
            }
        };
        let usable_well = self
            .exposure_model
            .as_ref()
            .and_then(|model| model.usable_well_level(document));
        debug!(document_id = %document.id, ?footprint, ?usable_well, "placed the target's footprint");
        Some(TargetOnFrame {
            footprint,
            usable_well,
        })
    }

    /// Once the capture's solve has found the frame's solution, take the
    /// target's highlight again under it, from the stars `measured` found,
    /// and put it in the `image_analysis` section `measured` was written to
    /// (rp.md § Capture Tool Details, Measuring the frame). A frame that
    /// does not solve keeps the highlight it has.
    async fn replace_highlight_once_solved(
        &self,
        document_id: &str,
        mut measured: imaging::MeasureBasicResult,
        solved: oneshot::Receiver<()>,
    ) {
        let by_solution = |highlight: &imaging::TargetHighlight| {
            highlight.placed_by == imaging::PlacedBy::PlateSolution
        };
        if measured.target_highlight.as_ref().is_some_and(by_solution) || solved.await.is_err() {
            return;
        }
        let written = serde_json::to_value(&measured).unwrap_or(serde_json::Value::Null);
        let highlight = match self
            .highlight_by_solution(document_id, measured.stars.clone())
            .await
        {
            Ok(highlight) => highlight,
            Err(e) => {
                warn!(error = %e, document_id, "the target's highlight was not taken under the frame's solution");
                return;
            }
        };
        if measured.target_highlight == highlight {
            return;
        }
        measured.target_highlight = highlight;
        let section = serde_json::to_value(&measured).unwrap_or(serde_json::Value::Null);
        match self
            .image_cache
            .replace_section(document_id, "image_analysis", &written, section)
            .await
        {
            Ok(true) => debug!(
                document_id,
                "took the target's highlight again under the frame's solution"
            ),
            Ok(false) => debug!(
                document_id,
                "another measurement of the frame has been written; its highlight stays"
            ),
            Err(e) => {
                warn!(error = %e, document_id, "image_analysis section not updated: the sidecar write failed");
            }
        }
    }

    /// The highlight of a solved frame, the `stars` of its measurement left
    /// out. `None` when there is none to measure.
    async fn highlight_by_solution(
        &self,
        document_id: &str,
        stars: imaging::FrameStars,
    ) -> crate::error::Result<Option<imaging::TargetHighlight>> {
        let joined = |e| crate::error::RpError::Imaging(format!("task join error: {e}"));
        if let Some(cached) = self.image_cache.resolve(document_id).await {
            let Some(target) = self.target_on_frame(&*cached.document.read().await) else {
                return Ok(None);
            };
            return tokio::task::spawn_blocking(move || {
                crate::dispatch_pixels!(&cached.pixels, |arr| target.highlight(&arr, &stars))
            })
            .await
            .map_err(joined);
        }
        let resolved = self
            .image_cache
            .resolve_document(document_id)
            .await
            .ok_or_else(|| {
                crate::error::RpError::Imaging(format!("document not found: {document_id}"))
            })?;
        let Some(target) = self.target_on_frame(&resolved.document) else {
            return Ok(None);
        };
        let path = resolved.fits_path.to_string_lossy().into_owned();
        tokio::task::spawn_blocking(move || {
            let arr = persistence::read_fits_array(&path)?;
            Ok(target.highlight(&arr.view(), &stars))
        })
        .await
        .map_err(joined)?
    }

    pub(crate) async fn estimate_via_document(
        &self,
        doc_id: &str,
        params: &ResolvedClipParams,
    ) -> crate::error::Result<BackgroundOutcome> {
        if let Some(cached) = self.image_cache.resolve(doc_id).await {
            return crate::dispatch_pixels!(&cached.pixels, |arr| clip_outcome(&arr, params));
        }

        debug!(document_id = %doc_id, "image cache miss, falling back to FITS");
        let resolved = self
            .image_cache
            .resolve_document(doc_id)
            .await
            .ok_or_else(|| {
                crate::error::RpError::Imaging(format!("document not found: {doc_id}"))
            })?;
        self.estimate_via_path(&resolved.fits_path.to_string_lossy(), params)
            .await
    }

    pub(crate) async fn estimate_via_path(
        &self,
        path: &str,
        params: &ResolvedClipParams,
    ) -> crate::error::Result<BackgroundOutcome> {
        // A frame being written to this path is read once it is on disk
        // (rp.md § Capture Tool Details, Answering at download).
        self.image_cache
            .writing()
            .wait_for_path(std::path::Path::new(path))
            .await;
        let path_owned = path.to_string();
        let k = params.k;
        let max_iters = params.max_iters;
        tokio::task::spawn_blocking(move || {
            let arr = persistence::read_fits_array(&path_owned)?;
            clip_outcome(&arr.view(), &ResolvedClipParams { k, max_iters })
        })
        .await
        .map_err(|e| crate::error::RpError::Imaging(format!("task join error: {e}")))?
    }

    pub(crate) async fn detect_via_document(
        &self,
        doc_id: &str,
        params: &ResolvedDetectParams,
    ) -> crate::error::Result<DetectStarsOutcome> {
        if let Some(cached) = self.image_cache.resolve(doc_id).await {
            let max_adu = Some(cached.max_adu);
            return crate::dispatch_pixels!(&cached.pixels, |arr| detect_outcome(
                &arr, params, max_adu
            ));
        }

        debug!(document_id = %doc_id, "image cache miss, falling back to FITS");
        let resolved = self
            .image_cache
            .resolve_document(doc_id)
            .await
            .ok_or_else(|| {
                crate::error::RpError::Imaging(format!("document not found: {doc_id}"))
            })?;
        // No camera context here — pass max_adu = None (matches measure_basic);
        // the frame's own clip still sets its saturation level.
        self.detect_via_path(&resolved.fits_path.to_string_lossy(), params)
            .await
    }

    pub(crate) async fn detect_via_path(
        &self,
        path: &str,
        params: &ResolvedDetectParams,
    ) -> crate::error::Result<DetectStarsOutcome> {
        // A frame being written to this path is read once it is on disk
        // (rp.md § Capture Tool Details, Answering at download).
        self.image_cache
            .writing()
            .wait_for_path(std::path::Path::new(path))
            .await;
        let path_owned = path.to_string();
        let resolved = ResolvedDetectParams {
            threshold_sigma: params.threshold_sigma,
            min_area: params.min_area,
            max_area: params.max_area,
        };
        tokio::task::spawn_blocking(move || {
            let arr = persistence::read_fits_array(&path_owned)?;
            detect_outcome(&arr.view(), &resolved, None)
        })
        .await
        .map_err(|e| crate::error::RpError::Imaging(format!("task join error: {e}")))?
    }

    pub(crate) async fn measure_stars_via_document(
        &self,
        doc_id: &str,
        params: &ResolvedMeasureStarsParams,
    ) -> crate::error::Result<imaging::MeasureStarsResult> {
        if let Some(cached) = self.image_cache.resolve(doc_id).await {
            let max_adu = Some(cached.max_adu);
            return crate::dispatch_pixels!(&cached.pixels, |arr| measure_stars_on(
                &arr, params, max_adu
            ));
        }

        debug!(document_id = %doc_id, "image cache miss, falling back to FITS");
        let resolved = self
            .image_cache
            .resolve_document(doc_id)
            .await
            .ok_or_else(|| {
                crate::error::RpError::Imaging(format!("document not found: {doc_id}"))
            })?;
        self.measure_stars_via_path(&resolved.fits_path.to_string_lossy(), params)
            .await
    }

    pub(crate) async fn measure_stars_via_path(
        &self,
        path: &str,
        params: &ResolvedMeasureStarsParams,
    ) -> crate::error::Result<imaging::MeasureStarsResult> {
        // A frame being written to this path is read once it is on disk
        // (rp.md § Capture Tool Details, Answering at download).
        self.image_cache
            .writing()
            .wait_for_path(std::path::Path::new(path))
            .await;
        let path_owned = path.to_string();
        let params = params.clone();
        tokio::task::spawn_blocking(move || {
            let arr = persistence::read_fits_array(&path_owned)?;
            measure_stars_on(&arr.view(), &params, None)
        })
        .await
        .map_err(|e| crate::error::RpError::Imaging(format!("task join error: {e}")))?
    }

    pub(crate) async fn snr_via_document(
        &self,
        doc_id: &str,
        params: &ResolvedDetectParams,
    ) -> crate::error::Result<imaging::SnrResult> {
        if let Some(cached) = self.image_cache.resolve(doc_id).await {
            let max_adu = Some(cached.max_adu);
            return crate::dispatch_pixels!(&cached.pixels, |arr| imaging::compute_snr(
                &arr,
                params.threshold_sigma,
                params.min_area,
                params.max_area,
                max_adu,
            )
            .map_err(|e| crate::error::RpError::Imaging(e.to_string())));
        }

        debug!(document_id = %doc_id, "image cache miss, falling back to FITS");
        let resolved = self
            .image_cache
            .resolve_document(doc_id)
            .await
            .ok_or_else(|| {
                crate::error::RpError::Imaging(format!("document not found: {doc_id}"))
            })?;
        self.snr_via_path(&resolved.fits_path.to_string_lossy(), params)
            .await
    }

    pub(crate) async fn snr_via_path(
        &self,
        path: &str,
        params: &ResolvedDetectParams,
    ) -> crate::error::Result<imaging::SnrResult> {
        // A frame being written to this path is read once it is on disk
        // (rp.md § Capture Tool Details, Answering at download).
        self.image_cache
            .writing()
            .wait_for_path(std::path::Path::new(path))
            .await;
        let path_owned = path.to_string();
        let threshold = params.threshold_sigma;
        let min_a = params.min_area;
        let max_a = params.max_area;
        tokio::task::spawn_blocking(move || {
            let arr = persistence::read_fits_array(&path_owned)?;
            imaging::compute_snr(&arr.view(), threshold, min_a, max_a, None)
                .map_err(|e| crate::error::RpError::Imaging(e.to_string()))
        })
        .await
        .map_err(|e| crate::error::RpError::Imaging(format!("task join error: {e}")))?
    }

    /// Persist the document and (on success) populate the image cache.
    ///
    /// Sidecar failure contract: if `write_sidecar` fails the cache insert
    /// is skipped, a `document_persistence_failed` event is emitted, and
    /// the function returns. The FITS file remains on disk; the
    /// `document_id` is unreachable via cache or disk fallback (no
    /// sidecar) until callers fall back to the FITS path directly. See
    /// `docs/services/rp.md` → Capture Tool Details → Sidecar failure
    /// contract.
    pub(crate) async fn persist_capture_artifact(
        &self,
        doc: ExposureDocument,
        cached_pixels: Option<CachedPixels>,
        captured_max_adu: Option<u32>,
    ) {
        let document_id = doc.id.clone();
        let image_path = doc.file_path.clone();
        let width = doc.width;
        let height = doc.height;

        let document_persisted = match doc.write_sidecar().await {
            Ok(()) => true,
            Err(e) => {
                debug!(error = %e, "sidecar write failed, skipping cache insert");
                self.event_bus.emit(
                    "document_persistence_failed",
                    serde_json::json!({
                        "document_id": document_id,
                        "file_path": image_path,
                        "error": e.to_string(),
                    }),
                );
                false
            }
        };

        if document_persisted {
            if let (Some(max_adu), Some(cp)) = (captured_max_adu, cached_pixels) {
                self.image_cache.insert(
                    &document_id,
                    CachedImage::new(
                        cp,
                        width,
                        height,
                        std::path::PathBuf::from(&image_path),
                        max_adu,
                        doc,
                    ),
                );
            }
        }
    }

    /// A capture's first step once it holds its camera: the readout mode
    /// the call names, if any (rp.md § Capture Tool Details, *Readout
    /// mode*). It comes first since a mode can change the sensor the
    /// geometry describes. It is not raced against cancellation: once a
    /// switch has begun it runs to its end, re-read included, so the
    /// cached facts never describe a mode the camera has left. A cancel
    /// that arrived meanwhile is answered when it ends, before anything is
    /// exposed.
    async fn readout_mode_step(
        &self,
        cam: &Arc<dyn Camera>,
        req: &CaptureRequest<'_>,
        invariants: CameraInvariants,
        cancel: &Cancel,
    ) -> std::result::Result<CameraInvariants, String> {
        let invariants = match &req.readout_mode {
            Some(requested) => {
                self.apply_readout_mode(req.camera_id, cam, requested, invariants)
                    .await?
            }
            None => invariants,
        };
        if cancel.is_cancelled() {
            return Err(cancel.error());
        }
        Ok(invariants)
    }

    /// Put the camera into the readout mode `requested` names, and
    /// return the invariants this capture runs with (rp.md § Capture
    /// Tool Details, *Readout mode*). A camera already in the mode is not
    /// written to. Once switched, the mode is read back, and the facts a
    /// mode can change are re-read — as they are for a camera already in
    /// the mode whose facts were read in another — and replaced both in
    /// the returned invariants and in the session's cache, so later
    /// captures, those naming no mode included, describe the mode the
    /// camera is in.
    async fn apply_readout_mode(
        &self,
        camera_id: &str,
        cam: &Arc<dyn Camera>,
        requested: &ReadoutModeRequest,
        mut invariants: CameraInvariants,
    ) -> std::result::Result<CameraInvariants, String> {
        let modes = invariants.readout_modes.as_deref();
        let index = resolve_readout_mode(requested, modes)?;
        let named = modes
            .and_then(|modes| modes.get(index))
            .map_or_else(String::new, |name| format!(" ({name})"));
        let current = cam
            .readout_mode()
            .await
            .map_err(|e| readout_mode_error("read the readout mode", &e))?;
        if current == index && invariants.facts_readout_mode == Some(index) {
            debug!(
                camera_id,
                readout_mode = index,
                "camera already in the readout mode the capture names"
            );
            return Ok(invariants);
        }
        // A camera already in the mode whose cached facts were read in
        // another was switched by another client: its facts are re-read as
        // after a switch, with nothing written.
        let (written, read_back) = if current == index {
            (Ok(()), Ok(current))
        } else {
            (cam.set_readout_mode(index).await, cam.readout_mode().await)
        };
        // The facts are re-read whatever the write and the read-back say:
        // once a mode write is sent the camera may have left the mode they
        // describe, since a driver can fail a switch part-way (qhy-camera
        // RM3).
        let facts = crate::equipment::camera::ModeFacts::read(cam, camera_id).await;
        facts.apply_to(&mut invariants);
        let cached = self.equipment.find_camera(camera_id).is_some_and(|entry| {
            entry
                .session
                .update_metadata(cam, |cache| facts.apply_to(cache))
        });
        debug!(
            camera_id,
            from = current,
            to = index,
            cached,
            ?facts,
            "wrote the camera's readout mode and re-read the facts it can change"
        );
        written.map_err(|e| readout_mode_error(&format!("set readout mode {index}{named}"), &e))?;
        let read_back =
            read_back.map_err(|e| readout_mode_error("read the readout mode back", &e))?;
        if read_back != index {
            return Err(format!(
                "camera reads readout mode {read_back} after being set to {index}{named}; refusing \
                 to expose a frame in a readout mode that was not asked for"
            ));
        }
        Ok(invariants)
    }

    /// Run the full capture pipeline against the named camera and return
    /// `(image_path, document_id)`. Shared body of the `capture` MCP tool
    /// and the `center_on_target` compound tool's per-iteration capture —
    /// both want the same exposure / FITS-write / cache-insert / event
    /// flow.
    ///
    /// When `progress` is `Some`, the poll loop emits
    /// `notifications/progress` every [`PROGRESS_INTERVAL`] so a
    /// watching client sees a long exposure (`duration` plus
    /// `CAPTURE_READOUT_GRACE`) advance. `cancel` aborts the exposure
    /// and ends the call (rp.md § In-Flight Tool Calls). The
    /// emitted `progress` is the elapsed fraction of the total
    /// `duration + CAPTURE_READOUT_GRACE` budget; the message reads
    /// `"exposing"` until `duration` has passed and `"reading_out"`
    /// after it.
    /// `None` (unit tests, MCP clients that omitted `progressToken`)
    /// makes the emission a no-op.
    pub(crate) async fn do_capture(
        &self,
        req: CaptureRequest<'_>,
        progress: Option<&dyn ProgressEmitter>,
        cancel: &Cancel,
    ) -> std::result::Result<(String, String), String> {
        self.do_capture_then(req, AfterDownload::default(), progress, cancel)
            .await
    }

    /// [`Self::do_capture`], with what follows the download (rp.md
    /// § Capture Tool Details, Answering at download, Measuring the
    /// frame and Solving the frame): `after.answer_at` says whether the
    /// call answers once the frame is written or once it is downloaded,
    /// `after.measure` has the written frame measured in the camera's
    /// measurement lane, and `after.solve` has it plate-solved in the
    /// camera's solve lane.
    pub(crate) async fn do_capture_then(
        &self,
        req: CaptureRequest<'_>,
        after: AfterDownload,
        progress: Option<&dyn ProgressEmitter>,
        cancel: &Cancel,
    ) -> std::result::Result<(String, String), String> {
        // Held from before the slug is resolved to the end of the frame's
        // follow-ups, so no write moves the target's frames or its panels
        // under them (rp.md § Mosaics, The target's lock).
        let target_lock = self
            .hold_capture_target(req.target, req.frame_type, cancel)
            .await?;
        // Resolved before the camera is claimed: a bad target costs
        // no exposure (rp.md § Capture Tool Details, Target linkage).
        let target = self
            .resolve_capture_target(req.target, req.frame_type)
            .await?;
        // A frame of this camera's that answered at download and was not
        // saved fails the next capture to start through the camera,
        // before it exposes: no call was left to answer it.
        if let Some(failure) = self.frame_writes.take_failure(req.camera_id) {
            debug!(camera_id = req.camera_id, %failure, "capture refused for an earlier frame not saved");
            return Err(failure);
        }
        let mut hold = CameraHold::default();
        let downloaded = self
            .capture_holding(req, target, &mut hold, progress, cancel)
            .await;
        // A capture that ends before its download still holds its
        // camera's slot. It goes back before the call answers, so the
        // next capture through the camera does not wait on a slot
        // nothing exposes under.
        hold.release();
        drop(hold);
        let frame = downloaded?;

        let answer = (
            frame.record.image_path.clone(),
            frame.record.document_id.clone(),
        );
        // Being written from its download: lookups of it wait, and the
        // progress and frame-number scans count it.
        let writing = self.image_cache.writing().begin(
            &frame.record.document_id,
            std::path::PathBuf::from(&frame.record.image_path),
            frame.record.taken_as(),
        );
        // A camera writes its frames one at a time, in capture order.
        let order = self.frame_writes.order(&frame.exposure.camera_id);
        match after.answer_at {
            AnswerAt::Persisted => {
                self.write_frame(
                    frame,
                    writing,
                    order.lock_owned().await,
                    target_lock,
                    after,
                    Answered::AfterTheWrite,
                )
                .await?;
            }
            AnswerAt::Downloaded => {
                let order = order.lock_owned().await;
                let this = self.clone();
                tokio::spawn(async move {
                    // A failure here has no call to answer: `write_frame`
                    // reports it on the event, in the log and to the
                    // camera's next capture.
                    let _ = this
                        .write_frame(
                            frame,
                            writing,
                            order,
                            target_lock,
                            after,
                            Answered::AtDownload,
                        )
                        .await;
                });
            }
        }
        Ok(answer)
    }

    /// Write a downloaded frame, holding its place among the frames
    /// being written (`writing`) and its camera's write order (`order`)
    /// until the write ends, then emit the exposure's ending event and,
    /// when the capture asked, start measuring and solving the frame, each
    /// holding the lock of the frame's target (`target_lock`) until it ends.
    async fn write_frame(
        &self,
        frame: DownloadedFrame,
        writing: persistence::WritingFrame,
        order: tokio::sync::OwnedMutexGuard<()>,
        target_lock: Option<Together>,
        after: AfterDownload,
        answered: Answered,
    ) -> std::result::Result<(), String> {
        let DownloadedFrame {
            exposure,
            record,
            image_array,
        } = frame;
        let document_id = record.document_id.clone();
        let image_path = record.image_path.clone();
        let written = self.persist_frame(record, image_array).await;
        // Out of the registry before the ending event, so a subscriber
        // that looks the frame up on `exposure_complete` does not wait.
        drop(writing);
        drop(order);
        let key = match written {
            Ok(key) => {
                self.emit_exposure_complete(&exposure, &document_id, &image_path);
                key
            }
            Err(e) => {
                if answered == Answered::AtDownload {
                    warn!(
                        camera_id = %exposure.camera_id,
                        %document_id,
                        file_path = %image_path,
                        error = %e,
                        "a frame whose capture answered at download was not saved"
                    );
                    self.emit_exposure_failed(
                        &exposure,
                        serde_json::json!({
                            "error": e,
                            "document_id": document_id,
                            "file_path": image_path,
                        }),
                    );
                    self.frame_writes.keep_failure(
                        &exposure.camera_id,
                        format!("frame {document_id} was not saved: {e}"),
                    );
                } else {
                    self.emit_exposure_failed(&exposure, serde_json::json!({ "error": e }));
                }
                return Err(e);
            }
        };
        // The measurement does not wait for the solve, and hears of the
        // solution to place the target's highlight by it.
        let (solved, on_solution) = if after.solve && after.measure.is_some() {
            let (solved, on_solution) = oneshot::channel();
            (Some(solved), Some(on_solution))
        } else {
            (None, None)
        };
        let written = WrittenFrame {
            document_id: &document_id,
            image_path: &image_path,
            key: &key,
        };
        if let Some(policy) = after.measure {
            self.start_measuring(
                &exposure,
                written,
                &policy,
                on_solution,
                target_lock.clone(),
            );
        }
        if after.solve {
            self.start_solving(
                &exposure.camera_id,
                exposure.frame_type,
                written,
                solved,
                target_lock,
            );
        }
        Ok(())
    }

    /// Measure a written frame in its camera's measurement lane and emit
    /// `frame_measured` (rp.md § Capture Tool Details, Measuring the
    /// frame). A frame written while the camera's previous frame is
    /// still being measured is not measured. The lane is free before
    /// `frame_measured` goes out, so the first frame the camera writes
    /// after the event is measured. The measurement runs on a task of its
    /// own, which nothing waits for, shutdown included, but a write that
    /// moves the target's frames, whose lock it holds (`target_lock`). It
    /// goes on after the event when the frame is being solved, still
    /// holding the lock: `on_solution` says when the target's highlight can
    /// be placed by the frame's solution.
    fn start_measuring(
        &self,
        exposure: &ExposureOperation,
        frame: WrittenFrame<'_>,
        policy: &MeasurePolicy,
        on_solution: Option<oneshot::Receiver<()>>,
        target_lock: Option<Together>,
    ) {
        let WrittenFrame {
            document_id,
            image_path,
            key,
        } = frame;
        let Some(lane) = self.frame_writes.start_measuring(&exposure.camera_id) else {
            debug!(
                camera_id = %exposure.camera_id,
                document_id,
                "frame not measured: the camera's previous frame is still being measured"
            );
            return;
        };
        let mut payload = serde_json::json!({
            "document_id": document_id,
            "file_path": image_path,
            "train_id": self
                .trains
                .train_for_camera(&exposure.camera_id)
                .map(|train| train.id.as_str()),
            "frame_type": exposure.frame_type,
            "frame": key,
        });
        let params = ResolvedParams {
            threshold_sigma: policy.threshold_sigma,
            min_area: policy.min_area,
            max_area: policy.max_area,
        };
        let this = self.clone();
        let document_id = document_id.to_owned();
        tokio::spawn(async move {
            let measured = this.measure_via_document(&document_id, &params).await;
            let result = match &measured {
                Ok(result) => {
                    let section = serde_json::to_value(result).unwrap_or(serde_json::Value::Null);
                    if let Err(e) = this
                        .image_cache
                        .put_section(&document_id, "image_analysis", section)
                        .await
                    {
                        warn!(error = %e, %document_id, "image_analysis section dropped: the sidecar write failed");
                    }
                    serde_json::json!({
                        "hfr": result.hfr,
                        "star_count": result.star_count,
                        "saturated_star_count": result.saturated_star_count,
                        "background_mean": result.background_mean,
                        "background_stddev": result.background_stddev,
                        "pixel_count": result.pixel_count,
                        "target_highlight": result.target_highlight,
                        "error": null,
                    })
                }
                Err(e) => {
                    debug!(error = %e, %document_id, "a written frame could not be measured");
                    serde_json::json!({
                        "hfr": null,
                        "star_count": null,
                        "saturated_star_count": null,
                        "background_mean": null,
                        "background_stddev": null,
                        "pixel_count": null,
                        "target_highlight": null,
                        "error": e.to_string(),
                    })
                }
            };
            if let (Some(payload), serde_json::Value::Object(result)) =
                (payload.as_object_mut(), result)
            {
                payload.extend(result);
            }
            let replacing = measured.ok().zip(on_solution);
            // Held on for a highlight still to be replaced: that reads the
            // frame's files and writes its sidecar too.
            let target_lock = target_lock.filter(|_| replacing.is_some());
            lane.release_and(|| this.event_bus.emit("frame_measured", payload));
            if let Some((measured, on_solution)) = replacing {
                this.replace_highlight_once_solved(&document_id, measured, on_solution)
                    .await;
            }
            drop(target_lock);
        });
    }

    /// The body of `check_camera` (rp.md § Checking a camera for a
    /// wedge): one dark exposure of `duration` at full frame, through
    /// the camera's capture slot as a capture takes it, keeping
    /// nothing: no file, no exposure document, no
    /// exposure events. A check that gives up on its frame while the
    /// camera may still be exposing it aborts the exposure and keeps the
    /// slot while the camera winds down, as a capture does.
    pub(crate) async fn do_check_camera(
        &self,
        camera_id: &str,
        lease_id: Option<&str>,
        duration: Duration,
        cancel: &Cancel,
    ) -> CameraCheck {
        let mut hold = CameraHold::default();
        let check = self
            .check_holding(camera_id, lease_id, duration, &mut hold, cancel)
            .await;
        hold.release();
        drop(hold);
        debug!(camera_id, verdict = check.verdict.as_str(), elapsed = ?check.elapsed, "checked a camera for a wedge");
        check
    }

    /// [`Self::do_check_camera`], filling `hold` with what the check
    /// takes of its camera. The caller releases what is left in it.
    async fn check_holding(
        &self,
        camera_id: &str,
        lease_id: Option<&str>,
        duration: Duration,
        hold: &mut CameraHold,
        cancel: &Cancel,
    ) -> CameraCheck {
        let CameraClaim {
            cam,
            readout_time_estimate,
            invariants,
            mut motion_permit,
            mut lease_call,
            indoor_slot: _indoor_slot,
        } = match self
            .claim_camera(camera_id, lease_id, false, cancel, hold)
            .await
        {
            Ok(claim) => claim,
            Err(e) => return CameraCheck::unavailable(e),
        };
        if let Err(e) = apply_frame_geometry(
            &cam,
            crate::mcp::built_in::camera::DEFAULT_BINNING,
            &invariants,
        )
        .await
        {
            return CameraCheck::unavailable(e);
        }
        if let Err(e) = cam.start_exposure(duration, false).await {
            return CameraCheck::unavailable(format!("failed to start exposure: {e}"));
        }
        let started = Instant::now();
        if let Err(wait) = Self::wait_for_image_ready(&cam, duration, None, cancel).await {
            let elapsed = started.elapsed();
            // The wait has aborted a frame the camera may still be
            // exposing; the check keeps the camera until it stops, as a
            // capture does.
            if wait.may_still_expose() {
                let abandoned = (hold.take(), motion_permit.take(), lease_call.take());
                wind_down(&cam, camera_id, abandoned, started, duration);
            }
            return match wait {
                ReadyWait::Backstop(message) => {
                    debug!(camera_id, %message, "test frame not ready by the readout backstop; aborted it");
                    CameraCheck {
                        verdict: CheckVerdict::Wedged,
                        elapsed: Some(elapsed),
                        error: None,
                    }
                }
                ReadyWait::Abandoned(message) | ReadyWait::Failed(message) => {
                    CameraCheck::unavailable(message)
                }
            };
        }
        let elapsed = started.elapsed();
        let image_array = match download_frame(&cam, hold).await {
            Ok(image_array) => image_array,
            Err(e) => return CameraCheck::unavailable(e),
        };
        let all_zero = image_array.iter().all(|&pixel| pixel == 0);
        CameraCheck {
            verdict: frame_verdict(elapsed, duration, readout_time_estimate, all_zero),
            elapsed: Some(elapsed),
            error: None,
        }
    }

    /// [`Self::do_capture`], filling `hold` with what the capture takes
    /// of its camera. The caller releases what is left in it.
    async fn capture_holding(
        &self,
        req: CaptureRequest<'_>,
        target: Option<ResolvedTarget>,
        hold: &mut CameraHold,
        progress: Option<&dyn ProgressEmitter>,
        cancel: &Cancel,
    ) -> std::result::Result<DownloadedFrame, String> {
        let camera_id = req.camera_id;
        let duration = req.duration;
        // One capture through a camera at a time (rp.md § Capture Tool
        // Details, Concurrency): the slot is held from the first
        // geometry write until the frame is downloaded, so a second
        // capture through this camera queues here rather than
        // interleaving its writes with this one's.
        //
        // Exposures through a train's camera contend with mount motion
        // (rp.md § Mount Motion Gate): hold the gate shared for the
        // whole pipeline, so a pending slew/dither delays this
        // exposure's start rather than trailing its stars. Only a
        // camera outside every train bypasses the gate — trains are
        // enrichment, not a gate. Under a train lease the lease holds
        // both. `exposure_started` below is emitted only after both
        // waits, keeping its deadline honest.
        let CameraClaim {
            cam,
            readout_time_estimate,
            invariants,
            mut motion_permit,
            mut lease_call,
            indoor_slot: _indoor_slot,
        } = self
            .claim_camera(
                camera_id,
                req.lease_id,
                gate::capture_needs_the_sky(req.frame_type, req.light_source),
                cancel,
                hold,
            )
            .await?;

        let invariants = self
            .readout_mode_step(&cam, &req, invariants, cancel)
            .await?;

        // Frame geometry is written before `exposure_started` is
        // emitted: a rejected `binning` or an unreachable camera then
        // produces a plain tool error and no started/failed pair —
        // nothing was exposed, and the Sentinel watchdog should not see
        // a phantom operation.
        //
        // Raced against cancellation the same way the motion permit is:
        // up to thirteen device round-trips ([`apply_capture_settings`]),
        // and a camera slow to answer them would otherwise let a cancelled
        // call go on to start a real exposure and only notice at the
        // first readout poll.
        let binning = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(cancel.error()),
            applied = apply_capture_settings(&cam, &req, &invariants) => applied?,
        };

        let (document_id, uuid8) = new_document_ids();
        let mut image_path = self.flat_frame_path(&uuid8);

        let exposure = ExposureOperation {
            id: Uuid::new_v4().to_string(),
            started_at: Timestamp::now(),
            camera_id: camera_id.to_owned(),
            frame_type: req.frame_type,
            target: target.as_ref().map(ResolvedTarget::filed_under),
        };
        self.emit_exposure_started(&exposure, duration, readout_time_estimate);

        // Run the exposure body (start → poll → download) inside one
        // future, so a failure emits the `exposure_failed` that mirrors
        // the `exposure_started` above under its `operation_id`; the
        // write emits the ending event of a frame that got this far. `?`
        // and early `return Err` inside resolve to this block's Result.
        let downloaded: std::result::Result<(FrameRecord, ImageArray), String> = async {
            cam.start_exposure(duration, exposure_light(req.frame_type))
                .await
                .map_err(|e| format!("failed to start exposure: {e}"))?;
            // rp's own reading of the exposure start — what bounds, and
            // stands in for, the driver's `LastExposureStartTime` (rp.md
            // § Core Fields, `exposure_started_at`).
            let start_returned_at = Timestamp::now();

            let exposure_start = Instant::now();

            // The mount and the guider are read on their own tasks while
            // the camera exposes; a read still out past its grace once the
            // frame is ready is dropped, not waited on (rp.md § Core
            // Fields, `pointing`, and § Rig state).
            let start_reads = self.start_reads();
            // A failed or cancelled exposure returns at once, and drops
            // (so aborts) those reads with it.
            if let Err(wait) = Self::wait_for_image_ready(&cam, duration, progress, cancel).await {
                // A capture that gave up on a frame its camera may still
                // be exposing — cancelled, past the backstop, or unable
                // to read `ImageReady` — gives the gate back as soon as
                // its abort is sent, and keeps only its camera's slot
                // while the camera winds down.
                if wait.may_still_expose() {
                    let abandoned = (hold.take(), motion_permit.take(), lease_call.take());
                    wind_down(&cam, camera_id, abandoned, exposure_start, duration);
                }
                return Err(wait.into_message());
            }
            let window = ExposureWindow {
                requested: exposure.started_at,
                start_returned: start_returned_at,
                ready: Timestamp::now(),
            };

            // The exposure is done: a cancel no longer stops anything
            // physical, so the reads finish and the frame is kept. One
            // stuck behind an unbounded read still releases the camera at
            // the reads' deadline; on a tie the reads win (`biased`).
            let deadline = auxiliary_read_deadline();
            let reads = tokio::select! {
                biased;
                reads = self.ready_frame_reads(&req, &cam, window, start_reads, &invariants, deadline) => reads,
                () = cancelled_past_read_bound(cancel, deadline) => return Err(cancel.error()),
            };

            let naming = self
                .frame_naming(&req, target, binning, &reads, &uuid8)
                .await?;
            if let Some(rendered) = naming.path {
                image_path = rendered;
            }

            let image_array = download_frame(&cam, hold).await?;
            // Nothing after the download moves anything a motion could
            // spoil: the gate goes back with the camera (rp.md § Mount
            // Motion Gate).
            drop(motion_permit.take());

            Ok((
                FrameRecord {
                    document_id: document_id.clone(),
                    image_path: image_path.clone(),
                    camera_id: camera_id.to_owned(),
                    duration,
                    binning,
                    invariants: invariants.clone(),
                    conditions: reads.conditions,
                    mount: reads.mount,
                    rig: reads.rig,
                    filter_read: reads.filter_read,
                    target: naming.target,
                    framing: naming.framing,
                    frame_type: naming.frame_type,
                    light_source: req.light_source,
                },
                image_array,
            ))
        }
        .await;

        let (record, image_array) = downloaded.inspect_err(|e| {
            self.emit_exposure_failed(&exposure, serde_json::json!({ "error": e }));
        })?;
        Ok(DownloadedFrame {
            exposure,
            record,
            image_array,
        })
    }

    /// `resolved` stamps the document's `target`/`frame_type` fields
    /// (rp.md § Capture Tool Details, Target linkage); `None`, an
    /// untyped capture, leaves both unset. The *templated path* is a
    /// separate switch — `session.file_naming_pattern` — so a rig with no pattern
    /// configured still records what a frame is and what it is of, it
    /// just keeps the flat `<doc_uuid_8>.fits` name (and, having nothing
    /// on disk to attribute, derives no progress; rp.md § Progress
    /// derivation).
    async fn frame_naming(
        &self,
        req: &CaptureRequest<'_>,
        resolved: Option<ResolvedTarget>,
        binning: Binning,
        reads: &ReadyReads,
        uuid8: &str,
    ) -> std::result::Result<FrameNaming, String> {
        let Some(ResolvedTarget {
            frame_type,
            target,
            slug: target_slug,
            framing,
        }) = resolved
        else {
            return Ok(FrameNaming::default());
        };
        let path = if self.names_files(req.frame_type) {
            let ctx = TemplateRenderCtx {
                frame_type,
                duration: req.duration,
                binning,
                captured_at: reads.conditions.captured_at,
                sensor_temperature_c: reads.conditions.sensor_temperature_c,
                filter: &reads.filter_read,
                settings: FrameSettings::read(&reads.conditions),
                uuid8,
            };
            self.render_templated_path(target_slug, ctx).await?
        } else {
            None
        };
        Ok(FrameNaming {
            target: Some(target),
            framing,
            frame_type: Some(frame_type),
            path,
        })
    }

    /// Write a downloaded frame and its exposure document (rp.md
    /// § Persistence). The document is assembled first, because the FITS
    /// header is its export (§ FITS header); then the pixels go to
    /// disk under that header, then the sidecar and the cache entry.
    async fn persist_frame(
        &self,
        frame: FrameRecord,
        image_array: ImageArray,
    ) -> std::result::Result<FrameKey, String> {
        let (width, height, _planes) = image_array.dim();
        let (doc_width, doc_height) = sidecar_dims(width, height)?;

        // `captured_max_adu` decides whether we need a u16 or i32 buffer,
        // so it is consulted *before* collecting pixels to let us collect
        // straight into the destination type and avoid the wasted i32→u16
        // round trip.
        //
        // max_adu feeds three consumers: on-disk FITS bit-depth, cache
        // variant, and the exposure document's `max_adu` field
        // (sidecar self-describing for rehydration/archival lineage).
        // It is read with the frame's other conditions, never cached
        // per connection: a driver may tie it to the readout mode. When
        // `None` we still persist the document with `max_adu: None`,
        // write the FITS as i32 (lossless fallback), and skip the cache
        // insert.
        let captured_max_adu: Option<u32> = frame.conditions.max_adu;

        let train = self.trains.train_for_camera(&frame.camera_id);
        let microns_per_step = train
            .and_then(crate::equipment::trains::Train::terminal_focuser)
            .and_then(|id| self.equipment.find_focuser(id))
            .and_then(crate::equipment::focuser::FocuserEntry::microns_per_step);
        let optics = derive_optics(&frame.camera_id, train, &frame.invariants, microns_per_step);
        let filter = frame.filter_read.unwrap_or_else(|e| {
            debug!(camera_id = frame.camera_id, error = %e, "filter read failed; omitting the document's filter fields");
            None
        });
        let readout_mode_name = frame.conditions.readout_mode_name.clone();
        let camera = CameraIdentity::from_read(
            frame.invariants.clone(),
            self.equipment
                .find_camera(&frame.camera_id)
                .and_then(|camera| camera.config.unique_id.as_ref()),
        );
        let doc = ExposureDocument {
            id: frame.document_id.clone(),
            captured_at: crate::rfc3339::utc(frame.conditions.captured_at),
            exposure_started_at: Some(fits_header::document_timestamp(
                frame.conditions.exposure_started_at,
            )),
            file_path: frame.image_path.clone(),
            width: doc_width,
            height: doc_height,
            camera_id: Some(frame.camera_id.clone()),
            camera_name: frame.invariants.name.clone(),
            camera_unique_id: camera.unique_id,
            camera_driver_version: camera.driver_version,
            train_id: train.map(|train| train.id.clone()),
            telescope: train.and_then(|train| train.telescope.clone()),
            train_devices: train.map(exposure_train_devices),
            duration: Some(frame.duration),
            binning: Some(frame.binning),
            filter: filter.as_ref().map(|filter| filter.name.clone()),
            filter_position: filter.as_ref().map(|filter| filter.position),
            filter_wavelength_nm: filter.as_ref().and_then(|filter| filter.wavelength_nm),
            filter_wheel_name: filter.and_then(|filter| filter.wheel_name),
            gain: frame.conditions.gain,
            offset: frame.conditions.offset,
            readout_mode: frame.conditions.readout_mode,
            readout_mode_name,
            electrons_per_adu: frame.conditions.electrons_per_adu,
            max_adu: captured_max_adu,
            sensor_type: frame
                .invariants
                .sensor_type
                .map(persistence::SensorType::from),
            bayer_offset_x: frame.invariants.bayer_offset_x,
            bayer_offset_y: frame.invariants.bayer_offset_y,
            cooler_setpoint_c: frame.conditions.cooler_setpoint_c,
            sensor_temperature_c: frame.conditions.sensor_temperature_c,
            cooler_power_pct: frame.conditions.cooler_power_pct,
            pointing: frame.mount.pointing,
            pier_side: frame.mount.pier_side,
            tracking: frame.mount.tracking,
            altitude_degrees: frame.mount.altitude_degrees,
            azimuth_degrees: frame.mount.azimuth_degrees,
            airmass: frame.mount.altitude_degrees.and_then(rig_state::airmass),
            focusers: frame.rig.focusers,
            rotators: frame.rig.rotators,
            intended_position_angle_degrees: frame.framing.intended_position_angle(train),
            guiding: frame.rig.guiding,
            observing_conditions: frame.rig.observing_conditions,
            safety_monitors: frame.rig.safety_monitors,
            site: self.site.as_ref().map(persistence::ExposureSite::from),
            rp_version: Some(persistence::RP_VERSION.to_string()),
            optics,
            target: frame.target,
            frame_type: frame.frame_type,
            light_source: frame.light_source,
            sections: serde_json::Map::new(),
        };
        let header = fits_header::header_keywords(&doc);
        let key = FrameKey::of(&doc);

        let cached_pixels = write_pixels(
            &frame.image_path,
            image_array,
            (width, height),
            &frame.document_id,
            &header,
            captured_max_adu,
        )
        .await?;

        self.persist_capture_artifact(doc, cached_pixels, captured_max_adu)
            .await;
        Ok(key)
    }

    /// The shared motion-gate permit an exposure through a train's
    /// camera holds (rp.md § Mount Motion Gate); `None` for a camera
    /// outside every train. A call cancelled while queued behind a
    /// motion returns `Err` without touching the camera.
    async fn train_permit(
        &self,
        camera_id: &str,
        cancel: &Cancel,
    ) -> std::result::Result<Option<OwnedRwLockReadGuard<()>>, String> {
        if self.trains.train_for_camera(camera_id).is_none() {
            return Ok(None);
        }
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(cancel.error()),
            permit = self.motion_gate.shared() => Ok(Some(permit)),
        }
    }

    /// Emit the `exposure` started envelope with its predictive
    /// deadlines. It names the train the camera ends, the capture's
    /// `frame_type` and the slug the frame is filed under, each `null`
    /// when there is none, so a subscriber can tell what a train is
    /// imaging as its frame starts (rp.md § Events).
    fn emit_exposure_started(
        &self,
        exposure: &ExposureOperation,
        duration: Duration,
        readout_time_estimate: Duration,
    ) {
        let (predicted_ms, max_ms) = exposure_deadlines(duration, readout_time_estimate);
        self.event_bus.emit_operation(
            EventEnvelope::started(
                "exposure",
                &exposure.id,
                exposure.started_at,
                serde_json::json!({
                    "camera_id": exposure.camera_id,
                    "duration": humantime::format_duration(duration).to_string(),
                    "train_id": self
                        .trains
                        .train_for_camera(&exposure.camera_id)
                        .map(|train| train.id.as_str()),
                    "frame_type": exposure.frame_type,
                    "target": exposure.target,
                }),
            )
            .with_deadlines(predicted_ms, max_ms),
        );
    }

    /// Mirror the `exposure` started envelope with `exposure_complete`
    /// under the shared `operation_id`, once the frame is written. It
    /// names the train the camera ends (`null` for a camera outside
    /// every train) and the capture's `frame_type` (`null` for an
    /// untyped capture), so a subscriber tells a train's light frames
    /// from a focus sweep's, a centring solve's or the guide camera's
    /// (rp.md § Events).
    fn emit_exposure_complete(
        &self,
        exposure: &ExposureOperation,
        document_id: &str,
        image_path: &str,
    ) {
        self.event_bus.emit_operation(EventEnvelope::complete(
            "exposure",
            &exposure.id,
            exposure.started_at,
            serde_json::json!({
                "document_id": document_id,
                "file_path": image_path,
                "train_id": self
                    .trains
                    .train_for_camera(&exposure.camera_id)
                    .map(|train| train.id.as_str()),
                "frame_type": exposure.frame_type,
            }),
        ));
    }

    /// Mirror the `exposure` started envelope with `exposure_failed`
    /// under the shared `operation_id`: `{"error": …}`, and the frame's
    /// `document_id` and `file_path` for a write that failed after its
    /// capture answered (rp.md § Events).
    fn emit_exposure_failed(&self, exposure: &ExposureOperation, payload: serde_json::Value) {
        self.event_bus.emit_operation(EventEnvelope::failed_with(
            "exposure",
            &exposure.id,
            exposure.started_at,
            payload,
        ));
    }

    /// Persist the `wcs` section of a solve into the sidecar beside the
    /// file that was solved: the pair [`Self::do_plate_solve`] resolved
    /// before the solve, by `document_id` or by `image_path`, so the
    /// late-solve workflow's call (path-only, no `document_id` known to
    /// the caller) still updates the matching sidecar, and no second
    /// lookup can send the section to another copy of the frame.
    async fn persist_wcs_section(
        &self,
        record: Option<&ResolvedDocument>,
        fits_path: &str,
        outcome: &rp_plate_solver::SolveOutcome,
    ) {
        let payload = serde_json::json!({
            "ra_center": outcome.ra_center,
            "dec_center": outcome.dec_center,
            "pixel_scale_arcsec": outcome.pixel_scale_arcsec,
            "rotation_deg": outcome.rotation_deg,
            "solver": outcome.solver,
            "wcs_matrix": outcome.wcs_matrix,
        });
        if let Some(record) = record {
            if let Err(e) = self
                .image_cache
                .put_section_at(record, "wcs", payload)
                .await
            {
                warn!(
                    error = %e,
                    document_id = %record.document.id,
                    fits_path = %fits_path,
                    "wcs section dropped: the sidecar write failed"
                );
            }
        } else {
            debug!(
                fits_path = %fits_path,
                "image_path did not resolve to a known document; skipping wcs persistence"
            );
        }
    }

    /// What the camera can tell about the frame once it is ready, read
    /// while the capture still holds the camera — before the next
    /// capture's `StartExposure` could overwrite `LastExposureStartTime`.
    /// Cooling metadata (rp.md § Camera Cooling): the rung the
    /// controller currently holds for this camera, a best-effort
    /// post-readout temperature, and the cooler power when
    /// `reads_cooler_power`; `Gain`, `Offset`, `ReadoutMode`,
    /// `ElectronsPerADU` and `MaxADU`, read live because a client can
    /// change them; and
    /// the exposure start (rp.md § Core
    /// Fields). All auxiliary — a failed read only drops its field, never
    /// the capture — and issued together, so they cost one round-trip of
    /// latency. Read after the exposure completes, not after the FITS
    /// write, because the naming template's render step may need
    /// the sensor temperature to finalize `image_path` before the FITS
    /// write happens. `captured_at` is the window's `ready` instant —
    /// once, reused both for `{night_date}` and the document's
    /// `captured_at` field — rather than read twice a few hundred
    /// milliseconds apart. Every read is bounded by `deadline`, the
    /// temperature's too: a filename's `{sensor_temp}` renders `NA` for a
    /// read that gives up, as it does for a camera with no sensor, so no
    /// capture waits a slow one out.
    async fn capture_conditions(
        &self,
        camera_id: &str,
        cam: &Arc<dyn Camera>,
        window: ExposureWindow,
        exposure: Duration,
        invariants: &CameraInvariants,
        deadline: tokio::time::Instant,
    ) -> CaptureConditions {
        let reads_cooler_power = invariants.can_get_cooler_power == Some(true);
        let cooler_setpoint_c = self
            .cooling
            .as_ref()
            .and_then(|cooling| cooling.rung_for(camera_id));
        let cooler_power = async {
            if reads_cooler_power {
                Some(bounded_read(deadline, cam.cooler_power()).await)
            } else {
                None
            }
        };
        let (
            sensor_temperature_c,
            cooler_power,
            gain,
            offset,
            readout_mode,
            electrons_per_adu,
            max_adu,
            driver_start,
        ) = tokio::join!(
            capture_sensor_temperature(camera_id, cam, deadline),
            cooler_power,
            bounded_read(deadline, cam.gain()),
            bounded_read(deadline, cam.offset()),
            bounded_read(deadline, cam.readout_mode()),
            bounded_read(deadline, cam.electrons_per_adu()),
            bounded_read(deadline, cam.max_adu()),
            bounded_read(deadline, cam.last_exposure_start_time()),
        );
        let cooler_power_pct = recordable(
            camera_id,
            "cooler_power_pct",
            cooler_power.and_then(|read| {
                optional_read(
                    read,
                    camera_id,
                    "cooler power unavailable; the frame omits it",
                )
            }),
            f64::is_finite,
        );
        let gain = optional_read(gain, camera_id, "gain unavailable; the frame omits it");
        let offset = optional_read(offset, camera_id, "offset unavailable; the frame omits it");
        let readout_mode = optional_read(
            readout_mode,
            camera_id,
            "readout mode unavailable; the frame omits it",
        )
        .and_then(|mode| u32::try_from(mode).ok());
        let readout_mode_name =
            readout_mode_name(readout_mode, invariants.readout_modes.as_deref());
        let electrons_per_adu = recordable(
            camera_id,
            "electrons_per_adu",
            optional_read(
                electrons_per_adu,
                camera_id,
                "electrons per ADU unavailable; the frame omits it",
            ),
            |e_per_adu| e_per_adu.is_finite() && e_per_adu > 0.0,
        );
        // A ceiling of 0 would clamp every pixel of the frame to 0.
        let max_adu = recordable(
            camera_id,
            "max_adu",
            optional_read(
                max_adu,
                camera_id,
                "MaxADU unavailable; the frame omits max_adu, is written as i32 and is not cached",
            ),
            |max_adu| max_adu > 0,
        );
        let driver_start = optional_read(
            driver_start,
            camera_id,
            "LastExposureStartTime unavailable; recording rp's own exposure start",
        )
        .and_then(|at| Timestamp::try_from(at).ok());
        CaptureConditions {
            captured_at: window.ready,
            exposure_started_at: exposure_start(driver_start, window, exposure),
            cooler_setpoint_c,
            sensor_temperature_c,
            cooler_power_pct,
            gain,
            offset,
            readout_mode,
            readout_mode_name,
            electrons_per_adu,
            max_adu,
        }
    }

    /// The reads a frame takes once it is ready, while the capture still
    /// holds the camera: the mount read's grace
    /// ([`finished_spawned_read`]), the camera's conditions, the filter
    /// wheel and the rest of the rig ([`RigState`]), all at once. The
    /// wheel is read only now, beside the camera's own reads: a
    /// camera-integrated wheel answers through the camera's driver,
    /// which is not queried mid-exposure. When the filename depends on
    /// it the read is waited out rather than timed (rp.md § Core
    /// Fields, `filter`).
    async fn ready_frame_reads(
        &self,
        req: &CaptureRequest<'_>,
        cam: &Arc<dyn Camera>,
        window: ExposureWindow,
        start_reads: StartReads,
        invariants: &CameraInvariants,
        deadline: tokio::time::Instant,
    ) -> ReadyReads {
        let (mount, conditions, filter_read, rig) = tokio::join!(
            finished_spawned_read(start_reads.mount, "mount"),
            self.capture_conditions(
                req.camera_id,
                cam,
                window,
                req.duration,
                invariants,
                deadline
            ),
            self.capture_filter(req.camera_id, req.frame_type, deadline),
            self.read_rig_state(req.camera_id, start_reads.guiding, deadline),
        );
        let mut conditions = conditions;
        conditions.fill_named(req, invariants.readout_modes.as_deref());
        ReadyReads {
            mount: mount.unwrap_or_default(),
            conditions,
            filter_read,
            rig,
        }
    }

    /// Whether a capture of `frame_type` renders its filename from the
    /// naming template (rp.md § Persistence): a typed frame on a rig with
    /// `session.file_naming_pattern` set. The one predicate that both
    /// gates `render_templated_path` and keeps [`Self::capture_filter`]
    /// from timing out a read the filename depends on.
    const fn names_files(&self, frame_type: Option<FrameType>) -> bool {
        frame_type.is_some() && self.naming_templates.is_some()
    }

    /// Start the reads a capture takes as its exposure starts, each on
    /// its own task so the exposure never waits on them: the frame's one
    /// mount read ([`read_mount`]), `None` when no mount is configured or
    /// connected, and its first guider read, `None` when no guider is
    /// configured.
    fn start_reads(&self) -> StartReads {
        let mount = match self.resolve_mount() {
            Ok((_entry, mount)) => Some(SpawnedRead(tokio::spawn(read_mount(mount)))),
            Err(reason) => {
                debug!(%reason, "no mount reading for this frame");
                None
            }
        };
        StartReads {
            mount,
            guiding: self.start_guiding_read(),
        }
    }

    /// The flat `<data_directory>/<doc_uuid_8>.fits` path every
    /// capture starts from — what a frame keeps unless its
    /// `frame_type` *and* a configured `session.file_naming_pattern`
    /// render something else over it.
    fn flat_frame_path(&self, uuid8: &str) -> String {
        format!(
            "{}/{}.fits",
            self.session_config.data_directory,
            naming_template::frame_stem(None, uuid8)
        )
    }

    /// Claim the camera for one capture: wait for it, then snapshot it.
    ///
    /// The two waits come in this order (rp.md § Capture Tool Details,
    /// Concurrency): the camera's capture slot, then the
    /// motion-gate permit. Slot first, so a capture queued behind a busy
    /// camera holds no permit and never delays a pending slew; nothing
    /// holds the gate and then waits for a camera, so the two waits
    /// cannot deadlock. Both are raced against `cancel`: a call
    /// cancelled in either returns `Err` without touching the camera. A
    /// camera that has never connected is refused before either wait.
    ///
    /// The lease book decides the call first, at once (rp.md § Train
    /// Lease): under the train lease it carries (`lease_id`), refused
    /// when the lease is not held or the camera is not the lease's, the
    /// capture takes the lease's slot for the camera, since the lease
    /// holds the camera's own; without one, a capture through a camera
    /// a lease holds or drains is refused, naming the lease. Either way
    /// it takes the motion-gate permit as any capture does.
    ///
    /// The slot goes into `hold` as soon as the capture has it, its own
    /// or its lease's, before the gate.
    ///
    /// A frame that does not `need_the_sky` (a dark, a bias, a panel
    /// flat) then takes the camera's indoor slot and holds it until the
    /// capture ends: the unsafe transition does not abort a camera whose
    /// indoor slot is held, so the frame runs on through the transition
    /// (rp.md § `SafetyMonitor` Polling, step 3). It waits only while that
    /// abort is under way, so the exposure cannot start into it.
    ///
    /// The snapshot follows the waits: the connected camera handle, the
    /// train-derived focal length, and the invariant physical-sensor
    /// properties (plus the driver name) cached at connect time, cloned
    /// out of the `CameraEntry` borrow, so `do_capture` reads none of
    /// these properties from the camera per exposure (see `CameraEntry`
    /// docs). A capture can queue for a whole exposure, and a reconnect
    /// in that time may put a different device behind the entry (rp.md
    /// § Device Session Recovery), so the snapshot is taken once the
    /// capture holds the camera: it exposes on the session live when it
    /// got the camera, not the one live when it queued. The readout
    /// estimate sizes the predictive exposure deadline; omitted
    /// in config → the conservative built-in default. rp does not
    /// enforce it; it rides the `exposure_started` envelope for the
    /// Sentinel watchdog (the camera driver owns the exposure, and
    /// `CAPTURE_READOUT_GRACE` remains rp's own readout backstop).
    async fn claim_camera(
        &self,
        camera_id: &str,
        lease_id: Option<&str>,
        needs_the_sky: bool,
        cancel: &Cancel,
        hold: &mut CameraHold,
    ) -> std::result::Result<CameraClaim, String> {
        let cam_entry = self
            .equipment
            .find_camera(camera_id)
            .ok_or_else(|| format!("camera not found: {camera_id}"))?;
        let lease_call = self
            .leases
            .admit(
                lease_id,
                Reach::Device {
                    kind: CAMERA,
                    id: camera_id,
                },
                &self.trains,
            )
            .map_err(|e| format!("capture: {e}"))?
            .into_call();
        let not_connected = || format!("camera not connected: {camera_id}");
        if cam_entry.device().is_none() {
            return Err(not_connected());
        }
        hold.slot = Some(if let Some(call) = &lease_call {
            tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(cancel.error()),
                slot = call.slot() => slot.ok_or_else(|| format!("camera '{camera_id}' has no slot in its lease"))?,
            }
        } else {
            tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(cancel.error()),
                slot = cam_entry.capture_slot() => slot,
            }
        });
        let motion_permit = self.train_permit(camera_id, cancel).await?;
        let indoor_slot = if needs_the_sky {
            None
        } else {
            Some(tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(cancel.error()),
                slot = cam_entry.indoor_slot() => slot,
            })
        };
        let (cam, invariants) = cam_entry.snapshot().ok_or_else(not_connected)?;
        Ok(CameraClaim {
            cam,
            readout_time_estimate: cam_entry
                .config
                .readout_time_estimate
                .unwrap_or(DEFAULT_READOUT_TIME_ESTIMATE),
            invariants,
            motion_permit,
            lease_call,
            indoor_slot,
        })
    }

    /// Decide an actuating call that reaches `reach` (rp.md § Train
    /// Lease): the call under the lease it carries, `None` for one that
    /// runs free, or the refusal led by `tool`'s name.
    pub(crate) fn lease_call(
        &self,
        tool: &str,
        lease_id: Option<&str>,
        reach: Reach<'_>,
    ) -> std::result::Result<Option<LeaseCall>, String> {
        self.leases
            .admit(lease_id, reach, &self.trains)
            .map(Admission::into_call)
            .map_err(|e| format!("{tool}: {e}"))
    }

    /// What a start of guiding, a dither or a resume reaches (rp.md
    /// § Train Lease, "Guiding under the lease"): the guiding train's
    /// camera, when there is one, and the mount.
    pub(crate) fn guiding_reach(&self) -> Reach<'_> {
        Reach::Guiding {
            camera_id: self.trains.guiding_train().and_then(|t| t.camera_id()),
        }
    }

    /// A securing call's admission (rp.md § Train Lease, "Calls without
    /// the lease"): never refused, and under the lease it carries while
    /// that lease is held, so the call keeps it alive.
    pub(crate) fn securing_call(&self, lease_id: Option<&str>) -> Option<LeaseCall> {
        self.leases
            .admit(lease_id, Reach::Securing, &self.trains)
            .ok()
            .and_then(Admission::into_call)
    }

    /// What `open_cover` or `calibrator_on` holds for its whole run:
    /// under a held train lease, the lease's slot for the cover and the
    /// call under the lease; without one, nothing, since a cover
    /// calibrator has no slot of its own (rp.md § Train Lease, "The
    /// acquire reserves at once"). One without a lease, on a cover a
    /// lease holds, is refused at once, naming the lease.
    pub(crate) async fn cover_hold(
        &self,
        tool: &str,
        calibrator_id: &str,
        lease_id: Option<&str>,
        cancel: &Cancel,
    ) -> std::result::Result<DeviceHold, String> {
        let reach = Reach::Device {
            kind: "cover calibrator",
            id: calibrator_id,
        };
        let call = self.lease_call(tool, lease_id, reach)?;
        let slot = match &call {
            Some(call) => tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(cancel.error()),
                slot = call.slot() => slot,
            },
            None => None,
        };
        Ok(DeviceHold {
            _slot: slot,
            _call: call,
        })
    }

    /// What a move, rotation or filter change holds for its whole run:
    /// its device's slot, or, under a held train lease, the lease's
    /// slot for the device and the call under the lease (rp.md § Train
    /// Lease). The lease book decides the call first, at once: one
    /// without a lease, of a device a lease holds, is refused, naming
    /// the lease. A device rp has no entry for takes no slot: the call
    /// fails on its own lookup.
    pub(crate) async fn device_hold(
        &self,
        device: (&'static str, &str),
        slot: Option<&DeviceSlot>,
        lease_id: Option<&str>,
        cancel: &Cancel,
    ) -> std::result::Result<DeviceHold, String> {
        let (kind, device_id) = device;
        let call = self
            .leases
            .admit(
                lease_id,
                Reach::Device {
                    kind,
                    id: device_id,
                },
                &self.trains,
            )
            .map_err(|e| format!("{}: {e}", device_tool(kind)))?
            .into_call();
        let slot = if let Some(call) = &call {
            tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(cancel.error()),
                slot = call.slot() => slot,
            }
        } else {
            match slot {
                Some(slot) => Some(tokio::select! {
                    biased;
                    () = cancel.cancelled() => return Err(cancel.error()),
                    slot = slot.take(kind, device_id) => slot,
                }),
                None => None,
            }
        };
        Ok(DeviceHold {
            _slot: slot,
            _call: call,
        })
    }

    /// Poll until the frame is ready — but a not-ready camera is not
    /// necessarily still exposing. An Alpaca camera that *fails* an
    /// exposure transitions to `CameraState::Error` and leaves
    /// `ImageReady` false forever; polling `ImageReady` alone treats
    /// that as "still exposing" and loops indefinitely — as it would
    /// for `sky-survey-camera` when its follow-mode mount read times
    /// out under load and the exposure fails. Treat `Error` as terminal
    /// (surfacing the camera's stored reason via `image_array`), and
    /// cap the total wait with a deadline as a backstop for a camera
    /// wedged in `Exposing`.
    ///
    /// A wait that gives up on a frame the camera may still be exposing
    /// — cancelled, past the backstop, or unable to read `ImageReady` —
    /// sends `AbortExposure` before it returns ([`ReadyWait::may_still_expose`]):
    /// the exposure is rp's own, and nothing else will end it.
    async fn wait_for_image_ready(
        cam: &Arc<dyn Camera>,
        duration: Duration,
        progress: Option<&dyn ProgressEmitter>,
        cancel: &Cancel,
    ) -> std::result::Result<(), ReadyWait> {
        let started_at = Instant::now();
        let total_budget = duration.saturating_add(CAPTURE_READOUT_GRACE);
        // A budget too large for the clock degrades to an
        // already-expired deadline (immediate timeout), not a panic.
        let deadline = started_at.checked_add(total_budget).unwrap_or(started_at);
        let total_budget_secs = total_budget.as_secs_f64();
        // While `image_ready` returns `false` *before* the requested
        // exposure window elapses, the camera is shuttering. Switch the
        // emitted message to `"reading_out"` once we cross that mark —
        // most cameras hold `image_ready` false until the readout
        // download finishes too (a long sky-survey download in CI is
        // the slow case). The boundary is informational; the emit
        // cadence is unchanged.
        let mut last_progress_at = started_at;
        let mut idle_streak: u32 = 0;
        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    // Stop-class counterpart (rp.md § In-Flight Tool
                    // Calls): the caller is gone, so stop the shutter
                    // rather than expose for nobody.
                    abort_given_up(cam, "the call was cancelled").await;
                    return Err(ReadyWait::Abandoned(cancel.error()));
                }
                () = tokio::time::sleep(Duration::from_millis(100)) => {}
            }
            match cam.image_ready().await {
                Ok(true) => return Ok(()),
                Ok(false) => {
                    // A transient `camera_state` read error is non-fatal —
                    // `ImageReady` stays the primary signal and the deadline
                    // below still bounds the wait.
                    match cam.camera_state().await {
                        Ok(CameraState::Error) => {
                            let detail = cam.image_array().await.err().map_or_else(
                                || "camera reported error state".to_string(),
                                |e| e.to_string(),
                            );
                            return Err(ReadyWait::Failed(format!("exposure failed: {detail}")));
                        }
                        // An aborted exposure (the safety enforcer's
                        // best-effort AbortExposure, an operator abort)
                        // returns the camera to Idle with no image —
                        // waiting out the readout backstop here would
                        // hold the shared motion-gate permit for the
                        // whole grace window, blocking the recovery
                        // slew that follows a safety interruption. Two
                        // consecutive Idle reads (plus a final
                        // ImageReady re-check) guard against a driver
                        // flapping through Idle as readout completes.
                        Ok(CameraState::Idle) => {
                            idle_streak = idle_streak.saturating_add(1);
                            if idle_streak >= 2 {
                                match cam.image_ready().await {
                                    Ok(true) => return Ok(()),
                                    Ok(false) => {
                                        return Err(ReadyWait::Failed(
                                            "exposure aborted: camera is idle with no image"
                                                .to_string(),
                                        ))
                                    }
                                    // A read error is a read error, not
                                    // an abort — same treatment as the
                                    // outer poll's Err arm.
                                    Err(e) => {
                                        return Err(ReadyWait::Failed(format!(
                                            "error checking image ready: {e}"
                                        )))
                                    }
                                }
                            }
                        }
                        _ => idle_streak = 0,
                    }
                    let now = Instant::now();
                    if now >= deadline {
                        abort_given_up(cam, "the frame was not ready by the readout backstop")
                            .await;
                        return Err(ReadyWait::Backstop(format!(
                            "timeout waiting for image_ready after {total_budget:?}"
                        )));
                    }
                    if let Some(sink) = progress {
                        if now.duration_since(last_progress_at) >= PROGRESS_INTERVAL {
                            let elapsed = now.duration_since(started_at).as_secs_f64();
                            let phase = if now.duration_since(started_at) < duration {
                                "exposing"
                            } else {
                                "reading_out"
                            };
                            sink.emit(elapsed, Some(total_budget_secs), Some(phase.to_string()))
                                .await;
                            last_progress_at = now;
                        }
                    }
                }
                // The camera's state is unknown, so it may still be
                // exposing, unlike the re-check above, which follows two
                // `Idle` reads.
                Err(e) => {
                    abort_given_up(cam, "ImageReady could not be read").await;
                    return Err(ReadyWait::Abandoned(format!(
                        "error checking image ready: {e}"
                    )));
                }
            }
        }
    }

    /// Render the templated directory + file path for a typed frame
    /// (rp.md § Capture Tool Details, Target linkage). `Ok(None)`
    /// when no `session.file_naming_pattern` is configured — the frame
    /// keeps the flat `<doc_uuid_8>.fits` name.
    async fn render_templated_path(
        &self,
        target_slug: rp_targets::TargetSlug,
        ctx: TemplateRenderCtx<'_>,
    ) -> std::result::Result<Option<String>, String> {
        let Some(templates) = self.naming_templates.as_ref() else {
            return Ok(None);
        };
        // `{filter}`/`{filter_position}` render the fixed `"NA"`/`0`
        // where no filter applies; a failed read fails the capture
        // rather than mis-filing the frame (rp.md § Capture Tool
        // Details, *Filter resolution*).
        let (filter_name, filter_position) = match ctx.filter {
            Ok(Some(filter)) => (filter.name.clone(), filter.position),
            Ok(None) => ("NA".to_string(), 0),
            Err(e) => return Err(e.clone()),
        };
        let binning = ctx.binning;
        let night_date = self
            .site
            .as_ref()
            .map(|site| site.night_date(ctx.captured_at));

        // No reading — a camera with no sensor, or a read that gave none
        // — renders `{sensor_temp}` as `NA`, never as a temperature
        // (rp.md § Capture Tool Details, *Sensor temperature*).
        #[expect(
            clippy::as_conversions,
            clippy::cast_possible_truncation,
            reason = "a reading is one `reportable_temperature` passes, so its rounded value converts to i32 exactly"
        )]
        let sensor_temp = ctx
            .sensor_temperature_c
            .map_or(naming_template::SensorTemp::Unknown, |t| {
                naming_template::SensorTemp::Celsius(t.round() as i32)
            });
        let mut fields = naming_template::TemplateFields {
            target: Some(target_slug),
            filter: Some(filter_name.clone()),
            binning: Some(binning),
            exposure_duration: Some(ctx.duration),
            filter_position: Some(filter_position),
            sensor_temp: Some(sensor_temp),
            night_date,
            frame_type: Some(ctx.frame_type),
            readout_mode: Some(ctx.settings.readout_mode),
            gain: Some(ctx.settings.gain),
            offset: Some(ctx.settings.offset),
            ..Default::default()
        };

        let dir_relative = templates
            .directory
            .render(&fields)
            .map_err(|e| format!("capture: failed to render session.directory_pattern: {e}"))?;
        let scan_dir =
            std::path::Path::new(&self.session_config.data_directory).join(&dir_relative);
        let frame_number = next_frame_number(
            &templates.file,
            &scan_dir,
            &fields,
            self.image_cache.writing(),
        )
        .await?;
        fields.frame_number = Some(frame_number);
        // The suffix `render` appends after the last token — every
        // frame carries it, so the disk-fallback resolver can find this
        // one by id again (rp.md § Persistence).
        fields.uuid8 = Some(ctx.uuid8.to_string());

        let file_base = templates
            .file
            .render(&fields)
            .map_err(|e| format!("capture: failed to render session.file_naming_pattern: {e}"))?;

        Ok(Some(
            scan_dir
                .join(format!("{file_base}.fits"))
                .to_string_lossy()
                .into_owned(),
        ))
    }

    /// Hold the lock of the target a capture names, together with the
    /// target's other captures: it waits only for a write that moves the
    /// target's frames or its panels, or that is waiting to (rp.md
    /// § Mosaics, The target's lock). `None` for a capture that
    /// names no target, or a slug that is none, which
    /// [`Self::resolve_capture_target`] refuses.
    async fn hold_capture_target(
        &self,
        target: Option<&str>,
        frame_type: Option<FrameType>,
        cancel: &Cancel,
    ) -> std::result::Result<Option<Together>, String> {
        let Some(slug) = target
            .filter(|_| frame_type.is_some())
            .and_then(|target| rp_targets::TargetSlug::new(target).ok())
        else {
            return Ok(None);
        };
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(cancel.error()),
            held = self.target_locks.together(&slug) => Ok(Some(held)),
        }
    }

    /// Resolves `do_capture`'s `target`/`frame_type` into the exposure
    /// document's `target` field plus the `TargetSlug` `render` needs
    /// (rp.md § Capture Tool Details, Target linkage), before the
    /// capture claims its camera. An untyped capture (`frame_type`
    /// `None`) resolves to `None` and ignores `target`. An explicit
    /// `target` always resolves against the store regardless of
    /// `frame_type` (an unknown slug or an absent store both error): a
    /// row, or a mosaic's panel, whose slug resolves to the panel's
    /// centre and display name (rp.md § Mosaics). A `Light` frame naming
    /// a mosaic target's own slug is its anchor panel's, which stands where
    /// the single target did, so a run that chose the target before it
    /// became a mosaic goes on imaging where it points; one of a mosaic
    /// without an anchor panel is refused, since no panel would count it.
    /// Absent `target`: `Light` errors (a Light frame always needs a
    /// real target), `Dark`/`Flat`/`Bias` fall back to
    /// [`rp_vocabulary::FrameType::calibration_slug`].
    async fn resolve_capture_target(
        &self,
        target: Option<&str>,
        frame_type: Option<FrameType>,
    ) -> std::result::Result<Option<ResolvedTarget>, String> {
        let Some(frame_type) = frame_type else {
            return Ok(None);
        };
        if let Some(target) = target {
            let slug = rp_targets::TargetSlug::new(target)
                .map_err(|e| format!("capture: invalid target slug '{target}': {e}"))?;
            if self.target_store.is_none() {
                return Err("capture: target store not configured".to_string());
            }
            let unknown = |e: String| format!("capture: unknown target '{target}': {e}");
            let mut found = self.resolve_slug(&slug).await.map_err(unknown)?;
            if let (FrameType::Light, Some(mosaic)) = (frame_type, &found.target.mosaic) {
                let Some(anchor) = mosaic.anchor else {
                    let panels = mosaic.numbers();
                    return Err(format!(
                        "capture: '{target}' is a mosaic of {} panels, and a Light frame under \
                         its own slug would count toward none of them: name a panel, such as \
                         '{target}--p{}'",
                        panels.len(),
                        panels.first().copied().unwrap_or(1)
                    ));
                };
                let panel = slug.panel(anchor);
                debug!(target = %slug, %panel, "a Light capture naming a mosaic's own slug is its anchor panel's");
                found = self.resolve_slug(&panel).await.map_err(unknown)?;
            }
            let framing = Framing::StoreTarget {
                position_angle_degrees: found.target.position_angle_degrees,
            };
            let mut exposure_target = persistence::ExposureTarget::from(&found.target);
            exposure_target.mosaic =
                found
                    .panel_of
                    .map(|panel_of| persistence::document::ExposureMosaic {
                        slug: panel_of.slug,
                        panel: panel_of.panel,
                    });
            return Ok(Some(ResolvedTarget {
                frame_type,
                target: exposure_target,
                slug: found.target.slug,
                framing,
            }));
        }

        match frame_type.calibration_slug() {
            Some(reserved) => {
                // Infallible in practice — `calibration_slug`'s three
                // values are static lowercase-ASCII literals,
                // always valid `TargetSlug`s — but propagate rather than
                // `expect()` per this crate's no-panics-outside-tests rule.
                let slug = rp_targets::TargetSlug::new(reserved).map_err(|e| {
                    format!("internal: reserved calibration slug '{reserved}' is invalid: {e}")
                })?;
                let field = persistence::ExposureTarget {
                    slug: reserved.to_string(),
                    display_name: None,
                    ra_hours: None,
                    dec_degrees: None,
                    catalog_object: None,
                    mosaic: None,
                };
                Ok(Some(ResolvedTarget {
                    frame_type,
                    target: field,
                    slug,
                    framing: Framing::NoStoreTarget,
                }))
            }
            None => Err("capture: frame_type Light requires target".to_string()),
        }
    }

    /// The capture's one filter-wheel read, feeding both the document's
    /// `filter` field and the `{filter}`/`{filter_position}` naming
    /// tokens: a live read from the camera's train filter wheel for a
    /// `Light`, `Flat` or untyped frame; never a read for `Dark`/`Bias`,
    /// since dark current isn't filter-dependent and an incidental wheel
    /// position on a dark is noise (rp.md § Capture Tool Details).
    async fn read_frame_filter(
        &self,
        camera_id: &str,
        frame_type: Option<FrameType>,
    ) -> FilterRead {
        if matches!(frame_type, Some(FrameType::Dark | FrameType::Bias)) {
            return Ok(None);
        }
        self.live_filter(camera_id).await
    }

    /// [`Self::read_frame_filter`] as a capture runs it: bounded by
    /// `deadline` where the filename does not depend on it, since a slow
    /// wheel must not fail such a capture; waited out where it does
    /// ([`Self::names_files`]), rather than lose a finished exposure to
    /// a slow read (rp.md § Core Fields, `filter`).
    pub(super) async fn capture_filter(
        &self,
        camera_id: &str,
        frame_type: Option<FrameType>,
        deadline: tokio::time::Instant,
    ) -> FilterRead {
        let read = self.read_frame_filter(camera_id, frame_type);
        if self.names_files(frame_type) {
            read.await
        } else {
            bounded_read(deadline, read).await
        }
    }

    /// Reads the live filter name + position from `camera_id`'s train,
    /// if it has a filter wheel. `Ok(None)` (not an error) when the
    /// camera isn't in a train, or the train has no filter wheel — the
    /// common case for mono/OSC rigs. Mirrors `get_filter`'s read
    /// logic (`built_in/filter_wheel.rs`).
    async fn live_filter(&self, camera_id: &str) -> FilterRead {
        let Some(train) = self.trains.train_for_camera(camera_id) else {
            return Ok(None);
        };
        let Some(fw_id) = train
            .devices
            .iter()
            .find(|d| d.kind == TrainDeviceKind::FilterWheel)
            .map(|d| d.id.clone())
        else {
            return Ok(None);
        };
        let Some(fw_entry) = self.equipment.find_filter_wheel(&fw_id) else {
            return Ok(None);
        };
        let Some((fw, invariants)) = fw_entry.session.snapshot() else {
            return Ok(None);
        };
        let position = fw
            .position()
            .await
            .map_err(|e| format!("failed to read filter wheel '{fw_id}' position: {e}"))?;
        let Some(position) = position else {
            return Err(format!("filter wheel '{fw_id}' is moving"));
        };
        let name = fw_entry
            .config
            .filter_name_at(position)
            .map_or_else(|| format!("Filter {position}"), str::to_string);
        Ok(Some(FilterInBeam {
            name,
            position: u32::try_from(position).unwrap_or(u32::MAX),
            wavelength_nm: fw_entry.config.filter_wavelength_at(position),
            wheel_name: invariants.name,
        }))
    }

    /// Plan a focuser move from the focuser's current position: the legs
    /// to command (one, or overshoot-then-target under backlash
    /// compensation — see [`plan_focuser_legs`]), each with its own
    /// predictive deadline from its hop and the configured step rate
    /// (rp.md § Event Envelope):
    /// `leg_predicted = |leg − previous| / steps_per_sec`,
    /// `leg_max = max(leg_predicted × 2, MIN_FOCUSER_DEADLINE)`. The
    /// `(predicted_ms, max_ms)` pair riding the `move_focuser_started`
    /// envelope sums both over the legs.
    ///
    /// `Err` if the focuser can't be resolved, the pre-move position read
    /// fails, or an absurdly small (but config-valid) step rate makes the
    /// deadline overflow `Duration` (`try_from_secs_f64`); the caller then
    /// falls back to a single uncompensated leg on
    /// [`FOCUSER_DEADLINE_FALLBACK`] and omits the envelope deadline fields.
    async fn plan_focuser_move(
        &self,
        focuser_id: &str,
        target: i32,
    ) -> std::result::Result<FocuserMovePlan, String> {
        let foc_entry = self
            .equipment
            .find_focuser(focuser_id)
            .ok_or_else(|| format!("focuser not found: {focuser_id}"))?;
        let (foc, bounds) = foc_entry
            .device_with_travel_bounds()
            .ok_or_else(|| format!("focuser not connected: {focuser_id}"))?;
        let rate = foc_entry.config.steps_per_sec.value();
        let current = foc
            .position()
            .await
            .map_err(|e| format!("failed to read focuser position: {e}"))?;
        let (positions, backlash_compensated) =
            plan_focuser_legs(current, target, foc_entry.config.backlash.as_ref(), bounds);
        // Each leg is bounded like a single move: its own hop over the
        // rate, with the headroom and the floor. A leg that stalls to
        // its deadline therefore leaves the next one a full budget
        // instead of none. The envelope reports the sums over the legs.
        let mut previous = current;
        let mut predicted_secs = 0.0_f64;
        let mut max_secs = 0.0_f64;
        let mut legs = Vec::with_capacity(positions.len());
        for leg_target in positions {
            // The i64 difference of two i32s is at most 2^32 − 1, so the
            // `u32` conversion cannot fail and `f64` carries it exactly.
            let hop = i64::from(leg_target)
                .saturating_sub(i64::from(previous))
                .unsigned_abs();
            let hop = f64::from(u32::try_from(hop).unwrap_or(u32::MAX));
            let leg_predicted_secs = hop / rate;
            let leg_max_secs = (leg_predicted_secs * FOCUSER_DEADLINE_HEADROOM)
                .max(MIN_FOCUSER_DEADLINE.as_secs_f64());
            let deadline = Duration::try_from_secs_f64(leg_max_secs).map_err(|e| {
                format!(
                    "predicted focuser deadline out of range \
                     (steps_per_sec {rate}, hop {hop} steps): {e}"
                )
            })?;
            predicted_secs += leg_predicted_secs;
            max_secs += leg_max_secs;
            legs.push(FocuserLeg {
                target: leg_target,
                deadline,
            });
            previous = leg_target;
        }
        #[expect(
            clippy::as_conversions,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "envelope milliseconds; `as` saturates at the u64 rails and `try_from_secs_f64` already rejected out-of-range budgets"
        )]
        let (predicted_ms, max_ms) = (
            (predicted_secs * 1000.0).round() as u64,
            (max_secs * 1000.0).round() as u64,
        );
        Ok(FocuserMovePlan {
            legs,
            backlash_compensated,
            predicted_ms,
            max_ms,
        })
    }

    /// Resolve a focuser, validate the requested `position` against its
    /// travel bounds ([`crate::equipment::FocuserEntry::device_with_travel_bounds`]),
    /// issue the Alpaca move (as an overshoot-then-target pair when the focuser's
    /// `backlash` block asks for it), poll until the focuser has settled
    /// on each leg (bounded by a predicted deadline; see
    /// [`Self::plan_focuser_move`]), and return the focuser's reported
    /// `position` after settling plus whether the move was compensated.
    ///
    /// This is the body of the `move_focuser` MCP tool.
    ///
    /// When `progress` is `Some`, the `is_moving` poll loop emits
    /// `notifications/progress` every [`PROGRESS_INTERVAL`] so a
    /// watching client sees the move advance. `None` (unit tests,
    /// clients without `progressToken`) makes the emission a no-op.
    /// `cancel` halts the focuser and ends the call (rp.md § In-Flight
    /// Tool Calls).
    ///
    /// The move runs under the train lease `lease_id` names when it is
    /// `Some` (rp.md § Train Lease). The move
    /// holds the focuser's slot, or the lease's slot for it, from its
    /// plan to its last leg's settle (§ Focuser Tool Details), so a
    /// lease refusal or a cancelled wait is a plain error before any
    /// event. A move that may have left the focuser moving, a
    /// [`MoveError::Unsettled`] end, answers at once and hands the slot to
    /// [`wind_down_focuser`], which keeps it until the focuser stops.
    pub(crate) async fn do_move_focuser_under(
        &self,
        focuser_id: &str,
        position: i32,
        lease_id: Option<&str>,
        progress: Option<&dyn ProgressEmitter>,
        cancel: &Cancel,
    ) -> std::result::Result<FocuserMoveOutcome, String> {
        let slot = self
            .equipment
            .find_focuser(focuser_id)
            .map(|entry| &entry.slot);
        let hold = self
            .device_hold(("focuser", focuser_id), slot, lease_id, cancel)
            .await?;
        let operation_id = Uuid::new_v4().to_string();
        let started_at = Timestamp::now();

        // Plan the legs and size the deadline from the move's actual
        // workload. If the focuser can't be resolved or the pre-move
        // position read fails, fall back to a single uncompensated leg on
        // a fixed 120 s ceiling and omit the deadline fields — a
        // prediction is an optimization, not a precondition for moving.
        let (plan, started_event) = match self.plan_focuser_move(focuser_id, position).await {
            Ok(plan) => {
                let started_payload = serde_json::json!({
                    "focuser_id": focuser_id,
                    "position": position,
                    "backlash_compensated": plan.backlash_compensated,
                });
                let event = EventEnvelope::started(
                    "move_focuser",
                    &operation_id,
                    started_at,
                    started_payload,
                )
                .with_deadlines(plan.predicted_ms, plan.max_ms);
                (plan, event)
            }
            Err(e) => {
                debug!(error = %e, "move_focuser deadline prediction unavailable; using fallback ceiling");
                let started_payload = serde_json::json!({
                    "focuser_id": focuser_id,
                    "position": position,
                    "backlash_compensated": false,
                });
                (
                    FocuserMovePlan {
                        legs: vec![FocuserLeg {
                            target: position,
                            deadline: FOCUSER_DEADLINE_FALLBACK,
                        }],
                        backlash_compensated: false,
                        predicted_ms: 0,
                        max_ms: 0,
                    },
                    EventEnvelope::started(
                        "move_focuser",
                        &operation_id,
                        started_at,
                        started_payload,
                    ),
                )
            }
        };
        self.event_bus.emit_operation(started_event);

        // A budget too large for the clock degrades to an already-passed
        // ceiling (the wind-down then keeps only its grace), not a panic.
        let legs_started = Instant::now();
        let ceiling = legs_started
            .checked_add(plan.ceiling())
            .unwrap_or(legs_started);
        let result = self
            .run_focuser_legs(focuser_id, &plan, progress, cancel)
            .await;
        match result {
            Ok(outcome) => {
                self.event_bus.emit_operation(EventEnvelope::complete(
                    "move_focuser",
                    &operation_id,
                    started_at,
                    serde_json::json!({ "focuser_id": focuser_id, "position": outcome.position }),
                ));
                drop(hold);
                Ok(outcome)
            }
            Err(MoveError::Unsettled(e)) => {
                wind_down_focuser(
                    self.equipment
                        .find_focuser(focuser_id)
                        .and_then(crate::equipment::FocuserEntry::device),
                    hold,
                    self.event_bus.clone(),
                    UnsettledMove {
                        focuser_id: focuser_id.to_string(),
                        operation_id,
                        started_at,
                        error: e.clone(),
                        ceiling,
                    },
                );
                Err(e)
            }
            Err(MoveError::Failed(e)) => {
                self.event_bus.emit_operation(EventEnvelope::failed(
                    "move_focuser",
                    &operation_id,
                    started_at,
                    &e,
                ));
                drop(hold);
                Err(e)
            }
        }
    }

    /// Drive the planned legs in order, each on its own deadline, and
    /// report the read-back position of the last. The cancel handle is
    /// checked before every leg: a cancellation that lands while the
    /// previous leg settles (or before the first) commands no further
    /// `Move`, since the settle loop's own check only fires after one.
    /// It ends the move as one that may have left the focuser moving, so
    /// the wind-down reads where it stands.
    async fn run_focuser_legs(
        &self,
        focuser_id: &str,
        plan: &FocuserMovePlan,
        progress: Option<&dyn ProgressEmitter>,
        cancel: &Cancel,
    ) -> std::result::Result<FocuserMoveOutcome, MoveError> {
        let mut position = None;
        for (index, leg) in plan.legs.iter().enumerate() {
            if cancel.is_cancelled() {
                return Err(MoveError::Unsettled(cancel.error()));
            }
            if plan.backlash_compensated {
                debug!(
                    focuser_id,
                    leg = index.saturating_add(1),
                    legs = plan.legs.len(),
                    target = leg.target,
                    deadline = ?leg.deadline,
                    "backlash compensation leg"
                );
            }
            position = Some(
                self.do_move_focuser_blocking_inner(
                    focuser_id,
                    leg.target,
                    leg.deadline,
                    progress,
                    cancel,
                )
                .await?,
            );
        }
        // A plan always carries at least one leg; an empty one is a
        // programming error surfaced as a plain error, not a panic.
        let position = position.ok_or_else(|| "focuser move plan had no legs".to_string())?;
        Ok(FocuserMoveOutcome {
            position,
            backlash_compensated: plan.backlash_compensated,
        })
    }

    /// Inner body of [`Self::do_move_focuser_under`]: resolve and
    /// bounds-check, command one leg, then poll until the device reports
    /// idle *and* reads back the leg's target, or the deadline passes.
    /// Split out so the public method wraps the legs in the
    /// `move_focuser_started` / `move_focuser_complete` /
    /// `move_focuser_failed` triple. `deadline` is the leg's predicted
    /// poll ceiling sized by [`Self::plan_focuser_move`].
    async fn do_move_focuser_blocking_inner(
        &self,
        focuser_id: &str,
        position: i32,
        deadline: Duration,
        progress: Option<&dyn ProgressEmitter>,
        cancel: &Cancel,
    ) -> std::result::Result<i32, MoveError> {
        let foc_entry = self
            .equipment
            .find_focuser(focuser_id)
            .ok_or_else(|| format!("focuser not found: {focuser_id}"))?;
        let (foc, (min_position, max_position)) = foc_entry
            .device_with_travel_bounds()
            .ok_or_else(|| format!("focuser not connected: {focuser_id}"))?;

        if let Some(min) = min_position {
            if position < min {
                return Err(MoveError::Failed(format!(
                    "position out of range: {position} < min_position {min}"
                )));
            }
        }
        if let Some(max) = max_position {
            if position > max {
                return Err(MoveError::Failed(format!(
                    "position out of range: {position} > max_position {max}"
                )));
            }
        }

        debug!(focuser_id, position, "moving focuser");
        foc.move_(position)
            .await
            .map_err(|e| format!("failed to move focuser: {e}"))?;

        let total_budget = deadline;
        let total_budget_secs = total_budget.as_secs_f64();
        let started_at = Instant::now();
        // A budget too large for the clock degrades to an already-expired
        // deadline (immediate timeout), not a panic.
        let deadline = started_at.checked_add(total_budget).unwrap_or(started_at);
        let mut last_progress_at = started_at;
        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    // Stop-class counterpart (rp.md § In-Flight Tool
                    // Calls): halt the move where it is.
                    halt_focuser(foc.as_ref(), focuser_id, "cancellation").await;
                    return Err(MoveError::Unsettled(cancel.error()));
                }
                () = tokio::time::sleep(Duration::from_millis(100)) => {}
            }
            match foc.is_moving().await {
                Ok(false) => {
                    // Settled means idle *and* at the target: a driver
                    // whose status lags the command reports idle for a
                    // moment after `Move`, or a position that catches up
                    // one poll later (rp.md § Focuser Tool Details).
                    let reported = foc
                        .position()
                        .await
                        .map_err(|e| format!("failed to read focuser position: {e}"))?;
                    if reported == position {
                        return Ok(reported);
                    }
                    if Instant::now() >= deadline {
                        debug!(
                            focuser_id,
                            requested = position,
                            reported,
                            "focuser idle short of the target at the deadline; reporting the read-back position"
                        );
                        return Ok(reported);
                    }
                }
                Ok(true) if Instant::now() < deadline => {
                    let now = Instant::now();
                    if let Some(sink) = progress {
                        if now.duration_since(last_progress_at) >= PROGRESS_INTERVAL {
                            let elapsed = now.duration_since(started_at).as_secs_f64();
                            sink.emit(
                                elapsed,
                                Some(total_budget_secs),
                                Some("focuser_moving".to_string()),
                            )
                            .await;
                            last_progress_at = now;
                        }
                    }
                }
                // Still moving at the deadline: halted, as a slew's
                // timeout is aborted (rp.md § Focuser Tool Details).
                Ok(true) => {
                    halt_focuser(foc.as_ref(), focuser_id, "its deadline").await;
                    return Err(MoveError::Unsettled(
                        "timeout waiting for focuser to settle".to_string(),
                    ));
                }
                // Its state is unknown, so it may still be moving.
                Err(e) => {
                    return Err(MoveError::Unsettled(format!(
                        "error polling focuser is_moving: {e}"
                    )))
                }
            }
        }
    }

    /// Resolve the singular mount, returning the entry + connected device
    /// or a string error matching the convention `resolve_device!` uses
    /// for `id`-keyed devices ("no mount configured" / "mount not
    /// connected"). Singular: no `id` parameter.
    pub(crate) fn resolve_mount(
        &self,
    ) -> std::result::Result<
        (
            &crate::equipment::MountEntry,
            Arc<dyn ascom_alpaca::api::Telescope>,
        ),
        String,
    > {
        let entry = self
            .equipment
            .find_mount()
            .ok_or_else(|| "no mount configured".to_string())?;
        let device = entry
            .device()
            .ok_or_else(|| "mount not connected".to_string())?;
        Ok((entry, device))
    }

    /// Size the predictive slew deadline from the axis travel the slew
    /// can need, the configured slew rate, and the settle time (rp.md
    /// § Slew Tool Details). `ra` is in hours (the `slew` boundary unit),
    /// `dec` in degrees. Returns the poll deadline plus the
    /// `(predicted_ms, max_ms)` pair for the `slew_started` envelope.
    ///
    /// The mount's pointing, its `SideOfPier`, its `SiderealTime` and its
    /// `DestinationSideOfPier` for the target are read at once. A slew
    /// that can change pier side is sized for the flip; one whose path
    /// the reads cannot tell is sized for `park`'s worst case.
    ///
    /// `Err` if the mount can't be resolved or a pre-slew pointing read
    /// fails; the caller then falls back to [`SLEW_DEADLINE_FALLBACK`] and
    /// omits the envelope deadline fields.
    async fn compute_slew_deadline(
        &self,
        ra: f64,
        dec: f64,
        settle_after: Duration,
    ) -> std::result::Result<(Duration, u64, u64), String> {
        let (entry, mount) = self.resolve_mount()?;
        let rate = entry.config.slew_rate_arcsec_per_sec.value();
        let (current_ra, current_dec, side_of_pier, sidereal_time, destination) = tokio::join!(
            mount.right_ascension(),
            mount.declination(),
            mount.side_of_pier(),
            mount.sidereal_time(),
            mount.destination_side_of_pier(ra, dec),
        );
        let current_ra =
            current_ra.map_err(|e| format!("failed to read mount right_ascension: {e}"))?;
        let current_dec =
            current_dec.map_err(|e| format!("failed to read mount declination: {e}"))?;
        let target_hour_angle = match sidereal_time {
            Ok(lst) => Some(lst - ra),
            Err(e) => {
                debug!(error = %e, "SiderealTime read failed; slew sized without the hour angle");
                None
            }
        };
        let path = slew_travel::path(
            pier_side_read("SideOfPier", side_of_pier),
            target_hour_angle,
            pier_side_read("DestinationSideOfPier", destination),
        );
        let travel_deg = path.map_or(PARK_WORST_CASE_TRAVERSE_DEG, |path| {
            let pole =
                slew_travel::Pole::above(self.site.as_ref().map(|site| site.latitude_degrees));
            slew_travel::travel_deg((current_ra, current_dec), (ra, dec), path, pole)
        });
        let predicted_secs = travel_deg * 3600.0 / rate + settle_after.as_secs_f64();
        let max_secs = (predicted_secs * 3.0).max(MIN_SLEW_DEADLINE.as_secs_f64());
        debug!(?path, travel_deg, max_secs, "slew deadline sized");
        // An absurdly small (but config-valid) rate makes travel / rate
        // huge — either +inf, or finite-but-larger than a `Duration` can
        // hold. `try_from_secs_f64` rejects non-finite, negative, AND
        // overflowing values, so we fall back to the 300 s ceiling rather
        // than panicking (which `Duration::from_secs_f64` would do for any
        // of those).
        let deadline = Duration::try_from_secs_f64(max_secs).map_err(|e| {
            format!(
                "predicted slew deadline out of range \
                 (slew_rate_arcsec_per_sec {rate}, travel {travel_deg}°): {e}"
            )
        })?;
        #[expect(
            clippy::as_conversions,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "envelope milliseconds; `as` saturates at the u64 rails and `try_from_secs_f64` already rejected out-of-range budgets"
        )]
        let (predicted_ms, max_ms) = (
            (predicted_secs * 1000.0).round() as u64,
            (max_secs * 1000.0).round() as u64,
        );
        Ok((deadline, predicted_ms, max_ms))
    }

    /// Resolve the mount, issue an async slew, poll `slewing()` until
    /// idle (bounded by a predicted deadline; see
    /// [`Self::compute_slew_deadline`]), sleep `settle_after`, then read
    /// the post-slew RA/Dec and return them.
    ///
    /// Best-effort `abort_slew()` on deadline expiry before returning
    /// the timeout error — mount runaways have higher blast radius
    /// than focuser runaways (cables, hard stops, sun in a flat
    /// workflow).
    ///
    /// Mirrors `do_move_focuser_under`'s shape; same pass-through
    /// error mapping. Does NOT touch `Tracking` (per `mount.feature`
    /// + ASCOM contract — Tracking must already be on for
    ///   `slew_to_coordinates_async`).
    ///
    /// When `progress` is `Some`, the inner `poll_slewing_until_idle`
    /// and the `settle_after` sleep emit `notifications/progress`
    /// every [`PROGRESS_INTERVAL`] so a watching client sees the slew
    /// advance. `cancel` aborts the slew and ends the call (rp.md
    /// § In-Flight Tool Calls).
    pub(crate) async fn do_slew_blocking(
        &self,
        ra: f64,
        dec: f64,
        settle_after: Duration,
        progress: Option<&dyn ProgressEmitter>,
        cancel: &Cancel,
    ) -> std::result::Result<(f64, f64), String> {
        self.do_slew(ra, dec, settle_after, PierSide::Any, progress, cancel)
            .await
            .map_err(|e| e.to_string())
    }

    /// [`Self::do_slew_blocking`] for `center_on_target`'s corrective
    /// slews, which must not change the mount's pier side (rp.md
    /// § `center_on_target` Contract, "A centring keeps its pier side"):
    /// one that would is not made, and emits no `slew_*` event.
    pub(crate) async fn do_slew_keeping_pier_side(
        &self,
        ra: f64,
        dec: f64,
        settle_after: Duration,
        progress: Option<&dyn ProgressEmitter>,
        cancel: &Cancel,
    ) -> std::result::Result<(f64, f64), SlewFailure> {
        self.do_slew(ra, dec, settle_after, PierSide::Keep, progress, cancel)
            .await
    }

    /// The slew behind [`Self::do_slew_blocking`] and
    /// [`Self::do_slew_keeping_pier_side`].
    async fn do_slew(
        &self,
        ra: f64,
        dec: f64,
        settle_after: Duration,
        pier_side: PierSide,
        progress: Option<&dyn ProgressEmitter>,
        cancel: &Cancel,
    ) -> std::result::Result<(f64, f64), SlewFailure> {
        // Mount motion (rp.md § Mount Motion Gate): exclusive acquire
        // before the pre-slew pointing read, so the deadline predicted
        // from it never includes gate wait and stays honest. A call
        // cancelled while queued returns without moving anything.
        let _motion_permit = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(SlewFailure::Failed(cancel.error())),
            permit = self.motion_gate.exclusive("slew") => permit,
        };

        let operation_id = Uuid::new_v4().to_string();
        let started_at = Timestamp::now();

        // Size the deadline from the slew's actual workload. If the mount
        // can't be resolved or the pre-slew pointing read fails, fall back
        // to a fixed 300 s ceiling and omit the deadline fields —
        // a prediction is an optimization, not a precondition for slewing.
        let started_payload = serde_json::json!({ "ra": ra, "dec": dec });
        let (deadline, started_event) = match self
            .compute_slew_deadline(ra, dec, settle_after)
            .await
        {
            Ok((deadline, predicted_ms, max_ms)) => (
                deadline,
                EventEnvelope::started("slew", &operation_id, started_at, started_payload)
                    .with_deadlines(predicted_ms, max_ms),
            ),
            Err(e) => {
                debug!(error = %e, "slew deadline prediction unavailable; using fallback ceiling");
                (
                    SLEW_DEADLINE_FALLBACK,
                    EventEnvelope::started("slew", &operation_id, started_at, started_payload),
                )
            }
        };
        // The last thing before the slew: the target nears the meridian
        // through the gate wait and the reads above, and the driver
        // decides the side as the command reaches it.
        if pier_side == PierSide::Keep {
            if let Some((from, to)) = self.side_change_of_slew(ra, dec, cancel).await? {
                debug!(
                    from = from.name(),
                    to = to.name(),
                    "the slew would change the mount's pier side; not slewing"
                );
                return Err(SlewFailure::PierSideChange { from, to });
            }
        }
        self.event_bus.emit_operation(started_event);

        let result = self
            .do_slew_blocking_inner(ra, dec, settle_after, deadline, progress, cancel)
            .await;
        match &result {
            Ok((actual_ra, actual_dec)) => self.event_bus.emit_operation(EventEnvelope::complete(
                "slew",
                &operation_id,
                started_at,
                serde_json::json!({
                    "ra": ra,
                    "dec": dec,
                    "actual_ra": actual_ra,
                    "actual_dec": actual_dec,
                }),
            )),
            Err(e) => self.event_bus.emit_operation(EventEnvelope::failed(
                "slew",
                &operation_id,
                started_at,
                e,
            )),
        }
        result.map_err(SlewFailure::Failed)
    }

    /// The pier sides a slew to `(ra, dec)` would take the mount from and
    /// to, or `None` when it would stay on its side or the mount cannot
    /// say: reads that keep failing do not hold up the slew.
    async fn side_change_of_slew(
        &self,
        ra: f64,
        dec: f64,
        cancel: &Cancel,
    ) -> std::result::Result<Option<(Side, Side)>, SlewFailure> {
        let (_entry, mount) = self.resolve_mount().map_err(SlewFailure::Failed)?;
        let read = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(SlewFailure::Failed(cancel.error())),
            read = crate::meridian_flip::side_change_of_slew(mount.as_ref(), ra, dec) => read,
        };
        Ok(read.unwrap_or_else(|e| {
            debug!(error = %e, "the mount cannot say whether the slew changes its pier side; slewing");
            None
        }))
    }

    /// Inner body of [`do_slew`] — the slew + poll-until-idle +
    /// settle + post-slew read. Split out so the public method can wrap
    /// it in the `slew_started` / `slew_complete` / `slew_failed` event
    /// triple under one `operation_id`. Every call (including
    /// `center_on_target`'s per-iteration slews) emits its own triple,
    /// which Sentinel watches on its own `operation_id` (rp.md
    /// § Sentinel Watchdog Integration). `deadline` is the predicted
    /// poll ceiling sized by the wrapper (see
    /// [`Self::compute_slew_deadline`]).
    async fn do_slew_blocking_inner(
        &self,
        ra: f64,
        dec: f64,
        settle_after: Duration,
        deadline: Duration,
        progress: Option<&dyn ProgressEmitter>,
        cancel: &Cancel,
    ) -> std::result::Result<(f64, f64), String> {
        let (_entry, mount) = self.resolve_mount()?;

        debug!(ra, dec, "slewing mount");
        mount
            .slew_to_coordinates_async(ra, dec)
            .await
            .map_err(|e| format!("failed to slew: {e}"))?;

        match poll_slewing_until_idle(mount.as_ref(), deadline, progress, cancel).await {
            Ok(()) => {}
            Err(PollIdleError::Cancelled) => {
                // Stop-class counterpart (rp.md § In-Flight Tool Calls):
                // the mount must not keep slewing towards a sky the
                // caller no longer wants, or one that just turned unsafe.
                if let Err(e) = mount.abort_slew().await {
                    debug!(error = %e, "abort_slew after cancellation failed");
                }
                return Err(cancel.error());
            }
            Err(PollIdleError::Timeout) => {
                // Best-effort abort; ignore the abort's own result and
                // surface the timeout error as the primary failure.
                let _ = mount.abort_slew().await;
                return Err("timeout waiting for mount to settle".to_string());
            }
            Err(PollIdleError::Read(e)) => {
                return Err(format!("error polling mount slewing: {e}"));
            }
        }

        if !settle_after.is_zero() {
            debug!(?settle_after, "waiting for mount settle");
            // For settles long enough to cross PROGRESS_INTERVAL, emit
            // a single tick so a watching client sees the phase change
            // even when the upstream slew finished quickly.
            if let Some(sink) = progress {
                if settle_after >= PROGRESS_INTERVAL {
                    sink.emit(
                        0.0,
                        Some(settle_after.as_secs_f64()),
                        Some("settling".to_string()),
                    )
                    .await;
                }
            }
            tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(cancel.error()),
                () = tokio::time::sleep(settle_after) => {}
            }
        }

        let actual_ra = mount
            .right_ascension()
            .await
            .map_err(|e| format!("failed to read mount right_ascension: {e}"))?;
        let actual_dec = mount
            .declination()
            .await
            .map_err(|e| format!("failed to read mount declination: {e}"))?;
        Ok((actual_ra, actual_dec))
    }

    /// Size the park deadline (rp.md § Event Envelope). rp can't read
    /// the mount's park coordinates — the generic Alpaca `Telescope`
    /// trait exposes no park-position getter — so the deadline is the
    /// worst-case full-axis traverse ([`PARK_WORST_CASE_TRAVERSE_DEG`])
    /// at the configured slew rate, not a distance-scaled prediction
    /// like slew:
    /// `predicted = 180° / slew_rate + settle`,
    /// `max = max(predicted × 2, MIN_PARK_DEADLINE)`. Returns the poll
    /// deadline plus the `(predicted_ms, max_ms)` pair for the
    /// `park_started` envelope.
    ///
    /// `Err` when no mount is configured, or when an absurdly small (but
    /// config-valid) slew rate makes the worst-case deadline overflow
    /// `Duration` (`try_from_secs_f64`). The caller then falls back to
    /// [`PARK_DEADLINE_FALLBACK`] and omits the envelope deadline fields
    /// (and park fails immediately anyway when no mount is configured).
    fn compute_park_deadline(&self) -> std::result::Result<(Duration, u64, u64), String> {
        let entry = self
            .equipment
            .find_mount()
            .ok_or_else(|| "no mount configured".to_string())?;
        let rate = entry.config.slew_rate_arcsec_per_sec.value();
        let settle = entry.config.settle_after_slew.unwrap_or(Duration::ZERO);
        let worst_case_arcsec = PARK_WORST_CASE_TRAVERSE_DEG * 3600.0;
        let predicted_secs = worst_case_arcsec / rate + settle.as_secs_f64();
        let max_secs =
            (predicted_secs * PARK_DEADLINE_HEADROOM).max(MIN_PARK_DEADLINE.as_secs_f64());
        let deadline = Duration::try_from_secs_f64(max_secs).map_err(|e| {
            format!("predicted park deadline out of range (slew_rate_arcsec_per_sec {rate}): {e}")
        })?;
        #[expect(
            clippy::as_conversions,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "envelope milliseconds; `as` saturates at the u64 rails and `try_from_secs_f64` already rejected out-of-range budgets"
        )]
        let (predicted_ms, max_ms) = (
            (predicted_secs * 1000.0).round() as u64,
            (max_secs * 1000.0).round() as u64,
        );
        Ok((deadline, predicted_ms, max_ms))
    }

    /// Resolve the mount, issue `park()`, then poll `at_park()` every
    /// 100 ms until it returns `true`, bounded by a predicted deadline
    /// (see [`Self::compute_park_deadline`]).
    ///
    /// `AtPark` is the ASCOM-canonical "park is complete" signal — set
    /// in exactly one code path (the slew-to-park completion handler).
    /// Polling `Slewing` would be over-conservative: ASCOM's
    /// `IsSlewing` is sticky on `MoveAxis`-driven rate state and any
    /// non-idle `SlewState`, so unrelated prior activity can keep it
    /// `true` even after `ChangePark(true)` has fired.
    ///
    /// Unlike `do_slew_blocking`, this does NOT auto-abort on timeout
    /// — a partially-completed park is closer to safe than an
    /// aborted one (the mount is actively trying to reach a known
    /// safe position; aborting leaves it in an unknown state
    /// mid-traversal). Callers that want to interrupt a stuck park
    /// can call the `abort_slew` MCP tool explicitly.
    ///
    /// Per ASCOM, a successful `park()` clears `Tracking`. We don't
    /// touch tracking ourselves; the contract is the driver's.
    ///
    /// When `progress` is `Some`, the `at_park` poll loop emits
    /// `notifications/progress` every [`PROGRESS_INTERVAL`] so a
    /// watching client sees the park advance. `cancel` ends the
    /// *wait* only: a cancelled park is never aborted — a mount
    /// half-way to its park position is safer left going there
    /// (rp.md § In-Flight Tool Calls).
    pub(crate) async fn do_park_blocking(
        &self,
        progress: Option<&dyn ProgressEmitter>,
        cancel: &Cancel,
    ) -> std::result::Result<(), String> {
        let operation_id = Uuid::new_v4().to_string();
        let started_at = Timestamp::now();

        // Size the deadline from the worst-case traverse at the configured
        // slew rate. With no mount configured, fall back to a fixed
        // 300 s ceiling and omit the deadline fields.
        let (deadline, started_event) = match self.compute_park_deadline() {
            Ok((deadline, predicted_ms, max_ms)) => (
                deadline,
                EventEnvelope::started("park", &operation_id, started_at, serde_json::json!({}))
                    .with_deadlines(predicted_ms, max_ms),
            ),
            Err(e) => {
                debug!(error = %e, "park deadline prediction unavailable; using fallback ceiling");
                (
                    PARK_DEADLINE_FALLBACK,
                    EventEnvelope::started(
                        "park",
                        &operation_id,
                        started_at,
                        serde_json::json!({}),
                    ),
                )
            }
        };
        self.event_bus.emit_operation(started_event);

        let result = self
            .do_park_blocking_inner(deadline, progress, cancel)
            .await;
        match &result {
            Ok(()) => self.event_bus.emit_operation(EventEnvelope::complete(
                "park",
                &operation_id,
                started_at,
                serde_json::json!({}),
            )),
            Err(e) => self.event_bus.emit_operation(EventEnvelope::failed(
                "park",
                &operation_id,
                started_at,
                e,
            )),
        }
        result
    }

    /// Inner body of [`do_park_blocking`] — the `park()` call + the
    /// `at_park` poll loop. Split out so the public method wraps it in
    /// the `park_started` / `park_complete` / `park_failed` triple. The
    /// timeout path returns `Err` (so `park_failed` fires) and does NOT
    /// auto-abort — Sentinel's watchdog ladder owns that decision (rp.md
    /// § Corrective Actions). `deadline` is the predicted poll ceiling
    /// sized by the wrapper (see [`Self::compute_park_deadline`]).
    async fn do_park_blocking_inner(
        &self,
        deadline: Duration,
        progress: Option<&dyn ProgressEmitter>,
        cancel: &Cancel,
    ) -> std::result::Result<(), String> {
        let (_entry, mount) = self.resolve_mount()?;

        debug!("parking mount");
        mount
            .park()
            .await
            .map_err(|e| format!("failed to park: {e}"))?;

        let total_budget = deadline;
        let total_budget_secs = total_budget.as_secs_f64();
        let started_at = Instant::now();
        // A budget too large for the clock degrades to an already-expired
        // deadline (immediate timeout), not a panic.
        let deadline = started_at.checked_add(total_budget).unwrap_or(started_at);
        let mut last_progress_at = started_at;
        loop {
            match mount.at_park().await {
                Ok(true) => return Ok(()),
                Ok(false) if Instant::now() < deadline => {
                    tokio::select! {
                        biased;
                        () = cancel.cancelled() => return Err(cancel.error()),
                        () = tokio::time::sleep(Duration::from_millis(100)) => {}
                    }
                    let now = Instant::now();
                    if let Some(sink) = progress {
                        if now.duration_since(last_progress_at) >= PROGRESS_INTERVAL {
                            let elapsed = now.duration_since(started_at).as_secs_f64();
                            sink.emit(
                                elapsed,
                                Some(total_budget_secs),
                                Some("parking".to_string()),
                            )
                            .await;
                            last_progress_at = now;
                        }
                    }
                }
                Ok(false) => return Err("timeout waiting for mount to park".to_string()),
                Err(e) => return Err(format!("error polling mount at_park: {e}")),
            }
        }
    }

    /// Resolve the mount and issue a sync to the given equatorial
    /// coordinates (RA hours, Dec degrees). No polling — `sync` is
    /// immediate per ASCOM. Mirrors the shape of `do_slew_blocking`
    /// minus the polling loop. Used by both the primitive
    /// `sync_mount` MCP tool and the `center_on_target` compound
    /// tool's per-iteration sync; one helper, one place to change
    /// the error-mapping convention.
    pub(crate) async fn do_sync_mount(
        &self,
        ra_hours: f64,
        dec_deg: f64,
    ) -> std::result::Result<(), String> {
        let operation_id = Uuid::new_v4().to_string();
        let started_at = Timestamp::now();
        let result = self.do_sync_mount_inner(ra_hours, dec_deg).await;
        match &result {
            Ok(()) => self.event_bus.emit_operation(EventEnvelope::complete(
                "sync_mount",
                &operation_id,
                started_at,
                serde_json::json!({ "ra": ra_hours, "dec": dec_deg }),
            )),
            Err(e) => self.event_bus.emit_operation(EventEnvelope::failed(
                "sync_mount",
                &operation_id,
                started_at,
                e,
            )),
        }
        result
    }

    /// Inner body of [`do_sync_mount`]. Sync is instant per ASCOM, so the
    /// public method emits only `sync_mount_complete` /
    /// `sync_mount_failed` (no `_started` / timer).
    async fn do_sync_mount_inner(
        &self,
        ra_hours: f64,
        dec_deg: f64,
    ) -> std::result::Result<(), String> {
        let (_entry, mount) = self.resolve_mount()?;
        debug!(ra = ra_hours, dec = dec_deg, "syncing mount");
        mount
            .sync_to_coordinates(ra_hours, dec_deg)
            .await
            .map_err(|e| format!("failed to sync mount: {e}"))
    }

    /// Shared body of the standalone `plate_solve` MCP tool *and* the
    /// `center_on_target` compound tool's per-iteration solve. Both
    /// callers want the same configured-check, document resolution,
    /// hint sourcing, request build, error mapping, and `wcs`
    /// persistence — extracting them here keeps any future change to
    /// defaults / validation / persistence in exactly one place.
    ///
    /// Caller responsibilities:
    /// - Standalone `plate_solve` validates "neither `document_id`
    ///   nor `image_path` supplied" itself (so the error message
    ///   shape matches what its BDD pins).
    /// - `center_on_target` always supplies only `document_id`, so its
    ///   fresh frame's recorded pointing is the hint.
    ///
    /// The error's text is the `plate_solve` tool's error; its
    /// variant tells a wrapper `solve_failed` — a frame with no
    /// solution, which `center_on_target` records and moves past —
    /// from every failure that ends a centering loop.
    pub(crate) async fn do_plate_solve(
        &self,
        input: DoPlateSolveInput<'_>,
    ) -> Result<DoPlateSolveOutput, SolveFailure> {
        let operation_id = Uuid::new_v4().to_string();
        let started_at = Timestamp::now();
        self.event_bus.emit_operation(EventEnvelope::started(
            "plate_solve",
            &operation_id,
            started_at,
            serde_json::json!({
                "document_id": input.document_id,
                "image_path": input.image_path,
                "blind": input.blind,
            }),
        ));
        let result = self.do_plate_solve_inner(input).await;
        match &result {
            Ok(out) => self.event_bus.emit_operation(EventEnvelope::complete(
                "plate_solve",
                &operation_id,
                started_at,
                serde_json::json!({
                    "ra_center": out.ra_center,
                    "dec_center": out.dec_center,
                    "pixel_scale_arcsec": out.pixel_scale_arcsec,
                    "rotation_deg": out.rotation_deg,
                    "solver": out.solver,
                }),
            )),
            Err(e) => self.event_bus.emit_operation(EventEnvelope::failed(
                "plate_solve",
                &operation_id,
                started_at,
                &e.to_string(),
            )),
        }
        result
    }

    /// Inner body of [`do_plate_solve`]. Split out so the public method
    /// wraps it in the `plate_solve_started` / `plate_solve_complete` /
    /// `plate_solve_failed` triple under one `operation_id`, and so the
    /// solve of a frame captured with `solve` can report on
    /// `frame_solved` instead (rp.md § Capture Tool Details, Solving the
    /// frame).
    pub(crate) async fn do_plate_solve_inner(
        &self,
        input: DoPlateSolveInput<'_>,
    ) -> Result<DoPlateSolveOutput, SolveFailure> {
        // A blind solve has no position, and a search radius bounds a
        // search around one (rp.md § `plate_solve` Contract).
        if input.blind {
            if input.pointing_hint.is_some() {
                return Err(SolveFailure::Failed(
                    "plate_solve: blind excludes pointing_hint".to_string(),
                ));
            }
            if input.search_radius_deg.is_some() {
                return Err(SolveFailure::Failed(
                    "plate_solve: blind excludes search_radius_deg".to_string(),
                ));
            }
        }

        let client = self.plate_solver.clone().ok_or_else(|| {
            SolveFailure::Failed("plate_solve: plate solver not configured".to_string())
        })?;

        // Resolve fits_path and the frame's record: document_id wins when
        // both are supplied, and its file is the one the lookup found, not
        // the path the sidecar recorded; an image_path's record is the
        // sidecar beside the file, when the pair confirms.
        let (fits_path, record) = if let Some(doc_id) = input.document_id {
            match self.image_cache.resolve_document(doc_id).await {
                Some(resolved) => (
                    resolved.fits_path.to_string_lossy().into_owned(),
                    Some(resolved),
                ),
                None => {
                    return Err(SolveFailure::Failed(format!(
                        "plate_solve: document not found: {doc_id}"
                    )))
                }
            }
        } else {
            let path = input.image_path.ok_or_else(|| {
                SolveFailure::Failed(
                    "plate_solve: missing required argument: provide either document_id or \
                     image_path"
                        .to_string(),
                )
            })?;
            let record = self.image_cache.resolve_document_by_path(path).await;
            (path.to_string(), record)
        };

        let hints = resolve_solve_hints(
            &input,
            record.as_ref().map(|resolved| &resolved.document),
            self.plate_solver_default_search_radius_deg,
        );
        debug!(fits_path = %fits_path, ?hints, "plate_solve hints resolved");

        let request = rp_plate_solver::SolveRequest {
            fits_path: fits_path.clone(),
            ra_hint: hints.ra_hint,
            dec_hint: hints.dec_hint,
            fov_hint_deg: hints.fov_hint_deg,
            search_radius_deg: hints.search_radius_deg,
            blind: hints.blind,
            timeout: input.timeout,
        };

        let outcome = match client.solve(request).await {
            Ok(o) => o,
            Err(rp_plate_solver::SolveError::ServiceUnreachable(reason)) => {
                return Err(SolveFailure::Failed(format!(
                    "plate_solve: service unreachable: {reason}"
                )));
            }
            Err(rp_plate_solver::SolveError::Wrapper {
                code,
                message,
                details,
            }) => {
                let text = if details.is_null() {
                    format!("plate_solve: {code}: {message}")
                } else {
                    format!("plate_solve: {code}: {message} (details: {details})")
                };
                // `solve_failed`: the solver looked at the frame and found
                // no solution of it (plate-solver.md § HTTP API).
                return Err(if code == "solve_failed" {
                    SolveFailure::NoSolution(text)
                } else {
                    SolveFailure::Failed(text)
                });
            }
            Err(rp_plate_solver::SolveError::Internal(reason)) => {
                return Err(SolveFailure::Failed(format!(
                    "plate_solve: internal: {reason}"
                )));
            }
        };

        // A match to the wrong stars can move the mount, through a
        // centring or a drift correction, so it is refused before any
        // astrometry is recorded. A call that passes its own field of
        // view has put it in place of the record's optics, and is not
        // held to them.
        if let (None, Some(resolved)) = (input.fov_hint_deg, &record) {
            check_solve_scale(&resolved.document, outcome.pixel_scale_arcsec)?;
        }

        self.persist_wcs_section(record.as_ref(), &fits_path, &outcome)
            .await;

        Ok(DoPlateSolveOutput {
            ra_center: outcome.ra_center,
            dec_center: outcome.dec_center,
            pixel_scale_arcsec: outcome.pixel_scale_arcsec,
            rotation_deg: outcome.rotation_deg,
            solver: outcome.solver,
            wcs_matrix: outcome.wcs_matrix,
        })
    }
}

/// Input bundle for [`McpHandler::do_plate_solve`]. Borrows the two
/// path-shaped inputs by `&str` (call sites already own the strings)
/// and takes the rest by value (all small `Copy` / `Option` types).
pub(crate) struct DoPlateSolveInput<'a> {
    pub document_id: Option<&'a str>,
    pub image_path: Option<&'a str>,
    /// Decimal degrees `(ra, dec)`. Overrides the frame's recorded
    /// `pointing`; refused with `blind`.
    pub pointing_hint: Option<(f64, f64)>,
    /// Solve without a position, ignoring the frame's recorded
    /// `pointing`; refused with `pointing_hint` or `search_radius_deg`.
    pub blind: bool,
    pub fov_hint_deg: Option<f64>,
    pub search_radius_deg: Option<f64>,
    pub timeout: Option<Duration>,
}

/// Output of [`McpHandler::do_plate_solve`]: the wrapper's success
/// fields verbatim. Callers wrap this in a `tool_success!` payload
/// or in a [`crate::imaging::tools::center_on_target::SolveOutcome`]
/// as needed.
pub(crate) struct DoPlateSolveOutput {
    pub ra_center: f64,
    pub dec_center: f64,
    pub pixel_scale_arcsec: f64,
    pub rotation_deg: f64,
    pub solver: String,
    /// Full CRPIX + CD-matrix mapping from the wrapper; `None` when
    /// its `.wcs` sidecar lacked a complete six-key set.
    pub wcs_matrix: Option<rp_plate_solver::WcsMatrix>,
}

// ---------------------------------------------------------------------------
// Free helpers
// ---------------------------------------------------------------------------

/// How far a solution's pixel scale may be from the one the frame's
/// optics give, as a share of that scale: above what a right solution
/// strays, below what a match to the wrong stars is off by (rp.md
/// § `plate_solve` Contract, Scale check).
const MAX_SCALE_DEVIATION: f64 = 0.02;

/// Refuse a solution whose pixel scale `document`'s optics cannot give.
///
/// The solver reports the scale along the first axis, and the recorded
/// scale is of an unbinned pixel, so the frame's is that times its
/// horizontal binning. A frame that records no scale or no binning is
/// held to none. The refusal names the train's focal length and the one
/// the solution would mean, since a focal length configured more than
/// the limit from the real one refuses every solve.
pub(crate) fn check_solve_scale(
    document: &ExposureDocument,
    measured: f64,
) -> Result<(), SolveFailure> {
    let Some(optics) = document.optics.as_ref() else {
        return Ok(());
    };
    let (Some(unbinned), Some(binning)) = (optics.pixel_scale_x_arcsec_per_pixel, document.binning)
    else {
        return Ok(());
    };
    let expected = unbinned * f64::from(binning.x);
    let off = (measured - expected).abs();
    if expected > 0.0 && off > MAX_SCALE_DEVIATION * expected {
        let source = optics.focal_length_mm.map_or_else(
            || "the frame's optics give".to_string(),
            |focal_length| format!("the train's focal_length_mm ({focal_length}) gives"),
        );
        let means = optics
            .focal_length_mm
            .map_or_else(String::new, |focal_length| {
                format!(
                    ", and this one would mean focal_length_mm {:.1}",
                    focal_length * expected / measured
                )
            });
        return Err(SolveFailure::NoSolution(format!(
            "plate_solve: solve_failed: solved pixel scale {measured:.4} arcsec/pixel is \
             {percent:.1} % off the {expected:.4} {source}; a true solution stays within \
             {limit} %{means}",
            percent = off / expected * 100.0,
            limit = MAX_SCALE_DEVIATION * 100.0,
        )));
    }
    Ok(())
}

/// What [`McpHandler::do_plate_solve`] sends the wrapper beside the FITS
/// path.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct SolveHints {
    pub ra_hint: Option<f64>,
    pub dec_hint: Option<f64>,
    pub fov_hint_deg: Option<f64>,
    pub search_radius_deg: Option<f64>,
    pub blind: bool,
}

/// Resolve a solve's hints from the call, else from the frame's record —
/// never from the live mount or the FITS header (rp.md § `plate_solve`
/// Contract). A solve with no position is blind and takes no search
/// radius, not even the call's own. The caller has already refused
/// `blind` alongside `pointing_hint` or `search_radius_deg`.
pub(crate) fn resolve_solve_hints(
    input: &DoPlateSolveInput<'_>,
    record: Option<&ExposureDocument>,
    default_search_radius_deg: Option<f64>,
) -> SolveHints {
    let fov_hint_deg = input
        .fov_hint_deg
        .or_else(|| record?.optics.as_ref()?.fov_height_deg);
    let position = if input.blind {
        None
    } else {
        input
            .pointing_hint
            .or_else(|| record?.pointing.and_then(recorded_position))
    };
    if let Some((ra_deg, dec_deg)) = position {
        return SolveHints {
            ra_hint: Some(ra_deg),
            dec_hint: Some(dec_deg),
            fov_hint_deg,
            search_radius_deg: input.search_radius_deg.or(default_search_radius_deg),
            blind: false,
        };
    }
    if let Some(radius) = input.search_radius_deg {
        debug!(
            search_radius_deg = radius,
            "plate_solve: the frame has no position, so the solve is blind and drops the search radius"
        );
    }
    SolveHints {
        ra_hint: None,
        dec_hint: None,
        fov_hint_deg,
        search_radius_deg: None,
        blind: true,
    }
}

/// A recorded mount pointing as the wrapper's decimal-degree hint pair:
/// Alpaca's RA hours × 15, folded into `[0, 360)`, and the declination as
/// recorded. `None` for a value no sky position has.
fn recorded_position(pointing: MountPointing) -> Option<(f64, f64)> {
    if !pointing.ra_hours.is_finite() || !(-90.0..=90.0).contains(&pointing.dec_degrees) {
        debug!(
            ?pointing,
            "plate_solve: recorded pointing is not a sky position"
        );
        return None;
    }
    let ra_deg = (pointing.ra_hours * 15.0).rem_euclid(360.0);
    // `rem_euclid` of a hair below zero rounds up to 360.0 itself.
    let ra_deg = if ra_deg >= 360.0 { 0.0 } else { ra_deg };
    Some((ra_deg, pointing.dec_degrees))
}

pub(crate) fn stats_outcome<T: imaging::Pixel>(
    view: &ndarray::ArrayView2<T>,
) -> crate::error::Result<imaging::ImageStats> {
    // `compute_stats` is typed on `&mut [i32]` and uses
    // `select_nth_unstable` in place. Materialize a flat i32 buffer
    // once here and hand it to the kernel mutably so the cached-pixel
    // path doesn't pay the second n × 4 bytes that an immutable slice
    // signature would force (caller copy + kernel-internal clone).
    // Negative pixels are clamped to 0 inside `compute_stats`, so the
    // `to_u32() as i32` round-trip is safe for realistic camera
    // ranges (u16 cameras + i32 scientific HDR ≤ i32::MAX).
    let mut pixels: Vec<i32> = view.iter().map(|p| p.to_u32().cast_signed()).collect();
    imaging::compute_stats(&mut pixels)
        .ok_or_else(|| crate::error::RpError::Imaging("image has no pixels".into()))
}

pub(crate) fn clip_outcome<T: imaging::Pixel>(
    view: &ndarray::ArrayView2<T>,
    params: &ResolvedClipParams,
) -> crate::error::Result<BackgroundOutcome> {
    let (rows, cols) = view.dim();
    let total_pixels = u64::try_from(rows)
        .unwrap_or(u64::MAX)
        .saturating_mul(u64::try_from(cols).unwrap_or(u64::MAX));
    let stats =
        imaging::sigma_clipped_stats(view, params.k, params.max_iters).ok_or_else(|| {
            crate::error::RpError::Imaging("background estimation failed".to_string())
        })?;
    Ok(BackgroundOutcome {
        stats,
        total_pixels,
    })
}

pub(crate) fn detect_outcome<T: imaging::Pixel>(
    view: &ndarray::ArrayView2<T>,
    params: &ResolvedDetectParams,
    max_adu: Option<u32>,
) -> crate::error::Result<DetectStarsOutcome> {
    let background = imaging::estimate_background(view).ok_or_else(|| {
        crate::error::RpError::Imaging("background estimation failed".to_string())
    })?;

    let detection = DetectionParams {
        threshold_sigma: params.threshold_sigma,
        smoothing_sigma: 1.0,
        min_area: params.min_area,
        max_area: params.max_area,
        saturation_level: imaging::saturation_level(view, max_adu),
    };
    let stars = imaging::detect_stars(view, &background, &detection);
    Ok(DetectStarsOutcome { stars, background })
}

pub(crate) fn star_to_json(s: &Star) -> serde_json::Value {
    serde_json::json!({
        "x": s.centroid_x,
        "y": s.centroid_y,
        "flux": s.total_flux,
        "peak": s.peak,
        "saturated_pixel_count": s.saturated_pixel_count,
    })
}

/// Outcome variants for [`poll_slewing_until_idle`].
#[derive(Debug)]
pub(crate) enum PollIdleError {
    /// Deadline expired with `slewing()` still returning `true`.
    Timeout,
    /// `slewing()` itself returned an Alpaca error.
    Read(ascom_alpaca::ASCOMError),
    /// The call's [`Cancel`] fired; the caller decides whether the
    /// motion is aborted (a slew is, a park is not).
    Cancelled,
}

/// Consecutive `slewing()` read errors [`poll_slewing_until_idle`]
/// tolerates before giving up. A transient read failure — the stall,
/// bounded by the request's read timeout, that a loaded `OmniSim` or a
/// flaky link produces — is treated like "not idle yet" and retried on
/// the next tick; only a *persistent* failure aborts the slew, and the
/// slew's deadline caps the total wait (rp.md § `center_on_target`
/// Contract). Mirrors the connect path's tolerance for a transient
/// device stall.
const SLEWING_READ_ERROR_TOLERANCE: u32 = 5;

/// Poll `mount.slewing()` every 100 ms until it returns `false`,
/// bounded by `deadline`. `do_slew_blocking` sizes the deadline from the
/// slew's axis travel (see `compute_slew_deadline`); a flaky pre-slew read
/// falls back to `SLEW_DEADLINE_FALLBACK`. (The sibling
/// `do_park_blocking` polls `at_park()` directly rather than
/// `slewing()` because `IsSlewing` is sticky on `MoveAxis` rate
/// state and `AtPark` is the ASCOM-canonical "park is complete"
/// signal — see the comment on `do_park_blocking`.) On
/// [`PollIdleError::Timeout`] the caller decides whether to
/// best-effort `abort_slew()` (slew does) or just surface the
/// timeout.
///
/// A transient `slewing()` read error is tolerated (kept polling) up to
/// [`SLEWING_READ_ERROR_TOLERANCE`] consecutive failures so a brief
/// device hiccup mid-slew doesn't abort the whole `center_on_target`
/// loop; a successful read resets the counter.
///
/// When `progress` is `Some`, the loop emits
/// `notifications/progress` every [`PROGRESS_INTERVAL`] so a watching
/// client sees the slew advance. `cancel` ends the wait with
/// [`PollIdleError::Cancelled`] and leaves the abort to the caller.
pub(crate) async fn poll_slewing_until_idle(
    mount: &(dyn ascom_alpaca::api::Telescope + Send + Sync),
    deadline: Duration,
    progress: Option<&dyn ProgressEmitter>,
    cancel: &Cancel,
) -> std::result::Result<(), PollIdleError> {
    let total_budget = deadline;
    let total_budget_secs = total_budget.as_secs_f64();
    let started_at = Instant::now();
    // A budget too large for the clock degrades to an already-expired
    // deadline (immediate timeout), not a panic.
    let deadline = started_at.checked_add(total_budget).unwrap_or(started_at);
    let mut last_progress_at = started_at;
    let mut consecutive_read_errors: u32 = 0;
    loop {
        tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(PollIdleError::Cancelled),
            () = tokio::time::sleep(Duration::from_millis(100)) => {}
        }
        match mount.slewing().await {
            Ok(false) => return Ok(()),
            Ok(true) if Instant::now() < deadline => {
                consecutive_read_errors = 0;
                let now = Instant::now();
                if let Some(sink) = progress {
                    if now.duration_since(last_progress_at) >= PROGRESS_INTERVAL {
                        let elapsed = now.duration_since(started_at).as_secs_f64();
                        sink.emit(
                            elapsed,
                            Some(total_budget_secs),
                            Some("slewing".to_string()),
                        )
                        .await;
                        last_progress_at = now;
                    }
                }
            }
            Ok(true) => return Err(PollIdleError::Timeout),
            Err(e) => {
                consecutive_read_errors = consecutive_read_errors.saturating_add(1);
                if consecutive_read_errors >= SLEWING_READ_ERROR_TOLERANCE
                    || Instant::now() >= deadline
                {
                    return Err(PollIdleError::Read(e));
                }
                debug!(
                    consecutive_read_errors,
                    max = SLEWING_READ_ERROR_TOLERANCE,
                    error = %e,
                    "transient mount slewing() read error, continuing to poll"
                );
            }
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn at(rfc3339: &str) -> Timestamp {
        rfc3339.parse().unwrap()
    }

    #[test]
    fn a_dark_and_a_bias_start_with_light_false_and_every_other_capture_with_light_true() {
        for (frame_type, light) in [
            (Some(FrameType::Dark), false),
            (Some(FrameType::Bias), false),
            (Some(FrameType::Light), true),
            (Some(FrameType::Flat), true),
            (None, true),
        ] {
            assert_eq!(exposure_light(frame_type), light, "{frame_type:?}");
        }
    }

    const REQUESTED: &str = "2026-03-02T01:15:00.000Z";
    const START_RETURNED: &str = "2026-03-02T01:15:00.050Z";
    const READY: &str = "2026-03-02T01:20:01.000Z";
    /// A 300 s exposure: begun by 01:15:01 to be ready at 01:20:01.
    const EXPOSURE: Duration = Duration::from_secs(300);

    fn window(requested: &str, start_returned: &str, ready: &str) -> ExposureWindow {
        ExposureWindow {
            requested: at(requested),
            start_returned: at(start_returned),
            ready: at(ready),
        }
    }

    fn start_with(driver: Option<&str>) -> Timestamp {
        exposure_start(
            driver.map(at),
            window(REQUESTED, START_RETURNED, READY),
            EXPOSURE,
        )
    }

    #[test]
    fn a_driver_start_inside_the_window_is_believed() {
        assert_eq!(
            start_with(Some("2026-03-02T01:15:00.031Z")),
            at("2026-03-02T01:15:00.031Z")
        );
    }

    #[test]
    fn the_window_allows_two_seconds_of_clock_slack_each_side() {
        // A driver reporting whole seconds lands before rp's request.
        assert_eq!(
            start_with(Some("2026-03-02T01:14:58.000Z")),
            at("2026-03-02T01:14:58.000Z")
        );
        // The latest possible start (ImageReady less the exposure,
        // 01:15:01) plus the slack.
        assert_eq!(
            start_with(Some("2026-03-02T01:15:03.000Z")),
            at("2026-03-02T01:15:03.000Z")
        );
    }

    #[test]
    fn a_driver_start_outside_the_window_falls_back_to_rps_clock() {
        // Stale: the previous frame's start.
        assert_eq!(
            start_with(Some("2026-03-02T01:09:00.000Z")),
            at(START_RETURNED)
        );
        // Later than the exposure can have begun, past the slack.
        assert_eq!(
            start_with(Some("2026-03-02T01:15:03.001Z")),
            at(START_RETURNED)
        );
    }

    #[test]
    fn a_driver_that_flushes_after_start_exposure_returns_is_believed() {
        // The driver flushed the sensor for four seconds after
        // StartExposure returned, then exposed the full 300 s: its own
        // start is the true one, well after rp's.
        let started = exposure_start(
            Some(at("2026-03-02T01:15:04.000Z")),
            window(REQUESTED, START_RETURNED, "2026-03-02T01:20:05.000Z"),
            EXPOSURE,
        );
        assert_eq!(started, at("2026-03-02T01:15:04.000Z"));
    }

    #[test]
    fn a_driver_start_stamped_at_the_end_or_at_readout_falls_back() {
        for stamped in ["2026-03-02T01:20:00.000Z", "2026-03-02T01:20:00.900Z"] {
            assert_eq!(start_with(Some(stamped)), at(START_RETURNED), "{stamped}");
        }
    }

    #[test]
    fn a_blocking_start_exposure_never_records_the_end_of_the_exposure() {
        // StartExposure blocked for the whole 120 s exposure and the
        // driver has no start time: rp's best bound is ImageReady less
        // the exposure, not the moment StartExposure returned.
        let started = exposure_start(
            None,
            window(
                "2026-03-02T01:15:00.000Z",
                "2026-03-02T01:17:00.000Z",
                "2026-03-02T01:17:01.000Z",
            ),
            Duration::from_secs(120),
        );
        assert_eq!(started, at("2026-03-02T01:15:01.000Z"));
    }

    #[test]
    fn an_early_ready_keeps_the_window_open_at_the_request() {
        // ImageReady came back sooner than the exposure is long (a
        // driver with a coarse clock): the window still opens at the
        // request rather than closing before it.
        let early = window(
            "2026-03-02T01:15:00.000Z",
            "2026-03-02T01:15:00.010Z",
            "2026-03-02T01:15:00.100Z",
        );
        let started = exposure_start(
            Some(at("2026-03-02T01:15:00.080Z")),
            early,
            Duration::from_secs(1),
        );
        assert_eq!(started, at("2026-03-02T01:15:00.080Z"));
    }

    #[test]
    fn a_driver_start_after_image_ready_is_never_believed() {
        // Within the slack of the latest possible start, but after the
        // frame was already ready: no exposure begins after it ends.
        let early = window(
            "2026-03-02T01:15:00.000Z",
            "2026-03-02T01:15:00.010Z",
            "2026-03-02T01:15:00.100Z",
        );
        let started = exposure_start(
            Some(at("2026-03-02T01:15:01.000Z")),
            early,
            Duration::from_secs(1),
        );
        assert_eq!(started, at("2026-03-02T01:15:00.000Z"));
    }

    #[test]
    fn no_driver_start_falls_back_to_rps_clock() {
        assert_eq!(start_with(None), at(START_RETURNED));
    }

    #[tokio::test(start_paused = true)]
    async fn a_start_read_still_out_after_the_grace_is_dropped() {
        let read = tokio::spawn(async {
            tokio::time::sleep(Duration::from_secs(10)).await;
            Some(MountPointing {
                ra_hours: 1.0,
                dec_degrees: 2.0,
            })
        });
        assert_eq!(
            finished_spawned_read(Some(SpawnedRead(read)), "mount").await,
            None
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_camera_read_past_its_bound_costs_only_its_field() {
        let slow = async {
            tokio::time::sleep(Duration::from_secs(10)).await;
            Ok::<_, ascom_alpaca::ASCOMError>(1)
        };
        let quick = async { Ok::<_, ascom_alpaca::ASCOMError>(2) };
        let deadline = auxiliary_read_deadline();
        let (slow, quick) =
            tokio::join!(bounded_read(deadline, slow), bounded_read(deadline, quick));
        assert!(slow.unwrap_err().contains("no answer within 3s"));
        assert_eq!(quick.unwrap(), 2);
    }

    #[tokio::test]
    async fn a_failed_camera_read_carries_the_driver_error() {
        let err = bounded_read(auxiliary_read_deadline(), async {
            Err::<i32, _>(ascom_alpaca::ASCOMError::NOT_IMPLEMENTED)
        })
        .await
        .unwrap_err();
        assert!(err.to_lowercase().contains("not implemented"), "{err}");
    }

    #[tokio::test(start_paused = true)]
    async fn dropping_a_spawned_read_aborts_it() {
        let finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Arc::clone(&finished);
        let read = SpawnedRead(tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(10)).await;
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        }));
        drop(read);
        tokio::time::sleep(Duration::from_secs(20)).await;
        assert!(!finished.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[tokio::test]
    async fn a_finished_start_read_is_kept() {
        let pointing = MountPointing {
            ra_hours: 1.0,
            dec_degrees: 2.0,
        };
        let read = tokio::spawn(async move { pointing });
        assert_eq!(
            finished_spawned_read(Some(SpawnedRead(read)), "mount").await,
            Some(pointing)
        );
    }
}
