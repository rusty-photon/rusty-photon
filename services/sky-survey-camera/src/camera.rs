use ascom_alpaca::api::camera::{CameraState, ImageArray, SensorType};
use ascom_alpaca::api::{Camera, Device};
use ascom_alpaca::{ASCOMError, ASCOMErrorCode, ASCOMResult, SetupRequest, SetupResponse};
use ndarray::{Array2, Array3};
use parking_lot::Mutex;
use rusty_photon_setup::SetupPages;
use std::num::{NonZeroU32, NonZeroU8};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tracing::{debug, warn};

use crate::config::{Config, OpticsConfig};
use crate::fits::{parse_primary_hdu, FitsImage};
use crate::pointing::{PointingSource, PointingState, SharedPointing};
use crate::setup::{SkySurveyCameraDriver, DEVICE_TYPE};
use crate::survey::{try_cache_load, try_cache_store, SurveyClient, SurveyError, SurveyRequest};

/// 0x500 — ASCOM "unspecified" / driver-specific catch-all. The
/// Behavioral Contracts in `docs/services/sky-survey-camera.md` use
/// "`UNSPECIFIED_ERROR`" for everything that isn't covered by a more
/// precise standard code.
const UNSPECIFIED_ERROR: ASCOMErrorCode = ASCOMErrorCode::new_for_driver(0);

const MAX_BIN: u8 = 4;
const EXPOSURE_MIN: Duration = Duration::from_micros(1);
const EXPOSURE_MAX: Duration = Duration::from_hours(1);

/// Builds the cutout `SurveyRequest` for a snapshot of camera state.
///
/// The cutout is always sized to the binned full sensor, and the
/// sub-frame is cropped out locally once the FITS comes back, so one
/// cached cutout serves every sub-frame at that pointing and bin
/// ([§ `StartExposure` Pipeline](../../../docs/services/sky-survey-camera.md#startexposure-pipeline)).
/// Its angular size is `field`'s, the field the exposure snapshotted at
/// its start: the optics' own, unless a client asked for another.
///
/// One `bin` divides both axes, because binning is symmetric (E8).
#[must_use]
pub fn build_full_sensor_request(
    config: &Config,
    pointing: PointingState,
    bin: u8,
    field: Field,
) -> SurveyRequest {
    let (across_deg, down_deg) = field.size_deg(&config.optics);
    // `new(..).unwrap_or(MIN)` is `.max(1)` shaped as a `NonZero`, so
    // the divisions below cannot hit zero.
    let divisor = NonZeroU32::from(NonZeroU8::new(bin).unwrap_or(NonZeroU8::MIN));
    SurveyRequest {
        backend: config.survey.backend,
        survey: config.survey.name.clone(),
        ra_deg: pointing.ra_deg,
        dec_deg: pointing.dec_deg,
        rotation_deg: pointing.rotation_deg,
        pixels_x: config.optics.sensor_width_px / divisor,
        pixels_y: config.optics.sensor_height_px / divisor,
        size_x_deg: across_deg,
        size_y_deg: down_deg,
    }
}

/// The plate scale on each axis, in arcseconds per unbinned pixel
/// (`206.265 × pixel size / focal length`, docs/services/sky-survey-camera.md
/// § Derived Quantities).
#[must_use]
pub fn plate_scales(optics: &OpticsConfig) -> (f64, f64) {
    (
        206.265 * optics.pixel_size_x_um / optics.focal_length_mm,
        206.265 * optics.pixel_size_y_um / optics.focal_length_mm,
    )
}

/// The widest a field may be on either axis, in degrees: past any use one
/// gnomonic cutout has.
pub const MAX_FIELD_DEG: f64 = 180.0;

/// The field the next light exposures take, at the sensor's pixel count
/// (docs/services/sky-survey-camera.md § Derived Quantities, *The field*).
///
/// It belongs to the session, as the bin and the sub-frame do: a connect
/// starts at [`Field::Optics`] and a disconnect returns to it (P10).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Field {
    /// The optics' own field.
    Optics,
    /// This many degrees along the sensor's width, the height keeping the
    /// optics' proportions.
    Width(f64),
}

impl Field {
    /// This field as `optics` take it: the optics' own always, a width
    /// asked for when it and the height it gives are fields one cutout can
    /// have.
    ///
    /// # Errors
    ///
    /// Why the field is refused (P9): a width, or the height it gives, that
    /// is not finite or not in (0, [`MAX_FIELD_DEG`]].
    pub fn checked(self, optics: &OpticsConfig) -> Result<Self, String> {
        let Self::Width(width) = self else {
            return Ok(self);
        };
        let (across, down) = self.size_deg(optics);
        let fits = |deg: f64| deg.is_finite() && deg > 0.0 && deg <= MAX_FIELD_DEG;
        if !fits(across) {
            return Err(format!(
                "fov_x_deg {width} is not a field in (0, {MAX_FIELD_DEG}] degrees"
            ));
        }
        if !fits(down) {
            return Err(format!(
                "fov_x_deg {width} gives a field {down:.2} degrees high, outside (0, {MAX_FIELD_DEG}]"
            ));
        }
        Ok(self)
    }

    /// The field's width and height in degrees: the optics' own, `plate
    /// scale × sensor pixels / 3600` on each axis, or the width asked for
    /// with the height in the optics' proportions.
    #[must_use]
    pub fn size_deg(self, optics: &OpticsConfig) -> (f64, f64) {
        let (across, down) = plate_scales(optics);
        let own_x = across * f64::from(optics.sensor_width_px) / 3600.0;
        let own_y = down * f64::from(optics.sensor_height_px) / 3600.0;
        match self {
            Self::Optics => (own_x, own_y),
            Self::Width(width) => (width, width * own_y / own_x),
        }
    }

    /// The plate scale on each axis the field gives at the sensor's pixel
    /// count, in arcseconds a pixel: the optics' own ([`plate_scales`]), or
    /// the field over the pixels.
    #[must_use]
    pub fn plate_scales(self, optics: &OpticsConfig) -> (f64, f64) {
        match self {
            Self::Optics => plate_scales(optics),
            Self::Width(_) => {
                let (across, down) = self.size_deg(optics);
                (
                    across * 3600.0 / f64::from(optics.sensor_width_px),
                    down * 3600.0 / f64::from(optics.sensor_height_px),
                )
            }
        }
    }
}

/// Outcome of the spawned exposure task — stashed on the device state
/// so subsequent ASCOM calls can map it to `ImageArray` vs ASCOM error.
#[derive(Debug)]
pub struct ExposureOutcome {
    /// `usize` because they describe `data`: the only things done with
    /// them are shaping that buffer and sizing it. The ASCOM `NumX`/
    /// `NumY` they came from stay fixed-width on the request side.
    pub width: usize,
    pub height: usize,
    /// How many images of that size `data` holds, one after the other:
    /// one, or a colour survey's red, green and blue.
    pub planes: usize,
    pub data: Vec<i32>,
}

/// A `Mutex<()>` that also counts how many callers are queued on it.
///
/// The count exists for the regression tests that guard the serialisation
/// below. Those tests hold the lock to stand in for one writer and assert
/// another cannot proceed — a claim that needs the other writer to have
/// actually reached the lock. A task that is merely slow to get there is
/// indistinguishable from one that is blocked, so without this the tests rest
/// on a timeout being generous enough, and a loaded machine could turn a
/// regression into a pass. Waiting for the count to rise is the same
/// statement without the assumption.
///
/// Two atomic RMWs per acquisition, on a path taken once per exposure
/// transition in a simulator — the cost is not measurable here, and the
/// alternative is tests that assume what they claim to prove.
#[derive(Debug, Default)]
pub struct ResultLock {
    inner: Mutex<()>,
    waiting: AtomicUsize,
}

impl ResultLock {
    pub fn lock(&self) -> parking_lot::MutexGuard<'_, ()> {
        self.waiting.fetch_add(1, Ordering::AcqRel);
        let guard = self.inner.lock();
        self.waiting.fetch_sub(1, Ordering::AcqRel);
        guard
    }

    /// How many callers are currently queued, not counting whoever holds it.
    pub fn waiting(&self) -> usize {
        self.waiting.load(Ordering::Acquire)
    }
}

/// Shared state held by the [`SkySurveyCamera`] device and the custom
/// `/sky-survey/*` HTTP routes.
///
/// Cloning a [`SkySurveyCamera`] only clones the `Arc` — both views
/// observe the same connection and pointing state.
///
/// `exposure_generation` is bumped on every `start_exposure`, every
/// `abort_exposure` / `stop_exposure` that finds an exposure in flight,
/// and every `set_connected(false)` — the spawned exposure task captures
/// the value at start and only commits its result if the captured value
/// still matches when it finishes, so a late-completing task can never
/// resurrect an image after Abort/Stop/disconnect.
#[derive(Debug)]
pub struct DeviceState {
    pub config: Config,
    pub connected: AtomicBool,
    /// Snapshot source. `Static` reads `last_snapshot` directly;
    /// `Telescope` reads the configured ASCOM mount and writes the
    /// result into `last_snapshot` for `GET /sky-survey/position`.
    pub pointing_source: PointingSource,
    /// Most-recently-snapshotted pointing. Both modes use this as the
    /// source for `GET /sky-survey/position` (F6 — "most recently
    /// snapshotted") and the in-flight cutout request. In `Static`
    /// mode the inner `Arc` is shared with `pointing_source`, so
    /// `POST` writes are visible immediately; in `Telescope` mode the
    /// exposure pipeline writes back after a successful mount read.
    pub last_snapshot: Arc<SharedPointing>,
    /// Optional one-shot pointing override armed by
    /// `POST /sky-survey/position` while in follow mode. The next
    /// `StartExposure` (light) takes the value, uses it as the
    /// snapshot, and clears the field. Subsequent exposures resume
    /// follow-mode reads from the mount. Used by BDD scenarios to
    /// inject "the camera saw something different from where the
    /// mount thinks it is" on a single capture (F7); the standard
    /// follow-mode read path is otherwise unchanged.
    pub next_pointing_override: Mutex<Option<PointingState>>,
    /// The bin, one value behind both `BinX` and `BinY`: `CanAsymmetricBin`
    /// is `false`, so a write to either member sets both (E8).
    pub bin: AtomicU8,
    pub num_x: AtomicU32,
    pub num_y: AtomicU32,
    pub start_x: AtomicU32,
    pub start_y: AtomicU32,
    /// The field the next light exposures take (`POST /sky-survey/field`),
    /// which `StartExposure` snapshots (P11) and `GET /sky-survey/optics`
    /// reports. The session's: the start of a connect and a disconnect put
    /// it back to the optics' own (P10). A write that wins a race with a
    /// disconnect lands in state the next connect clears, as a setter's
    /// does (C6).
    pub field: Mutex<Field>,
    pub exposure_in_flight: AtomicBool,
    pub image_ready: AtomicBool,
    pub last_image: Mutex<Option<ExposureOutcome>>,
    pub last_error: Mutex<Option<String>>,
    pub last_exposure_start: Mutex<Option<SystemTime>>,
    pub last_exposure_duration: Mutex<Option<Duration>>,
    pub exposure_generation: AtomicU64,
    /// Makes a cancel's claim and a finishing exposure's commit mutually
    /// exclusive. The commit is three separate stores — the frame, the error
    /// slot, then `image_ready` — and only afterwards does it drop
    /// `exposure_in_flight`. That leaves a window where the fetch is done and
    /// the frame published while the in-flight flag still reads `true`, so a
    /// cancel arriving inside it would win the claim and discard a frame the
    /// exposure had already completed — the one thing A3 promises cannot
    /// happen. Holding this across both sides collapses the window: a cancel
    /// either arrives before the commit (and the commit's generation check
    /// then discards the outcome) or after it (and finds nothing claimed).
    /// `zwo-camera` carries the same lock for the same reason.
    ///
    /// `start_exposure` takes it too, for the mirror hazard: its claim and the
    /// generation it spawns against are likewise two atomics that must move
    /// together, and a cancel landing between them would be silently lost.
    /// So does C4's disconnect reset, which is the same write under another
    /// name and would otherwise be undone by a commit already past its
    /// generation check.
    ///
    /// The rule is therefore the whole of it: **every writer of the exposure
    /// result state takes this lock** — start, commit, cancel, disconnect.
    /// The state is a bare flag beside a counter beside three mutexes, and
    /// nothing but this lock makes them move as one.
    pub result_lock: ResultLock,
    pub survey_client: Arc<dyn SurveyClient>,
    /// Serialises `set_connected`, so a connect and a disconnect cannot
    /// interleave. The transition is not a single store: a connect validates
    /// the cache directory and probes the survey endpoint first, and both
    /// `await`. Without this, a redundant `Connected = true` could sit in that
    /// probe while a `Connected = false` ended the session underneath it, and
    /// then commit `true` over the top — a session resumed with the previous
    /// one's geometry and none of C6's reset, because the false → true test ran
    /// before the await. Held across the whole call so the test and the commit
    /// belong to one transition (C6).
    pub lifecycle: tokio::sync::Mutex<()>,
}

