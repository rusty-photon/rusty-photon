//! `QhyCameraDevice` — the ASCOM `Device` + `Camera` implementation over the
//! [`CameraHandle`](crate::backend::CameraHandle) seam.
//!
//! Behaviour is ported from the author's standalone `qhyccd-alpaca` driver and
//! re-expressed against rusty-photon conventions, with these deliberate
//! divergences (see `docs/services/qhy-camera.md`):
//! - **`MaxADU`** = `2^transfer_bits - 1` (65535 for the 16-bit container we set at
//!   connect), from `GetQHYCCDChipInfo`'s reported bit depth — *not*
//!   `2^OutputDataActualBits - 1`. The SDK left-shifts each raw sensor reading to
//!   fill the container (12-bit IMX290 → values up to 0xFFF0, 14-bit IMX178 →
//!   0xFFFC; SDK manual §14), so the container max is what a client receives;
//!   `OutputDataActualBits` is the sensor ADC depth (and is 0 on the QHY5III715C).
//! - **ROI validation** rejects a zero or out-of-bounds sub-frame via
//!   `StartX + NumX > CameraXSize / BinX` (contract R2), not the reference's
//!   `StartX > NumX`.
//! - **Dark frames** are taken on every model, where the reference refuses
//!   them (E4): a camera with no mechanical shutter ignores `Light`, as ASCOM
//!   requires, and one with a shutter has it closed for the dark through
//!   `ControlQHYCCDShutter`.
//! - A real **`Error` `CameraState`** (E9) when a mid-exposure SDK call fails.
//! - **`PercentCompleted`** is percent *done*, clamped, 100 when idle and 0 in
//!   the `Error` state (E6).
//!
//! Every SDK call runs on `spawn_blocking` — the exposure ones inside a detached
//! task, the rest through [`QhyCameraDevice::on_handle`] — so a USB round-trip
//! never stalls a Tokio worker. A generation counter lets abort/disconnect
//! invalidate a late-completing capture task.

use std::num::{NonZeroU32, NonZeroU64};
use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use ascom_alpaca::api::camera::{CameraState, ImageArray, SensorType};
use ascom_alpaca::api::{Camera, Device};
use ascom_alpaca::{ASCOMError, ASCOMErrorCode, ASCOMResult, SetupRequest, SetupResponse};
use parking_lot::Mutex;
use qhyccd_rs::{BayerPattern, CCDChipArea, ControlType, MechanicalShutter};
use rusty_photon_camera_core::{
    self as camera_core, unbinned, Alignment, PixelDepth, Roi, UnbinnedRoi,
};
use rusty_photon_setup::SetupPages;
use tracing::{debug, warn, Instrument};

use crate::backend::{BackendError, CameraHandle, ImageData, Verdict};
use crate::config::DeviceOverride;
use crate::setup::QhyCameraDriver;

/// 0x500 — driver-specific catch-all for an asynchronous operation that
/// failed, surfaced lazily: a capture's via `image_array`, a wheel move's via
/// the wheel's `Position` (FW8).
pub(crate) const UNSPECIFIED_ERROR: ASCOMErrorCode = ASCOMErrorCode::new_for_driver(0);

/// How long an abort/disconnect waits for the capture task to leave the SDK.
/// Sized for a readout, not an exposure: the task's wait for the exposure to
/// elapse is cancellable, so the only uninterruptible stretch is
/// `GetQHYCCDSingleFrame` itself (a full-frame single-frame readout, about
/// 2.5 s on the QHY178M, GO2). Reaching this deadline means the SDK is genuinely stuck, and
/// the caller then declines to close the handle rather than close it unsafely.
///
/// For a disconnect it is the budget for the *whole* attempt rather than for one
/// drain, since a disconnect may have to drain more than one capture — see
/// [`QhyCameraDevice::seize_device`].
const CAPTURE_DRAIN_TIMEOUT: Duration = Duration::from_secs(30);

/// Longest a single wait between `GetQHYCCDExposureRemaining` polls. Bounds how
/// stale the camera-side confirmation can get without making a long exposure
/// chatter over USB — a cancel does not wait for it, since the capture's own
/// cancel channel wakes the sleep immediately.
const EXPOSURE_POLL_INTERVAL: Duration = Duration::from_millis(200);

/// How long the capture task keeps asking the camera whether the exposure is
/// over before entering the readout anyway: a camera that never reports 0 must
/// not strand the frame forever.
const EXPOSURE_CONFIRM_TIMEOUT: Duration = Duration::from_secs(5);

/// The [`DeviceState::bin`] value that means *no handshake has published a bin
/// yet*. Zero is not a binning mode any camera offers, so it cannot be mistaken
/// for one, and every reader either answers `VALUE_NOT_SET` for it or runs only
/// after the bin list it validates against has been published.
const BIN_UNPUBLISHED: u8 = 0;

/// Per-device runtime state: caches populated at connect plus the exposure state
/// machine. Atomics for the hot/simple flags; `parking_lot::Mutex` for the
/// `Option<…>` caches and the captured image. Locks are never held across an
/// `await`, except [`DeviceState::control_lock`], which exists to be.
#[derive(Debug)]
struct DeviceState {
    /// The symmetric bin the next exposure arms (B1): the 1 a connect handshake
    /// or a readout-mode change normalizes the camera to, then whatever a
    /// client last set. It reaches the camera only when `StartExposure` pushes
    /// it, so between exposures the camera can still be at the last frame's
    /// bin. [`BIN_UNPUBLISHED`] until a handshake has stored its 1.
    bin: AtomicU8,
    /// Which session the caches below belong to, bumped by
    /// [`Self::clear_handshake_caches`] as each connect starts.
    ///
    /// A request reads it before it hops off the executor and checks it again
    /// before it commits, because the two can be a whole session apart. It is
    /// stored *after* the caches it stands for are cleared, so that reading it
    /// is a promise about them — see [`Self::clear_handshake_caches`].
    /// [`QhyCameraDevice::on_handle`] rewrites a *failed* SDK call on a closed
    /// handle into `NOT_CONNECTED`, but one that succeeded just before the close
    /// answers for itself — and its continuation then writes into caches a later
    /// connect has already republished, naming a bin or a geometry the camera is
    /// no longer in.
    connection_generation: AtomicU64,
    /// Held while a session's caches are cleared and while a request commits
    /// into them, so the session check and the write it guards cannot be split
    /// by a connect landing between the two. A connect's *publishing* half needs
    /// no such guard: it has already bumped the generation, so anything from the
    /// session before it is refused rather than raced.
    ///
    /// Every write to a cache a handshake publishes goes through it, in the
    /// session that read the values being written — that is the whole rule, and
    /// a setter left outside it is a way for a session that has ended to reach
    /// into the one that replaced it.
    ///
    /// **Lock order:** outermost of the synchronous locks — taken before
    /// [`Self::valid_bins`], [`Self::ccd_info`], [`Self::intended_roi`],
    /// [`Self::gain`], [`Self::offset`], [`Self::result_lock`] and
    /// [`Self::in_flight_capture`], never after. A readout-mode change commits
    /// under it while holding [`Self::control_lock`]. Nothing awaits while it
    /// is held.
    cache_commit_lock: Mutex<()>,
    valid_bins: Mutex<Vec<u8>>,
    ccd_info: Mutex<Option<CachedCcdInfo>>,
    /// Intended ROI in *unbinned* sensor pixels (B3): the region the client
    /// asked for, which a bin change does not rewrite. The binned members
    /// ASCOM exposes are a view of it at the bin in force.
    intended_roi: Mutex<Option<UnbinnedRoi>>,
    exposure_range_us: Mutex<Option<(f64, f64, f64)>>,
    /// The gain range in ASCOM's own width, converted once per mode (see
    /// [`cache_control`]), and beside it the gain the next exposure arms
    /// (GO1/GO2). `None` until a connect has asked; see [`CachedControl`] for
    /// the two answers it can then hold.
    ///
    /// One cell, so a value is always checked against the range it is stored
    /// beside: written only under [`Self::cache_commit_lock`], by a publish, a
    /// withdrawal and a client's set alike.
    gain: Mutex<Option<CachedControl>>,
    /// The offset, on the same terms as [`DeviceState::gain`].
    offset: Mutex<Option<CachedControl>>,
    /// The SDK's named readout modes (RM1), read once per connect. `None` until
    /// a connect's handshake has read them (C6). A mode change that fails
    /// part-way leaves it standing (RM3): no mode changes it, and it is what a
    /// client recovers by selecting from.
    readout_modes: Mutex<Option<Vec<String>>>,
    /// The readout mode the camera was last switched into — 0 once a connect has
    /// selected it. `None` before that, and after a mode change that failed
    /// part-way (RM3), when the camera may be in either mode or in neither.
    readout_mode: Mutex<Option<u32>>,
    /// The cooler's lock. Held by a readout-mode change from its read of the
    /// engaged cooler's target until the new mode is published, and for their
    /// whole length by the `CoolerOn` and `SetCCDTemperature` writes. Each of
    /// those therefore lands wholly before a mode change or wholly after it —
    /// never between the switch's read of the target and its re-assertion after
    /// the init, where a switch-off would be undone, an engagement stopped by
    /// the init, or a new target overwritten by the old one (RM4). A connect
    /// holds it too, from before its open until its caches are live (C6): its
    /// handshake runs the same `InitQHYCCD`, so a cooler write landing inside
    /// it would be undone with nothing to put it back.
    ///
    /// Gain and offset take no part in it: their members read and write
    /// [`Self::gain`] and [`Self::offset`], never the SDK, and a set is ordered
    /// against a mode change by [`Self::cache_commit_lock`], which the change
    /// publishes the new mode's bounds under (GO2).
    ///
    /// Async because it is held across SDK hops; a connect, which runs on the
    /// blocking pool, takes it with `blocking_lock`. **Lock order:** a mode
    /// change and a connect both take it after the connection's lifecycle lock
    /// and the device claim, and take [`Self::cache_commit_lock`] inside it for
    /// their commit, never the other way round; nothing holding it takes the
    /// lifecycle lock or claims the device.
    control_lock: tokio::sync::Mutex<()>,
    target_temperature: Mutex<Option<f64>>,
    /// Tracked independently of the SDK's `CurPWM` readback: neither real
    /// hardware nor the simulation backend updates `CurPWM` synchronously
    /// when `ControlType::Cooler` (auto-regulation) is (re-)asserted, and a
    /// settled regulation loop can legitimately read back 0% PWM while still
    /// engaged.
    cooler_engaged: AtomicBool,
    /// The session in which a client last engaged the cooler, or 0 once one
    /// switched it off (sessions start at 1). `cooler_engaged` outlives a
    /// reconnect, as `CoolerOn` is the last command given; a readout-mode
    /// change re-asserts only a cooler engaged in *its own* session, so it never
    /// switches on a TEC for a command given to a session that has ended (RM4).
    cooler_session: AtomicU64,

    /// The in-flight capture's own cancel channel ([`CaptureCancel`]) and,
    /// because `Some` here *is* the in-flight claim, the single answer to
    /// "does something own this device?" ([`DeviceState::exposure_in_flight`]).
    ///
    /// `start_exposure` installs a claim and hands the same `Arc` to the
    /// capture task; `cancel_exposure` signals whichever claim it finds and
    /// then installs one of its own for the SDK cancel; `disconnect` holds one
    /// across the close, so nothing can enter the SDK while the handle is being
    /// freed; and the two geometry writes — a connect's handshake and a
    /// readout-mode change — each hold one across the writes that reconfigure
    /// the camera (C6, B4). Only the installer ever takes a claim back, and only if it is
    /// still the installed one, so the `Arc`'s identity is the ownership token:
    /// while a claim is installed, its owner — and only its owner — may be
    /// inside the SDK or closing the handle.
    ///
    /// Claim and cancel channel are deliberately one piece of state rather
    /// than an `AtomicBool` claim beside a handle-wide cancel flag. Held apart
    /// they can disagree for as long as it takes `start_exposure` to reach the
    /// flag after taking the claim, and an abort arriving in that window finds
    /// a device that reports itself exposing and a flag the new exposure is
    /// about to clear — an abort erased before any capture could observe it.
    ///
    /// **Lock order:** innermost, and only ever *mutated* under
    /// [`Self::result_lock`] (`start_exposure`, `cancel_exposure`,
    /// `run_exposure`, `reset_exposure_state`), which is what makes every
    /// generation bump and every claim change one ordered sequence. Reads take
    /// this lock alone. No lock at all is acquired while it is held.
    in_flight_capture: Mutex<Option<Arc<CaptureCancel>>>,
    image_ready: AtomicBool,
    /// Bumped on each start / abort / disconnect so a late-completing capture
    /// task can tell it has been superseded and discard its result.
    exposure_generation: AtomicU64,
    /// The in-flight capture's requested exposure length, and the flag
    /// `percent_completed` uses to decide whether there is a capture to ask the
    /// SDK about: non-zero **only** while a capture's own claim is installed.
    /// A non-capture owner (an abort's SDK cancel, a disconnect's close) clears
    /// it as it takes the device, so a `PercentCompleted` poll cannot send a
    /// `GetQHYCCDExposureRemaining` into the SDK alongside a cancel — or into a
    /// handle being closed underneath it.
    expected_duration_us: AtomicU64,
    last_exposure_start_time: Mutex<Option<SystemTime>>,
    last_exposure_duration: Mutex<Option<Duration>>,
    last_image: Mutex<Option<ImageArray>>,
    /// Set on a mid-exposure SDK failure → `CameraState::Error` (E9).
    last_error: Mutex<Option<String>>,
    /// Serializes the capture task's "check generation + commit result" against
    /// `cancel_exposure`'s "bump generation + clear `image_ready`", so an abort
    /// landing at the wrong instant can't leave a stale `ImageReady = true`.
    ///
    /// It covers every *transition* of the exposure state machine, not just
    /// those two: the generation is bumped and [`Self::in_flight_capture`] is
    /// installed or taken only while this is held. That is what lets an abort
    /// read the claim and bump the generation knowing no start, drain or
    /// reconnect can slip between the two — otherwise a successor exposure can
    /// install itself in that gap and have its frame discarded by a bump meant
    /// for its predecessor.
    ///
    /// **Lock order:** this one first, then [`Self::in_flight_capture`] —
    /// never the reverse.
    result_lock: Mutex<()>,
    /// Notified the instant a claim leaves [`Self::in_flight_capture`], by
    /// whichever of the capture task, an abort or a failed start put it there.
    /// Lets an abort or a disconnect (and tests) await the drain on a deadline
    /// via `tokio::time::timeout` instead of a polling sleep loop, which can
    /// stall under scheduler pressure.
    exposure_drained: tokio::sync::Notify,
}

/// What a connect was able to find out about a gain-like control: its range,
/// and the value the next exposure arms (GO1/GO2).
///
/// The cell holding one is `None` until a connect's handshake has asked, which
/// is a different answer from either of these: a control nothing has asked
/// about yet is `VALUE_NOT_SET` (C6), not a control the camera does not have.
/// A client told `NOT_IMPLEMENTED` has been told a capability is absent, and may
/// never ask again.
#[derive(Debug, Clone, Copy)]
enum CachedControl {
    /// The control is there and its bounds have an `i32` spelling. `value` is
    /// what `StartExposure` sends: the camera's own reading when a connect
    /// cached the bounds, or the value a readout-mode change carried over (else
    /// that change's reading), then whatever a client last set. `None` while
    /// nothing armable is known — the reading failed, had no `i32` spelling, or
    /// lay outside `[min, max]` — and then nothing is sent until a client sets
    /// one.
    Advertised {
        min: i32,
        max: i32,
        value: Option<i32>,
    },
    /// The connect asked and the answer was no: the model lacks the control, or
    /// its range has no `i32` spelling.
    Unavailable,
}

impl CachedControl {
    /// The value an exposure sends for this control, if there is one to send.
    const fn armed(self) -> Option<i32> {
        match self {
            Self::Advertised { value, .. } => value,
            Self::Unavailable => None,
        }
    }
}

/// The gain and offset one exposure sends the camera (GO2), each `None` for a
/// control it leaves alone. Read together, under the lock their setters store
/// under, so they are one moment's values.
#[derive(Debug, Clone, Copy, Default)]
struct ArmedControls {
    gain: Option<i32>,
    offset: Option<i32>,
}

/// Cached sensor geometry for the active readout mode: the pixel size and
/// depth the SDK reports with the chip (`GetQHYCCDChipInfo`), and `effective`,
/// the part of the chip the SDK will read out (`GetQHYCCDEffectiveArea` at
/// bin 1, in chip coordinates). All of it belongs to the mode, and all of it is
/// read again when the mode changes (RM1). The chip's own extent is used once,
/// to arm the whole chip before the effective area is read
/// ([`normalize_geometry`]), and not kept: nothing a client asks for is sized
/// by it (G1).
///
/// The effective area is the sensor as far as a client is concerned: its
/// origin is what a client's `StartX`/`StartY` is offset from when the ROI
/// is pushed to the SDK, and its extents are what
/// [`reported_sensor`] reduces into `CameraXSize`/`CameraYSize`, the size
/// a client reads and the bound a ROI is checked against (R2/R4). A QHY600M
/// reports a 9600x6422 chip beside a 9576x6388 effective area starting at
/// column 24 — a client told the chip size would be allowed to ask for 24
/// columns that are not there — and this driver reports 9576x6384 of that
/// area, the largest frame it divides into even extents at every bin.
#[derive(Debug, Clone, Copy)]
struct CachedCcdInfo {
    pixel_width: f64,
    pixel_height: f64,
    bits_per_pixel: u32,
    effective: CCDChipArea,
    /// `CameraXSize`/`CameraYSize`: the effective extents as [`reported_sensor`]
    /// reduces them (R4), computed once here rather than at each read.
    ///
    /// It lives beside the area it comes from because the two must be answered
    /// from one snapshot. Deriving it at read time needs the bin list as well,
    /// and the two caches are published separately while a handshake runs —
    /// a reader that caught the geometry alive beside a bin list not yet
    /// written would be told the *unreduced* extent, which is the one size R4
    /// exists to keep a client from asking for.
    reported: (u32, u32),
}

impl DeviceState {
    fn new() -> Self {
        Self {
            bin: AtomicU8::new(BIN_UNPUBLISHED),
            connection_generation: AtomicU64::new(0),
            cache_commit_lock: Mutex::new(()),
            valid_bins: Mutex::new(Vec::new()),
            ccd_info: Mutex::new(None),
            intended_roi: Mutex::new(None),
            exposure_range_us: Mutex::new(None),
            gain: Mutex::new(None),
            offset: Mutex::new(None),
            readout_modes: Mutex::new(None),
            readout_mode: Mutex::new(None),
            control_lock: tokio::sync::Mutex::new(()),
            target_temperature: Mutex::new(None),
            cooler_engaged: AtomicBool::new(false),
            cooler_session: AtomicU64::new(0),
            in_flight_capture: Mutex::new(None),
            image_ready: AtomicBool::new(false),
            exposure_generation: AtomicU64::new(0),
            expected_duration_us: AtomicU64::new(0),
            last_exposure_start_time: Mutex::new(None),
            last_exposure_duration: Mutex::new(None),
            last_image: Mutex::new(None),
            last_error: Mutex::new(None),
            result_lock: Mutex::new(()),
            exposure_drained: tokio::sync::Notify::new(),
        }
    }

    /// Reset the exposure state machine to a clean idle state. Called from
    /// [`Self::begin_session`], so a stale `Error` / `ImageReady` / image from a
    /// previous session does not survive a reconnect (C3) — nor outlive the open
    /// into the handshake window (C6).
    fn reset_exposure_state(&self) {
        let _guard = self.result_lock.lock();
        self.exposure_generation.fetch_add(1, Ordering::AcqRel);
        // The in-flight claim is left alone. The one caller is a connect, which
        // has taken the device before its session begins (C6), so the claim
        // installed now is that connect's own, and no capture from the session
        // before can still be inside the SDK: the connect would have been
        // refused rather than reach here.
        self.image_ready.store(false, Ordering::Release);
        self.expected_duration_us.store(0, Ordering::Release);
        *self.last_image.lock() = None;
        *self.last_error.lock() = None;
        *self.last_exposure_start_time.lock() = None;
        *self.last_exposure_duration.lock() = None;
    }

    /// Start a session: drop everything [`QhyCameraDevice::open_handshake`]
    /// republishes *and* everything the exposure state machine carries, then
    /// publish the new session number — all as one step, because that number is
    /// a promise about the lot. Split in two, a reader could catch the caches
    /// emptied beside a previous session's `Error` or `ImageReady`.
    ///
    /// `handle.open()` is what makes `ensure_connected` succeed, and it returns
    /// while the handshake behind it — a dozen SDK calls, `InitQHYCCD` among
    /// them — is still running. Every request arriving in that window is
    /// answered from these caches, and a bin list left standing from a previous
    /// session is the one `set_bin_x` validates against: a bin accepted there
    /// is answered `Ok` and then overwritten by the handshake's own `bin = 1`,
    /// and the client is told it has a bin it does not. Emptied first, the window
    /// answers the way a first connect does — an unsupported bin, and
    /// `VALUE_NOT_SET` for geometry nothing has read yet.
    ///
    /// Exactly the set the handshake writes, so the two cannot drift apart:
    /// what is cleared here is republished there — the mode's caches through
    /// the same [`Self::withdraw_mode_caches`] a failed mode change uses, and
    /// the mode list beside them. A cache neither touches — the cooler setpoint
    /// a client asked for — is not a connect's to forget.
    fn begin_session(&self) -> u64 {
        let commit = self.cache_commit_lock.lock();
        self.withdraw_mode_caches();
        *self.readout_modes.lock() = None;
        // Inside the same section (C3): a stale `Error`, `ImageReady` or frame is
        // no more this session's than the geometry beside it. Lock order holds —
        // this one, then `result_lock`, then `in_flight_capture`.
        self.reset_exposure_state();
        // **The generation goes last**, and that ordering is the whole
        // mechanism. A request reads it without this lock, before the caches it
        // then reads, and what it needs to be able to conclude is: *the session
        // I read is the session those caches belong to*. Bumped first, the new
        // number would be readable beside caches not yet emptied — a request
        // could take the ended session's geometry, pass `ensure_session` because
        // it had read the number that outlived it, and arm that geometry on the
        // reopened handle. Bumped last, a reader that sees the new number has
        // synchronized with this release and so sees the clear as well, and one
        // that saw the old number is refused at commit.
        let session = self
            .connection_generation
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1);
        drop(commit);
        session
    }

    /// Withdraw everything a readout mode decides. A connect does it before it
    /// opens (C6), and a mode change that failed part-way does it because the
    /// camera is no longer in the configuration these describe (RM3).
    ///
    /// The two caches that gate what a request may act on go first — the bin,
    /// which `validated_geometry` requires before it will arm anything, and the
    /// bin list `set_bin_x` validates against — the mirror of [`Self::publish_mode`],
    /// which writes them last. The mode list is not among them: no mode changes
    /// it. A client's gain and offset go with the bounds they were checked
    /// against, as its bin and sub-frame go with the geometry. Call it holding
    /// [`Self::cache_commit_lock`].
    fn withdraw_mode_caches(&self) {
        self.bin.store(BIN_UNPUBLISHED, Ordering::Release);
        self.valid_bins.lock().clear();
        *self.readout_mode.lock() = None;
        *self.ccd_info.lock() = None;
        *self.intended_roi.lock() = None;
        *self.exposure_range_us.lock() = None;
        *self.gain.lock() = None;
        *self.offset.lock() = None;
    }

    /// Make `readings` live as the caches of readout `mode`, in one section —
    /// a connect publishing mode 0 (C6) and a mode change publishing the mode it
    /// switched to (RM1) alike. Call it holding [`Self::cache_commit_lock`], in
    /// the session the readings were taken in, over caches that have been
    /// withdrawn: [`Self::begin_session`] empties them for a connect, and a mode
    /// change withdraws the previous mode's first.
    ///
    /// Readers take no lock, so the order within this section is load-bearing
    /// even though the section is one critical region to every writer. The two
    /// caches that *gate* what a request may act on go last: the bin, which
    /// `validated_geometry` requires before it will arm anything, and the bin
    /// list `set_bin_x` validates against. Everything published ahead of them is
    /// read-only and already correct, so the widest a reader's view can be split
    /// is one property answering while another says `VALUE_NOT_SET` — never a
    /// request acting on half a mode.
    ///
    /// The reduced size travels *inside* the geometry snapshot, so a reader can
    /// never pair a live geometry with a bin list that has not been written yet
    /// and be told the unreduced extent (R4).
    ///
    /// `carried` is the gain and offset armed when a mode change committed — a
    /// client's, or an earlier seed — kept where the new mode's bounds admit
    /// them (RM4); a connect carries nothing, and seeds both from the camera's
    /// readings (GO1).
    fn publish_mode(&self, readings: ModeReadings, mode: u32, carried: ArmedControls) {
        let ModeReadings {
            ccd,
            exposure,
            gain,
            offset,
            bins,
        } = readings;
        let (width, height) = ccd.reported;
        *self.ccd_info.lock() = Some(ccd);
        *self.intended_roi.lock() = Some(UnbinnedRoi::full_frame(width, height));
        *self.exposure_range_us.lock() = Some(exposure);
        cache_control(&self.gain, "gain", gain, carried.gain);
        cache_control(&self.offset, "offset", offset, carried.offset);
        *self.readout_mode.lock() = Some(mode);
        self.bin.store(1, Ordering::Release);
        *self.valid_bins.lock() = bins;
    }

    /// The gain and offset an exposure would send now (GO2). Call it holding
    /// [`Self::cache_commit_lock`], so the two are one moment's values — and,
    /// in [`QhyCameraDevice::arm_and_launch`], the same moment's as the
    /// geometry read beside them.
    fn armed_controls(&self) -> ArmedControls {
        ArmedControls {
            gain: (*self.gain.lock()).and_then(CachedControl::armed),
            offset: (*self.offset.lock()).and_then(CachedControl::armed),
        }
    }

    /// End `session`, if it is still the running one, so a request that read it
    /// before a close cannot commit into the caches that close left standing.
    ///
    /// A disconnect deliberately clears nothing — one that cannot take the
    /// device leaves it logically connected (C3), and blanking a live session's
    /// geometry is the failure this mechanism exists to prevent — so this is
    /// called only by a disconnect that reached the close, whether or not the
    /// SDK call inside it succeeded. Without it a cache-only write, which has no
    /// SDK call to fail on, would report success for a device that has gone.
    ///
    /// Compared rather than bumped blind, because the close it follows is
    /// awaited and a connect can open a new session in the interval after it
    /// returns. Ending *that* session would leave the handle open with a
    /// handshake refused permission to publish into it — a camera reporting
    /// itself connected, answering nothing, and out of reach of another connect,
    /// which short-circuits on the open handle.
    fn end_session(&self, session: u64) {
        let commit = self.cache_commit_lock.lock();
        let _ = self.connection_generation.compare_exchange(
            session,
            session.wrapping_add(1),
            Ordering::AcqRel,
            Ordering::Acquire,
        );
        drop(commit);
    }

    /// The session a request is being made in, read before it hops off the
    /// executor and handed back to [`Self::ensure_session`] before it commits.
    fn session(&self) -> u64 {
        self.connection_generation.load(Ordering::Acquire)
    }

    /// `NOT_CONNECTED` once a newer session has begun: a request made in a
    /// session that has since ended has no caches of its own left to write to,
    /// and the ones there now belong to a camera it never talked to.
    ///
    /// Call it holding [`Self::cache_commit_lock`] — that is what keeps a
    /// connect from landing between this check and the write it guards.
    fn ensure_session(&self, session: u64) -> ASCOMResult<()> {
        if self.is_session(session) {
            return Ok(());
        }
        debug!("request outlived the session it was made in; its cache update is discarded");
        Err(ASCOMError::NOT_CONNECTED)
    }

    /// Whether `session` is still the running one, asked without the reproach
    /// [`Self::ensure_session`] logs — for a caller deciding what it still owns
    /// rather than whether it may commit.
    fn is_session(&self, session: u64) -> bool {
        self.connection_generation.load(Ordering::Acquire) == session
    }

    /// Whether a capture (or an abort's SDK cancel) currently owns the device.
    ///
    /// One read of [`DeviceState::in_flight_capture`], which holds the claim
    /// and the capture's cancel channel as a single fact. A `parking_lot` lock
    /// rather than an atomic load: uncontended it costs tens of nanoseconds,
    /// which is nothing at `CameraState` polling rates, and it buys a claim
    /// that cannot disagree with the capture it stands for.
    fn exposure_in_flight(&self) -> bool {
        self.in_flight_capture.lock().is_some()
    }

    /// The claim of whatever owns the device now, if anything does: what a
    /// busy refusal names (E2).
    fn holder(&self) -> Option<Arc<CaptureCancel>> {
        self.in_flight_capture.lock().clone()
    }

    /// Give the device back, but only if `claim` is still the installed one.
    /// Nothing takes a claim from its owner ([`Self::reset_exposure_state`]
    /// leaves it alone); the check is what keeps that true rather than
    /// assuming it, since taking another owner's claim would declare a
    /// genuinely running exposure finished and let a second capture into the
    /// SDK beside it.
    fn release_claim(&self, claim: &Arc<CaptureCancel>) {
        {
            let _guard = self.result_lock.lock();
            let mut slot = self.in_flight_capture.lock();
            if slot
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, claim))
            {
                *slot = None;
            }
        }
        self.exposure_drained.notify_waiters();
    }
}

/// Why [`QhyCameraDevice::seize_device`] could not take the device.
///
/// Reported apart because they ask different things of an operator: an SDK that
/// never came back usually means the camera needs a power cycle, while losing
/// the device to fresh exposures means the disconnect itself is fine and simply
/// needs retrying once the client stops starting them.
#[derive(Debug, Clone, Copy)]
enum SeizeFailure {
    /// A capture never left the SDK within the deadline.
    StuckInSdk,
    /// Every time the device came free, a new capture claimed it first.
    OutRaced,
}

impl SeizeFailure {
    /// What the client is told. The handle stays open either way.
    const fn message(self) -> &'static str {
        match self {
            Self::StuckInSdk => {
                "an exposure is still inside the SDK; the handle cannot be closed safely"
            }
            Self::OutRaced => {
                "new exposures kept claiming the device; the handle was left open rather \
                 than closed underneath one"
            }
        }
    }
}

/// The refusal of a `StartExposure` while `holder` owns the device (E2). It
/// names the owner and how long it has held the device, so the client, and
/// the log of the refusal, can tell its own exposure from another's.
fn busy(holder: &CaptureCancel) -> ASCOMError {
    ASCOMError::invalid_operation(format!("the device is busy: {}", holder.holding()))
}

/// What owns the device while its claim is installed: the answer a busy
/// refusal gives (E2), and the field the claim's `debug!` line names.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Owner {
    /// A capture, from `StartExposure` until its frame is committed: an
    /// exposure of `length`.
    Exposure { length: Duration },
    /// An abort's SDK cancel (E7), standing in for the capture it ends.
    Abort,
    /// A disconnect, draining and closing the handle (C3).
    Disconnect,
    /// A connect's handshake (C6).
    Connect,
    /// A readout-mode change (B4).
    ReadoutModeChange,
}

impl std::fmt::Display for Owner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Exposure { length } => {
                write!(f, "an exposure of {:.1} s", length.as_secs_f64())
            }
            Self::Abort => f.write_str("an abort"),
            Self::Disconnect => f.write_str("a disconnect"),
            Self::Connect => f.write_str("a connect"),
            Self::ReadoutModeChange => f.write_str("a readout-mode change"),
        }
    }
}

/// One owner's claim on the device, and for a capture its cancel channel: the
/// flag the capture task reads between its phases, and the wake that stops it
/// sleeping out the rest of the exposure first.
///
/// Per capture rather than per device. A handle-wide flag has to be cleared by
/// whichever exposure starts next, which both erases an abort that lands as a
/// capture is starting and lets a stale abort land on a capture that was never
/// its target.
#[derive(Debug)]
struct CaptureCancel {
    /// Asks the capture task to stop *before* it enters the uninterruptible
    /// readout. Checked only between the task's phases — never mid-readout.
    requested: AtomicBool,
    /// Wakes the capture task's exposure wait the instant a cancel is
    /// requested, so abort latency tracks the readout rather than the exposure
    /// length.
    wake: tokio::sync::Notify,
    /// What holds the device under this claim.
    ///
    /// Every owner shares the one slot, because each is *the device's one
    /// owner*. Two of them — a readout-mode change (B4) and a connect's
    /// handshake (C6) — are **geometry writes** ([`Self::is_geometry_write`]),
    /// owners that are not, and never become, a frame; a connect's is installed
    /// before the handle is even open, so nothing may assume a geometry write's
    /// caches are live. Only those have no exposure behind them, and the
    /// lifecycle paths ask before they invalidate exposure state or stop the
    /// camera: an `AbortExposure` meeting a mode change would otherwise clear
    /// `ImageReady` on a frame the client has already been told about, and tell
    /// a camera that is not exposing to stop. A cancel's own re-claim and a
    /// disconnect's are *not* geometry writes — each stands in for the capture
    /// it is ending, and keeps that capture's reporting.
    owner: Owner,
    /// When the claim was installed, which a busy refusal reports as how long
    /// the owner has held the device.
    since: tokio::time::Instant,
}

impl CaptureCancel {
    /// A claim for `owner`, taken now.
    fn new(owner: Owner) -> Self {
        Self {
            requested: AtomicBool::new(false),
            wake: tokio::sync::Notify::new(),
            owner,
            since: tokio::time::Instant::now(),
        }
    }

    /// Whether the owner is a geometry write: a readout-mode change (B4) or a
    /// connect's handshake (C6), with no frame behind it.
    const fn is_geometry_write(&self) -> bool {
        matches!(self.owner, Owner::Connect | Owner::ReadoutModeChange)
    }

    /// What holds the device and for how long, as a refusal names it (E2):
    /// `an exposure of 30.0 s has held it for 1.9 s`.
    fn holding(&self) -> String {
        format!(
            "{} has held it for {:.1} s",
            self.owner,
            self.since.elapsed().as_secs_f64()
        )
    }

    /// Ask the capture to stop, and wake it now so a long exposure does not
    /// have to elapse first.
    fn request(&self) {
        self.requested.store(true, Ordering::Release);
        self.wake.notify_waiters();
    }

    fn is_requested(&self) -> bool {
        self.requested.load(Ordering::Acquire)
    }
}

/// Hands the device back if the task holding it goes away without handing it
/// back itself.
///
/// A claim outlives its owner whenever the future holding it is *dropped* at an
/// await rather than run to completion — which needs nothing exotic: an Alpaca
/// client disconnecting mid-request is enough for the server to drop the
/// request future. The claim would then sit installed with nobody left to
/// release it, and the device is wedged for good: every later `StartExposure`
/// is refused as already-exposing, and every later disconnect drains a claim
/// whose owner will never release it, so it refuses to close.
///
/// So every path that holds a claim across an `.await` holds one of these. It
/// releases on the ordinary path as well as the error one, so there is no
/// second release to keep in step with it — except where the claim is
/// deliberately passed on to a task that will release it instead, which
/// [`Self::handed_off`] is for.
///
/// The guard alone is not enough, and it is worth being precise about why. It
/// runs when the *future* is dropped, but a `spawn_blocking` call the future
/// was awaiting is not cancelled with it: that call is still inside the SDK.
/// Handing the device back at that moment would let a successor claim it and
/// issue SDK calls that overlap the orphan — and nothing below stops them,
/// because `qhyccd-rs` guards the handle with a *read* lock that deliberately
/// admits concurrent non-close calls. An SDK cancel overlapping a readout is
/// exactly what `qhyccd.h` forbids. So the sections that own the device are run
/// where cancellation cannot reach them (see [`QhyCameraDevice::detached`]),
/// and this guard covers the ordinary and error exits from inside them.
struct ClaimGuard {
    state: Arc<DeviceState>,
    /// `None` once the claim belongs to someone else — see [`Self::handed_off`].
    claim: Option<Arc<CaptureCancel>>,
}

impl ClaimGuard {
    fn new(state: &Arc<DeviceState>, claim: &Arc<CaptureCancel>) -> Self {
        Self {
            state: Arc::clone(state),
            claim: Some(Arc::clone(claim)),
        }
    }

    /// Give up the claim without releasing it: the capture task owns it from
    /// `tokio::spawn` onward and hands it back when it finishes, so a guard
    /// that also released it would declare a running exposure over.
    fn handed_off(mut self) {
        self.claim = None;
    }
}

impl Drop for ClaimGuard {
    fn drop(&mut self) {
        if let Some(claim) = self.claim.take() {
            self.state.release_claim(&claim);
        }
    }
}

/// One ASCOM Camera device per discovered QHY camera.
#[derive(Clone, derive_more::Debug)]
pub struct QhyCameraDevice {
    #[debug(skip)]
    handle: Arc<dyn CameraHandle>,
    unique_id: String,
    name: String,
    description: String,
    state: Arc<DeviceState>,
    /// The setup pages, and the device number its page is served at.
    #[debug(skip)]
    pages: Option<(Arc<SetupPages<QhyCameraDriver>>, u32)>,
    /// How long an abort/disconnect waits for the capture task to leave the SDK
    /// ([`CAPTURE_DRAIN_TIMEOUT`]); for a disconnect, the budget for every round
    /// of it. A field so tests can shorten it and exercise the refuse-to-close
    /// branch without a 30 s wait.
    drain_timeout: Duration,
}

impl QhyCameraDevice {
    /// Build a device from an SDK handle and its display override, if any: a
    /// `usb_devices` entry's or a `devices` entry's name and description. The
    /// ASCOM `UniqueID` is the SDK id; `name` falls back to it, and
    /// `description` to `QHYCCD camera`.
    pub fn new(handle: Arc<dyn CameraHandle>, overrides: Option<&DeviceOverride>) -> Self {
        let id = handle.id();
        let name = overrides
            .and_then(|o| o.name.clone())
            .unwrap_or_else(|| id.clone());
        let description = overrides
            .and_then(|o| o.description.clone())
            .unwrap_or_else(|| "QHYCCD camera".to_string());
        Self {
            handle,
            unique_id: id,
            name,
            description,
            state: Arc::new(DeviceState::new()),
            pages: None,
            drain_timeout: CAPTURE_DRAIN_TIMEOUT,
        }
    }

    /// Shorten the SDK drain deadline so a test can reach the refuse-to-close
    /// branch without waiting out [`CAPTURE_DRAIN_TIMEOUT`].
    #[cfg(test)]
    const fn with_drain_timeout(mut self, timeout: Duration) -> Self {
        self.drain_timeout = timeout;
        self
    }

    /// Serve its setup page, `/setup/v1/camera/<number>/setup`, through the
    /// shared pages.
    #[must_use]
    pub fn with_setup_pages(
        mut self,
        pages: Arc<SetupPages<QhyCameraDriver>>,
        number: u32,
    ) -> Self {
        self.pages = Some((pages, number));
        self
    }

    /// Answered from the handle's own connected flag and its connection's lost
    /// mark (C9), not from the SDK — the one handle question cheap enough to
    /// ask on the async executor, which is why every request can afford it as
    /// its first line.
    fn ensure_connected(&self) -> ASCOMResult<()> {
        if self.is_connected() {
            Ok(())
        } else {
            Err(ASCOMError::NOT_CONNECTED)
        }
    }

    /// Whether this camera holds a session on a device still on the bus: the
    /// handle is open and its connection has not been marked lost (C9). A
    /// handle whose `is_open` fails counts as closed.
    fn is_connected(&self) -> bool {
        self.handle.is_open().unwrap_or_else(|e| {
            debug!(camera = %self.unique_id, error = %e, "is_open() failed; reporting disconnected");
            false
        }) && !self.handle.is_lost()
    }

    /// Run one SDK-touching step off the async executor.
    ///
    /// Every `qhyccd-rs` call is blocking C FFI doing USB I/O, so running one
    /// on a Tokio worker stalls every other Alpaca request sharing that worker
    /// for its duration — and, since the call holds the handle's read guard, it
    /// stalls them holding a lock. `svbony-camera`'s `on_handle` is the same
    /// helper; the capture path reaches `spawn_blocking` directly, because it
    /// owns the device across several calls rather than one.
    ///
    /// Take *all* of a request's SDK work in one closure rather than one call
    /// per hop: a probe and the read it guards belong to the same question, and
    /// splitting them buys two thread hops and an interleaving point for
    /// nothing.
    ///
    /// A request that lost a race with a disconnect reports `NOT_CONNECTED`
    /// whatever the SDK said. [`Self::ensure_connected`] runs before the hop
    /// and is a check, not a guard, so a disconnect can land between it and the
    /// closure and turn an ordinary read into whichever error that call site
    /// spells a dead handle as — `INVALID_VALUE` for a temperature,
    /// `INVALID_OPERATION` for a cooler command. Reporting the disconnect
    /// instead makes the answer the same one the client would have got a moment
    /// earlier or later, rather than one that depends on where in the race it
    /// landed. Only *failures* are rewritten: a call that succeeded answers for
    /// itself. A probe that reports absence as an `Option` rather than an error
    /// never reaches that rewrite — see [`Self::probe_handle`].
    ///
    /// A failure also asks whether the camera is still on the bus, in the same
    /// hop and before the result is judged (C9). One that has left marks its
    /// connection lost, so the connected check below fails and the request
    /// answers `NOT_CONNECTED` — the disconnect it is, rather than the
    /// `INVALID_OPERATION` or `NOT_IMPLEMENTED` its call site would otherwise
    /// spell a dead handle as.
    async fn on_handle<T, F>(&self, f: F) -> ASCOMResult<T>
    where
        F: FnOnce(&dyn CameraHandle) -> ASCOMResult<T> + Send + 'static,
        T: Send + 'static,
    {
        let handle = Arc::clone(&self.handle);
        let (outcome, gone) = tokio::task::spawn_blocking(move || {
            let generation = handle.generation();
            let outcome = f(handle.as_ref());
            // The verdict is this request's answer. Read again once the task
            // is back, the connection may already belong to a session another
            // client's release and reconnect opened since. A reconnect that
            // landed before the question was put means the handle this call
            // failed on is gone too, whatever the fresh one answers.
            let gone = outcome.is_err()
                && (handle.verify_presence() == Verdict::Lost || handle.generation() != generation);
            (outcome, gone)
        })
        .await
        .map_err(|e| ASCOMError::invalid_operation(format!("SDK task failed: {e}")))?;
        match outcome {
            Err(e) if gone || self.ensure_connected().is_err() => {
                debug!(error = %e, "SDK call failed on a handle that is closed or whose camera has left the bus");
                Err(ASCOMError::NOT_CONNECTED)
            }
            outcome => outcome,
        }
    }

    /// [`Self::on_handle`] for an SDK *probe* — one whose "not present" answer
    /// is an `Option` rather than an error.
    ///
    /// `is_control_available` spells a control the model lacks and a handle
    /// that is no longer open the same way, as `None`, so the rewrite above
    /// never fires for it: a probe dispatched a moment before a disconnect
    /// would answer "this camera has no cooler" about a camera the driver no
    /// longer holds — E11's fabricated negative, in the window a pre-check
    /// cannot cover, and indistinguishable to the client from a real answer.
    /// Re-checking once the probe is back closes that window without holding
    /// the handle across the blocking USB call, which is the thing `on_handle`
    /// exists to avoid. What remains is a probe that answered while the device
    /// was still open and lost the race by a hair, which C3 already settles:
    /// a call that succeeded answers for itself.
    ///
    /// The same `None` comes back from a handle that is still open on a camera
    /// that has left the bus, so a probe that answered also asks C9's question
    /// before its answer is used: `on_handle` asks it only of a failure, and a
    /// probe's "absent" is not one.
    async fn probe_handle<T, F>(&self, f: F) -> ASCOMResult<T>
    where
        F: FnOnce(&dyn CameraHandle) -> ASCOMResult<T> + Send + 'static,
        T: Send + 'static,
    {
        self.ensure_connected()?;
        let probed = self
            .on_handle(move |h| {
                let generation = h.generation();
                let answer = f(h)?;
                match h.verify_presence() {
                    // A probe that answered from a handle the question finds
                    // lost, or that a reconnect has replaced since, answered
                    // for a departed camera, not for the one the connection
                    // holds now.
                    Verdict::Lost => Err(ASCOMError::NOT_CONNECTED),
                    Verdict::Present if h.generation() != generation => {
                        Err(ASCOMError::NOT_CONNECTED)
                    }
                    Verdict::Present => Ok(answer),
                    // With no verdict, an "absent" is no more a fact than one
                    // from a departed camera, so the probe's answer is not
                    // published; the client asks again once the transition
                    // is over.
                    Verdict::Withheld => Err(ASCOMError::invalid_operation(
                        "the camera is in a connect, disconnect or readout-mode change and \
                         cannot be asked what it has; ask again",
                    )),
                }
            })
            .await?;
        self.ensure_connected()?;
        Ok(probed)
    }

    /// Await a spawned section that owns the device, in a way a cancelled
    /// request cannot cut short.
    ///
    /// Dropping a `JoinHandle` detaches its task rather than stopping it, so
    /// the section runs to completion — and gives the device back — even when
    /// the request that started it goes away. Awaiting the SDK call inline
    /// instead would leave the blocking call running (that is what
    /// `spawn_blocking` does) while the claim was released around it, and a
    /// successor could then issue calls that overlap the orphan.
    ///
    /// So the rule for anything that installs a claim: do it in here, not in
    /// the request future.
    ///
    /// The section runs in the request's span, which names the Alpaca path and
    /// the client's `ClientID`, so what it logs — the claim it takes, above all
    /// — says which client's request it is.
    async fn detached<T: Send + 'static>(
        section: impl std::future::Future<Output = ASCOMResult<T>> + Send + 'static,
    ) -> ASCOMResult<T> {
        tokio::spawn(section.in_current_span())
            .await
            .map_err(|e| ASCOMError::invalid_operation(format!("device task failed: {e}")))?
    }

    /// Validate the geometry, push the bin, ROI, gain, offset, shutter and
    /// exposure time, record the exposure, and launch the capture task. Runs
    /// only with the device already claimed.
    async fn arm_and_launch(
        &self,
        claim: Arc<CaptureCancel>,
        generation: u64,
        session: u64,
        exposure_us: f64,
        duration: Duration,
        light: bool,
    ) -> ASCOMResult<()> {
        // The settings ride one hop off the executor: they are the same act of
        // arming the exposure, and this capture owns the device across all of
        // them either way. Every way out hands the device back except the
        // launch at the end, which passes it to the capture task.
        let guard = ClaimGuard::new(&self.state, &claim);
        // The geometry is read *after* the claim, not before it. A readout-mode
        // change rewrites this cache and takes the device to do it (B4), so a
        // snapshot taken here is the snapshot this exposure arms, rather than
        // one a mode change could replace between the reading and the arming.
        // A bin set takes no device, but it writes only the cached bin, under
        // the lock held for this read — so the bin and the region below are
        // one client's geometry, whichever side of this read a set lands on.
        // The gain and offset are read in the same section for the same
        // reason: their setters store under this lock too (GO2), so a set
        // made while this exposure arms is wholly this frame's or wholly the
        // next one's. Under `commit_guard` for the second half of the same
        // question. This exposure already holds the device, so no connect can
        // begin a session under it (C6); the session check keeps the rule every
        // cache reader that commits follows, should the geometry read here ever
        // stop being behind the claim.
        let (bin, roi, controls) = {
            let _commit = self.commit_guard(session)?;
            let (bin, roi) = self.validated_geometry()?;
            (bin, roi, self.state.armed_controls())
        };
        self.on_handle(move |h| {
            // The bin first and the region second, the order the SDK takes
            // them in: the region is addressed in the bin's units (R2). Pushed
            // on every exposure, not only when a client changed it, so the
            // camera is at the bin this frame was validated at, with no record
            // of the camera's own bin to fall out of step with it.
            let bin = u32::from(bin);
            h.set_bin_mode(bin, bin).map_err(|e| {
                ASCOMError::invalid_operation(format!("failed to set binning mode: {e}"))
            })?;
            h.set_roi(roi)
                .map_err(|e| ASCOMError::invalid_value(format!("failed to set ROI: {e}")))?;
            // The SDK may adjust a request to what the readout can deliver;
            // read the armed region back so the log shows both when they
            // disagree, instead of leaving that to be inferred from frames.
            // The read-back exists for that line alone, so it is skipped
            // when nothing would record it.
            if tracing::enabled!(tracing::Level::DEBUG) {
                match h.get_current_roi() {
                    Ok(current) if current == roi => debug!(roi = ?current, "ROI armed"),
                    Ok(current) => debug!(
                        requested = ?roi,
                        current = ?current,
                        "ROI armed; the SDK adjusted the requested region"
                    ),
                    Err(e) => debug!(error = %e, "ROI armed; current ROI read failed"),
                }
            }
            // The gain, then the offset, between the region and the exposure
            // time: the order of the vendor's single-frame sample (R2). Pushed
            // on every exposure, as the bin is, so the frame is taken at the
            // values it was armed with whatever the camera held before — an
            // init can reset them on some models (RM4). A control the camera
            // lacks, or has no value for yet (GO1), is left alone.
            if let Some(gain) = controls.gain {
                h.set_gain(f64::from(gain)).map_err(|e| {
                    ASCOMError::invalid_operation(format!("failed to set gain: {e}"))
                })?;
            }
            if let Some(offset) = controls.offset {
                h.set_offset(f64::from(offset)).map_err(|e| {
                    ASCOMError::invalid_operation(format!("failed to set offset: {e}"))
                })?;
            }
            debug!(gain = ?controls.gain, offset = ?controls.offset, "gain and offset armed");
            // The shutter, between the offset and the exposure time, where
            // INDI's indi-qhy commands it (E4). Whether there is one is asked
            // through the probe `HasShutter` answers from, so `Light` is acted
            // on exactly when `HasShutter` says the camera can; with no shutter
            // it is ignored, and a dark is armed as a light frame is. Commanded
            // on every exposure, as the bin and the gain are, so a light frame
            // is never taken behind the shutter the last dark closed.
            if h.is_control_available(ControlType::CamMechanicalShutter)
                .is_some()
            {
                let (shutter, act) = if light {
                    (MechanicalShutter::Free, "free")
                } else {
                    (MechanicalShutter::Close, "close")
                };
                h.set_shutter(shutter).map_err(|e| {
                    ASCOMError::invalid_operation(format!("failed to {act} the shutter: {e}"))
                })?;
                // The status read exists for this line alone: which values a
                // shuttered camera answers is unverified (E4), and the log is
                // where a run on one reads them from.
                if tracing::enabled!(tracing::Level::DEBUG) {
                    match h.shutter_status() {
                        Ok(status) => debug!(?shutter, status, "shutter commanded"),
                        Err(e) => {
                            debug!(?shutter, error = %e, "shutter commanded; status read failed");
                        }
                    }
                }
            } else if !light {
                debug!("no mechanical shutter: the dark is taken as a light frame");
            }
            h.set_exposure_us(exposure_us).map_err(|e| {
                ASCOMError::invalid_operation(format!("failed to set exposure time: {e}"))
            })
        })
        .await?;

        self.state.image_ready.store(false, Ordering::Release);
        *self.state.last_error.lock() = None;
        *self.state.last_exposure_start_time.lock() = Some(SystemTime::now());
        *self.state.last_exposure_duration.lock() = Some(duration);
        // Exact microseconds from the `Duration` itself rather than a narrowed
        // copy of the float sent to the SDK.
        self.state.expected_duration_us.store(
            u64::try_from(duration.as_micros()).unwrap_or(u64::MAX),
            Ordering::Release,
        );

        let handle = Arc::clone(&self.handle);
        let state = Arc::clone(&self.state);
        // The capture task is the device's owner from here; it releases the
        // claim when it publishes its result.
        guard.handed_off();
        tokio::spawn(run_exposure(handle, state, generation, claim).in_current_span());
        Ok(())
    }

    /// The open + handshake, off the executor: the handshake alone is a dozen
    /// blocking SDK calls and `InitQHYCCD` can take seconds.
    /// Run in the request's span, as [`Self::detached`] runs its section, so
    /// the claim the handshake takes is logged under the client that asked.
    async fn connect(&self) -> ASCOMResult<()> {
        let device = self.clone();
        let span = tracing::Span::current();
        tokio::task::spawn_blocking(move || span.in_scope(|| device.connect_blocking()))
            .await
            .map_err(|e| ASCOMError::invalid_operation(format!("connect task failed: {e}")))?
    }

    fn connect_blocking(&self) -> ASCOMResult<()> {
        // The connect owns the device from here until its caches are live (C6):
        // the stream mode, the readout mode, `InitQHYCCD`, the transfer depth and
        // `normalize_geometry`'s bin and resolution are the writes a mode change
        // makes, and they take the claim a mode change takes (B4), so no capture,
        // abort or close can reach the camera between them. The lifecycle lock
        // comes first, as it does for a mode change: every caller reaches this
        // through `set_connected`, which holds it (C8). Taken here, in the
        // blocking task, rather than in the future awaiting it, so the claim
        // lasts exactly as long as the SDK calls it covers (see [`ClaimGuard`]).
        // And taken before anything else, so a connect refused here has changed
        // nothing: the previous session's caches and exposure state are left as
        // the owner it met is using them.
        let mine = match self.try_claim(Owner::Connect) {
            Ok(mine) => mine,
            Err(holder) => {
                let holding = holder.holding();
                warn!(
                    camera = %self.unique_id,
                    %holding,
                    "another owner still holds the device; refusing to connect under it"
                );
                return Err(ASCOMError::invalid_operation(format!(
                    "the device is still held by another owner: {holding}; try the connect \
                     again once it is released"
                )));
            }
        };
        let _guard = ClaimGuard::new(&self.state, &mine);
        // Nothing from the last session survives into this one (C6): the open
        // below is what makes every read and setter answer again, and at that
        // moment nothing has been republished. A previous session's `Error`,
        // `ImageReady` and frame are as stale in that window as its geometry, so
        // the reconnect hygiene of C3 starts here rather than after the
        // handshake — and in the same step, so nothing can observe one without
        // the other.
        let session = self.state.begin_session();
        // And the cooler holds still for the same stretch (RM4): a client's
        // command for it lands after the `InitQHYCCD` below rather than being
        // undone by it. A blocking acquire, on the blocking pool's thread, and
        // without a deadline, as a mode change waits for it: a cooler command
        // that never comes back from the SDK holds this connect as an
        // `InitQHYCCD` that never returns would (B4).
        let _controls = self.state.control_lock.blocking_lock();
        // `handle.open()` refcounts the shared physical connection
        // (`backend::SharedCameraConnection`): the open + refcount transition is
        // atomic.
        self.handle.open().map_err(|_| ASCOMError::NOT_CONNECTED)?;
        // If any step of the post-open handshake fails, close the handle before
        // propagating so a failed connect leaves Connected == false (C2) rather
        // than an opened-but-unusable camera. The handle is this connect's to
        // close: it holds the device, so no disconnect has closed it meanwhile,
        // and no later connect can have reopened it behind the lifecycle lock.
        if let Err(e) = self.open_handshake(session) {
            if let Err(close_err) = self.handle.close() {
                debug!(error = %close_err, "close after a failed connect handshake also failed");
            }
            return Err(e);
        }
        debug!(camera = %self.unique_id, "camera connected");
        Ok(())
    }

    /// The open → single-frame → readout-mode-0 → init → 16-bit → cache handshake,
    /// run after `open()`. Caches the readout-mode list and everything mode 0
    /// decides: CCD info, effective area, valid binning modes, the
    /// exposure/gain/offset limits, and the gain and offset the camera holds as
    /// the values the first exposure arms — read, never written (GO1, C5).
    fn open_handshake(&self, session: u64) -> ASCOMResult<()> {
        let h = self.handle.as_ref();
        let nc = |_e: BackendError| ASCOMError::NOT_CONNECTED;
        if h.is_control_available(ControlType::CamSingleFrameMode)
            .is_none()
        {
            warn!("camera does not advertise single-frame mode");
            return Err(ASCOMError::NOT_CONNECTED);
        }
        initialize_in_mode(h, 0).map_err(nc)?;
        // Asked straight after the init, and ahead of the mode's own reads so the
        // offset range stays the last question a connect puts to the device.
        let cooler_stopped = self.cooler_stopped_by_init(h);
        // The list does not depend on the mode, so it is read once here rather
        // than again by every mode change (RM1) — and ahead of the mode's own
        // reads, which keep the offset range as the last thing a connect asks
        // the device.
        let modes = read_readout_modes(h).map_err(nc)?;
        let readings = read_mode(h).map_err(nc)?;

        // Everything the device had to be asked for is in hand, so the caches go
        // live together, here, rather than one at a time across the handshake.
        // `handle.open()` has already made `ensure_connected` succeed, so a
        // client is free to call throughout, and published as they were read the
        // caches would answer piecemeal — some values beside others still
        // `VALUE_NOT_SET`. Nothing below asks the device anything, and
        // `publish_mode` says why its order is the one it is.
        //
        // In the session this connect established and on a device still open,
        // or not at all — the same guard every other writer here answers to.
        // With the device held and the lifecycle lock taken, neither half can
        // fail here: nothing else begins a session or closes the handle,
        // and C9 gives no presence verdict while the lifecycle lock is held, so
        // a camera that leaves mid-handshake shows up as a failed SDK call, not
        // as a refused commit. The check is kept as the rule every cache writer
        // follows, as a mode change keeps its second one (C6).
        let commit = self.commit_guard(session)?;
        *self.state.readout_modes.lock() = Some(modes);
        // Nothing to carry: the session's caches were emptied as it began, and
        // the gain and offset are seeded from what the camera reported.
        self.state
            .publish_mode(readings, 0, ArmedControls::default());
        if cooler_stopped {
            // The command did not survive the init, so `CoolerOn` stops
            // reporting it (K4). Under `control_lock`, which this connect holds,
            // so no cooler setter's own store can interleave.
            self.state.cooler_engaged.store(false, Ordering::Release);
            warn!(
                camera = %self.unique_id,
                "the cooler a client turned on reads no drive after this connect's \
                 InitQHYCCD (qhyccd.ini's disable_auto_cooler switches it off there); \
                 CoolerOn reads false until a client turns it on again"
            );
        }
        drop(commit);
        Ok(())
    }

    /// Whether this connect's `InitQHYCCD` left off a cooler a client had turned
    /// on (K4). With `disable_auto_cooler` set in the SDK's `qhyccd.ini`, the
    /// init sets the TEC's drive to zero; without it, the drive goes on where it
    /// was. So a cooler engaged before the connect whose PWM reads zero straight
    /// after the init is one the init stopped. Asked only when a client had the
    /// cooler on, so an idle camera's connect sends the device nothing more.
    ///
    /// A zero also reads from a TEC regulating at or above ambient, which has
    /// nothing to drive; reporting that one off is the safe error, since a
    /// client that sees it off turns it on again. A read that fails says
    /// nothing either way, and leaves `CoolerOn` as the client last set it.
    fn cooler_stopped_by_init(&self, h: &dyn CameraHandle) -> bool {
        if !self.state.cooler_engaged.load(Ordering::Acquire)
            || h.is_control_available(ControlType::Cooler).is_none()
        {
            return false;
        }
        match h.cooler_power_raw() {
            Ok(pwm) => pwm <= 0.0,
            Err(e) => {
                debug!(error = %e, "cooler PWM unreadable after the connect's init; CoolerOn left as the client set it");
                false
            }
        }
    }

    /// Wait until the in-flight slot satisfies `settled`, bounded by `timeout`.
    /// Returns `true` once it does, `false` on timeout.
    ///
    /// Event-driven, not a polling sleep loop: every path that changes the slot
    /// fires `exposure_drained`, and we await that against a single
    /// `tokio::time::timeout` deadline. Uses the canonical tokio `Notify`
    /// pattern — pin the `Notified` future and `enable()` it *before*
    /// re-checking the slot — so a change landing between the check and the
    /// await can never be lost, and a spurious/stale wakeup just re-checks.
    async fn wait_for_slot(
        &self,
        timeout: Duration,
        settled: impl Fn(Option<&Arc<CaptureCancel>>) -> bool + Send + Sync,
    ) -> bool {
        let drained = async {
            let notified = self.state.exposure_drained.notified();
            tokio::pin!(notified);
            loop {
                notified.as_mut().enable();
                if settled(self.state.in_flight_capture.lock().as_ref()) {
                    return;
                }
                notified.as_mut().await;
                notified.set(self.state.exposure_drained.notified());
            }
        };
        tokio::time::timeout(timeout, drained).await.is_ok()
    }

    /// Wait until nothing owns the device at all, bounded by `timeout`.
    ///
    /// Test-only: the driver's own waits are all for a *particular* claim
    /// ([`Self::wait_until_released`]). Tests want the whole device quiescent
    /// before they assert on it, which is a different question.
    #[cfg(test)]
    async fn wait_until_drained(&self, timeout: Duration) -> bool {
        self.wait_for_slot(timeout, |slot| slot.is_none()).await
    }

    /// Wait until `claim` no longer owns the device, bounded by `timeout`.
    ///
    /// The wait an abort needs, and each round of a disconnect's: the caller
    /// must know the capture *it* signalled is out of the SDK, not merely that
    /// some capture is. Waiting on "nothing is in flight" instead makes an abort
    /// whose target has already been superseded sit out the successor's whole
    /// exposure and then report a failure that belongs to neither of them.
    async fn wait_until_released(&self, claim: &Arc<CaptureCancel>, timeout: Duration) -> bool {
        self.wait_for_slot(timeout, |slot| {
            !slot.is_some_and(|current| Arc::ptr_eq(current, claim))
        })
        .await
    }

    /// Bump the generation, drop the stale result, and ask whatever owns the
    /// device to stop. Returns the claim it signalled, or `None` if nothing
    /// owned the device.
    ///
    /// One read answers both "is anything in flight?" and "what do I signal?",
    /// because they are the same fact — no ordering against `start_exposure`
    /// leaves the device claimed with nothing to cancel. Under `result_lock`,
    /// so the generation bump and the claim describe the same capture: every
    /// install and every take of the claim holds that lock, so no successor can
    /// appear between the two and be superseded by a bump meant for its
    /// predecessor.
    fn signal_owner(&self) -> Option<Arc<CaptureCancel>> {
        let claim = {
            let _guard = self.state.result_lock.lock();
            let claim = self.state.in_flight_capture.lock().clone()?;
            // Only a capture has exposure state to invalidate. A geometry write
            // (B4) owns the device without exposing, so doing this for one would
            // discard a frame the client has already been told is ready — for an
            // abort that has no exposure to abort.
            if !claim.is_geometry_write() {
                self.state
                    .exposure_generation
                    .fetch_add(1, Ordering::AcqRel);
                self.state.image_ready.store(false, Ordering::Release);
                *self.state.last_error.lock() = None;
            }
            claim
        };
        // Wake it now so a long exposure does not have to elapse first. A
        // geometry write has no wait to shorten and no phase at which it could
        // honour this, so it is not asked.
        if !claim.is_geometry_write() {
            claim.request();
        }
        Some(claim)
    }

    /// Take the device for `owner` if nothing owns it, returning the claim now
    /// installed. `Err` carries the claim of whoever got there first, for a
    /// refusal to name (E2).
    ///
    /// Whoever holds the returned claim is the device's one logical owner:
    /// `start_exposure` refuses while it is installed, so the holder can be
    /// inside the SDK — or closing the handle — knowing nothing else is.
    fn try_claim(&self, owner: Owner) -> Result<Arc<CaptureCancel>, Arc<CaptureCancel>> {
        let claim = {
            let _guard = self.state.result_lock.lock();
            let mut slot = self.state.in_flight_capture.lock();
            if let Some(holder) = slot.as_ref() {
                return Err(Arc::clone(holder));
            }
            let claim = Arc::new(CaptureCancel::new(owner));
            *slot = Some(Arc::clone(&claim));
            drop(slot);
            // Only a capture has a duration to report progress against, and
            // this claim is not one. Left stale, it would keep
            // `percent_completed` reading the SDK on a device this owner is
            // cancelling or closing — see [`DeviceState::expected_duration_us`].
            self.state.expected_duration_us.store(0, Ordering::Release);
            claim
        };
        debug!(camera = %self.unique_id, %owner, "the device is claimed");
        Ok(claim)
    }

    /// Tell the camera to stop. Safe **only** while the caller holds the device:
    /// `qhyccd.h` documents `CancelQHYCCDExposingAndReadout` as *"the camera does
    /// not send back the image data. Host software must not readout the data"*,
    /// so it may never overlap a `GetQHYCCDSingleFrame`.
    ///
    /// Returns whether the SDK took the cancel. A refusal is logged rather than
    /// raised: by the time this runs the capture is already out of the SDK,
    /// which is what the caller needed.
    async fn sdk_cancel(&self) -> bool {
        let handle = Arc::clone(&self.handle);
        match tokio::task::spawn_blocking(move || {
            let aborted = handle.abort_exposure_and_readout();
            // An abort is the one SDK call a capture cancelled in its wait makes,
            // so it asks C9's question as any other failure does.
            if aborted.is_err() {
                handle.verify_presence();
            }
            aborted
        })
        .await
        {
            Ok(Ok(())) => true,
            Ok(Err(e)) => {
                debug!(error = %e, "abort_exposure_and_readout failed");
                false
            }
            Err(e) => {
                warn!(error = %e, "abort task panicked");
                false
            }
        }
    }

    /// Take the device and keep it: drain whoever owns it, and if a new capture
    /// claims it first, drain that one too. Returns the claim now installed —
    /// the caller owns the device until it releases it — or the reason it could
    /// not be taken within [`Self::drain_timeout`].
    ///
    /// This is `disconnect`'s rule, deliberately not `cancel_exposure`'s. An
    /// abort must not touch a capture it was not issued against (E7), so it
    /// yields to a successor; a disconnect the operator asked for outranks an
    /// exposure that starts during it, because a shutdown that cannot complete
    /// at an unattended rig costs more than the frame does. The deadline is a
    /// total budget across all rounds, not per round, so a client starting
    /// exposures in a loop cannot stall a disconnect indefinitely — it exits
    /// through the same refusal a stuck readout produces.
    async fn seize_device(&self) -> Result<Arc<CaptureCancel>, SeizeFailure> {
        // The deadline is kept as "elapsed since we started" rather than by
        // wrapping the loop in a `timeout`: dropping this future after
        // `try_claim` has installed a claim would leave the device claimed by a
        // caller that no longer exists, refusing every later exposure forever.
        let started = tokio::time::Instant::now();
        let mut stopped_a_capture = false;
        loop {
            if let Some(claim) = self.signal_owner() {
                // A geometry write is waited out like any other owner, but it is
                // not a capture: the SDK cancel below is no part of closing a
                // camera that was not exposing. (Both geometry writes, a
                // readout-mode change and a connect's handshake, hold the
                // lifecycle lock `set_connected` takes before it gets here, so
                // they have finished by now; the check keeps this path from
                // relying on that.)
                stopped_a_capture |= !claim.is_geometry_write();
                let budget = self.drain_timeout.saturating_sub(started.elapsed());
                if !self.wait_until_released(&claim, budget).await {
                    return Err(SeizeFailure::StuckInSdk);
                }
            }
            if let Ok(mine) = self.try_claim(Owner::Disconnect) {
                // Only once something was actually stopped: an SDK cancel is no
                // part of closing a camera that was sitting idle.
                if stopped_a_capture {
                    // The claim is already installed, so this future being
                    // dropped mid-cancel would strand it on a caller that no
                    // longer exists. The guard is handed off on the way out,
                    // where the claim becomes the caller's to release.
                    let guard = ClaimGuard::new(&self.state, &mine);
                    self.sdk_cancel().await;
                    guard.handed_off();
                }
                return Ok(mine);
            }
            if started.elapsed() >= self.drain_timeout {
                return Err(SeizeFailure::OutRaced);
            }
            // A capture claimed the device between the drain and the claim above.
            // Go round and take it off that one too — yielding first, because
            // this arm awaits nothing of its own and would otherwise spin against
            // the runtime the capture it is waiting for has to run on.
            tokio::task::yield_now().await;
        }
    }

    async fn disconnect(&self) -> ASCOMResult<()> {
        // Seizing the device and closing it is one section that owns the
        // device, so it runs where dropping this request cannot leave it
        // half-done (see [`Self::detached`]).
        let device = self.clone();
        Self::detached(async move { device.seize_and_close().await }).await
    }

    /// End a session whose camera has left the bus (C9): the ordinary
    /// disconnect, judged by whether it released the device rather than by what
    /// `CloseQHYCCD` said about a device that is no longer there. A disconnect
    /// that could not get a capture out of the SDK has released nothing, and
    /// still fails.
    async fn release_lost(&self) -> ASCOMResult<()> {
        match self.disconnect().await {
            Err(e) if !self.handle.is_open().unwrap_or(true) => {
                debug!(camera = %self.unique_id, error = %e, "close of a camera that has left the bus failed; its session is released regardless");
                Ok(())
            }
            released => released,
        }
    }

    async fn seize_and_close(&self) -> ASCOMResult<()> {
        // The session this disconnect is ending, read before it takes the
        // device: what it closes is what it read, and nothing later.
        let session = self.state.session();
        // Take the device before closing it (C3). Draining alone is not enough:
        // a drain ends with the device unclaimed, which is exactly the state a
        // `StartExposure` is waiting for, and it can be inside the SDK before the
        // close lands. Holding a claim across the close is what makes a racing
        // `StartExposure` bounce off E2 instead.
        let claim = match self.seize_device().await {
            Ok(claim) => claim,
            // CRITICAL: never close a handle a capture task may still be using.
            // Closing frees it under a live USB transfer — a use-after-free that
            // trips libusb's `usbi_mutex_lock` assertion and can corrupt the SDK's
            // shared libusb context. A failed disconnect is the lesser evil; the
            // device stays logically connected and a later disconnect can retry.
            Err(reason) => {
                warn!(
                    camera = %self.unique_id,
                    timeout = ?self.drain_timeout,
                    ?reason,
                    "refusing to close the handle"
                );
                return Err(ASCOMError::invalid_operation(reason.message()));
            }
        };
        // Refcounted close (`backend::SharedCameraConnection`): when a CFW device
        // shares this camera's SDK id, the physical handle is closed only once
        // both devices have disconnected, so disconnecting the camera leaves a
        // connected filter wheel working
        // (docs/services/qhy-camera.md#camera--cfw-share-one-physical-handle).
        // Hand the device back however this ends, a close that failed included,
        // or a device that refused to close would go on refusing every exposure
        // with nothing in flight to explain why.
        let _guard = ClaimGuard::new(&self.state, &claim);
        let closed = self
            .on_handle(|h| h.close().map_err(|_| ASCOMError::NOT_CONNECTED))
            .await;
        // Reaching the close at all is what ends the session, whichever way it
        // went: `SharedCameraConnection` clears the handle's connected flag
        // *before* `CloseQHYCCD` and leaves it clear when that call errors, so a
        // close that failed has still disconnected the device. The disconnect
        // that leaves a session running is the one that never got the device out
        // of the SDK, and it returned above without coming near this.
        self.state.end_session(session);
        closed?;
        debug!(camera = %self.unique_id, "camera disconnected");
        Ok(())
    }

    /// Cancel the in-flight exposure and leave the device quiescent. Fails if
    /// the capture task could not be got out of the SDK, in which case no SDK
    /// cancel was issued, and answers `NOT_CONNECTED` if the SDK cancel found
    /// the camera gone (C9).
    ///
    /// **Ordering is the whole point.** The SDK cancel may not overlap a readout
    /// (see [`Self::sdk_cancel`]), so this signals the in-flight capture's own
    /// cancel channel, waits for that capture to leave the SDK, and only then
    /// touches the device. indi-qhy keeps the same discipline: its
    /// `AbortExposure` blocks on the imaging thread leaving `StateExposure`
    /// before calling the SDK cancel.
    ///
    /// Deliberately does NOT release the in-flight claim — the capture task
    /// takes it once its blocking chain has drained, so a new exposure cannot
    /// start and race the still-running SDK calls (the design's "one logical
    /// owner per device").
    async fn cancel_exposure(&self) -> ASCOMResult<()> {
        let Some(claim) = self.signal_owner() else {
            return Ok(());
        };
        if claim.is_geometry_write() {
            // A geometry write (B4) owns the device. There is no exposure to
            // abort, so this succeeds having changed nothing — issuing the SDK
            // cancel would stop a camera that is not exposing, and waiting for
            // the write would make an abort block on an unrelated request.
            return Ok(());
        }
        if !self.wait_until_released(&claim, self.drain_timeout).await {
            warn!(
                camera = %self.unique_id,
                timeout = ?self.drain_timeout,
                "capture task still inside the SDK; withholding the SDK cancel \
                 rather than issuing it under a live readout"
            );
            return Err(ASCOMError::invalid_operation(
                "the exposure could not be aborted; the SDK did not return",
            ));
        }
        // Claim the device before touching it. The capture task gave it back as
        // it drained, so without this a concurrent `start_exposure` could slip in
        // and have its brand-new exposure killed by the cancel below. Finding it
        // already claimed means a newer exposure owns the device — this cancel is
        // no longer ours to issue, and the capture it was aimed at is gone. A
        // disconnect takes the opposite view (see [`Self::seize_device`]): it is
        // closing the device, so it drains the newcomer too.
        let Ok(mine) = self.try_claim(Owner::Abort) else {
            return Ok(());
        };
        // Safe now: nothing is inside the SDK for this device. On a cancel taken
        // during the exposure this stops the integration; on one that arrived
        // during the readout the frame has already been read out and this is the
        // harmless pre-close reset the SDK's own SingleFrameSample performs.
        let _guard = ClaimGuard::new(&self.state, &mine);
        // A refused cancel on a camera still present leaves nothing undone: the
        // capture is already out of the SDK. One that found the camera gone
        // answers for the departure, as any request that notices one does (C9).
        if !self.sdk_cancel().await && self.ensure_connected().is_err() {
            return Err(ASCOMError::NOT_CONNECTED);
        }
        Ok(())
    }

    /// Cache `bin` as the one the next exposure arms (B1), on behalf of a
    /// request made in `session`.
    ///
    /// Nothing reaches the camera here: [`Self::arm_and_launch`] pushes the bin
    /// with the region, under the claim the exposure already holds, so a bin
    /// set needs no device of its own and cannot be refused for another owner
    /// having it — not a capture, not a readout-mode change, and not the other
    /// half of a client's `BinX`/`BinY` pair.
    ///
    /// The list is checked under the lock a readout-mode change publishes its
    /// list *and* its bin under (RM1), so the bin cached is always one the mode
    /// in force offers: a change lands wholly before this check, and is checked
    /// against, or wholly after the store, and resets it. Behind
    /// [`Self::commit_guard`] like every other cache write, so a request made
    /// in a session that has ended stores nothing (C6).
    fn store_bin(&self, session: u64, bin: u8) -> ASCOMResult<()> {
        let commit = self.commit_guard(session)?;
        if !self.state.valid_bins.lock().contains(&bin) {
            return Err(ASCOMError::invalid_value(format!(
                "bin {bin} is not a supported binning mode"
            )));
        }
        // Nothing to rewrite: the ROI is held in unbinned pixels (B3), and the
        // bin stored here is only the divisor its binned view is read through.
        self.state.bin.store(bin, Ordering::Release);
        drop(commit);
        Ok(())
    }

    /// Cache `gain` as the one the next exposure arms (GO2), on behalf of a
    /// request made in `session`. See [`Self::store_control`].
    fn store_gain(&self, session: u64, gain: i32) -> ASCOMResult<()> {
        self.store_control(session, &self.state.gain, "gain", gain)
    }

    /// Cache `offset` as the one the next exposure arms (GO2), on behalf of a
    /// request made in `session`. See [`Self::store_control`].
    fn store_offset(&self, session: u64, offset: i32) -> ASCOMResult<()> {
        self.store_control(session, &self.state.offset, "offset", offset)
    }

    /// Validate `value` against the range cached in `cell` and store it as
    /// the `control` the next exposure arms (GO2).
    ///
    /// Nothing reaches the camera here: [`Self::arm_and_launch`] pushes the
    /// value with the geometry, under the claim the exposure already holds, so
    /// a set needs no device of its own and cannot be refused for another
    /// owner having it — not a capture, and not a readout-mode change.
    ///
    /// The range is checked and the value stored in one section, in the cell a
    /// connect or a readout-mode change publishes the range in, under the lock
    /// it publishes under — so a value is never checked against one mode's
    /// bounds and stored beside another's: a change lands wholly before the
    /// check, and is checked against, or wholly after the store, and carries
    /// the value over or replaces it (RM4). Behind [`Self::commit_guard`] like
    /// every other cache write, so a request made in a session that has ended
    /// stores nothing (C6).
    fn store_control(
        &self,
        session: u64,
        cell: &Mutex<Option<CachedControl>>,
        control: &str,
        value: i32,
    ) -> ASCOMResult<()> {
        let commit = self.commit_guard(session)?;
        let mut cached = cell.lock();
        match cached.as_mut() {
            Some(CachedControl::Advertised {
                min,
                max,
                value: armed,
            }) => {
                if value < *min || value > *max {
                    return Err(ASCOMError::invalid_value(format!(
                        "{control} {value} outside [{min}, {max}]"
                    )));
                }
                *armed = Some(value);
            }
            Some(CachedControl::Unavailable) => return Err(ASCOMError::NOT_IMPLEMENTED),
            None => return Err(ASCOMError::VALUE_NOT_SET),
        }
        drop(cached);
        drop(commit);
        debug!(control, value, "cached for the next exposure");
        Ok(())
    }

    /// Re-initialize the camera in readout `mode` and commit everything the mode
    /// decides, holding the physical connection's lifecycle lock and the device
    /// across the lot (RM1, B4, C8).
    ///
    /// A mode change is a whole re-initialization — the stream mode, the mode,
    /// `InitQHYCCD`, the transfer depth, then `normalize_geometry`'s bin and
    /// resolution — and the caches it lands in are what the next
    /// `StartExposure` bounds and translates its ROI against. None of it may run
    /// beside a capture: the writes would reach a camera that is integrating or
    /// reading out, and the caches would move under an exposure that has already
    /// measured its geometry. The claim is what excludes both, in both
    /// directions — a `StartExposure` racing this one is refused by the
    /// ordinary E2 path.
    ///
    /// Locks, in the order taken: the connection's lifecycle lock (C8) and the
    /// device claim (B4), held throughout; [`DeviceState::cache_commit_lock`],
    /// briefly, for the session and no-op checks; [`DeviceState::control_lock`]
    /// (RM4), held to the end for the cooler; and `cache_commit_lock` again,
    /// inside it, for the commit.
    ///
    /// The change writes no gain and no offset. Its commit decides what the
    /// next exposure arms instead: a client's value the new mode's range
    /// admits, else the camera's post-init reading (RM4) — and the next
    /// `StartExposure` sends it, whatever the init left in the camera (GO2).
    async fn switch_readout_mode(&self, session: u64, mode: u32) -> ASCOMResult<()> {
        // The lock first and the claim second — the order a disconnect takes
        // them in, so neither can wait on the other (C8). `InitQHYCCD` is the
        // call that lock keeps from overlapping the filter wheel's handshake on
        // the same handle, and this is one more place that makes it.
        let _lifecycle = self.handle.lifecycle_lock().lock().await;
        let mine = match self.try_claim(Owner::ReadoutModeChange) {
            Ok(mine) => mine,
            Err(holder) => {
                return Err(ASCOMError::invalid_operation(format!(
                    "the device is busy: {}; the readout mode cannot be changed until it is \
                     released",
                    holder.holding()
                )));
            }
        };
        let _guard = ClaimGuard::new(&self.state, &mine);
        // The session is asked here, before the first write, and not only at
        // the commit (C6). A reconnect that landed before the claim has run its
        // own handshake, and a switch reaching that handle would leave the
        // camera re-initialized in a mode its fresh caches do not describe —
        // refusing the commit afterwards would not put the camera back. With the
        // claim held no new session can begin, so this one check covers every
        // write below.
        //
        // Whether the request is redundant is decided under the claim too (B4):
        // read outside it, the mode compared against could be one an in-flight
        // switch is replacing.
        {
            let _commit = self.commit_guard(session)?;
            if *self.state.readout_mode.lock() == Some(mode) {
                return Ok(());
            }
        }
        // The cooler holds still from here until the new mode is published: a
        // client's command for it lands wholly before this change, and is what
        // gets re-asserted, or wholly after it (RM4).
        let _controls = self.state.control_lock.lock().await;
        // Only a cooler a client engaged in this session is put back: one
        // engaged before a reconnect was a command to a session that has ended.
        let cooler_target = (self.state.cooler_engaged.load(Ordering::Acquire)
            && self.state.cooler_session.load(Ordering::Acquire) == session)
            .then(|| *self.state.target_temperature.lock())
            .flatten();
        let camera = self.unique_id.clone();
        let switched = self
            .on_handle(move |h| Ok(reinitialize_in_mode(h, &camera, mode, cooler_target)))
            .await?;
        let commit = self.commit_guard(session)?;
        match switched {
            Ok(readings) => {
                // The gain and offset to carry are read here, at the commit, and
                // not before the init: a client's set does not wait for the
                // change (GO2), so one made while the init ran is the one the
                // new mode inherits, rather than a value from before it.
                let carried = self.state.armed_controls();
                // Withdrawn first so that, as on a connect, a reader in the
                // middle of this section sees `VALUE_NOT_SET` rather than one
                // mode's values beside the other's (see `publish_mode`).
                self.state.withdraw_mode_caches();
                self.state.publish_mode(readings, mode, carried);
                drop(commit);
                debug!(camera = %self.unique_id, mode, "readout mode changed");
                Ok(())
            }
            Err(e) => {
                // The switch began, so the caches describe a configuration the
                // camera may no longer be in (RM3).
                self.state.withdraw_mode_caches();
                drop(commit);
                warn!(
                    camera = %self.unique_id,
                    mode,
                    error = %e,
                    "readout mode change failed part-way; the geometry stays \
                     unpublished until a mode change succeeds or the camera reconnects"
                );
                Err(e)
            }
        }
    }

    /// Validate the cached ROI against the binned reported sensor (R2/R4),
    /// returning the bin to arm and the `CCDChipArea` to push to the SDK: the
    /// same region, addressed from the chip's corner rather than the sensor's.
    ///
    /// The bound and the origin come from **one** read of the cached geometry.
    /// `set_readout_mode` is what replaces that cache, and under B4 it must own
    /// the device to do so — which this call's own caller already does, so the
    /// cache cannot change underneath it. The single read is kept regardless:
    /// two reads would make the bound and the origin separately sourced, and
    /// nothing about the claim would show in the code that a later edit is
    /// reading. Whichever mode this snapshot belongs to, the two halves agree
    /// with each other.
    ///
    /// The bin is returned from the same read for the same reason: it is the
    /// divisor the region was checked at, and the bin the camera must be put
    /// in for that region to mean what was checked.
    fn validated_geometry(&self) -> ASCOMResult<(u8, CCDChipArea)> {
        let roi = (*self.state.intended_roi.lock())
            .ok_or_else(|| ASCOMError::invalid_value("no ROI defined for camera"))?;
        let ccd = (*self.state.ccd_info.lock()).ok_or(ASCOMError::VALUE_NOT_SET)?;
        let bin = match self.state.bin.load(Ordering::Acquire) {
            BIN_UNPUBLISHED => return Err(ASCOMError::VALUE_NOT_SET),
            bin => bin,
        };
        // The bound, the alignment rule and the SDK translation all speak
        // binned pixels, so the unbinned region becomes a view exactly once,
        // here, and that one view is what is both checked and armed.
        let area = from_roi(roi.binned(bin));
        let (width, height) = ccd.reported;
        check_geometry(area, width, height, u32::from(bin))?;
        Ok((bin, to_sdk_coordinates(area, ccd.effective, u32::from(bin))))
    }

    /// Take the cache-commit lock for a request made in `session`, or refuse.
    ///
    /// Two questions, and a commit needs both answered: *is the session I read
    /// still the running one*, and *is this device still here*. The session
    /// alone cannot answer the second — a close does not take this lock, and a
    /// disconnect clears the handle's flag before `CloseQHYCCD` runs and ends
    /// the session only once it returns, so for the length of that close the
    /// session a request holds is still the current one. The connected check
    /// alone cannot answer the first, because a reconnect leaves the handle open
    /// while the caches beneath it change.
    fn commit_guard(&self, session: u64) -> ASCOMResult<parking_lot::MutexGuard<'_, ()>> {
        let commit = self.state.cache_commit_lock.lock();
        self.state.ensure_session(session)?;
        self.ensure_connected()?;
        Ok(commit)
    }

    /// Apply `edit` to the cached ROI, on behalf of a request made in `session`.
    ///
    /// The four ROI members are set independently (R1), so each setter is a read
    /// of the cached sub-frame and a write of one field back. Both happen behind
    /// [`Self::commit_guard`], so a connect can neither land between the read and
    /// the write nor take the write into a session the request never saw — the
    /// sub-frame of a session that has ended, sitting in the one that replaced it
    /// and arming the next exposure.
    fn edit_roi(
        &self,
        session: u64,
        edit: impl FnOnce(UnbinnedRoi, u8) -> UnbinnedRoi,
    ) -> ASCOMResult<()> {
        let commit = self.commit_guard(session)?;
        // The bin is read here rather than by the caller: it is the factor the
        // client's binned value is stored against, and a bin change landing
        // between the two would store the value against a bin nobody set it at.
        let bin = self.state.bin.load(Ordering::Acquire);
        let mut roi = self.state.intended_roi.lock();
        let area = (*roi).ok_or(ASCOMError::INVALID_VALUE)?;
        *roi = Some(edit(area, bin));
        drop(roi);
        drop(commit);
        Ok(())
    }

    /// The cached ROI as ASCOM's binned members see it, at the bin in force.
    ///
    /// `BIN_UNPUBLISHED` divides by one rather than refusing: the handshake
    /// stores the full frame and the bin together, and a client reading
    /// `NumX` in that window is owed the frame, not an error.
    fn binned_roi(&self) -> ASCOMResult<Roi> {
        let roi = (*self.state.intended_roi.lock()).ok_or(ASCOMError::VALUE_NOT_SET)?;
        Ok(roi.binned(self.state.bin.load(Ordering::Acquire)))
    }

    /// This camera's reported `CameraXSize`/`CameraYSize` (G1/R4).
    ///
    /// The size every client reads, from the same snapshot the ROI is bounded
    /// against and armed from — one cache, so the two cannot disagree.
    fn reported_sensor(&self) -> ASCOMResult<(u32, u32)> {
        (*self.state.ccd_info.lock())
            .map(|c| c.reported)
            .ok_or(ASCOMError::VALUE_NOT_SET)
    }
}

/// Everything a readout mode decides, read off the camera once it has been
/// initialized in that mode — in hand before any of it is published, by a
/// connect (C6) or by a mode change (RM1).
struct ModeReadings {
    ccd: CachedCcdInfo,
    exposure: (f64, f64, f64),
    /// `None` for a model without the control.
    gain: Option<ControlReading>,
    /// On the same terms as `gain`.
    offset: Option<ControlReading>,
    bins: Vec<u8>,
}

/// What the camera said about a gain-like control in the mode it is in: its
/// `(min, max)`, and the value it holds — `None` when it would not say, which
/// leaves nothing to seed (GO1) but is no reason to fail a connect.
#[derive(Debug, Clone, Copy)]
struct ControlReading {
    range: (f64, f64),
    value: Option<f64>,
}

/// Put the camera into single-frame capture in readout `mode`, initialized
/// there, with the 16-bit transfer set.
///
/// The SDK only *records* a readout mode: the camera is told it, and the SDK
/// builds its own geometry for it, inside `InitQHYCCD`. So the mode and the init
/// always go together — on connect with mode 0 (C1), and on a mode change with
/// the new one (RM1), in the same order on both. The init resets the
/// transfer depth, which is why that is set after it.
fn initialize_in_mode(h: &dyn CameraHandle, mode: u32) -> Result<(), BackendError> {
    h.set_stream_mode_single()?;
    h.set_readout_mode(mode)?;
    h.init()?;
    // Best-effort 16-bit transfer; not every model exposes the control.
    if let Err(e) = h.set_transfer_bit_16() {
        debug!(error = %e, "16-bit transfer not set");
    }
    Ok(())
}

/// The SDK's named readout modes. Static tables in the SDK: reading them
/// switches nothing.
fn read_readout_modes(h: &dyn CameraHandle) -> Result<Vec<String>, BackendError> {
    let count = h.get_number_of_readout_modes()?;
    // Capacity is only a hint, so a count too large to address just means no
    // preallocation — the loop below is bounded by that same count.
    let mut modes = Vec::with_capacity(usize::try_from(count).unwrap_or(0));
    for index in 0..count {
        modes.push(h.get_readout_mode_name(index)?);
    }
    Ok(modes)
}

/// Read everything the mode the camera is in decides: the chip, the geometry
/// normalized and its effective area (G1), the bins, the size reported from
/// them (R4), the exposure, gain and offset ranges, and the gain and offset the
/// camera holds.
///
/// The chip is read after the init that applied the mode, never looked up by
/// index: `GetQHYCCDReadModeResolution` answers for a mode the camera is not in,
/// and on some models it rewrites the SDK's margins as a side effect.
fn read_mode(h: &dyn CameraHandle) -> Result<ModeReadings, BackendError> {
    let chip = h.get_ccd_info()?;
    let effective =
        normalize_geometry(h, chip.image_width, chip.image_height, chip.bits_per_pixel)?;
    let bins = valid_binning_modes(h);
    let reported = reported_sensor(effective, &bins);
    let exposure = h.exposure_range_us()?;
    // Each value just ahead of its range, so the offset range stays the last
    // question a connect asks the device (C6). Read, never written (C5).
    let gain = if h.is_control_available(ControlType::Gain).is_some() {
        let value = reported_value("gain", h.gain());
        let (min, max, _) = h.gain_range()?;
        Some(ControlReading {
            range: (min, max),
            value,
        })
    } else {
        None
    };
    let offset = if h.is_control_available(ControlType::Offset).is_some() {
        let value = reported_value("offset", h.offset());
        let (min, max, _) = h.offset_range()?;
        Some(ControlReading {
            range: (min, max),
            value,
        })
    } else {
        None
    };
    Ok(ModeReadings {
        ccd: CachedCcdInfo {
            pixel_width: chip.pixel_width,
            pixel_height: chip.pixel_height,
            bits_per_pixel: chip.bits_per_pixel,
            effective,
            reported,
        },
        exposure,
        gain,
        offset,
        bins,
    })
}

/// A gain or offset the camera reported, or `None` when it would not say.
///
/// Not an error, here or anywhere: it leaves nothing armed (GO1), and a connect
/// or a mode change goes on without it — failing them for it would refuse a
/// camera that is otherwise usable.
fn reported_value(control: &str, reading: Result<f64, BackendError>) -> Option<f64> {
    reading
        .inspect_err(|e| debug!(control, error = %e, "the camera did not report its value"))
        .ok()
}

/// The camera side of a readout-mode change (RM1, RM3, RM4): initialize the
/// camera in `mode`, put back an engaged cooler the init may have stopped,
/// check the SDK recorded the mode, and read back everything the mode decides.
/// No gain or offset is written: the next exposure sends the ones the change
/// commits (GO2).
///
/// Every error means the switch began and did not finish, which the caller
/// answers by withdrawing the mode's caches (RM3); each names the step.
fn reinitialize_in_mode(
    h: &dyn CameraHandle,
    camera: &str,
    mode: u32,
    cooler_target: Option<f64>,
) -> ASCOMResult<ModeReadings> {
    let failed = |step: &str, e: BackendError| {
        ASCOMError::invalid_operation(format!("readout mode {mode}: {step} failed: {e}"))
    };
    let initialized = initialize_in_mode(h, mode);
    // With `disable_auto_cooler` set in `qhyccd.ini` the SDK switches the TEC off
    // inside every init. The regulation a client asked for is put back straight
    // after it — before anything later in the switch can fail, and whether or
    // not the switch itself did — so a change that goes wrong does not also
    // leave a sensor warming while `CoolerOn` reads true. A cooler nobody
    // engaged is not touched.
    if let Some(target) = cooler_target {
        let sent = h.set_target_temperature_celsius(target);
        log_cooler_command(camera, ControlType::Cooler, target, &sent);
        if let Err(e) = sent {
            if initialized.is_ok() {
                return Err(failed("re-asserting the cooler target", e));
            }
            warn!(error = %e, "cooler target not re-asserted after a failed readout mode switch");
        }
    }
    initialized.map_err(|e| failed("switching the camera", e))?;
    // The SDK records the mode it is given and reports it back whether or not
    // its init applied it, so this catches a mode the SDK did not record — not
    // an init that failed inside, which `InitQHYCCD` reports as success and
    // nothing short of the frame shows.
    let held = h
        .get_readout_mode()
        .map_err(|e| failed("reading the mode back", e))?;
    if held != mode {
        return Err(ASCOMError::invalid_operation(format!(
            "readout mode {mode}: the SDK reports mode {held} after the switch"
        )));
    }
    read_mode(h).map_err(|e| failed("reading the mode's geometry", e))
}

/// The bins this camera offers, asked of the device rather than of a cache.
///
/// The reduction R4 applies to the reported size depends on them, so whoever
/// computes that size needs the list the mode in force has — which a connect
/// and a mode change both compute *before* they publish, while the cache still
/// holds nothing or the previous mode's. The device always knows.
fn valid_binning_modes(h: &dyn CameraHandle) -> Vec<u8> {
    let mut bins = Vec::new();
    for (control, bin) in [
        (ControlType::CamBin1x1mode, 1u8),
        (ControlType::CamBin2x2mode, 2),
        (ControlType::CamBin3x3mode, 3),
        (ControlType::CamBin4x4mode, 4),
        (ControlType::CamBin6x6mode, 6),
        (ControlType::CamBin8x8mode, 8),
    ] {
        if h.is_control_available(control).is_some() {
            bins.push(bin);
        }
    }
    bins
}

/// Put the camera into a known readout geometry and read back the area it
/// will actually read out.
///
/// `GetQHYCCDEffectiveArea` answers from the SDK's current bin *and*
/// resolution, and both outlive a close: reopening a camera the last session
/// left at bin 2 otherwise reports `BinX == 1` beside a frame half the width
/// of `CameraXSize`, and once the SDK's bin and resolution disagree it reports
/// an empty area instead. Setting both is the same class of normalization the
/// stream mode and readout mode get on connect, and the order matches the
/// SDK's: bin, then resolution. This runs on connect and again after a
/// readout-mode change, because the effective area belongs to the mode.
///
/// Returns the effective area at bin 1, in chip coordinates. A zero extent is
/// not a very small sensor, it is a bad read: caching one would make every
/// later `NumX`/`NumY` report 0 — outside the range ASCOM allows them — and
/// nothing but a restart of the service clears it, so it is refused while the
/// failure is still attributable.
fn normalize_geometry(
    h: &dyn CameraHandle,
    image_width: u32,
    image_height: u32,
    bits_per_pixel: u32,
) -> Result<CCDChipArea, BackendError> {
    h.set_bin_mode(1, 1)?;
    h.set_roi(CCDChipArea {
        start_x: 0,
        start_y: 0,
        width: image_width,
        height: image_height,
    })?;
    let area = h.get_effective_area()?;
    debug!(
        image_width_px = image_width,
        image_height_px = image_height,
        bits_per_pixel,
        effective_x_px = area.start_x,
        effective_y_px = area.start_y,
        effective_width_px = area.width,
        effective_height_px = area.height,
        "sensor geometry"
    );
    if area.width == 0 || area.height == 0 {
        warn!(
            width = area.width,
            height = area.height,
            "the SDK reported an empty effective area"
        );
        return Err(BackendError(
            "the SDK reported an empty effective area".to_string(),
        ));
    }
    Ok(area)
}

/// The whole sensor as a client addresses it: origin 0 and the sizes
/// `CameraXSize`/`CameraYSize` advertise, at bin 1 — ASCOM's defaults for
/// `StartX`/`StartY` and `NumX`/`NumY`.
///
/// Takes the *reported* extents rather than the raw effective area, so the
/// default frame is one the sensor can deliver whole at every bin its view
/// will be derived at (R4).
#[cfg(test)]
const fn full_frame(width: u32, height: u32) -> CCDChipArea {
    CCDChipArea {
        start_x: 0,
        start_y: 0,
        width,
        height,
    }
}

/// The client's ROI as the SDK addresses it.
///
/// ASCOM's `StartX`/`StartY` count from the first pixel a client can have,
/// which this driver makes the effective area's corner (G1). The SDK counts
/// from the chip's, overscan included, and at bin `n` it scales the whole
/// layout — the effective area's origin along with every size — by `n` (SDK
/// manual, *Mixed Use of BIN, ROI, and Overscan Correction*, method one). So
/// the request is offset by the origin in the bin's own units, and the
/// extents are the client's, unchanged: [`check_geometry`] has already
/// bounded them, so the sum cannot leave the chip.
///
/// The offset is exact whenever the origin divides by the bin, which holds
/// for the 24-column margin a QHY600M reports at every bin it offers. On a
/// sensor whose margin does not divide, the SDK's own rounding decides the
/// last pixel — and the read-back of R3 is what shows that in the log.
fn to_sdk_coordinates(roi: CCDChipArea, effective: CCDChipArea, bin: u32) -> CCDChipArea {
    let bin = NonZeroU32::new(bin).unwrap_or(NonZeroU32::MIN);
    CCDChipArea {
        start_x: roi.start_x.saturating_add(effective.start_x / bin),
        start_y: roi.start_y.saturating_add(effective.start_y / bin),
        width: roi.width,
        height: roi.height,
    }
}

/// The QHY sub-frame alignment rule (R4): both binned extents must be even.
///
/// Measured on a QHY600M, which fills a region with an odd extent one row or
/// column short and leaves the remainder zero — a black line along the bottom
/// or right edge of the picture, and a zero in every statistic taken over the
/// frame. At bin 2 either axis does it (a 101-row request came back with 100
/// rows of data, a 101-column one with 100 columns), and at bins 3 and 4 an odd
/// full-frame height does (2129 and 1597 rows each lost their last); at bin 1 a
/// tall odd request does it (1001, 3193 and 6387 rows all lost their last row)
/// while a short one happens to survive. Nothing in the SDK reports the
/// shortfall: the frame arrives with the shape that was asked for.
///
/// So the rule is even extents everywhere rather than the narrower one the
/// measurements would strictly allow. It is the same shape as its siblings' —
/// `zwo-camera` and `svbony-camera` require `NumX % 8 == 0` and
/// `NumY % 2 == 0` — and the multiples are the whole of this driver's geometry
/// difference from the other two; the rules themselves are shared.
const ALIGNMENT: Option<Alignment> = Some(Alignment::new(
    NonZeroU32::new(2).expect("2 is not zero"),
    NonZeroU32::new(2).expect("2 is not zero"),
));

/// The `CameraXSize`/`CameraYSize` this driver reports (G1/R4): the effective
/// area reduced so that the full frame at *every* supported bin —
/// `NumX = CameraXSize / bin`, which is what `ConformU` and clients ask for —
/// still satisfies [`ALIGNMENT`].
///
/// A QHY600M's 6388 effective rows divided by 3 give 2129, an odd height the
/// camera fills 2128 rows of; reporting 6384 instead makes every binned full
/// frame even, and costs four rows at full resolution. The same call answers
/// for both axes so the extent a ROI is bounded against and the multiple it is
/// validated against can never come from different rules.
fn reported_sensor(effective: CCDChipArea, bins: &[u8]) -> (u32, u32) {
    let bins: Vec<u32> = bins.iter().copied().map(u32::from).collect();
    camera_core::aligned_sensor(effective.width, effective.height, &bins, ALIGNMENT)
}

/// The SDK's `CCDChipArea` as the shared geometry's [`Roi`], and back.
///
/// This driver keeps `CCDChipArea` in state because that is the type
/// `SetQHYCCDResolution` takes, while the shared rules speak a vendor-free
/// `Roi`. The two meet in these two functions rather than inside either of
/// them.
const fn to_roi(area: CCDChipArea) -> Roi {
    Roi {
        start_x: area.start_x,
        start_y: area.start_y,
        width: area.width,
        height: area.height,
    }
}

const fn from_roi(roi: Roi) -> CCDChipArea {
    CCDChipArea {
        start_x: roi.start_x,
        start_y: roi.start_y,
        width: roi.width,
        height: roi.height,
    }
}

/// Geometry validation shared by `validated_geometry` (R2/R4), as the ASCOM error a
/// client sees.
///
/// The rules, their order, and the message text all live in
/// `rusty-photon-camera-core`, shared with `zwo-camera` and `svbony-camera`,
/// as does the ASCOM code it becomes. What this driver contributes is
/// [`ALIGNMENT`] — for QHY, both extents even.
fn check_geometry(roi: CCDChipArea, ccd_w: u32, ccd_h: u32, bin: u32) -> ASCOMResult<()> {
    Ok(camera_core::check(
        to_roi(roi),
        ccd_w,
        ccd_h,
        bin,
        ALIGNMENT,
    )?)
}

/// The ASCOM spelling of a gain or offset — a bound, or the value the camera
/// holds — that the SDK reports as `f64`.
///
/// The QHY SDK carries every control through one `f64` parameter, but a gain
/// is an integer underneath and ASCOM's `Gain`/`GainMin`/`GainMax` are
/// `i32`. Rounding to nearest recovers the integer the SDK meant whichever side
/// the float representation lands on; truncating would turn a 100 that arrives
/// as 99.999… into 99 and advertise a maximum one below the one the camera
/// accepts.
///
/// `None` is the case a cast has to invent a value for: a bound outside `i32`
/// is a control ASCOM has no vocabulary for. NaN lands there too — a range
/// check written as two comparisons would let it through to a `0` bound.
#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    reason = "no TryFrom<f64> for i32 exists; the range check is what makes this total"
)]
fn ascom_bound(value: f64) -> Option<i32> {
    let rounded = value.round();
    if (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&rounded) {
        Some(rounded as i32)
    } else {
        None
    }
}

/// Cache what a connect or a mode change found out about a control: its range,
/// and the value the next exposure arms (GO1).
///
/// `reading` is `None` when the control is not advertised at all. Either way
/// this **always writes**, because the cache is what the accessors gate on: it
/// has to describe the camera on *this* connect, not the last one. A control
/// that has gone away, or whose bounds this connect cannot name, is written as
/// [`CachedControl::Unavailable`] rather than left holding a previous session's
/// bounds — the same reconnect hygiene as C3.
///
/// It writes `Some` on every path, and that is the point: the cell is left
/// empty only by [`DeviceState::withdraw_mode_caches`], for a connect that has
/// not asked yet or a mode change that failed (RM3). `Unavailable` reports
/// `NOT_IMPLEMENTED` — the control is absent, or its bounds have no `i32`
/// spelling and a clamped one would be a maximum the camera then rejects —
/// while the empty cell reports `VALUE_NOT_SET` (C6). Collapsing those two tells
/// a client a camera cannot do something it can.
///
/// `carried` is the value armed before a mode change — a client's, or an
/// earlier seed; [`armable_value`] decides whether the new range keeps it.
fn cache_control(
    cell: &Mutex<Option<CachedControl>>,
    control: &str,
    reading: Option<ControlReading>,
    carried: Option<i32>,
) {
    let cached = if let Some(ControlReading {
        range: (min, max),
        value,
    }) = reading
    {
        if let (Some(min), Some(max)) = (ascom_bound(min), ascom_bound(max)) {
            let value = armable_value(control, (min, max), carried, value);
            debug!(control, min, max, value = ?value, "cached control range and armed value");
            CachedControl::Advertised { min, max, value }
        } else {
            warn!(
                control,
                min, max, "range has no i32 spelling; not advertised"
            );
            CachedControl::Unavailable
        }
    } else {
        debug!(control, "control not available; not advertised");
        CachedControl::Unavailable
    };
    *cell.lock() = Some(cached);
}

/// The value a newly cached `[min, max]` arms (GO1, RM4): `carried`, the
/// value armed before a mode change, if the range admits it;
/// otherwise the camera's own `reading`, if that has an `i32` spelling inside
/// the range; otherwise nothing, and the control is not sent until a client
/// sets one.
///
/// Never a clamp — a value moved to the nearest bound would be a gain nobody
/// asked for — and never a reading outside the range: sent on every exposure,
/// a value the SDK refuses would fail every `StartExposure` of a client that
/// never touched the control.
fn armable_value(
    control: &str,
    (min, max): (i32, i32),
    carried: Option<i32>,
    reading: Option<f64>,
) -> Option<i32> {
    let admitted = |value: i32| (min..=max).contains(&value);
    if let Some(value) = carried {
        if admitted(value) {
            return Some(value);
        }
        debug!(
            control,
            value, min, max, "outside the new mode's range; replaced by the camera's reading"
        );
    }
    let Some(raw) = reading else {
        debug!(
            control,
            "no reading to seed from; nothing armed until a client sets one"
        );
        return None;
    };
    match ascom_bound(raw) {
        Some(value) if admitted(value) => Some(value),
        Some(value) => {
            debug!(
                control,
                value,
                min,
                max,
                "the camera's reading is outside its range; nothing armed until a client sets one"
            );
            None
        }
        None => {
            debug!(
                control,
                raw,
                "the camera's reading has no i32 spelling; nothing armed until a client sets one"
            );
            None
        }
    }
}

/// The bounds cached for a control, or the reason there are none.
///
/// `NOT_IMPLEMENTED` where a connect asked and the answer was no, and
/// `VALUE_NOT_SET` where no connect has asked yet (C6). Two different things: a
/// client told the first has been told this camera cannot do something it can,
/// and it may never ask again.
fn cached_range(cell: &Mutex<Option<CachedControl>>) -> ASCOMResult<(i32, i32)> {
    let cached = *cell.lock();
    match cached {
        Some(CachedControl::Advertised { min, max, .. }) => Ok((min, max)),
        Some(CachedControl::Unavailable) => Err(ASCOMError::NOT_IMPLEMENTED),
        None => Err(ASCOMError::VALUE_NOT_SET),
    }
}

/// The value cached for a control — the one the next exposure arms (GO1) —
/// answered as [`cached_range`] answers for the bounds, and
/// `INVALID_OPERATION` for an advertised control the camera reported no
/// armable value for, until a client sets one. `member` is the ASCOM name the
/// client sets it through.
fn cached_value(
    cell: &Mutex<Option<CachedControl>>,
    control: &str,
    member: &str,
) -> ASCOMResult<i32> {
    let cached = *cell.lock();
    match cached {
        Some(CachedControl::Advertised {
            value: Some(value), ..
        }) => Ok(value),
        Some(CachedControl::Advertised {
            min,
            max,
            value: None,
        }) => Err(ASCOMError::invalid_operation(format!(
            "the camera reported no {control} in [{min}, {max}]; set {member} to choose one"
        ))),
        Some(CachedControl::Unavailable) => Err(ASCOMError::NOT_IMPLEMENTED),
        None => Err(ASCOMError::VALUE_NOT_SET),
    }
}

/// `MaxADU = 2^bits - 1` (e.g. 65535 for a 16-bit container), saturating.
fn max_adu_from_bits(bits: u32) -> u32 {
    2u32.checked_pow(bits)
        .map_or(u32::MAX, |full| full.saturating_sub(1))
}

/// The cooler capability probe, as the ASCOM error a client sees.
///
/// An SDK call, so it belongs inside whatever closure the caller is already
/// running off the executor rather than in front of one.
fn cooler_available(handle: &dyn CameraHandle) -> ASCOMResult<()> {
    if handle.is_control_available(ControlType::Cooler).is_none() {
        return Err(ASCOMError::NOT_IMPLEMENTED);
    }
    Ok(())
}

/// Log a cooler command the driver sent the SDK, and the SDK's answer, at
/// `debug` (K6). A camera can run a cooler nothing commanded (K5); these lines
/// are what tells the driver's cooling apart from the camera's own.
fn log_cooler_command(
    camera: &str,
    control: ControlType,
    value: f64,
    sent: &Result<(), BackendError>,
) {
    match sent {
        Ok(()) => debug!(camera = %camera, ?control, value, "cooler command sent"),
        Err(e) => debug!(camera = %camera, ?control, value, error = %e, "cooler command failed"),
    }
}

/// The temperatures, in °C, a camera sensor can report: none reads below
/// absolute zero, and no working sensor reaches 100 °C. Still wide, so that a
/// working camera's reading is never refused (K2).
const REPORTABLE_TEMPERATURE_C: RangeInclusive<f64> = -273.15..=100.0;

/// The sensor's temperature, or a failed read when the SDK answers with a
/// number no sensor can have (K2).
///
/// The SDK returns such a number as a success, so the check is the only thing
/// that tells it from a measurement. An SDK call, like [`cooler_available`], so
/// it belongs inside the caller's closure, where its failure asks C9's question.
fn sensor_temperature(handle: &dyn CameraHandle) -> ASCOMResult<f64> {
    let celsius = handle
        .current_temperature_celsius()
        .map_err(|_| ASCOMError::INVALID_VALUE)?;
    if !REPORTABLE_TEMPERATURE_C.contains(&celsius) {
        debug!(celsius, "CurTemp answered a temperature no sensor can have");
        return Err(ASCOMError::invalid_value(format!(
            "CCD temperature reading {celsius} is outside [{}, {}] °C, which no sensor can read",
            REPORTABLE_TEMPERATURE_C.start(),
            REPORTABLE_TEMPERATURE_C.end()
        )));
    }
    Ok(celsius)
}

/// The readings `CoolerOn(true)` takes as its setpoint when no target has been
/// set, in °C: a setpoint must be one `SetCCDTemperature` accepts (K3), and no
/// thermoelectric cooler holds a sensor anywhere near −100 °C (K4).
const READING_SETPOINT_C: RangeInclusive<f64> = -100.0..=80.0;

/// The setpoint `CoolerOn(true)` engages at when no target has been set and the
/// reading cannot be one (K4).
const FALLBACK_SETPOINT_C: f64 = 0.0;

/// The setpoint `CoolerOn(true)` engages at when no target has been set: the
/// sensor's reading when it lies in [`READING_SETPOINT_C`], and
/// [`FALLBACK_SETPOINT_C`] when the read fails or lands outside it (K4).
///
/// Refusing instead would fail a client that turns the cooler on before it
/// sets a target, as `ConformU` does, and the reading is right far more often
/// than not. A camera that has left the bus is found out before the reading
/// is taken: the `Cooler` probe in front of it goes unanswered for a departed
/// camera, and that failure asks C9's question.
fn reading_setpoint(handle: &dyn CameraHandle) -> f64 {
    match handle.current_temperature_celsius() {
        Ok(celsius) if READING_SETPOINT_C.contains(&celsius) => celsius,
        reading => {
            warn!(
                ?reading,
                setpoint_c = FALLBACK_SETPOINT_C,
                "no CCD temperature reading to engage the cooler at; engaging at the fallback setpoint"
            );
            FALLBACK_SETPOINT_C
        }
    }
}

/// This sensor's Bayer quad, or why it has none. Two SDK probes: colour at all,
/// then which pattern.
fn bayer_pattern(handle: &dyn CameraHandle) -> ASCOMResult<BayerPattern> {
    if handle
        .is_control_available(ControlType::CamIsColor)
        .is_none()
    {
        return Err(ASCOMError::NOT_IMPLEMENTED);
    }
    let raw = handle
        .is_control_available(ControlType::CamColor)
        .ok_or(ASCOMError::INVALID_VALUE)?;
    BayerPattern::try_from(raw).map_err(|()| ASCOMError::INVALID_VALUE)
}

/// Bayer-pattern → ASCOM `BayerOffsetX/Y`.
///
/// The SDK spells the quad out in full, so this maps four names onto the same
/// four; where the red photosite then sits is the shared crate's rule.
const fn bayer_offsets(mode: BayerPattern) -> (u8, u8) {
    match mode {
        BayerPattern::GBRG => camera_core::BayerPattern::Gbrg,
        BayerPattern::GRBG => camera_core::BayerPattern::Grbg,
        BayerPattern::BGGR => camera_core::BayerPattern::Bggr,
        BayerPattern::RGGB => camera_core::BayerPattern::Rggb,
    }
    .offsets()
}

/// Convert a single-plane SDK frame into an ASCOM `ImageArray` with `[x][y]`
/// axis order (ASCOM stores width-major).
///
/// This driver's share is deciding which frames are unpackable at all — the
/// SDK reports a channel count and a bit depth rather than a format enum — and
/// naming the depth in the message. The unpack itself is
/// `rusty-photon-camera-core`'s, shared with `zwo-camera` and `svbony-camera`.
fn to_image_array(image: ImageData) -> Result<ImageArray, String> {
    if image.channels != 1 {
        return Err(format!("unsupported channel count {}", image.channels));
    }
    let depth = match image.bits_per_pixel {
        8 => PixelDepth::Eight,
        16 => PixelDepth::Sixteen,
        other => return Err(format!("unsupported bit depth {other}")),
    };
    camera_core::to_image_array(image.data, image.width, image.height, depth)
        .map_err(|error| format!("{}-bit {error}", image.bits_per_pixel))
}

/// What a capture attempt produced. `Cancelled` is a first-class outcome, not an
/// error: an aborted frame leaves the device idle with nothing to report.
enum Capture {
    Frame(ImageData),
    Cancelled,
    Failed(String),
}

/// Sleep for `duration`, waking early if this capture's cancel is requested.
/// Returns `false` if the capture should stop. Uses the canonical tokio
/// `Notify` pattern (pin, `enable()`, then re-check) so a cancel landing
/// between the check and the await is never lost.
async fn sleep_unless_cancelled(cancel: &CaptureCancel, duration: Duration) -> bool {
    let notified = cancel.wake.notified();
    tokio::pin!(notified);
    notified.as_mut().enable();
    if cancel.is_requested() {
        return false;
    }
    tokio::select! {
        () = tokio::time::sleep(duration) => !cancel.is_requested(),
        () = notified => false,
    }
}

/// Wait for the exposure to finish integrating, returning `false` if a cancel
/// arrived first. This is the *only* window in which an abort takes effect, and
/// it spans everything except the readout.
///
/// Timing is host-side first (so a long exposure costs no USB traffic at all),
/// after which the camera's own `GetQHYCCDExposureRemaining` has to agree before
/// we commit to the uninterruptible readout — if our clock ran ahead,
/// `get_single_frame` would block inside the readout for the remainder,
/// re-opening the very window this split exists to close.
async fn wait_for_exposure(
    handle: &Arc<dyn CameraHandle>,
    state: &DeviceState,
    cancel: &CaptureCancel,
) -> bool {
    let expected = Duration::from_micros(state.expected_duration_us.load(Ordering::Acquire));
    if !sleep_unless_cancelled(cancel, expected).await {
        return false;
    }
    // A deadline this far out cannot overflow the clock; falling back to `now`
    // if it somehow did just skips straight to the readout, which blocks until
    // the frame really is ready.
    let now = tokio::time::Instant::now();
    let deadline = now.checked_add(EXPOSURE_CONFIRM_TIMEOUT).unwrap_or(now);
    while tokio::time::Instant::now() < deadline {
        let polled = Arc::clone(handle);
        let Ok(Ok(remaining)) = tokio::task::spawn_blocking(move || {
            let remaining = polled.get_remaining_exposure_us();
            // A failed poll asks C9's question as any other SDK failure does.
            if remaining.is_err() {
                polled.verify_presence();
            }
            remaining
        })
        .await
        else {
            // A failed or panicking poll is not worth abandoning the frame
            // over: fall through to the readout, which blocks until the frame
            // really is ready. A camera the poll found gone is not read out
            // (`capture_once`).
            break;
        };
        if remaining == 0 {
            break;
        }
        let nap = Duration::from_micros(u64::from(remaining)).min(EXPOSURE_POLL_INTERVAL);
        if !sleep_unless_cancelled(cancel, nap).await {
            return false;
        }
    }
    // Re-check: a cancel may have landed while the last poll was in flight.
    !cancel.is_requested()
}

/// Run one capture in three phases — start, a *cancellable* wait, then an
/// *uninterruptible* readout.
///
/// The split exists because `CancelQHYCCDExposingAndReadout` tells the camera not
/// to send the frame, and `qhyccd.h` requires that the host then not read it out.
/// So the readout is entered only once we know no cancel is outstanding, and once
/// entered it runs to completion; `cancel_exposure` waits for that before it
/// touches the device. Each blocking SDK call gets its own `spawn_blocking`, so
/// no runtime worker is parked across the exposure.
async fn capture_once(
    handle: &Arc<dyn CameraHandle>,
    state: &DeviceState,
    cancel: &CaptureCancel,
) -> Capture {
    let starter = Arc::clone(handle);
    match tokio::task::spawn_blocking(move || {
        let start = starter.start_single_frame_exposure();
        // A capture that fails asks C9's question as any other SDK failure does.
        if start.is_err() {
            starter.verify_presence();
        }
        start
    })
    .await
    {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return Capture::Failed(e.0),
        Err(e) => return Capture::Failed(format!("exposure task failed: {e}")),
    }

    if !wait_for_exposure(handle, state, cancel).await {
        return Capture::Cancelled;
    }
    // A camera found gone during the wait (C9) is not read out: it has no frame
    // to give, and a readout of a departed camera can only produce a bad one.
    if handle.is_lost() {
        return Capture::Failed(
            "the camera left the bus before its frame was read out".to_string(),
        );
    }

    let reader = Arc::clone(handle);
    match tokio::task::spawn_blocking(move || {
        let read = read_frame(reader.as_ref());
        // A readout that fails asks C9's question, and so does one that comes
        // back blank: a camera that stops answering inside
        // `GetQHYCCDSingleFrame` can make it report success with an all-zero
        // frame.
        if read.as_ref().map_or(true, is_blank) {
            reader.verify_presence();
        }
        read
    })
    .await
    {
        // A frame read from a camera found gone is not published.
        Ok(Ok(_)) if handle.is_lost() => Capture::Failed(
            "the camera left the bus during its readout; the frame was discarded".to_string(),
        ),
        Ok(Ok(image)) => Capture::Frame(image),
        Ok(Err(e)) => Capture::Failed(e.0),
        Err(e) => Capture::Failed(format!("exposure task failed: {e}")),
    }
}

/// Whether every byte of a frame is zero: what `GetQHYCCDSingleFrame` hands
/// back, as a success, for a camera that stopped answering inside it. A real
/// frame almost never is, so the scan normally ends within its first bytes.
fn is_blank(image: &ImageData) -> bool {
    image.data.iter().all(|&byte| byte == 0)
}

/// Size the frame and read it out — the readout half of [`capture_once`].
fn read_frame(reader: &dyn CameraHandle) -> Result<ImageData, BackendError> {
    let size = reader.get_image_size()?;
    let image = reader.get_single_frame(size)?;
    debug!(
        width = image.width,
        height = image.height,
        bits_per_pixel = image.bits_per_pixel,
        channels = image.channels,
        buffer_bytes = size,
        "frame read"
    );
    Ok(image)
}

/// The detached capture task: runs one capture, then stores the image (or
/// records the failure as the `Error` state) — unless a newer generation has
/// superseded it.
async fn run_exposure(
    handle: Arc<dyn CameraHandle>,
    state: Arc<DeviceState>,
    generation: u64,
    claim: Arc<CaptureCancel>,
) {
    let result = capture_once(&handle, &state, &claim).await;

    // Commit the outcome and give the device back in one critical section, so
    // this "check generation + record + release" is atomic against
    // cancel_exposure's "read the claim + bump generation + clear image_ready".
    // An abort can never be overwritten by a just-completing capture, and a
    // successor cannot install itself between an abort's read and its bump and
    // lose its frame to it. (No await is held across the lock: the capture is
    // awaited above.)
    {
        let _guard = state.result_lock.lock();
        // Discard silently if a newer start / abort / disconnect superseded us.
        if state.exposure_generation.load(Ordering::Acquire) == generation {
            match result {
                Capture::Frame(image) => match to_image_array(image) {
                    Ok(array) => {
                        *state.last_image.lock() = Some(array);
                        *state.last_error.lock() = None;
                        state.image_ready.store(true, Ordering::Release);
                    }
                    Err(e) => {
                        warn!(error = %e, "failed to transform captured image");
                        *state.last_image.lock() = None;
                        *state.last_error.lock() = Some(format!("image transform failed: {e}"));
                    }
                },
                // A cancel that beat the generation bump: nothing to record, and
                // `cancel_exposure` has already cleared `image_ready`.
                Capture::Cancelled => {}
                Capture::Failed(e) => {
                    warn!(error = %e, "mid-exposure SDK error");
                    *state.last_error.lock() = Some(e);
                }
            }
        }
        // Give the device back — but only if this capture still owns it, the
        // same ownership check `release_claim` makes. Until this take, a new
        // start_exposure is rejected: only one capture is ever inside the SDK.
        let mut slot = state.in_flight_capture.lock();
        if slot
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &claim))
        {
            *slot = None;
        }
    }
    // Wake any deadline-bounded waiter (abort/disconnect drain, tests) now that
    // the SDK calls have fully returned and the handle is safe to close.
    state.exposure_drained.notify_waiters();
}

#[async_trait::async_trait]
impl Device for QhyCameraDevice {
    fn static_name(&self) -> &str {
        &self.name
    }

    fn unique_id(&self) -> &str {
        &self.unique_id
    }

    async fn connected(&self) -> ASCOMResult<bool> {
        // A `Connected` GET must be a safe boolean so health/management polling
        // never throws (matches every sibling driver, e.g. zwo-camera /
        // sky-survey-camera / pa-falcon-rotator). Report `false` if the seam ever
        // fails rather than erroring. `is_open()` is infallible in every
        // backend (it reads an atomic), so the fallback is purely defensive — the
        // *mutating* `set_connected` below intentionally still propagates the error,
        // since a misread there would drive a wrong open/close. A camera that
        // has left the bus reads false while its handle is still open (C9).
        Ok(self.is_connected())
    }

    async fn set_connected(&self, connected: bool) -> ASCOMResult<()> {
        // The whole transition runs in a task of its own, not in this request
        // future, and that is what makes the lock below mean anything (see
        // [`Self::detached`]). `connect` hands its handshake to
        // `spawn_blocking`, which a dropped `JoinHandle` detaches rather than
        // stops: held in the request future, the guard would be released the
        // instant a client went away while the SDK calls it was ordering carried
        // on, and the next connect or disconnect would enter the SDK alongside
        // them — C8 undone by a cancelled request. Spawned, the guard lives as
        // long as the work it guards.
        let device = self.clone();
        Self::detached(async move {
            // Taken before the state is read, not after (C8): read ahead of it,
            // every request in a burst of connects sees the same closed handle
            // and runs a handshake of its own. Read behind it, the first does
            // the work and the rest find the device already where they wanted it.
            //
            // The lock comes off the *handle*, which is to say off the physical
            // connection, not off this device. One per device would order this
            // camera's own requests and still let the CFW on the same
            // `OpenQHYCCD` handshake alongside it, which is the race rather than
            // a smaller version of it.
            let _lifecycle = device.handle.lifecycle_lock().lock().await;
            let held = device
                .handle
                .is_open()
                .map_err(|_| ASCOMError::NOT_CONNECTED)?;
            // A camera that has left the bus is held but not connected (C9):
            // its handle is still open, and only a disconnect lets it go. Either
            // way a client asks, that release comes first — `Connected = false`
            // ends there, and `Connected = true` goes on to a fresh connect
            // rather than taking the lost session back.
            let lost = held && device.handle.is_lost();
            if connected == held && !lost {
                return Ok(());
            }
            if lost {
                device.release_lost().await?;
            }
            if connected {
                device.connect().await
            } else if lost {
                Ok(())
            } else {
                device.disconnect().await
            }
        })
        .await
    }

    async fn description(&self) -> ASCOMResult<String> {
        Ok(self.description.clone())
    }

    async fn driver_info(&self) -> ASCOMResult<String> {
        Ok(crate::DRIVER_INFO.to_string())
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

    /// The camera's setup page, through the shared handler. A camera built
    /// without the pages (a focused unit test) has none.
    fn setup_request(
        &self,
        request: SetupRequest,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = SetupResponse> + Send + '_>> {
        match &self.pages {
            Some((pages, number)) => {
                rusty_photon_driver::device_setup_request(pages, "camera", *number, request)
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
impl Camera for QhyCameraDevice {
    // --- geometry ---------------------------------------------------------------

    // The sensor a client can address is the effective area, not the chip:
    // the chip's overscan margin is never read out, and `CameraXSize` is what
    // clients treat as the largest `NumX` they may ask for (G1) — reduced so
    // the full frame at every bin is one the sensor delivers whole (R4).
    async fn camera_x_size(&self) -> ASCOMResult<u32> {
        self.ensure_connected()?;
        Ok(self.reported_sensor()?.0)
    }

    async fn camera_y_size(&self) -> ASCOMResult<u32> {
        self.ensure_connected()?;
        Ok(self.reported_sensor()?.1)
    }

    async fn pixel_size_x(&self) -> ASCOMResult<f64> {
        self.ensure_connected()?;
        (*self.state.ccd_info.lock())
            .map(|c| c.pixel_width)
            .ok_or(ASCOMError::VALUE_NOT_SET)
    }

    async fn pixel_size_y(&self) -> ASCOMResult<f64> {
        self.ensure_connected()?;
        (*self.state.ccd_info.lock())
            .map(|c| c.pixel_height)
            .ok_or(ASCOMError::VALUE_NOT_SET)
    }

    async fn max_adu(&self) -> ASCOMResult<u32> {
        self.ensure_connected()?;
        // MaxADU is the largest value a client can actually receive in `ImageArray`
        // — which is governed by the *transfer container* depth, not the sensor's
        // ADC depth. The driver forces a 16-bit container at connect
        // (`set_transfer_bit_16`), and the SDK left-shifts each sensor reading to
        // fill it: on hardware the 12-bit IMX290 returns values up to 0xFFF0 and
        // the 14-bit IMX178 up to 0xFFFC, both quantised in steps of
        // 2^(16 - sensor_bits). So the container max (65535 for 16-bit) is correct.
        //
        // `OutputDataActualBits` is therefore the *wrong* source: it reports the
        // sensor ADC depth (which would give 4095 on the IMX290 — 16x too small —
        // and 0 on the QHY5III715C, whose firmware reports actual-bits = 0). Use
        // the container depth cached from `GetQHYCCDChipInfo` (8-bit if a model
        // ever rejects the 16-bit transfer), defaulting to 16 so MaxADU is never 0.
        //
        // A connect hands that cache over empty (C6), and the 16-bit default
        // below is for a camera that *reported* a depth of 0, not for one whose
        // depth nothing has read yet: answered during a handshake it would name
        // 65535 on a model whose container turns out to be 8 bits, a
        // valid-looking number that changes under the client when the connect
        // finishes.
        let bits = (*self.state.ccd_info.lock())
            .map(|c| c.bits_per_pixel)
            .ok_or(ASCOMError::VALUE_NOT_SET)?;
        Ok(max_adu_from_bits(if bits > 0 { bits } else { 16 }))
    }

    async fn sensor_name(&self) -> ASCOMResult<String> {
        self.ensure_connected()?;
        self.unique_id
            .split('-')
            .next()
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .ok_or_else(|| ASCOMError::invalid_operation("could not derive sensor name"))
    }

    // --- binning ----------------------------------------------------------------

    async fn bin_x(&self) -> ASCOMResult<u8> {
        self.ensure_connected()?;
        // The 1 a handshake settles on is published with the geometry it is
        // read at and the list a bin is checked against (C6). Answered from the
        // window before that, it would be a bin for a mode nothing has asked
        // the camera about yet.
        match self.state.bin.load(Ordering::Acquire) {
            BIN_UNPUBLISHED => Err(ASCOMError::VALUE_NOT_SET),
            bin => Ok(bin),
        }
    }

    async fn bin_y(&self) -> ASCOMResult<u8> {
        self.bin_x().await
    }

    async fn set_bin_x(&self, bin_x: u8) -> ASCOMResult<()> {
        // Read before anything else this request does — before the connected
        // check and before the caches it validates against. Read later, a
        // request that had already passed those would adopt whichever session
        // had begun by then and commit its own answer into it.
        let session = self.state.session();
        self.ensure_connected()?;
        // Cached, not written: the next exposure arms it (B1, R2).
        self.store_bin(session, bin_x)
    }

    async fn set_bin_y(&self, bin_y: u8) -> ASCOMResult<()> {
        self.set_bin_x(bin_y).await
    }

    async fn max_bin_x(&self) -> ASCOMResult<u8> {
        self.ensure_connected()?;
        self.state
            .valid_bins
            .lock()
            .iter()
            .copied()
            .max()
            .ok_or_else(|| ASCOMError::invalid_operation("no valid binning modes"))
    }

    async fn max_bin_y(&self) -> ASCOMResult<u8> {
        self.max_bin_x().await
    }

    async fn can_asymmetric_bin(&self) -> ASCOMResult<bool> {
        Ok(false)
    }

    // --- ROI (relaxed setters; validated at start_exposure) ---------------------

    async fn num_x(&self) -> ASCOMResult<u32> {
        self.ensure_connected()?;
        Ok(self.binned_roi()?.width)
    }

    async fn num_y(&self) -> ASCOMResult<u32> {
        self.ensure_connected()?;
        Ok(self.binned_roi()?.height)
    }

    async fn start_x(&self) -> ASCOMResult<u32> {
        self.ensure_connected()?;
        Ok(self.binned_roi()?.start_x)
    }

    async fn start_y(&self) -> ASCOMResult<u32> {
        self.ensure_connected()?;
        Ok(self.binned_roi()?.start_y)
    }

    async fn set_num_x(&self, num_x: u32) -> ASCOMResult<()> {
        // Before the connected check, not after: a request that passed that
        // check in one session and read the number afterwards would adopt
        // whichever session had begun by then, and commit its own into it.
        let session = self.state.session();
        self.ensure_connected()?;
        self.edit_roi(session, |area, bin| UnbinnedRoi {
            width: unbinned(num_x, bin),
            ..area
        })
    }

    async fn set_num_y(&self, num_y: u32) -> ASCOMResult<()> {
        let session = self.state.session();
        self.ensure_connected()?;
        self.edit_roi(session, |area, bin| UnbinnedRoi {
            height: unbinned(num_y, bin),
            ..area
        })
    }

    async fn set_start_x(&self, start_x: u32) -> ASCOMResult<()> {
        let session = self.state.session();
        self.ensure_connected()?;
        self.edit_roi(session, |area, bin| UnbinnedRoi {
            start_x: unbinned(start_x, bin),
            ..area
        })
    }

    async fn set_start_y(&self, start_y: u32) -> ASCOMResult<()> {
        let session = self.state.session();
        self.ensure_connected()?;
        self.edit_roi(session, |area, bin| UnbinnedRoi {
            start_y: unbinned(start_y, bin),
            ..area
        })
    }

    // --- exposure range ---------------------------------------------------------

    async fn exposure_min(&self) -> ASCOMResult<Duration> {
        self.ensure_connected()?;
        let (min, _, _) =
            (*self.state.exposure_range_us.lock()).ok_or(ASCOMError::INVALID_VALUE)?;
        // `Duration` takes the seconds directly, so the SDK's `f64` never has to
        // become an integer here; a value it cannot represent is an error rather
        // than a saturated number.
        Duration::try_from_secs_f64(min / 1_000_000.0).map_err(|_| ASCOMError::INVALID_VALUE)
    }

    async fn exposure_max(&self) -> ASCOMResult<Duration> {
        self.ensure_connected()?;
        let (_, max, _) =
            (*self.state.exposure_range_us.lock()).ok_or(ASCOMError::INVALID_VALUE)?;
        Duration::try_from_secs_f64(max / 1_000_000.0).map_err(|_| ASCOMError::INVALID_VALUE)
    }

    async fn exposure_resolution(&self) -> ASCOMResult<Duration> {
        self.ensure_connected()?;
        let (_, _, step) =
            (*self.state.exposure_range_us.lock()).ok_or(ASCOMError::INVALID_VALUE)?;
        Duration::try_from_secs_f64(step / 1_000_000.0).map_err(|_| ASCOMError::INVALID_VALUE)
    }

    // --- gain / offset ----------------------------------------------------------

    async fn gain(&self) -> ASCOMResult<i32> {
        self.ensure_connected()?;
        // The gain the next exposure arms, from the cache rather than the
        // camera (GO1) — the bargain `BinX` makes — so a read never waits on
        // the SDK behind a capture's readout.
        cached_value(&self.state.gain, "gain", "Gain")
    }

    async fn gain_min(&self) -> ASCOMResult<i32> {
        self.ensure_connected()?;
        cached_range(&self.state.gain).map(|(min, _)| min)
    }

    async fn gain_max(&self) -> ASCOMResult<i32> {
        self.ensure_connected()?;
        cached_range(&self.state.gain).map(|(_, max)| max)
    }

    async fn set_gain(&self, gain: i32) -> ASCOMResult<()> {
        // Before the connected check (see `set_bin_x`).
        let session = self.state.session();
        self.ensure_connected()?;
        // Cached, not written: the next exposure arms it (GO2, R2).
        self.store_gain(session, gain)
    }

    async fn offset(&self) -> ASCOMResult<i32> {
        self.ensure_connected()?;
        // As `gain`: the offset the next exposure arms (GO1).
        cached_value(&self.state.offset, "offset", "Offset")
    }

    async fn offset_min(&self) -> ASCOMResult<i32> {
        self.ensure_connected()?;
        cached_range(&self.state.offset).map(|(min, _)| min)
    }

    async fn offset_max(&self) -> ASCOMResult<i32> {
        self.ensure_connected()?;
        cached_range(&self.state.offset).map(|(_, max)| max)
    }

    async fn set_offset(&self, offset: i32) -> ASCOMResult<()> {
        // Before the connected check (see `set_bin_x`).
        let session = self.state.session();
        self.ensure_connected()?;
        // As `set_gain`: cached, not written (GO2, R2).
        self.store_offset(session, offset)
    }

    // --- readout modes ----------------------------------------------------------

    /// The mode the camera was last switched into, from the cache rather than
    /// the SDK: the SDK reports the mode it last *recorded*, which is not the
    /// camera's until an init has applied it (RM1, RM3).
    async fn readout_mode(&self) -> ASCOMResult<usize> {
        self.ensure_connected()?;
        let mode = (*self.state.readout_mode.lock()).ok_or(ASCOMError::VALUE_NOT_SET)?;
        // The SDK numbers modes in `u32`; ASCOM indexes `ReadoutModes` with a
        // `usize`.
        usize::try_from(mode).map_err(|_| ASCOMError::INVALID_OPERATION)
    }

    async fn readout_modes(&self) -> ASCOMResult<Vec<String>> {
        self.ensure_connected()?;
        self.state
            .readout_modes
            .lock()
            .clone()
            .ok_or(ASCOMError::VALUE_NOT_SET)
    }

    async fn set_readout_mode(&self, readout_mode: usize) -> ASCOMResult<()> {
        // Before the connected check (see `set_bin_x`).
        let session = self.state.session();
        self.ensure_connected()?;
        // The list is cached, so an index outside it is answered here, before
        // anything is claimed, whoever owns the device (B4) — as an unsupported
        // bin is (B1).
        let count = self
            .state
            .readout_modes
            .lock()
            .as_ref()
            .map(Vec::len)
            .ok_or(ASCOMError::VALUE_NOT_SET)?;
        let mode = u32::try_from(readout_mode)
            .ok()
            .filter(|_| readout_mode < count)
            .ok_or_else(|| {
                ASCOMError::invalid_value(format!(
                    "readout mode {readout_mode} out of range (0..{count})"
                ))
            })?;
        // A mode change re-initializes the camera (RM1), so it runs where a
        // dropped request cannot orphan the lock and the claim it takes (see
        // [`Self::detached`]).
        let device = self.clone();
        Self::detached(async move { device.switch_readout_mode(session, mode).await }).await
    }

    // --- sensor type / bayer ----------------------------------------------------

    /// The same `Option`-shaped probe as `HasShutter`, so it takes the same
    /// helper: its "no colour control" branch would otherwise answer
    /// `Monochrome` for a handle that has closed under it (E11).
    async fn sensor_type(&self) -> ASCOMResult<SensorType> {
        self.probe_handle(|h| {
            if h.is_control_available(ControlType::CamIsColor).is_none() {
                return Ok(SensorType::Monochrome);
            }
            match h.is_control_available(ControlType::CamColor) {
                Some(_) => Ok(SensorType::RGGB),
                None => Err(ASCOMError::INVALID_VALUE),
            }
        })
        .await
    }

    async fn bayer_offset_x(&self) -> ASCOMResult<u8> {
        self.ensure_connected()?;
        self.on_handle(|h| {
            let mode = bayer_pattern(h)?;
            Ok(bayer_offsets(mode).0)
        })
        .await
    }

    async fn bayer_offset_y(&self) -> ASCOMResult<u8> {
        self.ensure_connected()?;
        self.on_handle(|h| {
            let mode = bayer_pattern(h)?;
            Ok(bayer_offsets(mode).1)
        })
        .await
    }

    // --- cooling ----------------------------------------------------------------

    /// E11: without the connected check a closed handle answers a clean
    /// `Ok(false)`, "this camera has no cooler", about a camera the driver is
    /// not talking to. `probe_handle` is the check on both sides of the SDK
    /// hop, because absence and a dead handle arrive here as the same `None`.
    async fn can_set_ccd_temperature(&self) -> ASCOMResult<bool> {
        self.probe_handle(|h| Ok(h.is_control_available(ControlType::Cooler).is_some()))
            .await
    }

    async fn can_get_cooler_power(&self) -> ASCOMResult<bool> {
        self.can_set_ccd_temperature().await
    }

    async fn ccd_temperature(&self) -> ASCOMResult<f64> {
        self.ensure_connected()?;
        self.on_handle(|h| {
            cooler_available(h)?;
            sensor_temperature(h)
        })
        .await
    }

    async fn set_ccd_temperature(&self) -> ASCOMResult<f64> {
        self.ensure_connected()?;
        let stored_target = *self.state.target_temperature.lock();
        self.on_handle(move |h| {
            cooler_available(h)?;
            if let Some(target) = stored_target {
                return Ok(target);
            }
            sensor_temperature(h)
        })
        .await
    }

    async fn set_set_ccd_temperature(&self, set_ccd_temperature: f64) -> ASCOMResult<()> {
        let session = self.state.session();
        self.ensure_connected()?;
        // Behind a readout-mode change, which re-asserts the target in force
        // once its init is over: landing inside one, this target would be
        // overwritten by the one it replaced (RM4). Detached, so a dropped
        // request cannot let the lock go while its write is still inside the
        // SDK (see [`Self::detached`]).
        let device = self.clone();
        Self::detached(async move {
            let _controls = device.state.control_lock.lock().await;
            // A request queued behind the lock can outlive its session — a
            // disconnect and a reconnect fit in the wait — and must not reach
            // the camera the reconnect opened (C6).
            drop(device.commit_guard(session)?);
            let camera = device.unique_id.clone();
            device
                .on_handle(move |h| {
                    cooler_available(h)?;
                    if !(-273.15..=80.0).contains(&set_ccd_temperature) {
                        return Err(ASCOMError::invalid_value(format!(
                            "target temperature {set_ccd_temperature} outside [-273.15, 80]"
                        )));
                    }
                    let sent = h.set_target_temperature_celsius(set_ccd_temperature);
                    log_cooler_command(&camera, ControlType::Cooler, set_ccd_temperature, &sent);
                    sent.map_err(|_| {
                        ASCOMError::invalid_operation("failed to set target temperature")
                    })
                })
                .await?;
            *device.state.target_temperature.lock() = Some(set_ccd_temperature);
            Ok(())
        })
        .await
    }

    async fn cooler_on(&self) -> ASCOMResult<bool> {
        self.ensure_connected()?;
        self.on_handle(|h| cooler_available(h)).await?;
        Ok(self.state.cooler_engaged.load(Ordering::Acquire))
    }

    async fn set_cooler_on(&self, cooler_on: bool) -> ASCOMResult<()> {
        let session = self.state.session();
        self.ensure_connected()?;
        // Detached, so a dropped request cannot let the lock go while its write
        // is still inside the SDK, nor skip the state stores after it.
        let device = self.clone();
        Self::detached(async move {
            // Behind a readout-mode change, as `set_set_ccd_temperature` is:
            // inside one, a switch-off could be undone by the change's
            // re-assertion, or an engagement stopped by its init with nothing
            // to put it back (RM4).
            let _controls = device.state.control_lock.lock().await;
            // Only in the session it was made in, as `set_set_ccd_temperature`
            // (C6) — which makes that session the one this write runs in, and
            // the one a readout-mode change will re-assert the cooler for.
            drop(device.commit_guard(session)?);
            let cached_target = *device.state.target_temperature.lock();
            let camera = device.unique_id.clone();
            let engaged_at = device
                .on_handle(move |h| {
                    cooler_available(h)?;
                    if !cooler_on {
                        let sent = h.set_manual_cooler_pwm(0.0);
                        log_cooler_command(&camera, ControlType::ManualPWM, 0.0, &sent);
                        sent.map_err(|_| {
                            ASCOMError::invalid_operation("failed to set cooler state")
                        })?;
                        return Ok(None);
                    }
                    // Engage the SDK's auto-regulation via
                    // `set_target_temperature_celsius` (`ControlType::Cooler`) at
                    // the stored target — `set_manual_cooler_pwm`
                    // (`ControlType::ManualPWM`) instead pins a fixed duty cycle
                    // and does not regulate — falling back to the current CCD
                    // temperature if SetCCDTemperature was never called, or to
                    // a fixed setpoint when the reading cannot be one (K4).
                    let target = cached_target.unwrap_or_else(|| reading_setpoint(h));
                    let sent = h.set_target_temperature_celsius(target);
                    log_cooler_command(&camera, ControlType::Cooler, target, &sent);
                    sent.map_err(|_| ASCOMError::invalid_operation("failed to set cooler state"))?;
                    Ok(Some(target))
                })
                .await?;
            if let Some(target) = engaged_at {
                *device.state.target_temperature.lock() = Some(target);
            }
            device
                .state
                .cooler_session
                .store(if cooler_on { session } else { 0 }, Ordering::Release);
            device
                .state
                .cooler_engaged
                .store(cooler_on, Ordering::Release);
            Ok(())
        })
        .await
    }

    async fn cooler_power(&self) -> ASCOMResult<f64> {
        self.ensure_connected()?;
        let pwm = self
            .on_handle(|h| {
                cooler_available(h)?;
                h.cooler_power_raw().map_err(|_| ASCOMError::INVALID_VALUE)
            })
            .await?;
        Ok(pwm / 255.0 * 100.0)
    }

    // --- shutter / capability flags ---------------------------------------------

    /// Same probe, same reason as `CanSetCCDTemperature` (E11): a mechanical
    /// shutter is the camera's property, not the driver's, and the driver
    /// cannot see it without a handle.
    async fn has_shutter(&self) -> ASCOMResult<bool> {
        self.probe_handle(|h| {
            Ok(h.is_control_available(ControlType::CamMechanicalShutter)
                .is_some())
        })
        .await
    }

    /// E11: `true` here is a promise to abort, and while disconnected there is
    /// no device to abort on — `AbortExposure` itself refuses, so answering
    /// would contradict it.
    async fn can_abort_exposure(&self) -> ASCOMResult<bool> {
        self.ensure_connected()?;
        Ok(true)
    }

    /// The other half of E11: this driver never implements a data-preserving
    /// stop (E8) or pulse guiding, on any model and whatever the connection
    /// state, so these two answer for the driver rather than for a device and
    /// take no check.
    async fn can_stop_exposure(&self) -> ASCOMResult<bool> {
        Ok(false)
    }

    async fn can_pulse_guide(&self) -> ASCOMResult<bool> {
        Ok(false)
    }

    // --- exposure state ---------------------------------------------------------

    /// The exposure state is a *session's* state, and this is the first of the
    /// five members that report it (E10). Each takes the connected check for the
    /// same reason: the state is cleared at the start of a connect (C6) and
    /// nowhere else, so answering it while disconnected answers from the session
    /// that has ended — `Error` for a camera that has no error, `Idle` for one
    /// nobody can expose. The capability probes beside them take the check for a
    /// related reason (E11): a driver holding no handle cannot describe the
    /// camera on the other end of one either. `Connected` is the member a client
    /// reads to find out which it is looking at.
    async fn camera_state(&self) -> ASCOMResult<CameraState> {
        self.ensure_connected()?;
        if self.state.last_error.lock().is_some() {
            return Ok(CameraState::Error);
        }
        if self.state.exposure_in_flight() {
            return Ok(CameraState::Exposing);
        }
        Ok(CameraState::Idle)
    }

    /// `ImageArray` is read straight after this one and takes the same check, so
    /// without it here the pair contradict each other across a disconnect: ready
    /// beside a frame that refuses (E10).
    async fn image_ready(&self) -> ASCOMResult<bool> {
        self.ensure_connected()?;
        Ok(self.state.image_ready.load(Ordering::Acquire) && !self.state.exposure_in_flight())
    }

    async fn percent_completed(&self) -> ASCOMResult<u8> {
        // E10: the idle branch below answers from cached state without touching
        // the SDK, so the check has to be here — `on_handle`'s own rewrite only
        // covers the in-flight branch.
        self.ensure_connected()?;
        if !self.state.exposure_in_flight() {
            // Idle: 100, or 0 in the Error state (so a camera reporting
            // CameraState::Error never also reports 100% complete).
            return Ok(if self.state.last_error.lock().is_some() {
                0
            } else {
                100
            });
        }
        // A zero expected duration has no ratio to report. `NonZeroU64` carries
        // that answer down into the division below, so the guard and the divisor
        // are one fact rather than two that could drift apart.
        let expected = self.state.expected_duration_us.load(Ordering::Acquire);
        let Some(expected) = NonZeroU64::new(expected) else {
            return Ok(0);
        };
        // `get_remaining_exposure_us` reads 0 both just-before the SDK exposure
        // actually begins and at completion; while still in flight, never report
        // 100 (that is reserved for the Idle/ready state above).
        let remaining = u64::from(
            self.on_handle(|h| {
                h.get_remaining_exposure_us()
                    .map_err(|_| ASCOMError::invalid_operation("failed to read remaining exposure"))
            })
            .await?,
        );
        let done = expected.get().saturating_sub(remaining);
        // Never 100 while in flight — that answer belongs to the Idle/ready
        // state above, and the cap is shared with the sibling drivers.
        Ok(camera_core::progress_percent(
            Duration::from_micros(done),
            Duration::from_micros(expected.get()),
        ))
    }

    /// `VALUE_NOT_SET` means *this session has not exposed yet*, so the
    /// connected check comes first (E10): without it, the answer between a
    /// disconnect and the next connect is the ended session's frame rather than
    /// either of the two things a client can act on.
    async fn last_exposure_start_time(&self) -> ASCOMResult<SystemTime> {
        self.ensure_connected()?;
        (*self.state.last_exposure_start_time.lock()).ok_or(ASCOMError::VALUE_NOT_SET)
    }

    async fn last_exposure_duration(&self) -> ASCOMResult<Duration> {
        self.ensure_connected()?;
        // Return the stored Duration as-is; round-tripping through secs_f64 only
        // introduces floating-point rounding (the value is already exact).
        (*self.state.last_exposure_duration.lock()).ok_or(ASCOMError::VALUE_NOT_SET)
    }

    async fn image_array(&self) -> ASCOMResult<ImageArray> {
        self.ensure_connected()?;
        let last_error = self.state.last_error.lock().clone();
        if let Some(msg) = last_error {
            return Err(ASCOMError::new(UNSPECIFIED_ERROR, msg));
        }
        // ASCOM: `ImageArray` is only valid once `ImageReady` is true. Mirror the
        // `image_ready()` condition (a frame is committed and no exposure is in
        // flight) and error otherwise, so a client can never read a stale frame
        // from a previous exposure during a new capture or after an abort.
        let ready =
            self.state.image_ready.load(Ordering::Acquire) && !self.state.exposure_in_flight();
        if !ready {
            return Err(ASCOMError::invalid_operation(
                "no image available; ImageReady is false",
            ));
        }
        self.state
            .last_image
            .lock()
            .clone()
            .ok_or(ASCOMError::VALUE_NOT_SET)
    }

    // --- exposure control -------------------------------------------------------

    async fn start_exposure(&self, duration: Duration, light: bool) -> ASCOMResult<()> {
        // Before the connected check and before the caches the geometry below
        // comes out of: the claim is taken in this session or not at all.
        let session = self.state.session();
        self.ensure_connected()?;
        if let Some(holder) = self.state.holder() {
            return Err(busy(&holder));
        }

        let exposure_us = (duration.as_secs_f64() * 1_000_000.0).round();

        // Claim the device and give this capture its cancel channel in ONE
        // critical section (lose the race → already exposing, E2). Installing
        // the channel *is* the claim, so there is no interval in which the
        // device counts as exposing while an abort would find nothing to
        // signal — and the generation bump rides in the same section, under the
        // lock every other transition takes, so a concurrent `cancel_exposure`
        // lands wholly before this exposure exists (and is the no-op it should
        // be) or wholly after it, with full effect.
        let (claim, generation) = {
            // Outermost of this section's locks. A connect clears the caches and
            // bumps the session under the same one, so it cannot land between
            // the check below and the claim that check guards — and without the
            // check, a request that measured its exposure against the session
            // before a reconnect could claim the handle the reconnect has just
            // opened. Order is `cache_commit_lock` → `result_lock` →
            // `in_flight_capture`; nothing takes them the other way round.
            let _commit = self.commit_guard(session)?;
            // The duration is checked against the exposure range here, in the
            // section that claims the device, rather than ahead of it: a
            // readout-mode change republishes the range (RM1) under this lock,
            // so a range read earlier could belong to a mode the camera has
            // left by the time this exposure owns it.
            let (min_us, max_us, _) =
                (*self.state.exposure_range_us.lock()).ok_or(ASCOMError::INVALID_VALUE)?;
            if exposure_us < min_us || exposure_us > max_us {
                return Err(ASCOMError::invalid_value(format!(
                    "exposure {exposure_us}us outside [{min_us}, {max_us}]"
                )));
            }
            let _guard = self.state.result_lock.lock();
            let mut slot = self.state.in_flight_capture.lock();
            if let Some(holder) = slot.as_ref() {
                return Err(busy(holder));
            }
            let generation = self
                .state
                .exposure_generation
                .fetch_add(1, Ordering::AcqRel)
                + 1;
            let claim = Arc::new(CaptureCancel::new(Owner::Exposure { length: duration }));
            *slot = Some(Arc::clone(&claim));
            // The device is claimed and the channel an abort signals is in
            // place: everything an abort needs exists, so the section ends here.
            drop(slot);
            (claim, generation)
        };
        debug!(camera = %self.unique_id, owner = %claim.owner, "the device is claimed");

        // The device is claimed from here on, so the rest of the arming runs
        // where dropping this request cannot orphan it (see [`Self::detached`]).
        let device = self.clone();
        Self::detached(async move {
            device
                .arm_and_launch(claim, generation, session, exposure_us, duration, light)
                .await
        })
        .await
    }

    async fn abort_exposure(&self) -> ASCOMResult<()> {
        self.ensure_connected()?;
        // Returns only once the capture task is out of the SDK and the device has
        // been told to stop, so a client that aborts and immediately re-exposes
        // cannot collide with the previous frame's SDK calls.
        // Cancelling owns the device from the drain through the SDK cancel, so
        // it runs where dropping this request cannot leave it half-done (see
        // [`Self::detached`]).
        let device = self.clone();
        Self::detached(async move { device.cancel_exposure().await }).await
    }

    async fn stop_exposure(&self) -> ASCOMResult<()> {
        Err(ASCOMError::NOT_IMPLEMENTED)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::backend::mock::{drop_once_parked, MockCameraHandle, MockFilterWheelHandle};
    use crate::filterwheel::QhyFilterWheelDevice;
    use qhyccd_rs::CCDChipInfo;
    use std::sync::atomic::Ordering;

    fn area(start_x: u32, start_y: u32, width: u32, height: u32) -> CCDChipArea {
        CCDChipArea {
            start_x,
            start_y,
            width,
            height,
        }
    }

    /// A camera with a second readout mode whose sensor is not the first's —
    /// the shape of a QHY600M's hardware 3x3 mode, at the mock's scale: a
    /// 1024x682 chip of 7.2 µm pixels whose readable area starts 8 columns in.
    /// The mock takes that sensor on only when an init runs with the mode
    /// recorded, as the SDK does, so a driver that skipped the init would go on
    /// reading mode 0's chip.
    fn two_mode_mock() -> MockCameraHandle {
        MockCameraHandle::default().with_readout_mode(
            "Bin3*3Mode (hardware)",
            CCDChipInfo {
                chip_width: 7372.8,
                chip_height: 4910.4,
                image_width: 1024,
                image_height: 682,
                pixel_width: 7.2,
                pixel_height: 7.2,
                bits_per_pixel: 16,
            },
            area(8, 0, 1016, 682),
        )
    }

    async fn connected_device(handle: MockCameraHandle) -> QhyCameraDevice {
        let device = QhyCameraDevice::new(Arc::new(handle), None);
        device.connect().await.unwrap();
        device
    }

    /// Like [`connected_device`] but keeps a handle to the mock, so a test can
    /// inspect which SDK calls the driver made and when.
    async fn connected_device_with_handle(
        handle: MockCameraHandle,
    ) -> (QhyCameraDevice, Arc<MockCameraHandle>) {
        let handle = Arc::new(handle);
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None);
        device.connect().await.unwrap();
        (device, handle)
    }

    /// Like [`connected_device_with_handle`], with a [`SMALL_FRAME`]-square
    /// sub-frame set. Unpacking the full 3072x2048 frame costs about 0.1 s of
    /// CPU in a debug build, and the binary's CPU is what a loaded runner
    /// divides between its tests, so a test whose subject is not the frame's
    /// geometry reads out a small one.
    async fn connected_with_small_frame(
        handle: MockCameraHandle,
    ) -> (QhyCameraDevice, Arc<MockCameraHandle>) {
        let (device, handle) = connected_device_with_handle(handle).await;
        set_small_frame(&device).await;
        (device, handle)
    }

    /// The side of the sub-frame [`set_small_frame`] sets.
    const SMALL_FRAME: u32 = 64;

    async fn set_small_frame(device: &QhyCameraDevice) {
        device.set_num_x(SMALL_FRAME).await.unwrap();
        device.set_num_y(SMALL_FRAME).await.unwrap();
    }

    /// Blocks until the mock is actually executing its readout.
    ///
    /// Sleeping a fixed budget instead does not establish this: CI overcommits
    /// CPU deliberately (`.bazelrc`: `--local_resources=cpu=HOST_CPUS*2`), so a
    /// starved test can wake past the whole readout and assert against a window
    /// that has already closed. Pair with
    /// [`MockCameraHandle::hold_readout`](crate::backend::mock::MockCameraHandle::hold_readout)
    /// so the window cannot close while the test is inside it.
    async fn await_readout(handle: &MockCameraHandle) {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !handle.is_in_readout() {
            assert!(
                std::time::Instant::now() < deadline,
                "the readout never started"
            );
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    /// Blocks until the mock is actually executing its close, on the same terms
    /// as [`await_readout`]: a fixed sleep would assert against a window that
    /// may already have closed.
    async fn await_close(handle: &MockCameraHandle) {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !handle.is_in_close() {
            assert!(
                std::time::Instant::now() < deadline,
                "the close never started"
            );
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    /// Blocks until the mock is actually executing an `init`, on the same terms
    /// as [`await_close`] — a connect's handshake, which has opened the handle by
    /// then and published none of its caches (the window C6 is about), or a
    /// readout-mode change, which owns the device and the connection (RM1).
    async fn await_init(handle: &MockCameraHandle) {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !handle.is_in_init() {
            assert!(
                std::time::Instant::now() < deadline,
                "the init never started"
            );
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    /// Blocks until a connect is parked inside `open`, before it has published
    /// the connected flag — the window every other request still reads as closed.
    async fn await_open(handle: &MockCameraHandle) {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !handle.is_in_open() {
            assert!(
                std::time::Instant::now() < deadline,
                "the connect never reached the open"
            );
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    /// Blocks until the mock is executing the handshake's offset range read, on
    /// the same terms as [`await_close`]. It is the connect's last question to
    /// the device — exposure range, then the gain and its range, then the
    /// offset and its range — so the connect has read everything and published
    /// nothing.
    async fn await_offset_range(handle: &MockCameraHandle) {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !handle.is_in_offset_range() {
            assert!(
                std::time::Instant::now() < deadline,
                "the handshake never reached its offset range read"
            );
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    /// Blocks until the capture task has actually polled the camera for its
    /// remaining exposure time, so a test reading progress does so with the
    /// capture demonstrably in its wait rather than before it has started.
    async fn await_remaining_poll(handle: &MockCameraHandle) {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while handle.remaining_calls.load(Ordering::SeqCst) == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "the capture never polled the remaining exposure time"
            );
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    /// Blocks until the mock is actually executing the arming `set_roi`, on the
    /// same terms as [`await_close`].
    async fn await_set_roi(handle: &MockCameraHandle) {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !handle.is_in_set_roi() {
            assert!(
                std::time::Instant::now() < deadline,
                "the arming call never started"
            );
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    /// Takes one frame and waits for it to land, for a test asking what an
    /// exposure sent the camera.
    async fn take_a_frame(device: &QhyCameraDevice) {
        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        assert!(
            device.wait_until_drained(Duration::from_secs(30)).await,
            "capture task did not drain in time"
        );
    }

    /// Blocks until `claim` has been asked to stop. `what` names it, so a test
    /// that never gets there says which side of the hand-over went missing
    /// rather than just timing out.
    async fn await_requested(claim: &CaptureCancel, what: &str) {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !claim.is_requested() {
            assert!(
                std::time::Instant::now() < deadline,
                "{what} was never asked to stop"
            );
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    // --- pure helpers -----------------------------------------------------------

    #[test]
    fn max_adu_is_two_pow_bits_minus_one() {
        assert_eq!(max_adu_from_bits(16), 65535);
        assert_eq!(max_adu_from_bits(8), 255);
        // Saturating, not panicking, at 32 bits.
        assert_eq!(max_adu_from_bits(32), u32::MAX);
    }

    #[test]
    fn a_client_set_zero_survives_the_binned_view_into_the_error_it_earned() {
        // The derivation and its full case list live in
        // `rusty-photon-camera-core`; what this pins is that the two halves
        // are wired together through the `CCDChipArea` conversion — a 0 the
        // client set survives the bin change, and `StartExposure` still answers
        // about that 0.
        let view = from_roi(UnbinnedRoi::default().binned(2));
        assert_eq!((view.width, view.height), (0, 0));
        let err = check_geometry(view, 3072, 2048, 2).unwrap_err();
        assert!(err.message.contains("greater than 0"), "{}", err.message);
    }

    #[test]
    fn geometry_requires_even_extents_on_both_axes() {
        // The rule set, its order, and the bounds arithmetic are the shared
        // crate's; what is this driver's is the multiples. A width a sibling
        // would reject for its `% 8` rule is fine here, an odd one is not —
        // on either axis, because a QHY600M drops the last column of an odd
        // width just as it drops the last row of an odd height (R4).
        check_geometry(area(0, 0, 100, 48), 3072, 2048, 1).unwrap();
        check_geometry(area(0, 0, 12, 48), 3072, 2048, 1).unwrap();
        for odd in [area(0, 0, 101, 48), area(0, 0, 100, 47)] {
            let err = check_geometry(odd, 3072, 2048, 1).unwrap_err();
            assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE);
            assert!(err.message.contains("multiple of 2"), "{}", err.message);
        }
        // The conversion carries all four fields, so a bound is still enforced.
        let err = check_geometry(area(3000, 0, 100, 48), 3072, 2048, 1).unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE);
        assert!(err.message.contains("StartX + NumX"), "{}", err.message);
    }

    #[test]
    fn sdk_coordinates_add_the_effective_origin_in_the_bins_units() {
        let effective = area(24, 0, 3048, 2048);
        // The client's full frame is the effective area where the chip has it.
        assert_eq!(
            to_sdk_coordinates(full_frame(effective.width, effective.height), effective, 1),
            area(24, 0, 3048, 2048)
        );
        assert_eq!(
            to_sdk_coordinates(area(10, 5, 100, 50), effective, 1),
            area(34, 5, 100, 50)
        );
        // At bin 2 the margin is 12 binned columns wide.
        assert_eq!(
            to_sdk_coordinates(area(10, 5, 100, 50), effective, 2),
            area(22, 5, 100, 50)
        );
        // A sensor with no margin is addressed exactly as the client did.
        assert_eq!(
            to_sdk_coordinates(area(10, 5, 100, 50), area(0, 0, 3072, 2048), 2),
            area(10, 5, 100, 50)
        );
        // A zero bin cannot arrive here (R-order reports it first), but the
        // translation is total anyway.
        assert_eq!(
            to_sdk_coordinates(area(0, 0, 1, 1), effective, 0),
            area(24, 0, 1, 1)
        );
    }

    /// The offsets come from the shared crate, so these values are not a
    /// restatement of anything in this file — they pin the vendor mapping end
    /// to end. `GRBG` and `GBRG` are the pair worth having a test for: they are
    /// anagrams and their offsets are transposes of each other.
    #[test]
    fn bayer_offset_mapping() {
        assert_eq!(bayer_offsets(BayerPattern::RGGB), (0, 0));
        assert_eq!(bayer_offsets(BayerPattern::GBRG), (0, 1));
        assert_eq!(bayer_offsets(BayerPattern::GRBG), (1, 0));
        assert_eq!(bayer_offsets(BayerPattern::BGGR), (1, 1));
    }

    #[test]
    fn to_image_array_16bit_has_width_major_axes() {
        let image = ImageData {
            data: vec![0u8; 64 * 48 * 2],
            width: 64,
            height: 48,
            bits_per_pixel: 16,
            channels: 1,
        };
        let array = to_image_array(image).unwrap();
        // ASCOM [x][y]: first axis = width.
        assert_eq!(array.dim().0, 64);
        assert_eq!(array.dim().1, 48);
    }

    #[test]
    fn to_image_array_16bit_reads_the_wire_order() {
        // The camera puts 16-bit pixels on the wire low byte first, so `34 12`
        // is 0x1234. This pins the driver's route into the shared unpack; the
        // wire contract itself is pinned there.
        let mut data = vec![0u8; 64 * 48 * 2];
        data[0] = 0x34;
        data[1] = 0x12;
        let image = ImageData {
            data,
            width: 64,
            height: 48,
            bits_per_pixel: 16,
            channels: 1,
        };
        let array = to_image_array(image).unwrap();
        assert_eq!(array[(0, 0, 0)], 0x1234_i32);
    }

    #[test]
    fn to_image_array_rejects_multichannel() {
        let image = ImageData {
            data: vec![0u8; 64 * 48 * 4],
            width: 64,
            height: 48,
            bits_per_pixel: 16,
            channels: 4,
        };
        assert!(to_image_array(image).is_err());
    }

    #[test]
    fn to_image_array_8bit_has_width_major_axes() {
        let image = ImageData {
            data: vec![0u8; 64 * 48],
            width: 64,
            height: 48,
            bits_per_pixel: 8,
            channels: 1,
        };
        let array = to_image_array(image).unwrap();
        assert_eq!(array.dim().0, 64);
        assert_eq!(array.dim().1, 48);
    }

    #[test]
    fn to_image_array_rejects_undersized_buffers() {
        for bits in [8, 16] {
            let image = ImageData {
                data: vec![0u8; 10], // far too small for a 64×48 frame
                width: 64,
                height: 48,
                bits_per_pixel: bits,
                channels: 1,
            };
            let err = to_image_array(image).unwrap_err();
            assert!(
                err.contains("buffer too small"),
                "{bits}-bit undersized buffer must be rejected: {err}"
            );
        }
    }

    // --- device behaviour via the mock seam -------------------------------------

    #[tokio::test]
    async fn connect_caches_geometry_and_limits() {
        let device = connected_device(MockCameraHandle::default()).await;
        assert_eq!(device.camera_x_size().await.unwrap(), 3072);
        assert_eq!(device.camera_y_size().await.unwrap(), 2048);
        assert_eq!(device.max_adu().await.unwrap(), 65535);
        assert_eq!(device.max_bin_x().await.unwrap(), 2);
        assert!(!device.can_asymmetric_bin().await.unwrap());
        assert_eq!(device.sensor_type().await.unwrap(), SensorType::Monochrome);
        assert!(!device.has_shutter().await.unwrap());
    }

    #[tokio::test]
    async fn max_adu_is_container_depth_independent_of_actual_bits() {
        // MaxADU must track the 16-bit *transfer container* (GetQHYCCDChipInfo bpp,
        // 16 in the mock), never the sensor's OutputDataActualBits: the SDK
        // left-shifts raw data to fill the container (SDK manual §14). So whether
        // the sensor reports a real depth (14) or the QHY5III715C's bogus 0, MaxADU
        // is 65535 — and is never the 2^0 - 1 = 0 that ConformU fails as below
        // its minimum.
        for actual_bits in [0.0, 12.0, 14.0] {
            let handle = MockCameraHandle::default()
                .with_param(ControlType::OutputDataActualBits, actual_bits);
            let device = connected_device(handle).await;
            assert_eq!(
                device.max_adu().await.unwrap(),
                65535,
                "actual_bits={actual_bits} must not change the 16-bit container MaxADU"
            );
        }
    }

    #[tokio::test]
    async fn failed_connect_leaves_camera_closed() {
        // C2: a handshake failure after open() must not leave the camera open.
        let handle = MockCameraHandle::default();
        handle.fail_handshake.store(true, Ordering::SeqCst);
        let device = QhyCameraDevice::new(Arc::new(handle), None);
        let err = device.set_connected(true).await.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::NOT_CONNECTED);
        assert!(!device.connected().await.unwrap());
    }

    /// C2, C6: a connect whose handshake fails and whose close then fails too
    /// still answers with the handshake's error, reads disconnected — the close
    /// clears the connected flag before the SDK call — and hands the device
    /// back, so the next connect is not refused as busy.
    #[tokio::test]
    async fn a_failed_connect_whose_close_also_fails_hands_the_device_back() {
        let handle = Arc::new(MockCameraHandle::default());
        handle.fail_handshake.store(true, Ordering::SeqCst);
        handle.fail_close.store(true, Ordering::SeqCst);
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None);

        let err = device.set_connected(true).await.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::NOT_CONNECTED);
        assert!(!device.connected().await.unwrap());
        assert!(
            !device.state.exposure_in_flight(),
            "a failed connect kept the device claimed"
        );

        handle.fail_handshake.store(false, Ordering::SeqCst);
        handle.fail_close.store(false, Ordering::SeqCst);
        device.set_connected(true).await.unwrap();
        assert!(device.connected().await.unwrap());
    }

    #[tokio::test]
    async fn connecting_to_a_binned_camera_reports_a_full_frame() {
        // `get_effective_area` answers for the binning the camera is in, and the
        // SDK keeps what the last session left. A connect that only *claims*
        // 1x1 would cache a half-width frame and report it as the full one.
        let mock = Arc::new(MockCameraHandle::default());
        mock.preset_bin(2, 2);
        let device = QhyCameraDevice::new(mock.clone(), None);
        device.set_connected(true).await.unwrap();

        assert_eq!(
            mock.bin(),
            (1, 1),
            "connect left the camera binned while telling clients it was 1x1"
        );
        assert_eq!(device.bin_x().await.unwrap(), 1);
        let full = device.camera_x_size().await.unwrap();
        assert_eq!(
            device.num_x().await.unwrap(),
            full,
            "NumX must be the full frame at bin 1, not the previous session's binned width"
        );
        assert_eq!(
            device.num_y().await.unwrap(),
            device.camera_y_size().await.unwrap()
        );
    }

    /// C8: a burst of `Connect` requests is one connect. Parked before the open
    /// publishes, all four read a closed handle — the state that, unserialized,
    /// has each of them conclude a connect is needed and send its own dozen SDK
    /// calls down the one handle the camera shares with its CFW.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_burst_of_connects_runs_one_handshake() {
        let handle = Arc::new(MockCameraHandle::default());
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None);

        handle.hold_open();
        let connects = (0..4_u8)
            .map(|_| {
                let device = device.clone();
                tokio::spawn(async move { device.set_connected(true).await })
            })
            .collect::<Vec<_>>();
        await_open(&handle).await;
        handle.release_open();
        for connect in connects {
            connect.await.unwrap().unwrap();
        }

        assert!(device.connected().await.unwrap());
        assert_eq!(
            handle.init_calls.load(Ordering::SeqCst),
            1,
            "the three behind the first found the camera already where they wanted it"
        );
        assert_eq!(
            device.bin_x().await.unwrap(),
            1,
            "and the one handshake that did run published"
        );
    }

    /// C8 under cancellation: the transition owns the connection from a task of
    /// its own, so a client that goes away mid-connect does not hand the
    /// connection to the next request while the SDK calls its guard was ordering
    /// are still running. Held in the request future instead, the guard drops the
    /// instant the request does — and `spawn_blocking` work carries on regardless.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_cancelled_connect_holds_the_connection_until_its_handshake_is_done() {
        let lifecycle = Arc::new(tokio::sync::Mutex::new(()));
        let handle = Arc::new(MockCameraHandle::default().with_lifecycle(Arc::clone(&lifecycle)));
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None);

        // Drop the request future while the handshake is parked in the SDK —
        // which is what an Alpaca client going away does to it.
        let hold = handle.hold_open_until_dropped();
        drop_once_parked(device.set_connected(true), || handle.is_in_open()).await;
        assert!(
            lifecycle.try_lock().is_err(),
            "a cancelled request must not give the connection back while the handshake it guards is still running"
        );

        // The detached task runs on and finishes the job it took the connection
        // for. Wait for the *handshake*, not for `Connected`: `open()` makes the
        // handle report open before the handshake behind it has published
        // anything (C6), so waiting on `Connected` would race the publication the
        // assertions below read — `init_calls` still 0, `BinX` still unset.
        // `BinX` answering at all is the commit, so it is the honest gate.
        drop(hold);
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while device.bin_x().await.is_err() {
            assert!(
                std::time::Instant::now() < deadline,
                "the detached connect never published"
            );
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert!(device.connected().await.unwrap());
        assert_eq!(
            handle.init_calls.load(Ordering::SeqCst),
            1,
            "the cancelled request's own handshake is the one that ran"
        );
        assert_eq!(device.bin_x().await.unwrap(), 1, "and it published");
    }

    /// C8 across devices: the Camera and the CFW are two ASCOM devices on one
    /// `OpenQHYCCD`, and they take the *same* lock. A lock per device would order
    /// each device's own requests and leave exactly this pair free to collide —
    /// the camera asking `SetQHYCCDStreamMode` / `InitQHYCCD` while the wheel
    /// asks `CfwSlotsNum`, two threads in the SDK on one handle.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_wheel_connect_waits_for_a_camera_connect_on_the_same_handle() {
        let lifecycle = Arc::new(tokio::sync::Mutex::new(()));
        let camera_handle =
            Arc::new(MockCameraHandle::default().with_lifecycle(Arc::clone(&lifecycle)));
        let wheel_handle = Arc::new(
            MockFilterWheelHandle::new("SIM-QHY178M", 7).with_lifecycle(Arc::clone(&lifecycle)),
        );
        let camera = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&camera_handle), None);
        let wheel = QhyFilterWheelDevice::new(
            Arc::<MockFilterWheelHandle>::clone(&wheel_handle),
            None,
            None,
        );

        // Park the camera's connect where it holds the connection and has
        // published nothing.
        camera_handle.hold_open();
        let connecting_camera = {
            let camera = camera.clone();
            tokio::spawn(async move { camera.set_connected(true).await })
        };
        await_open(&camera_handle).await;
        assert!(
            lifecycle.try_lock().is_err(),
            "the parked camera connect should be holding the connection's lock"
        );

        let connecting_wheel = {
            let wheel = wheel.clone();
            tokio::spawn(async move { wheel.set_connected(true).await })
        };
        // Freed from the lock the wheel handshakes in microseconds, so a window
        // this wide with nothing on the counter is the wheel waiting.
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert_eq!(
            wheel_handle.handshake_calls.load(Ordering::SeqCst),
            0,
            "the wheel handshook while the camera still held the connection"
        );

        camera_handle.release_open();
        connecting_camera.await.unwrap().unwrap();
        connecting_wheel.await.unwrap().unwrap();

        assert!(camera.connected().await.unwrap());
        assert!(wheel.connected().await.unwrap());
        assert_eq!(
            wheel_handle.handshake_calls.load(Ordering::SeqCst),
            1,
            "and it handshook once, after the camera was done"
        );
    }

    /// C8 across devices, the other direction: a **disconnect** owns the shared
    /// connection too, for the whole of its close — the longest any transition
    /// holds it, since `CloseQHYCCD` runs a second on real hardware. A camera
    /// connect issued into that window waits rather than opening the handle
    /// underneath a close that is still running.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_camera_connect_waits_for_a_wheel_disconnect_on_the_same_handle() {
        let lifecycle = Arc::new(tokio::sync::Mutex::new(()));
        let camera_handle =
            Arc::new(MockCameraHandle::default().with_lifecycle(Arc::clone(&lifecycle)));
        let wheel_handle = Arc::new(
            MockFilterWheelHandle::new("SIM-QHY178M", 7).with_lifecycle(Arc::clone(&lifecycle)),
        );
        let camera = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&camera_handle), None);
        let wheel = QhyFilterWheelDevice::new(
            Arc::<MockFilterWheelHandle>::clone(&wheel_handle),
            None,
            None,
        );
        wheel.set_connected(true).await.unwrap();

        // Park the wheel inside its close, holding the connection.
        wheel_handle.hold_close();
        let disconnecting = {
            let wheel = wheel.clone();
            tokio::spawn(async move { wheel.set_connected(false).await })
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !wheel_handle.is_in_close() {
            assert!(
                std::time::Instant::now() < deadline,
                "the disconnect never reached the close"
            );
            tokio::time::sleep(Duration::from_millis(1)).await;
        }

        let connecting = {
            let camera = camera.clone();
            tokio::spawn(async move { camera.set_connected(true).await })
        };
        // Freed from the lock the camera opens and handshakes in microseconds, so
        // this window with nothing on the counter is the camera waiting.
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert_eq!(
            camera_handle.init_calls.load(Ordering::SeqCst),
            0,
            "the camera handshook while the wheel's close still held the connection"
        );
        assert!(
            !camera.connected().await.unwrap(),
            "and it had not opened the handle either"
        );

        wheel_handle.release_close();
        disconnecting.await.unwrap().unwrap();
        connecting.await.unwrap().unwrap();

        assert!(!wheel.connected().await.unwrap());
        assert!(camera.connected().await.unwrap());
        assert_eq!(
            camera_handle.init_calls.load(Ordering::SeqCst),
            1,
            "and it handshook once, after the close was done"
        );
    }

    /// C8 for disconnects: a burst of `Disconnect` requests is one close. Each
    /// reads the device's state behind the lifecycle lock, so the three behind
    /// the first find the camera already closed and never reach the SDK.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_burst_of_disconnects_closes_once() {
        let handle = Arc::new(MockCameraHandle::default());
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None);
        device.set_connected(true).await.unwrap();
        let closes = handle.close_calls.load(Ordering::SeqCst);

        let disconnects = (0..4_u8)
            .map(|_| {
                let device = device.clone();
                tokio::spawn(async move { device.set_connected(false).await })
            })
            .collect::<Vec<_>>();
        for disconnect in disconnects {
            disconnect.await.unwrap().unwrap();
        }

        assert!(!device.connected().await.unwrap());
        assert_eq!(
            handle.close_calls.load(Ordering::SeqCst),
            closes + 1,
            "the three behind the first found the camera already closed"
        );
    }

    /// C6: `open()` makes the device answer again while the handshake behind it
    /// is still running, and the bin list is what `set_bin_x` validates against.
    /// A list left over from the previous session accepts a bin that the
    /// handshake's own `bin = 1` then overwrites — the client told it
    /// succeeded, and the next frame taken at 1.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_reconnect_refuses_a_bin_until_its_handshake_has_published_one() {
        let handle = Arc::new(MockCameraHandle::default());
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None);
        device.connect().await.unwrap();
        assert_eq!(
            device.max_bin_x().await.unwrap(),
            2,
            "bin 2 is on this camera's list"
        );
        device.disconnect().await.unwrap();

        handle.hold_init();
        let reconnecting = {
            let device = device.clone();
            tokio::spawn(async move { device.connect().await })
        };
        await_init(&handle).await;

        // The handle reports open, so this gets past the connected check — which
        // is the point: what stops it is a bin list that went with the session.
        let err = device.set_bin_x(2).await.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE);
        // And no bin is reported either: the 1 the handshake settles on is
        // published with the geometry it belongs to, not ahead of it.
        assert_eq!(
            device.bin_x().await.unwrap_err().code,
            ASCOMErrorCode::VALUE_NOT_SET
        );

        handle.release_init();
        reconnecting.await.unwrap().unwrap();

        // The list came back with the session, so the same call now lands, and
        // it is still the bin once the handshake is done with it.
        assert_eq!(device.bin_x().await.unwrap(), 1);
        device.set_bin_x(2).await.unwrap();
        assert_eq!(device.bin_x().await.unwrap(), 2);
    }

    /// C6: the geometry a reconnect has yet to read answers `VALUE_NOT_SET`
    /// rather than with the previous session's numbers — the same *not ready
    /// yet* a first connect gives.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_reconnect_does_not_answer_geometry_from_the_previous_session() {
        let handle = Arc::new(MockCameraHandle::default());
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None);
        device.connect().await.unwrap();
        let width = device.camera_x_size().await.unwrap();
        device.disconnect().await.unwrap();

        handle.hold_init();
        let reconnecting = {
            let device = device.clone();
            tokio::spawn(async move { device.connect().await })
        };
        await_init(&handle).await;

        assert_eq!(
            device.camera_x_size().await.unwrap_err().code,
            ASCOMErrorCode::VALUE_NOT_SET
        );
        assert_eq!(
            device.num_x().await.unwrap_err().code,
            ASCOMErrorCode::VALUE_NOT_SET
        );

        handle.release_init();
        reconnecting.await.unwrap().unwrap();
        assert_eq!(device.camera_x_size().await.unwrap(), width);
    }

    /// C6: a previous session's frame does not outlive the open into the
    /// handshake window. The reconnect hygiene of C3 starts when the connect
    /// does, or a client polling across a reconnect is handed the frame the
    /// session before it took.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_reconnect_does_not_serve_the_previous_sessions_frame_while_handshaking() {
        let handle = Arc::new(MockCameraHandle::default());
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None);
        device.connect().await.unwrap();
        device.set_num_x(64).await.unwrap();
        device.set_num_y(48).await.unwrap();
        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        assert!(
            device.wait_until_drained(Duration::from_secs(30)).await,
            "capture task did not drain in time"
        );
        assert!(device.image_ready().await.unwrap());
        device.disconnect().await.unwrap();

        handle.hold_init();
        let reconnecting = {
            let device = device.clone();
            tokio::spawn(async move { device.connect().await })
        };
        await_init(&handle).await;

        // Read from the state rather than through `ImageReady` / `ImageArray`:
        // both also answer "not ready" while the connect's own claim is held
        // (B4), which would pass whether or not the frame had been dropped.
        assert!(
            !device.state.image_ready.load(Ordering::Acquire),
            "the previous session's ImageReady survived into the handshake window"
        );
        assert!(
            device.state.last_image.lock().is_none(),
            "the previous session's frame survived into the handshake window"
        );

        handle.release_init();
        reconnecting.await.unwrap().unwrap();
        assert!(!device.image_ready().await.unwrap());
        assert_eq!(
            device.image_array().await.unwrap_err().code,
            ASCOMErrorCode::INVALID_OPERATION
        );
        assert_eq!(device.camera_state().await.unwrap(), CameraState::Idle);
    }

    /// B4: a readout-mode change is a whole re-initialization — the mode, the
    /// init, then `normalize_geometry`'s bin and resolution — landing on a
    /// camera the capture is reading out, so it is refused while a capture owns
    /// the device, and none of it reaches the camera.
    #[tokio::test]
    async fn a_readout_mode_change_is_refused_while_a_capture_owns_the_device() {
        let (device, mock) = connected_device_with_handle(two_mode_mock()).await;
        // The camera at the bin its frame was armed with.
        mock.preset_bin(2, 2);
        *device.state.in_flight_capture.lock() =
            Some(Arc::new(CaptureCancel::new(Owner::Exposure {
                length: Duration::from_secs(1),
            })));
        mock.clear_calls();

        let err = device.set_readout_mode(1).await.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
        assert_eq!(
            mock.calls(),
            Vec::<String>::new(),
            "a refused mode change reached the camera"
        );
        assert_eq!(
            mock.bin(),
            (2, 2),
            "`normalize_geometry` must not re-bin a camera that is exposing"
        );
        assert_eq!(device.readout_mode().await.unwrap(), 0);
        assert_eq!(
            device.camera_x_size().await.unwrap(),
            3072,
            "a refused mode change leaves the geometry where it was"
        );
        // The mode in force is refused the same way: whether a request is
        // redundant is decided under the claim (B4), not by reading the cache
        // beside a device something else owns.
        assert_eq!(
            device.set_readout_mode(0).await.unwrap_err().code,
            ASCOMErrorCode::INVALID_OPERATION
        );

        *device.state.in_flight_capture.lock() = None;
        device.set_readout_mode(1).await.unwrap();
        assert_eq!(device.camera_x_size().await.unwrap(), 1016);
    }

    /// B4 with RM1's cached list: an index past the end is refused on its face,
    /// whoever owns the device, as an unsupported bin is — the answer needs no
    /// camera, and `INVALID_VALUE` does not invite a retry that would fail
    /// identically.
    #[tokio::test]
    async fn an_out_of_range_readout_mode_is_refused_on_its_face_even_while_a_capture_owns_the_device(
    ) {
        let (device, mock) = connected_device_with_handle(two_mode_mock()).await;
        *device.state.in_flight_capture.lock() =
            Some(Arc::new(CaptureCancel::new(Owner::Exposure {
                length: Duration::from_secs(1),
            })));
        mock.clear_calls();

        assert_eq!(
            device.set_readout_mode(2).await.unwrap_err().code,
            ASCOMErrorCode::INVALID_VALUE,
            "a mode the camera does not list is an invalid value, not a busy device"
        );
        assert_eq!(
            mock.calls(),
            Vec::<String>::new(),
            "a refused index reached the camera"
        );
    }

    /// B1: an unsupported bin is refused on its face, whoever owns the device.
    /// `valid_bins` is cached, so the answer needs no camera — and
    /// `INVALID_VALUE` is the useful one, because `INVALID_OPERATION` invites a
    /// retry that would fail identically. `set_readout_mode` answers the same
    /// way for an index past its cached list (RM1).
    #[tokio::test]
    async fn an_unsupported_bin_is_refused_on_its_face_even_while_a_capture_owns_the_device() {
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default()).await;
        *device.state.in_flight_capture.lock() =
            Some(Arc::new(CaptureCancel::new(Owner::Exposure {
                length: Duration::from_secs(1),
            })));

        assert_eq!(
            device.set_bin_x(99).await.unwrap_err().code,
            ASCOMErrorCode::INVALID_VALUE,
            "a bin the camera does not offer is an invalid value, not a busy device"
        );
        assert_eq!(
            device.bin_x().await.unwrap(),
            1,
            "a refused bin replaced the one cached"
        );

        // And a *supported* bin is taken, for the next exposure: the device
        // being owned is no reason to refuse a value nothing sends it yet.
        device.set_bin_x(2).await.unwrap();
        assert_eq!(device.bin_x().await.unwrap(), 2);
        assert_eq!(
            handle.bin(),
            (1, 1),
            "a bin reached a camera something else owns"
        );
    }

    /// B1: rp — like any client using `ascom-alpaca`'s paired `set_bin` — sends
    /// `BinX` and `BinY` as two concurrent requests. Neither needs the device,
    /// so neither can be refused because the other holds it: both are taken,
    /// and nothing reaches the camera until an exposure arms the bin.
    #[tokio::test(flavor = "multi_thread")]
    async fn binx_and_biny_sent_together_are_both_accepted() {
        let (device, mock) = connected_device_with_handle(MockCameraHandle::default()).await;
        mock.clear_calls();
        for round in 0..50u8 {
            let bin = if round % 2 == 0 { 2 } else { 1 };
            let x = {
                let device = device.clone();
                tokio::spawn(async move { device.set_bin_x(bin).await })
            };
            let y = {
                let device = device.clone();
                tokio::spawn(async move { device.set_bin_y(bin).await })
            };
            x.await.unwrap().unwrap();
            y.await.unwrap().unwrap();
            assert_eq!(device.bin_x().await.unwrap(), bin);
        }
        assert!(
            !mock.calls().iter().any(|c| c.starts_with("set_bin_mode")),
            "a bin reached the camera before an exposure armed it: {:?}",
            mock.calls()
        );
    }

    /// B1/R1: a bin set while an exposure owns the device is taken, as a
    /// sub-frame set then is, and applies from the next exposure. It never
    /// reaches the camera under the frame being read out, and the frame in
    /// flight comes back at the bin it was armed with.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_bin_set_during_an_exposure_is_taken_for_the_next_one() {
        let (device, mock) = connected_device_with_handle(MockCameraHandle::default()).await;
        mock.hold_readout();
        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        await_readout(&mock).await;

        device.set_bin_x(2).await.unwrap();
        device.set_bin_y(2).await.unwrap();
        assert_eq!(
            device.bin_x().await.unwrap(),
            2,
            "BinX reports the bin the next exposure arms"
        );
        assert_eq!(
            mock.bin(),
            (1, 1),
            "a bin reached a camera that was reading out"
        );

        mock.release_readout();
        assert!(
            device.wait_until_drained(Duration::from_secs(30)).await,
            "capture task did not drain in time"
        );
        let image = device.image_array().await.unwrap();
        assert_eq!(
            (image.dim().0, image.dim().1),
            (3072, 2048),
            "the frame in flight came back at the bin it was armed with"
        );

        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        assert!(
            device.wait_until_drained(Duration::from_secs(30)).await,
            "capture task did not drain in time"
        );
        assert_eq!(mock.bin(), (2, 2), "the next exposure did not arm the bin");
        let image = device.image_array().await.unwrap();
        assert_eq!((image.dim().0, image.dim().1), (1536, 1024));
    }

    /// R2/B1: the bin reaches the camera as the exposure arms, under the claim
    /// the exposure holds, and ahead of the region — the SDK's order, since the
    /// region is addressed in the bin's units.
    #[tokio::test]
    async fn an_exposure_arms_its_bin_ahead_of_its_region() {
        let (device, mock) = connected_device_with_handle(MockCameraHandle::default()).await;
        device.set_bin_x(2).await.unwrap();
        mock.clear_calls();

        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        assert!(
            device.wait_until_drained(Duration::from_secs(30)).await,
            "capture task did not drain in time"
        );
        let calls = mock.calls();
        let bin = calls
            .iter()
            .position(|c| c == "set_bin_mode(2, 2)")
            .unwrap_or_else(|| panic!("the exposure did not arm its bin: {calls:?}"));
        let region = calls
            .iter()
            .position(|c| c == "set_roi")
            .unwrap_or_else(|| panic!("the exposure did not arm its region: {calls:?}"));
        assert!(
            bin < region,
            "the region was armed ahead of the bin it is addressed in: {calls:?}"
        );
        assert_eq!(mock.bin(), (2, 2));
    }

    /// B1: every exposure sends its bin, not only one a client changed. The
    /// camera can be at another bin than the cache — the last frame's, after a
    /// client went back to 1 — and an arm that skipped an unchanged bin would
    /// take the frame there.
    #[tokio::test]
    async fn an_exposure_sends_its_bin_even_when_the_client_left_it_alone() {
        let (device, mock) = connected_device_with_handle(MockCameraHandle::default()).await;
        // Bin 1 since the connect, with the camera left at 2 the way a bin-2
        // frame leaves it.
        mock.preset_bin(2, 2);
        mock.clear_calls();

        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        assert!(
            device.wait_until_drained(Duration::from_secs(30)).await,
            "capture task did not drain in time"
        );
        assert!(
            mock.calls().iter().any(|c| c == "set_bin_mode(1, 1)"),
            "the exposure did not send a bin the client had not changed: {:?}",
            mock.calls()
        );
        assert_eq!(mock.bin(), (1, 1));
        let image = device.image_array().await.unwrap();
        assert_eq!((image.dim().0, image.dim().1), (3072, 2048));
    }

    /// RM1/B1: a bin set while a readout-mode change is inside its init is
    /// taken — a bin set needs no device, so the change owning it is no reason
    /// to refuse — and lands before the change, which then resets it to 1 with
    /// the rest of the mode's geometry, as it does a sub-frame set at that
    /// moment.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_bin_set_during_a_readout_mode_change_lands_before_it() {
        let (device, mock) = connected_device_with_handle(two_mode_mock()).await;
        mock.hold_init();
        let switching = {
            let device = device.clone();
            tokio::spawn(async move { device.set_readout_mode(1).await })
        };
        await_init(&mock).await;

        device.set_bin_x(2).await.unwrap();

        mock.release_init();
        switching.await.unwrap().unwrap();
        assert_eq!(
            device.bin_x().await.unwrap(),
            1,
            "a bin set ahead of the change outlived the change's publish"
        );
    }

    /// B4: the slot holds two kinds of owner and only one of them has a frame.
    /// An `AbortExposure` that finds a *geometry write* there has no exposure to
    /// abort — so it must not clear `ImageReady` on a frame the client has
    /// already been told about, and must not tell a camera that is not exposing
    /// to stop.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_abort_meeting_a_readout_mode_change_keeps_the_ready_frame_and_spares_the_camera() {
        let handle = Arc::new(two_mode_mock());
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None);
        device.connect().await.unwrap();
        set_small_frame(&device).await;

        // A frame the client has been told is ready.
        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        assert!(device.wait_until_drained(Duration::from_secs(30)).await);
        assert!(device.image_ready().await.unwrap());

        // Now a mode change owns the device, parked inside its init.
        handle.hold_init();
        let switching = {
            let device = device.clone();
            tokio::spawn(async move { device.set_readout_mode(1).await })
        };
        await_init(&handle).await;

        device.abort_exposure().await.unwrap();
        assert!(
            !handle.aborted.load(Ordering::SeqCst),
            "the SDK was told to stop a camera that was not exposing"
        );

        handle.release_init();
        switching.await.unwrap().unwrap();
        // Busy *while* the change held the device is B4's documented answer;
        // the frame surviving it is the part an abort must not take away.
        assert!(
            device.image_ready().await.unwrap(),
            "an abort with no exposure in flight discarded the ready frame"
        );
    }

    /// B4/C5: a disconnect drains a geometry write like any other owner, but
    /// draining one is not stopping a capture — the SDK cancel is no part of
    /// closing a camera that was not exposing.
    ///
    /// The owner is installed by hand: both geometry writes, a readout-mode
    /// change and a connect's handshake, hold the lifecycle lock
    /// `set_connected` takes first, so an ordinary disconnect finds them gone.
    /// This pins what the drain does if one is ever there.
    #[tokio::test]
    async fn a_disconnect_draining_a_geometry_write_does_not_cancel_the_camera() {
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default()).await;
        let write = device
            .try_claim(Owner::ReadoutModeChange)
            .expect("the device was free");

        let disconnecting = {
            let device = device.clone();
            tokio::spawn(async move { device.disconnect().await })
        };
        // On this single-threaded runtime a yield runs the disconnect up to its
        // wait for the owner it found.
        for _ in 0..3 {
            tokio::task::yield_now().await;
        }
        assert!(
            !disconnecting.is_finished(),
            "the disconnect did not wait for the geometry write"
        );
        device.state.release_claim(&write);
        disconnecting.await.unwrap().unwrap();

        assert!(
            !handle.aborted.load(Ordering::SeqCst),
            "closing a camera that was not exposing issued an SDK cancel"
        );
        assert!(!handle.is_open().unwrap());
    }

    /// B4/R2: the exposure arms the geometry it validated. The ROI is read with
    /// the device already claimed, so a readout-mode change cannot replace the
    /// cache between the two — it is refused for as long as the arming owns the
    /// camera.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_exposure_arms_the_geometry_it_validated() {
        let handle = Arc::new(two_mode_mock());
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None);
        device.connect().await.unwrap();

        handle.hold_set_roi();
        let exposing = {
            let device = device.clone();
            tokio::spawn(
                async move { device.start_exposure(Duration::from_millis(10), true).await },
            )
        };
        await_set_roi(&handle).await;

        // The mode change would rewrite the very cache the region above came
        // out of; it does not get the chance.
        let err = device.set_readout_mode(1).await.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);

        handle.release_set_roi();
        exposing.await.unwrap().unwrap();
        assert!(
            device.wait_until_drained(Duration::from_secs(30)).await,
            "capture task did not drain in time"
        );
        assert_eq!(
            handle.get_current_roi().unwrap(),
            area(0, 0, 3072, 2048),
            "the frame was armed for the mode the geometry was validated against"
        );
    }

    /// The geometry is validated after the claim is taken, so the refusal path
    /// has a device to hand back. One left claimed would refuse every later
    /// exposure with nothing in flight to explain why.
    #[tokio::test]
    async fn a_start_exposure_that_fails_its_geometry_hands_the_device_back() {
        let device = connected_device(MockCameraHandle::default()).await;
        device.set_num_x(0).await.unwrap();

        let err = device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE);
        assert_eq!(device.camera_state().await.unwrap(), CameraState::Idle);

        // And the device is usable again, which is the point of releasing it.
        device.set_num_x(64).await.unwrap();
        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        assert!(
            device.wait_until_drained(Duration::from_secs(30)).await,
            "capture task did not drain in time"
        );
    }

    /// C6: the handshake's caches go live together at its end, not one at a
    /// time as it runs. Published early, the geometry and the exposure range
    /// would answer while the connect is still asking the device questions,
    /// beside caches that do not answer yet.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_connect_publishes_nothing_until_it_has_asked_the_device_everything() {
        let handle = Arc::new(MockCameraHandle::default());
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None);

        handle.hold_offset_range();
        let connecting = {
            let device = device.clone();
            tokio::spawn(async move { device.connect().await })
        };
        await_offset_range(&handle).await;

        // The geometry has been read and normalized by now — the camera is at
        // 1x1 with the whole sensor armed — and none of it is answerable yet.
        assert_eq!(handle.bin(), (1, 1));
        assert_eq!(
            device.camera_x_size().await.unwrap_err().code,
            ASCOMErrorCode::VALUE_NOT_SET
        );
        // The gain has been read too, ahead of its range, and is no more
        // answerable than the geometry.
        assert_eq!(
            device.gain().await.unwrap_err().code,
            ASCOMErrorCode::VALUE_NOT_SET
        );
        // And the exposure range, read before the gain, is not published either.
        assert!(
            device.state.exposure_range_us.lock().is_none(),
            "the exposure range went live before the connect had asked the device everything"
        );

        handle.release_offset_range();
        connecting.await.unwrap().unwrap();
        assert_eq!(device.camera_x_size().await.unwrap(), 3072);
        assert_eq!(device.bin_x().await.unwrap(), 1);
        assert_eq!(device.gain().await.unwrap(), 10);
    }

    /// C6: the offset range is the last thing a connect asks the device — the
    /// premise of the tests that park a connect there to catch a publish made
    /// too early. Everything read ahead of it — the exposure range, the gain
    /// and its range, the offset — is moved behind the driver while it is
    /// asked, so a read made after it would seed the moved value.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_offset_range_is_the_last_thing_a_connect_asks_the_device() {
        let handle = Arc::new(MockCameraHandle::default());
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None);

        handle.hold_offset_range();
        let connecting = {
            let device = device.clone();
            tokio::spawn(async move { device.connect().await })
        };
        await_offset_range(&handle).await;
        handle.set_range(ControlType::Exposure, (1.0, 60_000_000.0, 1.0));
        handle.preset_param(ControlType::Gain, 40.0);
        handle.set_range(ControlType::Gain, (0.0, 50.0, 1.0));
        handle.preset_param(ControlType::Offset, 77.0);

        handle.release_offset_range();
        connecting.await.unwrap().unwrap();
        assert_eq!(
            device.exposure_max().await.unwrap(),
            Duration::from_secs(3600),
            "the exposure range was read after the offset range"
        );
        assert_eq!(
            device.gain().await.unwrap(),
            10,
            "the gain was read after the offset range"
        );
        assert_eq!(
            device.gain_max().await.unwrap(),
            100,
            "the gain range was read after the offset range"
        );
        assert_eq!(
            device.offset().await.unwrap(),
            10,
            "the offset was read after its range"
        );
    }

    /// C6: a sub-frame read in one session is not written into the next. The
    /// ROI members are set independently (R1), so each setter reads the cached
    /// sub-frame and writes one field back, and a reconnect between the two
    /// would leave the ended session's extent arming the new session's frames.
    #[tokio::test]
    async fn an_roi_edit_from_an_ended_session_is_refused() {
        let handle = Arc::new(MockCameraHandle::default());
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None);
        device.connect().await.unwrap();
        let ended = device.state.session();
        let full = device.num_x().await.unwrap();

        device.disconnect().await.unwrap();
        device.connect().await.unwrap();

        assert_eq!(
            device
                .edit_roi(ended, |area, _bin| UnbinnedRoi { width: 64, ..area })
                .unwrap_err()
                .code,
            ASCOMErrorCode::NOT_CONNECTED
        );
        assert_eq!(
            device.num_x().await.unwrap(),
            full,
            "the ended session's extent reached the new session's sub-frame"
        );

        // The same edit, made in the session that is running, lands.
        device.set_num_x(64).await.unwrap();
        assert_eq!(device.num_x().await.unwrap(), 64);
    }

    /// C6: a connect owns the device across its handshake, so a disconnect
    /// arriving mid-handshake waits for it rather than closing the handle
    /// underneath it — and then ends the session that connect established.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_disconnect_waits_for_the_connect_that_owns_the_device() {
        let handle = Arc::new(MockCameraHandle::default());
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None);

        // Parked on the connect's last question to the device: everything read,
        // nothing published.
        handle.hold_offset_range();
        let connecting = {
            let device = device.clone();
            tokio::spawn(async move { device.connect().await })
        };
        await_offset_range(&handle).await;

        // Called directly rather than through `set_connected`, whose lifecycle
        // lock would queue it behind the connect on its own (C8): the claim is
        // what is under test here.
        let disconnecting = {
            let device = device.clone();
            tokio::spawn(async move { device.disconnect().await })
        };
        for _ in 0..50 {
            assert!(
                !disconnecting.is_finished(),
                "the disconnect overtook a handshake that owns the device"
            );
            // Counted, not inferred from the flag: closing an already-closed
            // handle writes `open = false` a second time and looks like nothing
            // happened.
            assert_eq!(
                handle.close_calls.load(Ordering::SeqCst),
                0,
                "the handle was closed underneath the handshake"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }

        handle.release_offset_range();
        connecting.await.unwrap().unwrap();
        disconnecting.await.unwrap().unwrap();
        assert!(!device.connected().await.unwrap());
        assert_eq!(handle.close_calls.load(Ordering::SeqCst), 1);

        // And the camera comes back: nothing about the queued disconnect left
        // the device or its caches in a state a fresh connect cannot use.
        device.connect().await.unwrap();
        assert_eq!(device.camera_x_size().await.unwrap(), 3072);
        assert_eq!(device.bin_x().await.unwrap(), 1);
    }

    /// C6, B4: a connect's handshake owns the device, and the device says so —
    /// busy, on the terms a mode change reports, from the open until the
    /// connect returns.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_connecting_camera_reports_itself_busy_until_its_handshake_is_done() {
        let handle = Arc::new(MockCameraHandle::default());
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None);

        handle.hold_init();
        let connecting = {
            let device = device.clone();
            tokio::spawn(async move { device.set_connected(true).await })
        };
        await_init(&handle).await;
        for _ in 0..50 {
            assert_eq!(
                device.camera_state().await.unwrap(),
                CameraState::Exposing,
                "a camera inside its connect's InitQHYCCD reported itself idle"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }

        handle.release_init();
        connecting.await.unwrap().unwrap();
        assert_eq!(device.camera_state().await.unwrap(), CameraState::Idle);
    }

    /// C6, RM4: a `CoolerOn(true)` issued while a connect is inside its init
    /// waits for the connect rather than being sent into it — where an init
    /// that stops the TEC would stop it with nothing left to put it back, and
    /// `CoolerOn` would go on reading true of a cooler that is off.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_cooler_engaged_during_a_connect_ends_up_regulating() {
        let handle = Arc::new(MockCameraHandle::default());
        handle.init_stops_cooler.store(true, Ordering::SeqCst);
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None);

        handle.hold_init();
        let connecting = {
            let device = device.clone();
            tokio::spawn(async move { device.set_connected(true).await })
        };
        await_init(&handle).await;
        let engaging = {
            let device = device.clone();
            tokio::spawn(async move { device.set_cooler_on(true).await })
        };
        for _ in 0..50 {
            assert!(
                !engaging.is_finished(),
                "the cooler was engaged inside the connect's init"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }

        handle.release_init();
        connecting.await.unwrap().unwrap();
        engaging.await.unwrap().unwrap();
        assert!(device.cooler_on().await.unwrap());
        assert!(
            handle.param(ControlType::Cooler).is_some(),
            "CoolerOn reads true of a TEC the init switched off"
        );
    }

    /// C6, RM4: a `SetCCDTemperature` issued while a connect is inside its init
    /// waits for the connect, so the target the driver reports is the one the
    /// camera holds rather than one the init has since wiped.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_setpoint_set_during_a_connect_is_the_one_in_force() {
        let handle = Arc::new(MockCameraHandle::default());
        handle.init_stops_cooler.store(true, Ordering::SeqCst);
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None);

        handle.hold_init();
        let connecting = {
            let device = device.clone();
            tokio::spawn(async move { device.set_connected(true).await })
        };
        await_init(&handle).await;
        let retargeting = {
            let device = device.clone();
            tokio::spawn(async move { device.set_set_ccd_temperature(-10.0).await })
        };
        for _ in 0..50 {
            assert!(
                !retargeting.is_finished(),
                "the setpoint was written inside the connect's init"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }

        handle.release_init();
        connecting.await.unwrap().unwrap();
        retargeting.await.unwrap().unwrap();
        assert_eq!(device.set_ccd_temperature().await.unwrap(), -10.0);
        assert_eq!(handle.param(ControlType::Cooler), Some(-10.0));
    }

    /// K4: a cooler the connect's `InitQHYCCD` switched off reads off. With
    /// `disable_auto_cooler` in the SDK's `qhyccd.ini`, every init sets the TEC's
    /// drive to zero, and a connect puts nothing back (C5) — so the last command
    /// would describe a cooler that is not running. The target stays the
    /// client's, and turning the cooler on again engages it at that target.
    #[tokio::test]
    async fn a_cooler_the_connects_init_switched_off_reads_off() {
        // A TEC regulating below ambient draws a drive the SDK reports.
        let mock = Arc::new(MockCameraHandle::default().with_param(ControlType::CurPWM, 50.0));
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&mock), None);
        device.set_connected(true).await.unwrap();
        device.set_set_ccd_temperature(-10.0).await.unwrap();
        device.set_cooler_on(true).await.unwrap();
        assert!(device.cooler_on().await.unwrap());

        mock.init_stops_cooler.store(true, Ordering::SeqCst);
        device.set_connected(false).await.unwrap();
        device.set_connected(true).await.unwrap();

        assert!(
            !device.cooler_on().await.unwrap(),
            "CoolerOn reads true of a TEC the connect's init switched off"
        );
        assert_eq!(device.set_ccd_temperature().await.unwrap(), -10.0);
        device.set_cooler_on(true).await.unwrap();
        assert!(device.cooler_on().await.unwrap());
        assert_eq!(mock.param(ControlType::Cooler), Some(-10.0));
    }

    /// K4: a cooler the connect's init left running still reads on — the SDK's
    /// default, where the TEC regulates straight through a reconnect.
    #[tokio::test]
    async fn a_cooler_still_regulating_after_a_reconnect_still_reads_on() {
        let mock = Arc::new(MockCameraHandle::default().with_param(ControlType::CurPWM, 50.0));
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&mock), None);
        device.set_connected(true).await.unwrap();
        device.set_cooler_on(true).await.unwrap();

        device.set_connected(false).await.unwrap();
        device.set_connected(true).await.unwrap();

        assert!(device.cooler_on().await.unwrap());
    }

    /// K4: a drive that cannot be read after the init says nothing either way,
    /// so `CoolerOn` stays the client's last command and the connect goes on.
    #[tokio::test]
    async fn a_cooler_whose_drive_is_unreadable_after_a_reconnect_reads_as_last_set() {
        let mock = Arc::new(MockCameraHandle::default().with_param(ControlType::CurPWM, 50.0));
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&mock), None);
        device.set_connected(true).await.unwrap();
        device.set_cooler_on(true).await.unwrap();

        mock.fail_reads_of(ControlType::CurPWM);
        device.set_connected(false).await.unwrap();
        device.set_connected(true).await.unwrap();

        assert!(device.connected().await.unwrap());
        assert!(device.cooler_on().await.unwrap());
    }

    /// C6: a connect never runs its handshake under a capture still inside the
    /// SDK — that would be `InitQHYCCD` beside a live readout. It is refused
    /// before it opens anything, and goes through once the capture has handed
    /// the device back.
    #[tokio::test]
    async fn a_connect_is_refused_while_a_capture_still_owns_the_device() {
        let handle = Arc::new(MockCameraHandle::default());
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None);
        // Staged directly: every path that closes the handle takes the device
        // first, so no sequence of requests leaves a capture holding it behind
        // a closed handle. The refusal is what keeps that true if one ever does.
        let stray = device
            .try_claim(Owner::Exposure {
                length: Duration::from_secs(1),
            })
            .unwrap();
        let session = device.state.session();

        let refused = device.connect().await.unwrap_err();
        assert_eq!(refused.code, ASCOMErrorCode::INVALID_OPERATION);
        assert!(
            refused
                .message
                .contains("an exposure of 1.0 s has held it for"),
            "the refusal names what holds the device: {}",
            refused.message
        );
        assert!(
            !handle.is_open().unwrap(),
            "the connect opened the camera under the capture"
        );
        assert_eq!(handle.init_calls.load(Ordering::SeqCst), 0);
        // Refused before anything changed: no session begun, so nothing the
        // owner it met is using was cleared or bumped.
        assert_eq!(
            device.state.session(),
            session,
            "a refused connect began a session"
        );
        assert!(
            !stray.is_requested(),
            "a refused connect asked the owner it met to stop"
        );

        device.state.release_claim(&stray);
        device.connect().await.unwrap();
        assert!(device.connected().await.unwrap());
    }

    /// C6: a close ends the session, so a cache-only write — which has no SDK
    /// call to fail on — cannot report success for a device that has gone. A
    /// disconnect that could not take the device never reaches the close, so it
    /// leaves the camera connected (C3) and its session running.
    ///
    /// The refusal is staged as a stuck readout rather than a close the SDK
    /// rejects, because those are not the same thing: `SharedCameraConnection`
    /// clears the handle's connected flag *before* `CloseQHYCCD` and leaves it
    /// clear whether or not that call succeeds, so a close that errors has still
    /// disconnected the device. The drain failure is the one that genuinely
    /// leaves it connected.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_close_ends_the_session_but_a_disconnect_that_never_closed_does_not() {
        let handle = Arc::new(MockCameraHandle::default());
        handle.hold_readout();
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None)
            .with_drain_timeout(Duration::from_millis(50));
        device.connect().await.unwrap();
        let session = device.state.session();

        // A disconnect that cannot get the capture out of the SDK: it refuses to
        // close, so the camera is still connected and still in this session.
        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        await_readout(&handle).await;
        device.disconnect().await.unwrap_err();
        assert!(handle.is_open().unwrap());
        device
            .edit_roi(session, |area, _bin| UnbinnedRoi { width: 64, ..area })
            .unwrap();

        handle.release_readout();
        assert!(device.wait_until_drained(Duration::from_secs(30)).await);

        // One that reaches the close ends it.
        device.disconnect().await.unwrap();
        assert_eq!(
            device
                .edit_roi(session, |area, _bin| UnbinnedRoi { width: 32, ..area })
                .unwrap_err()
                .code,
            ASCOMErrorCode::NOT_CONNECTED
        );
    }

    /// C6: reaching the close ends the session even when the SDK call inside it
    /// errors. `SharedCameraConnection` clears the handle's connected flag
    /// before `CloseQHYCCD` and leaves it clear when that call fails, so a close
    /// that errored has still disconnected the device.
    ///
    /// Once the close has returned, the connected check refuses a commit just as
    /// the session check does, and no request can tell them apart — so the
    /// session ending is asserted directly rather than inferred from a refusal
    /// either rule would produce. `commit_guard` needs both, and the test that
    /// isolates the session is `an_roi_edit_from_an_ended_session_is_refused`,
    /// where a later connect has reopened the handle and only the session is
    /// stale.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_close_that_errored_still_ends_the_session() {
        let handle = Arc::new(MockCameraHandle::default());
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None);
        device.connect().await.unwrap();
        let session = device.state.session();

        handle.fail_close.store(true, Ordering::SeqCst);
        device.disconnect().await.unwrap_err();

        assert!(
            !device.state.is_session(session),
            "a close that errored left its session running"
        );
        assert_eq!(
            device
                .edit_roi(session, |area, _bin| UnbinnedRoi { width: 64, ..area })
                .unwrap_err()
                .code,
            ASCOMErrorCode::NOT_CONNECTED,
            "a close that errored left its session open to commits"
        );
    }

    /// C6: a disconnect ends the session it closed, and only that one. Its
    /// close is awaited, so a connect can open a new session in the interval
    /// after it returns — and ending *that* one would leave the handle open
    /// with a handshake refused permission to publish into it, a camera
    /// reporting itself connected and answering nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn ending_a_session_that_has_already_been_replaced_is_a_no_op() {
        let handle = Arc::new(MockCameraHandle::default());
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None);
        device.connect().await.unwrap();
        let closed = device.state.session();
        device.disconnect().await.unwrap();
        device.connect().await.unwrap();
        let running = device.state.session();

        // The disconnect's own bookkeeping, arriving late.
        device.state.end_session(closed);

        assert_eq!(
            device.state.session(),
            running,
            "a disconnect ended a session that had already replaced the one it closed"
        );
        // And the session it would have ended is still usable.
        device.set_num_x(64).await.unwrap();
        assert_eq!(device.num_x().await.unwrap(), 64);
        assert_eq!(device.camera_x_size().await.unwrap(), 3072);
    }

    /// C6: a control whose range this connect has not read yet is not a control
    /// the camera lacks. `NOT_IMPLEMENTED` says a capability is absent and a
    /// client may stop asking; the handshake window owes it `VALUE_NOT_SET` like
    /// everything else.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_unread_gain_range_is_not_reported_as_an_absent_control() {
        let handle = Arc::new(MockCameraHandle::default());
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None);
        device.connect().await.unwrap();
        assert_eq!(device.gain_min().await.unwrap(), 0);
        device.disconnect().await.unwrap();

        handle.hold_init();
        let reconnecting = {
            let device = device.clone();
            tokio::spawn(async move { device.connect().await })
        };
        await_init(&handle).await;

        for code in [
            device.gain_min().await.unwrap_err().code,
            device.gain_max().await.unwrap_err().code,
            device.gain().await.unwrap_err().code,
            device.set_gain(10).await.unwrap_err().code,
            device.offset_min().await.unwrap_err().code,
            device.offset_max().await.unwrap_err().code,
            device.offset().await.unwrap_err().code,
            device.set_offset(10).await.unwrap_err().code,
        ] {
            assert_eq!(
                code,
                ASCOMErrorCode::VALUE_NOT_SET,
                "a range the handshake has not read yet was reported as an absent control"
            );
        }

        handle.release_init();
        reconnecting.await.unwrap().unwrap();
        assert_eq!(device.gain_min().await.unwrap(), 0);
        assert_eq!(device.gain_max().await.unwrap(), 100);
    }

    /// C6: `MaxADU` comes out of the container depth the connect read, and the
    /// 16-bit default is for a camera that reported 0 — not for one whose depth
    /// nothing has read yet. Answered mid-handshake it would name 65535 on a
    /// model whose container turns out to be 8 bits.
    #[tokio::test(flavor = "multi_thread")]
    async fn max_adu_is_not_answered_from_a_depth_the_connect_has_not_read() {
        let handle = Arc::new(MockCameraHandle::default());
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None);
        device.connect().await.unwrap();
        assert_eq!(device.max_adu().await.unwrap(), 65535);
        device.disconnect().await.unwrap();

        handle.hold_init();
        let reconnecting = {
            let device = device.clone();
            tokio::spawn(async move { device.connect().await })
        };
        await_init(&handle).await;

        assert_eq!(
            device.max_adu().await.unwrap_err().code,
            ASCOMErrorCode::VALUE_NOT_SET
        );

        handle.release_init();
        reconnecting.await.unwrap().unwrap();
        assert_eq!(device.max_adu().await.unwrap(), 65535);
    }

    /// C6, E2: a `StartExposure` arriving mid-handshake is refused as busy — the
    /// connect owns the device — rather than armed beside the handshake's own
    /// writes or from a session that has ended.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_exposure_cannot_be_armed_while_a_reconnect_is_still_handshaking() {
        let handle = Arc::new(MockCameraHandle::default());
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None);
        device.connect().await.unwrap();
        device.disconnect().await.unwrap();

        handle.hold_init();
        let reconnecting = {
            let device = device.clone();
            tokio::spawn(async move { device.connect().await })
        };
        await_init(&handle).await;

        let err = device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
        assert_eq!(
            device.last_exposure_start_time().await.unwrap_err().code,
            ASCOMErrorCode::VALUE_NOT_SET,
            "the refused exposure must not have armed anything"
        );

        handle.release_init();
        reconnecting.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn an_empty_effective_area_refuses_the_connect() {
        // A zero extent is a bad read, not a small sensor. Caching it would make
        // NumX/NumY report 0 — outside the range ASCOM allows — until a restart.
        let mock = Arc::new(MockCameraHandle::default());
        mock.set_effective_area(CCDChipArea {
            start_x: 0,
            start_y: 0,
            width: 0,
            height: 0,
        });
        let device = QhyCameraDevice::new(mock.clone(), None);
        let err = device.set_connected(true).await.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::NOT_CONNECTED);
        assert!(
            !device.connected().await.unwrap(),
            "an unusable camera was left connected"
        );
    }

    #[tokio::test]
    async fn reconnect_clears_error_state() {
        // E9 puts the camera in Error; a disconnect + reconnect must clear it (C3).
        let mock = Arc::new(MockCameraHandle::default());
        mock.fail_single_frame.store(true, Ordering::SeqCst);
        let device = QhyCameraDevice::new(mock.clone(), None);
        device.set_connected(true).await.unwrap();
        device.set_num_x(64).await.unwrap();
        device.set_num_y(48).await.unwrap();
        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        assert!(
            device.wait_until_drained(Duration::from_secs(30)).await,
            "capture task did not drain in time"
        );
        assert_eq!(device.camera_state().await.unwrap(), CameraState::Error);

        device.set_connected(false).await.unwrap();
        mock.fail_single_frame.store(false, Ordering::SeqCst);
        device.set_connected(true).await.unwrap();
        assert_eq!(device.camera_state().await.unwrap(), CameraState::Idle);
        assert!(!device.image_ready().await.unwrap());
    }

    #[tokio::test]
    async fn gain_out_of_range_is_rejected() {
        let device = connected_device(MockCameraHandle::default()).await;
        let max = device.gain_max().await.unwrap();
        device.set_gain(max).await.unwrap();
        assert_eq!(device.gain().await.unwrap(), max);
        let err = device.set_gain(max + 1).await.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE);
        assert_eq!(err.message, "gain 101 outside [0, 100]");
        assert_eq!(
            device.gain().await.unwrap(),
            max,
            "a refused gain replaced the one cached"
        );
    }

    #[tokio::test]
    async fn gain_not_implemented_without_control() {
        let device =
            connected_device(MockCameraHandle::default().without_control(ControlType::Gain)).await;
        let err = device.gain().await.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::NOT_IMPLEMENTED);
    }

    #[tokio::test]
    async fn color_sensor_reports_rggb_and_bayer_offsets() {
        // A colour model the mono simulation backend cannot exercise via BDD.
        let handle = MockCameraHandle::default()
            .with_control(ControlType::CamIsColor, 1)
            .with_control(ControlType::CamColor, BayerPattern::RGGB as u32);
        let device = connected_device(handle).await;
        assert_eq!(device.sensor_type().await.unwrap(), SensorType::RGGB);
        assert_eq!(device.bayer_offset_x().await.unwrap(), 0);
        assert_eq!(device.bayer_offset_y().await.unwrap(), 0);
    }

    /// A mono camera has no Bayer quad to offset into, so `BayerOffsetX/Y` are
    /// not implemented rather than zero — ASCOM's own distinction between "no
    /// offset" and "no such property".
    #[tokio::test]
    async fn a_mono_camera_has_no_bayer_offsets() {
        let device = connected_device(MockCameraHandle::default()).await;
        assert_eq!(
            device.sensor_type().await.unwrap(),
            SensorType::Monochrome,
            "the default mock models a mono sensor; the offsets below assume it"
        );
        for code in [
            device.bayer_offset_x().await.unwrap_err().code,
            device.bayer_offset_y().await.unwrap_err().code,
        ] {
            assert_eq!(code, ASCOMErrorCode::NOT_IMPLEMENTED);
        }
    }

    /// A camera that says it is colour but will not say which quad. There is no
    /// safe default — guessing the pattern debayers every frame wrongly — so
    /// both the sensor type and the offsets refuse.
    #[tokio::test]
    async fn a_colour_camera_with_no_bayer_pattern_is_an_error_not_a_guess() {
        let device =
            connected_device(MockCameraHandle::default().with_control(ControlType::CamIsColor, 1))
                .await;
        for code in [
            device.sensor_type().await.unwrap_err().code,
            device.bayer_offset_x().await.unwrap_err().code,
            device.bayer_offset_y().await.unwrap_err().code,
        ] {
            assert_eq!(code, ASCOMErrorCode::INVALID_VALUE);
        }
    }

    #[tokio::test]
    async fn shutter_model_reports_has_shutter() {
        let device = connected_device(
            MockCameraHandle::default().with_control(ControlType::CamMechanicalShutter, 1),
        )
        .await;
        assert!(device.has_shutter().await.unwrap());
    }

    #[tokio::test]
    async fn cooling_turns_on_and_reports_power() {
        let device = connected_device(MockCameraHandle::default()).await;
        assert!(device.can_set_ccd_temperature().await.unwrap());
        device.set_set_ccd_temperature(-10.0).await.unwrap();
        assert_eq!(device.set_ccd_temperature().await.unwrap(), -10.0);
        device.set_cooler_on(true).await.unwrap();
        assert!(device.cooler_on().await.unwrap());
        let power = device.cooler_power().await.unwrap();
        assert!((0.0..=100.0).contains(&power), "{power}");
    }

    #[tokio::test]
    async fn cooler_on_reasserts_target_not_manual_pwm() {
        let mock = Arc::new(MockCameraHandle::default());
        let device = QhyCameraDevice::new(mock.clone(), None);
        device.set_connected(true).await.unwrap();
        device.set_set_ccd_temperature(-10.0).await.unwrap();

        device.set_cooler_on(true).await.unwrap();

        assert_eq!(mock.param(ControlType::Cooler), Some(-10.0));
        // The mock mirrors a ControlType::ManualPWM write into CurPWM; it must
        // stay at its untouched default, proving set_cooler_on(true) never
        // wrote ControlType::ManualPWM.
        assert_eq!(mock.param(ControlType::CurPWM), Some(0.0));
    }

    /// ASCOM's `SetCCDTemperature` reads back the commanded setpoint, but there
    /// is none until a client commands one. Reporting the current CCD
    /// temperature is the honest answer: it is what the camera is regulating
    /// toward when nothing has been asked of it.
    #[tokio::test]
    async fn an_uncommanded_setpoint_reads_back_the_current_temperature() {
        let device = connected_device(MockCameraHandle::default()).await;
        // MockCameraHandle::default() seeds CurTemp at 20.0.
        assert_eq!(device.set_ccd_temperature().await.unwrap(), 20.0);
    }

    #[tokio::test]
    async fn cooler_on_without_prior_target_falls_back_to_current_temperature() {
        let mock = Arc::new(MockCameraHandle::default());
        let device = QhyCameraDevice::new(mock.clone(), None);
        device.set_connected(true).await.unwrap();

        device.set_cooler_on(true).await.unwrap();

        // MockCameraHandle::default() seeds CurTemp at 20.0.
        assert_eq!(mock.param(ControlType::Cooler), Some(20.0));
        assert_eq!(device.set_ccd_temperature().await.unwrap(), 20.0);
    }

    /// A `CurTemp` no sensor can have is a failed read, not a temperature (K2):
    /// below absolute zero, above 100 °C, or not a number.
    /// The first two are what the SDK returned from a wedged QHY178M and from
    /// the open handle of one with its USB power off.
    #[tokio::test]
    async fn a_reading_no_sensor_can_have_is_a_failed_read() {
        for reading in [
            -5005.8,
            -722.2,
            -273.16,
            100.1,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
        ] {
            let device = connected_device(
                MockCameraHandle::default().with_param(ControlType::CurTemp, reading),
            )
            .await;

            let err = device.ccd_temperature().await.unwrap_err();

            assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE, "{reading}: {err}");
        }
    }

    /// The bounds are inclusive and wide, so no reading a camera can give is
    /// refused (K2).
    #[tokio::test]
    async fn the_widest_readings_a_camera_can_give_are_temperatures() {
        for reading in [-273.15, 100.0] {
            let device = connected_device(
                MockCameraHandle::default().with_param(ControlType::CurTemp, reading),
            )
            .await;

            assert_eq!(device.ccd_temperature().await.unwrap(), reading);
        }
    }

    /// A refused reading asks C9's question as any failure does, and a camera
    /// still on the bus answers it: the session carries on, as it does after a
    /// wedge, which only a power cycle clears.
    #[tokio::test]
    async fn a_refused_reading_from_a_camera_still_on_the_bus_leaves_it_connected() {
        let (device, handle) = connected_device_with_handle(
            MockCameraHandle::default().with_param(ControlType::CurTemp, -5005.8),
        )
        .await;
        let checks_before = handle.presence_checks.load(Ordering::SeqCst);

        device.ccd_temperature().await.unwrap_err();

        assert_eq!(
            handle.presence_checks.load(Ordering::SeqCst),
            checks_before + 1
        );
        assert!(device.connected().await.unwrap());
    }

    /// A refused reading from a camera the question finds gone is the
    /// disconnect it is (C9). The mock's cooler still answers once its
    /// `CamSingleFrameMode` is gone, as the SDK's `CurTemp` went on answering
    /// for a camera off the bus.
    #[tokio::test]
    async fn a_refused_reading_from_a_camera_found_gone_answers_not_connected() {
        let (device, handle) = connected_device_with_handle(
            MockCameraHandle::default().with_param(ControlType::CurTemp, -722.2),
        )
        .await;
        handle.remove_control(ControlType::CamSingleFrameMode);

        let err = device.ccd_temperature().await.unwrap_err();

        assert_eq!(err.code, ASCOMErrorCode::NOT_CONNECTED);
        assert!(!device.connected().await.unwrap());
    }

    /// With no target commanded, `SetCCDTemperature` reads back the sensor
    /// (K3), so a reading K2 refuses fails it the same way.
    #[tokio::test]
    async fn an_uncommanded_setpoint_does_not_read_back_a_refused_reading() {
        let device =
            connected_device(MockCameraHandle::default().with_param(ControlType::CurTemp, -5005.8))
                .await;

        assert_eq!(
            device.set_ccd_temperature().await.unwrap_err().code,
            ASCOMErrorCode::INVALID_VALUE
        );
    }

    /// With no target commanded, `CoolerOn(true)` takes the reading as its
    /// setpoint only inside [-100, 80] °C (K4). Any other reading — one K2
    /// refuses, one a cooled sensor cannot read, or one the setter would
    /// refuse — engages the cooler at 0 °C instead.
    #[tokio::test]
    async fn cooler_on_without_a_target_engages_at_0_c_when_the_reading_cannot_be_a_setpoint() {
        for reading in [-5005.8, -200.0, -100.1, 80.1, 100.0, f64::NAN] {
            let mock =
                Arc::new(MockCameraHandle::default().with_param(ControlType::CurTemp, reading));
            let device = QhyCameraDevice::new(mock.clone(), None);
            device.set_connected(true).await.unwrap();

            device.set_cooler_on(true).await.unwrap();

            assert_eq!(mock.param(ControlType::Cooler), Some(0.0), "{reading}");
            assert!(device.cooler_on().await.unwrap(), "{reading}");
            assert_eq!(
                device.set_ccd_temperature().await.unwrap(),
                0.0,
                "{reading}"
            );
        }
    }

    /// A read that fails leaves no reading to take, so the cooler engages at
    /// 0 °C as well, and a camera still on the bus stays connected (K4).
    #[tokio::test]
    async fn cooler_on_without_a_target_engages_at_0_c_when_the_reading_fails() {
        let mock = Arc::new(MockCameraHandle::default());
        mock.fail_reads_of(ControlType::CurTemp);
        let device = QhyCameraDevice::new(mock.clone(), None);
        device.set_connected(true).await.unwrap();

        device.set_cooler_on(true).await.unwrap();

        assert_eq!(mock.param(ControlType::Cooler), Some(0.0));
        assert!(device.connected().await.unwrap());
    }

    /// A departed camera is found out before its reading is taken, even one
    /// whose `CurTemp` still answers, as the SDK's did at −722.2 °C: the
    /// `Cooler` probe in front of it fails, the question finds the camera
    /// gone, and no setpoint is sent (K4, C9). The mock's two probes go
    /// unanswered, as the C9 records found the SDK's, while its `CurTemp`
    /// still reads and a setpoint write would still land.
    #[tokio::test]
    async fn cooler_on_without_a_target_on_a_departed_camera_answers_not_connected() {
        let (device, handle) = connected_device_with_handle(
            MockCameraHandle::default().with_param(ControlType::CurTemp, -722.2),
        )
        .await;
        handle.remove_control(ControlType::Cooler);
        handle.remove_control(ControlType::CamSingleFrameMode);

        let err = device.set_cooler_on(true).await.unwrap_err();

        assert_eq!(err.code, ASCOMErrorCode::NOT_CONNECTED);
        assert_eq!(handle.param(ControlType::Cooler), None);
        assert!(!device.connected().await.unwrap());
    }

    /// The band is inclusive: a reading on either edge is still taken as the
    /// setpoint (K4).
    #[tokio::test]
    async fn the_edges_of_the_setpoint_band_are_taken_as_the_setpoint() {
        for reading in [-100.0, 80.0] {
            let mock =
                Arc::new(MockCameraHandle::default().with_param(ControlType::CurTemp, reading));
            let device = QhyCameraDevice::new(mock.clone(), None);
            device.set_connected(true).await.unwrap();

            device.set_cooler_on(true).await.unwrap();

            assert_eq!(mock.param(ControlType::Cooler), Some(reading));
        }
    }

    /// A commanded target needs no reading, so a refused one leaves both the
    /// read-back and the engagement at that target (K3, K4).
    #[tokio::test]
    async fn a_commanded_target_does_not_depend_on_the_reading() {
        let mock = Arc::new(MockCameraHandle::default().with_param(ControlType::CurTemp, -5005.8));
        let device = QhyCameraDevice::new(mock.clone(), None);
        device.set_connected(true).await.unwrap();
        device.set_set_ccd_temperature(-10.0).await.unwrap();

        device.set_cooler_on(true).await.unwrap();

        assert_eq!(device.set_ccd_temperature().await.unwrap(), -10.0);
        assert_eq!(mock.param(ControlType::Cooler), Some(-10.0));
    }

    #[tokio::test]
    async fn cooler_off_clears_manual_pwm_and_engaged_state() {
        // Seed CurPWM nonzero, as if the cooler had been actively regulating,
        // so a subsequent drop to 0.0 is observable evidence of the
        // ControlType::ManualPWM = 0.0 write (the mock mirrors ManualPWM into
        // CurPWM; see MockCameraHandle::param).
        let mock = Arc::new(MockCameraHandle::default().with_param(ControlType::CurPWM, 50.0));
        let device = QhyCameraDevice::new(mock.clone(), None);
        device.set_connected(true).await.unwrap();
        device.set_cooler_on(true).await.unwrap();
        assert!(device.cooler_on().await.unwrap());

        device.set_cooler_on(false).await.unwrap();

        assert!(!device.cooler_on().await.unwrap());
        assert_eq!(mock.param(ControlType::CurPWM), Some(0.0));
    }

    #[tokio::test]
    async fn out_of_range_target_temperature_is_rejected() {
        let device = connected_device(MockCameraHandle::default()).await;
        assert_eq!(
            device
                .set_set_ccd_temperature(-300.0)
                .await
                .unwrap_err()
                .code,
            ASCOMErrorCode::INVALID_VALUE
        );
        assert_eq!(
            device
                .set_set_ccd_temperature(100.0)
                .await
                .unwrap_err()
                .code,
            ASCOMErrorCode::INVALID_VALUE
        );
    }

    #[tokio::test]
    async fn gain_min_max_reflect_cached_range() {
        let device = connected_device(MockCameraHandle::default()).await;
        assert_eq!(device.gain_min().await.unwrap(), 0);
        assert_eq!(device.gain_max().await.unwrap(), 100);
    }

    #[tokio::test]
    async fn a_control_that_vanishes_on_reconnect_stops_being_advertised() {
        // The accessors gate solely on the cache, so the cache has to describe
        // *this* connect: a range left over from the last one would advertise a
        // control the camera no longer has. Same reconnect hygiene as C3.
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default()).await;
        assert_eq!(device.gain_max().await.unwrap(), 100);

        device.set_connected(false).await.unwrap();
        handle.remove_control(ControlType::Gain);
        device.set_connected(true).await.unwrap();

        assert_eq!(
            device.gain_max().await.unwrap_err().code,
            ASCOMErrorCode::NOT_IMPLEMENTED
        );
        // The value lives in the same cell as the range, and went with it.
        assert_eq!(
            device.gain().await.unwrap_err().code,
            ASCOMErrorCode::NOT_IMPLEMENTED
        );
        // The sibling control, still present, is untouched.
        assert_eq!(device.offset_max().await.unwrap(), 255);
    }

    #[test]
    fn ascom_bound_rounds_to_nearest_from_either_side() {
        // The SDK's `f64` carries an integer; float representation can land on
        // either side of it, and truncation only recovers one of them.
        assert_eq!(ascom_bound(99.999_999), Some(100));
        assert_eq!(ascom_bound(100.000_001), Some(100));
        assert_eq!(ascom_bound(100.4), Some(100));
        assert_eq!(ascom_bound(-0.6), Some(-1));
    }

    #[test]
    fn ascom_bound_has_no_answer_outside_i32() {
        // The case a cast has to invent a value for: `as` saturates here, which
        // would advertise `i32::MAX` as a gain the camera never offered.
        assert_eq!(ascom_bound(f64::from(i32::MAX) + 1.0), None);
        assert_eq!(ascom_bound(f64::from(i32::MIN) - 1.0), None);
        assert_eq!(ascom_bound(f64::INFINITY), None);
        // NaN compares false against both ends, so a range check written as two
        // comparisons would let it through to `NaN as i32` — which is 0.
        assert_eq!(ascom_bound(f64::NAN), None);
    }

    #[test]
    fn ascom_bound_keeps_the_extremes_it_can_name() {
        assert_eq!(ascom_bound(f64::from(i32::MAX)), Some(i32::MAX));
        assert_eq!(ascom_bound(f64::from(i32::MIN)), Some(i32::MIN));
    }

    #[tokio::test]
    async fn a_gain_range_outside_i32_leaves_the_control_unadvertised() {
        // Degrade rather than lie: a clamped bound would advertise a maximum the
        // camera then rejects.
        let device = connected_device(
            MockCameraHandle::default()
                .with_range(ControlType::Gain, (0.0, f64::from(i32::MAX) + 1.0, 1.0)),
        )
        .await;
        for code in [
            device.gain().await.unwrap_err().code,
            device.gain_min().await.unwrap_err().code,
            device.gain_max().await.unwrap_err().code,
            device.set_gain(5).await.unwrap_err().code,
        ] {
            assert_eq!(code, ASCOMErrorCode::NOT_IMPLEMENTED);
        }
        // Offset is cached independently and is unaffected.
        assert_eq!(device.offset_max().await.unwrap(), 255);
    }

    /// GO1/C5: a connect seeds the gain and offset by asking the camera what it
    /// holds, and sends it neither — the value is the camera's until a client
    /// sets another.
    #[tokio::test]
    async fn a_connect_seeds_gain_and_offset_from_the_camera_without_writing_them() {
        let (device, mock) = connected_device_with_handle(
            MockCameraHandle::default()
                .with_param(ControlType::Gain, 33.0)
                .with_param(ControlType::Offset, 44.0),
        )
        .await;

        assert_eq!(device.gain().await.unwrap(), 33);
        assert_eq!(device.offset().await.unwrap(), 44);
        let calls = mock.calls();
        assert!(
            !calls
                .iter()
                .any(|c| c == "set_parameter(Gain)" || c == "set_parameter(Offset)"),
            "a connect wrote the gain or offset: {calls:?}"
        );
    }

    /// GO1: `Gain` and `Offset` report the values the next exposure arms, not
    /// the camera's registers — the bargain `BinX` makes. Something that moves
    /// the camera behind the driver is undone by the next exposure, not
    /// reported.
    #[tokio::test]
    async fn gain_and_offset_report_what_the_next_exposure_arms_not_what_the_camera_holds() {
        let (device, mock) = connected_device_with_handle(MockCameraHandle::default()).await;
        mock.preset_param(ControlType::Gain, 70.0);
        mock.preset_param(ControlType::Offset, 70.0);

        assert_eq!(device.gain().await.unwrap(), 10);
        assert_eq!(device.offset().await.unwrap(), 10);
    }

    /// Asserts a `control` whose seed could not be armed (GO1): its member
    /// answers `INVALID_OPERATION` naming the range, an exposure leaves the
    /// control alone, and a value a client then sets is cached without
    /// reaching the camera and armed by the next exposure.
    async fn assert_not_armed_until_set(
        device: &QhyCameraDevice,
        mock: &MockCameraHandle,
        control: ControlType,
    ) {
        let (read, refusal) = if control == ControlType::Gain {
            (
                device.gain().await,
                "the camera reported no gain in [0, 100]; set Gain to choose one",
            )
        } else {
            (
                device.offset().await,
                "the camera reported no offset in [0, 255]; set Offset to choose one",
            )
        };
        let err = read.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
        assert_eq!(err.message, refusal);

        let write = format!("set_parameter({control:?})");
        mock.clear_calls();
        take_a_frame(device).await;
        assert!(
            !mock.calls().contains(&write),
            "an exposure sent a {control:?} nobody chose: {:?}",
            mock.calls()
        );

        let found = mock.param(control);
        if control == ControlType::Gain {
            device.set_gain(5).await.unwrap();
            assert_eq!(device.gain().await.unwrap(), 5);
        } else {
            device.set_offset(5).await.unwrap();
            assert_eq!(device.offset().await.unwrap(), 5);
        }
        assert_eq!(
            mock.param(control),
            found,
            "a {control:?} reached the camera at its setter"
        );
        take_a_frame(device).await;
        assert_eq!(mock.param(control), Some(5.0));
    }

    /// GO1: a gain the camera will not report leaves nothing to seed, and is
    /// no reason to refuse a camera that is otherwise usable.
    #[tokio::test]
    async fn a_gain_the_camera_will_not_report_does_not_fail_the_connect() {
        let handle = MockCameraHandle::default();
        handle.fail_reads_of(ControlType::Gain);
        let (device, mock) = connected_with_small_frame(handle).await;

        assert_eq!(device.offset().await.unwrap(), 10);
        assert_not_armed_until_set(&device, &mock, ControlType::Gain).await;
    }

    /// GO1: a gain reading with no `i32` spelling is not narrowed into one. A
    /// saturated number would be a plausible gain the camera is not set to, and
    /// armed, it would be sent on every exposure.
    #[tokio::test]
    async fn a_gain_the_camera_reports_beyond_i32_is_not_armed() {
        let (device, mock) = connected_with_small_frame(
            MockCameraHandle::default().with_param(ControlType::Gain, f64::from(i32::MAX) + 1.0),
        )
        .await;

        assert_not_armed_until_set(&device, &mock, ControlType::Gain).await;
    }

    /// GO1: a gain reading outside the camera's own advertised range is not
    /// armed. Sent on every exposure, a value the SDK refuses would fail every
    /// `StartExposure` of a client that never touched the gain.
    #[tokio::test]
    async fn a_gain_the_camera_reports_outside_its_range_is_not_armed() {
        let (device, mock) = connected_with_small_frame(
            MockCameraHandle::default().with_param(ControlType::Gain, 150.0),
        )
        .await;

        assert_not_armed_until_set(&device, &mock, ControlType::Gain).await;
    }

    #[tokio::test]
    async fn offset_round_trips_and_rejects_out_of_range() {
        let device = connected_device(MockCameraHandle::default()).await;
        assert_eq!(device.offset_min().await.unwrap(), 0);
        let max = device.offset_max().await.unwrap();
        assert_eq!(max, 255);
        device.set_offset(max).await.unwrap();
        assert_eq!(device.offset().await.unwrap(), max);
        let err = device.set_offset(max + 1).await.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE);
        assert_eq!(err.message, "offset 256 outside [0, 255]");
    }

    /// GO1: the control is advertised — its range fits ASCOM's `i32` — but the
    /// value the camera reports does not. Answering with a wrapped or saturated
    /// number would be worse than refusing: a client would read a plausible
    /// offset the camera is not actually set to, and every exposure would send
    /// it.
    #[tokio::test]
    async fn an_offset_the_camera_reports_beyond_i32_is_not_armed() {
        let (device, mock) = connected_with_small_frame(
            MockCameraHandle::default().with_param(ControlType::Offset, 3e9),
        )
        .await;

        assert_not_armed_until_set(&device, &mock, ControlType::Offset).await;
    }

    #[tokio::test]
    async fn offset_not_implemented_without_control() {
        let device =
            connected_device(MockCameraHandle::default().without_control(ControlType::Offset))
                .await;
        assert_eq!(
            device.offset().await.unwrap_err().code,
            ASCOMErrorCode::NOT_IMPLEMENTED
        );
        assert_eq!(
            device.set_offset(5).await.unwrap_err().code,
            ASCOMErrorCode::NOT_IMPLEMENTED
        );
    }

    /// GO2: a control the camera does not have is never sent, so a model
    /// without one takes its frames without being asked for it.
    #[tokio::test]
    async fn an_exposure_sends_no_gain_or_offset_to_a_camera_without_them() {
        let (device, mock) = connected_with_small_frame(
            MockCameraHandle::default()
                .without_control(ControlType::Gain)
                .without_control(ControlType::Offset),
        )
        .await;
        mock.clear_calls();

        take_a_frame(&device).await;

        let calls = mock.calls();
        assert!(
            !calls
                .iter()
                .any(|c| c == "set_parameter(Gain)" || c == "set_parameter(Offset)"),
            "an exposure sent a control the camera does not have: {calls:?}"
        );
    }

    /// R2/GO2: the gain and offset reach the camera as the exposure arms, under
    /// the claim the exposure holds, in the vendor's single-frame order: after
    /// the region, the gain before the offset, and both ahead of the exposure
    /// time.
    #[tokio::test]
    async fn an_exposure_arms_its_gain_and_offset_after_its_region_and_before_its_exposure_time() {
        let (device, mock) = connected_with_small_frame(MockCameraHandle::default()).await;
        device.set_gain(33).await.unwrap();
        device.set_offset(44).await.unwrap();
        mock.clear_calls();

        take_a_frame(&device).await;

        let calls = mock.calls();
        let at = |call: &str| {
            calls
                .iter()
                .position(|c| c == call)
                .unwrap_or_else(|| panic!("the exposure did not send {call}: {calls:?}"))
        };
        let (region, gain, offset, exposure) = (
            at("set_roi"),
            at("set_parameter(Gain)"),
            at("set_parameter(Offset)"),
            at("set_parameter(Exposure)"),
        );
        assert!(
            region < gain && gain < offset && offset < exposure,
            "armed out of the single-frame sample's order: {calls:?}"
        );
        assert_eq!(mock.param(ControlType::Gain), Some(33.0));
        assert_eq!(mock.param(ControlType::Offset), Some(44.0));
    }

    /// GO2: every exposure sends its gain and offset, not only ones a client
    /// changed or ones the last exposure did not send. The camera can hold
    /// something else than the cache — an init resets them on some models
    /// (RM4) — and an arm that skipped unchanged values would take the frame
    /// there.
    #[tokio::test]
    async fn an_exposure_sends_its_gain_and_offset_even_when_the_client_left_them_alone() {
        let (device, mock) = connected_with_small_frame(MockCameraHandle::default()).await;
        // Seeded at 10 by the connect and armed by one frame, with the camera
        // since moved behind the driver.
        take_a_frame(&device).await;
        mock.preset_param(ControlType::Gain, 0.0);
        mock.preset_param(ControlType::Offset, 0.0);

        take_a_frame(&device).await;

        assert_eq!(
            mock.param(ControlType::Gain),
            Some(10.0),
            "the exposure did not send a gain the client had not changed"
        );
        assert_eq!(
            mock.param(ControlType::Offset),
            Some(10.0),
            "the exposure did not send an offset the client had not changed"
        );
    }

    /// GO2: a gain or offset set while an exposure owns the device is taken,
    /// as a bin set then is, and applies from the next exposure. It never
    /// reaches the camera under the frame being read out — which, by the
    /// vendor's account, is when the camera applies them.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_gain_and_offset_set_during_an_exposure_are_taken_for_the_next_one() {
        let (device, mock) = connected_with_small_frame(MockCameraHandle::default()).await;
        mock.hold_readout();
        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        await_readout(&mock).await;

        device.set_gain(55).await.unwrap();
        device.set_offset(40).await.unwrap();
        assert_eq!(
            device.gain().await.unwrap(),
            55,
            "Gain reports the gain the next exposure arms"
        );
        assert_eq!(device.offset().await.unwrap(), 40);
        for _ in 0..50 {
            assert_eq!(
                mock.param(ControlType::Gain),
                Some(10.0),
                "a gain reached a camera that was reading out"
            );
            assert_eq!(
                mock.param(ControlType::Offset),
                Some(10.0),
                "an offset reached a camera that was reading out"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }

        mock.release_readout();
        assert!(
            device.wait_until_drained(Duration::from_secs(30)).await,
            "capture task did not drain in time"
        );
        take_a_frame(&device).await;
        assert_eq!(
            mock.param(ControlType::Gain),
            Some(55.0),
            "the next exposure did not arm the gain"
        );
        assert_eq!(
            mock.param(ControlType::Offset),
            Some(40.0),
            "the next exposure did not arm the offset"
        );
    }

    /// R2/GO2: an exposure arms the gain and offset it read with its geometry,
    /// not whatever is cached by the time it reaches them. A set landing while
    /// the exposure is arming its region is the next frame's — the frame
    /// `StartExposure` accepted is the frame that is armed.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_gain_and_offset_set_while_an_exposure_arms_are_taken_for_the_next_one() {
        let (device, mock) = connected_with_small_frame(MockCameraHandle::default()).await;
        mock.hold_set_roi();
        let exposing = {
            let device = device.clone();
            tokio::spawn(
                async move { device.start_exposure(Duration::from_millis(10), true).await },
            )
        };
        await_set_roi(&mock).await;

        device.set_gain(55).await.unwrap();
        device.set_offset(40).await.unwrap();

        mock.release_set_roi();
        exposing.await.unwrap().unwrap();
        assert!(
            device.wait_until_drained(Duration::from_secs(30)).await,
            "capture task did not drain in time"
        );
        assert_eq!(
            mock.param(ControlType::Gain),
            Some(10.0),
            "a gain set after the exposure read its geometry was armed into its frame"
        );
        assert_eq!(
            mock.param(ControlType::Offset),
            Some(10.0),
            "an offset set after the exposure read its geometry was armed into its frame"
        );
        take_a_frame(&device).await;
        assert_eq!(mock.param(ControlType::Gain), Some(55.0));
        assert_eq!(mock.param(ControlType::Offset), Some(40.0));
    }

    /// R2/GO2: a gain the camera refuses as the exposure arms fails the
    /// `StartExposure` as `INVALID_OPERATION` with the SDK's own words, before
    /// any exposure time is armed, and the device is handed back — so the next
    /// exposure arms it once the camera takes it.
    #[tokio::test]
    async fn a_gain_the_sdk_refuses_fails_the_exposure_and_hands_the_device_back() {
        let (device, mock) = connected_with_small_frame(MockCameraHandle::default()).await;
        device.set_gain(33).await.unwrap();
        mock.fail_writes_of(ControlType::Gain);
        mock.clear_calls();

        let err = device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
        assert_eq!(
            err.message,
            "failed to set gain: simulated Gain write failure"
        );
        assert!(
            !mock.calls().iter().any(|c| c == "set_parameter(Exposure)"),
            "an exposure time was armed beside a gain the camera refused"
        );
        assert_eq!(device.camera_state().await.unwrap(), CameraState::Idle);

        mock.allow_writes_of(ControlType::Gain);
        take_a_frame(&device).await;
        assert_eq!(mock.param(ControlType::Gain), Some(33.0));
    }

    /// R2/GO2: the offset is held to the gain's rule — refused as the exposure
    /// arms, it fails the `StartExposure` and hands the device back.
    #[tokio::test]
    async fn an_offset_the_sdk_refuses_fails_the_exposure_and_hands_the_device_back() {
        let (device, mock) = connected_with_small_frame(MockCameraHandle::default()).await;
        device.set_offset(44).await.unwrap();
        mock.fail_writes_of(ControlType::Offset);
        mock.clear_calls();

        let err = device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
        assert_eq!(
            err.message,
            "failed to set offset: simulated Offset write failure"
        );
        assert!(
            !mock.calls().iter().any(|c| c == "set_parameter(Exposure)"),
            "an exposure time was armed beside an offset the camera refused"
        );
        assert_eq!(device.camera_state().await.unwrap(), CameraState::Idle);

        mock.allow_writes_of(ControlType::Offset);
        take_a_frame(&device).await;
        assert_eq!(mock.param(ControlType::Offset), Some(44.0));
    }

    #[tokio::test]
    async fn exposure_limits_reflect_cached_range() {
        let device = connected_device(MockCameraHandle::default()).await;
        assert_eq!(
            device.exposure_min().await.unwrap(),
            Duration::from_micros(1)
        );
        assert_eq!(
            device.exposure_max().await.unwrap(),
            Duration::from_hours(1)
        );
        assert_eq!(
            device.exposure_resolution().await.unwrap(),
            Duration::from_micros(1)
        );
    }

    /// RM1: the list and the mode in force come from what the connect read, not
    /// from the SDK — whose own read reports the mode it last *recorded*,
    /// whether or not the camera was ever switched into it.
    #[tokio::test]
    async fn readout_modes_are_answered_from_what_the_connect_read() {
        let (device, mock) = connected_device_with_handle(two_mode_mock()).await;
        assert_eq!(
            device.readout_modes().await.unwrap(),
            vec!["Standard".to_string(), "Bin3*3Mode (hardware)".to_string()]
        );
        assert_eq!(device.readout_mode().await.unwrap(), 0);

        // The SDK records a mode that no init has applied.
        mock.set_readout_mode(1).unwrap();
        assert_eq!(
            device.readout_mode().await.unwrap(),
            0,
            "ReadoutMode reported a mode the camera was never switched into"
        );
        assert_eq!(
            device.set_readout_mode(2).await.unwrap_err().code,
            ASCOMErrorCode::INVALID_VALUE
        );
    }

    #[tokio::test]
    async fn sensor_name_is_the_serial_prefix() {
        // unique_id "SIM-QHY178M" → "SIM".
        let device = connected_device(MockCameraHandle::default()).await;
        assert_eq!(device.sensor_name().await.unwrap(), "SIM");
    }

    #[tokio::test]
    async fn device_metadata_reports_expected_strings() {
        let device = connected_device(MockCameraHandle::default()).await;
        assert_eq!(
            device.driver_info().await.unwrap(),
            "rusty-photon qhy-camera"
        );
        assert_eq!(
            device.driver_version().await.unwrap(),
            env!("CARGO_PKG_VERSION")
        );
        assert_eq!(device.description().await.unwrap(), "QHYCCD camera");
    }

    #[tokio::test]
    async fn no_action_is_offered_and_config_get_is_not_implemented() {
        let device = connected_device(MockCameraHandle::default()).await;
        assert_eq!(
            device.supported_actions().await.unwrap(),
            Vec::<String>::new()
        );
        let error = device
            .action("config.get".to_string(), String::new())
            .await
            .unwrap_err();
        assert_eq!(error.code, ASCOMErrorCode::ACTION_NOT_IMPLEMENTED);
    }

    #[tokio::test]
    async fn capability_flags_are_fixed() {
        let device = connected_device(MockCameraHandle::default()).await;
        assert!(device.can_abort_exposure().await.unwrap());
        assert!(!device.can_stop_exposure().await.unwrap());
        assert!(!device.can_pulse_guide().await.unwrap());
    }

    #[tokio::test]
    async fn cooling_capabilities_and_temperature_readback() {
        let device = connected_device(MockCameraHandle::default()).await;
        assert!(device.can_get_cooler_power().await.unwrap());
        // MockCameraHandle::default() seeds CurTemp at 20.0 °C.
        assert_eq!(device.ccd_temperature().await.unwrap(), 20.0);
    }

    /// A property read must not be made on the async executor: the SDK call is
    /// blocking USB I/O, and a driver that makes it inline stalls every other
    /// Alpaca request sharing that worker for its duration.
    ///
    /// The **current-thread** flavor is what turns "does not stall the
    /// executor" into something a test can see: there, a spawned task can only
    /// be polled when the current one yields. A read that goes through
    /// `spawn_blocking` yields while the SDK call is in flight, so the other
    /// task runs; a read made inline never yields at all, and the flag below is
    /// still unset when the read returns. Spelled out rather than left to
    /// `#[tokio::test]`'s default, because a multi-thread runtime would let the
    /// other task run either way and the test would pass without testing
    /// anything.
    ///
    /// The mock holds the read inside the SDK until the other task has run and
    /// released it, so the offloaded case parks rather than finishing on the
    /// first poll however the two threads are scheduled. Made inline, the read
    /// can be released by nobody: it sits out the mock's backstop, and returns
    /// with the flag unset.
    #[tokio::test(flavor = "current_thread")]
    async fn a_property_read_leaves_the_executor_free() {
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default()).await;
        handle.hold_parameter_reads();
        let ran_meanwhile = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&ran_meanwhile);
        let other = tokio::spawn(async move {
            flag.store(true, Ordering::Release);
            handle.release_parameter_reads();
        });

        device.ccd_temperature().await.unwrap();

        assert!(
            ran_meanwhile.load(Ordering::Acquire),
            "nothing else on the runtime could run while a property read was in \
             the SDK: the read is being made on the async executor, so every \
             other Alpaca request waits out its USB round-trip"
        );
        other.await.unwrap();
    }

    /// `ensure_connected` runs before the SDK hop and is a check, not a guard,
    /// so a disconnect can land in between. The client asked a question about a
    /// device that went away; it should be told that, not handed whichever code
    /// that particular call site spells a dead handle as.
    #[tokio::test]
    async fn a_call_that_loses_a_race_with_a_disconnect_reports_not_connected() {
        let device = connected_device(MockCameraHandle::default()).await;
        let err = device
            .on_handle(|h| {
                // Stands in for the disconnect landing after the pre-check: the
                // handle is closed, and the SDK call then fails because of it.
                h.close().unwrap();
                Err::<(), _>(ASCOMError::INVALID_VALUE)
            })
            .await
            .unwrap_err();
        assert_eq!(
            err.code,
            ASCOMErrorCode::NOT_CONNECTED,
            "a read that lost a race with a disconnect reported the SDK's \
             complaint instead of the disconnect, so the code a client sees \
             depends on where in the race it landed"
        );
    }

    /// The rewrite above is scoped to failures on a handle that has *gone*: a
    /// camera that is still connected and refuses a call must keep saying why.
    #[tokio::test]
    async fn a_failed_call_on_a_live_handle_keeps_its_own_error() {
        let device = connected_device(MockCameraHandle::default()).await;
        let err = device
            .on_handle(|_| Err::<(), _>(ASCOMError::INVALID_VALUE))
            .await
            .unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE);
    }

    #[tokio::test]
    async fn cooling_is_not_implemented_without_cooler_control() {
        let device =
            connected_device(MockCameraHandle::default().without_control(ControlType::Cooler))
                .await;
        assert!(!device.can_set_ccd_temperature().await.unwrap());
        assert!(!device.can_get_cooler_power().await.unwrap());
        for code in [
            device.ccd_temperature().await.unwrap_err().code,
            device.cooler_on().await.unwrap_err().code,
            device.set_cooler_on(true).await.unwrap_err().code,
            device.cooler_power().await.unwrap_err().code,
            device
                .set_set_ccd_temperature(-10.0)
                .await
                .unwrap_err()
                .code,
        ] {
            assert_eq!(code, ASCOMErrorCode::NOT_IMPLEMENTED);
        }
    }

    #[tokio::test]
    async fn geometry_roi_and_bin_getters_report_cached_values() {
        let device = connected_device(MockCameraHandle::default()).await;
        assert_eq!(device.pixel_size_x().await.unwrap(), 2.4);
        assert_eq!(device.pixel_size_y().await.unwrap(), 2.4);
        // The intended ROI defaults to the full effective area at connect.
        assert_eq!(device.num_x().await.unwrap(), 3072);
        assert_eq!(device.num_y().await.unwrap(), 2048);
        assert_eq!(device.start_x().await.unwrap(), 0);
        assert_eq!(device.start_y().await.unwrap(), 0);
        assert_eq!(device.bin_x().await.unwrap(), 1);
        assert_eq!(device.bin_y().await.unwrap(), 1);
        assert_eq!(device.max_bin_y().await.unwrap(), 2);
        assert!(!device.can_asymmetric_bin().await.unwrap());
    }

    #[tokio::test]
    async fn roi_setters_round_trip() {
        let device = connected_device(MockCameraHandle::default()).await;
        device.set_num_x(64).await.unwrap();
        device.set_num_y(48).await.unwrap();
        device.set_start_x(10).await.unwrap();
        device.set_start_y(20).await.unwrap();
        assert_eq!(device.num_x().await.unwrap(), 64);
        assert_eq!(device.num_y().await.unwrap(), 48);
        assert_eq!(device.start_x().await.unwrap(), 10);
        assert_eq!(device.start_y().await.unwrap(), 20);
    }

    #[tokio::test]
    async fn set_bin_y_mirrors_bin_x() {
        let device = connected_device(MockCameraHandle::default()).await;
        device.set_bin_y(2).await.unwrap();
        assert_eq!(device.bin_x().await.unwrap(), 2);
        assert_eq!(device.bin_y().await.unwrap(), 2);
    }

    #[tokio::test]
    async fn last_exposure_metadata_is_unset_before_first_exposure() {
        let device = connected_device(MockCameraHandle::default()).await;
        assert_eq!(
            device.last_exposure_start_time().await.unwrap_err().code,
            ASCOMErrorCode::VALUE_NOT_SET
        );
        assert_eq!(
            device.last_exposure_duration().await.unwrap_err().code,
            ASCOMErrorCode::VALUE_NOT_SET
        );
    }

    /// R2: the bin is the first thing an exposure arms, so a camera that
    /// refuses it fails the `StartExposure` as `INVALID_OPERATION`, with no
    /// region armed, and the device is handed back.
    #[tokio::test]
    async fn a_bin_the_sdk_refuses_fails_the_exposure_and_hands_the_device_back() {
        let (device, mock) = connected_device_with_handle(MockCameraHandle::default()).await;
        device.set_bin_x(2).await.unwrap();
        mock.fail_set_controls.store(true, Ordering::SeqCst);
        mock.clear_calls();

        let err = device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
        assert!(err.message.contains("binning mode"), "{}", err.message);
        assert!(
            !mock.calls().iter().any(|c| c == "set_roi"),
            "a region was armed at a bin the camera refused"
        );
        assert_eq!(device.camera_state().await.unwrap(), CameraState::Idle);

        mock.fail_set_controls.store(false, Ordering::SeqCst);
        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        assert!(
            device.wait_until_drained(Duration::from_secs(30)).await,
            "capture task did not drain in time"
        );
        assert_eq!(mock.bin(), (2, 2));
    }

    #[tokio::test]
    async fn handshake_rejects_camera_without_single_frame_mode() {
        // open() succeeds, but a camera that doesn't advertise single-frame mode
        // can't be driven — connect must fail and leave it disconnected.
        let handle = MockCameraHandle::default().without_control(ControlType::CamSingleFrameMode);
        let device = QhyCameraDevice::new(Arc::new(handle), None);
        assert_eq!(
            device.set_connected(true).await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
        assert!(!device.connected().await.unwrap());
    }

    #[tokio::test]
    async fn bin_change_rederives_the_roi_and_rejects_unsupported() {
        let device = connected_device(MockCameraHandle::default()).await;
        device.set_num_x(3072).await.unwrap();
        device.set_num_y(2048).await.unwrap();
        device.set_bin_x(2).await.unwrap();
        assert_eq!(device.bin_x().await.unwrap(), 2);
        assert_eq!(device.num_x().await.unwrap(), 1536);
        assert_eq!(device.num_y().await.unwrap(), 1024);
        assert_eq!(
            device.set_bin_x(99).await.unwrap_err().code,
            ASCOMErrorCode::INVALID_VALUE
        );
    }

    /// A sensor whose readable area starts inside the chip, the way a
    /// QHY600M's does (chip 9600x6422, effective area `(24, 0, 9576x6388)`).
    fn margined_mock() -> MockCameraHandle {
        let mock = MockCameraHandle::default();
        mock.set_effective_area(area(24, 0, 3048, 2048));
        mock
    }

    #[tokio::test]
    async fn camera_size_is_the_effective_area_not_the_chip() {
        let device = connected_device(margined_mock()).await;
        assert_eq!(device.camera_x_size().await.unwrap(), 3048);
        assert_eq!(device.camera_y_size().await.unwrap(), 2048);
        // ASCOM's stated defaults: StartX/StartY 0, NumX/NumY the camera size.
        assert_eq!(device.start_x().await.unwrap(), 0);
        assert_eq!(device.start_y().await.unwrap(), 0);
        assert_eq!(device.num_x().await.unwrap(), 3048);
        assert_eq!(device.num_y().await.unwrap(), 2048);
    }

    #[tokio::test]
    async fn a_sub_frame_reaching_into_the_margin_is_rejected() {
        let device = connected_device(margined_mock()).await;
        // The chip's width: 24 of these columns are never read out.
        device.set_num_x(3072).await.unwrap();
        let err = device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE);
    }

    #[tokio::test]
    async fn the_default_frame_is_armed_where_the_chip_has_the_sensor() {
        let (device, mock) = connected_device_with_handle(margined_mock()).await;
        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        assert!(
            device.wait_until_drained(Duration::from_secs(30)).await,
            "capture task did not drain in time"
        );
        assert_eq!(
            mock.get_current_roi().unwrap(),
            area(24, 0, 3048, 2048),
            "the SDK was handed the client's coordinates instead of the chip's"
        );
        let image = device.image_array().await.unwrap();
        assert_eq!((image.dim().0, image.dim().1), (3048, 2048));
    }

    #[tokio::test]
    async fn a_sub_frame_is_offset_by_the_effective_origin() {
        let (device, mock) = connected_device_with_handle(margined_mock()).await;
        device.set_start_x(10).await.unwrap();
        device.set_start_y(5).await.unwrap();
        device.set_num_x(100).await.unwrap();
        device.set_num_y(50).await.unwrap();
        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        assert!(
            device.wait_until_drained(Duration::from_secs(30)).await,
            "capture task did not drain in time"
        );
        assert_eq!(mock.get_current_roi().unwrap(), area(34, 5, 100, 50));
        // The client still sees the region it asked for.
        assert_eq!(device.start_x().await.unwrap(), 10);
        let image = device.image_array().await.unwrap();
        assert_eq!((image.dim().0, image.dim().1), (100, 50));
    }

    #[tokio::test]
    async fn binning_scales_the_effective_origin_with_the_frame() {
        let (device, mock) = connected_device_with_handle(margined_mock()).await;
        device.set_bin_x(2).await.unwrap();
        // B3 derives the default frame from the sensor, not the chip.
        assert_eq!(device.num_x().await.unwrap(), 1524);
        assert_eq!(device.num_y().await.unwrap(), 1024);
        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        assert!(
            device.wait_until_drained(Duration::from_secs(30)).await,
            "capture task did not drain in time"
        );
        assert_eq!(mock.get_current_roi().unwrap(), area(12, 0, 1524, 1024));
    }

    /// The QHY600M as the SDK describes it: a 9576x6388 effective area
    /// starting at column 24, and bins 1 through 4.
    fn qhy600m_mock() -> MockCameraHandle {
        let mock = MockCameraHandle::default()
            .with_control(ControlType::CamBin3x3mode, 1)
            .with_control(ControlType::CamBin4x4mode, 1);
        mock.set_effective_area(area(24, 0, 9576, 6388));
        mock
    }

    #[tokio::test]
    async fn the_reported_sensor_is_reduced_until_every_binned_full_frame_is_even() {
        let device = connected_device(qhy600m_mock()).await;
        // 9576 already divides by every bin into an even width; 6388 does not
        // — 6388 / 3 is 2129, an odd height the camera fills one row short —
        // so four rows are given up to make each binned full frame deliverable.
        assert_eq!(device.camera_x_size().await.unwrap(), 9576);
        assert_eq!(device.camera_y_size().await.unwrap(), 6384);
        assert_eq!(device.num_x().await.unwrap(), 9576);
        assert_eq!(device.num_y().await.unwrap(), 6384);
    }

    #[tokio::test]
    async fn the_full_frame_at_every_bin_is_armed_even() {
        // What is pinned here is the region the driver asks the SDK for and
        // the shape it unpacks — both extents even at every bin, at the origin
        // the margin puts them. That such a region comes back *whole* is the
        // camera's half of the contract, measured on the QHY600M and recorded
        // in the design doc (R4); this mock's frames are zeros by
        // construction, so the edge assertion belongs against the simulated
        // camera's odd-edge readout, where the BDD suite makes it.
        for (bin, sdk) in [
            (1u8, area(24, 0, 9576, 6384)),
            (2, area(12, 0, 4788, 3192)),
            (3, area(8, 0, 3192, 2128)),
            (4, area(6, 0, 2394, 1596)),
        ] {
            let (device, mock) = connected_device_with_handle(qhy600m_mock()).await;
            device.set_bin_x(bin).await.unwrap();
            assert_eq!(device.num_x().await.unwrap(), sdk.width, "bin {bin} NumX");
            assert_eq!(device.num_y().await.unwrap(), sdk.height, "bin {bin} NumY");
            device
                .start_exposure(Duration::from_millis(10), true)
                .await
                .unwrap();
            assert!(
                device.wait_until_drained(Duration::from_secs(30)).await,
                "capture task did not drain in time"
            );
            assert_eq!(
                mock.get_current_roi().unwrap(),
                sdk,
                "bin {bin} armed region"
            );
            let image = device.image_array().await.unwrap();
            assert_eq!(
                (image.dim().0, image.dim().1),
                (
                    usize::try_from(sdk.width).unwrap(),
                    usize::try_from(sdk.height).unwrap()
                ),
                "bin {bin} delivered frame"
            );
        }
    }

    #[tokio::test]
    async fn an_odd_sub_frame_extent_is_rejected_at_start_exposure() {
        let device = connected_device(qhy600m_mock()).await;
        device.set_num_x(100).await.unwrap();
        device.set_num_y(101).await.unwrap();
        let err = device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE);
        assert!(err.message.contains("multiple of 2"), "{}", err.message);
    }

    #[tokio::test]
    async fn walking_the_bins_and_back_returns_the_whole_frame() {
        // Every view derives from the same unbinned source (B3), so the walk
        // returns the whole frame; R4's reduction is what keeps each binned
        // full frame an extent the sensor will actually read out.
        let device = connected_device(qhy600m_mock()).await;
        for bin in [2, 3, 4, 1] {
            device.set_bin_x(bin).await.unwrap();
        }
        assert_eq!(device.num_x().await.unwrap(), 9576);
        assert_eq!(device.num_y().await.unwrap(), 6384);
    }

    /// RM1: the SDK records a readout mode and applies it only inside
    /// `InitQHYCCD`, so a change runs the vendor's whole switch — stream mode,
    /// mode, init, then the transfer depth the init resets — and only then asks
    /// the camera what the mode is.
    #[tokio::test]
    async fn a_readout_mode_change_reinitializes_the_camera_in_the_new_mode() {
        let (device, mock) = connected_device_with_handle(two_mode_mock()).await;
        mock.clear_calls();

        device.set_readout_mode(1).await.unwrap();

        assert_eq!(
            mock.calls()[..4],
            [
                "set_stream_mode_single",
                "set_readout_mode(1)",
                "init",
                "set_transfer_bit_16"
            ],
            "the mode was not applied by an init"
        );
        assert_eq!(mock.applied_mode(), 1);
        assert_eq!(
            mock.init_calls.load(Ordering::SeqCst),
            2,
            "one init for the connect and one for the change"
        );
        assert_eq!(device.readout_mode().await.unwrap(), 1);
    }

    /// RM1: everything the connect read about mode 0 is read again for the new
    /// mode, and published as that mode's — the sensor, the pixel, the bins B1
    /// validates against, and the exposure, gain and offset bounds — and the
    /// camera is left at bin 1 with the new full frame as its sub-frame, which
    /// is what the next exposure arms.
    #[tokio::test]
    async fn a_readout_mode_change_re_reads_everything_the_mode_decides() {
        let (device, mock) = connected_device_with_handle(two_mode_mock()).await;
        device.set_bin_x(2).await.unwrap();
        device.set_num_x(100).await.unwrap();
        // The camera where a bin-2 frame leaves it: the switch must re-bin it
        // before reading the new mode's area, which the SDK scales by the bin.
        mock.preset_bin(2, 2);
        // What the new mode offers besides its sensor: no 2x2, and other bounds.
        mock.remove_control(ControlType::CamBin2x2mode);
        mock.set_range(ControlType::Gain, (0.0, 50.0, 1.0));
        mock.set_range(ControlType::Offset, (0.0, 100.0, 1.0));
        mock.set_range(ControlType::Exposure, (10.0, 1_000_000.0, 1.0));

        device.set_readout_mode(1).await.unwrap();

        assert_eq!(device.camera_x_size().await.unwrap(), 1016);
        assert_eq!(device.camera_y_size().await.unwrap(), 682);
        assert_eq!(device.pixel_size_x().await.unwrap(), 7.2);
        assert_eq!(device.max_bin_x().await.unwrap(), 1);
        assert_eq!(
            device.set_bin_x(2).await.unwrap_err().code,
            ASCOMErrorCode::INVALID_VALUE,
            "B1 still validates against the previous mode's bins"
        );
        assert_eq!(device.gain_max().await.unwrap(), 50);
        assert_eq!(device.offset_max().await.unwrap(), 100);
        assert_eq!(
            device.set_gain(51).await.unwrap_err().code,
            ASCOMErrorCode::INVALID_VALUE,
            "a gain is still checked against the previous mode's range"
        );
        // The gain and offset the connect seeded fit the new ranges, so they
        // are carried over (RM4).
        assert_eq!(device.gain().await.unwrap(), 10);
        assert_eq!(device.offset().await.unwrap(), 10);
        assert_eq!(device.exposure_max().await.unwrap(), Duration::from_secs(1));

        assert_eq!(mock.bin(), (1, 1), "the SDK was left binned");
        assert_eq!(device.bin_x().await.unwrap(), 1);
        assert_eq!(device.start_x().await.unwrap(), 0);
        assert_eq!(device.num_x().await.unwrap(), 1016);
        assert_eq!(device.num_y().await.unwrap(), 682);
        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        assert!(
            device.wait_until_drained(Duration::from_secs(30)).await,
            "capture task did not drain in time"
        );
        assert_eq!(
            mock.get_current_roi().unwrap(),
            area(8, 0, 1016, 682),
            "the frame is armed from the new mode's readable area"
        );
    }

    /// RM1: re-selecting the mode in force is not a mode change. Nothing reaches
    /// the camera, and the bin and sub-frame the client set are kept — a client
    /// that sends its whole configuration before every frame must not lose them.
    #[tokio::test]
    async fn selecting_the_mode_in_force_changes_nothing() {
        let (device, mock) = connected_device_with_handle(two_mode_mock()).await;
        device.set_bin_x(2).await.unwrap();
        device.set_start_x(10).await.unwrap();
        device.set_num_x(100).await.unwrap();
        mock.clear_calls();

        device.set_readout_mode(0).await.unwrap();

        assert_eq!(mock.calls(), Vec::<String>::new());
        assert_eq!(mock.init_calls.load(Ordering::SeqCst), 1);
        assert_eq!(device.bin_x().await.unwrap(), 2);
        assert_eq!(device.start_x().await.unwrap(), 10);
        assert_eq!(device.num_x().await.unwrap(), 100);
    }

    /// RM1/C8: a second mode change waits for the first on the connection's
    /// lifecycle lock rather than being refused or overlapping it, then decides
    /// from the mode the first left the camera in.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_second_readout_mode_change_waits_for_the_first() {
        let handle = Arc::new(two_mode_mock());
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None);
        device.connect().await.unwrap();

        handle.hold_init();
        let first = {
            let device = device.clone();
            tokio::spawn(async move { device.set_readout_mode(1).await })
        };
        await_init(&handle).await;
        let second = {
            let device = device.clone();
            tokio::spawn(async move { device.set_readout_mode(0).await })
        };
        for _ in 0..50 {
            assert!(
                !second.is_finished(),
                "the second mode change did not wait for the first"
            );
            assert_eq!(
                handle.init_calls.load(Ordering::SeqCst),
                2,
                "the second mode change reached the camera while the first was in it"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }

        handle.release_init();
        first.await.unwrap().unwrap();
        second.await.unwrap().unwrap();
        assert_eq!(device.readout_mode().await.unwrap(), 0);
        assert_eq!(handle.applied_mode(), 0);
        assert_eq!(device.camera_x_size().await.unwrap(), 3072);
    }

    /// RM4: a mode change writes no gain and no offset — not even on a model
    /// whose init resets them. Putting them back is the next exposure's work
    /// (GO2), so nothing here can land a value on a camera the change has
    /// just re-initialized.
    #[tokio::test]
    async fn a_readout_mode_change_sends_the_camera_no_gain_or_offset() {
        let (device, mock) = connected_device_with_handle(two_mode_mock()).await;
        mock.init_resets_gain_offset.store(true, Ordering::SeqCst);
        device.set_gain(42).await.unwrap();
        device.set_offset(17).await.unwrap();
        mock.clear_calls();

        device.set_readout_mode(1).await.unwrap();

        let calls = mock.calls();
        assert!(
            !calls
                .iter()
                .any(|c| c == "set_parameter(Gain)" || c == "set_parameter(Offset)"),
            "a mode change wrote the gain or offset: {calls:?}"
        );
    }

    /// RM4/GO2: on a model whose init resets the gain and offset, the values a
    /// client set are carried over in the cache and put back by the next
    /// exposure, before its frame — the re-set the vendor's switch procedure
    /// asks for.
    #[tokio::test]
    async fn a_gain_and_offset_the_init_reset_are_put_back_by_the_next_exposure() {
        let (device, mock) = connected_device_with_handle(two_mode_mock()).await;
        mock.init_resets_gain_offset.store(true, Ordering::SeqCst);
        device.set_gain(42).await.unwrap();
        device.set_offset(17).await.unwrap();

        device.set_readout_mode(1).await.unwrap();

        assert_eq!(device.gain().await.unwrap(), 42);
        assert_eq!(device.offset().await.unwrap(), 17);
        assert_eq!(
            mock.param(ControlType::Gain),
            Some(0.0),
            "the mode change put back a gain the init had reset"
        );
        take_a_frame(&device).await;
        assert_eq!(mock.param(ControlType::Gain), Some(42.0));
        assert_eq!(mock.param(ControlType::Offset), Some(17.0));
    }

    /// RM4: a gain the new mode's range does not admit is replaced by the
    /// camera's own reading after the init — the value a connect would seed —
    /// rather than clamped, which would be a gain nobody asked for. The change
    /// still succeeds, and the next exposure arms the replacement.
    #[tokio::test]
    async fn a_gain_the_new_mode_does_not_admit_is_replaced_by_the_cameras_reading() {
        let (device, mock) = connected_device_with_handle(two_mode_mock()).await;
        mock.init_resets_gain_offset.store(true, Ordering::SeqCst);
        device.set_gain(80).await.unwrap();
        mock.set_range(ControlType::Gain, (0.0, 50.0, 1.0));
        mock.clear_calls();

        device.set_readout_mode(1).await.unwrap();

        assert_eq!(device.gain().await.unwrap(), 0);
        take_a_frame(&device).await;
        assert!(
            mock.calls().iter().any(|c| c == "set_parameter(Gain)"),
            "the next exposure did not arm the replacement: {:?}",
            mock.calls()
        );
        assert_eq!(mock.param(ControlType::Gain), Some(0.0));
    }

    /// RM4: the offset is held to the gain's rule — one the new mode's range
    /// does not admit is replaced by the camera's reading, and the change still
    /// succeeds.
    #[tokio::test]
    async fn an_offset_the_new_mode_does_not_admit_is_replaced_by_the_cameras_reading() {
        let (device, mock) = connected_device_with_handle(two_mode_mock()).await;
        mock.init_resets_gain_offset.store(true, Ordering::SeqCst);
        device.set_offset(80).await.unwrap();
        mock.set_range(ControlType::Offset, (0.0, 50.0, 1.0));
        mock.clear_calls();

        device.set_readout_mode(1).await.unwrap();

        assert_eq!(device.offset().await.unwrap(), 0);
        take_a_frame(&device).await;
        assert!(
            mock.calls().iter().any(|c| c == "set_parameter(Offset)"),
            "the next exposure did not arm the replacement: {:?}",
            mock.calls()
        );
        assert_eq!(mock.param(ControlType::Offset), Some(0.0));
    }

    /// RM4: with `disable_auto_cooler` set, the SDK switches the TEC off inside
    /// every init. A client that has the cooler engaged has its target put back
    /// after the init, so `CoolerOn` goes on describing a running cooler.
    #[tokio::test]
    async fn an_engaged_cooler_is_re_asserted_after_the_re_initialization() {
        let (device, mock) = connected_device_with_handle(two_mode_mock()).await;
        mock.init_stops_cooler.store(true, Ordering::SeqCst);
        device.set_set_ccd_temperature(-10.0).await.unwrap();
        device.set_cooler_on(true).await.unwrap();
        mock.clear_calls();

        device.set_readout_mode(1).await.unwrap();

        assert_eq!(mock.param(ControlType::Cooler), Some(-10.0));
        let calls = mock.calls();
        let init = calls.iter().position(|c| c == "init").unwrap();
        let cooler = calls
            .iter()
            .position(|c| c == "set_parameter(Cooler)")
            .unwrap();
        assert!(cooler > init, "the target was re-asserted before the init");
    }

    /// RM4: a cooler nobody engaged is not touched — the re-assertion restores a
    /// client's command, and there is none to restore.
    #[tokio::test]
    async fn a_cooler_nobody_engaged_is_left_alone_by_a_readout_mode_change() {
        let (device, mock) = connected_device_with_handle(two_mode_mock()).await;
        mock.init_stops_cooler.store(true, Ordering::SeqCst);
        mock.clear_calls();

        device.set_readout_mode(1).await.unwrap();

        assert!(
            !mock.calls().iter().any(|c| c == "set_parameter(Cooler)"),
            "a cooler no client engaged was switched on"
        );
    }

    /// RM1: the 16-bit transfer is best effort on a mode change as on connect —
    /// not every model has the control.
    #[tokio::test]
    async fn a_transfer_depth_the_model_refuses_does_not_fail_a_readout_mode_change() {
        let (device, mock) = connected_device_with_handle(two_mode_mock()).await;
        mock.fail_transfer_bit.store(true, Ordering::SeqCst);

        device.set_readout_mode(1).await.unwrap();

        assert_eq!(device.readout_mode().await.unwrap(), 1);
        assert_eq!(device.camera_x_size().await.unwrap(), 1016);
    }

    /// Asserts every cache a readout mode decides has been withdrawn (RM3): the
    /// members answer as in a connect's window, and no exposure can be armed.
    async fn assert_mode_withdrawn(device: &QhyCameraDevice, mock: &MockCameraHandle) {
        for (member, code) in [
            ("CameraXSize", device.camera_x_size().await.err()),
            ("PixelSizeX", device.pixel_size_x().await.map(|_| ()).err()),
            ("MaxADU", device.max_adu().await.map(|_| ()).err()),
            ("BinX", device.bin_x().await.map(|_| ()).err()),
            ("NumX", device.num_x().await.map(|_| ()).err()),
            ("Gain", device.gain().await.map(|_| ()).err()),
            ("GainMin", device.gain_min().await.map(|_| ()).err()),
            ("Offset", device.offset().await.map(|_| ()).err()),
            ("OffsetMin", device.offset_min().await.map(|_| ()).err()),
            ("ReadoutMode", device.readout_mode().await.map(|_| ()).err()),
        ]
        .map(|(member, error)| (member, error.map(|e| e.code)))
        {
            assert_eq!(
                code,
                Some(ASCOMErrorCode::VALUE_NOT_SET),
                "{member} answered for a mode the camera may have left"
            );
        }
        // The exposure range answers as it does in a connect's window, where an
        // unread range is `INVALID_VALUE`.
        for (member, code) in [
            ("ExposureMin", device.exposure_min().await.err()),
            ("ExposureMax", device.exposure_max().await.err()),
        ]
        .map(|(member, error)| (member, error.map(|e| e.code)))
        {
            assert_eq!(
                code,
                Some(ASCOMErrorCode::INVALID_VALUE),
                "{member} answered for a mode the camera may have left"
            );
        }
        mock.clear_calls();
        assert_eq!(
            device
                .start_exposure(Duration::from_millis(10), true)
                .await
                .unwrap_err()
                .code,
            ASCOMErrorCode::INVALID_VALUE
        );
        // Nothing at all: an arm sends its bin first, so a region check
        // alone would miss one sent before the geometry was refused.
        assert_eq!(
            mock.calls(),
            Vec::<String>::new(),
            "an exposure was armed from withdrawn geometry"
        );
    }

    /// RM3: once the switch has begun, a failure leaves the camera in a
    /// configuration the caches no longer describe, so they are withdrawn — and
    /// the error names the step. The mode list stays, since no mode changes it.
    #[tokio::test]
    async fn a_readout_mode_change_that_fails_part_way_withdraws_the_geometry() {
        let (device, mock) = connected_device_with_handle(two_mode_mock()).await;
        mock.fail_handshake.store(true, Ordering::SeqCst);

        let err = device.set_readout_mode(1).await.unwrap_err();

        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
        assert!(
            err.message
                .contains("readout mode 1: reading the mode's geometry"),
            "{}",
            err.message
        );
        assert_mode_withdrawn(&device, &mock).await;
        assert_eq!(device.readout_modes().await.unwrap().len(), 2);
    }

    /// RM3: with no mode in force no request is redundant, so selecting a mode
    /// again — the one that failed included — runs the whole switch and
    /// republishes, without a reconnect.
    #[tokio::test]
    async fn a_failed_readout_mode_change_is_recovered_by_selecting_a_mode_again() {
        let (device, mock) = connected_device_with_handle(two_mode_mock()).await;
        mock.fail_handshake.store(true, Ordering::SeqCst);
        device.set_readout_mode(1).await.unwrap_err();
        mock.fail_handshake.store(false, Ordering::SeqCst);

        device.set_readout_mode(1).await.unwrap();

        assert_eq!(mock.init_calls.load(Ordering::SeqCst), 3);
        assert_eq!(device.readout_mode().await.unwrap(), 1);
        assert_eq!(device.camera_x_size().await.unwrap(), 1016);
        assert_eq!(device.bin_x().await.unwrap(), 1);
    }

    /// RM3: the change asks the SDK which mode it recorded rather than assuming
    /// the one it sent, so an SDK that reported success without recording it
    /// fails the change instead of publishing another mode's geometry.
    #[tokio::test]
    async fn an_sdk_that_does_not_record_the_mode_it_was_given_fails_the_change() {
        let (device, mock) = connected_device_with_handle(two_mode_mock()).await;
        mock.ignore_readout_mode_writes
            .store(true, Ordering::SeqCst);

        let err = device.set_readout_mode(1).await.unwrap_err();

        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
        assert!(err.message.contains("reports mode 0"), "{}", err.message);
        assert_mode_withdrawn(&device, &mock).await;
    }

    /// RM3: the mode write itself is part of the switch — a refusal of it is
    /// not proof the camera is where it was.
    #[tokio::test]
    async fn a_mode_write_the_sdk_refuses_withdraws_the_geometry() {
        let (device, mock) = connected_device_with_handle(two_mode_mock()).await;
        mock.fail_set_controls.store(true, Ordering::SeqCst);

        let err = device.set_readout_mode(1).await.unwrap_err();

        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
        assert_mode_withdrawn(&device, &mock).await;
    }

    /// RM3: a mode whose readable area comes back empty — the answer a wedged
    /// camera gives — fails the change like any other step, and its geometry is
    /// withdrawn rather than the previous mode's left standing.
    #[tokio::test]
    async fn a_readout_mode_whose_geometry_cannot_be_read_withdraws_the_geometry() {
        let chip = CCDChipInfo {
            chip_width: 7372.8,
            chip_height: 4915.2,
            image_width: 3072,
            image_height: 2048,
            pixel_width: 2.4,
            pixel_height: 2.4,
            bits_per_pixel: 16,
        };
        let (device, mock) = connected_device_with_handle(
            MockCameraHandle::default().with_readout_mode("Wedged", chip, area(0, 0, 0, 0)),
        )
        .await;

        let err = device.set_readout_mode(1).await.unwrap_err();

        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
        assert_mode_withdrawn(&device, &mock).await;
    }

    /// RM3/GO1: the gain the camera holds is read after the init with the rest
    /// of the mode, but a reading the camera will not give is no failed step:
    /// the change succeeds, and a client's gain the new mode admits is kept —
    /// it never depended on the camera's reading.
    #[tokio::test]
    async fn a_gain_the_camera_will_not_report_after_the_init_does_not_fail_a_readout_mode_change()
    {
        let (device, mock) = connected_device_with_handle(two_mode_mock()).await;
        device.set_gain(42).await.unwrap();
        mock.fail_reads_of(ControlType::Gain);

        device.set_readout_mode(1).await.unwrap();

        assert_eq!(device.readout_mode().await.unwrap(), 1);
        assert_eq!(device.gain().await.unwrap(), 42);
    }

    /// RM3: a failed change withdraws a client's gain and offset with the
    /// bounds they were checked against, as it does the bin and the sub-frame,
    /// and the change that recovers seeds them from the camera's reading after
    /// its own init, as a connect would (GO1).
    #[tokio::test]
    async fn a_failed_readout_mode_change_takes_the_clients_gain_and_offset_with_it() {
        let (device, mock) = connected_device_with_handle(two_mode_mock()).await;
        device.set_gain(42).await.unwrap();
        device.set_offset(17).await.unwrap();
        mock.fail_handshake.store(true, Ordering::SeqCst);
        device.set_readout_mode(1).await.unwrap_err();
        mock.fail_handshake.store(false, Ordering::SeqCst);

        device.set_readout_mode(1).await.unwrap();

        assert_eq!(
            device.gain().await.unwrap(),
            10,
            "a gain withdrawn with its mode came back with the next one"
        );
        assert_eq!(device.offset().await.unwrap(), 10);
    }

    /// C6: a mode change asks for its session before its first write, not only
    /// at its commit. A request made in a session that has since ended must not
    /// re-initialize the camera a reconnect has just published caches for —
    /// refusing the commit afterwards would not put the camera back.
    #[tokio::test]
    async fn a_readout_mode_change_from_an_ended_session_writes_nothing() {
        let (device, mock) = connected_device_with_handle(two_mode_mock()).await;
        let ended = device.state.session();
        device.disconnect().await.unwrap();
        device.connect().await.unwrap();
        mock.clear_calls();

        assert_eq!(
            device.switch_readout_mode(ended, 1).await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
        assert_eq!(
            mock.calls(),
            Vec::<String>::new(),
            "a request from an ended session reached the reconnected camera"
        );
        assert_eq!(mock.applied_mode(), 0);
        assert_eq!(device.readout_mode().await.unwrap(), 0);
    }

    /// C6/RM1: the mode list and the mode in force are a connect's to publish,
    /// so a reconnect still handshaking answers `VALUE_NOT_SET` for both, and
    /// for a mode change — not the previous session's list.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_reconnect_does_not_answer_readout_modes_until_its_handshake_has_read_them() {
        let handle = Arc::new(two_mode_mock());
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None);
        device.connect().await.unwrap();
        device.disconnect().await.unwrap();

        handle.hold_init();
        let reconnecting = {
            let device = device.clone();
            tokio::spawn(async move { device.connect().await })
        };
        await_init(&handle).await;

        assert_eq!(
            device.readout_mode().await.unwrap_err().code,
            ASCOMErrorCode::VALUE_NOT_SET
        );
        assert_eq!(
            device.readout_modes().await.unwrap_err().code,
            ASCOMErrorCode::VALUE_NOT_SET
        );
        assert_eq!(
            device.set_readout_mode(1).await.unwrap_err().code,
            ASCOMErrorCode::VALUE_NOT_SET
        );

        handle.release_init();
        reconnecting.await.unwrap().unwrap();
        assert_eq!(device.readout_mode().await.unwrap(), 0);
        assert_eq!(device.readout_modes().await.unwrap().len(), 2);
    }

    /// RM1/B4: a disconnect issued during a mode change waits for it rather than
    /// closing the handle under an `InitQHYCCD` — and then closes it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_disconnect_waits_for_a_readout_mode_change_to_finish() {
        let handle = Arc::new(two_mode_mock());
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None);
        device.connect().await.unwrap();

        handle.hold_init();
        let switching = {
            let device = device.clone();
            tokio::spawn(async move { device.set_readout_mode(1).await })
        };
        await_init(&handle).await;
        let disconnecting = {
            let device = device.clone();
            tokio::spawn(async move { device.set_connected(false).await })
        };
        for _ in 0..50 {
            assert_eq!(
                handle.close_calls.load(Ordering::SeqCst),
                0,
                "the handle was closed under a mode change's init"
            );
            assert!(!disconnecting.is_finished());
            tokio::time::sleep(Duration::from_millis(2)).await;
        }

        handle.release_init();
        switching.await.unwrap().unwrap();
        disconnecting.await.unwrap().unwrap();
        assert_eq!(handle.close_calls.load(Ordering::SeqCst), 1);
        assert!(!device.connected().await.unwrap());
    }

    /// RM1/C8: a mode change runs `InitQHYCCD`, the call C8 keeps apart from the
    /// filter wheel's handshake on the same `OpenQHYCCD`, so it holds the
    /// physical connection's lifecycle lock: a wheel connect issued during it
    /// waits, and handshakes once the camera is out of its init.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_wheel_connect_waits_for_a_readout_mode_change_on_the_same_handle() {
        let lifecycle = Arc::new(tokio::sync::Mutex::new(()));
        let camera_handle = Arc::new(two_mode_mock().with_lifecycle(Arc::clone(&lifecycle)));
        let wheel_handle = Arc::new(
            MockFilterWheelHandle::new("SIM-QHY178M", 7).with_lifecycle(Arc::clone(&lifecycle)),
        );
        let camera = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&camera_handle), None);
        let wheel = QhyFilterWheelDevice::new(
            Arc::<MockFilterWheelHandle>::clone(&wheel_handle),
            None,
            None,
        );
        camera.set_connected(true).await.unwrap();

        camera_handle.hold_init();
        let switching = {
            let camera = camera.clone();
            tokio::spawn(async move { camera.set_readout_mode(1).await })
        };
        await_init(&camera_handle).await;
        let connecting_wheel = {
            let wheel = wheel.clone();
            tokio::spawn(async move { wheel.set_connected(true).await })
        };
        for _ in 0..50 {
            assert_eq!(
                wheel_handle.handshake_calls.load(Ordering::SeqCst),
                0,
                "the wheel handshook while the camera was inside its init"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }

        camera_handle.release_init();
        switching.await.unwrap().unwrap();
        connecting_wheel.await.unwrap().unwrap();
        assert_eq!(wheel_handle.handshake_calls.load(Ordering::SeqCst), 1);
        assert!(wheel.connected().await.unwrap());
    }

    /// RM4/GO2: a gain set while a mode change is inside its init does not wait
    /// for the change, reaches nothing, and is the one the change carries over
    /// — the change reads the client's gain at its commit, not before the
    /// init, so a set made while the init ran is not lost to a value from
    /// before it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_gain_set_during_a_readout_mode_change_is_not_lost() {
        let handle = Arc::new(two_mode_mock());
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None);
        device.connect().await.unwrap();

        handle.hold_init();
        let switching = {
            let device = device.clone();
            tokio::spawn(async move { device.set_readout_mode(1).await })
        };
        await_init(&handle).await;
        tokio::time::timeout(Duration::from_secs(5), device.set_gain(55))
            .await
            .expect("a gain set waited for the mode change")
            .unwrap();
        for _ in 0..50 {
            assert_eq!(
                handle.param(ControlType::Gain),
                Some(10.0),
                "a gain landed inside the mode change"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }

        handle.release_init();
        switching.await.unwrap().unwrap();
        assert_eq!(device.gain().await.unwrap(), 55);
        take_a_frame(&device).await;
        assert_eq!(handle.param(ControlType::Gain), Some(55.0));
    }

    /// RM4: a `CoolerOn(false)` issued while a mode change is inside its init
    /// waits for the change, so the change's re-assertion of the cooler it
    /// found engaged cannot undo the switch-off and leave the TEC regulating
    /// while `CoolerOn` reads false.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_cooler_switched_off_during_a_readout_mode_change_stays_off() {
        let handle = Arc::new(two_mode_mock());
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None);
        device.connect().await.unwrap();
        device.set_set_ccd_temperature(-10.0).await.unwrap();
        device.set_cooler_on(true).await.unwrap();

        handle.hold_init();
        let switching = {
            let device = device.clone();
            tokio::spawn(async move { device.set_readout_mode(1).await })
        };
        await_init(&handle).await;
        handle.clear_calls();
        let switching_off = {
            let device = device.clone();
            tokio::spawn(async move { device.set_cooler_on(false).await })
        };
        for _ in 0..50 {
            assert!(
                !handle
                    .calls()
                    .iter()
                    .any(|c| c == "set_parameter(ManualPWM)"),
                "the cooler was switched off inside the mode change"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }

        handle.release_init();
        switching.await.unwrap().unwrap();
        switching_off.await.unwrap().unwrap();
        let calls = handle.calls();
        let reasserted = calls
            .iter()
            .position(|c| c == "set_parameter(Cooler)")
            .unwrap();
        let off = calls
            .iter()
            .position(|c| c == "set_parameter(ManualPWM)")
            .unwrap();
        assert!(
            reasserted < off,
            "the switch-off was undone by the mode change: {calls:?}"
        );
        assert!(!device.cooler_on().await.unwrap());
    }

    /// RM4: a `CoolerOn(true)` issued while a mode change is inside its init
    /// waits for the change rather than being sent into it — where an init that
    /// stops the TEC would stop it again with nothing left to put it back.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_cooler_engaged_during_a_readout_mode_change_ends_up_regulating() {
        let handle = Arc::new(two_mode_mock());
        handle.init_stops_cooler.store(true, Ordering::SeqCst);
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None);
        device.connect().await.unwrap();
        device.set_set_ccd_temperature(-10.0).await.unwrap();

        handle.hold_init();
        let switching = {
            let device = device.clone();
            tokio::spawn(async move { device.set_readout_mode(1).await })
        };
        await_init(&handle).await;
        let engaging = {
            let device = device.clone();
            tokio::spawn(async move { device.set_cooler_on(true).await })
        };
        for _ in 0..50 {
            assert!(
                !engaging.is_finished(),
                "the cooler was engaged inside the mode change"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }

        handle.release_init();
        switching.await.unwrap().unwrap();
        engaging.await.unwrap().unwrap();
        assert_eq!(handle.param(ControlType::Cooler), Some(-10.0));
    }

    /// RM4: a `SetCCDTemperature` issued during a mode change is not
    /// overwritten by the change re-asserting the target it replaced.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_setpoint_changed_during_a_readout_mode_change_is_the_one_in_force() {
        let handle = Arc::new(two_mode_mock());
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None);
        device.connect().await.unwrap();
        device.set_set_ccd_temperature(-10.0).await.unwrap();
        device.set_cooler_on(true).await.unwrap();

        handle.hold_init();
        let switching = {
            let device = device.clone();
            tokio::spawn(async move { device.set_readout_mode(1).await })
        };
        await_init(&handle).await;
        let retargeting = {
            let device = device.clone();
            tokio::spawn(async move { device.set_set_ccd_temperature(-20.0).await })
        };
        for _ in 0..50 {
            assert_eq!(
                handle.param(ControlType::Cooler),
                Some(-10.0),
                "the setpoint was written inside the mode change"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }

        handle.release_init();
        switching.await.unwrap().unwrap();
        retargeting.await.unwrap().unwrap();
        assert_eq!(handle.param(ControlType::Cooler), Some(-20.0));
        assert_eq!(device.set_ccd_temperature().await.unwrap(), -20.0);
    }

    /// RM4: the re-assertion is gated on the cooler being *engaged*, not on a
    /// target being cached — a client that set a target, engaged the cooler and
    /// switched it off again has no cooler to put back.
    #[tokio::test]
    async fn a_cooler_switched_off_before_a_readout_mode_change_is_left_off() {
        let (device, mock) = connected_device_with_handle(two_mode_mock()).await;
        device.set_set_ccd_temperature(-10.0).await.unwrap();
        device.set_cooler_on(true).await.unwrap();
        device.set_cooler_on(false).await.unwrap();
        mock.clear_calls();

        device.set_readout_mode(1).await.unwrap();

        assert!(
            !mock.calls().iter().any(|c| c == "set_parameter(Cooler)"),
            "a cooler the client switched off was switched back on"
        );
    }

    /// RM4: a cooler still regulating through a reconnect still reads on (K4),
    /// but a mode change re-asserts only a cooler engaged in its own session —
    /// never one commanded of a session that has ended.
    #[tokio::test]
    async fn a_cooler_engaged_in_an_ended_session_is_not_switched_on_by_a_readout_mode_change() {
        // Regulating, so the reconnect's init leaves it reported on and the
        // session is what this test is about.
        let (device, mock) =
            connected_device_with_handle(two_mode_mock().with_param(ControlType::CurPWM, 50.0))
                .await;
        device.set_set_ccd_temperature(-10.0).await.unwrap();
        device.set_cooler_on(true).await.unwrap();
        device.disconnect().await.unwrap();
        device.connect().await.unwrap();
        assert!(device.cooler_on().await.unwrap());
        mock.clear_calls();

        device.set_readout_mode(1).await.unwrap();

        assert!(
            !mock.calls().iter().any(|c| c == "set_parameter(Cooler)"),
            "a mode change switched on a cooler engaged in an ended session"
        );
    }

    /// RM3/RM4: the cooler is put back straight after the init, so a change
    /// that fails further on does not also leave the sensor warming while
    /// `CoolerOn` reads true.
    #[tokio::test]
    async fn a_readout_mode_change_that_fails_after_its_init_still_puts_the_cooler_back() {
        let (device, mock) = connected_device_with_handle(two_mode_mock()).await;
        mock.init_stops_cooler.store(true, Ordering::SeqCst);
        device.set_set_ccd_temperature(-10.0).await.unwrap();
        device.set_cooler_on(true).await.unwrap();
        mock.fail_handshake.store(true, Ordering::SeqCst);

        device.set_readout_mode(1).await.unwrap_err();

        assert_eq!(
            mock.param(ControlType::Cooler),
            Some(-10.0),
            "a failed mode change left the cooler stopped"
        );
    }

    /// RM3/RM4: the cooler is put back when the switch itself fails too — a
    /// failure before the init leaves the TEC regulating, and sending its target
    /// again changes nothing, so the driver does not branch on which step
    /// failed — and the error names the switch.
    #[tokio::test]
    async fn a_readout_mode_change_whose_switch_fails_still_puts_the_cooler_back() {
        let (device, mock) = connected_device_with_handle(two_mode_mock()).await;
        device.set_set_ccd_temperature(-10.0).await.unwrap();
        device.set_cooler_on(true).await.unwrap();
        mock.fail_set_controls.store(true, Ordering::SeqCst);
        mock.clear_calls();

        let err = device.set_readout_mode(1).await.unwrap_err();

        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
        assert!(
            err.message
                .contains("readout mode 1: switching the camera failed"),
            "{}",
            err.message
        );
        assert!(
            mock.calls().iter().any(|c| c == "set_parameter(Cooler)"),
            "a failed switch did not put the cooler back: {:?}",
            mock.calls()
        );
        assert_mode_withdrawn(&device, &mock).await;
    }

    /// RM3/RM4: when the switch failed and the cooler cannot be put back either,
    /// the client is told about the switch — the step that failed first, and
    /// the one a retry has to get past — and the cooler is only logged.
    #[tokio::test]
    async fn a_cooler_that_cannot_be_put_back_after_a_failed_switch_does_not_hide_the_switch_failure(
    ) {
        let (device, mock) = connected_device_with_handle(two_mode_mock()).await;
        device.set_set_ccd_temperature(-10.0).await.unwrap();
        device.set_cooler_on(true).await.unwrap();
        mock.fail_set_controls.store(true, Ordering::SeqCst);
        mock.fail_writes_of(ControlType::Cooler);

        let err = device.set_readout_mode(1).await.unwrap_err();

        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
        assert!(
            err.message
                .contains("readout mode 1: switching the camera failed"),
            "{}",
            err.message
        );
        assert_mode_withdrawn(&device, &mock).await;
    }

    /// RM3/RM4: after an init that succeeded, a cooler target the SDK refuses
    /// fails the change — reporting success would leave `CoolerOn` true of a
    /// TEC the init may have stopped — and, the switch having begun, the mode's
    /// caches are withdrawn.
    #[tokio::test]
    async fn a_cooler_target_the_sdk_refuses_after_the_init_fails_the_change() {
        let (device, mock) = connected_device_with_handle(two_mode_mock()).await;
        device.set_set_ccd_temperature(-10.0).await.unwrap();
        device.set_cooler_on(true).await.unwrap();
        mock.fail_writes_of(ControlType::Cooler);

        let err = device.set_readout_mode(1).await.unwrap_err();

        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
        assert!(
            err.message
                .contains("readout mode 1: re-asserting the cooler target failed"),
            "{}",
            err.message
        );
        assert_eq!(mock.applied_mode(), 1);
        assert_mode_withdrawn(&device, &mock).await;
    }

    /// RM4/GO2: a gain set while a mode change is inside its init lands before
    /// the change's publish, as a bin set does, so it is checked against the
    /// range of the mode the camera is leaving. One the new mode does not
    /// admit is then replaced at the commit by the camera's reading — the
    /// same outcome as a set made just before the change — and never reaches
    /// the camera.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_gain_set_during_a_readout_mode_change_that_the_new_mode_does_not_admit_is_replaced()
    {
        let handle = Arc::new(two_mode_mock());
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None);
        device.connect().await.unwrap();

        handle.hold_init();
        let switching = {
            let device = device.clone();
            tokio::spawn(async move { device.set_readout_mode(1).await })
        };
        await_init(&handle).await;
        // Still inside the change, the old range admits 80.
        tokio::time::timeout(Duration::from_secs(5), device.set_gain(80))
            .await
            .expect("a gain set waited for the mode change")
            .unwrap();
        // The mode the camera is being switched into offers less gain.
        handle.set_range(ControlType::Gain, (0.0, 50.0, 1.0));

        handle.release_init();
        switching.await.unwrap().unwrap();
        assert_eq!(device.gain_max().await.unwrap(), 50);
        assert_eq!(
            device.gain().await.unwrap(),
            10,
            "a gain outside the new mode's range outlived the change"
        );
        assert_eq!(
            handle.param(ControlType::Gain),
            Some(10.0),
            "a gain outside the new mode's range reached the camera"
        );
    }

    /// Make `request` in one session and let its locked section run in the
    /// next, on a camera the reconnect has opened again (C6, RM4).
    ///
    /// The request is polled once on a runtime of its own: far enough to read
    /// its session, pass the connected check and spawn its locked section,
    /// which that runtime then does not run. A disconnect and a reconnect
    /// complete on the main runtime meanwhile — nothing holds the cooler lock,
    /// so the reconnect takes it and gives it back. When the section finally
    /// runs, the handle is open and connected, so only the session check can
    /// refuse it: it must answer `NOT_CONNECTED` and send the camera no cooler
    /// command. That is the order a stale request takes when its section is
    /// scheduled late, and the one place the session check is the only guard.
    fn assert_refused_across_a_reconnect<F, Fut>(request: F)
    where
        F: FnOnce(QhyCameraDevice) -> Fut,
        Fut: std::future::Future<Output = ASCOMResult<()>> + Send + 'static,
    {
        let main = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let held_back = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (device, mock) =
            main.block_on(connected_device_with_handle(MockCameraHandle::default()));

        // One poll, on a runtime whose tasks run only when it is next driven:
        // `block_on` returns as soon as this future is ready, before running
        // the section the request has just spawned onto it.
        let mut queued = Box::pin(request(device.clone()));
        held_back.block_on(std::future::poll_fn(|cx| {
            assert!(
                queued.as_mut().poll(cx).is_pending(),
                "the request finished before its locked section ran"
            );
            std::task::Poll::Ready(())
        }));

        main.block_on(async {
            device.disconnect().await.unwrap();
            device.connect().await.unwrap();
        });
        assert!(main.block_on(device.connected()).unwrap());
        mock.clear_calls();

        assert_eq!(
            held_back.block_on(queued).unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
        let cooler_commands = mock
            .calls()
            .into_iter()
            .filter(|call| call == "set_parameter(Cooler)" || call == "set_parameter(ManualPWM)")
            .collect::<Vec<_>>();
        assert_eq!(
            cooler_commands,
            Vec::<String>::new(),
            "a request from an ended session reached the reconnected camera"
        );
    }

    #[test]
    fn a_setpoint_queued_across_a_reconnect_is_refused() {
        assert_refused_across_a_reconnect(|device| async move {
            device.set_set_ccd_temperature(-10.0).await
        });
    }

    #[test]
    fn a_cooler_command_queued_across_a_reconnect_is_refused() {
        assert_refused_across_a_reconnect(|device| async move { device.set_cooler_on(true).await });
    }

    /// RM4/GO2: the offset is held to the gain's rule — set while a mode change
    /// is inside its init, it does not wait, reaches nothing, and is the one
    /// the change carries over.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_offset_set_during_a_readout_mode_change_is_not_lost() {
        let handle = Arc::new(two_mode_mock());
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None);
        device.connect().await.unwrap();

        handle.hold_init();
        let switching = {
            let device = device.clone();
            tokio::spawn(async move { device.set_readout_mode(1).await })
        };
        await_init(&handle).await;
        tokio::time::timeout(Duration::from_secs(5), device.set_offset(40))
            .await
            .expect("an offset set waited for the mode change")
            .unwrap();
        for _ in 0..50 {
            assert_eq!(
                handle.param(ControlType::Offset),
                Some(10.0),
                "an offset landed inside the mode change"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }

        handle.release_init();
        switching.await.unwrap().unwrap();
        assert_eq!(device.offset().await.unwrap(), 40);
        take_a_frame(&device).await;
        assert_eq!(handle.param(ControlType::Offset), Some(40.0));
    }

    /// B4: a mode change owns the device for its whole SDK sequence. While it is
    /// inside its init, a `StartExposure` is refused as busy, a bin, a gain and
    /// an offset set are taken for a later exposure (B1, GO2), and an abort
    /// finds no exposure to abort — and none of them sends the camera anything.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_readout_mode_change_holds_the_device_while_it_is_inside_the_sdk() {
        let handle = Arc::new(two_mode_mock());
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None);
        device.connect().await.unwrap();

        handle.hold_init();
        let switching = {
            let device = device.clone();
            tokio::spawn(async move { device.set_readout_mode(1).await })
        };
        await_init(&handle).await;
        handle.clear_calls();

        assert_eq!(
            device
                .start_exposure(Duration::from_millis(10), true)
                .await
                .unwrap_err()
                .code,
            ASCOMErrorCode::INVALID_OPERATION
        );
        device.set_bin_x(2).await.unwrap();
        device.set_gain(20).await.unwrap();
        device.set_offset(20).await.unwrap();
        device.abort_exposure().await.unwrap();
        assert!(
            !handle.aborted.load(Ordering::SeqCst),
            "an abort sent the SDK cancel into a mode change"
        );
        assert_eq!(
            handle.calls(),
            Vec::<String>::new(),
            "a request reached the camera beside a mode change"
        );

        handle.release_init();
        switching.await.unwrap().unwrap();
        assert_eq!(device.readout_mode().await.unwrap(), 1);
    }

    /// RM1: a mode change runs where dropping the request cannot cut it short.
    /// A client that gives up while the init is running leaves the change to
    /// finish, still holding the connection, so a disconnect after it waits
    /// rather than closing the handle under the init.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_dropped_readout_mode_change_finishes_before_the_connection_moves_on() {
        let handle = Arc::new(two_mode_mock());
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None);
        device.connect().await.unwrap();

        handle.hold_init();
        let switching = {
            let device = device.clone();
            tokio::spawn(async move { device.set_readout_mode(1).await })
        };
        await_init(&handle).await;
        switching.abort();
        let disconnecting = {
            let device = device.clone();
            tokio::spawn(async move { device.set_connected(false).await })
        };
        for _ in 0..50 {
            assert_eq!(
                handle.close_calls.load(Ordering::SeqCst),
                0,
                "the handle was closed under a dropped mode change's init"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }

        handle.release_init();
        disconnecting.await.unwrap().unwrap();
        assert_eq!(
            handle.applied_mode(),
            1,
            "the dropped change did not finish"
        );
        assert_eq!(handle.close_calls.load(Ordering::SeqCst), 1);
    }

    /// RM3: recovering from a failed change by going back to the mode that
    /// worked runs the whole switch too — with no mode in force, mode 0 is not
    /// redundant.
    #[tokio::test]
    async fn a_failed_readout_mode_change_is_recovered_by_returning_to_mode_0() {
        let (device, mock) = connected_device_with_handle(two_mode_mock()).await;
        mock.fail_handshake.store(true, Ordering::SeqCst);
        device.set_readout_mode(1).await.unwrap_err();
        mock.fail_handshake.store(false, Ordering::SeqCst);

        device.set_readout_mode(0).await.unwrap();

        assert_eq!(mock.init_calls.load(Ordering::SeqCst), 3);
        assert_eq!(device.readout_mode().await.unwrap(), 0);
        assert_eq!(device.camera_x_size().await.unwrap(), 3072);
    }

    /// C1: every connect leaves the camera in mode 0 — a mode a client chose is
    /// not carried across a reconnect, and the caches the reconnect publishes
    /// describe mode 0 because the camera is in mode 0.
    #[tokio::test]
    async fn a_reconnect_returns_the_camera_to_readout_mode_0() {
        let (device, mock) = connected_device_with_handle(two_mode_mock()).await;
        device.set_readout_mode(1).await.unwrap();
        device.disconnect().await.unwrap();

        device.connect().await.unwrap();

        assert_eq!(mock.applied_mode(), 0);
        assert_eq!(device.readout_mode().await.unwrap(), 0);
        assert_eq!(device.camera_x_size().await.unwrap(), 3072);
        assert_eq!(device.pixel_size_x().await.unwrap(), 2.4);
    }

    /// C6: a bin set in one session is not stored into the next, where it
    /// would arm the new session's frames at a bin nobody set in it.
    #[tokio::test]
    async fn a_bin_set_from_an_ended_session_is_refused() {
        let (device, _mock) = connected_device_with_handle(MockCameraHandle::default()).await;
        let ended = device.state.session();
        device.disconnect().await.unwrap();
        device.connect().await.unwrap();

        assert_eq!(
            device.store_bin(ended, 2).unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
        assert_eq!(
            device.bin_x().await.unwrap(),
            1,
            "the ended session's bin reached the new session"
        );

        // The same set, made in the session that is running, lands.
        device.set_bin_x(2).await.unwrap();
        assert_eq!(device.bin_x().await.unwrap(), 2);
    }

    /// C6: a gain set in one session is not stored into the next, where it
    /// would arm the new session's frames at a gain nobody set in it.
    #[tokio::test]
    async fn a_gain_set_from_an_ended_session_is_refused() {
        let (device, _mock) = connected_device_with_handle(MockCameraHandle::default()).await;
        let ended = device.state.session();
        device.disconnect().await.unwrap();
        device.connect().await.unwrap();

        assert_eq!(
            device.store_gain(ended, 55).unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
        assert_eq!(
            device.gain().await.unwrap(),
            10,
            "the ended session's gain reached the new session"
        );

        // The same set, made in the session that is running, lands.
        device.set_gain(55).await.unwrap();
        assert_eq!(device.gain().await.unwrap(), 55);
    }

    /// C6: the offset is held to the gain's rule.
    #[tokio::test]
    async fn an_offset_set_from_an_ended_session_is_refused() {
        let (device, _mock) = connected_device_with_handle(MockCameraHandle::default()).await;
        let ended = device.state.session();
        device.disconnect().await.unwrap();
        device.connect().await.unwrap();

        assert_eq!(
            device.store_offset(ended, 40).unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
        assert_eq!(
            device.offset().await.unwrap(),
            10,
            "the ended session's offset reached the new session"
        );

        // The same set, made in the session that is running, lands.
        device.set_offset(40).await.unwrap();
        assert_eq!(device.offset().await.unwrap(), 40);
    }

    #[tokio::test]
    async fn disconnected_start_exposure_is_not_connected() {
        let device = QhyCameraDevice::new(Arc::new(MockCameraHandle::default()), None);
        let err = device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::NOT_CONNECTED);
    }

    /// A mock camera with a mechanical shutter (E4).
    fn shuttered_mock() -> MockCameraHandle {
        MockCameraHandle::default().with_control(ControlType::CamMechanicalShutter, 0)
    }

    async fn take_a_dark(device: &QhyCameraDevice) {
        device
            .start_exposure(Duration::from_millis(10), false)
            .await
            .unwrap();
        assert!(
            device.wait_until_drained(Duration::from_secs(30)).await,
            "capture task did not drain in time"
        );
    }

    /// E4: with no shutter, `Light` is ignored — the dark is taken as a light
    /// frame, and nothing is sent to a shutter.
    #[tokio::test]
    async fn a_dark_on_a_shutterless_camera_is_taken_as_a_light_frame() {
        let (device, mock) = connected_with_small_frame(MockCameraHandle::default()).await;
        assert!(!device.has_shutter().await.unwrap());
        mock.clear_calls();

        take_a_dark(&device).await;

        assert!(device.image_ready().await.unwrap());
        let image = device.image_array().await.unwrap();
        assert_eq!((image.dim().0, image.dim().1), (64, 64));
        let calls = mock.calls();
        assert!(
            !calls.iter().any(|c| c.starts_with("set_shutter")),
            "a shutterless camera was sent a shutter command: {calls:?}"
        );
    }

    /// E4/R2: a dark closes the shutter after the offset and before the
    /// exposure time.
    #[tokio::test]
    async fn a_dark_closes_the_shutter_after_the_offset_and_before_the_exposure_time() {
        let (device, mock) = connected_with_small_frame(shuttered_mock()).await;
        mock.clear_calls();

        take_a_dark(&device).await;

        assert!(device.image_ready().await.unwrap());
        let calls = mock.calls();
        let at = |call: &str| {
            calls
                .iter()
                .position(|c| c == call)
                .unwrap_or_else(|| panic!("the exposure did not send {call}: {calls:?}"))
        };
        let (offset, shutter, exposure) = (
            at("set_parameter(Offset)"),
            at("set_shutter(Close)"),
            at("set_parameter(Exposure)"),
        );
        assert!(
            offset < shutter && shutter < exposure,
            "the shutter was commanded out of order: {calls:?}"
        );
        assert_eq!(mock.shutter(), Some(MechanicalShutter::Close));
    }

    /// E4: a light frame leaves the shutter to the camera, on every exposure,
    /// so the one after a dark is not taken behind the shutter the dark closed.
    #[tokio::test]
    async fn a_light_frame_after_a_dark_frees_the_shutter() {
        let (device, mock) = connected_with_small_frame(shuttered_mock()).await;
        take_a_dark(&device).await;
        mock.clear_calls();

        take_a_frame(&device).await;

        let calls = mock.calls();
        assert_eq!(
            calls
                .iter()
                .filter(|c| c.starts_with("set_shutter"))
                .count(),
            1,
            "one shutter command per exposure: {calls:?}"
        );
        assert!(calls.iter().any(|c| c == "set_shutter(Free)"), "{calls:?}");
        assert_eq!(mock.shutter(), Some(MechanicalShutter::Free));
    }

    /// E4: a shutter command the SDK refuses fails the dark as
    /// `INVALID_OPERATION` with the SDK's own words, before any exposure time
    /// is armed, and the device is handed back.
    #[tokio::test]
    async fn a_refused_close_fails_the_dark_and_hands_the_device_back() {
        let (device, mock) = connected_with_small_frame(shuttered_mock()).await;
        mock.fail_shutter.store(true, Ordering::SeqCst);
        mock.clear_calls();

        let err = device
            .start_exposure(Duration::from_millis(10), false)
            .await
            .unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
        assert_eq!(
            err.message,
            "failed to close the shutter: simulated shutter refusal"
        );
        assert!(
            !mock.calls().iter().any(|c| c == "set_parameter(Exposure)"),
            "an exposure time was armed beside a shutter the camera refused"
        );
        assert_eq!(device.camera_state().await.unwrap(), CameraState::Idle);

        mock.fail_shutter.store(false, Ordering::SeqCst);
        take_a_dark(&device).await;
        assert_eq!(mock.shutter(), Some(MechanicalShutter::Close));
    }

    /// E4: a light frame is held to the same rule — a refused free fails it,
    /// rather than taking it behind a shutter in an unknown state.
    #[tokio::test]
    async fn a_refused_free_fails_the_light_frame() {
        let (device, mock) = connected_with_small_frame(shuttered_mock()).await;
        mock.fail_shutter.store(true, Ordering::SeqCst);

        let err = device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
        assert_eq!(
            err.message,
            "failed to free the shutter: simulated shutter refusal"
        );
        assert_eq!(device.camera_state().await.unwrap(), CameraState::Idle);
    }

    #[tokio::test]
    async fn successful_exposure_produces_image() {
        let device = connected_device(MockCameraHandle::default()).await;
        device.set_num_x(64).await.unwrap();
        device.set_num_y(48).await.unwrap();
        device.set_start_x(0).await.unwrap();
        device.set_start_y(0).await.unwrap();
        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        // Wait (on a deadline, not a polling sleep) for the detached capture
        // task. The 30 s cap is sized for contended CI runners; the wait
        // returns the moment the task drains, so healthy runs never feel it.
        assert!(
            device.wait_until_drained(Duration::from_secs(30)).await,
            "capture task did not drain in time"
        );
        assert!(device.image_ready().await.unwrap());
        assert_eq!(device.camera_state().await.unwrap(), CameraState::Idle);
        assert_eq!(device.percent_completed().await.unwrap(), 100);
        let image = device.image_array().await.unwrap();
        assert_eq!(image.dim().0, 64);
        assert_eq!(image.dim().1, 48);
    }

    /// While a capture is in flight, progress comes from the camera's own
    /// remaining-time reading rather than from host-side clock arithmetic, and
    /// it is capped below 100 — that answer is reserved for the idle/ready
    /// state, so a client polling it never sees "done" before a frame exists.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_in_flight_exposure_reports_progress_from_the_camera() {
        let handle = MockCameraHandle::default();
        // Half of a 1 s exposure still to run, and the capture stays in its
        // cancellable wait so the read below lands mid-exposure rather than
        // racing the readout.
        handle.set_remaining_exposure_us(500_000);
        let (device, handle) = connected_device_with_handle(handle).await;
        device
            .start_exposure(Duration::from_secs(1), true)
            .await
            .unwrap();
        await_remaining_poll(&handle).await;

        let percent = device.percent_completed().await.unwrap();
        assert!(
            (1..=99).contains(&percent),
            "progress mid-exposure was {percent}: 0 means the camera's reading \
             was ignored, 100 is reserved for a frame that is actually ready"
        );

        device.abort_exposure().await.unwrap();
    }

    #[tokio::test]
    async fn mid_exposure_error_transitions_to_error_state() {
        let handle = MockCameraHandle::default();
        handle.fail_single_frame.store(true, Ordering::SeqCst);
        let device = connected_device(handle).await;
        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        assert!(
            device.wait_until_drained(Duration::from_secs(30)).await,
            "capture task did not drain in time"
        );
        assert_eq!(device.camera_state().await.unwrap(), CameraState::Error);
        assert!(!device.image_ready().await.unwrap());
        assert_eq!(
            device.image_array().await.unwrap_err().code,
            UNSPECIFIED_ERROR
        );
    }

    /// E10: the `Error` an E9 left behind belongs to the session that hit it.
    /// Reported across the disconnect it would tell a supervisor polling
    /// `CameraState` that a camera it cannot reach is faulted, and go on saying
    /// so until somebody reconnects the device — the state is cleared at the
    /// start of a connect (C6) and nowhere else.
    #[tokio::test]
    async fn an_errored_camera_answers_not_connected_once_disconnected() {
        let handle = MockCameraHandle::default();
        handle.fail_single_frame.store(true, Ordering::SeqCst);
        let device = connected_device(handle).await;
        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        assert!(
            device.wait_until_drained(Duration::from_secs(30)).await,
            "capture task did not drain in time"
        );
        assert_eq!(device.camera_state().await.unwrap(), CameraState::Error);

        device.set_connected(false).await.unwrap();
        assert_eq!(
            device.camera_state().await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
        // The Error state's own PercentCompleted answer (0) is just as much the
        // ended session's.
        assert_eq!(
            device.percent_completed().await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
    }

    /// E10 before there is any session at all: a device nobody has connected has
    /// no exposure state to report, and `VALUE_NOT_SET` (which says *this
    /// session has not exposed yet*) would be the wrong half of the answer.
    #[tokio::test]
    async fn the_exposure_state_surface_refuses_before_a_first_connect() {
        let device = QhyCameraDevice::new(Arc::new(MockCameraHandle::default()), None);
        assert_eq!(
            device.camera_state().await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
        assert_eq!(
            device.image_ready().await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
        assert_eq!(
            device.percent_completed().await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
        assert_eq!(
            device.last_exposure_start_time().await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
        assert_eq!(
            device.last_exposure_duration().await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
    }

    /// E11. The probes answer `Ok(false)` off a closed handle — `on_handle`
    /// rewrites only SDK *errors*, and `is_control_available` reports absence
    /// as a `None` — so without the check this is a fabricated "no cooler,
    /// no shutter" about a camera nobody is talking to.
    #[tokio::test]
    async fn the_capability_surface_refuses_for_a_device_the_driver_does_not_hold() {
        let device = QhyCameraDevice::new(Arc::new(MockCameraHandle::default()), None);
        assert_eq!(
            device.can_set_ccd_temperature().await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
        assert_eq!(
            device.can_get_cooler_power().await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
        assert_eq!(
            device.has_shutter().await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
        assert_eq!(
            device.can_abort_exposure().await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
        // `SensorType` is the third member built on the same `Option`-shaped
        // probe: its "no colour control" branch would answer `Monochrome` off
        // a closed handle.
        assert_eq!(
            device.sensor_type().await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
    }

    /// The half of E11 a closed-handle test cannot reach: the disconnect lands
    /// *while the probe is in the SDK*. The probe still answers — a missing
    /// control and a dead handle are both `None` — so only `probe_handle`'s
    /// check on the way back turns that into the disconnect it is. Delete that
    /// second check and this test fails; delete it and the closed-handle test
    /// above still passes, which is why this one exists.
    #[tokio::test]
    async fn a_probe_that_lost_its_device_mid_call_reports_the_disconnect() {
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default()).await;
        assert!(device.has_shutter().await.is_ok());
        handle.close_during_next_probe();
        assert_eq!(
            device.has_shutter().await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
    }

    /// The other half of E11: what this driver never implements is its own
    /// knowledge, so it answers with no device at all. Without this the
    /// contract would be satisfied by a driver that refused everything.
    #[tokio::test]
    async fn what_the_driver_never_implements_answers_while_disconnected() {
        let device = QhyCameraDevice::new(Arc::new(MockCameraHandle::default()), None);
        assert!(!device.can_stop_exposure().await.unwrap());
        assert!(!device.can_pulse_guide().await.unwrap());
        assert!(!device.can_asymmetric_bin().await.unwrap());
        assert_eq!(
            device.stop_exposure().await.unwrap_err().code,
            ASCOMErrorCode::NOT_IMPLEMENTED
        );
    }

    #[tokio::test]
    async fn second_exposure_while_in_flight_is_rejected() {
        let device = connected_device(MockCameraHandle::default()).await;
        device
            .start_exposure(Duration::from_secs(5), true)
            .await
            .unwrap();
        // Give the background task a moment to enter its exposure wait.
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(device.camera_state().await.unwrap(), CameraState::Exposing);
        let err = device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
        assert!(
            err.message
                .starts_with("the device is busy: an exposure of 5.0 s has held it for "),
            "the refusal names the exposure that holds the device: {}",
            err.message
        );
        device.abort_exposure().await.unwrap();
    }

    /// E2: a refusal says how long the owner has held the device, from the
    /// moment its claim was installed.
    #[tokio::test(start_paused = true)]
    async fn a_claim_reports_its_owner_and_how_long_it_has_held_the_device() {
        let owners = [
            (
                Owner::Exposure {
                    length: Duration::from_secs(30),
                },
                "an exposure of 30.0 s has held it for 1.9 s",
            ),
            (Owner::Abort, "an abort has held it for 1.9 s"),
            (Owner::Disconnect, "a disconnect has held it for 1.9 s"),
            (Owner::Connect, "a connect has held it for 1.9 s"),
            (
                Owner::ReadoutModeChange,
                "a readout-mode change has held it for 1.9 s",
            ),
        ];
        for (owner, expected) in owners {
            let claim = CaptureCancel::new(owner);
            tokio::time::advance(Duration::from_millis(1900)).await;
            assert_eq!(claim.holding(), expected);
        }
    }

    #[tokio::test]
    async fn stop_exposure_is_not_implemented() {
        let device = connected_device(MockCameraHandle::default()).await;
        assert!(!device.can_stop_exposure().await.unwrap());
        assert_eq!(
            device.stop_exposure().await.unwrap_err().code,
            ASCOMErrorCode::NOT_IMPLEMENTED
        );
    }

    #[tokio::test]
    async fn image_array_errors_after_abort_instead_of_returning_stale_frame() {
        let device = connected_device(MockCameraHandle::default()).await;
        // Long enough that the abort lands during the cancellable wait.
        device
            .start_exposure(Duration::from_secs(5), true)
            .await
            .unwrap();
        device.abort_exposure().await.unwrap();
        // No fresh frame is ready after an abort, so ImageArray must error
        // rather than hand back a stale image from a previous exposure.
        assert!(!device.image_ready().await.unwrap());
        assert_eq!(
            device.image_array().await.unwrap_err().code,
            ASCOMErrorCode::INVALID_OPERATION
        );
    }

    /// `qhyccd.h`: `CancelQHYCCDExposingAndReadout` means "the camera does not
    /// send back the image data. Host software must not readout the data." An
    /// abort taken while the camera is still integrating must therefore skip the
    /// readout entirely.
    #[tokio::test]
    async fn abort_during_the_exposure_skips_the_readout() {
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default()).await;
        device
            .start_exposure(Duration::from_secs(5), true)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        device.abort_exposure().await.unwrap();

        assert_eq!(
            handle.single_frame_calls.load(Ordering::SeqCst),
            0,
            "the readout must not run for an exposure aborted mid-integration"
        );
        assert!(
            handle.aborted.load(Ordering::SeqCst),
            "the SDK cancel must still reach the camera"
        );
        assert!(!device.image_ready().await.unwrap());
    }

    /// The mirror case: an abort arriving *during* the readout must wait for that
    /// readout to finish before the SDK cancel is issued, never land on top of it.
    /// This is the discipline indi-qhy keeps by blocking until its imaging thread
    /// leaves `StateExposure`.
    #[tokio::test]
    async fn abort_during_the_readout_waits_for_it_to_finish() {
        let handle = MockCameraHandle::default();
        handle.hold_readout();
        let (device, handle) = connected_device_with_handle(handle).await;
        let device = Arc::new(device);
        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        await_readout(&handle).await;

        // The readout is held open, so the abort cannot complete until it is
        // released — no clock is involved in establishing that.
        let abort = {
            let device = Arc::clone(&device);
            tokio::spawn(async move { device.abort_exposure().await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            !handle.aborted.load(Ordering::SeqCst),
            "the SDK cancel must not be issued while the readout is still running"
        );
        assert!(!abort.is_finished(), "abort returned without waiting");

        handle.release_readout();
        abort.await.unwrap().unwrap();

        assert!(
            !handle.aborted_during_readout.load(Ordering::SeqCst),
            "the SDK cancel was issued while a readout was in flight"
        );
        assert!(handle.aborted.load(Ordering::SeqCst));
    }

    /// Dropping a request must neither strand the device nor hand it back early.
    /// Nothing exotic is needed to drop one: an Alpaca client disconnecting
    /// mid-request is enough, and no code of ours runs afterwards.
    ///
    /// Both failure modes are real and they pull in opposite directions. Never
    /// releasing wedges the camera for the life of the process — nobody is left
    /// to release the claim, so every later exposure is refused as
    /// already-exposing. Releasing *immediately* is worse than it looks: the
    /// SDK call the dropped future was awaiting is not cancelled with it, and
    /// nothing below serializes a successor against it — `qhyccd-rs` guards the
    /// handle with a read lock that admits concurrent non-close calls on
    /// purpose. So the device must stay claimed until the orphaned call
    /// actually returns, which is what this asserts either side of the release.
    #[tokio::test]
    async fn a_dropped_start_exposure_keeps_the_device_until_its_sdk_call_returns() {
        let (device, handle) = connected_with_small_frame(MockCameraHandle::default()).await;
        // Hold the arming call open so the request is demonstrably inside the
        // SDK when it is dropped, rather than racing that window.
        handle.hold_set_roi();
        let arming = tokio::spawn({
            let device = device.clone();
            async move { device.start_exposure(Duration::from_millis(10), true).await }
        });
        await_set_roi(&handle).await;

        arming.abort();
        assert!(arming.await.unwrap_err().is_cancelled());

        assert!(
            device.state.exposure_in_flight(),
            "the device was handed back while the dropped request's `set_roi` \
             was still inside the SDK: a successor could claim it and issue \
             calls that overlap the orphaned one"
        );

        handle.release_set_roi();
        assert!(
            device.wait_until_drained(Duration::from_secs(30)).await,
            "the claim outlived the request that installed it: nothing is left \
             to release it, so every later exposure is refused as \
             already-exposing"
        );
        // The device really is usable again, not merely reported free.
        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
    }

    /// The same rule on the disconnect path, where the claim is held across the
    /// close rather than the arming call.
    #[tokio::test]
    async fn a_dropped_disconnect_keeps_the_device_until_the_close_returns() {
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default()).await;
        handle.hold_close();
        let closing = tokio::spawn({
            let device = device.clone();
            async move { device.disconnect().await }
        });
        await_close(&handle).await;

        closing.abort();
        assert!(closing.await.unwrap_err().is_cancelled());

        assert!(
            device.state.exposure_in_flight(),
            "the device was handed back while `CloseQHYCCD` was still running: \
             a successor could start an exposure on a handle being closed"
        );

        handle.release_close();
        assert!(
            device.wait_until_drained(Duration::from_secs(30)).await,
            "the disconnect's claim outlived the request that installed it: the \
             device would refuse every later exposure, and every later \
             disconnect would drain a claim nobody can release"
        );
    }

    /// If the capture task cannot be got out of the SDK, closing the handle would
    /// free it under a live USB transfer. Refusing to close is the safe outcome:
    /// no SDK cancel, no close, and an honest error to the client.
    #[tokio::test]
    async fn disconnect_refuses_to_close_while_a_readout_is_stuck() {
        let handle = MockCameraHandle::default();
        handle.hold_readout();
        let handle = Arc::new(handle);
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None)
            .with_drain_timeout(Duration::from_millis(50));
        device.connect().await.unwrap();
        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        await_readout(&handle).await;

        let err = device.disconnect().await.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
        assert!(
            err.message.contains("inside the SDK"),
            "a wedged SDK and a lost race need different answers from an operator: {}",
            err.message
        );
        assert!(
            !handle.aborted.load(Ordering::SeqCst),
            "no SDK cancel may be issued while the readout is still running"
        );
        assert!(
            handle.is_open().unwrap(),
            "the handle must stay open rather than close under a live transfer"
        );

        // Let the readout finish so the task does not outlive the test.
        handle.release_readout();
        assert!(device.wait_until_drained(Duration::from_secs(30)).await);
    }

    /// Draining alone leaves the device unclaimed, which is exactly the state a
    /// `StartExposure` is waiting for. A disconnect therefore keeps the device
    /// across the close, so an exposure arriving mid-close is refused instead of
    /// racing a handle being freed underneath it.
    ///
    /// What turns that exposure away is the connected check rather than the
    /// claim: `SharedCameraConnection` clears the handle's flag before
    /// `CloseQHYCCD`, so it reads false for the whole length of the close. The
    /// claim is the backstop behind it, and its own refusal is
    /// `second_exposure_while_in_flight_is_rejected`, which reaches it on an
    /// open handle rather than a closing one. Either way the SDK sees nothing,
    /// which is the part that matters here.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_disconnect_holds_the_device_across_the_close() {
        let handle = Arc::new(MockCameraHandle::default());
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None);
        device.connect().await.unwrap();
        device.set_num_x(64).await.unwrap();
        device.set_num_y(48).await.unwrap();

        handle.hold_close();
        let closing = {
            let device = device.clone();
            tokio::spawn(async move { device.disconnect().await })
        };
        await_close(&handle).await;

        // The handle already reports closed, so this never gets as far as the
        // claim: the connected check turns it away first, which is the answer a
        // client racing a real disconnect gets.
        let err = device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::NOT_CONNECTED);

        handle.release_close();
        closing.await.unwrap().unwrap();
        assert!(!handle.is_open().unwrap());
        assert_eq!(
            handle.single_frame_calls.load(Ordering::SeqCst),
            0,
            "no capture may reach the SDK while the handle is being closed"
        );
        assert!(
            !handle.aborted.load(Ordering::SeqCst),
            "closing an idle camera issues no SDK cancel"
        );
    }

    /// The claim a disconnect holds says "this device is owned", not "a capture
    /// is running". A client polling `PercentCompleted` across the close must
    /// therefore not read the SDK: `GetQHYCCDExposureRemaining` racing
    /// `CloseQHYCCD` is a free-under-a-live-call reached by a reader instead of
    /// a capture.
    ///
    /// The refusal comes from the connected check — the handle's flag is clear
    /// for the length of the close — so the poll is turned away before it can
    /// reach the claim, let alone the SDK.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_progress_poll_across_the_close_does_not_reach_the_sdk() {
        let handle = Arc::new(MockCameraHandle::default());
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None);
        device.connect().await.unwrap();
        device.set_num_x(64).await.unwrap();
        device.set_num_y(48).await.unwrap();
        // A completed exposure leaves an expected duration behind — the stale
        // value a progress poll would otherwise report against.
        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        assert!(device.wait_until_drained(Duration::from_secs(30)).await);

        handle.hold_close();
        let closing = {
            let device = device.clone();
            tokio::spawn(async move { device.disconnect().await })
        };
        await_close(&handle).await;

        let polls_before = handle.remaining_calls.load(Ordering::SeqCst);
        assert_eq!(
            device.percent_completed().await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
        assert_eq!(
            handle.remaining_calls.load(Ordering::SeqCst),
            polls_before,
            "a progress poll must not call the SDK while the handle is closing"
        );

        handle.release_close();
        closing.await.unwrap().unwrap();
    }

    /// A disconnect outranks an exposure that claims the device during the
    /// drain: it takes the device off that one too rather than closing on top of
    /// it. The successor is installed directly so the interleaving is exact
    /// rather than raced — a real `StartExposure` lands in the same window.
    #[tokio::test]
    async fn a_disconnect_takes_the_device_off_a_capture_that_claims_it_mid_drain() {
        let handle = Arc::new(MockCameraHandle::default());
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None);
        device.connect().await.unwrap();

        let first = Arc::new(CaptureCancel::new(Owner::Exposure {
            length: Duration::from_secs(1),
        }));
        *device.state.in_flight_capture.lock() = Some(Arc::clone(&first));
        let second = Arc::new(CaptureCancel::new(Owner::Exposure {
            length: Duration::from_secs(1),
        }));

        let successor = {
            let state = Arc::clone(&device.state);
            let second = Arc::clone(&second);
            tokio::spawn(async move {
                await_requested(&first, "the capture being drained").await;
                // Hand over with no gap: a moment of empty slot would let the
                // disconnect take the device without ever meeting the successor,
                // which is the interleaving this test exists to rule out.
                {
                    let _guard = state.result_lock.lock();
                    *state.in_flight_capture.lock() = Some(Arc::clone(&second));
                }
                state.exposure_drained.notify_waiters();

                await_requested(&second, "the successor").await;
                {
                    let _guard = state.result_lock.lock();
                    *state.in_flight_capture.lock() = None;
                }
                state.exposure_drained.notify_waiters();
            })
        };

        device.disconnect().await.unwrap();
        successor.await.unwrap();
        assert!(!handle.is_open().unwrap());
        assert!(
            handle.aborted.load(Ordering::SeqCst),
            "the camera must be told to stop once nothing is inside the SDK"
        );
    }

    /// The drain deadline is a total budget, not a per-round one: a client that
    /// keeps re-claiming the device cannot keep a shutdown running forever. It
    /// leaves through the same refusal a stuck readout produces.
    #[tokio::test]
    async fn a_client_that_keeps_reclaiming_cannot_stall_a_disconnect_forever() {
        let handle = Arc::new(MockCameraHandle::default());
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None)
            .with_drain_timeout(Duration::from_millis(50));
        device.connect().await.unwrap();
        *device.state.in_flight_capture.lock() =
            Some(Arc::new(CaptureCancel::new(Owner::Exposure {
                length: Duration::from_secs(1),
            })));

        let stop = Arc::new(AtomicBool::new(false));
        let hammering = {
            let state = Arc::clone(&device.state);
            let stop = Arc::clone(&stop);
            tokio::spawn(async move {
                while !stop.load(Ordering::SeqCst) {
                    {
                        let _guard = state.result_lock.lock();
                        let mut slot = state.in_flight_capture.lock();
                        if slot.as_ref().is_some_and(|claim| claim.is_requested()) {
                            *slot = Some(Arc::new(CaptureCancel::new(Owner::Exposure {
                                length: Duration::from_secs(1),
                            })));
                        }
                    }
                    state.exposure_drained.notify_waiters();
                    tokio::task::yield_now().await;
                }
            })
        };

        let err = device.disconnect().await.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
        assert!(
            err.message.contains("kept claiming the device"),
            "nothing was inside the SDK here; the device was taken each time: {}",
            err.message
        );
        assert!(
            handle.is_open().unwrap(),
            "a disconnect that never got the device must leave the handle open"
        );

        stop.store(true, Ordering::SeqCst);
        hammering.await.unwrap();
        *device.state.in_flight_capture.lock() = None;
    }

    /// A close the SDK refuses must still hand the device back: one left claimed
    /// would refuse every later exposure with nothing in flight to explain it.
    ///
    /// A close that errored has still disconnected the device — the flag is
    /// cleared before `CloseQHYCCD` and stays clear when it fails — so the claim
    /// is not observable through a device that is usable on the spot. It shows
    /// up on the far side of a reconnect instead: a claim stranded by the failed
    /// close outlives the session that stranded it, and the exposure below is
    /// what would meet it.
    #[tokio::test]
    async fn a_refused_close_still_hands_the_device_back() {
        let handle = MockCameraHandle::default();
        handle.fail_close.store(true, Ordering::SeqCst);
        let (device, handle) = connected_device_with_handle(handle).await;

        let err = device.disconnect().await.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::NOT_CONNECTED);
        assert!(
            !handle.is_open().unwrap(),
            "a close that errored has still disconnected the device"
        );

        handle.fail_close.store(false, Ordering::SeqCst);
        device.connect().await.unwrap();
        assert_eq!(device.camera_state().await.unwrap(), CameraState::Idle);
        device.set_num_x(64).await.unwrap();
        device.set_num_y(48).await.unwrap();
        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        assert!(device.wait_until_drained(Duration::from_secs(30)).await);
    }

    /// An exposure the SDK refuses to start is reported as the `Error` state,
    /// not left looking like a capture in progress.
    #[tokio::test]
    async fn a_failed_exposure_start_becomes_the_error_state() {
        let handle = MockCameraHandle::default();
        handle.fail_start.store(true, Ordering::SeqCst);
        let (device, handle) = connected_device_with_handle(handle).await;
        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        assert!(device.wait_until_drained(Duration::from_secs(30)).await);

        assert_eq!(device.camera_state().await.unwrap(), CameraState::Error);
        assert!(!device.image_ready().await.unwrap());
        assert_eq!(
            handle.single_frame_calls.load(Ordering::SeqCst),
            0,
            "no readout may follow an exposure that never started"
        );
    }

    /// A camera that will not report its progress must not strand the frame: the
    /// driver falls through to the readout, which blocks until the data is ready.
    #[tokio::test]
    async fn a_failed_remaining_poll_falls_through_to_the_readout() {
        let handle = MockCameraHandle::default();
        handle.fail_remaining.store(true, Ordering::SeqCst);
        let device = connected_device(handle).await;
        device.set_num_x(64).await.unwrap();
        device.set_num_y(48).await.unwrap();
        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        assert!(device.wait_until_drained(Duration::from_secs(30)).await);

        assert!(device.image_ready().await.unwrap());
        assert_eq!(device.camera_state().await.unwrap(), CameraState::Idle);
    }

    /// An SDK that refuses the cancel is logged, not propagated: the capture is
    /// already out of the SDK by then, so the device is still safe to close.
    #[tokio::test]
    async fn a_refused_sdk_cancel_still_completes_the_abort() {
        let handle = MockCameraHandle::default();
        handle.fail_abort.store(true, Ordering::SeqCst);
        let device = connected_device(handle).await;
        device
            .start_exposure(Duration::from_secs(5), true)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;

        device.abort_exposure().await.unwrap();
        assert_eq!(device.camera_state().await.unwrap(), CameraState::Idle);
        // Still closable: nothing is inside the SDK.
        device.disconnect().await.unwrap();
    }

    /// An SDK call that dies on its blocking thread must not strand the device:
    /// the slot has to clear and the drain has to fire, or a later disconnect
    /// would wait out its whole deadline for a task that is already gone.
    #[tokio::test]
    async fn a_panicking_readout_does_not_strand_the_exposure() {
        let handle = MockCameraHandle::default();
        handle.panic_in_readout.store(true, Ordering::SeqCst);
        let device = connected_device(handle).await;
        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        assert!(
            device.wait_until_drained(Duration::from_secs(30)).await,
            "a panicking SDK call must still release the in-flight slot"
        );

        assert_eq!(device.camera_state().await.unwrap(), CameraState::Error);
        assert!(!device.image_ready().await.unwrap());
        device.disconnect().await.unwrap();
    }

    /// The abort mirror of the disconnect case: if the capture cannot be got out
    /// of the SDK, `AbortExposure` reports that rather than claiming success.
    #[tokio::test]
    async fn abort_reports_failure_when_the_sdk_will_not_return() {
        let handle = MockCameraHandle::default();
        handle.hold_readout();
        let handle = Arc::new(handle);
        let device = QhyCameraDevice::new(Arc::<MockCameraHandle>::clone(&handle), None)
            .with_drain_timeout(Duration::from_millis(50));
        device.connect().await.unwrap();
        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        await_readout(&handle).await;

        let err = device.abort_exposure().await.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
        assert!(
            !handle.aborted.load(Ordering::SeqCst),
            "no SDK cancel may be issued while the readout is still running"
        );

        handle.release_readout();
        assert!(device.wait_until_drained(Duration::from_secs(30)).await);
    }

    /// The in-flight claim and the capture's cancel channel are one piece of
    /// state, so an abort can never reach a device that reports itself
    /// exposing and find nothing to signal. Held apart — a claim taken first,
    /// a handle-wide flag cleared a statement later — an abort landing between
    /// the two is erased by the exposure that admitted it, and then waits out
    /// the drain deadline on a capture nobody told to stop.
    ///
    /// The interleaving is forced rather than raced: a parked thread holds a
    /// lock `start_exposure` writes on its way out, stalling it after the claim
    /// and before the capture task exists, and the abort lands in that stall.
    /// A handle-wide clear would sit two instructions after the claim, too
    /// tight for any lock to stall inside, so the test brackets that defect at
    /// a point that can be held open. With a handle-wide clear anywhere after
    /// the stall this fails as that defect does: the abort sits out the whole
    /// drain deadline and returns *the exposure could not be aborted; the SDK
    /// did not return*.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_abort_reaches_a_capture_the_claim_has_only_just_admitted() {
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default()).await;
        let device = Arc::new(device);

        let (parked, is_parked) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel();
        let state = Arc::clone(&device.state);
        let stall = std::thread::spawn(move || {
            let _guard = state.last_exposure_start_time.lock();
            parked.send(()).unwrap();
            released.recv().unwrap();
        });
        is_parked.recv().unwrap();

        let starter = {
            let device = Arc::clone(&device);
            tokio::spawn(async move { device.start_exposure(Duration::from_secs(60), true).await })
        };
        // The claim is installed before the lock the starter is stalled on, so
        // the device reports itself exposing throughout — the abort below is
        // never a no-op on an idle device.
        let claimed = tokio::time::timeout(Duration::from_secs(30), async {
            while !device.state.exposure_in_flight() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .is_ok();
        assert!(claimed, "start_exposure did not claim the device");
        assert_eq!(device.camera_state().await.unwrap(), CameraState::Exposing);

        let abort = {
            let device = Arc::clone(&device);
            tokio::spawn(async move { device.abort_exposure().await })
        };
        release.send(()).unwrap();
        stall.join().unwrap();
        starter.await.unwrap().unwrap();
        abort.await.unwrap().unwrap();

        assert_eq!(
            handle.single_frame_calls.load(Ordering::SeqCst),
            0,
            "the readout must not run for a capture cancelled before it began"
        );
        assert!(!device.image_ready().await.unwrap());
        assert_eq!(device.camera_state().await.unwrap(), CameraState::Idle);
    }

    /// The exposure-state reset a connect runs (C3) leaves the in-flight claim
    /// alone, so it never hands the device to a new capture while the previous
    /// one is still inside the SDK. A connect takes the device before it resets
    /// (C6), so in the driver the reset never meets such a capture; called
    /// directly here, it is shown to leave the device claimed if it did. The
    /// claim says "something is in the SDK right now", and the capture takes it
    /// back as it leaves.
    ///
    /// Clearing the claim there instead admits a second `StartExposure` beside
    /// a live `GetQHYCCDSingleFrame` — two capture tasks calling the blocking
    /// C FFI for one device at once, which is the one thing "a single logical
    /// owner per device" exists to prevent.
    #[tokio::test]
    async fn a_reconnect_does_not_admit_a_second_capture_while_one_is_in_the_sdk() {
        let handle = MockCameraHandle::default();
        handle.hold_readout();
        let (device, handle) = connected_device_with_handle(handle).await;
        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        await_readout(&handle).await;

        device.state.reset_exposure_state();

        let err = device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap_err();
        assert_eq!(
            err.code,
            ASCOMErrorCode::INVALID_OPERATION,
            "a reconnect handed the device on while a readout was still running"
        );
        assert_eq!(device.camera_state().await.unwrap(), CameraState::Exposing);

        handle.release_readout();
        assert!(device.wait_until_drained(Duration::from_secs(30)).await);
        assert_eq!(
            handle.single_frame_calls.load(Ordering::SeqCst),
            1,
            "only one capture may ever be inside the SDK for a device"
        );
    }

    /// An abort that finds the device claimed by another abort's SDK cancel
    /// waits for *that* claim rather than for the device to fall idle, and
    /// issues no cancel of its own if the device has moved on by the time it
    /// wakes. Both aborts return; neither reaches the SDK while the other is
    /// inside it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_second_abort_waits_for_the_first_ones_sdk_cancel() {
        let handle = MockCameraHandle::default();
        // Keeps the capture in its cancellable wait, so the first abort gets
        // all the way to the SDK cancel.
        handle.set_remaining_exposure_us(500_000);
        handle.hold_abort();
        let (device, handle) = connected_device_with_handle(handle).await;
        let device = Arc::new(device);
        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();

        let first = {
            let device = Arc::clone(&device);
            tokio::spawn(async move { device.abort_exposure().await })
        };
        let in_sdk = tokio::time::timeout(Duration::from_secs(30), async {
            while !handle.is_in_abort() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .is_ok();
        assert!(in_sdk, "the first abort never reached the SDK cancel");
        assert_eq!(
            device.camera_state().await.unwrap(),
            CameraState::Exposing,
            "an abort inside the SDK still owns the device"
        );

        let second = {
            let device = Arc::clone(&device);
            tokio::spawn(async move { device.abort_exposure().await })
        };
        handle.release_abort();
        first.await.unwrap().unwrap();
        second.await.unwrap().unwrap();

        assert!(device.wait_until_drained(Duration::from_secs(30)).await);
        assert!(!device.image_ready().await.unwrap());
    }

    /// A `StartExposure` the SDK refuses after the device has been claimed
    /// gives it straight back: the claim is the device, so leaving it installed
    /// would wedge the camera at `Exposing` with no capture to end it.
    #[tokio::test]
    async fn a_refused_roi_hands_the_device_back() {
        // Armed after the connect, which pushes a full-frame ROI of its own: the
        // refusal under test is the one `StartExposure` meets.
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default()).await;
        handle.fail_set_roi.store(true, Ordering::SeqCst);

        let err = device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE);
        assert_eq!(device.camera_state().await.unwrap(), CameraState::Idle);
        assert!(!device.state.exposure_in_flight());
    }

    /// The same for the exposure time, the second SDK call a claimed
    /// `StartExposure` makes.
    #[tokio::test]
    async fn a_refused_exposure_time_hands_the_device_back() {
        let handle = MockCameraHandle::default();
        handle.fail_set_exposure.store(true, Ordering::SeqCst);
        let device = connected_device(handle).await;

        let err = device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
        assert_eq!(device.camera_state().await.unwrap(), CameraState::Idle);
        assert!(!device.state.exposure_in_flight());
    }

    /// A camera that keeps reporting time remaining holds the driver in the
    /// cancellable wait — the abort still lands promptly and skips the readout.
    #[tokio::test]
    async fn a_camera_still_reporting_time_remaining_stays_cancellable() {
        let handle = MockCameraHandle::default();
        handle.set_remaining_exposure_us(500_000);
        let (device, handle) = connected_device_with_handle(handle).await;
        // Host-side timing is satisfied almost at once; the camera's own counter
        // is what keeps the task waiting.
        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();

        // Wait for the poll loop to be entered rather than sleeping a fixed
        // span and asserting afterwards. The claim under test is that the
        // driver polls the camera's counter at all, not that a loaded host
        // schedules the spawned exposure within any particular budget — and
        // the mock reports a CONSTANT 500 ms remaining, so once the loop is
        // entered it stays entered and this cannot overshoot into a later
        // state.
        let entered = tokio::time::timeout(Duration::from_secs(30), async {
            while handle.remaining_calls.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .is_ok();
        assert!(
            entered,
            "the driver must have entered its poll loop, not passed straight \
             through on host-side timing"
        );
        assert_eq!(device.camera_state().await.unwrap(), CameraState::Exposing);

        device.abort_exposure().await.unwrap();
        assert_eq!(
            handle.single_frame_calls.load(Ordering::SeqCst),
            0,
            "the readout must not run while the camera says it is still exposing"
        );
    }

    // --- C9: a camera that has left the bus ----------------------------------

    /// `Connected` is the driver's own flag, so nothing changes the moment the
    /// camera goes: the next SDK failure is what finds out (C9). From then on
    /// the camera reads disconnected, and the members served from cache refuse
    /// rather than describe a camera that is not there.
    #[tokio::test]
    async fn a_camera_that_left_the_bus_reads_disconnected_after_its_next_sdk_failure() {
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default()).await;
        handle.leave_bus();
        assert!(
            device.connected().await.unwrap(),
            "nothing has asked the SDK yet"
        );

        assert_eq!(
            device.ccd_temperature().await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );

        assert!(!device.connected().await.unwrap());
        assert_eq!(
            device.gain().await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
        assert_eq!(
            device.camera_x_size().await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
        assert_eq!(
            device.camera_state().await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
    }

    /// The cooler probe on a departed camera answers "absent" — an answer, not
    /// a failure — so without C9's question it reads as "this camera has no
    /// cooler" (E11's fabricated negative, on a handle that is still open).
    #[tokio::test]
    async fn a_departed_camera_is_not_described_as_having_no_cooler() {
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default()).await;
        handle.leave_bus();

        assert_eq!(
            device.can_set_ccd_temperature().await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
        assert!(!device.connected().await.unwrap());
    }

    /// A failed request answers from the verdict its own question returned
    /// (C9). Another client may release and reconnect the moment that verdict
    /// is in, and a read of the connection afterwards would then vouch for a
    /// session the failure never touched, so the call site's own error (here,
    /// "no cooler") would leak out.
    #[tokio::test]
    async fn a_failure_answers_from_its_own_verdict_even_if_a_reconnect_lands_after_it() {
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default()).await;
        handle.leave_bus();
        handle
            .reconnect_lands_after_verdict
            .store(true, Ordering::SeqCst);

        let error = device.ccd_temperature().await.unwrap_err();

        assert_eq!(error.code, ASCOMErrorCode::NOT_CONNECTED);
        assert!(
            device.connected().await.unwrap(),
            "the connection reads healthy again, as after a reconnect"
        );
    }

    /// The probe rule's half of the same race: a probe whose question found the
    /// camera gone answers `NOT_CONNECTED`, never the dead handle's "absent" as
    /// a fact about the session a reconnect opened (C9, E11).
    #[tokio::test]
    async fn a_probe_answers_from_its_own_verdict_even_if_a_reconnect_lands_after_it() {
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default()).await;
        handle.leave_bus();
        handle
            .reconnect_lands_after_verdict
            .store(true, Ordering::SeqCst);

        let error = device.can_set_ccd_temperature().await.unwrap_err();

        assert_eq!(error.code, ASCOMErrorCode::NOT_CONNECTED);
    }

    /// A reconnect can also land between a request's failed SDK call and its
    /// question, and the question then goes to the fresh handle, which answers
    /// "present". The handle the call failed on is gone all the same, so the
    /// request answers `NOT_CONNECTED`, not the error its call site spells a
    /// dead handle as (C9).
    #[tokio::test]
    async fn a_failure_on_a_handle_replaced_before_its_question_answers_not_connected() {
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default()).await;
        handle.leave_bus();
        handle
            .reconnect_lands_before_verdict
            .store(true, Ordering::SeqCst);

        let error = device.ccd_temperature().await.unwrap_err();

        assert_eq!(error.code, ASCOMErrorCode::NOT_CONNECTED);
        assert!(
            !handle.is_lost(),
            "the fresh handle was not marked lost for the old one's failure"
        );
    }

    /// The probe rule's half of the same race (C9, E11).
    #[tokio::test]
    async fn a_probe_on_a_handle_replaced_before_its_question_answers_not_connected() {
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default()).await;
        handle.leave_bus();
        handle
            .reconnect_lands_before_verdict
            .store(true, Ordering::SeqCst);

        let error = device.can_set_ccd_temperature().await.unwrap_err();

        assert_eq!(error.code, ASCOMErrorCode::NOT_CONNECTED);
    }

    /// A probe whose question is withheld, because a transition holds the
    /// connection, does not publish its answer (C9, E11): an "absent" heard
    /// then may come from a departed camera, and publishing it is the "no
    /// cooler" C9 exists to prevent. The request asks again afterwards, when
    /// the question is answered.
    #[tokio::test]
    async fn a_probe_whose_question_is_withheld_does_not_publish_its_answer() {
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default()).await;
        handle.leave_bus();

        let transition = handle.lifecycle_lock().lock().await;
        let withheld = device.can_set_ccd_temperature().await.unwrap_err();
        drop(transition);

        assert_eq!(withheld.code, ASCOMErrorCode::INVALID_OPERATION);
        assert_eq!(
            device.can_set_ccd_temperature().await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
    }

    /// The same holds for a camera that is present: its "absent" is held back
    /// while the question cannot be put, and published once it can.
    #[tokio::test]
    async fn a_present_cameras_absent_is_published_once_its_question_is_answered() {
        let (device, handle) = connected_device_with_handle(
            MockCameraHandle::default().without_control(ControlType::Cooler),
        )
        .await;

        let transition = handle.lifecycle_lock().lock().await;
        let withheld = device.can_set_ccd_temperature().await.unwrap_err();
        drop(transition);

        assert_eq!(withheld.code, ASCOMErrorCode::INVALID_OPERATION);
        assert!(!device.can_set_ccd_temperature().await.unwrap());
        assert!(device.connected().await.unwrap());
    }

    /// The other side of the probe rule: "absent" from a camera still on the
    /// bus is the answer, and leaves the session alone (C9).
    #[tokio::test]
    async fn a_camera_without_a_cooler_says_so_and_stays_connected() {
        let (device, handle) = connected_device_with_handle(
            MockCameraHandle::default().without_control(ControlType::Cooler),
        )
        .await;

        assert!(!device.can_set_ccd_temperature().await.unwrap());

        assert!(device.connected().await.unwrap());
        assert!(
            handle.presence_checks.load(Ordering::SeqCst) >= 1,
            "the probe must have asked whether the camera is there"
        );
    }

    /// An SDK refusal from a camera that is still there is that refusal, not a
    /// disconnect (C9).
    #[tokio::test]
    async fn an_sdk_failure_on_a_camera_still_on_the_bus_leaves_it_connected() {
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default()).await;
        handle.fail_set_controls.store(true, Ordering::SeqCst);

        let err = device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap_err();

        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
        assert!(device.connected().await.unwrap());
        assert!(
            handle.presence_checks.load(Ordering::SeqCst) >= 1,
            "the failure must have asked whether the camera is there"
        );
    }

    /// The cached members never reach the SDK (GO1), so `StartExposure` is as
    /// likely as anything to be the call that finds a departed camera out.
    #[tokio::test]
    async fn a_start_exposure_on_a_departed_camera_answers_not_connected() {
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default()).await;
        handle.leave_bus();

        let err = device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap_err();

        assert_eq!(err.code, ASCOMErrorCode::NOT_CONNECTED);
        assert!(!device.connected().await.unwrap());
    }

    /// A capture whose camera leaves mid-frame asks the question as any other
    /// SDK failure does (C9, E9), so the session that hit it reads disconnected
    /// rather than `Error` on a camera that is not there.
    #[tokio::test]
    async fn a_capture_cut_short_by_the_camera_leaving_reads_disconnected() {
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default()).await;
        // A camera that keeps reporting time left holds the capture in its wait,
        // so the departure lands inside the capture rather than racing its frame.
        handle.set_remaining_exposure_us(500_000);
        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();

        handle.leave_bus();

        assert!(
            device.wait_until_drained(Duration::from_secs(30)).await,
            "capture task did not drain in time"
        );
        assert!(!device.connected().await.unwrap());
        assert_eq!(
            device.camera_state().await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
    }

    /// A departure the progress poll is first to meet is judged there (C9), and
    /// the frame is not read out: a camera found gone has no frame to give.
    #[tokio::test]
    async fn a_departure_the_progress_poll_meets_is_judged_before_any_readout() {
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default()).await;
        // A camera that keeps reporting time left holds the capture in its
        // poll loop, so the departure is met by a poll, not by the start.
        handle.set_remaining_exposure_us(500_000);
        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        let polling = tokio::time::timeout(Duration::from_secs(30), async {
            while handle.remaining_calls.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .is_ok();
        assert!(polling, "the capture never reached its progress poll");

        handle.leave_bus();

        assert!(
            device.wait_until_drained(Duration::from_secs(30)).await,
            "capture task did not drain in time"
        );
        assert!(!device.connected().await.unwrap());
        assert_eq!(
            handle.image_size_calls.load(Ordering::SeqCst),
            0,
            "a camera found gone was read out"
        );
    }

    /// A camera that stops answering inside its readout can make the SDK report
    /// success with an all-zero frame. A blank frame counts as a failed
    /// readout, so it asks C9's question, and a frame from a camera found gone
    /// is discarded rather than published as `ImageReady`.
    #[tokio::test]
    async fn a_blank_frame_from_a_camera_that_left_during_its_readout_is_not_published() {
        let handle = MockCameraHandle::default();
        handle.hold_readout();
        let (device, handle) = connected_device_with_handle(handle).await;
        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        // The mock checks the bus as the readout starts and then returns its
        // blank frame regardless, as the SDK did for a camera that left inside it.
        await_readout(&handle).await;
        handle.leave_bus();
        handle.release_readout();

        assert!(
            device.wait_until_drained(Duration::from_secs(30)).await,
            "capture task did not drain in time"
        );
        assert_eq!(handle.single_frame_calls.load(Ordering::SeqCst), 1);
        assert!(!device.connected().await.unwrap());
        assert!(
            device.state.last_image.lock().is_none(),
            "a frame from a camera that left during its readout was published"
        );
        assert!(!device.state.image_ready.load(Ordering::Acquire));
    }

    /// Only a failure asks C9's question (C9), and a frame with data in it is
    /// not one: a real readout makes no presence probe of its own.
    #[tokio::test]
    async fn a_frame_with_data_in_it_asks_no_presence_question() {
        let handle = MockCameraHandle::default();
        handle.frame_fill.store(0x11, Ordering::SeqCst);
        let (device, handle) = connected_with_small_frame(handle).await;
        let checks_before = handle.presence_checks.load(Ordering::SeqCst);

        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        assert!(
            device.wait_until_drained(Duration::from_secs(30)).await,
            "capture task did not drain in time"
        );

        assert_eq!(handle.presence_checks.load(Ordering::SeqCst), checks_before);
        assert!(device.image_ready().await.unwrap());
    }

    /// A blank frame asks C9's question, but a camera still on the bus answers
    /// it, so its frame is published as the camera gave it and the session
    /// carries on.
    #[tokio::test]
    async fn a_blank_frame_from_a_camera_still_on_the_bus_is_published() {
        let (device, handle) = connected_with_small_frame(MockCameraHandle::default()).await;
        let checks_before = handle.presence_checks.load(Ordering::SeqCst);

        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        assert!(
            device.wait_until_drained(Duration::from_secs(30)).await,
            "capture task did not drain in time"
        );

        assert_eq!(
            handle.presence_checks.load(Ordering::SeqCst),
            checks_before + 1
        );
        assert!(device.image_ready().await.unwrap());
        assert!(device.connected().await.unwrap());
    }

    /// A failure while a transition holds the connection gives no verdict
    /// (C9): a connect, a disconnect and a readout-mode change run the SDK's
    /// open, init and close, and a failure among them is not evidence that the
    /// camera has gone. The next failure outside the window is.
    #[tokio::test]
    async fn no_presence_verdict_is_given_while_a_transition_holds_the_connection() {
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default()).await;
        handle.leave_bus();

        let transition = handle.lifecycle_lock().lock().await;
        device.ccd_temperature().await.unwrap_err();
        assert!(device.connected().await.unwrap());
        drop(transition);

        assert_eq!(
            device.ccd_temperature().await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
        assert!(!device.connected().await.unwrap());
    }

    /// `Connected = false` on a departed camera is the ordinary disconnect, and
    /// it succeeds once the device is let go, whatever the close says about a
    /// device that is no longer there (C9).
    #[tokio::test]
    async fn disconnecting_a_departed_camera_succeeds_even_when_its_close_fails() {
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default()).await;
        handle.leave_bus();
        device.ccd_temperature().await.unwrap_err();
        handle.fail_close.store(true, Ordering::SeqCst);

        device.set_connected(false).await.unwrap();

        assert!(!handle.is_open().unwrap(), "the lost session was released");
        assert_eq!(handle.close_calls.load(Ordering::SeqCst), 1);
        assert!(!device.connected().await.unwrap());
    }

    /// `Connected = true` on a departed camera is a fresh connect, never the
    /// lost session back: refused while the camera is gone (C2), and a working
    /// camera once it has returned (C9).
    #[tokio::test]
    async fn reconnecting_a_departed_camera_connects_afresh_once_it_is_back() {
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default()).await;
        handle.leave_bus();
        device.ccd_temperature().await.unwrap_err();

        let refused = device.set_connected(true).await.unwrap_err();
        assert_eq!(refused.code, ASCOMErrorCode::NOT_CONNECTED);
        assert!(!device.connected().await.unwrap());
        assert!(!handle.is_open().unwrap(), "the lost session was released");

        handle.return_to_bus();
        device.set_connected(true).await.unwrap();

        assert!(device.connected().await.unwrap());
        device.ccd_temperature().await.unwrap();
    }

    /// A capture cancelled in its wait makes no SDK call of its own, so on a
    /// camera that has left the bus the abort's SDK cancel is the one call that
    /// fails. It asks C9's question as any other failure does, and the abort,
    /// being the request that noticed, answers `NOT_CONNECTED`.
    #[tokio::test]
    async fn an_abort_that_finds_the_camera_gone_answers_not_connected() {
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default()).await;
        // Long enough that the capture is still asleep in its wait, making no
        // SDK call, when the camera leaves and the abort lands.
        device
            .start_exposure(Duration::from_secs(60), true)
            .await
            .unwrap();
        // The start runs on the capture task, after `start_exposure` returns;
        // a departure that beat it would be noticed there and not by the abort.
        let started = tokio::time::timeout(Duration::from_secs(30), async {
            while handle.exposures_started.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .is_ok();
        assert!(started, "the capture never started its exposure");
        handle.leave_bus();

        let aborted = device.abort_exposure().await;

        assert_eq!(aborted.unwrap_err().code, ASCOMErrorCode::NOT_CONNECTED);
        assert!(
            device.wait_until_drained(Duration::from_secs(30)).await,
            "capture task did not drain in time"
        );
        assert!(!device.connected().await.unwrap());
    }
}