#[derive(Clone, derive_more::Debug)]
pub struct SkySurveyCamera {
    state: Arc<DeviceState>,
    /// The setup pages behind `/setup/v1/camera/0/setup`: `Some` when built
    /// through the reload loop with a config source; `None` for focused
    /// unit-test devices that don't exercise the page.
    #[debug(skip)]
    pages: Option<Arc<SetupPages<SkySurveyCameraDriver>>>,
}

impl SkySurveyCamera {
    /// Construct in static-pointing mode. Asserts that
    /// `config.pointing.telescope` is `None` — follow-mode setup builds
    /// an Alpaca client, which can fail (see
    /// [`crate::mount::AlpacaMountReader::from_config`]), so it goes
    /// through `build_device` in `src/lib.rs`, which returns `Result`.
    /// Tests that want to exercise follow mode against a mock
    /// `MountReader` should call [`Self::from_parts`] directly.
    pub fn new_static(config: Config, survey_client: Arc<dyn SurveyClient>) -> Self {
        debug_assert!(
            config.pointing.telescope.is_none(),
            "SkySurveyCamera::new_static called with pointing.telescope set; \
             use build_device (in src/lib.rs) for follow mode (it returns Result)"
        );
        let last_snapshot = Arc::new(SharedPointing::new(PointingState::new(
            config.pointing.initial_ra_deg,
            config.pointing.initial_dec_deg,
            config.pointing.initial_rotation_deg,
        )));
        let pointing_source = PointingSource::Static(Arc::clone(&last_snapshot));
        Self::from_parts(config, survey_client, pointing_source, last_snapshot)
    }

    /// Construct from a fully-prepared [`PointingSource`]. Used by
    /// `build_device` in `src/lib.rs` for either pointing mode and by
    /// [`Self::new_static`].
    pub fn from_parts(
        config: Config,
        survey_client: Arc<dyn SurveyClient>,
        pointing_source: PointingSource,
        last_snapshot: Arc<SharedPointing>,
    ) -> Self {
        let sensor_w = config.optics.sensor_width_px;
        let sensor_h = config.optics.sensor_height_px;
        let state = DeviceState {
            config,
            connected: AtomicBool::new(false),
            pointing_source,
            last_snapshot,
            bin: AtomicU8::new(1),
            num_x: AtomicU32::new(sensor_w),
            num_y: AtomicU32::new(sensor_h),
            start_x: AtomicU32::new(0),
            start_y: AtomicU32::new(0),
            field: Mutex::new(Field::Optics),
            exposure_in_flight: AtomicBool::new(false),
            image_ready: AtomicBool::new(false),
            last_image: Mutex::new(None),
            last_error: Mutex::new(None),
            last_exposure_start: Mutex::new(None),
            last_exposure_duration: Mutex::new(None),
            exposure_generation: AtomicU64::new(0),
            result_lock: ResultLock::default(),
            survey_client,
            lifecycle: tokio::sync::Mutex::new(()),
            next_pointing_override: Mutex::new(None),
        };
        Self {
            state: Arc::new(state),
            pages: None,
        }
    }

    /// Attach the shared setup pages, so the camera's setup page renders and
    /// saves the `device` section.
    #[must_use]
    pub fn with_setup_pages(mut self, pages: Arc<SetupPages<SkySurveyCameraDriver>>) -> Self {
        self.pages = Some(pages);
        self
    }

    #[must_use]
    pub fn shared_state(&self) -> Arc<DeviceState> {
        Arc::clone(&self.state)
    }

    #[must_use]
    pub fn is_connected(&self) -> bool {
        self.state.connected.load(Ordering::Acquire)
    }

    /// `NOT_CONNECTED` unless this device is connected — C4's "subsequent
    /// ASCOM operations return `NOT_CONNECTED`", spelled once so every member
    /// that reports device state gives the same answer (C5). The sibling
    /// camera drivers spell theirs `ensure_connected` over an SDK handle; here
    /// there is no handle, and the connected flag is the whole session.
    fn ensure_connected(&self) -> ASCOMResult<()> {
        if self.is_connected() {
            return Ok(());
        }
        Err(ASCOMError::new(
            ASCOMErrorCode::NOT_CONNECTED,
            "camera is not connected",
        ))
    }

    /// Discard an in-flight survey fetch, if there is one, and report nothing
    /// — the caller decides what an idle camera means. Shared by
    /// `AbortExposure` and `StopExposure`, which differ only in the ASCOM
    /// member a client reached for: neither can preserve a partial frame,
    /// because a cutout is one HTTP body that either arrives whole or not at
    /// all, so there is no readout to let run to completion.
    ///
    /// Bumping the generation is what makes the cancel stick. The fetch task
    /// can't always be cancelled at the OS level (a stub that holds the
    /// connection open keeps it parked until process exit) but it compares
    /// generations before publishing, so it can no longer install a result.
    /// A1 ("`ImageReady` is false") holds.
    fn cancel_in_flight(&self) -> ASCOMResult<()> {
        // Held across the claim and everything it clears, so a finishing
        // exposure cannot commit underneath a cancel that has already decided
        // there was something to cancel (A3).
        let _guard = self.state.result_lock.lock();
        // A4's check lives here rather than in the two callers, for the same
        // reason `start_exposure` re-checks: a disconnect stores
        // `connected = false` before it queues for this lock, so a check taken
        // outside can be stale by the time the claim is examined. Under the
        // lock it cannot be.
        self.ensure_connected()?;
        if !self
            .state
            .exposure_in_flight
            .compare_exchange(true, false, Ordering::AcqRel, Ordering::Acquire)
            .is_ok_and(|prev| prev)
        {
            // Idle: nothing was claimed, so nothing is discarded. Leaving the
            // stored frame alone is what lets a cancel arriving after a
            // completed exposure keep it readable (A3).
            return Ok(());
        }
        self.state
            .exposure_generation
            .fetch_add(1, Ordering::AcqRel);
        self.state.image_ready.store(false, Ordering::Release);
        *self.state.last_error.lock() = None;
        *self.state.last_image.lock() = None;
        Ok(())
    }

    /// Put the session's settings back to the configured full frame at bin 1
    /// and the optics' own field, the values [`Self::from_parts`] starts from
    /// (C6, P10). Called at the start of a connect.
    fn reset_session_settings(&self) {
        *self.state.field.lock() = Field::Optics;
        self.state.bin.store(1, Ordering::Release);
        self.state
            .num_x
            .store(self.state.config.optics.sensor_width_px, Ordering::Release);
        self.state
            .num_y
            .store(self.state.config.optics.sensor_height_px, Ordering::Release);
        self.state.start_x.store(0, Ordering::Release);
        self.state.start_y.store(0, Ordering::Release);
    }
}

/// The geometry an exposure was validated against, captured at
/// `StartExposure` and carried into the task.
///
/// The task cannot re-read these from the device: the setters take no lock and
/// refuse nothing while an exposure is in flight (ASCOM convention — they
/// accept any value, and `StartExposure` is where geometry is judged, E4/E5),
/// so a `NumX` written a moment after `StartExposure` returned would otherwise
/// reach the task and be used unchecked. Passing the validated values is what
/// makes E4/E5 a property of the exposure rather than of an instant that has
/// already passed — the same reason `pointing_override` is consumed before the
/// spawn rather than inside the task (F7/P7).
///
/// The field is captured with it for the same reason: a `POST
/// /sky-survey/field` that lands while the exposure is in flight belongs to
/// the next exposure (P11).
#[derive(Debug, Clone, Copy)]
struct ExposureGeometry {
    bin: u8,
    num_x: u32,
    num_y: u32,
    start_x: u32,
    start_y: u32,
    field: Field,
}

/// The body of the spawned exposure task. Performs the cache hit /
/// fetch / parse / sub-frame crop; on any failure stores the message
/// in `state.last_error` and clears `in_flight` so subsequent
/// `image_array` calls can surface `UNSPECIFIED_ERROR`.
///
/// `gen` is the value of `exposure_generation` at the moment
/// `start_exposure` spawned this task. Abort, Stop, and disconnect
/// bump that counter, so a late-completing task whose generation
/// no longer matches must NOT publish its outcome — that would
/// resurrect a cancelled exposure.
async fn run_exposure(
    state: Arc<DeviceState>,
    light: bool,
    gen: u64,
    geometry: ExposureGeometry,
    pointing_override: Option<PointingState>,
) {
    let result = run_exposure_inner(&state, light, geometry, pointing_override).await;
    // The commit is one critical section: the generation test, the publish and
    // the release of the in-flight claim. A cancel racing it therefore sees
    // either a claim it can take (and this task's generation check then
    // discards the outcome) or a finished exposure with nothing claimed — never
    // the half-committed state in between, where it would discard a frame this
    // task had already published (A3). No `await` inside, so the synchronous
    // lock is safe to hold here.
    let _guard = state.result_lock.lock();
    if state.exposure_generation.load(Ordering::Acquire) != gen {
        debug!(
            ?gen,
            "exposure cancelled before completion; discarding outcome"
        );
        return;
    }
    match result {
        Ok(outcome) => {
            *state.last_image.lock() = Some(outcome);
            *state.last_error.lock() = None;
            state.image_ready.store(true, Ordering::Release);
        }
        Err(err) => {
            warn!(error = %err, "exposure failed");
            *state.last_error.lock() = Some(err);
            // image_ready stays false
        }
    }
    state.exposure_in_flight.store(false, Ordering::Release);
}

async fn run_exposure_inner(
    state: &Arc<DeviceState>,
    light: bool,
    geometry: ExposureGeometry,
    pointing_override: Option<PointingState>,
) -> Result<ExposureOutcome, String> {
    // Destructured from what `StartExposure` validated, not re-read from the
    // device — see [`ExposureGeometry`]. A setter that lands while this task
    // is running belongs to the next exposure.
    let ExposureGeometry {
        bin,
        num_x: nx,
        num_y: ny,
        start_x: sx,
        start_y: sy,
        field,
    } = geometry;
    // `nx`/`ny` stay fixed-width for `crop_subframe`, which takes the
    // subframe as the ASCOM device state it is. The outcome carries the
    // same numbers as the geometry of the buffer it holds, so convert
    // once here. Fallible rather than saturating because the dark-frame
    // path below *allocates* `out_w * out_h` elements — a saturated
    // length would abort the process instead of reporting anything.
    // `StartExposure` has already bounded both against the binned sensor,
    // so this reports a configuration no camera could have.
    let (Ok(out_w), Ok(out_h)) = (usize::try_from(nx), usize::try_from(ny)) else {
        return Err(format!("subframe {nx}x{ny} is too large to address"));
    };
    let planes = frame_planes(&state.config);
    let Some(out_pixels) = out_w
        .checked_mul(out_h)
        .and_then(|pixels| pixels.checked_mul(planes))
    else {
        return Err(format!("subframe {nx}x{ny} is too large to address"));
    };

    // Hold `Exposing` state for the requested duration so clients
    // (incl. ConformU) can observe the camera mid-exposure. Capped at
    // 5s so survey/cache fetches don't add their latency on top of an
    // already-long simulated exposure.
    let exposure_sleep = state
        .last_exposure_duration
        .lock()
        .map(|d| std::cmp::min(d, Duration::from_secs(5)));
    if let Some(d) = exposure_sleep {
        tokio::time::sleep(d).await;
    }

    if !light {
        // S2: zero-filled frame of S1's dimensions, no fetch.
        return Ok(ExposureOutcome {
            width: out_w,
            height: out_h,
            planes,
            data: vec![0i32; out_pixels],
        });
    }

    // F1/F4: in follow mode, read the mount fresh on every exposure;
    // in static mode this is the cached `SharedPointing`. After a
    // successful follow-mode read, write back to `last_snapshot` so
    // `GET /sky-survey/position` reflects what the camera last saw.
    //
    // F7: when a one-shot override was armed by `POST
    // /sky-survey/position` in follow mode, `start_exposure` already
    // consumed it (before spawning this task — see comment there);
    // the captured value is passed in via `pointing_override` so a
    // POST that arrives while THIS exposure is still simulating its
    // duration only affects the *next* exposure (P7).
    let pointing = match pointing_override {
        Some(p) => p,
        None => state
            .pointing_source
            .snapshot()
            .await
            .map_err(|e| format!("pointing read failed: {e}"))?,
    };
    if state.pointing_source.is_follow_mode() {
        state.last_snapshot.store(pointing).await;
    }
    let request = build_full_sensor_request(&state.config, pointing, bin, field);
    let cache_dir = state.config.survey.cache_dir.clone();
    let cache_key = request.cache_key();
    let (bytes, from_cache) =
        if let Some(b) = try_cache_load(cache_dir.clone(), cache_key.clone()).await {
            (b, true)
        } else {
            match state.survey_client.fetch(&request).await {
                Ok(b) => (b, false),
                Err(SurveyError::Timeout) => return Err("survey request timed out".into()),
                Err(SurveyError::NonSuccess(code)) => {
                    return Err(format!("survey returned status {code}"))
                }
                Err(err @ SurveyError::Refused { .. }) => return Err(err.to_string()),
                Err(SurveyError::Http(msg)) => return Err(format!("survey HTTP error: {msg}")),
            }
        };

    let img = parse_primary_hdu(&bytes)
        .map_err(|e| format!("FITS parse error: {e}"))?
        .top_row_first();
    // S7: `SensorType` has already told the client how many planes the
    // frame has.
    if img.planes != planes {
        return Err(if img.planes == 1 {
            format!(
                "survey {} is black and white, but survey.color is true",
                request.survey
            )
        } else {
            format!(
                "survey {} is in colour, but survey.color is false",
                request.survey
            )
        });
    }
    let cropped = crop_planes(&img, sx, sy, nx, ny)?;
    // S6: only commit a network response to the cache after a
    // successful FITS parse. Otherwise a malformed body could poison
    // the cache and re-fail forever. We move `bytes` into the cache
    // store here — `parse_primary_hdu`'s output owns its own data and
    // `crop_planes` already ran above, so the original FITS bytes
    // aren't needed downstream.
    if !from_cache {
        try_cache_store(cache_dir, cache_key, bytes).await;
    }
    Ok(ExposureOutcome {
        width: out_w,
        height: out_h,
        planes,
        data: cropped,
    })
}

/// A colour survey's planes are 8-bit pictures; a black and white one's
/// range is 16-bit equivalent.
const fn max_adu(config: &Config) -> u32 {
    if config.survey.color {
        255
    } else {
        65535
    }
}

/// The planes of this camera's frames: red, green and blue of a colour
/// survey, or one.
const fn frame_planes(config: &Config) -> usize {
    if config.survey.color {
        3
    } else {
        1
    }
}

/// [`crop_subframe`] of each plane of `image`, one after the other.
fn crop_planes(image: &FitsImage, sx: u32, sy: u32, nx: u32, ny: u32) -> Result<Vec<i32>, String> {
    let plane = image.width.saturating_mul(image.height).max(1);
    let mut out = Vec::new();
    for pixels in image.data.chunks(plane) {
        out.extend(crop_subframe(
            pixels,
            image.width,
            image.height,
            sx,
            sy,
            nx,
            ny,
        )?);
    }
    Ok(out)
}

/// `src_w`/`src_h` describe the decoded buffer, so they are lengths.
/// The subframe is ASCOM device state (`StartX`/`NumX`) and arrives
/// fixed-width; it becomes a buffer offset here.
pub(crate) fn crop_subframe(
    src: &[i32],
    src_w: usize,
    src_h: usize,
    sx: u32,
    sy: u32,
    nx: u32,
    ny: u32,
) -> Result<Vec<i32>, String> {
    // This walks `src` a row at a time, so the geometry has to describe
    // it. `rp_fits` establishes that on decode, but a survey response is
    // remote input and this function must not slice on a guarantee made
    // somewhere else.
    if src_w.checked_mul(src_h) != Some(src.len()) {
        return Err(format!(
            "source geometry ({src_w},{src_h}) does not match {} pixels",
            src.len()
        ));
    }
    let out_of_bounds =
        || format!("subframe ({sx}+{nx},{sy}+{ny}) exceeds source ({src_w},{src_h})");
    // A subframe too large to be a `usize` cannot fit the source
    // either, so it belongs in the bounds error rather than one of
    // its own.
    let (Ok(sx), Ok(sy), Ok(nx), Ok(ny)) = (
        usize::try_from(sx),
        usize::try_from(sy),
        usize::try_from(nx),
        usize::try_from(ny),
    ) else {
        return Err(out_of_bounds());
    };
    let (Some(x_end), Some(y_end)) = (sx.checked_add(nx), sy.checked_add(ny)) else {
        return Err(out_of_bounds());
    };
    if x_end > src_w || y_end > src_h {
        return Err(out_of_bounds());
    }
    if sx == 0 && sy == 0 && nx == src_w && ny == src_h {
        return Ok(src.to_vec());
    }
    if nx == 0 || ny == 0 {
        return Ok(Vec::new());
    }
    // `nx >= 1` past this point, so the bounds check above pins
    // `src_w >= x_end >= 1` and `chunks_exact` cannot be handed a zero
    // chunk size. `nx * ny <= src.len()` for the same reason, so the
    // saturation never actually engages.
    let mut out = Vec::with_capacity(nx.saturating_mul(ny));
    for row in src.chunks_exact(src_w).skip(sy).take(ny) {
        let Some(cols) = row.get(sx..x_end) else {
            return Err(out_of_bounds());
        };
        out.extend_from_slice(cols);
    }
    Ok(out)
}

#[async_trait::async_trait]
impl Device for SkySurveyCamera {
    fn static_name(&self) -> &str {
        &self.state.config.device.name
    }

    fn unique_id(&self) -> &str {
        &self.state.config.device.unique_id
    }

    async fn connected(&self) -> ASCOMResult<bool> {
        Ok(self.state.connected.load(Ordering::Acquire))
    }

    async fn set_connected(&self, connected: bool) -> ASCOMResult<()> {
        // One transition at a time: the checks below and the commit at the end
        // are one step, not two (C6).
        let _transition = self.state.lifecycle.lock().await;
        if connected {
            // C6: the settings belong to the session, so a connect starts from
            // the configured full frame at bin 1 rather than inheriting the
            // last session's geometry — the shape the SDK siblings' connect
            // handshakes already have (`qhy-camera`'s C6). It also settles the
            // one thing the setters' connected check cannot: a write that won
            // the race against a concurrent disconnect lands in state that no
            // session can reach, because the next connect clears it. Cleared
            // *first*, so a connect that then fails its cache-dir check leaves
            // nothing of the old session behind either.
            //
            // Only on a **false → true** transition. `Connected = true` against
            // an already-connected device is a no-op, not a new session (the
            // SDK siblings return early on it, and ConformU writes it), so
            // resetting there would throw away the running session's geometry
            // between a client's `NumX` and its `StartExposure`.
            if !self.is_connected() {
                self.reset_session_settings();
            }
            // C2: cache_dir must be creatable AND writable. `create_
            // dir_all` succeeds on an existing read-only directory,
            // so we follow it with a probe write/delete.
            let cache_dir = &self.state.config.survey.cache_dir;
            if let Err(e) = std::fs::create_dir_all(cache_dir) {
                debug!(?cache_dir, error = %e, "cache_dir create failed");
                return Err(ASCOMError::new(
                    UNSPECIFIED_ERROR,
                    format!("cache_dir is not writable: {e}"),
                ));
            }
            let probe = cache_dir.join(".sky-survey-camera.write-probe");
            if let Err(e) = std::fs::write(&probe, b"").and_then(|()| std::fs::remove_file(&probe))
            {
                debug!(?cache_dir, error = %e, "cache_dir write probe failed");
                return Err(ASCOMError::new(
                    UNSPECIFIED_ERROR,
                    format!("cache_dir is not writable: {e}"),
                ));
            }
            // C3: probe the survey endpoint with a short capped HEAD.
            // A failed probe is logged at warn! but does NOT block
            // Connect — tying ASCOM Connect latency to NASA's TLS
            // handshake makes the simulator flaky on slow links and
            // in CI. The first real exposure will still surface a
            // hard error via S4 if the endpoint is genuinely down.
            if let Err(e) = self.state.survey_client.health_check().await {
                warn!(
                    endpoint = %self.state.config.survey.endpoint(),
                    error = %e,
                    "survey endpoint health check failed; continuing anyway",
                );
            }
        }
        self.state.connected.store(connected, Ordering::Release);
        if !connected {
            // C4: disconnect cancels any in-flight exposure. Bumping
            // the generation makes the spawned task discard its
            // outcome on completion. Per ASCOM convention the
            // LastExposure* properties are reset too — they describe
            // exposures since the *current* connect, so a Connect →
            // Disconnect → Connect cycle should make them error
            // again until a fresh exposure runs.
            //
            // This is the fourth writer of the result state, so it takes
            // `result_lock` like the other three. Without it a commit that had
            // already passed its generation check could republish
            // `image_ready` and the frame *after* this reset ran, and since a
            // reconnect restores geometry only (C6), the next session would
            // open on the previous one's frame — C4 undone by a late task.
            // Scoped to this block: it contains no `await`.
            let _guard = self.state.result_lock.lock();
            self.state
                .exposure_generation
                .fetch_add(1, Ordering::AcqRel);
            self.state
                .exposure_in_flight
                .store(false, Ordering::Release);
            self.state.image_ready.store(false, Ordering::Release);
            *self.state.last_image.lock() = None;
            *self.state.last_error.lock() = None;
            *self.state.last_exposure_start.lock() = None;
            *self.state.last_exposure_duration.lock() = None;
            // P10: the field is the session's, so a client that asked for a
            // wide one and went away leaves no other client its frames.
            *self.state.field.lock() = Field::Optics;
        }
        Ok(())
    }

    async fn description(&self) -> ASCOMResult<String> {
        Ok(self.state.config.device.description.clone())
    }

    async fn driver_info(&self) -> ASCOMResult<String> {
        Ok("rusty-photon sky-survey-camera".to_string())
    }

    async fn driver_version(&self) -> ASCOMResult<String> {
        Ok(env!("CARGO_PKG_VERSION").to_string())
    }

    /// No custom action: the device is configured on its setup pages.
    async fn supported_actions(&self) -> ASCOMResult<Vec<String>> {
        Ok(Vec::new())
    }

    /// The specification's answer to an unknown action name is
    /// `ActionNotImplemented`, not the generic `NotImplemented` the crate
    /// defaults to.
    async fn action(&self, action: String, _parameters: String) -> ASCOMResult<String> {
        Err(ASCOMError::new(
            ASCOMErrorCode::ACTION_NOT_IMPLEMENTED,
            format!("this device has no action {action:?}"),
        ))
    }

    /// The camera's setup page, `/setup/v1/camera/0/setup`, for `GET` and
    /// `POST`, through the shared handler. A camera built without the pages
    /// (a focused unit test) has none.
    fn setup_request(
        &self,
        request: SetupRequest,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = SetupResponse> + Send + '_>> {
        match &self.pages {
            Some(pages) => {
                rusty_photon_driver::device_setup_request(pages, DEVICE_TYPE, 0, request)
            }
            None => Box::pin(async {
                SetupResponse::text(
                    axum::http::StatusCode::NOT_FOUND,
                    "This device was built without its setup pages",
                )
            }),
        }
    }
}

#[async_trait::async_trait]
impl Camera for SkySurveyCamera {
    async fn camera_x_size(&self) -> ASCOMResult<u32> {
        Ok(self.state.config.optics.sensor_width_px)
    }

    async fn camera_y_size(&self) -> ASCOMResult<u32> {
        Ok(self.state.config.optics.sensor_height_px)
    }

    async fn pixel_size_x(&self) -> ASCOMResult<f64> {
        Ok(self.state.config.optics.pixel_size_x_um)
    }

    async fn pixel_size_y(&self) -> ASCOMResult<f64> {
        Ok(self.state.config.optics.pixel_size_y_um)
    }

    async fn exposure_min(&self) -> ASCOMResult<Duration> {
        Ok(EXPOSURE_MIN)
    }

    async fn exposure_max(&self) -> ASCOMResult<Duration> {
        Ok(EXPOSURE_MAX)
    }

    async fn exposure_resolution(&self) -> ASCOMResult<Duration> {
        Ok(Duration::from_micros(1))
    }

    async fn has_shutter(&self) -> ASCOMResult<bool> {
        Ok(false)
    }

    async fn max_adu(&self) -> ASCOMResult<u32> {
        Ok(max_adu(&self.state.config))
    }

    async fn max_bin_x(&self) -> ASCOMResult<u8> {
        Ok(MAX_BIN)
    }

    async fn max_bin_y(&self) -> ASCOMResult<u8> {
        Ok(MAX_BIN)
    }

    /// C6: binning, ROI and readout are the *session's* settings. A geometry a
    /// client cannot expose with is not a geometry, and a write taken while
    /// disconnected leaves a setting behind whose owner is a session that has
    /// not started — so the getters and the setters alike take the check, as
    /// the SDK-backed siblings' do.
    async fn bin_x(&self) -> ASCOMResult<u8> {
        self.ensure_connected()?;
        Ok(self.state.bin.load(Ordering::Acquire))
    }

    /// E8: `BinX` and `BinY` are one value, so this sets both — a client that
    /// sets only `BinX` must not take a frame binned on one axis from a camera
    /// that reports `CanAsymmetricBin = false`. `set_bin_y` forwards here.
    async fn set_bin_x(&self, bin_x: u8) -> ASCOMResult<()> {
        self.ensure_connected()?;
        if !(1..=MAX_BIN).contains(&bin_x) {
            return Err(ASCOMError::invalid_value(format!(
                "bin {bin_x} outside [1, {MAX_BIN}]"
            )));
        }
        self.state.bin.store(bin_x, Ordering::Release);
        Ok(())
    }

    async fn bin_y(&self) -> ASCOMResult<u8> {
        self.bin_x().await
    }

    async fn set_bin_y(&self, bin_y: u8) -> ASCOMResult<()> {
        self.set_bin_x(bin_y).await
    }

    async fn num_x(&self) -> ASCOMResult<u32> {
        self.ensure_connected()?;
        Ok(self.state.num_x.load(Ordering::Acquire))
    }

    async fn set_num_x(&self, num_x: u32) -> ASCOMResult<()> {
        self.ensure_connected()?;
        // ASCOM convention: sub-frame property setters accept any
        // value; geometry validation runs at StartExposure (E4/E5).
        // ConformU exercises this by setting one-past-the-edge then
        // calling StartExposure and expecting INVALID_VALUE there.
        self.state.num_x.store(num_x, Ordering::Release);
        Ok(())
    }

    async fn num_y(&self) -> ASCOMResult<u32> {
        self.ensure_connected()?;
        Ok(self.state.num_y.load(Ordering::Acquire))
    }

    async fn set_num_y(&self, num_y: u32) -> ASCOMResult<()> {
        self.ensure_connected()?;
        self.state.num_y.store(num_y, Ordering::Release);
        Ok(())
    }

    async fn start_x(&self) -> ASCOMResult<u32> {
        self.ensure_connected()?;
        Ok(self.state.start_x.load(Ordering::Acquire))
    }

    async fn set_start_x(&self, start_x: u32) -> ASCOMResult<()> {
        self.ensure_connected()?;
        self.state.start_x.store(start_x, Ordering::Release);
        Ok(())
    }

    async fn start_y(&self) -> ASCOMResult<u32> {
        self.ensure_connected()?;
        Ok(self.state.start_y.load(Ordering::Acquire))
    }

    async fn set_start_y(&self, start_y: u32) -> ASCOMResult<()> {
        self.ensure_connected()?;
        self.state.start_y.store(start_y, Ordering::Release);
        Ok(())
    }

    async fn start_exposure(&self, duration: Duration, light: bool) -> ASCOMResult<()> {
        if !self.state.connected.load(Ordering::Acquire) {
            return Err(ASCOMError::new(
                ASCOMErrorCode::NOT_CONNECTED,
                "camera is not connected",
            ));
        }
        if !(EXPOSURE_MIN..=EXPOSURE_MAX).contains(&duration) {
            return Err(ASCOMError::invalid_value(format!(
                "Duration {duration:?} outside [{EXPOSURE_MIN:?}, {EXPOSURE_MAX:?}]"
            )));
        }
        // Kept in both widths: `u8` is what the device stores and what the
        // survey request takes, `u32` is what the sensor arithmetic below
        // needs. Loaded once either way, so the two cannot disagree — and one
        // load bins both axes, so E5 bounds them by the same bin (E8).
        let bin = self.state.bin.load(Ordering::Acquire);
        let divisor = u32::from(bin).max(1);
        let nx = self.state.num_x.load(Ordering::Acquire);
        let ny = self.state.num_y.load(Ordering::Acquire);
        let sx = self.state.start_x.load(Ordering::Acquire);
        let sy = self.state.start_y.load(Ordering::Acquire);
        let binned_sensor_width = self.state.config.optics.sensor_width_px / divisor;
        let binned_sensor_height = self.state.config.optics.sensor_height_px / divisor;
        // E4: NumX/NumY must be > 0. The setters accept any u32 per
        // ASCOM convention, so E4/E5 are enforced here, at the moment
        // the geometry is used.
        if nx == 0 || ny == 0 {
            return Err(ASCOMError::invalid_value(format!(
                "NumX/NumY must be > 0 (got NumX={nx} NumY={ny})"
            )));
        }
        // E5: subframe must fit within the binned sensor. `u32` wrap
        // on `sx + nx` is impossible in practice (sensor sizes are
        // < 2^31) but we still check before the comparison.
        let end_x = sx.saturating_add(nx);
        let end_y = sy.saturating_add(ny);
        if end_x > binned_sensor_width || end_y > binned_sensor_height {
            return Err(ASCOMError::invalid_value(format!(
                "subframe ({sx}+{nx},{sy}+{ny}) exceeds binned sensor ({binned_sensor_width},{binned_sensor_height})"
            )));
        }
        // The claim and the generation it is spawned against are two separate
        // atomics, so they have to be moved as one. A cancel landing between
        // them would release this claim and bump the generation, and the
        // `fetch_add` below would then hand the task a generation matching the
        // one it publishes under — the cancel silently lost, its frame
        // published anyway, and the in-flight flag left false with a task
        // still running. Held to the spawn so the claim, the reset and the
        // generation are one transition. `zwo-camera` needs no such lock here
        // because its claim *is* a mutex-guarded cell; this driver's is a bare
        // flag beside a counter. No `await` from here to the end of the
        // function, so the synchronous lock is safe to hold across it.
        let _guard = self.state.result_lock.lock();
        // E1 again, and not redundantly: the check at the top of this method
        // ran outside this lock, and a disconnect stores `connected = false`
        // *before* it takes the lock. So a start can pass that check, park
        // here for the whole of C4's reset, and wake to claim a device that is
        // no longer connected — spawning an exposure the disconnect's
        // generation bump already went past, which would then publish a frame
        // into a dead session and leave it readable in the next one. Checking
        // again under the lock is what linearises the two transitions; the
        // claim below is only reached by a start that is still connected at
        // the moment it claims.
        self.ensure_connected()?;
        // E2: reject if another exposure is already in flight.
        if self
            .state
            .exposure_in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(ASCOMError::invalid_operation("exposure already in flight"));
        }
        // Reset readout state for the new exposure.
        self.state.image_ready.store(false, Ordering::Release);
        *self.state.last_error.lock() = None;
        *self.state.last_image.lock() = None;
        *self.state.last_exposure_start.lock() = Some(SystemTime::now());
        *self.state.last_exposure_duration.lock() = Some(duration);

        // Bump the generation so any *previous* spawned task that
        // races to completion is ignored, and capture the new
        // generation for *this* task to honour at finish time.
        let gen = self
            .state
            .exposure_generation
            .fetch_add(1, Ordering::AcqRel)
            + 1;
        // Consume the F7 one-shot pointing override here, *before*
        // spawning the exposure task — not inside the task — so that
        // a `POST /sky-survey/position` issued while this exposure is
        // mid-flight (i.e. during the simulated exposure sleep) only
        // affects the *next* `StartExposure`, matching P7. The
        // captured value is threaded into the spawned task as an
        // explicit parameter.
        let override_for_exposure = if light {
            self.state.next_pointing_override.lock().take()
        } else {
            None
        };
        debug!(?duration, light, gen, "exposure started");
        let state = Arc::clone(&self.state);
        // The values E3/E4/E5 were judged against, not a fresh read: between
        // here and the task's first use, a setter can change any of them. The
        // field likewise, read now so a field asked for later is the next
        // exposure's (P11).
        let geometry = ExposureGeometry {
            bin,
            num_x: nx,
            num_y: ny,
            start_x: sx,
            start_y: sy,
            field: *self.state.field.lock(),
        };
        tokio::spawn(run_exposure(
            state,
            light,
            gen,
            geometry,
            override_for_exposure,
        ));
        Ok(())
    }

    /// Both are implemented below (each cancels the in-flight survey fetch via
    /// the generation counter), so both advertise `true` — the trait's `false`
    /// default would have a client believe a capture it can see running cannot
    /// be stopped. Answered while disconnected: with no hardware behind it,
    /// what this service can do to a capture is its own knowledge (C6).
    async fn can_abort_exposure(&self) -> ASCOMResult<bool> {
        Ok(true)
    }

    async fn can_stop_exposure(&self) -> ASCOMResult<bool> {
        Ok(true)
    }

    /// ASCOM holds both members to the promise the `Can*` pair above makes:
    /// each "must not throw an exception if the camera is already idle". The
    /// error they *do* carry is for the opposite case — busy and unstoppable,
    /// e.g. mid-download — which cannot arise here, since detaching the fetch
    /// is a generation bump that always succeeds. So an idle cancel reports
    /// success (A2), and a refusal says only that there is no session at
    /// all, which is what the connected check is for (A4).
    async fn abort_exposure(&self) -> ASCOMResult<()> {
        self.cancel_in_flight()
    }

    async fn stop_exposure(&self) -> ASCOMResult<()> {
        self.cancel_in_flight()
    }

    /// C5: `ImageArray` is read straight after this one and takes the same
    /// check, so without it here the pair could contradict each other — ready
    /// beside a frame that refuses.
    async fn image_ready(&self) -> ASCOMResult<bool> {
        self.ensure_connected()?;
        Ok(self.state.image_ready.load(Ordering::Acquire))
    }

    /// "No exposure has started yet" is an answer about the **running**
    /// session, so the connected check comes first (C5). The stored values are
    /// cleared on disconnect (C4), so what this prevents is not a stale
    /// timestamp but a device with no session answering as though it had one.
    async fn last_exposure_start_time(&self) -> ASCOMResult<SystemTime> {
        self.ensure_connected()?;
        self.state
            .last_exposure_start
            .lock()
            .ok_or_else(|| ASCOMError::invalid_operation("no exposure has started yet"))
    }

    async fn last_exposure_duration(&self) -> ASCOMResult<Duration> {
        self.ensure_connected()?;
        self.state
            .last_exposure_duration
            .lock()
            .ok_or_else(|| ASCOMError::invalid_operation("no exposure has started yet"))
    }

    async fn image_array(&self) -> ASCOMResult<ImageArray> {
        self.ensure_connected()?;
        // S4-S6: a stored fetch error becomes ASCOM UNSPECIFIED_ERROR.
        let last_error = self.state.last_error.lock().clone();
        if let Some(msg) = last_error {
            return Err(ASCOMError::new(UNSPECIFIED_ERROR, msg));
        }
        if !self.state.image_ready.load(Ordering::Acquire) {
            return Err(ASCOMError::invalid_operation("no image is ready"));
        }
        let (height, width, planes, data) = self
            .state
            .last_image
            .lock()
            .as_ref()
            .map(|outcome| {
                (
                    outcome.height,
                    outcome.width,
                    outcome.planes,
                    outcome.data.clone(),
                )
            })
            .ok_or_else(|| ASCOMError::invalid_operation("image_ready=true but no stored image"))?;
        // ASCOM ImageArray indexing is `[x][y]` (column-major from a
        // ndarray perspective), so the first axis must be NumX and the
        // second NumY. The FITS data is laid out row-major (rows of
        // width columns), so we build a row-major (height, width)
        // array first and then `.reversed_axes()` swaps the strides
        // in-place — no element copy. A colour frame's planes are the
        // outermost of three axes there, and so the last here,
        // `[x][y][plane]`.
        let shape_error = |e: ndarray::ShapeError| {
            ASCOMError::new(UNSPECIFIED_ERROR, format!("ndarray shape: {e}"))
        };
        if planes > 1 {
            let array = Array3::from_shape_vec((planes, height, width), data)
                .map_err(shape_error)?
                .reversed_axes();
            return Ok(ImageArray::from(array));
        }
        let array = Array2::from_shape_vec((height, width), data)
            .map_err(shape_error)?
            .reversed_axes();
        Ok(ImageArray::from(array))
    }

    /// C5: `Idle` is an answer about a device that is there. A supervisor
    /// polling this across a disconnect must be told the session has gone, not
    /// handed the idle state of a camera it is no longer connected to.
    async fn camera_state(&self) -> ASCOMResult<CameraState> {
        self.ensure_connected()?;
        if self.state.last_error.lock().is_some() {
            return Ok(CameraState::Error);
        }
        if self.state.exposure_in_flight.load(Ordering::Acquire) {
            return Ok(CameraState::Exposing);
        }
        Ok(CameraState::Idle)
    }

    async fn percent_completed(&self) -> ASCOMResult<u8> {
        self.ensure_connected()?;
        // The fetch-or-cache pipeline is atomic from the client's
        // perspective — there's no meaningful intermediate progress
        // to report — so percent is binary.
        if self.state.image_ready.load(Ordering::Acquire) {
            Ok(100)
        } else {
            Ok(0)
        }
    }

    async fn sensor_name(&self) -> ASCOMResult<String> {
        Ok(self.state.config.survey.backend.sensor_name().to_string())
    }

    async fn sensor_type(&self) -> ASCOMResult<SensorType> {
        Ok(if self.state.config.survey.color {
            SensorType::Color
        } else {
            SensorType::Monochrome
        })
    }

    async fn readout_modes(&self) -> ASCOMResult<Vec<String>> {
        Ok(vec!["Default".to_string()])
    }

    async fn readout_mode(&self) -> ASCOMResult<usize> {
        Ok(0)
    }

    /// The getter answers a fixed value, so it needs no session; the setter
    /// writes to one, and so takes the check (C6).
    async fn set_readout_mode(&self, readout_mode: usize) -> ASCOMResult<()> {
        self.ensure_connected()?;
        if readout_mode != 0 {
            return Err(ASCOMError::invalid_value(format!(
                "ReadoutMode {readout_mode} not supported (only index 0)"
            )));
        }
        Ok(())
    }

    async fn electrons_per_adu(&self) -> ASCOMResult<f64> {
        Ok(1.0)
    }

    async fn full_well_capacity(&self) -> ASCOMResult<f64> {
        // `MaxADU × ElectronsPerADU`.
        Ok(f64::from(max_adu(&self.state.config)))
    }

    async fn gain(&self) -> ASCOMResult<i32> {
        Ok(0)
    }

    async fn set_gain(&self, gain: i32) -> ASCOMResult<()> {
        self.ensure_connected()?;
        if gain != 0 {
            return Err(ASCOMError::invalid_value(format!(
                "Gain {gain} not supported (single fixed value 0)"
            )));
        }
        Ok(())
    }

    async fn gain_min(&self) -> ASCOMResult<i32> {
        Ok(0)
    }

    async fn gain_max(&self) -> ASCOMResult<i32> {
        Ok(0)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::config::{
        AlpacaServerConfig, DeviceConfig, OpticsConfig, PointingConfig, SurveyBackend, SurveyConfig,
    };

    /// A scratch cache directory, owned by the caller.
    ///
    /// Connect creates `cache_dir` and probes it with a write (C2), so the
    /// tests that drive it need a real directory — one that is unique by
    /// construction and takes itself away afterwards, on the failing paths
    /// too (testing.md §4.3 and its scratch rule). The guard has to outlive
    /// the camera, so it comes back alongside it. Rooted at Bazel's
    /// per-action `TEST_TMPDIR` when set, which Bazel wipes between runs,
    /// rather than at the machine-wide temp directory it leaves alone.
    ///
    /// `tempfile` directly rather than `bdd_infra::scratch::new_dir`: these
    /// are in-process unit tests with no child process reading the path, and
    /// the lib's unit-test target does not otherwise depend on the BDD
    /// harness crate.
    fn scratch_cache_dir() -> tempfile::TempDir {
        let root = std::env::var_os("TEST_TMPDIR")
            .map_or_else(std::env::temp_dir, std::path::PathBuf::from);
        tempfile::Builder::new()
            .prefix("sky-survey-camera-unit-")
            .tempdir_in(root)
            .expect("creating a scratch cache directory")
    }

    /// A camera whose `cache_dir` is a scratch directory — the only shape in
    /// which a test may call `set_connected(true)`. Keep the guard alive for
    /// the whole test.
    fn connecting_camera(client: Arc<dyn SurveyClient>) -> (SkySurveyCamera, tempfile::TempDir) {
        let scratch = scratch_cache_dir();
        let mut config = fake_config();
        config.survey.cache_dir = scratch.path().to_path_buf();
        (SkySurveyCamera::new_static(config, client), scratch)
    }

    /// [`connecting_camera`] already in a session, for tests that drive a
    /// *re*-connect.
    fn connected_camera_with_scratch() -> (SkySurveyCamera, tempfile::TempDir) {
        let (cam, scratch) = connecting_camera(Arc::new(StubSurveyClient));
        cam.state.connected.store(true, Ordering::Release);
        (cam, scratch)
    }

    fn fake_config() -> Config {
        Config {
            device: DeviceConfig {
                name: "Test".into(),
                unique_id: "uid-001".into(),
                description: "test".into(),
            },
            optics: OpticsConfig {
                focal_length_mm: 1000.0,
                pixel_size_x_um: 3.76,
                pixel_size_y_um: 3.76,
                sensor_width_px: 640,
                sensor_height_px: 480,
            },
            pointing: PointingConfig {
                initial_ra_deg: 0.0,
                initial_dec_deg: 0.0,
                initial_rotation_deg: 0.0,
                telescope: None,
                rotator: None,
            },
            survey: SurveyConfig {
                backend: SurveyBackend::SkyView,
                name: "DSS2 Red".into(),
                color: false,
                request_timeout: Duration::from_secs(5),
                // Never created: the only tests that touch the filesystem are
                // the ones that connect, and those go through
                // `connecting_camera`, which replaces this with a scratch
                // directory. A fixed shared path *that something creates* is
                // the shape testing.md's scratch rule exists to stop.
                cache_dir: std::path::PathBuf::from("sky-survey-camera-unit-tests-unused"),
                endpoint: Some("http://placeholder/".into()),
            },
            server: AlpacaServerConfig::new(0),
        }
    }

    #[test]
    fn build_full_sensor_request_uses_full_sensor_fov() {
        let cfg = fake_config();
        let pointing = PointingState::new(10.0, 20.0, 0.0);
        let req = build_full_sensor_request(&cfg, pointing, 1, Field::Optics);
        assert_eq!(req.pixels_x, 640);
        assert_eq!(req.pixels_y, 480);
        assert!(req.size_x_deg > 0.1 && req.size_x_deg < 1.0);
    }

    #[test]
    fn build_full_sensor_request_halves_pixels_when_binned() {
        let cfg = fake_config();
        let pointing = PointingState::new(0.0, 0.0, 0.0);
        let req = build_full_sensor_request(&cfg, pointing, 2, Field::Optics);
        assert_eq!(req.pixels_x, 320);
        assert_eq!(req.pixels_y, 240);
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    /// P8: a field asked for is the cutout's size at the sensor's pixel
    /// count, its height in the optics' 4 : 3.
    #[test]
    fn a_field_asked_for_is_the_cutouts_size_at_the_sensors_pixels() {
        let cfg = fake_config();
        let pointing = PointingState::new(10.0, 20.0, 0.0);
        let req = build_full_sensor_request(&cfg, pointing, 1, Field::Width(0.5));
        assert_eq!((req.pixels_x, req.pixels_y), (640, 480));
        assert!(close(req.size_x_deg, 0.5), "{}", req.size_x_deg);
        assert!(close(req.size_y_deg, 0.375), "{}", req.size_y_deg);
    }

    #[test]
    fn the_optics_own_field_is_the_plate_scale_times_the_pixels() {
        let optics = fake_config().optics;
        let (across, down) = plate_scales(&optics);
        let (x, y) = Field::Optics.size_deg(&optics);
        assert!(close(x, across * 640.0 / 3600.0), "{x}");
        assert!(close(y, down * 480.0 / 3600.0), "{y}");
        assert_eq!(Field::Optics.plate_scales(&optics), (across, down));
    }

    #[test]
    fn a_fields_plate_scales_are_the_field_over_the_pixels() {
        let optics = fake_config().optics;
        let (across, down) = Field::Width(0.5).plate_scales(&optics);
        assert!(close(across, 2.8125), "{across}");
        assert!(close(down, 2.8125), "{down}");
    }

    /// P9: a field out of (0, 180] on either axis is refused; `None` is the
    /// optics' own, and 180 itself is taken.
    #[test]
    fn a_field_out_of_range_on_either_axis_is_refused() {
        let optics = fake_config().optics;
        assert_eq!(Field::Optics.checked(&optics).unwrap(), Field::Optics);
        assert_eq!(
            Field::Width(180.0).checked(&optics).unwrap(),
            Field::Width(180.0)
        );
        for width in [0.0, -1.0, 180.5, f64::INFINITY, f64::NAN] {
            let refused = Field::Width(width).checked(&optics).unwrap_err();
            assert!(refused.contains("fov_x_deg"), "{refused}");
        }
        let mut tall = optics;
        (tall.sensor_width_px, tall.sensor_height_px) = (480, 640);
        let refused = Field::Width(150.0).checked(&tall).unwrap_err();
        assert!(refused.contains("200.00 degrees high"), "{refused}");
    }

    #[test]
    fn crop_subframe_full_frame_is_passthrough() {
        let src: Vec<i32> = (0..12).collect();
        let out = crop_subframe(&src, 4, 3, 0, 0, 4, 3).unwrap();
        assert_eq!(out, src);
    }

    #[test]
    fn crop_subframe_central_window() {
        // 4x3 source = [[0,1,2,3],[4,5,6,7],[8,9,10,11]]
        // Crop StartX=1, StartY=1, NumX=2, NumY=2 → [[5,6],[9,10]]
        let src: Vec<i32> = (0..12).collect();
        let out = crop_subframe(&src, 4, 3, 1, 1, 2, 2).unwrap();
        assert_eq!(out, vec![5, 6, 9, 10]);
    }

    /// A zero-area subframe is in bounds wherever it starts, and crops
    /// to zero pixels rather than an error.
    #[test]
    fn crop_subframe_zero_area_is_empty() {
        let src: Vec<i32> = (0..12).collect();
        assert_eq!(
            crop_subframe(&src, 4, 3, 2, 1, 0, 2).unwrap(),
            Vec::<i32>::new()
        );
        assert_eq!(
            crop_subframe(&src, 4, 3, 2, 1, 2, 0).unwrap(),
            Vec::<i32>::new()
        );
    }

    #[test]
    fn crop_subframe_rejects_out_of_bounds() {
        let src: Vec<i32> = vec![0; 12];
        crop_subframe(&src, 4, 3, 3, 0, 2, 1).unwrap_err();
        crop_subframe(&src, 4, 3, 0, 2, 1, 2).unwrap_err();
    }

    /// A survey response short of the geometry its header declares must
    /// not be sliced by row — the subframe bounds check alone compares
    /// against the declared size, not the buffer.
    #[test]
    fn crop_subframe_rejects_geometry_that_does_not_describe_the_buffer() {
        let short: Vec<i32> = vec![0; 8]; // 4×3 declared, 8 pixels present
        let err = crop_subframe(&short, 4, 3, 0, 0, 4, 3).unwrap_err();
        assert!(
            err.contains("does not match 8 pixels"),
            "unexpected error: {err}"
        );
        // The full-frame passthrough shortcut must not slip past it either.
        crop_subframe(&short, 4, 3, 1, 1, 2, 2).unwrap_err();
    }

    /// Trait stub usable from `cfg(test)` without enabling the
    /// public `mock` feature. Fetch is unused — tests that exercise
    /// the survey path go through BDD with a stub HTTP server.
    #[derive(Debug)]
    struct StubSurveyClient;

    #[async_trait::async_trait]
    impl SurveyClient for StubSurveyClient {
        async fn health_check(&self) -> Result<(), SurveyError> {
            Ok(())
        }
        async fn fetch(&self, _request: &SurveyRequest) -> Result<Vec<u8>, SurveyError> {
            Err(SurveyError::Http("stub: fetch not implemented".into()))
        }
    }

    // --- Setup pages ------------------------------------------------------

    /// A camera wired with the setup pages over a temp file pre-seeded with
    /// [`fake_config`]. Returns the reload handle (clone) so tests can assert
    /// the fire-after-response reload, and the `TempDir`/path.
    fn camera_with_setup_pages() -> (
        SkySurveyCamera,
        rusty_photon_service_lifecycle::ReloadSignal,
        tempfile::TempDir,
        std::path::PathBuf,
    ) {
        let config = fake_config();
        let dir = tempfile::tempdir().expect("a scratch directory for the config file");
        let path = dir.path().join("sky-survey-camera.json");
        std::fs::write(&path, serde_json::to_string(&config).unwrap()).unwrap();
        let reload = rusty_photon_service_lifecycle::ReloadSignal::new();
        let pages = SetupPages::<SkySurveyCameraDriver>::new(
            "sky-survey-camera",
            config.clone(),
            path.clone(),
            (),
        )
        .with_reload(reload.clone());
        let camera = SkySurveyCamera::new_static(config, Arc::new(StubSurveyClient))
            .with_setup_pages(Arc::new(pages));
        (camera, reload, dir, path)
    }

    fn get_request() -> SetupRequest {
        SetupRequest {
            method: axum::http::Method::GET,
            headers: axum::http::HeaderMap::new(),
            query: Vec::new(),
            form: Vec::new(),
        }
    }

    #[tokio::test]
    async fn no_action_is_offered_and_config_get_is_not_implemented() {
        let (cam, _reload, _dir, _path) = camera_with_setup_pages();
        assert_eq!(cam.supported_actions().await.unwrap(), Vec::<String>::new());
        let err = cam
            .action("config.get".to_string(), String::new())
            .await
            .unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::ACTION_NOT_IMPLEMENTED);
    }

    #[tokio::test]
    async fn the_cameras_page_renders_the_device_section_while_disconnected() {
        let (cam, _reload, _dir, _path) = camera_with_setup_pages();
        assert!(!cam.is_connected());
        let response = cam.setup_request(get_request()).await;
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let body = response.body();
        assert!(
            body.contains(r#"name="device.unique_id" value="uid-001""#),
            "{body}"
        );
        assert!(!body.contains(r#"name="optics.focal_length_mm""#), "{body}");
    }

    #[tokio::test]
    #[cfg_attr(miri, ignore)] // the save fsyncs the config's parent directory, which Miri cannot open
    async fn a_camera_page_save_persists_the_device_section_alone_and_fires_the_reload() {
        let (cam, reload, _dir, path) = camera_with_setup_pages();
        let mut headers = axum::http::HeaderMap::new();
        _ = headers.insert(
            "sec-fetch-site",
            axum::http::HeaderValue::from_static("same-origin"),
        );
        let form = [
            ("device.name", "Survey camera"),
            ("device.unique_id", "uid-001"),
            ("device.description", "test"),
        ]
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();
        let response = cam
            .setup_request(SetupRequest {
                method: axum::http::Method::POST,
                headers,
                query: Vec::new(),
                form,
            })
            .await;
        assert_eq!(
            response.status(),
            axum::http::StatusCode::OK,
            "{}",
            response.body()
        );
        let persisted: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            persisted
                .pointer("/device/name")
                .and_then(serde_json::Value::as_str),
            Some("Survey camera")
        );
        assert_eq!(
            persisted
                .pointer("/optics/sensor_width_px")
                .and_then(serde_json::Value::as_u64),
            Some(640)
        );
        tokio::time::timeout(Duration::from_secs(2), reload.recv())
            .await
            .expect("a changed save fires the reload");
    }

    #[tokio::test]
    async fn a_camera_without_pages_has_no_setup_page() {
        let cam = fake_camera();
        let response = cam.setup_request(get_request()).await;
        assert_eq!(response.status(), axum::http::StatusCode::NOT_FOUND);
    }

    /// A client whose `health_check` parks until a test releases it, so a
    /// connect can be caught *inside* the awaited part of the transition —
    /// the window in which a false → true test read before the await goes
    /// stale.
    #[derive(Debug)]
    struct GatedSurveyClient {
        entered: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
    }

    #[async_trait::async_trait]
    impl SurveyClient for GatedSurveyClient {
        async fn health_check(&self) -> Result<(), SurveyError> {
            self.entered.notify_one();
            self.release.notified().await;
            Ok(())
        }
        async fn fetch(&self, _request: &SurveyRequest) -> Result<Vec<u8>, SurveyError> {
            Err(SurveyError::Http("gated: fetch not implemented".into()))
        }
    }

    /// The full frame of `fake_config`'s 640x480 sensor at bin 1 — what a
    /// `StartExposure` with untouched geometry would have validated and handed
    /// to the task.
    const FULL_FRAME: ExposureGeometry = ExposureGeometry {
        bin: 1,
        num_x: 640,
        num_y: 480,
        start_x: 0,
        start_y: 0,
        field: Field::Optics,
    };

    fn fake_camera() -> SkySurveyCamera {
        let cfg = fake_config();
        let client: Arc<dyn SurveyClient> = Arc::new(StubSurveyClient);
        SkySurveyCamera::new_static(cfg, client)
    }

    /// A camera in a running session. Every member that reports exposure
    /// state answers `NOT_CONNECTED` outside one (C5), so a test about what
    /// those members *say* has to be connected first; `fake_camera` is for
    /// tests about the disconnected answer itself.
    fn connected_camera() -> SkySurveyCamera {
        let cam = fake_camera();
        cam.state.connected.store(true, Ordering::Release);
        cam
    }

    #[test]
    fn is_connected_starts_false() {
        let cam = fake_camera();
        assert!(!cam.is_connected());
        cam.state.connected.store(true, Ordering::Release);
        assert!(cam.is_connected());
    }

    #[tokio::test]
    async fn camera_trait_static_metadata_matches_config() {
        let cam = fake_camera();
        // Device trait
        assert_eq!(cam.static_name(), "Test");
        assert_eq!(cam.unique_id(), "uid-001");
        assert_eq!(cam.description().await.unwrap(), "test");
        assert_eq!(
            cam.driver_info().await.unwrap(),
            "rusty-photon sky-survey-camera"
        );
        assert_eq!(
            cam.driver_version().await.unwrap(),
            env!("CARGO_PKG_VERSION")
        );
        assert!(!cam.connected().await.unwrap());
        // Camera trait
        assert_eq!(cam.camera_x_size().await.unwrap(), 640);
        assert_eq!(cam.camera_y_size().await.unwrap(), 480);
        assert!((cam.pixel_size_x().await.unwrap() - 3.76).abs() < 1e-9);
        assert!((cam.pixel_size_y().await.unwrap() - 3.76).abs() < 1e-9);
        assert_eq!(cam.exposure_min().await.unwrap(), Duration::from_micros(1));
        assert_eq!(cam.exposure_max().await.unwrap(), Duration::from_hours(1));
        assert_eq!(
            cam.exposure_resolution().await.unwrap(),
            Duration::from_micros(1)
        );
        assert!(!cam.has_shutter().await.unwrap());
        assert_eq!(cam.max_adu().await.unwrap(), 65535);
        assert_eq!(cam.max_bin_x().await.unwrap(), 4);
        assert_eq!(cam.max_bin_y().await.unwrap(), 4);
    }

    /// E8: one bin behind both members, written through either of them.
    #[tokio::test]
    async fn bin_x_and_bin_y_are_one_value() {
        let cam = connected_camera();
        assert!(!cam.can_asymmetric_bin().await.unwrap());
        cam.set_bin_x(3).await.unwrap();
        assert_eq!(cam.bin_y().await.unwrap(), 3);
        cam.set_bin_y(2).await.unwrap();
        assert_eq!(cam.bin_x().await.unwrap(), 2);
        assert_eq!(cam.bin_y().await.unwrap(), 2);
    }

    /// E3: a refused bin, through either member, changes neither.
    #[tokio::test]
    async fn a_refused_bin_leaves_the_bin_unchanged() {
        let cam = connected_camera();
        cam.set_bin_x(2).await.unwrap();
        for refused in [
            cam.set_bin_y(0).await.unwrap_err().code,
            cam.set_bin_y(MAX_BIN + 1).await.unwrap_err().code,
            cam.set_bin_x(0).await.unwrap_err().code,
        ] {
            assert_eq!(refused, ASCOMErrorCode::INVALID_VALUE);
        }
        assert_eq!(cam.bin_x().await.unwrap(), 2);
        assert_eq!(cam.bin_y().await.unwrap(), 2);
    }

    /// E8 through E5, the other way round: setting only `BinY` bins the X axis
    /// too, so a sub-frame as wide as the unbinned sensor no longer fits.
    #[tokio::test]
    async fn setting_bin_y_alone_bounds_the_x_axis_by_the_bin() {
        let cam = connected_camera();
        cam.set_bin_y(2).await.unwrap();
        cam.set_num_x(640).await.unwrap();
        cam.set_num_y(240).await.unwrap();
        assert_eq!(
            cam.start_exposure(Duration::from_millis(100), true)
                .await
                .unwrap_err()
                .code,
            ASCOMErrorCode::INVALID_VALUE
        );
    }

    /// E8 through E5: setting only `BinX` bins the Y axis too, so a sub-frame
    /// as tall as the unbinned sensor no longer fits. Refused before the task
    /// is spawned, so no survey client is reached.
    #[tokio::test]
    async fn setting_bin_x_alone_bounds_the_y_axis_by_the_bin() {
        let cam = connected_camera();
        cam.set_bin_x(2).await.unwrap();
        cam.set_num_x(320).await.unwrap();
        cam.set_num_y(480).await.unwrap();
        assert_eq!(
            cam.start_exposure(Duration::from_millis(100), true)
                .await
                .unwrap_err()
                .code,
            ASCOMErrorCode::INVALID_VALUE
        );
    }

    #[tokio::test]
    async fn bin_num_start_round_trip() {
        let cam = connected_camera();
        assert_eq!(cam.bin_x().await.unwrap(), 1);
        assert_eq!(cam.bin_y().await.unwrap(), 1);
        cam.set_bin_x(2).await.unwrap();
        cam.set_bin_y(2).await.unwrap();
        assert_eq!(cam.bin_x().await.unwrap(), 2);
        assert_eq!(cam.bin_y().await.unwrap(), 2);
        cam.set_num_x(100).await.unwrap();
        cam.set_num_y(50).await.unwrap();
        assert_eq!(cam.num_x().await.unwrap(), 100);
        assert_eq!(cam.num_y().await.unwrap(), 50);
        cam.set_start_x(10).await.unwrap();
        cam.set_start_y(5).await.unwrap();
        assert_eq!(cam.start_x().await.unwrap(), 10);
        assert_eq!(cam.start_y().await.unwrap(), 5);
    }

    #[tokio::test]
    async fn last_exposure_methods_pre_first_exposure() {
        let cam = connected_camera();
        let err = cam.last_exposure_start_time().await.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
        let err = cam.last_exposure_duration().await.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
    }

    #[tokio::test]
    async fn last_exposure_methods_after_set() {
        let cam = connected_camera();
        let when = SystemTime::now();
        let duration = Duration::from_millis(500);
        *cam.state.last_exposure_start.lock() = Some(when);
        *cam.state.last_exposure_duration.lock() = Some(duration);
        let returned_when = cam.last_exposure_start_time().await.unwrap();
        let returned_duration = cam.last_exposure_duration().await.unwrap();
        assert_eq!(returned_when, when);
        assert_eq!(returned_duration, duration);
    }

    #[tokio::test]
    async fn image_ready_initially_false() {
        let cam = connected_camera();
        assert!(!cam.image_ready().await.unwrap());
    }

    #[tokio::test]
    async fn image_array_returns_invalid_operation_when_empty() {
        let cam = connected_camera();
        let err = cam.image_array().await.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
    }

    #[tokio::test]
    async fn image_array_surfaces_stored_error_as_unspecified() {
        let cam = connected_camera();
        *cam.state.last_error.lock() = Some("survey returned status 500".into());
        let err = cam.image_array().await.unwrap_err();
        assert_eq!(err.code, UNSPECIFIED_ERROR);
    }

    #[tokio::test]
    async fn image_array_returns_stored_image_when_ready() {
        let cam = connected_camera();
        *cam.state.last_image.lock() = Some(ExposureOutcome {
            width: 4,
            height: 3,
            planes: 1,
            data: (0..12).collect(),
        });
        cam.state.image_ready.store(true, Ordering::Release);
        let array = cam.image_array().await.unwrap();
        // ImageArray flattens to 3D with rank 2 reported; for our 2D
        // input the underlying data view has 12 elements.
        let total: i32 = array.iter().copied().sum();
        assert_eq!(total, (0..12i32).sum::<i32>());
    }

    /// A colour frame's client reads its planes on the last axis, each
    /// pixel at its own column and row.
    #[tokio::test]
    async fn image_array_of_a_colour_frame_has_its_planes_on_the_last_axis() {
        let cam = connected_camera();
        *cam.state.last_image.lock() = Some(ExposureOutcome {
            width: 4,
            height: 2,
            planes: 3,
            data: (0..24).collect(),
        });
        cam.state.image_ready.store(true, Ordering::Release);
        let array = cam.image_array().await.unwrap();
        assert_eq!(array.dim(), (4, 2, 3));
        for ((x, y, plane), value) in array.indexed_iter() {
            assert_eq!(
                usize::try_from(*value).unwrap(),
                plane * 8 + y * 4 + x,
                "x {x}, y {y}, plane {plane}"
            );
        }
    }

    #[test]
    fn crop_planes_cuts_the_same_window_from_each_plane() {
        let image = FitsImage {
            width: 3,
            height: 2,
            planes: 3,
            data: (0..18).collect(),
        };
        assert_eq!(
            crop_planes(&image, 1, 1, 2, 1).unwrap(),
            vec![4, 5, 10, 11, 16, 17]
        );
    }

    /// A2. ASCOM forbids an idle cancel from throwing, and `CanAbortExposure`
    /// / `CanStopExposure` are `true`, so a client may issue either at any
    /// point in a session.
    #[tokio::test]
    async fn abort_stop_when_idle_and_connected_succeed() {
        let cam = connected_camera();
        cam.abort_exposure().await.unwrap();
        cam.stop_exposure().await.unwrap();
    }

    /// A3. Only an in-flight fetch has anything to discard, so a cancel that
    /// arrives after one has completed leaves the frame readable.
    #[tokio::test]
    async fn abort_stop_when_idle_leave_a_ready_frame_readable() {
        for cancel in ["abort", "stop"] {
            let cam = connected_camera();
            *cam.state.last_image.lock() = Some(ExposureOutcome {
                width: 2,
                height: 2,
                planes: 1,
                data: vec![1, 2, 3, 4],
            });
            cam.state.image_ready.store(true, Ordering::Release);
            match cancel {
                "abort" => cam.abort_exposure().await.unwrap(),
                _ => cam.stop_exposure().await.unwrap(),
            }
            assert!(
                cam.image_ready().await.unwrap(),
                "{cancel} on an idle camera discarded a completed frame"
            );
            cam.image_array().await.unwrap();
        }
    }

    /// The seam tests below each hold `result_lock` to stand in for one writer
    /// and assert another cannot proceed. That claim needs the other writer to
    /// have actually reached the lock, and neither elapsed time nor a
    /// rendezvous before the call can establish it: a task still walking the
    /// validation ahead of the lock looks exactly like one blocked on it, so
    /// the assertion would hold whether or not the lock was there, and a
    /// loaded machine could turn a regression into a pass.
    ///
    /// So this waits for the lock's own queue to grow instead. Once
    /// `waiting()` is non-zero the worker is *at* the lock and, since this
    /// caller holds it, cannot be past it — which is the thing the tests
    /// claim, established rather than assumed. The deadline only bounds a
    /// worker that never arrives, and says so when it fires.
    ///
    /// Each test is also checked the other way round, by deleting the lock
    /// from the writer it covers and confirming this is what fails.
    ///
    /// Synchronous, and polls rather than awaits, because every caller holds a
    /// `result_lock` guard across this call and awaiting under a synchronous
    /// guard is what `clippy::await_holding_lock` exists to catch.
    fn assert_parked<T: Send + 'static>(
        lock: &ResultLock,
        handle: &tokio::task::JoinHandle<T>,
        what: &str,
    ) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while lock.waiting() == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "{what} never reached result_lock — it is not contending for \
                 the lock this test claims to hold against it"
            );
            std::thread::yield_now();
        }
        assert!(
            !handle.is_finished(),
            "{what} ran to completion while result_lock was held"
        );
    }

    /// A3, at the seam the contract actually turns on. A finishing exposure
    /// publishes the frame before it drops the in-flight claim, so without
    /// serialisation a cancel landing between the two would win the claim and
    /// clear a frame that was already complete. Holding `result_lock` here
    /// stands in for that cancel: the commit must not land while it is held.
    /// Releasing it and seeing the frame appear proves the task was alive and
    /// parked on the lock, not merely slow.
    ///
    /// Two workers guaranteed: the commit task has to make progress on one
    /// while this thread blocks on the other, or the test would pass by
    /// starving it rather than by the lock doing its job.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_commit_cannot_land_while_a_cancel_holds_the_result_lock() {
        let cam = connected_camera();
        cam.state.exposure_in_flight.store(true, Ordering::Release);
        let gen = cam.state.exposure_generation.load(Ordering::Acquire);
        let guard = cam.state.result_lock.lock();
        // Light=false synthesises a zero frame with no network I/O, so the
        // commit is the only thing this races.
        let commit = {
            let state = Arc::clone(&cam.state);
            tokio::spawn(async move {
                let task = run_exposure(state, false, gen, FULL_FRAME, None);
                task.await;
            })
        };
        assert_parked(&cam.state.result_lock, &commit, "commit");
        assert!(
            !cam.state.image_ready.load(Ordering::Acquire),
            "commit published while a cancel held result_lock"
        );
        assert!(
            cam.state.exposure_in_flight.load(Ordering::Acquire),
            "commit released the in-flight claim while a cancel held result_lock"
        );
        drop(guard);
        commit.await.unwrap();
        assert!(cam.state.image_ready.load(Ordering::Acquire));
        assert!(!cam.state.exposure_in_flight.load(Ordering::Acquire));
    }

    /// The other half of A3's mutual exclusion, driven through the public
    /// `AbortExposure` rather than the helper: holding `result_lock` stands in
    /// for a commit mid-transition, and the cancel must park rather than claim
    /// an exposure the commit is in the middle of finishing. Without this the
    /// suite pins only the commit side — dropping the lock from
    /// `cancel_in_flight` reopens the race with every other test still green.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_cancel_cannot_claim_while_a_commit_holds_the_result_lock() {
        let cam = connected_camera();
        cam.state.exposure_in_flight.store(true, Ordering::Release);
        let guard = cam.state.result_lock.lock();
        let canceller = {
            let cam = cam.clone();
            tokio::spawn(async move { cam.abort_exposure().await })
        };
        assert_parked(&cam.state.result_lock, &canceller, "cancel");
        assert!(
            cam.state.exposure_in_flight.load(Ordering::Acquire),
            "cancel took the in-flight claim while a commit held result_lock"
        );
        drop(guard);
        // Releasing lets it through, which also proves it was parked on the
        // lock rather than never scheduled.
        canceller.await.unwrap().unwrap();
        assert!(!cam.state.exposure_in_flight.load(Ordering::Acquire));
    }

    /// The third seam: a start must not take the claim while a cancel holds
    /// the lock either. `start_exposure` sets the in-flight flag and bumps the
    /// generation as two separate atomics, so a cancel landing between them
    /// would release the claim and bump the generation, and the start's own
    /// bump would then hand its task a generation matching the one it
    /// publishes under — a cancel that reported success while the exposure it
    /// cancelled went on to publish a frame.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_start_cannot_claim_while_a_cancel_holds_the_result_lock() {
        let cam = connected_camera();
        let guard = cam.state.result_lock.lock();
        let starter = {
            let cam = cam.clone();
            // Light=false: no network I/O, so the claim is the only contended
            // step.
            tokio::spawn(async move { cam.start_exposure(Duration::from_millis(1), false).await })
        };
        assert_parked(&cam.state.result_lock, &starter, "start");
        assert!(
            !cam.state.exposure_in_flight.load(Ordering::Acquire),
            "start took the in-flight claim while a cancel held result_lock"
        );
        drop(guard);
        starter.await.unwrap().unwrap();
        // Not `exposure_in_flight`: the exposure this started sleeps 1ms and
        // then clears that flag itself, so asserting on it here would race the
        // task. `last_exposure_start` is written by the claim and touched by
        // nothing afterwards, so it is the stable witness that the start got
        // through.
        assert!(cam.state.last_exposure_start.lock().is_some());
    }

    /// The fourth seam: C4's disconnect reset is the same write as a cancel's,
    /// so it serialises too. Otherwise a commit already past its generation
    /// check could republish the frame after the reset cleared it, and since a
    /// reconnect restores geometry only, the next session would open on the
    /// previous one's frame.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_disconnect_reset_cannot_run_while_a_commit_holds_the_result_lock() {
        let cam = connected_camera();
        *cam.state.last_image.lock() = Some(ExposureOutcome {
            width: 2,
            height: 2,
            planes: 1,
            data: vec![1, 2, 3, 4],
        });
        cam.state.image_ready.store(true, Ordering::Release);
        let guard = cam.state.result_lock.lock();
        let disconnect = {
            let cam = cam.clone();
            tokio::spawn(async move { cam.set_connected(false).await })
        };
        assert_parked(&cam.state.result_lock, &disconnect, "disconnect reset");
        assert!(
            cam.state.image_ready.load(Ordering::Acquire),
            "disconnect cleared the result state while a commit held result_lock"
        );
        drop(guard);
        disconnect.await.unwrap().unwrap();
        assert!(!cam.state.image_ready.load(Ordering::Acquire));
        assert!(cam.state.last_image.lock().is_none());
    }

    /// The seam between the two transitions rather than within one: a start's
    /// connected check runs before it takes `result_lock`, and a disconnect
    /// stores `connected = false` before it takes the lock. So a start can
    /// pass the check, park for the whole of C4's reset, and wake to claim a
    /// disconnected device — spawning an exposure the reset's generation bump
    /// already went past, which publishes into a dead session and is still
    /// readable in the next one, since a reconnect restores geometry only.
    ///
    /// Holding the lock and flipping `connected` underneath the parked start
    /// reproduces that ordering exactly.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_start_parked_on_the_lock_rechecks_connected_before_claiming() {
        let cam = connected_camera();
        let guard = cam.state.result_lock.lock();
        let starter = {
            let cam = cam.clone();
            tokio::spawn(async move { cam.start_exposure(Duration::from_millis(1), false).await })
        };
        assert_parked(&cam.state.result_lock, &starter, "start");
        // What the disconnect does before it queues behind this lock.
        cam.state.connected.store(false, Ordering::Release);
        drop(guard);
        let err = starter
            .await
            .unwrap()
            .expect_err("start claimed a disconnected device");
        assert_eq!(err.code, ASCOMErrorCode::NOT_CONNECTED);
        assert!(
            !cam.state.exposure_in_flight.load(Ordering::Acquire),
            "start took the claim after the disconnect"
        );
    }

    /// The cancel's half of the same seam, for symmetry with the start's: a
    /// cancel parked on the lock must also re-read `connected` rather than
    /// trust the check it took on the way in. Lower stakes than the start
    /// case — a stale check here yields a wrong return code, not an exposure
    /// running on a dead session — but it is the same class, and A4 is either
    /// exact or it is not.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_cancel_parked_on_the_lock_rechecks_connected() {
        let cam = connected_camera();
        let guard = cam.state.result_lock.lock();
        let canceller = {
            let cam = cam.clone();
            tokio::spawn(async move { cam.abort_exposure().await })
        };
        assert_parked(&cam.state.result_lock, &canceller, "cancel");
        cam.state.connected.store(false, Ordering::Release);
        drop(guard);
        let err = canceller
            .await
            .unwrap()
            .expect_err("cancel reported success on a disconnected camera");
        assert_eq!(err.code, ASCOMErrorCode::NOT_CONNECTED);
    }

    /// A4. The one thing a refusal can still mean once A2 makes an idle
    /// cancel succeed: there is no session to cancel in.
    #[tokio::test]
    async fn abort_stop_when_disconnected_return_not_connected() {
        let cam = fake_camera();
        let err = cam.abort_exposure().await.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::NOT_CONNECTED);
        let err = cam.stop_exposure().await.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::NOT_CONNECTED);
    }

    /// A1 holds beside A2: a cancel that finds a fetch in flight detaches it
    /// and clears the ready flag.
    #[tokio::test]
    async fn abort_when_in_flight_clears_ready_and_bumps_generation() {
        let cam = connected_camera();
        cam.state.exposure_in_flight.store(true, Ordering::Release);
        cam.state.image_ready.store(true, Ordering::Release);
        let before = cam.state.exposure_generation.load(Ordering::Acquire);
        cam.abort_exposure().await.unwrap();
        assert!(!cam.state.exposure_in_flight.load(Ordering::Acquire));
        assert!(!cam.state.image_ready.load(Ordering::Acquire));
        assert_eq!(
            cam.state.exposure_generation.load(Ordering::Acquire),
            before + 1
        );
    }

    #[tokio::test]
    async fn run_exposure_discards_outcome_when_generation_changed() {
        let cam = fake_camera();
        // Bump generation so the captured `gen=0` no longer matches.
        cam.state.exposure_generation.fetch_add(1, Ordering::AcqRel);
        cam.state.exposure_in_flight.store(true, Ordering::Release);
        // Light=false synthesises a zero frame without network I/O.
        run_exposure(Arc::clone(&cam.state), false, 0, FULL_FRAME, None).await;
        // image_ready stays false because the generation check
        // triggered an early return.
        assert!(!cam.state.image_ready.load(Ordering::Acquire));
        assert!(cam.state.last_image.lock().is_none());
        // exposure_in_flight is left untouched on cancellation
        // (Abort/Stop already cleared it from the caller side).
        assert!(cam.state.exposure_in_flight.load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn camera_state_reflects_in_flight_and_error() {
        let cam = connected_camera();
        assert_eq!(cam.camera_state().await.unwrap(), CameraState::Idle);
        cam.state.exposure_in_flight.store(true, Ordering::Release);
        assert_eq!(cam.camera_state().await.unwrap(), CameraState::Exposing);
        cam.state.exposure_in_flight.store(false, Ordering::Release);
        *cam.state.last_error.lock() = Some("boom".into());
        assert_eq!(cam.camera_state().await.unwrap(), CameraState::Error);
    }

    /// C5: outside a session these members have nothing to report. `Idle`,
    /// `ImageReady = false` and `PercentCompleted = 0` are answers about a
    /// camera that is there, and `INVALID_OPERATION` ("no exposure has started
    /// yet") speaks for a running session that has not exposed — neither is
    /// true of a device nobody is connected to. C4 has already cleared the
    /// stored values, so what this pins is the ASCOM shape, not a stale read.
    #[tokio::test]
    async fn the_exposure_state_surface_refuses_while_disconnected() {
        let cam = fake_camera();
        // State a previous session could have left behind; none of it is
        // reachable while the device is disconnected.
        cam.state.image_ready.store(true, Ordering::Release);
        *cam.state.last_exposure_start.lock() = Some(SystemTime::now());
        *cam.state.last_exposure_duration.lock() = Some(Duration::from_millis(500));
        assert_eq!(
            cam.camera_state().await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
        assert_eq!(
            cam.image_ready().await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
        assert_eq!(
            cam.percent_completed().await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
        assert_eq!(
            cam.last_exposure_start_time().await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
        assert_eq!(
            cam.last_exposure_duration().await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
        assert_eq!(
            cam.image_array().await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
    }

    /// C6. A write taken while disconnected is the worse half: it leaves a
    /// geometry behind whose owner is a session that has not started.
    #[tokio::test]
    async fn the_session_settings_surface_refuses_while_disconnected() {
        let cam = fake_camera();
        for code in [
            cam.bin_x().await.unwrap_err().code,
            cam.bin_y().await.unwrap_err().code,
            cam.num_x().await.unwrap_err().code,
            cam.num_y().await.unwrap_err().code,
            cam.start_x().await.unwrap_err().code,
            cam.start_y().await.unwrap_err().code,
            cam.set_bin_x(2).await.unwrap_err().code,
            cam.set_bin_y(2).await.unwrap_err().code,
            cam.set_num_x(320).await.unwrap_err().code,
            cam.set_num_y(240).await.unwrap_err().code,
            cam.set_start_x(8).await.unwrap_err().code,
            cam.set_start_y(8).await.unwrap_err().code,
            cam.set_gain(0).await.unwrap_err().code,
            cam.set_readout_mode(0).await.unwrap_err().code,
        ] {
            assert_eq!(code, ASCOMErrorCode::NOT_CONNECTED);
        }
        // The refusal is the connection's, not the value's: a setter that
        // rejected `INVALID_VALUE` first would pass the loop above for the
        // wrong reason.
        assert_eq!(
            cam.set_bin_x(99).await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
    }

    /// C6's other end: the settings a session did set do not outlive it. The
    /// connected check on the setters cannot be atomic with the disconnect, so
    /// a write can still win that race by a hair; the reset at the *start* of a
    /// connect is what makes such a write unreachable, rather than a setting
    /// the next session silently inherits.
    #[tokio::test]
    async fn a_connect_starts_from_the_configured_geometry() {
        let (cam, _scratch) = connected_camera_with_scratch();
        cam.set_bin_x(2).await.unwrap();
        cam.set_num_x(320).await.unwrap();
        cam.set_start_y(8).await.unwrap();
        cam.set_connected(false).await.unwrap();
        // Stands in for a setter that won the race against this disconnect.
        cam.state.start_x.store(64, Ordering::Release);
        cam.set_connected(true).await.unwrap();
        assert_eq!(cam.bin_x().await.unwrap(), 1);
        assert_eq!(cam.bin_y().await.unwrap(), 1);
        assert_eq!(cam.num_x().await.unwrap(), 640);
        assert_eq!(cam.num_y().await.unwrap(), 480);
        assert_eq!(cam.start_x().await.unwrap(), 0);
        assert_eq!(cam.start_y().await.unwrap(), 0);
    }

    /// A connect and a disconnect are one transition each, not two halves that
    /// can interleave. The connect below is redundant, so it skips C6's reset,
    /// and then parks in the endpoint probe — seconds of window on a slow link.
    /// Unserialised, the disconnect lands inside it and the parked connect
    /// commits `true` over the top: a session resumed on the previous one's
    /// geometry, which is the bug the reset exists to prevent. Serialised, the
    /// disconnect waits and wins, and the session that follows is a fresh one.
    #[tokio::test]
    async fn a_disconnect_cannot_land_inside_a_connect() {
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let client: Arc<dyn SurveyClient> = Arc::new(GatedSurveyClient {
            entered: Arc::clone(&entered),
            release: Arc::clone(&release),
        });
        let (cam, _scratch) = connecting_camera(client);
        cam.state.connected.store(true, Ordering::Release);
        cam.set_num_x(320).await.unwrap();

        let connecting = {
            let cam = cam.clone();
            tokio::spawn(async move { cam.set_connected(true).await })
        };
        entered.notified().await;
        let disconnecting = {
            let cam = cam.clone();
            tokio::spawn(async move { cam.set_connected(false).await })
        };
        release.notify_one();
        connecting.await.unwrap().unwrap();
        disconnecting.await.unwrap().unwrap();

        assert!(
            !cam.is_connected(),
            "the disconnect was overwritten by a connect that started before it"
        );
        // The gate is per-call, so the session that follows needs its own
        // permit (`notify_one` stores one, so arming it first is enough).
        release.notify_one();
        cam.set_connected(true).await.unwrap();
        assert_eq!(cam.num_x().await.unwrap(), 640);
    }

    /// P10: a disconnect returns the field to the optics' own, so a client
    /// that asked for a wide field and went away leaves no other client its
    /// frames; and the start of a connect does too, so a field write that won
    /// its race against a disconnect is not the next session's.
    #[tokio::test]
    async fn a_disconnect_and_a_connect_return_the_field_to_the_optics_own() {
        let (cam, _scratch) = connected_camera_with_scratch();
        *cam.state.field.lock() = Field::Width(0.5);
        cam.set_connected(false).await.unwrap();
        assert_eq!(*cam.state.field.lock(), Field::Optics);
        // Stands in for a field write that won the race against the
        // disconnect.
        *cam.state.field.lock() = Field::Width(0.5);
        cam.set_connected(true).await.unwrap();
        assert_eq!(*cam.state.field.lock(), Field::Optics);
    }

    /// The field, like the geometry, belongs to the running session: a client
    /// re-asserting `Connected = true` keeps it.
    #[tokio::test]
    async fn re_asserting_connected_keeps_the_running_sessions_field() {
        let (cam, _scratch) = connected_camera_with_scratch();
        *cam.state.field.lock() = Field::Width(0.5);
        cam.set_connected(true).await.unwrap();
        assert_eq!(*cam.state.field.lock(), Field::Width(0.5));
    }

    /// A client that records the size of each cutout it is asked for, and
    /// answers none.
    #[derive(Debug, Default)]
    struct RecordingSurveyClient {
        sizes: parking_lot::Mutex<Vec<(f64, f64)>>,
    }

    #[async_trait::async_trait]
    impl SurveyClient for RecordingSurveyClient {
        async fn health_check(&self) -> Result<(), SurveyError> {
            Ok(())
        }
        async fn fetch(&self, request: &SurveyRequest) -> Result<Vec<u8>, SurveyError> {
            self.sizes
                .lock()
                .push((request.size_x_deg, request.size_y_deg));
            Err(SurveyError::Http("recording: no cutout".into()))
        }
    }

    /// P11: the exposure takes the field in effect at its start. The field
    /// written right after `StartExposure` returns lands before the spawned
    /// task first runs (this runtime has one thread, and nothing yields in
    /// between), so a task that read the field itself would take the new one.
    #[tokio::test]
    async fn an_exposure_takes_the_field_in_effect_at_its_start() {
        let client = Arc::new(RecordingSurveyClient::default());
        let cam = SkySurveyCamera::new_static(
            fake_config(),
            Arc::clone(&client) as Arc<dyn SurveyClient>,
        );
        cam.state.connected.store(true, Ordering::Release);
        cam.start_exposure(Duration::from_micros(1), true)
            .await
            .unwrap();
        *cam.state.field.lock() = Field::Width(0.5);
        tokio::time::timeout(Duration::from_secs(5), async {
            while cam.state.exposure_in_flight.load(Ordering::Acquire) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the exposure ends");
        let sizes = client.sizes.lock().clone();
        let own = Field::Optics.size_deg(&fake_config().optics);
        assert_eq!(sizes, [own]);
    }

    /// The reset belongs to the false → true transition, not to every write of
    /// `Connected = true`: a client re-asserting the flag on a device it is
    /// already using (`ConformU` does) is a no-op, and resetting there would
    /// discard its geometry between the `NumX` it set and the `StartExposure`
    /// it was about to issue.
    #[tokio::test]
    async fn re_asserting_connected_leaves_the_running_sessions_geometry_alone() {
        let (cam, _scratch) = connected_camera_with_scratch();
        cam.set_bin_x(2).await.unwrap();
        cam.set_num_x(320).await.unwrap();
        cam.set_connected(true).await.unwrap();
        assert_eq!(cam.bin_x().await.unwrap(), 2);
        assert_eq!(cam.num_x().await.unwrap(), 320);
    }

    /// The other half of C6: with no hardware behind it, this service's fixed
    /// optics, sensor description and self-performed abort are its own
    /// knowledge and keep answering — the contract would otherwise be met by a
    /// driver that refused everything.
    #[tokio::test]
    async fn the_fixed_surface_still_answers_while_disconnected() {
        let cam = fake_camera();
        assert_eq!(cam.camera_x_size().await.unwrap(), 640);
        assert_eq!(cam.camera_y_size().await.unwrap(), 480);
        assert_eq!(cam.max_bin_x().await.unwrap(), MAX_BIN);
        assert_eq!(cam.max_adu().await.unwrap(), 65535);
        assert_eq!(cam.sensor_type().await.unwrap(), SensorType::Monochrome);
        assert_eq!(cam.gain().await.unwrap(), 0);
        assert_eq!(cam.readout_mode().await.unwrap(), 0);
        assert!(!cam.has_shutter().await.unwrap());
        assert!(cam.can_abort_exposure().await.unwrap());
        assert!(cam.can_stop_exposure().await.unwrap());
    }

    #[tokio::test]
    async fn percent_completed_is_binary() {
        let cam = connected_camera();
        assert_eq!(cam.percent_completed().await.unwrap(), 0);
        cam.state.image_ready.store(true, Ordering::Release);
        assert_eq!(cam.percent_completed().await.unwrap(), 100);
    }

    #[tokio::test]
    async fn readout_mode_only_accepts_zero() {
        let cam = connected_camera();
        assert_eq!(cam.readout_mode().await.unwrap(), 0);
        assert_eq!(cam.readout_modes().await.unwrap(), vec!["Default"]);
        cam.set_readout_mode(0).await.unwrap();
        let err = cam.set_readout_mode(1).await.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE);
    }

    #[tokio::test]
    async fn sensor_name_and_type_are_populated() {
        let cam = fake_camera();
        assert_eq!(cam.sensor_name().await.unwrap(), "SkyView Virtual Sensor");
        assert_eq!(cam.sensor_type().await.unwrap(), SensorType::Monochrome);
    }

    #[tokio::test]
    async fn a_colour_survey_makes_an_eight_bit_colour_sensor() {
        let mut config = fake_config();
        config.survey.backend = SurveyBackend::Hips2Fits;
        config.survey.color = true;
        let cam = SkySurveyCamera::new_static(config, Arc::new(StubSurveyClient));
        assert_eq!(cam.sensor_name().await.unwrap(), "hips2fits Virtual Sensor");
        assert_eq!(cam.sensor_type().await.unwrap(), SensorType::Color);
        assert_eq!(cam.max_adu().await.unwrap(), 255);
        assert!((cam.full_well_capacity().await.unwrap() - 255.0).abs() < 1e-12);
    }

    #[tokio::test]
    async fn gain_reports_single_fixed_value() {
        let cam = connected_camera();
        assert_eq!(cam.gain().await.unwrap(), 0);
        assert_eq!(cam.gain_min().await.unwrap(), 0);
        assert_eq!(cam.gain_max().await.unwrap(), 0);
        cam.set_gain(0).await.unwrap();
        let err = cam.set_gain(5).await.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE);
    }

    #[tokio::test]
    async fn full_well_and_electrons_per_adu() {
        let cam = fake_camera();
        assert!((cam.electrons_per_adu().await.unwrap() - 1.0).abs() < 1e-12);
        assert!((cam.full_well_capacity().await.unwrap() - 65535.0).abs() < 1e-12);
    }

    #[tokio::test]
    async fn setters_accept_out_of_range_values() {
        // ASCOM convention: NumX/NumY/StartX/StartY setters always
        // accept; geometry validation happens at StartExposure.
        let cam = connected_camera();
        cam.set_num_x(99_999).await.unwrap();
        cam.set_num_y(99_999).await.unwrap();
        cam.set_start_x(99_999).await.unwrap();
        cam.set_start_y(99_999).await.unwrap();
        assert_eq!(cam.num_x().await.unwrap(), 99_999);
        assert_eq!(cam.start_x().await.unwrap(), 99_999);
    }

    #[tokio::test]
    async fn start_exposure_rejects_zero_num() {
        let cam = fake_camera();
        cam.state.connected.store(true, Ordering::Release);
        cam.set_num_x(0).await.unwrap();
        let err = cam
            .start_exposure(Duration::from_millis(1), true)
            .await
            .unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE);
    }

    #[tokio::test]
    async fn start_exposure_rejects_oversized_subframe() {
        let cam = fake_camera();
        cam.state.connected.store(true, Ordering::Release);
        // Sensor is 640×480; 700×100 overflows X.
        cam.set_num_x(700).await.unwrap();
        cam.set_num_y(100).await.unwrap();
        let err = cam
            .start_exposure(Duration::from_millis(1), true)
            .await
            .unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE);
    }

    /// The exposure is bounded by what `StartExposure` validated, not by what
    /// the device happens to say when the task gets around to reading it. The
    /// setters take no lock and refuse nothing mid-exposure, so a `NumX`
    /// written a moment after `StartExposure` returned would otherwise reach
    /// the task and be used without ever passing E4/E5.
    ///
    /// Driven at the task rather than through `StartExposure` on purpose: the
    /// task reads its geometry before the simulated exposure sleep, so a
    /// setter racing it from a test would land on either side by luck and the
    /// test would prove nothing. Handing the task one geometry while the
    /// device holds another is the same question asked deterministically.
    #[tokio::test]
    async fn the_task_exposes_the_geometry_it_was_given_not_the_devices() {
        let cam = connected_camera();
        cam.state.exposure_in_flight.store(true, Ordering::Release);
        let gen = cam.state.exposure_generation.load(Ordering::Acquire);
        // A setter that landed after this exposure was validated.
        cam.state.num_x.store(100, Ordering::Release);
        cam.state.num_y.store(120, Ordering::Release);
        run_exposure(Arc::clone(&cam.state), false, gen, FULL_FRAME, None).await;
        let img = cam.state.last_image.lock();
        let outcome = img.as_ref().unwrap();
        assert_eq!(
            (outcome.width, outcome.height),
            (640, 480),
            "the exposure used the device's current geometry instead of the \
             geometry it was validated against"
        );
    }

    #[tokio::test]
    async fn run_exposure_publishes_zero_frame_on_light_false_when_uncancelled() {
        let cam = fake_camera();
        cam.state.exposure_in_flight.store(true, Ordering::Release);
        let gen = cam.state.exposure_generation.load(Ordering::Acquire);
        run_exposure(Arc::clone(&cam.state), false, gen, FULL_FRAME, None).await;
        assert!(cam.state.image_ready.load(Ordering::Acquire));
        let img = cam.state.last_image.lock();
        let outcome = img.as_ref().unwrap();
        // `FULL_FRAME` is the whole 640x480 sensor.
        assert_eq!(outcome.width, 640);
        assert_eq!(outcome.height, 480);
        assert!(outcome.data.iter().all(|v| *v == 0));
        assert!(!cam.state.exposure_in_flight.load(Ordering::Acquire));
    }
}
