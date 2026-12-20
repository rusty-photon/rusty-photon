//! `ZwoCamera` — the ASCOM `Device` + `Camera` implementation over the
//! [`CameraHandle`](crate::backend::CameraHandle) seam.
//!
//! Behaviour follows `docs/services/zwo-camera.md`, with these deliberate
//! divergences from the `qhy-camera` precedent (all driven by the ASI SDK):
//! - **Dark frames are accepted** on every model — ASI sensors are shutterless
//!   (`HasShutter = false`), so `Light = false` captures identically (E4).
//! - **`StopExposure` works**: a graceful, data-preserving stop (`CanStopExposure
//!   = true`); abort and stop both drive `ASIStopExposure`, abort discarding the
//!   frame and stop preserving it (E7/E8).
//! - **Native asynchronous `PulseGuide`** via ST4 (`CanPulseGuide = true` when
//!   the model has an ST4 port): the call starts the pulse and returns
//!   immediately, with `IsPulseGuiding` true until the pulse's deadline (PG1/PG2).
//! - **`ElectronsPerADU`** is a real native value (`ASI_CAMERA_INFO.ElecPerADU`),
//!   read live because the SDK scales it by the gain register (ST2) — the gain
//!   the last exposure armed, since a `Gain` set reaches the camera only with
//!   the next `StartExposure` (GO2).
//! - **`MaxADU` is a saturation threshold, not `2^BitDepth − 1`** — the ADC
//!   scale shifted into the delivered container, one quantization step below
//!   full scale so a sensor that clips short still trips `pixel >= MaxADU`
//!   (ST3). 65535 for a 16-bit sensor, where there is no shift to step down
//!   from.
//!
//! Blocking capture SDK calls run on `spawn_blocking` inside a detached task; a
//! generation counter lets abort/disconnect invalidate a late-completing task.

use std::num::NonZeroU32;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use ascom_alpaca::api::camera::{CameraState, GuideDirection, ImageArray, SensorType};
use ascom_alpaca::api::{Camera, Device};
use ascom_alpaca::{ASCOMError, ASCOMErrorCode, ASCOMResult};
use parking_lot::Mutex;
use rusty_photon_camera_core::{
    self as camera_core, unbinned, Alignment, PixelDepth, Roi, UnbinnedRoi,
};
use tracing::{debug, warn};
use zwo_rs::{BayerPattern, CameraInfo, ControlCaps, ControlType, ImageType};

use crate::backend::{
    BackendError, BackendResult, CameraHandle, CaptureRequest, SessionState, StopSignal,
};
use crate::config::{DeviceOverride, MaxAduReporting};
use crate::setup::ZwoCameraDriver;
use ascom_alpaca::{SetupRequest, SetupResponse};
use rusty_photon_driver::{connected_transition, ConnectedTransition};
use rusty_photon_setup::SetupPages;

/// `DriverInfo`, which a placeholder at a listed number answers too (U4).
pub const DRIVER_INFO: &str = "rusty-photon zwo-camera";

/// 0x500 — driver-specific catch-all for an asynchronous capture failure
/// surfaced lazily via `image_array` (E9).
const UNSPECIFIED_ERROR: ASCOMErrorCode = ASCOMErrorCode::new_for_driver(0);

/// ASI exposure control is in microseconds, so the smallest step is 1 µs.
const EXPOSURE_RESOLUTION: Duration = Duration::from_micros(1);

/// One selectable download format: what `ASISetROIFormat` is told to produce
/// and the name it is published under in ASCOM's `ReadoutModes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ReadoutFormat {
    image_type: ImageType,
    name: &'static str,
}

/// Every download format this driver can deliver, **in preference order**.
/// These are intersected with the camera's advertised
/// `ASI_CAMERA_INFO.SupportedVideoFormat` and the survivors become
/// `ReadoutModes`, so index 0 is the highest precision the camera offers (RM1).
///
/// Only the raw formats are eligible. `RGB24` is SDK-debayered 8-bit-per-channel
/// output: selecting it would discard the raw sensor data and change this
/// device's *contract* (`SensorType::Color`, no `BayerOffset`, a rank-3
/// `ImageArray`) rather than just its buffer arithmetic. `Y8` is a mono
/// luminance format, redundant with `Raw8` on a mono sensor and wrong on a
/// Bayer one while we report `RGGB`.
const READOUT_FORMATS: [ReadoutFormat; 2] = [
    ReadoutFormat {
        image_type: ImageType::Raw16,
        name: "Raw16",
    },
    ReadoutFormat {
        image_type: ImageType::Raw8,
        name: "Raw8",
    },
];

/// The download formats this camera can actually deliver — [`READOUT_FORMATS`]
/// filtered by what it advertises. Empty means the camera offers no raw format
/// at all, which this driver's single-plane `ImageArray` contract cannot
/// describe; connect refuses rather than downloading something else (RM3).
///
/// The advertised list is the camera's claim, not proof. It was measured on a
/// physical ASI120MC-S — the model INDI singles out for unreliable 16-bit —
/// which advertises `[Raw8, Rgb24, Y8, Raw16]` *and* delivers `Raw16` correctly
/// at 320×240, full-frame 1280×960, and bin 2. INDI's blanket
/// `strstr(name, "ASI120")` guard would force that working camera to 8-bit, so
/// it is deliberately not ported: enumeration is the whole selection rule here.
fn negotiated_formats(info: &CameraInfo) -> Vec<ReadoutFormat> {
    READOUT_FORMATS
        .into_iter()
        .filter(|f| info.supported_video_formats.contains(&f.image_type))
        .collect()
}

/// The ASI sub-frame alignment rule (R3): a binned width that is a multiple of
/// 8 and a height that is a multiple of 2.
///
/// The multiples are the *whole* difference between this driver's geometry and
/// `qhy-camera`'s, which requires both extents even — everything else about
/// validating a ROI is shared, and lives in `rusty-photon-camera-core`.
const ALIGNMENT: Option<Alignment> = Some(Alignment::new(
    NonZeroU32::new(8).expect("8 is not zero"),
    NonZeroU32::new(2).expect("2 is not zero"),
));

/// One ASCOM integer control — the gain or the offset — as the driver caches
/// it: the range it advertises and the value the next exposure arms (GO1/GO2).
///
/// The three live in one cell so a value is always checked against the range
/// it is stored beside. A connect publishes range and value together, and a
/// setter checks and stores in one critical section, so neither can land
/// between the other's halves: no value is checked against one session's range
/// and stored beside another's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ControlSetting {
    min: i32,
    max: i32,
    /// `None` while there is nothing to arm: the connect read no value inside
    /// `[min, max]`, and no client has set one since (GO1).
    value: Option<i32>,
}

/// Per-device runtime state: caches populated at connect plus the exposure state
/// machine. Atomics for the hot/simple flags; `parking_lot::Mutex` for the
/// `Option<…>` caches and the captured image. Locks are never held across an
/// `await`.
#[derive(Debug)]
struct DeviceState {
    /// Current symmetric bin (init 1).
    bin: AtomicU8,
    /// Current readout-mode index into [`ZwoCamera::readout_formats`], reset to
    /// 0 (the camera's highest-precision format) on every connect.
    readout_mode: AtomicU8,
    /// Intended ROI in *unbinned* sensor pixels (B3): the region the client
    /// asked for, which a bin change does not rewrite. The binned members
    /// ASCOM exposes are a view of it at the bin in force.
    intended_roi: Mutex<Option<UnbinnedRoi>>,
    /// `(min, max)` exposure microseconds from `ASIGetControlCaps(ASI_EXPOSURE)`.
    exposure_range_us: Mutex<Option<(i64, i64)>>,
    /// The gain the next exposure arms and the range it is checked against
    /// (GO1/GO2), both published by each connect's handshake. The range is in
    /// ASCOM's own width, converted once there (see [`ascom_range`]); `None`
    /// means the control is not advertised — either the model lacks it, or its
    /// range has no `i32` spelling (GO3).
    ///
    /// **Lock order:** a leaf. `start_exposure` reads it under
    /// [`Self::frame_setup_lock`]; the getters, the setter and the handshake
    /// take it alone, and nothing is acquired while it is held.
    gain: Mutex<Option<ControlSetting>>,
    /// The offset, on the same terms as [`DeviceState::gain`].
    offset: Mutex<Option<ControlSetting>>,
    /// Bumped by every close, under this lock, as it empties [`Self::gain`]
    /// and [`Self::offset`] (GO4). A handshake reads it before its first SDK
    /// call and publishes its gain and offset only if it has not moved since,
    /// so a handshake a disconnect overtook cannot fill the cells of a camera
    /// that has been closed.
    ///
    /// **Lock order:** taken before [`Self::gain`] and [`Self::offset`],
    /// never while either is held.
    controls_epoch: Mutex<u64>,
    /// Whether the camera advertises an `ASI_TEMPERATURE` control (cached at the
    /// open handshake). Decoupled from cooling: most ASI cameras — cooled or not —
    /// expose a readable sensor temperature, so `CCDTemperature` is reported
    /// whenever this is set, while the cooler-setpoint members stay gated on
    /// [`CameraInfo::is_cooler_cam`].
    temperature_available: Mutex<bool>,
    target_temperature: Mutex<Option<f64>>,

    /// The in-flight capture's own stop cell ([`CaptureRequest::stop`]) and,
    /// because `Some` here *is* the in-flight claim, the single answer to
    /// "does a capture own this device?" ([`DeviceState::exposure_in_flight`]).
    ///
    /// Installed by `start_exposure`, set by `cancel_exposure`/`stop_exposure`,
    /// and taken by whichever of the capture task's drain or a reconnect's
    /// `reset_exposure_state` gets there first. Because the cell belongs to one
    /// capture, a new exposure cannot erase an older capture's abort the way a
    /// handle-wide signal would let it (see [`StopSignal`]).
    ///
    /// Claim and cell are deliberately one piece of state rather than an
    /// `AtomicBool` beside an `Option`. Held apart they can disagree for as
    /// long as it takes `start_exposure` to install the cell after taking the
    /// claim, and a stop arriving in that window finds a device that reports
    /// itself exposing and nothing to signal.
    ///
    /// **Lock order:** innermost. It is taken under
    /// [`Self::frame_setup_lock`] (`start_exposure`, `set_readout_mode`,
    /// `set_bin_x`) and
    /// under [`Self::result_lock`] (`cancel_exposure`, `reset_exposure_state`),
    /// never in the other direction — and no lock at all is acquired while it
    /// is held, which is what makes those two pairs the whole of the order.
    in_flight_capture: Mutex<Option<Arc<StopSignal>>>,
    image_ready: AtomicBool,
    /// Bumped on each start / abort / disconnect so a late-completing capture
    /// task can tell it has been superseded and discard its result.
    exposure_generation: AtomicU64,
    last_exposure_start_time: Mutex<Option<SystemTime>>,
    last_exposure_duration: Mutex<Option<Duration>>,
    last_image: Mutex<Option<ImageArray>>,
    /// Set on a mid-exposure SDK failure → `CameraState::Error` (E9).
    last_error: Mutex<Option<String>>,
    /// Serializes the capture task's "check generation + commit result" against
    /// `cancel_exposure`'s "bump generation + clear `image_ready`".
    ///
    /// **Lock order:** this one first, then [`Self::in_flight_capture`]
    /// (`cancel_exposure`, `reset_exposure_state`) — never the reverse.
    result_lock: Mutex<()>,
    /// Holds everything that describes the next frame still while
    /// `start_exposure` reads it and claims the device: the download format
    /// (RM1), and the bin and the sub-frame that are one fact between them (B3).
    /// The gain and offset are pinned in the same section (GO2), though their
    /// setters do not take it: each is one cell, with no second half for a
    /// setter to split, so the section only fixes the moment they are read.
    ///
    /// Two writers take it. `set_readout_mode` rejects-if-exposing and stores
    /// under it, so a frame is never captured in one format while `ReadoutMode`
    /// and `MaxADU` report another. `set_bin_x` stores the bin under
    /// [`Self::intended_roi`], so the pair cannot be split by the read below:
    /// `start_exposure` loads the bin and then derives the sub-frame at it, and
    /// a bin change landing between the two arms a view taken at a bin the
    /// client has already left — the wrong binned extent, at a bin nobody
    /// asked for, and inside the bounds R2 checks.
    ///
    /// **Lock order:** this one first, then [`Self::intended_roi`],
    /// [`Self::gain`], [`Self::offset`] and [`Self::in_flight_capture`] — never
    /// the reverse of any. `start_exposure` holds it across
    /// `validated_geometry`'s `intended_roi` read, `selected_format`, the gain
    /// and offset reads and the claim; both setters match. The last four are
    /// leaves.
    frame_setup_lock: Mutex<()>,
    /// The ST4 guide pulse in flight in each direction (asynchronous
    /// `PulseGuide`). `IsPulseGuiding` is `now < until` for any of them (PG2).
    pulses: Mutex<Pulses>,
    /// The id the next `PulseGuide` gives its pulse.
    next_pulse_id: AtomicU64,
    /// One pulse start or stop at the camera at a time. A start holds it across
    /// `ASIPulseGuideOn` and recording its pulse, a stop across checking that
    /// its pulse still owns the direction and `ASIPulseGuideOff`, so the
    /// order the camera sees is the order `pulses` records: a stop that runs
    /// late never ends a newer pulse in its direction (PG2).
    ///
    /// **Lock order:** before the handle's camera lock and `pulses`; nothing
    /// takes it while holding another.
    pulse_order: tokio::sync::Mutex<()>,
    /// One connection change at a time. `set_connected` reads the handle's
    /// session and acts on it under this lock, so a second request sees what
    /// the first left behind. Without it, two `Connected = true` requests
    /// after a departure would both see the lost session, and the second
    /// would release the fresh one the first had just opened and run
    /// `ASIInitCamera` again (C5, C6).
    ///
    /// **Lock order:** outermost. It is held across `connect` and
    /// `disconnect`, which take the handle's camera lock and several of the
    /// locks above, and nothing takes it while holding another.
    lifecycle_lock: Mutex<()>,
}

impl DeviceState {
    const fn new() -> Self {
        Self {
            bin: AtomicU8::new(1),
            readout_mode: AtomicU8::new(0),
            intended_roi: Mutex::new(None),
            exposure_range_us: Mutex::new(None),
            gain: Mutex::new(None),
            offset: Mutex::new(None),
            controls_epoch: Mutex::new(0),
            temperature_available: Mutex::new(false),
            target_temperature: Mutex::new(None),
            in_flight_capture: Mutex::new(None),
            image_ready: AtomicBool::new(false),
            exposure_generation: AtomicU64::new(0),
            last_exposure_start_time: Mutex::new(None),
            last_exposure_duration: Mutex::new(None),
            last_image: Mutex::new(None),
            last_error: Mutex::new(None),
            result_lock: Mutex::new(()),
            frame_setup_lock: Mutex::new(()),
            pulses: Mutex::new(Pulses::NONE),
            next_pulse_id: AtomicU64::new(0),
            pulse_order: tokio::sync::Mutex::const_new(()),
            lifecycle_lock: Mutex::new(()),
        }
    }

    /// Reset the exposure state machine to a clean idle state. Called on connect
    /// so a stale `Error` / `ImageReady` / image from a previous session does not
    /// survive a reconnect (C3).
    fn reset_exposure_state(&self) {
        let _guard = self.result_lock.lock();
        self.exposure_generation.fetch_add(1, Ordering::AcqRel);
        self.image_ready.store(false, Ordering::Release);
        *self.last_image.lock() = None;
        *self.last_error.lock() = None;
        *self.last_exposure_start_time.lock() = None;
        *self.last_exposure_duration.lock() = None;
        *self.pulses.lock() = Pulses::NONE;
        // Last, and deliberately so: taking the cell *is* releasing the
        // in-flight claim, and `start_exposure` does not take `result_lock`.
        // Hand the device back any earlier and the next exposure can claim it
        // and record its own start time and duration inside this critical
        // section — which the clears above would then wipe, leaving a running
        // exposure reporting no start time at all. The take hands the device to
        // the next exposure while a capture from the previous session may still
        // be draining, so abort that capture on the way out: it owns its own
        // stop cell, which the next `StartExposure` therefore cannot reset.
        let stop = self.in_flight_capture.lock().take();
        if let Some(stop) = stop {
            stop.request(false);
        }
    }

    /// Whether a capture currently owns the device.
    ///
    /// One lock read of [`DeviceState::in_flight_capture`], which holds the
    /// claim and the capture's stop cell as a single fact. A `parking_lot` lock
    /// rather than an atomic load: uncontended it costs tens of nanoseconds,
    /// which is nothing at `CameraState` polling rates, and it buys a claim
    /// that cannot disagree with the capture it stands for.
    fn exposure_in_flight(&self) -> bool {
        self.in_flight_capture.lock().is_some()
    }
}

/// One ASCOM Camera device per discovered ASI camera.
#[derive(Clone, derive_more::Debug)]
pub struct ZwoCamera {
    #[debug(skip)]
    handle: Arc<dyn CameraHandle>,
    info: CameraInfo,
    /// The camera's usable download formats, negotiated once at construction —
    /// unlike `svbony-camera`, ASI hands back the full `CameraInfo` (formats
    /// included) at enumeration, so this needs no open camera.
    readout_formats: Vec<ReadoutFormat>,
    unique_id: String,
    name: String,
    description: String,
    state: Arc<DeviceState>,
    /// Which `MaxADU` contract to present (ST3). Service-wide, so it arrives
    /// here rather than through the per-serial `DeviceOverride`.
    max_adu_reporting: MaxAduReporting,
    /// The setup pages, and the device number its page is served at.
    #[debug(skip)]
    pages: Option<(Arc<SetupPages<ZwoCameraDriver>>, u32)>,
}

impl ZwoCamera {
    /// Build a device from an SDK handle, an optional per-serial config
    /// override, and the service-wide `MaxADU` contract. The ASCOM `UniqueID`
    /// is the handle's serial-derived id; `name`/`description` fall back to
    /// SDK-derived defaults.
    ///
    /// `max_adu_reporting` is a parameter rather than a builder step so the
    /// compiler, not a test, guarantees the caller wires it from config.
    pub fn new(
        handle: Arc<dyn CameraHandle>,
        overrides: Option<&DeviceOverride>,
        max_adu_reporting: MaxAduReporting,
    ) -> Self {
        let info = handle.info();
        let unique_id = handle.unique_id();
        let name = overrides
            .and_then(|o| o.name.clone())
            .unwrap_or_else(|| info.name.clone());
        let description = overrides
            .and_then(|o| o.description.clone())
            .unwrap_or_else(|| format!("ZWO ASI camera ({})", info.name));
        let readout_formats = negotiated_formats(&info);
        Self {
            handle,
            info,
            readout_formats,
            unique_id,
            name,
            description,
            state: Arc::new(DeviceState::new()),
            max_adu_reporting,
            pages: None,
        }
    }

    /// Serve its setup page, `/setup/v1/camera/<number>/setup`, through the
    /// shared pages.
    #[must_use]
    pub fn with_setup_pages(
        mut self,
        pages: Arc<SetupPages<ZwoCameraDriver>>,
        number: u32,
    ) -> Self {
        self.pages = Some((pages, number));
        self
    }

    fn ensure_connected(&self) -> ASCOMResult<()> {
        if self.is_connected() {
            Ok(())
        } else {
            Err(ASCOMError::NOT_CONNECTED)
        }
    }

    /// Whether this device holds a session on a camera still on the bus: the
    /// handle is open, and the SDK has not reported the camera removed since
    /// (C6). Answered from the handle's own state, never from the SDK.
    fn is_connected(&self) -> bool {
        self.handle.session() == SessionState::Live
    }

    /// The download format the current `ReadoutMode` selects (RM2). The index is
    /// validated on every write and reset at connect, so the out-of-range arm is
    /// defensive only.
    fn selected_format(&self) -> ASCOMResult<ReadoutFormat> {
        let index = usize::from(self.state.readout_mode.load(Ordering::Acquire));
        self.readout_formats
            .get(index)
            .copied()
            .ok_or_else(|| ASCOMError::invalid_value("readout mode index out of range"))
    }

    /// Bring the device to `connected`: read the handle's session under
    /// [`DeviceState::lifecycle_lock`] and act on it there, so concurrent
    /// requests run one after another, each from what the last left behind.
    ///
    /// A camera that has left the bus is held but not connected (C6): its
    /// handle is still open, and only a disconnect lets it go. Either way a
    /// client asks, that release comes first. `Connected = false` ends there,
    /// and `Connected = true` goes on to a fresh connect rather than taking
    /// the lost session back.
    fn transition(&self, connected: bool) -> ASCOMResult<()> {
        let lifecycle = self.state.lifecycle_lock.lock();
        let outcome = match transition_for(self.handle.session(), connected) {
            ConnectedTransition::Nothing => Ok(()),
            ConnectedTransition::Connect => self.connect(),
            ConnectedTransition::Disconnect => self.disconnect(),
            ConnectedTransition::Release => {
                debug!(camera = %self.unique_id, "releasing a session whose camera left the bus");
                self.disconnect()
            }
            ConnectedTransition::ReleaseThenConnect => {
                debug!(camera = %self.unique_id, "releasing a session whose camera left the bus");
                self.disconnect().and_then(|()| self.connect())
            }
        };
        drop(lifecycle);
        outcome
    }

    fn connect(&self) -> ASCOMResult<()> {
        // `set_connected` runs this under `lifecycle_lock`, having read the
        // session there, so two client requests never both get here. The path
        // would be safe for two anyway: `handle.open()` is check-then-open
        // under the handle's own lock (a redundant open is a no-op), and
        // `open_handshake` only reads SDK state and (re)writes the same
        // locally-cached values — nothing on this path is non-idempotent,
        // unlike svbony-camera's trigger-arm handshake, which must instead
        // gate its handshake on winning the atomic open. The gain and offset
        // are the one exception to "(re)writes": the later of two handshakes
        // leaves them as the first published them, so it cannot replace a
        // set made in between with its older reading (GO4).
        self.handle.open().map_err(|_| ASCOMError::NOT_CONNECTED)?;
        // A failed post-open handshake must leave the device disconnected (C2),
        // not opened-but-unusable, so close before propagating. A camera that
        // left the bus during the handshake fails it too, though the reads
        // that met `CAMERA_REMOVED` may be ones the handshake can do without
        // (the gain and offset): the session is lost by then, and a connect
        // does not hand one out (C6).
        let handshake = self.open_handshake().and_then(|()| {
            if self.handle.is_lost() {
                debug!(camera = %self.unique_id, "camera left the bus during the connect handshake");
                Err(ASCOMError::NOT_CONNECTED)
            } else {
                Ok(())
            }
        });
        if let Err(e) = handshake {
            if let Err(close_err) = self.close_handle() {
                debug!(error = %close_err, "close after a failed connect handshake also failed");
            }
            return Err(e);
        }
        // A reconnect must not surface a previous session's Error / ImageReady /
        // stale frame (C3).
        self.state.reset_exposure_state();
        debug!(camera = %self.unique_id, "camera connected");
        Ok(())
    }

    /// Read and cache the camera's control ranges after `open()`. The exposure
    /// control is required; gain/offset are cached only when present, each with
    /// the value the camera holds (GO1). Also resets the ROI to the full frame
    /// at bin 1.
    fn open_handshake(&self) -> ASCOMResult<()> {
        // Before any SDK call, so a close that lands anywhere in this
        // handshake is one its publish of the gain and offset sees (GO4).
        let epoch = *self.state.controls_epoch.lock();
        // RM3: a camera advertising no raw format has nothing this driver's
        // single-plane ImageArray contract can describe. Fail loudly rather
        // than download a debayered RGB24 frame we would then misreport.
        if self.readout_formats.is_empty() {
            warn!(
                advertised = ?self.info.supported_video_formats,
                "camera advertises no downloadable raw format (Raw16 or Raw8)"
            );
            return Err(ASCOMError::NOT_CONNECTED);
        }

        let caps = self
            .handle
            .control_caps()
            .map_err(|_| ASCOMError::NOT_CONNECTED)?;
        let find = |ct: ControlType| caps.iter().find(|c| c.control_type == ct);

        let exposure = find(ControlType::Exposure).ok_or_else(|| {
            warn!("camera does not advertise an exposure control");
            ASCOMError::NOT_CONNECTED
        })?;
        *self.state.exposure_range_us.lock() = Some((exposure.min, exposure.max));

        // Read before the cell is taken: the SDK call is no part of the
        // publish, which is one store of range and value together (GO4).
        let gain = self.seeded_setting(find(ControlType::Gain), ControlType::Gain, "gain");
        let offset = self.seeded_setting(find(ControlType::Offset), ControlType::Offset, "offset");
        // `CCDTemperature` is reported whenever the sensor-temperature control is
        // present — independent of cooling (an uncooled ASI still reads its sensor
        // temperature). The cooler-setpoint members remain gated on `is_cooler_cam`.
        *self.state.temperature_available.lock() = find(ControlType::Temperature).is_some();

        self.state.bin.store(1, Ordering::Release);
        self.state.readout_mode.store(0, Ordering::Release);
        let (width, height) = self.reported_sensor();
        *self.state.intended_roi.lock() = Some(UnbinnedRoi::full_frame(width, height));
        *self.state.target_temperature.lock() = None;
        self.publish_controls(epoch, gain, offset);
        Ok(())
    }

    /// Publish a handshake's gain and offset (GO4): only if no close has come
    /// since the handshake began at `epoch`, and only into a cell that is
    /// still empty. The first keeps a handshake a disconnect overtook from
    /// filling the cells of a closed camera. The second keeps a handshake
    /// that raced another — two concurrent connects each run one — from
    /// replacing the first one's seed, or a set a client has made since,
    /// with its own older reading.
    fn publish_controls(
        &self,
        epoch: u64,
        gain: Option<ControlSetting>,
        offset: Option<ControlSetting>,
    ) {
        let current = self.state.controls_epoch.lock();
        if *current != epoch {
            debug!(
                camera = %self.unique_id,
                "a close overtook this handshake; its gain and offset are not published"
            );
            return;
        }
        for (cell, setting) in [(&self.state.gain, gain), (&self.state.offset, offset)] {
            let mut slot = cell.lock();
            if slot.is_none() {
                *slot = setting;
            }
        }
        // Held to here: a close between the check and the stores would empty
        // the cells, and these would then fill them.
        drop(current);
    }

    fn disconnect(&self) -> ASCOMResult<()> {
        // An in-flight exposure is cancelled (C3) before the handle closes.
        self.cancel_exposure();
        self.close_handle().map_err(|_| ASCOMError::NOT_CONNECTED)?;
        debug!(camera = %self.unique_id, "camera disconnected");
        Ok(())
    }

    /// Close the handle, first forgetting the gain and offset this session
    /// would arm (GO4). The cells stay empty while the handle is closed, so a
    /// reconnect's handshake — the handle already open, the new session's
    /// cells not yet published — answers for them as a first connect's does,
    /// rather than taking a set against the last session's cell for the
    /// reseed to overwrite. Emptied before the close, never after it: once the
    /// handle is closed a racing connect can open it and publish its own. The
    /// epoch moves in the same section, so a handshake still running from
    /// before this close publishes nothing (see [`Self::publish_controls`]).
    fn close_handle(&self) -> BackendResult<()> {
        let mut epoch = self.state.controls_epoch.lock();
        *epoch = epoch.wrapping_add(1);
        *self.state.gain.lock() = None;
        *self.state.offset.lock() = None;
        drop(epoch);
        self.handle.close()
    }

    /// Cancel any in-flight exposure (abort): bump the generation so the capture
    /// task discards its result, clear `image_ready`/`last_error`, and set that
    /// capture's stop cell so it stops at the SDK and drains. Deliberately does
    /// NOT release the in-flight claim — the capture task takes the cell once
    /// its blocking SDK chain drains, so a new exposure cannot race the
    /// still-running one (the design's "one owner per device").
    fn cancel_exposure(&self) {
        // Atomic with the capture task's commit so an abort can never be
        // overwritten by a just-completing capture. Held across the cell read
        // as well, so the generation bump below and the cell describe the *same*
        // capture: a capture records its result and releases its claim in one
        // critical section under this lock, so while it is held the installed
        // claim cannot change. Without that, the read could hand back a capture
        // that then finishes and is replaced, leaving the bump to discard the
        // successor's frame while the stop goes to a capture that is already
        // gone.
        let _guard = self.state.result_lock.lock();
        // One read answers both "is a capture in flight?" and "what do I
        // signal?", because they are the same fact. No ordering of this against
        // `start_exposure` leaves the device claimed with nothing to stop.
        let stop = self.state.in_flight_capture.lock().clone();
        let Some(stop) = stop else {
            return;
        };
        self.state
            .exposure_generation
            .fetch_add(1, Ordering::AcqRel);
        self.state.image_ready.store(false, Ordering::Release);
        *self.state.last_error.lock() = None;
        // The cell stays installed: the aborted capture still owns the device
        // until it drains, and the drain is what releases the claim.
        stop.request(false);
    }

    /// Reported `CameraXSize`/`CameraYSize` (R4): the sensor extents reduced so
    /// a full frame at every supported bin is a valid ASI ROI.
    ///
    /// Both come from one call, taking the same [`ALIGNMENT`] that validates
    /// ROIs — so a sensor sized for one rule can never be reported while ROIs
    /// are checked against another.
    fn reported_sensor(&self) -> (u32, u32) {
        camera_core::aligned_sensor(
            self.info.max_width,
            self.info.max_height,
            &self.info.supported_bins,
            ALIGNMENT,
        )
    }

    /// Validate the cached ROI against the binned sensor geometry (R2/R3),
    /// returning the [`CaptureRequest`] geometry to push to the SDK.
    fn validated_geometry(&self, bin: u8) -> ASCOMResult<Roi> {
        let roi = (*self.state.intended_roi.lock())
            .ok_or_else(|| ASCOMError::invalid_value("no ROI defined for camera"))?;
        let (sensor_w, sensor_h) = self.reported_sensor();
        // The unbinned region becomes a binned view exactly once, here, so the
        // geometry that is checked is the geometry that is armed.
        let view = roi.binned(bin);
        check_geometry(view, sensor_w, sensor_h, u32::from(bin).max(1))?;
        Ok(view)
    }

    /// The cached ROI as ASCOM's binned members see it, at the bin in force.
    fn binned_roi(&self) -> ASCOMResult<Roi> {
        let roi = (*self.state.intended_roi.lock()).ok_or(ASCOMError::VALUE_NOT_SET)?;
        Ok(roi.binned(self.state.bin.load(Ordering::Acquire)))
    }

    /// Apply `edit` to the cached ROI, told the bin in force.
    ///
    /// The bin is read under the lock the ROI is written under: the client's
    /// value is binned, so the factor it is stored against has to be the one
    /// that was in force when the client set it.
    fn edit_roi(&self, edit: impl FnOnce(UnbinnedRoi, u8) -> UnbinnedRoi) -> ASCOMResult<()> {
        let mut roi = self.state.intended_roi.lock();
        let area = (*roi).ok_or(ASCOMError::INVALID_VALUE)?;
        *roi = Some(edit(area, self.state.bin.load(Ordering::Acquire)));
        drop(roi);
        Ok(())
    }

    /// The setting a connect publishes for `control` (named `what` in the
    /// log): its advertised range, and the value the camera holds now as the
    /// one the first exposure arms (GO1). `None` when the control is not
    /// advertised (GO3), and then the camera is not asked for a value at all.
    ///
    /// A read only — the first exposure re-sends what the camera already
    /// holds, so the connect itself changes nothing (C5). A reading that cannot
    /// be armed (the read failed, it has no `i32` spelling, or it lies outside
    /// the range) leaves the value unset rather than failing the connect: a
    /// client can still set one, and until it does no exposure sends this
    /// control.
    fn seeded_setting(
        &self,
        caps: Option<&ControlCaps>,
        control: ControlType,
        what: &'static str,
    ) -> Option<ControlSetting> {
        let (min, max) = caps.and_then(ascom_range)?;
        let value = match self.handle.control_value(control) {
            Ok(reported) => {
                let armable = i32::try_from(reported)
                    .ok()
                    .filter(|value| (min..=max).contains(value));
                if armable.is_none() {
                    debug!(
                        control = what,
                        reported,
                        min,
                        max,
                        "camera holds no value in range; nothing armed until a client sets one"
                    );
                }
                armable
            }
            Err(e) => {
                debug!(
                    control = what,
                    error = %e,
                    "could not read the camera's value; nothing armed until a client sets one"
                );
                None
            }
        };
        if let Some(value) = value {
            debug!(
                control = what,
                value, "connect seeded the value the next exposure arms"
            );
        }
        Some(ControlSetting { min, max, value })
    }

    /// Run a blocking SDK-seam call off the async executor. The ASI FFI calls
    /// (`control_value`, `set_control_value`, `temperature_celsius`, …) do USB
    /// I/O, so running them directly on a Tokio worker could stall other Alpaca
    /// requests; offload them like the capture and connect paths.
    ///
    /// A failure on a device that is no longer connected answers
    /// `NOT_CONNECTED`, whatever code `f` gave it: a disconnect closed the
    /// camera under the call (C3), or another call found it removed (C6).
    /// That is the disconnect it is, rather than the `INVALID_OPERATION` or
    /// `UNSPECIFIED_ERROR` the call site would spell a failure as. A call
    /// whose own failure is a departure has already said so through
    /// [`sdk_failure`], from its own error. That verdict cannot be lost to a
    /// reconnect clearing the session's mark before this looks. A call that
    /// succeeded answers for itself.
    async fn on_handle<T, F>(&self, f: F) -> ASCOMResult<T>
    where
        F: FnOnce(&dyn CameraHandle) -> ASCOMResult<T> + Send + 'static,
        T: Send + 'static,
    {
        let handle = Arc::clone(&self.handle);
        let outcome = tokio::task::spawn_blocking(move || f(handle.as_ref()))
            .await
            .map_err(|e| ASCOMError::invalid_operation(format!("SDK task failed: {e}")))?;
        match outcome {
            Err(e) if !self.is_connected() => {
                debug!(
                    camera = %self.unique_id,
                    error = %e,
                    "SDK call failed on a camera that is closed or has left the bus"
                );
                Err(ASCOMError::NOT_CONNECTED)
            }
            outcome => outcome,
        }
    }
}

/// What a `Connected = requested` write has to do from `session`: the rule
/// svbony-camera and zwo-focuser share (`rusty-photon-driver`), fed this
/// handle's session. A lost session (C6) always has something to do, its
/// release.
const fn transition_for(session: SessionState, requested: bool) -> ConnectedTransition {
    connected_transition(
        requested,
        !matches!(session, SessionState::Closed),
        matches!(session, SessionState::Lost),
    )
}

/// What a failed SDK call answers a client: `NOT_CONNECTED` when the failure
/// is a departure — the SDK's own `CAMERA_REMOVED`, or one the handle's
/// presence check found to mean the camera has left the bus (C6) — and the
/// call site's own `otherwise` for any other failure. Decided from the call's
/// own error, never from the session's mark, which a reconnect may have
/// cleared by the time [`ZwoCamera::on_handle`] looks.
fn sdk_failure(e: &BackendError, otherwise: ASCOMError) -> ASCOMError {
    if e.is_departed() {
        ASCOMError::NOT_CONNECTED
    } else {
        otherwise
    }
}

/// Log a cooler command the driver sent the SDK, and the SDK's answer, at
/// `debug` (K5), so a log shows whether a running cooler is the driver's.
fn log_cooler_command(camera: &str, control: ControlType, value: i64, sent: &BackendResult<()>) {
    match sent {
        Ok(()) => debug!(camera = %camera, ?control, value, "cooler command sent"),
        Err(e) => debug!(camera = %camera, ?control, value, error = %e, "cooler command failed"),
    }
}

/// Geometry validation (R2/R3), as the ASCOM error a client sees.
///
/// The rules, their order, and the message text all live in
/// `rusty-photon-camera-core`, shared with `qhy-camera` and `svbony-camera`,
/// as does the ASCOM code it becomes. What this driver contributes is the ASI
/// [`ALIGNMENT`] rule.
fn check_geometry(roi: Roi, sensor_w: u32, sensor_h: u32, bin: u32) -> ASCOMResult<()> {
    Ok(camera_core::check(roi, sensor_w, sensor_h, bin, ALIGNMENT)?)
}

/// A control's range as ASCOM must describe it, or `None` when the driver
/// reports bounds outside `i32`.
///
/// ASCOM's `Gain`/`GainMin`/`GainMax` (and the offset trio) are `i32` while the
/// ASI SDK reports control caps as `long`. Converting here rather than at each
/// read asks the "does it fit?" question once, at the handshake, where leaving
/// the control unadvertised is a meaningful answer — a clamped bound would
/// advertise a maximum the camera then rejects.
fn ascom_range(caps: &ControlCaps) -> Option<(i32, i32)> {
    Some((i32::try_from(caps.min).ok()?, i32::try_from(caps.max).ok()?))
}

/// What `Gain`/`Offset` report (GO1): the value the next exposure arms, from
/// the cache alone. `what` names the control in the message and `member` the
/// ASCOM property a client sets to give it one.
fn cached_value(
    cell: &Mutex<Option<ControlSetting>>,
    what: &str,
    member: &str,
) -> ASCOMResult<i32> {
    let setting = (*cell.lock()).ok_or(ASCOMError::NOT_IMPLEMENTED)?;
    setting.value.ok_or_else(|| {
        ASCOMError::invalid_operation(format!(
            "the camera reported no {what} in [{}, {}]; set {member} to choose one",
            setting.min, setting.max
        ))
    })
}

/// Check `value` against the cached range and store it as the one the next
/// exposure arms (GO2) — one critical section on the cell the handshake
/// publishes the range under, so the range checked is the range stored beside.
/// Nothing reaches the camera here: `StartExposure` sends it.
fn store_setting(cell: &Mutex<Option<ControlSetting>>, what: &str, value: i32) -> ASCOMResult<()> {
    let mut slot = cell.lock();
    let setting = slot.as_mut().ok_or(ASCOMError::NOT_IMPLEMENTED)?;
    if !(setting.min..=setting.max).contains(&value) {
        return Err(ASCOMError::invalid_value(format!(
            "{what} {value} outside [{}, {}]",
            setting.min, setting.max
        )));
    }
    setting.value = Some(value);
    drop(slot);
    debug!(control = what, value, "cached for the next exposure to arm");
    Ok(())
}

/// `MaxADU` for a frame delivered in `image_type` from a `bit_depth`-bit ADC.
///
/// Under [`MaxAduReporting::SensorCeiling`] (the default) this is a
/// **saturation threshold chosen to be reachable**, not an exact upper bound on
/// the pixel values. *In the shifted branch* — a sub-16-bit depth in Raw16,
/// where the margin applies — a sensor that reaches its top ADC code delivers
/// pixels one quantization step above it. Every other branch returns its own
/// container's maximum, which nothing delivered in that container can exceed:
/// `u16::MAX` for the remaining Raw16 depths, and `u8::MAX` for Raw8.
///
/// [`MaxAduReporting::ZwoDriver`] reports that container maximum in
/// every Raw16 branch instead, matching ZWO's own ASCOM driver for clients
/// written against it — at the cost of the detection described below. The two
/// modes differ only in the shifted branch; everywhere else they already agree.
///
/// "Reachable" is a design intent, not a guarantee: a sensor clipping *two* or
/// more counts short would still never satisfy `pixel >= MaxADU`, and no
/// formula over `BitDepth` can rule that out on a model nobody has measured.
/// See the margin discussion below for why the trade is deliberate.
///
/// **Not `2^BitDepth - 1`.** ASI packs sub-16-bit ADC data into the Raw16
/// container by *left-shifting* it, so the ceiling belongs to the container,
/// not the ADC. Measured on a physical 12-bit ASI120MC-S: every
/// pixel's low 4 bits are zero and a saturated full frame tops out at exactly
/// `4095 << 4 = 65520` — sixteen times the 4095 that `2^BitDepth - 1` gives, so
/// a client normalising by that would mis-scale everything above 1/16 of range.
/// (`svbony-camera` reached the same conclusion on its SV605CC, by rescale
/// rather than shift; ST3 there.)
///
/// **Nor is it the shifted full scale.** A sensor need not reach its top ADC
/// code: a physical 14-bit ASI178MM clips at `16382 << 2 = 65528`, one count
/// short of the `16383 << 2 = 65532` the shift alone predicts, at every gain
/// and bin. ASCOM defines this property as the maximum value the camera *can
/// produce*, and a client that tests saturation as `pixel >= MaxADU` finds
/// no saturated pixel under an unreachable ceiling: reporting one
/// does not merely round badly, it can make saturation undetectable, which is
/// the whole point of the property for autofocus star selection and
/// flat-panel exposure targeting.
///
/// So the shifted branch reports one quantization step below full scale. The
/// shortfall is per-model — of three cameras driven to saturation, the
/// ASI178MM stops at `16382 << 2` and the ASI1600MM-Cool at `4094 << 4`, while
/// the ASI120MC-S does reach `4095 << 4`, so two identical-depth sensors
/// disagree and no formula over `BitDepth` is exact on all of them.
///
/// The margin is the measured ceiling on the two that clip. On the one that
/// does not, it calls pixels one ADC LSB early saturated: measured at 3 pixels
/// in a 1,228,800-pixel frame, against 6,095 correctly flagged. Either error
/// is *below the sensor's own resolution*, since a shifted container cannot
/// represent anything finer — but without the margin the other two report zero
/// saturated pixels on a fully saturated frame. That asymmetry is the
/// justification: understating costs a fraction of one code, overstating costs
/// the entire capability.
///
/// The margin is spent only where the shift creates it, for two distinct
/// reasons. A 16-bit ADC fills the container, so there is no shift to step
/// down from. An unknown (0) or degenerate (1) depth says nothing about the
/// packing at all, so there is no step size to step down by — and at depth 1
/// the formula would yield 0, which would make any client normalising by
/// `MaxADU` divide by zero. All of them report the container's own ceiling.
/// Raw8 delivers 8-bit data whatever the ADC is and was measured reaching
/// exactly 255 on every camera tried, so it takes no margin either.
fn max_adu_for(image_type: ImageType, bit_depth: u32, reporting: MaxAduReporting) -> u32 {
    let container_full_scale = u32::from(u16::MAX);
    match image_type {
        ImageType::Raw8 | ImageType::Y8 => u32::from(u8::MAX),
        // The compatibility contract: the container's own maximum, which is
        // what ZWO's own ASCOM driver reports. Deliberately ahead of the
        // depth arms below — it is the whole point of the mode that it
        // overrides the shift, and the arms it does not reach already agree
        // with it.
        _ if reporting == MaxAduReporting::ZwoDriver => container_full_scale,
        // No margin, for two different reasons: a depth that already fills the
        // container has no shift and so no slack to spend, while an unknown (0)
        // or degenerate (1) depth says nothing about the packing at all — there
        // is no step size to step down by.
        _ if bit_depth <= 1 || bit_depth >= 16 => container_full_scale,
        // Reached only for `bit_depth` in 2..=15 (the arm above), where every
        // step below is exact: `1 << 15` fits, `- 2` cannot underflow from 4 or
        // more, and the final shift is by at most 14. The saturating spellings
        // are therefore identical here, not a clamp that changes the answer —
        // and this is a per-query call, not a per-pixel one.
        _ => 1u32
            .checked_shl(bit_depth)
            .unwrap_or(container_full_scale)
            .saturating_sub(2)
            .checked_shl(16u32.saturating_sub(bit_depth))
            .unwrap_or(container_full_scale),
    }
}

/// Bayer pattern → ASCOM `BayerOffsetX/Y`.
///
/// `ASI_BAYER_RG` and friends abbreviate the quad to its first row, so the
/// vendor spelling is all this maps; where the red photosite then sits is the
/// shared crate's rule.
const fn bayer_offsets(pattern: BayerPattern) -> (u8, u8) {
    match pattern {
        BayerPattern::Rg => camera_core::BayerPattern::Rggb,
        BayerPattern::Bg => camera_core::BayerPattern::Bggr,
        BayerPattern::Gr => camera_core::BayerPattern::Grbg,
        BayerPattern::Gb => camera_core::BayerPattern::Gbrg,
    }
    .offsets()
}

/// One ST4 guide pulse in flight: the id its `PulseGuide` gave it, which says
/// whether a stop is still its own, and its deadline.
#[derive(Debug, Clone, Copy)]
struct Pulse {
    id: u64,
    until: SystemTime,
}

/// The ST4 guide pulse in flight in each direction; `None` where none is.
#[derive(Debug, Clone, Copy)]
struct Pulses {
    north: Option<Pulse>,
    south: Option<Pulse>,
    east: Option<Pulse>,
    west: Option<Pulse>,
}

impl Pulses {
    const NONE: Self = Self {
        north: None,
        south: None,
        east: None,
        west: None,
    };

    /// The pulse in `direction`.
    const fn slot(&mut self, direction: zwo_rs::GuideDirection) -> &mut Option<Pulse> {
        match direction {
            zwo_rs::GuideDirection::North => &mut self.north,
            zwo_rs::GuideDirection::South => &mut self.south,
            zwo_rs::GuideDirection::East => &mut self.east,
            zwo_rs::GuideDirection::West => &mut self.west,
        }
    }

    /// Whether a pulse in any direction runs until after `now`.
    fn guiding_at(&self, now: SystemTime) -> bool {
        [self.north, self.south, self.east, self.west]
            .iter()
            .flatten()
            .any(|pulse| now < pulse.until)
    }
}

/// Map an ASCOM guide direction onto the `zwo-rs` one.
const fn guide_direction(direction: GuideDirection) -> zwo_rs::GuideDirection {
    match direction {
        GuideDirection::North => zwo_rs::GuideDirection::North,
        GuideDirection::South => zwo_rs::GuideDirection::South,
        GuideDirection::East => zwo_rs::GuideDirection::East,
        GuideDirection::West => zwo_rs::GuideDirection::West,
    }
}

/// Convert a single-plane frame into an ASCOM `ImageArray` with `[x][y]` axis
/// order (ASCOM stores width-major), unpacking per the format the frame was
/// downloaded in (RM2). Only the raw formats [`READOUT_FORMATS`] can select are
/// convertible; anything else is a caller error, reported rather than
/// mis-unpacked.
///
/// The unpack itself is `rusty-photon-camera-core`'s, shared with
/// `qhy-camera` and `svbony-camera`; this driver's share is the format→depth
/// decision above and the format name in the message.
fn to_image_array(
    bytes: Vec<u8>,
    width: u32,
    height: u32,
    image_type: ImageType,
) -> Result<ImageArray, String> {
    let depth = match image_type {
        ImageType::Raw8 => PixelDepth::Eight,
        ImageType::Raw16 => PixelDepth::Sixteen,
        other => return Err(format!("unsupported download format {other:?}")),
    };
    camera_core::to_image_array(bytes, width, height, depth)
        .map_err(|error| format!("{image_type:?} {error}"))
}

/// The detached capture task: runs the blocking single-frame SDK chain *and* the
/// CPU-heavy frame transform on `spawn_blocking`, then stores the image (or
/// records a failure as the `Error` state) — unless a newer generation has
/// superseded it.
///
/// Both the SDK download and [`to_image_array`] run inside the one
/// `spawn_blocking` closure on purpose. A full-frame transform is a ~26-megapixel
/// `u16`→`i32` widen+transpose; in an unoptimised (debug/CI) build that is several
/// hundred milliseconds. Running it inline on a Tokio worker — and worse, while
/// holding `result_lock` — pins a worker thread (and contends `cancel_exposure`,
/// which also takes `result_lock`). Offloading it — exactly as the SDK seam calls
/// are (see [`ZwoCamera::on_handle`]) — keeps every Tokio worker free for HTTP,
/// and `result_lock` is then held only for the cheap commit below.
async fn run_exposure(
    handle: Arc<dyn CameraHandle>,
    state: Arc<DeviceState>,
    generation: u64,
    request: CaptureRequest,
) {
    let blocking_handle = Arc::clone(&handle);
    let (width, height, image_type) = (request.width, request.height, request.image_type);
    let stop = Arc::clone(&request.stop);
    let result = tokio::task::spawn_blocking(move || {
        blocking_handle
            .capture(request)
            .map(|frame| frame.map(|bytes| to_image_array(bytes, width, height, image_type)))
    })
    .await;

    {
        // Record the outcome and give the device back in ONE critical section,
        // so this "check the generation + record + release" is atomic against
        // `cancel_exposure`'s "read the claim + bump the generation". Split
        // apart — the release taken outside this lock — an abort can read this
        // capture's claim, watch the capture release it and a successor take
        // the device, and only then bump: its stop goes to a capture that has
        // already finished, so the successor is never aborted, and the bump
        // discards the successor's frame with no error recorded, leaving a
        // client polling `ImageReady` for an image that will never arrive.
        //
        // No await is held across the lock (the blocking await is above), and
        // only the cheap commit runs here — the transform already happened
        // off-thread.
        let _guard = state.result_lock.lock();
        if state.exposure_generation.load(Ordering::Acquire) == generation {
            match result {
                Ok(Ok(Some(Ok(array)))) => {
                    *state.last_image.lock() = Some(array);
                    *state.last_error.lock() = None;
                    state.image_ready.store(true, Ordering::Release);
                }
                Ok(Ok(Some(Err(e)))) => {
                    warn!(error = %e, "failed to transform captured image");
                    *state.last_image.lock() = None;
                    *state.last_error.lock() = Some(format!("image transform failed: {e}"));
                }
                // Aborted: discard the frame, leave no Error state (E7).
                Ok(Ok(None)) => {}
                Ok(Err(e)) => {
                    warn!(error = %e, "mid-exposure SDK error");
                    *state.last_error.lock() = Some(e.to_string());
                }
                Err(join_err) => {
                    warn!(error = %join_err, "exposure task panicked");
                    *state.last_error.lock() = Some(format!("exposure task failed: {join_err}"));
                }
            }
        }
        // Release the device only if this capture still owns it — taking the
        // cell *is* the release. A reconnect (`reset_exposure_state`) hands
        // ownership on while a superseded capture is still draining, so taking
        // it unconditionally here would declare a *newer*, genuinely running
        // exposure finished — letting a third one start alongside it.
        let mut slot = state.in_flight_capture.lock();
        if slot
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &stop))
        {
            *slot = None;
        }
    }
}

#[async_trait::async_trait]
impl Device for ZwoCamera {
    fn static_name(&self) -> &str {
        &self.name
    }

    fn unique_id(&self) -> &str {
        &self.unique_id
    }

    /// `false` for a session whose camera the SDK has reported removed, though
    /// its handle is still open (C6).
    async fn connected(&self) -> ASCOMResult<bool> {
        Ok(self.is_connected())
    }

    async fn set_connected(&self, connected: bool) -> ASCOMResult<()> {
        // A request that would change nothing returns here, without the
        // lifecycle lock: `session()` is one reading, so the answer is one
        // any request still in flight could have left too.
        if transition_for(self.handle.session(), connected) == ConnectedTransition::Nothing {
            return Ok(());
        }
        // `connect`/`disconnect` do blocking SDK I/O — `ASIOpenCamera` enumerates
        // over USB and the handshake reads `control_caps` — so offload them off
        // the executor (ZwoCamera is cheap to clone: it is `Arc`-backed).
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.transition(connected))
            .await
            .map_err(|e| ASCOMError::invalid_operation(format!("connect task failed: {e}")))?
    }

    async fn description(&self) -> ASCOMResult<String> {
        Ok(self.description.clone())
    }

    async fn driver_info(&self) -> ASCOMResult<String> {
        Ok(DRIVER_INFO.to_string())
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
impl Camera for ZwoCamera {
    // --- geometry ---------------------------------------------------------------

    async fn camera_x_size(&self) -> ASCOMResult<u32> {
        self.ensure_connected()?;
        let (width, _) = self.reported_sensor();
        Ok(width)
    }

    async fn camera_y_size(&self) -> ASCOMResult<u32> {
        self.ensure_connected()?;
        let (_, height) = self.reported_sensor();
        Ok(height)
    }

    async fn pixel_size_x(&self) -> ASCOMResult<f64> {
        self.ensure_connected()?;
        Ok(self.info.pixel_size_um)
    }

    async fn pixel_size_y(&self) -> ASCOMResult<f64> {
        // ASI exposes a single pixel size, so X == Y trivially.
        self.ensure_connected()?;
        Ok(self.info.pixel_size_um)
    }

    async fn max_adu(&self) -> ASCOMResult<u32> {
        // ST3/RM2: the ceiling belongs to the delivered format, so it tracks
        // the selected readout mode as well as the ADC depth.
        self.ensure_connected()?;
        Ok(max_adu_for(
            self.selected_format()?.image_type,
            self.info.bit_depth,
            self.max_adu_reporting,
        ))
    }

    async fn electrons_per_adu(&self) -> ASCOMResult<f64> {
        // A ZWO win: a real native value, not the NOT_IMPLEMENTED placeholder.
        // Read live, never from the cached `CameraInfo`: the SDK scales this
        // field by the gain register, so a snapshot would freeze the value at
        // whatever gain the camera held at enumeration (ST2). The register is
        // the gain the last exposure armed — a `Gain` set since reaches it
        // with the next `StartExposure` (GO2), and this follows from there.
        // The field is a C `float`: report the decimal it stands for (4.96),
        // not its binary value (4.960000038146973).
        self.ensure_connected()?;
        self.on_handle(|h| {
            h.electrons_per_adu()
                .map(rusty_photon_driver::sdk_float::to_f64)
                .map_err(|e| sdk_failure(&e, ASCOMError::INVALID_OPERATION))
        })
        .await
    }

    async fn sensor_name(&self) -> ASCOMResult<String> {
        self.ensure_connected()?;
        Ok(self.info.name.clone())
    }

    // --- binning ----------------------------------------------------------------

    async fn bin_x(&self) -> ASCOMResult<u8> {
        self.ensure_connected()?;
        Ok(self.state.bin.load(Ordering::Acquire))
    }

    async fn bin_y(&self) -> ASCOMResult<u8> {
        self.bin_x().await
    }

    async fn set_bin_x(&self, bin_x: u8) -> ASCOMResult<()> {
        self.ensure_connected()?;
        if !self.info.supported_bins.contains(&u32::from(bin_x)) {
            return Err(ASCOMError::invalid_value(format!(
                "bin {bin_x} is not a supported binning mode"
            )));
        }
        // The bin and the sub-frame derived at it are one fact (B3), and
        // `start_exposure` reads them as one. Under `frame_setup_lock` they move
        // together or not at all, so an exposure can never arm a view taken at a
        // bin the client has already left. Nothing here reaches
        // the SDK — the bin is pushed at arm time, from the capture request — so
        // a bin change during a capture is *pinned*, not refused: it describes
        // the next frame, which a client may legitimately set up while this one
        // downloads.
        let _setup_guard = self.state.frame_setup_lock.lock();
        let old = self.state.bin.load(Ordering::Acquire);
        if old == bin_x {
            return Ok(());
        }
        // Nothing to rewrite: the ROI is held in unbinned pixels (B3), and the
        // bin stored below is only the divisor its binned view is read through.
        //
        // The store still takes the ROI lock, because `edit_roi` reads the bin
        // under it: a setter that read the old bin and had not yet written its
        // multiplied value would otherwise land that value against a bin the
        // client never set it at. `qhy-camera` gets the same serialization from
        // its `commit_guard`, which both paths already hold.
        let roi = self.state.intended_roi.lock();
        self.state.bin.store(bin_x, Ordering::Release);
        drop(roi);
        Ok(())
    }

    async fn set_bin_y(&self, bin_y: u8) -> ASCOMResult<()> {
        self.set_bin_x(bin_y).await
    }

    async fn max_bin_x(&self) -> ASCOMResult<u8> {
        self.ensure_connected()?;
        self.info
            .supported_bins
            .iter()
            .copied()
            .max()
            .and_then(|m| u8::try_from(m).ok())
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
        self.ensure_connected()?;
        self.edit_roi(|area, bin| UnbinnedRoi {
            width: unbinned(num_x, bin),
            ..area
        })
    }

    async fn set_num_y(&self, num_y: u32) -> ASCOMResult<()> {
        self.ensure_connected()?;
        self.edit_roi(|area, bin| UnbinnedRoi {
            height: unbinned(num_y, bin),
            ..area
        })
    }

    async fn set_start_x(&self, start_x: u32) -> ASCOMResult<()> {
        self.ensure_connected()?;
        self.edit_roi(|area, bin| UnbinnedRoi {
            start_x: unbinned(start_x, bin),
            ..area
        })
    }

    async fn set_start_y(&self, start_y: u32) -> ASCOMResult<()> {
        self.ensure_connected()?;
        self.edit_roi(|area, bin| UnbinnedRoi {
            start_y: unbinned(start_y, bin),
            ..area
        })
    }

    // --- exposure range ---------------------------------------------------------

    async fn exposure_min(&self) -> ASCOMResult<Duration> {
        self.ensure_connected()?;
        let (min, _) = (*self.state.exposure_range_us.lock()).ok_or(ASCOMError::INVALID_VALUE)?;
        Ok(Duration::from_micros(min.max(0).cast_unsigned()))
    }

    async fn exposure_max(&self) -> ASCOMResult<Duration> {
        self.ensure_connected()?;
        let (_, max) = (*self.state.exposure_range_us.lock()).ok_or(ASCOMError::INVALID_VALUE)?;
        Ok(Duration::from_micros(max.max(0).cast_unsigned()))
    }

    async fn exposure_resolution(&self) -> ASCOMResult<Duration> {
        self.ensure_connected()?;
        Ok(EXPOSURE_RESOLUTION)
    }

    // --- gain / offset ----------------------------------------------------------

    // Cached, not read from or written to the camera: the next exposure arms
    // whatever these report (GO1/GO2), so none of them waits out an
    // integration or is refused as busy. Like every member they still pass
    // `ensure_connected`, whose `session()` read takes the camera lock a capture
    // holds through its arm and its readout.

    async fn gain(&self) -> ASCOMResult<i32> {
        self.ensure_connected()?;
        cached_value(&self.state.gain, "gain", "Gain")
    }

    async fn gain_min(&self) -> ASCOMResult<i32> {
        self.ensure_connected()?;
        (*self.state.gain.lock())
            .map(|setting| setting.min)
            .ok_or(ASCOMError::NOT_IMPLEMENTED)
    }

    async fn gain_max(&self) -> ASCOMResult<i32> {
        self.ensure_connected()?;
        (*self.state.gain.lock())
            .map(|setting| setting.max)
            .ok_or(ASCOMError::NOT_IMPLEMENTED)
    }

    async fn set_gain(&self, gain: i32) -> ASCOMResult<()> {
        self.ensure_connected()?;
        store_setting(&self.state.gain, "gain", gain)
    }

    async fn offset(&self) -> ASCOMResult<i32> {
        self.ensure_connected()?;
        cached_value(&self.state.offset, "offset", "Offset")
    }

    async fn offset_min(&self) -> ASCOMResult<i32> {
        self.ensure_connected()?;
        (*self.state.offset.lock())
            .map(|setting| setting.min)
            .ok_or(ASCOMError::NOT_IMPLEMENTED)
    }

    async fn offset_max(&self) -> ASCOMResult<i32> {
        self.ensure_connected()?;
        (*self.state.offset.lock())
            .map(|setting| setting.max)
            .ok_or(ASCOMError::NOT_IMPLEMENTED)
    }

    async fn set_offset(&self, offset: i32) -> ASCOMResult<()> {
        self.ensure_connected()?;
        store_setting(&self.state.offset, "offset", offset)
    }

    // --- readout modes ----------------------------------------------------------

    async fn readout_mode(&self) -> ASCOMResult<usize> {
        self.ensure_connected()?;
        Ok(usize::from(self.state.readout_mode.load(Ordering::Acquire)))
    }

    async fn readout_modes(&self) -> ASCOMResult<Vec<String>> {
        // RM1: the camera's own download formats, negotiated at construction.
        self.ensure_connected()?;
        Ok(self
            .readout_formats
            .iter()
            .map(|f| f.name.to_string())
            .collect())
    }

    async fn set_readout_mode(&self, readout_mode: usize) -> ASCOMResult<()> {
        self.ensure_connected()?;
        // The mode selects the download format *and* the MaxADU describing it
        // (RM2), and an in-flight capture already carries the format it was
        // started with — so switching mid-exposure could only produce a frame
        // and a MaxADU that disagree. Validating and storing under
        // `frame_setup_lock` makes that exclusion hold against a
        // concurrently-starting exposure too, not just an already-running one.
        let _guard = self.state.frame_setup_lock.lock();
        let available = self.readout_formats.len();
        if readout_mode >= available {
            return Err(ASCOMError::invalid_value(format!(
                "readout mode {readout_mode} out of range (0..{available})"
            )));
        }
        if self.state.exposure_in_flight() {
            return Err(ASCOMError::invalid_operation(
                "cannot change the readout mode while an exposure is in flight",
            ));
        }
        // Lock order: `frame_setup_lock` (held) then `in_flight_capture` (taken
        // and released by the claim read above) — the same direction
        // `start_exposure` takes them.
        //
        // Bounded by the `available` check above, which is itself a `usize`
        // length, so this narrowing has an answer for every index that got here.
        self.state.readout_mode.store(
            u8::try_from(readout_mode).unwrap_or(u8::MAX),
            Ordering::Release,
        );
        Ok(())
    }

    // --- sensor type / bayer ----------------------------------------------------

    async fn sensor_type(&self) -> ASCOMResult<SensorType> {
        self.ensure_connected()?;
        Ok(if self.info.is_color {
            SensorType::RGGB
        } else {
            SensorType::Monochrome
        })
    }

    async fn bayer_offset_x(&self) -> ASCOMResult<u8> {
        self.ensure_connected()?;
        if !self.info.is_color {
            return Err(ASCOMError::NOT_IMPLEMENTED);
        }
        Ok(bayer_offsets(self.info.bayer_pattern).0)
    }

    async fn bayer_offset_y(&self) -> ASCOMResult<u8> {
        self.ensure_connected()?;
        if !self.info.is_color {
            return Err(ASCOMError::NOT_IMPLEMENTED);
        }
        Ok(bayer_offsets(self.info.bayer_pattern).1)
    }

    // --- cooling ----------------------------------------------------------------

    /// E12: `info` is cached at enumeration, so it outlives a disconnect — and
    /// outlives the camera being unplugged and another model plugged into the
    /// same port. Answering from it while disconnected describes hardware that
    /// may no longer be there, indistinguishably from a live answer.
    async fn can_set_ccd_temperature(&self) -> ASCOMResult<bool> {
        self.ensure_connected()?;
        Ok(self.info.is_cooler_cam)
    }

    async fn can_get_cooler_power(&self) -> ASCOMResult<bool> {
        self.ensure_connected()?;
        Ok(self.info.is_cooler_cam)
    }

    async fn ccd_temperature(&self) -> ASCOMResult<f64> {
        self.ensure_connected()?;
        // Decoupled from cooling: report the sensor temperature whenever the
        // camera advertises the `ASI_TEMPERATURE` control (cached at the open
        // handshake), cooled or not. A camera without it is genuinely
        // `NOT_IMPLEMENTED`.
        if !*self.state.temperature_available.lock() {
            return Err(ASCOMError::NOT_IMPLEMENTED);
        }
        self.on_handle(|h| {
            h.temperature_celsius().map_err(|e| {
                sdk_failure(
                    &e,
                    ASCOMError::new(UNSPECIFIED_ERROR, "failed to read sensor temperature"),
                )
            })
        })
        .await
    }

    async fn set_ccd_temperature(&self) -> ASCOMResult<f64> {
        self.ensure_connected()?;
        if !self.info.is_cooler_cam {
            return Err(ASCOMError::NOT_IMPLEMENTED);
        }
        let stored_target = *self.state.target_temperature.lock();
        if let Some(target) = stored_target {
            return Ok(target);
        }
        self.on_handle(|h| {
            let raw = h
                .control_value(ControlType::TargetTemp)
                .map_err(|e| sdk_failure(&e, ASCOMError::INVALID_VALUE))?;
            // A temperature outside `i32` is not a temperature; say so rather
            // than widen it lossily.
            i32::try_from(raw).map(f64::from).map_err(|_| {
                ASCOMError::invalid_value(format!("camera reported target temperature {raw}"))
            })
        })
        .await
    }

    async fn set_set_ccd_temperature(&self, set_ccd_temperature: f64) -> ASCOMResult<()> {
        self.ensure_connected()?;
        if !self.info.is_cooler_cam {
            return Err(ASCOMError::NOT_IMPLEMENTED);
        }
        if !(-273.15..=80.0).contains(&set_ccd_temperature) {
            return Err(ASCOMError::invalid_value(format!(
                "target temperature {set_ccd_temperature} outside [-273.15, 80]"
            )));
        }
        // Validated to [-273.15, 80] immediately above, so the rounded value is
        // in [-273, 80] — a range `i64` holds with room to spare. No
        // `TryFrom<f64>` exists to spell that, and a fallible form would add an
        // arm the check above already makes unreachable.
        #[expect(
            clippy::as_conversions,
            clippy::cast_possible_truncation,
            reason = "bounded by the range check above; no TryFrom<f64> for i64 exists"
        )]
        let raw = set_ccd_temperature.round() as i64;
        let camera = self.unique_id.clone();
        self.on_handle(move |h| {
            let sent = h.set_control_value(ControlType::TargetTemp, raw);
            log_cooler_command(&camera, ControlType::TargetTemp, raw, &sent);
            sent.map_err(|e| {
                sdk_failure(
                    &e,
                    ASCOMError::invalid_operation("failed to set target temperature"),
                )
            })
        })
        .await?;
        *self.state.target_temperature.lock() = Some(set_ccd_temperature);
        Ok(())
    }

    async fn cooler_on(&self) -> ASCOMResult<bool> {
        self.ensure_connected()?;
        if !self.info.is_cooler_cam {
            return Err(ASCOMError::NOT_IMPLEMENTED);
        }
        self.on_handle(|h| {
            h.control_value(ControlType::CoolerOn)
                .map(|v| v != 0)
                .map_err(|e| sdk_failure(&e, ASCOMError::INVALID_VALUE))
        })
        .await
    }

    async fn set_cooler_on(&self, cooler_on: bool) -> ASCOMResult<()> {
        self.ensure_connected()?;
        if !self.info.is_cooler_cam {
            return Err(ASCOMError::NOT_IMPLEMENTED);
        }
        let camera = self.unique_id.clone();
        self.on_handle(move |h| {
            let value = i64::from(cooler_on);
            let sent = h.set_control_value(ControlType::CoolerOn, value);
            log_cooler_command(&camera, ControlType::CoolerOn, value, &sent);
            sent.map_err(|e| {
                sdk_failure(
                    &e,
                    ASCOMError::invalid_operation("failed to set cooler state"),
                )
            })
        })
        .await
    }

    async fn cooler_power(&self) -> ASCOMResult<f64> {
        self.ensure_connected()?;
        if !self.info.is_cooler_cam {
            return Err(ASCOMError::NOT_IMPLEMENTED);
        }
        self.on_handle(|h| {
            let raw = h
                .control_value(ControlType::CoolerPowerPerc)
                .map_err(|e| sdk_failure(&e, ASCOMError::INVALID_VALUE))?;
            i32::try_from(raw).map(f64::from).map_err(|_| {
                ASCOMError::invalid_value(format!("camera reported cooler power {raw}"))
            })
        })
        .await
    }

    // --- shutter / capability flags ---------------------------------------------

    async fn has_shutter(&self) -> ASCOMResult<bool> {
        // ASI sensors are shutterless; darks/bias differ only in client metadata.
        // Read from the cached `info`, so it takes the check (E12).
        self.ensure_connected()?;
        Ok(self.info.has_mechanical_shutter)
    }

    /// E12: both are promises about what the driver can do *to a device*, and
    /// while disconnected there is none — `AbortExposure` and `StopExposure`
    /// themselves refuse, so answering would contradict them.
    async fn can_abort_exposure(&self) -> ASCOMResult<bool> {
        self.ensure_connected()?;
        Ok(true)
    }

    async fn can_stop_exposure(&self) -> ASCOMResult<bool> {
        // ASIStopExposure is a graceful, data-preserving stop (a ZWO win).
        self.ensure_connected()?;
        Ok(true)
    }

    async fn can_pulse_guide(&self) -> ASCOMResult<bool> {
        self.ensure_connected()?;
        Ok(self.info.has_st4_port)
    }

    /// A disconnect leaves the pulses this reads in place: a pulse's own stop
    /// clears it, and `reset_exposure_state`, at the *start of a connect*, clears
    /// them all. So without the check a pulse issued shortly before a
    /// disconnect reports `IsPulseGuiding = true` on a camera nobody is
    /// connected to, until its deadline. Session state, answered only for a
    /// running session, exactly as E11's members are.
    async fn is_pulse_guiding(&self) -> ASCOMResult<bool> {
        // Asynchronous: `pulse_guide` returns immediately and records each
        // direction's deadline; a pulse is in progress until it passes (PG2).
        self.ensure_connected()?;
        Ok(self.state.pulses.lock().guiding_at(SystemTime::now()))
    }

    // --- exposure state ---------------------------------------------------------

    /// The exposure state is a *session's* state, and this is the first of the
    /// five members that report it (E11). Each takes the connected check for the
    /// same reason: the state is cleared at the start of a connect (C3) and
    /// nowhere else — a disconnect clears it only when it found a capture to
    /// cancel — so answering it while disconnected answers from the session that
    /// has ended. The capability members beside them take the check for a
    /// related reason (E12): `CanAbortExposure`, `CanStopExposure` and the ones
    /// reading the cached `info` describe a device, and a driver holding none
    /// cannot describe one. Only `CanAsymmetricBin`, which this driver never
    /// implements, answers throughout.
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
    /// beside a frame that refuses (E11).
    async fn image_ready(&self) -> ASCOMResult<bool> {
        self.ensure_connected()?;
        Ok(self.state.image_ready.load(Ordering::Acquire) && !self.state.exposure_in_flight())
    }

    async fn percent_completed(&self) -> ASCOMResult<u8> {
        // E11: every branch below answers from cached state, so nothing
        // further down would refuse a disconnected device.
        self.ensure_connected()?;
        if !self.state.exposure_in_flight() {
            // Idle: 100 once ready, 0 in the Error state.
            return Ok(if self.state.last_error.lock().is_some() {
                0
            } else {
                100
            });
        }
        let start = *self.state.last_exposure_start_time.lock();
        let duration = *self.state.last_exposure_duration.lock();
        let (Some(start), Some(duration)) = (start, duration) else {
            return Ok(0);
        };
        // Never 100 while in flight — that answer belongs to the ready state
        // above, and the cap is shared with the sibling drivers.
        let elapsed = start.elapsed().unwrap_or(Duration::ZERO);
        Ok(camera_core::progress_percent(elapsed, duration))
    }

    /// `VALUE_NOT_SET` means *this session has not exposed yet*, so the
    /// connected check comes first (E11): without it the answer between a
    /// disconnect and the next connect is the ended session's frame rather than
    /// either of the two things a client can act on.
    async fn last_exposure_start_time(&self) -> ASCOMResult<SystemTime> {
        self.ensure_connected()?;
        (*self.state.last_exposure_start_time.lock()).ok_or(ASCOMError::VALUE_NOT_SET)
    }

    async fn last_exposure_duration(&self) -> ASCOMResult<Duration> {
        self.ensure_connected()?;
        (*self.state.last_exposure_duration.lock()).ok_or(ASCOMError::VALUE_NOT_SET)
    }

    async fn image_array(&self) -> ASCOMResult<ImageArray> {
        self.ensure_connected()?;
        let last_error = self.state.last_error.lock().clone();
        if let Some(msg) = last_error {
            return Err(ASCOMError::new(UNSPECIFIED_ERROR, msg));
        }
        // ASCOM: `ImageArray` is valid only once `ImageReady` is true. Mirror the
        // `image_ready()` condition so a client can never read a stale frame.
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
        self.ensure_connected()?;
        if self.state.exposure_in_flight() {
            return Err(ASCOMError::invalid_operation(
                "an exposure is already in flight",
            ));
        }

        let (min_us, max_us) =
            (*self.state.exposure_range_us.lock()).ok_or(ASCOMError::INVALID_VALUE)?;
        // Exact microseconds from the `Duration` itself: no float to round, and
        // a duration too long for the SDK's `i64` saturates rather than wrapping
        // into a short exposure.
        let exposure_us = i64::try_from(duration.as_micros()).unwrap_or(i64::MAX);
        if exposure_us < min_us || exposure_us > max_us {
            return Err(ASCOMError::invalid_value(format!(
                "exposure {exposure_us}us outside [{min_us}, {max_us}]"
            )));
        }

        // Pin everything that describes this frame — the bin, the sub-frame
        // bounded against it, the download format, and the gain and offset it
        // is armed at — and claim the device in ONE critical section, against
        // `set_bin_x` (B3) and `set_readout_mode` (RM1/RM2). Read outside the
        // lock, either writer can land between two halves of one frame's
        // description: a mode change either side of the claim leaves a frame in
        // one format while `ReadoutMode`/`MaxADU` describe the other, and a bin
        // change between the bin load and the sub-frame derivation arms a view
        // taken at a bin the client has already left. The gain and offset are
        // pinned here rather than read by the capture as it arms: a set landing
        // between this claim and the detached arm would otherwise change a
        // frame this call has already accepted (GO2).
        //
        // Installing this capture's own stop cell *is* the claim (lose the race
        // → already exposing, E2), so there is no interval in which the device
        // counts as exposing while an abort would find nothing to signal. The
        // generation bump and the flag an abort also writes ride in the same
        // critical section, so a concurrent `cancel_exposure` lands wholly
        // before this exposure exists — and is the no-op it should be — or
        // wholly after it, with full effect. The cell being this capture's own
        // is what keeps it from erasing an abort aimed at an earlier one.
        let (bin, roi, format, gain, offset, stop, generation) = {
            let _setup_guard = self.state.frame_setup_lock.lock();
            let bin_x = self.state.bin.load(Ordering::Acquire);
            let bin = u32::from(bin_x).max(1);
            // Ordered before the claim so a refused geometry (R2/R3) and a
            // failed format lookup (already validated, so defensive-only)
            // simply never claim the device, rather than having to hand back a
            // claim they took.
            let roi = self.validated_geometry(bin_x)?;
            let format = self.selected_format()?;
            // `None` — not advertised, or nothing to arm yet (GO1) — sends
            // nothing for that control.
            let gain = (*self.state.gain.lock()).and_then(|setting| setting.value);
            let offset = (*self.state.offset.lock()).and_then(|setting| setting.value);
            let mut slot = self.state.in_flight_capture.lock();
            if slot.is_some() {
                return Err(ASCOMError::invalid_operation(
                    "an exposure is already in flight",
                ));
            }
            let generation = self
                .state
                .exposure_generation
                .fetch_add(1, Ordering::AcqRel)
                + 1;
            self.state.image_ready.store(false, Ordering::Release);
            let stop = Arc::new(StopSignal::new());
            *slot = Some(Arc::clone(&stop));
            // The claim is taken and the cell is installed: everything an
            // abort needs is in place, so the critical section ends here.
            drop(slot);
            (bin, roi, format, gain, offset, stop, generation)
        };

        *self.state.last_error.lock() = None;
        *self.state.last_exposure_start_time.lock() = Some(SystemTime::now());
        *self.state.last_exposure_duration.lock() = Some(duration);

        let request = CaptureRequest {
            width: roi.width,
            height: roi.height,
            bin,
            start_x: roi.start_x,
            start_y: roi.start_y,
            exposure_us,
            image_type: format.image_type,
            gain,
            offset,
            duration,
            is_dark: !light,
            stop,
        };
        let handle = Arc::clone(&self.handle);
        let state = Arc::clone(&self.state);
        tokio::spawn(run_exposure(handle, state, generation, request));
        Ok(())
    }

    async fn abort_exposure(&self) -> ASCOMResult<()> {
        self.ensure_connected()?;
        self.cancel_exposure();
        Ok(())
    }

    async fn stop_exposure(&self) -> ASCOMResult<()> {
        self.ensure_connected()?;
        // Graceful, data-preserving stop: signal the capture to keep the frame.
        // Does NOT bump the generation, so the preserved frame is committed (E8).
        // One read of the cell is both the in-flight test and the signal, and
        // because it hands back that capture's own cell rather than a flag, a
        // stop can only ever reach the capture that was in flight when it was
        // issued — never a successor that started in between. No `result_lock`
        // here: with nothing to bump, there is no second fact to keep in step.
        let stop = self.state.in_flight_capture.lock().clone();
        if let Some(stop) = stop {
            stop.request(true);
        }
        Ok(())
    }

    async fn pulse_guide(&self, direction: GuideDirection, duration: Duration) -> ASCOMResult<()> {
        self.ensure_connected()?;
        if !self.info.has_st4_port {
            return Err(ASCOMError::NOT_IMPLEMENTED);
        }
        let dir = guide_direction(direction);

        // ASCOM `PulseGuide` is asynchronous: start the pulse now (so a failed
        // start is reported to the caller) and return immediately, leaving a
        // detached task to end it after `duration`. Blocking it for the whole
        // pulse would exceed ConformU's 1 s response target and stall an
        // autoguider. `IsPulseGuiding` is true until the recorded deadline.
        let id = {
            let _order = self.state.pulse_order.lock().await;
            self.on_handle(move |h| {
                h.pulse_guide_on(dir).map_err(|e| {
                    let otherwise =
                        ASCOMError::invalid_operation(format!("pulse guide failed: {e}"));
                    sdk_failure(&e, otherwise)
                })
            })
            .await?;
            // A guide pulse is milliseconds long, so this cannot overflow the
            // clock; falling back to `now` would simply report the pulse as
            // already done.
            let id = self.state.next_pulse_id.fetch_add(1, Ordering::Relaxed);
            let now = SystemTime::now();
            let until = now.checked_add(duration).unwrap_or(now);
            *self.state.pulses.lock().slot(dir) = Some(Pulse { id, until });
            id
        };

        let off_handle = Arc::clone(&self.handle);
        let state = Arc::clone(&self.state);
        tokio::spawn(async move {
            tokio::time::sleep(duration).await;
            // An autoguider, and ConformU, start the next pulse as soon as
            // `IsPulseGuiding` reads false, which is when this deadline passes,
            // and may start one in this direction before then. A newer pulse in
            // this direction owns the line, and its own stop ends it; an Off
            // here would cut it short (PG2).
            let _order = state.pulse_order.lock().await;
            if state
                .pulses
                .lock()
                .slot(dir)
                .is_some_and(|pulse| pulse.id != id)
            {
                return;
            }
            match tokio::task::spawn_blocking(move || off_handle.pulse_guide_off(dir)).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => debug!(error = %e, "ending the ST4 guide pulse failed"),
                Err(e) => debug!(error = %e, "pulse-guide stop task failed to join"),
            }
            // Ours, or reset by a reconnect: no pulse can take this direction
            // while the order is held.
            *state.pulses.lock().slot(dir) = None;
        });
        Ok(())
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::backend::mock::{CaptureOutcome, MockCameraHandle, PulseCall};
    use zwo_rs::GuideDirection as St4;

    fn roi(start_x: u32, start_y: u32, width: u32, height: u32) -> Roi {
        Roi {
            start_x,
            start_y,
            width,
            height,
        }
    }

    fn connected_device(handle: MockCameraHandle) -> ZwoCamera {
        let device = ZwoCamera::new(Arc::new(handle), None, MaxAduReporting::default());
        device.connect().unwrap();
        device
    }

    /// A connected device and the mock behind it, kept so a test can see what
    /// reached the camera.
    fn connected_device_with_handle(
        handle: MockCameraHandle,
    ) -> (ZwoCamera, Arc<MockCameraHandle>) {
        let handle = Arc::new(handle);
        let device = ZwoCamera::new(
            Arc::<MockCameraHandle>::clone(&handle),
            None,
            MaxAduReporting::default(),
        );
        device.connect().unwrap();
        (device, handle)
    }

    /// Take one small frame and wait for it to land.
    async fn expose(device: &ZwoCamera) {
        device.set_num_x(64).await.unwrap();
        device.set_num_y(48).await.unwrap();
        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        wait_image_ready(device).await;
    }

    // Deadline-bounded polls (no fixed nap count): `tokio::time::timeout` caps
    // the wait in real time, so a contended runtime can't turn a fixed iteration
    // count into an unbounded wall-clock wait. The 30 s cap is sized for
    // heavily-loaded CI runners (spawn_blocking + mock capture threads can
    // stall for seconds under contention); the loop returns the moment the
    // condition holds, so healthy runs never feel the headroom.
    /// Deadline-bounded wait for a capture to have *published its result* —
    /// the raw commit flag, not `Camera::image_ready`, which is deliberately
    /// `image_ready && !exposure_in_flight` and so cannot observe the instant
    /// between publishing a result and handing the device back. That instant
    /// is exactly what these tests are about.
    async fn wait_result_published(device: &ZwoCamera) {
        tokio::time::timeout(Duration::from_secs(30), async {
            while !device.state.image_ready.load(Ordering::Acquire) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("capture did not publish a result");
    }

    async fn wait_image_ready(device: &ZwoCamera) {
        tokio::time::timeout(Duration::from_secs(30), async {
            while !device.image_ready().await.unwrap() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("exposure did not complete");
    }

    /// Deadline-bounded wait for the mock to have entered `count` captures.
    async fn wait_captures_started(handle: &MockCameraHandle, count: usize) {
        tokio::time::timeout(Duration::from_secs(30), async {
            while handle.capture_outcomes().len() < count {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("only {} captures started", handle.capture_outcomes().len()));
    }

    /// Deadline-bounded wait for `count` captures to have *returned*, outcome
    /// recorded. A superseded capture returns on its own blocking thread, which
    /// on a contended runner lands well after the exposure that replaced it has
    /// published its frame — so "the frame is ready" does not imply "the capture
    /// it superseded has finished".
    async fn wait_captures_finished(handle: &MockCameraHandle, count: usize) {
        tokio::time::timeout(Duration::from_secs(30), async {
            while handle
                .capture_outcomes()
                .iter()
                .filter(|outcome| outcome.is_some())
                .count()
                < count
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("captures did not finish: {:?}", handle.capture_outcomes()));
    }

    async fn wait_camera_state(device: &ZwoCamera, want: CameraState) {
        tokio::time::timeout(Duration::from_secs(30), async {
            while device.camera_state().await.unwrap() != want {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("camera did not reach {want:?}"));
    }

    /// Deadline-bounded wait for a finished capture to have handed the device
    /// back. `CameraState` turns `Error` inside the commit that releases the
    /// claim, a moment before the release, so it is no signal for this.
    async fn wait_device_free(device: &ZwoCamera) {
        tokio::time::timeout(Duration::from_secs(30), async {
            while device.state.exposure_in_flight() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the capture never handed the device back");
    }

    /// Deadline-bounded wait for the camera to have taken `count` control
    /// writes — an exposure's arm, say — so what follows lands after them.
    async fn wait_control_writes(handle: &MockCameraHandle, count: usize) {
        tokio::time::timeout(Duration::from_secs(30), async {
            while handle.control_writes().len() < count {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("the camera took only {:?}", handle.control_writes()));
    }

    // --- pure helpers -----------------------------------------------------------

    /// The threshold belongs to the delivered format, not the ADC — and it sits
    /// one quantization step below that format's full scale.
    ///
    /// **These values are deliberately not the shifted full scale**, so do not
    /// "correct" 65504 to 65520 or 65528 to 65532: that would undo the margin
    /// and silently restore the defect it exists to prevent. A 12-bit ADC
    /// left-shifted into Raw16 tops out at 65520 on the ASI120MC-S but at
    /// 65504 on the ASI1600MM-Cool, and a 14-bit one at 65528 on the ASI178MM —
    /// so the top code is not reachable on every sensor, and reporting it makes
    /// `pixel >= MaxADU` impossible to satisfy on the ones that clip short.
    #[test]
    fn max_adu_is_one_step_below_the_delivered_format_full_scale() {
        let threshold = MaxAduReporting::SensorCeiling;
        // One quantization step below the shifted full scale, so a sensor that
        // clips short of its top ADC code still trips `pixel >= MaxADU`.
        assert_eq!(max_adu_for(ImageType::Raw16, 12, threshold), 65_504);
        assert_eq!(max_adu_for(ImageType::Raw16, 14, threshold), 65_528);
        // Raw8 delivers 8-bit data whatever the ADC is, and was measured
        // reaching 255, so it takes no margin.
        assert_eq!(max_adu_for(ImageType::Raw8, 12, threshold), 255);
        assert_eq!(max_adu_for(ImageType::Raw8, 16, threshold), 255);
    }

    /// The compatibility mode reports the container's own maximum in Raw16
    /// whatever the ADC depth — the flat 65535 measured from ZWO's own ASCOM
    /// driver on all three cameras.
    #[test]
    fn zwo_driver_reports_the_container_maximum_at_every_depth() {
        let compat = MaxAduReporting::ZwoDriver;
        // The depths that carry a margin under the default lose it here: this
        // is the whole point of the mode, not an oversight.
        assert_eq!(max_adu_for(ImageType::Raw16, 12, compat), 65_535);
        assert_eq!(max_adu_for(ImageType::Raw16, 14, compat), 65_535);
        // Raw8's container is 8 bits wide, so its maximum is still 255 — the
        // mode reports the *container's* ceiling, not a fixed 65535.
        assert_eq!(max_adu_for(ImageType::Raw8, 12, compat), 255);
    }

    /// The two modes differ only where the shift creates a margin. Stated as a
    /// test so that a future depth arm cannot silently diverge in a branch
    /// where both readings are supposed to agree.
    #[test]
    fn the_modes_agree_wherever_no_margin_is_spent() {
        for (image_type, depth) in [
            (ImageType::Raw16, 16), // fills the container
            (ImageType::Raw16, 0),  // unknown depth
            (ImageType::Raw16, 1),  // degenerate depth
            (ImageType::Raw8, 12),  // 8-bit container
            (ImageType::Y8, 14),    // ditto
        ] {
            assert_eq!(
                max_adu_for(image_type, depth, MaxAduReporting::SensorCeiling),
                max_adu_for(image_type, depth, MaxAduReporting::ZwoDriver),
                "{image_type:?} at depth {depth} must not depend on the mode"
            );
        }
    }

    /// The compatibility mode reproduces ZWO's defect on purpose: on a sensor
    /// that clips short, no delivered pixel can satisfy `pixel >= MaxADU`.
    /// Measured through ZWO's own driver, a blown-out frame reports zero
    /// saturated pixels on all three cameras.
    #[test]
    fn zwo_driver_puts_the_measured_ceilings_out_of_reach() {
        for (depth, delivered_ceiling) in [(14u32, 16_382u32 << 2), (12, 4_094 << 4)] {
            let max_adu = max_adu_for(ImageType::Raw16, depth, MaxAduReporting::ZwoDriver);
            assert!(
                delivered_ceiling < max_adu,
                "zwo_driver is expected to put the sensor's ceiling out of reach at depth {depth}"
            );
        }
    }

    /// The margin exists only because the shift creates it. Without a shift
    /// there is no slack to spend, so these report the container's ceiling
    /// rather than a value one count below it.
    #[test]
    fn max_adu_spends_no_margin_where_the_container_is_already_full() {
        let threshold = MaxAduReporting::SensorCeiling;
        // A 16-bit ADC fills the container: step 1, nothing to give back.
        assert_eq!(max_adu_for(ImageType::Raw16, 16, threshold), 65_535);
        // Unknown (0) and degenerate (1) depths give nothing to reason from;
        // 1 in particular would leave `(2 - 2) << 15` = 0 and make every
        // client normalising by MaxADU divide by zero.
        assert_eq!(max_adu_for(ImageType::Raw16, 0, threshold), 65_535);
        assert_eq!(max_adu_for(ImageType::Raw16, 1, threshold), 65_535);
    }

    /// The measured ASI178MM ceiling, stated as the hardware reported it: a
    /// blown-out frame clips at 16382 << 2, and that value must satisfy the
    /// saturation test clients actually write.
    #[test]
    fn measured_asi178mm_ceiling_registers_as_saturated() {
        let max_adu = max_adu_for(ImageType::Raw16, 14, MaxAduReporting::SensorCeiling);
        let delivered_ceiling = 16_382u32 << 2;
        assert_eq!(delivered_ceiling, 65_528);
        assert!(
            delivered_ceiling >= max_adu,
            "a pixel at the sensor's real ceiling must read as saturated"
        );
    }

    /// The mode is service-wide config, so it has to survive the whole path
    /// from `Config` into the ASCOM property — testing `max_adu_for` alone
    /// would not catch a device that ignored what it was constructed with.
    /// A 14-bit sensor is the case where the two modes genuinely differ.
    #[tokio::test]
    async fn the_configured_mode_reaches_the_max_adu_property() {
        let accurate = ZwoCamera::new(
            Arc::new(MockCameraHandle::default().with_signal(0.25, 14)),
            None,
            MaxAduReporting::SensorCeiling,
        );
        accurate.connect().unwrap();
        assert_eq!(accurate.max_adu().await.unwrap(), 65_528);

        let compat = ZwoCamera::new(
            Arc::new(MockCameraHandle::default().with_signal(0.25, 14)),
            None,
            MaxAduReporting::ZwoDriver,
        );
        compat.connect().unwrap();
        assert_eq!(compat.max_adu().await.unwrap(), 65_535);
    }

    /// RM1: the published list is the camera's advertised formats, best first,
    /// with the debayered/luminance formats filtered out (RM4).
    #[test]
    fn negotiated_formats_keep_only_the_raw_ones_best_first() {
        let mut info = crate::backend::mock::MockCameraHandle::default().info();
        // What the physical ASI120MC-S advertises.
        info.supported_video_formats = vec![
            ImageType::Raw8,
            ImageType::Rgb24,
            ImageType::Y8,
            ImageType::Raw16,
        ];
        let names: Vec<&str> = negotiated_formats(&info).iter().map(|f| f.name).collect();
        assert_eq!(names, vec!["Raw16", "Raw8"]);

        info.supported_video_formats = vec![ImageType::Raw8];
        let names: Vec<&str> = negotiated_formats(&info).iter().map(|f| f.name).collect();
        assert_eq!(names, vec!["Raw8"]);

        info.supported_video_formats = vec![ImageType::Rgb24, ImageType::Y8];
        assert_eq!(negotiated_formats(&info), Vec::<ReadoutFormat>::new());
    }

    #[tokio::test]
    async fn electrons_per_adu_tracks_the_gain_the_last_exposure_armed() {
        // The SDK scales the model's gain-0 figure by the gain register, so the
        // property must follow the gain each exposure arms rather than report
        // the value cached at enumeration. Measured on an ASI1600: 4.96 e⁻/ADU
        // at gain 0, 0.00496 at gain 600. (The mock uses the 0.1 dB law those
        // modern bodies follow; the driver itself assumes no law, since the
        // legacy ASI120MC-S scales differently.) The SDK's figure is a C
        // `float`, reported as the decimal it stands for, so the comparisons
        // are exact: widened bit for bit, 4.96 would read 4.960000038146973.
        let device = connected_device(MockCameraHandle::default().with_signal(4.96, 12));

        device.set_gain(0).await.unwrap();
        expose(&device).await;
        let at_zero = device.electrons_per_adu().await.unwrap();
        assert_eq!(at_zero, 4.96);

        // 200 gain units = 20 dB = exactly a factor of 10.
        device.set_gain(200).await.unwrap();
        expose(&device).await;
        let at_20db = device.electrons_per_adu().await.unwrap();
        assert_eq!(at_20db, 0.496);
    }

    /// ST2/GO2: a gain set alone reaches no camera, so the figure stays the one
    /// for the gain the last exposure armed until the next exposure arms the
    /// new one. Watched across a window, since what is asserted is that
    /// nothing happens.
    #[tokio::test]
    async fn a_gain_set_alone_does_not_move_electrons_per_adu() {
        let device = connected_device(MockCameraHandle::default().with_signal(4.96, 12));
        device.set_gain(0).await.unwrap();
        expose(&device).await;

        device.set_gain(200).await.unwrap();
        for _ in 0..20 {
            let figure = device.electrons_per_adu().await.unwrap();
            assert_eq!(
                figure, 4.96,
                "a gain set moved ElectronsPerADU before an exposure armed it"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test]
    async fn electrons_per_adu_requires_a_connection() {
        let device = ZwoCamera::new(
            Arc::new(MockCameraHandle::default()),
            None,
            MaxAduReporting::default(),
        );
        let err = device.electrons_per_adu().await.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::NOT_CONNECTED);
    }

    #[test]
    fn a_client_set_zero_survives_the_binned_view_into_the_error_it_earned() {
        // The derivation and its full case list live in
        // `rusty-photon-camera-core`; what this pins is that the two halves
        // are wired together — a 0 the client set survives the bin change and
        // `StartExposure` still answers about that 0, rather than about the %8
        // alignment rule a clamped 1 would trip instead.
        let scaled = UnbinnedRoi::default().binned(2);
        let err = check_geometry(scaled, 6248, 4176, 2).unwrap_err();
        assert!(err.message.contains("greater than 0"), "{}", err.message);
    }

    /// The offsets come from the shared crate, so these values are not a
    /// restatement of anything in this file — they pin the vendor mapping end
    /// to end. `Gr` and `Gb` are the pair worth having a test for: they differ
    /// by one letter and their offsets are transposes of each other.
    #[test]
    fn bayer_offset_mapping() {
        assert_eq!(bayer_offsets(BayerPattern::Rg), (0, 0));
        assert_eq!(bayer_offsets(BayerPattern::Bg), (1, 1));
        assert_eq!(bayer_offsets(BayerPattern::Gr), (1, 0));
        assert_eq!(bayer_offsets(BayerPattern::Gb), (0, 1));
    }

    #[test]
    fn geometry_applies_the_asi_alignment_rule_and_reports_it_as_ascom() {
        // The rule set, its order, and the bounds arithmetic are the shared
        // crate's; this pins the two things that are this driver's — that the
        // ASI %8/%2 rule is the one in force, and that a failure arrives as an
        // ASCOM message rather than a `GeometryError`.
        let err = check_geometry(roi(0, 0, 100, 64), 6248, 4176, 1).unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE);
        assert!(err.message.contains("multiple of 8"), "{}", err.message);
        let err = check_geometry(roi(0, 0, 64, 47), 6248, 4176, 1).unwrap_err();
        assert!(err.message.contains("multiple of 2"), "{}", err.message);
        // A full frame at the reported (aligned) extent passes.
        check_geometry(roi(0, 0, 6240, 4176), 6240, 4176, 1).unwrap();
    }

    #[test]
    fn to_image_array_16bit_has_width_major_axes() {
        let bytes = vec![0u8; 64 * 48 * 2];
        let array = to_image_array(bytes, 64, 48, ImageType::Raw16).unwrap();
        // ASCOM [x][y]: first axis = width.
        assert_eq!(array.dim().0, 64);
        assert_eq!(array.dim().1, 48);
    }

    #[test]
    fn to_image_array_16bit_reads_the_wire_order() {
        // The camera puts 16-bit pixels on the wire low byte first, so `34 12`
        // is 0x1234. This pins the driver's route into the shared unpack; the
        // wire contract itself is pinned there.
        let mut bytes = vec![0u8; 64 * 48 * 2];
        bytes[0] = 0x34;
        bytes[1] = 0x12;
        let array = to_image_array(bytes, 64, 48, ImageType::Raw16).unwrap();
        assert_eq!(array[(0, 0, 0)], 0x1234_i32);
    }

    /// The Raw8 unpack reads one byte per pixel: a transform that assumed
    /// 16-bit would reject an 8-bit frame as "buffer too small".
    #[test]
    fn to_image_array_8bit_has_width_major_axes_from_one_byte_per_pixel() {
        let bytes: Vec<u8> = (0..64 * 48).map(|i| (i % 251) as u8).collect();
        let expected = bytes[2 * 64 + 3];
        let array = to_image_array(bytes, 64, 48, ImageType::Raw8).unwrap();
        assert_eq!(array.dim().0, 64);
        assert_eq!(array.dim().1, 48);
        // Width-major: [x][y] reads back the row-major byte at (y, x).
        assert_eq!(array[(3, 2, 0)], i32::from(expected));
    }

    #[test]
    fn to_image_array_rejects_short_buffer() {
        for image_type in [ImageType::Raw16, ImageType::Raw8] {
            let err = to_image_array(vec![0u8; 10], 64, 48, image_type).unwrap_err();
            assert!(err.contains("buffer too small"), "{image_type:?}: {err}");
        }
    }

    #[test]
    fn to_image_array_names_an_unsupported_format_before_the_length() {
        // The format is resolved before the length is checked, so a format
        // the driver cannot unpack is reported as such even when the buffer
        // is also short — the length it would be measured against is derived
        // from that same unusable format, so leading with it would misdirect.
        let err = to_image_array(vec![0u8; 10], 64, 48, ImageType::Rgb24).unwrap_err();
        assert!(err.contains("unsupported download format"), "{err}");
    }

    /// The device only ever selects a raw format (RM1/RM4), but the transform
    /// stays total: a format it cannot unpack is reported, not mis-read.
    #[test]
    fn to_image_array_rejects_a_format_the_driver_never_selects() {
        let err = to_image_array(vec![0u8; 64 * 48 * 3], 64, 48, ImageType::Rgb24).unwrap_err();
        assert!(err.contains("unsupported download format"), "{err}");
    }

    // --- device behaviour via the mock seam -------------------------------------

    #[tokio::test]
    async fn connect_caches_geometry_and_limits() {
        let device = connected_device(MockCameraHandle::default());
        // CameraXSize is the raw 6248 reduced to 6240 so the binned full frame
        // (CameraXSize/bin) stays a valid ASI ROI at every bin (R4, and
        // `binned_full_frame_passes_geometry_at_high_bins`); height is already
        // aligned.
        assert_eq!(device.camera_x_size().await.unwrap(), 6240);
        assert_eq!(device.camera_y_size().await.unwrap(), 4176);
        assert_eq!(device.max_adu().await.unwrap(), 65_535);
        assert_eq!(device.max_bin_x().await.unwrap(), 4);
        assert!(!device.can_asymmetric_bin().await.unwrap());
        assert_eq!(device.sensor_type().await.unwrap(), SensorType::Monochrome);
        assert!(!device.has_shutter().await.unwrap());
        assert!(device.electrons_per_adu().await.unwrap() > 0.0);
        assert_eq!(device.gain_min().await.unwrap(), 0);
        assert_eq!(device.gain_max().await.unwrap(), 500);
    }

    #[tokio::test]
    async fn connect_without_an_exposure_control_is_rejected() {
        // The exposure control is mandatory (C1): a camera that does not
        // advertise it fails the post-open handshake and is left *disconnected*
        // (C2), not opened-but-unusable.
        let device = ZwoCamera::new(
            Arc::new(MockCameraHandle::default().without_control(ControlType::Exposure)),
            None,
            MaxAduReporting::default(),
        );
        assert_eq!(
            device.set_connected(true).await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
        assert!(!device.connected().await.unwrap());
    }

    #[tokio::test]
    async fn roi_getters_reflect_the_connected_roi() {
        let device = connected_device(MockCameraHandle::default());
        // The default ROI is the aligned full frame at the origin.
        assert_eq!(device.num_x().await.unwrap(), 6240);
        assert_eq!(device.num_y().await.unwrap(), 4176);
        assert_eq!(device.start_x().await.unwrap(), 0);
        assert_eq!(device.start_y().await.unwrap(), 0);
        // The relaxed setters round-trip through the getters (R1).
        device.set_num_x(800).await.unwrap();
        device.set_num_y(600).await.unwrap();
        device.set_start_x(16).await.unwrap();
        device.set_start_y(8).await.unwrap();
        assert_eq!(device.num_x().await.unwrap(), 800);
        assert_eq!(device.num_y().await.unwrap(), 600);
        assert_eq!(device.start_x().await.unwrap(), 16);
        assert_eq!(device.start_y().await.unwrap(), 8);
    }

    #[tokio::test]
    async fn exposure_range_getters_reflect_the_caps() {
        let device = connected_device(MockCameraHandle::default());
        // From the Exposure control cap (32 µs .. 2 000 000 000 µs); the
        // resolution is the ASI 1 µs step.
        assert_eq!(
            device.exposure_min().await.unwrap(),
            Duration::from_micros(32)
        );
        assert_eq!(
            device.exposure_max().await.unwrap(),
            Duration::from_secs(2000)
        );
        assert_eq!(
            device.exposure_resolution().await.unwrap(),
            Duration::from_micros(1)
        );
    }

    #[tokio::test]
    async fn cooling_round_trips_on_a_cooled_model() {
        let device = connected_device(MockCameraHandle::default());
        assert!(device.can_set_ccd_temperature().await.unwrap());
        assert!(device.can_get_cooler_power().await.unwrap());
        // Before any setpoint write, the setpoint getter reads the SDK's
        // target-temperature control...
        assert!((device.set_ccd_temperature().await.unwrap()).abs() < f64::EPSILON);
        // ...and reflects the cached value after a write.
        device.set_set_ccd_temperature(-10.0).await.unwrap();
        assert!((device.set_ccd_temperature().await.unwrap() - (-10.0)).abs() < f64::EPSILON);
        // The cooler toggles and drives the reported sensor temperature + power.
        assert!(!device.cooler_on().await.unwrap());
        device.set_cooler_on(true).await.unwrap();
        assert!(device.cooler_on().await.unwrap());
        assert!((device.ccd_temperature().await.unwrap() - (-10.0)).abs() < f64::EPSILON);
        assert!(device.cooler_power().await.unwrap() > 0.0);
    }

    #[tokio::test]
    async fn bayer_offsets_gate_on_color() {
        // Mono: BayerOffsetX/Y are NOT_IMPLEMENTED (ST1).
        let mono = connected_device(MockCameraHandle::default());
        assert_eq!(mono.sensor_type().await.unwrap(), SensorType::Monochrome);
        assert_eq!(
            mono.bayer_offset_x().await.unwrap_err().code,
            ASCOMErrorCode::NOT_IMPLEMENTED
        );
        // Colour: the Bayer pattern maps to BayerOffsetX/Y (Gb → (0, 1)).
        let color = connected_device(MockCameraHandle::default().with_color(BayerPattern::Gb));
        assert_ne!(color.sensor_type().await.unwrap(), SensorType::Monochrome);
        assert_eq!(color.bayer_offset_x().await.unwrap(), 0);
        assert_eq!(color.bayer_offset_y().await.unwrap(), 1);
    }

    #[tokio::test]
    async fn pulse_guide_maps_every_direction() {
        // Each ASCOM direction maps onto its zwo-rs counterpart (PG1).
        let device = connected_device(MockCameraHandle::default());
        for dir in [
            GuideDirection::North,
            GuideDirection::South,
            GuideDirection::East,
            GuideDirection::West,
        ] {
            device
                .pulse_guide(dir, Duration::from_millis(1))
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn reads_require_connection() {
        let device = ZwoCamera::new(
            Arc::new(MockCameraHandle::default()),
            None,
            MaxAduReporting::default(),
        );
        assert_eq!(
            device.camera_x_size().await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
    }

    #[tokio::test]
    async fn unique_id_is_serial_derived_and_non_empty() {
        let device = ZwoCamera::new(
            Arc::new(MockCameraHandle::default()),
            None,
            MaxAduReporting::default(),
        );
        assert_ne!(device.unique_id(), "");
        assert!(device.unique_id().contains("0a1b2c3d4e5f6071"));
    }

    #[tokio::test]
    async fn connection_flag_round_trips() {
        let device = ZwoCamera::new(
            Arc::new(MockCameraHandle::default()),
            None,
            MaxAduReporting::default(),
        );
        assert!(!device.connected().await.unwrap());
        device.set_connected(true).await.unwrap();
        assert!(device.connected().await.unwrap());
        device.set_connected(false).await.unwrap();
        assert!(!device.connected().await.unwrap());
    }

    #[tokio::test]
    async fn gain_out_of_range_is_rejected() {
        let device = connected_device(MockCameraHandle::default());
        let max = device.gain_max().await.unwrap();
        device.set_gain(max).await.unwrap();
        assert_eq!(device.gain().await.unwrap(), max);
        let err = device.set_gain(max + 1).await.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE);
    }

    #[test]
    fn ascom_range_has_no_answer_for_bounds_outside_i32() {
        let cap = |min, max| ControlCaps {
            name: "Gain".to_string(),
            control_type: ControlType::Gain,
            min,
            max,
            default: 0,
            is_writable: true,
            is_auto_supported: false,
        };
        assert_eq!(ascom_range(&cap(0, 500)), Some((0, 500)));
        assert_eq!(
            ascom_range(&cap(0, i64::from(i32::MAX) + 1)),
            None,
            "a max above i32 must not saturate into a bound the camera never offered"
        );
        assert_eq!(ascom_range(&cap(i64::from(i32::MIN) - 1, 0)), None);
    }

    #[tokio::test]
    async fn a_gain_range_outside_i32_leaves_the_control_unadvertised() {
        // Degrade rather than lie: a clamped bound would advertise a maximum the
        // camera then rejects.
        let device = connected_device(MockCameraHandle::default().with_control_range(
            ControlType::Gain,
            0,
            i64::from(i32::MAX) + 1,
        ));
        for code in [
            device.gain().await.unwrap_err().code,
            device.gain_min().await.unwrap_err().code,
            device.gain_max().await.unwrap_err().code,
            device.set_gain(5).await.unwrap_err().code,
        ] {
            assert_eq!(code, ASCOMErrorCode::NOT_IMPLEMENTED);
        }
        // Offset is cached independently and is unaffected.
        assert_eq!(device.offset_max().await.unwrap(), 1000);
    }

    #[tokio::test]
    async fn gain_not_implemented_without_control() {
        let device =
            connected_device(MockCameraHandle::default().without_control(ControlType::Gain));
        assert_eq!(
            device.gain().await.unwrap_err().code,
            ASCOMErrorCode::NOT_IMPLEMENTED
        );
        assert_eq!(
            device.gain_min().await.unwrap_err().code,
            ASCOMErrorCode::NOT_IMPLEMENTED
        );
    }

    #[tokio::test]
    async fn offset_out_of_range_is_rejected() {
        let device = connected_device(MockCameraHandle::default());
        let min = device.offset_min().await.unwrap();
        let err = device.set_offset(min - 1).await.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE);
    }

    /// GO2: a gain refused as out of range is not stored, so `Gain` and the
    /// next exposure keep the value set before it. The SDK clamps a value it
    /// is sent rather than refusing it, so a refused value that reached the
    /// cache would be armed as the control's limit, with no error anywhere.
    #[tokio::test]
    async fn a_gain_refused_as_out_of_range_leaves_the_cached_gain_alone() {
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default());
        device.set_gain(200).await.unwrap();
        let max = device.gain_max().await.unwrap();

        let err = device.set_gain(max + 1).await.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE);
        assert_eq!(device.gain().await.unwrap(), 200);
        expose(&device).await;
        assert_eq!(handle.last_capture_request().unwrap().gain, Some(200));
    }

    /// GO2: an offset refused as out of range is not stored, on `Gain`'s
    /// terms.
    #[tokio::test]
    async fn an_offset_refused_as_out_of_range_leaves_the_cached_offset_alone() {
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default());
        device.set_offset(80).await.unwrap();
        let min = device.offset_min().await.unwrap();

        let err = device.set_offset(min - 1).await.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE);
        assert_eq!(device.offset().await.unwrap(), 80);
        expose(&device).await;
        assert_eq!(handle.last_capture_request().unwrap().offset, Some(80));
    }

    /// GO1/C5: a connect reports the gain and offset the camera holds — read
    /// from it, not taken from the control's default (100 and 50 here), and
    /// nothing written to it.
    #[tokio::test]
    async fn a_connect_seeds_gain_and_offset_by_reading_the_camera() {
        let handle = MockCameraHandle::default();
        // Where another application left the camera.
        handle.preset_control(ControlType::Gain, 250);
        handle.preset_control(ControlType::Offset, 77);
        let (device, handle) = connected_device_with_handle(handle);

        assert_eq!(device.gain().await.unwrap(), 250);
        assert_eq!(device.offset().await.unwrap(), 77);
        assert_eq!(
            handle.control_writes(),
            Vec::new(),
            "the connect wrote to the camera"
        );
    }

    /// GO1: `Gain` and `Offset` answer from the cache, never from the camera,
    /// so a camera that refuses a read does not fail them.
    #[tokio::test]
    async fn gain_and_offset_are_answered_from_the_cache_not_the_camera() {
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default());
        handle.refuse_reads(ControlType::Gain, true);
        handle.refuse_reads(ControlType::Offset, true);

        assert_eq!(device.gain().await.unwrap(), 100);
        assert_eq!(device.offset().await.unwrap(), 50);
    }

    /// GO2: a set is cached, and nothing reaches the camera until an exposure
    /// arms it.
    #[tokio::test]
    async fn setting_gain_or_offset_sends_the_camera_nothing() {
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default());

        device.set_gain(200).await.unwrap();
        device.set_offset(80).await.unwrap();
        assert_eq!(device.gain().await.unwrap(), 200);
        assert_eq!(device.offset().await.unwrap(), 80);
        assert_eq!(
            handle.control_writes(),
            Vec::new(),
            "a set reached the camera ahead of any exposure"
        );
    }

    /// GO2/E5: an exposure sends the gain, then the offset, it was accepted
    /// with.
    #[tokio::test]
    async fn an_exposure_arms_the_cached_gain_then_the_cached_offset() {
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default());
        device.set_gain(200).await.unwrap();
        device.set_offset(80).await.unwrap();

        expose(&device).await;
        let request = handle.last_capture_request().unwrap();
        assert_eq!((request.gain, request.offset), (Some(200), Some(80)));
        assert_eq!(
            handle.control_writes(),
            vec![(ControlType::Gain, 200), (ControlType::Offset, 80)]
        );
    }

    /// GO2: the gain and offset are pinned when `StartExposure` accepts the
    /// frame, not read again when the detached capture arms it, so a set
    /// landing in between belongs to the next frame. On this single-threaded
    /// runtime the capture task cannot run before the test yields, which puts
    /// the sets below between the two every time.
    #[tokio::test]
    async fn a_set_after_start_exposure_returns_is_not_armed_into_that_frame() {
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default());
        device.set_num_x(64).await.unwrap();
        device.set_num_y(48).await.unwrap();

        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        device.set_gain(300).await.unwrap();
        device.set_offset(90).await.unwrap();
        wait_image_ready(&device).await;
        let request = handle.last_capture_request().unwrap();
        assert_eq!((request.gain, request.offset), (Some(100), Some(50)));
        assert_eq!(
            handle.control_writes(),
            vec![(ControlType::Gain, 100), (ControlType::Offset, 50)]
        );
    }

    /// GO2: every exposure sends its gain and offset, not only ones a client
    /// changed. The registers can move without the driver knowing, and an arm
    /// that skipped unchanged values would take the frame wherever they went.
    #[tokio::test]
    async fn an_exposure_sends_its_gain_and_offset_even_when_the_client_left_them_alone() {
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default());
        expose(&device).await;
        // Moved behind the driver's back, after the first frame armed them.
        handle.preset_control(ControlType::Gain, 300);
        handle.preset_control(ControlType::Offset, 90);

        expose(&device).await;
        assert_eq!(
            handle.control_writes(),
            vec![
                (ControlType::Gain, 100),
                (ControlType::Offset, 50),
                (ControlType::Gain, 100),
                (ControlType::Offset, 50),
            ],
            "an exposure did not re-send a value the client had not changed"
        );
        assert_eq!(handle.control_value(ControlType::Gain).unwrap(), 100);
        assert_eq!(handle.control_value(ControlType::Offset).unwrap(), 50);
    }

    /// GO2: a gain or offset set while an exposure is in flight is taken, not
    /// refused as busy, and applies from the next exposure. Nothing reaches
    /// the camera while the frame is in flight; that frame keeps the values it
    /// was armed with.
    #[tokio::test]
    async fn a_gain_or_offset_set_during_an_exposure_is_taken_for_the_next_one() {
        let handle = MockCameraHandle::default();
        let hold = handle.hold_captures();
        let (device, handle) = connected_device_with_handle(handle);
        device.set_num_x(64).await.unwrap();
        device.set_num_y(48).await.unwrap();
        device
            .start_exposure(Duration::from_secs(30), true)
            .await
            .unwrap();
        // The frame in flight has armed what it was accepted with.
        wait_control_writes(&handle, 2).await;

        device.set_gain(300).await.unwrap();
        device.set_offset(90).await.unwrap();
        assert_eq!(device.gain().await.unwrap(), 300);
        assert_eq!(device.offset().await.unwrap(), 90);
        for _ in 0..20 {
            assert_eq!(
                device.camera_state().await.unwrap(),
                CameraState::Exposing,
                "the frame landed before the window ended"
            );
            assert_eq!(
                handle.control_writes(),
                vec![(ControlType::Gain, 100), (ControlType::Offset, 50)],
                "a set reached a camera with a frame in flight"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let in_flight = handle.last_capture_request().unwrap();
        assert_eq!((in_flight.gain, in_flight.offset), (Some(100), Some(50)));

        device.stop_exposure().await.unwrap();
        wait_image_ready(&device).await;
        drop(hold);
        expose(&device).await;
        let next = handle.last_capture_request().unwrap();
        assert_eq!((next.gain, next.offset), (Some(300), Some(90)));
        assert_eq!(
            handle.control_writes()[2..],
            [(ControlType::Gain, 300), (ControlType::Offset, 90)]
        );
    }

    /// GO2/E9: a gain the camera refuses as the exposure arms fails that
    /// exposure, lazily — `StartExposure` has already answered — with the
    /// control named ahead of the SDK's text. No offset follows it, and the
    /// device is handed back for the next exposure.
    #[tokio::test]
    async fn a_gain_the_camera_refuses_fails_that_exposure() {
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default());
        device.set_gain(200).await.unwrap();
        handle.refuse_writes(ControlType::Gain, true);
        device.set_num_x(64).await.unwrap();
        device.set_num_y(48).await.unwrap();

        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        wait_camera_state(&device, CameraState::Error).await;
        let err = device.image_array().await.unwrap_err();
        assert_eq!(err.code, UNSPECIFIED_ERROR);
        assert!(
            err.message.starts_with("failed to set gain: "),
            "{}",
            err.message
        );
        assert_eq!(
            handle.control_writes(),
            Vec::new(),
            "an offset was armed after the camera refused the gain"
        );

        handle.refuse_writes(ControlType::Gain, false);
        wait_device_free(&device).await;
        expose(&device).await;
        assert_eq!(handle.control_value(ControlType::Gain).unwrap(), 200);
    }

    /// GO2/E9: the offset's refusal is named as the offset's, after the gain
    /// ahead of it has gone.
    #[tokio::test]
    async fn an_offset_the_camera_refuses_fails_that_exposure() {
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default());
        handle.refuse_writes(ControlType::Offset, true);
        device.set_num_x(64).await.unwrap();
        device.set_num_y(48).await.unwrap();

        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        wait_camera_state(&device, CameraState::Error).await;
        let err = device.image_array().await.unwrap_err();
        assert_eq!(err.code, UNSPECIFIED_ERROR);
        assert!(
            err.message.starts_with("failed to set offset: "),
            "{}",
            err.message
        );
        assert_eq!(handle.control_writes(), vec![(ControlType::Gain, 100)]);
    }

    /// GO1: a gain reading with no `i32` spelling is not armed. The connect
    /// still succeeds, `Gain` says why it has nothing to report, and the range
    /// stands.
    #[tokio::test]
    async fn a_gain_reading_beyond_i32_is_not_armed() {
        let handle = MockCameraHandle::default();
        handle.preset_control(ControlType::Gain, i64::from(i32::MAX) + 1);
        let device = connected_device(handle);

        let err = device.gain().await.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
        assert_eq!(
            err.message,
            "the camera reported no gain in [0, 500]; set Gain to choose one"
        );
        assert_eq!(device.gain_max().await.unwrap(), 500);
    }

    /// GO1: a gain reading outside the advertised range is not armed either —
    /// re-sending it would arm a value `SetGain` itself refuses.
    #[tokio::test]
    async fn a_gain_reading_outside_the_range_is_not_armed() {
        let handle = MockCameraHandle::default();
        handle.preset_control(ControlType::Gain, 600);
        let device = connected_device(handle);

        let err = device.gain().await.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
        assert_eq!(
            err.message,
            "the camera reported no gain in [0, 500]; set Gain to choose one"
        );
    }

    /// GO1: the same rule for the offset, in the offset's words.
    #[tokio::test]
    async fn an_offset_reading_outside_the_range_is_not_armed() {
        let handle = MockCameraHandle::default();
        handle.preset_control(ControlType::Offset, 2000);
        let device = connected_device(handle);

        let err = device.offset().await.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
        assert_eq!(
            err.message,
            "the camera reported no offset in [0, 1000]; set Offset to choose one"
        );
    }

    /// GO1: a gain the camera will not read out does not fail the connect;
    /// the gain is simply not armed, and the offset is unaffected.
    #[tokio::test]
    async fn a_gain_the_camera_cannot_read_does_not_fail_the_connect() {
        let handle = MockCameraHandle::default();
        handle.refuse_reads(ControlType::Gain, true);
        let device = ZwoCamera::new(Arc::new(handle), None, MaxAduReporting::default());
        device.set_connected(true).await.unwrap();

        assert!(device.connected().await.unwrap());
        let err = device.gain().await.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
        assert_eq!(
            err.message,
            "the camera reported no gain in [0, 500]; set Gain to choose one"
        );
        assert_eq!(device.offset().await.unwrap(), 50);
    }

    /// GO1/GO2: with no gain to arm, an exposure sends none — the camera keeps
    /// what it holds — while the offset still goes. Once a client sets a gain,
    /// it is armed like any other.
    #[tokio::test]
    async fn an_exposure_sends_no_gain_until_a_client_sets_one() {
        let handle = MockCameraHandle::default();
        handle.preset_control(ControlType::Gain, 600);
        let (device, handle) = connected_device_with_handle(handle);

        expose(&device).await;
        assert_eq!(handle.last_capture_request().unwrap().gain, None);
        assert_eq!(handle.control_writes(), vec![(ControlType::Offset, 50)]);

        device.set_gain(42).await.unwrap();
        expose(&device).await;
        assert_eq!(
            handle.control_writes()[1..],
            [(ControlType::Gain, 42), (ControlType::Offset, 50)]
        );
    }

    /// GO1/GO3: a gain the model does not advertise is refused at the setter
    /// and never sent; the offset is armed on its own.
    #[tokio::test]
    async fn an_unadvertised_gain_is_never_armed() {
        let (device, handle) = connected_device_with_handle(
            MockCameraHandle::default().without_control(ControlType::Gain),
        );
        assert_eq!(
            device.set_gain(5).await.unwrap_err().code,
            ASCOMErrorCode::NOT_IMPLEMENTED
        );

        expose(&device).await;
        assert_eq!(handle.last_capture_request().unwrap().gain, None);
        assert_eq!(handle.control_writes(), vec![(ControlType::Offset, 50)]);
    }

    /// GO4: a reconnect re-reads the gain and offset from the camera, so a
    /// value set and never armed does not survive it: the camera never had it.
    #[tokio::test]
    async fn a_reconnect_reseeds_gain_and_offset_from_the_camera() {
        let device = connected_device(MockCameraHandle::default());
        device.set_gain(200).await.unwrap();
        device.set_offset(80).await.unwrap();

        device.set_connected(false).await.unwrap();
        device.set_connected(true).await.unwrap();
        assert_eq!(device.gain().await.unwrap(), 100);
        assert_eq!(device.offset().await.unwrap(), 50);
    }

    /// GO4: a gain set while a reconnect is still handshaking — the handle
    /// open, so the device reads as connected, but the new session's cells
    /// not yet published — is refused as on a first connect, never answered
    /// and then overwritten by the reseed.
    #[tokio::test]
    async fn a_gain_set_while_a_reconnect_handshakes_is_refused_rather_than_lost() {
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default());
        device.set_connected(false).await.unwrap();
        // A connect's two halves, taken apart: the open, then the handshake.
        handle.open().unwrap();

        let err = device.set_gain(200).await.unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::NOT_IMPLEMENTED);

        device.open_handshake().unwrap();
        assert_eq!(device.gain().await.unwrap(), 100);
    }

    /// GO4: through a reconnect's handshake the gain and offset report
    /// nothing of the last session's — not its values, not its bounds.
    #[tokio::test]
    async fn a_reconnect_handshaking_reports_no_gain_or_offset_from_the_last_session() {
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default());
        device.set_gain(200).await.unwrap();
        device.set_offset(80).await.unwrap();
        device.set_connected(false).await.unwrap();
        handle.open().unwrap();

        for (member, err) in [
            ("Gain", device.gain().await.unwrap_err()),
            ("GainMax", device.gain_max().await.unwrap_err()),
            ("Offset", device.offset().await.unwrap_err()),
            ("OffsetMax", device.offset_max().await.unwrap_err()),
        ] {
            assert_eq!(err.code, ASCOMErrorCode::NOT_IMPLEMENTED, "{member}");
        }
    }

    /// GO4: two concurrent connects each run a handshake. The later one
    /// leaves the gain and offset as the first published them, so a set made
    /// in between is not replaced by its older reading.
    #[tokio::test]
    async fn a_late_handshake_keeps_a_set_made_since_the_first_one_published() {
        let device = connected_device(MockCameraHandle::default());
        device.set_gain(200).await.unwrap();
        device.set_offset(80).await.unwrap();

        device.open_handshake().unwrap();
        assert_eq!(device.gain().await.unwrap(), 200);
        assert_eq!(device.offset().await.unwrap(), 80);
    }

    /// GO4: a handshake a disconnect overtook publishes no gain or offset —
    /// the cells of the closed camera stay empty, as a first connect's are.
    #[tokio::test]
    async fn a_handshake_a_close_overtook_publishes_no_gain_or_offset() {
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default());
        // The handshake's epoch is read before the close it is overtaken by.
        let epoch = *device.state.controls_epoch.lock();
        device.set_connected(false).await.unwrap();
        let setting = Some(ControlSetting {
            min: 0,
            max: 500,
            value: Some(100),
        });
        device.publish_controls(epoch, setting, setting);

        handle.open().unwrap();
        assert_eq!(
            device.gain().await.unwrap_err().code,
            ASCOMErrorCode::NOT_IMPLEMENTED
        );
        assert_eq!(
            device.offset().await.unwrap_err().code,
            ASCOMErrorCode::NOT_IMPLEMENTED
        );
    }

    #[tokio::test]
    async fn readout_modes_are_listed_and_out_of_range_is_rejected() {
        let device = connected_device(MockCameraHandle::default());
        let modes = device.readout_modes().await.unwrap();
        // RM1: the camera's advertised download formats, best precision first.
        assert_eq!(modes, ["Raw16", "Raw8"]);
        assert!(device.readout_mode().await.unwrap() < modes.len());
        device.set_readout_mode(1).await.unwrap();
        assert_eq!(device.readout_mode().await.unwrap(), 1);
        assert_eq!(
            device.set_readout_mode(9999).await.unwrap_err().code,
            ASCOMErrorCode::INVALID_VALUE
        );
    }

    /// B3: the bin and the sub-frame derived at it are one fact, and
    /// `start_exposure` reads them as one — so a bin change may not land between
    /// the two halves of that read. It waits for `frame_setup_lock` instead,
    /// which is what keeps an exposure from arming a view taken at a bin the
    /// client has already left: the wrong binned extent, at a bin nobody asked
    /// for, and inside the bounds R2 checks.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_bin_change_waits_for_the_frame_setup_it_would_otherwise_split() {
        let device = connected_device(MockCameraHandle::default());
        let before = device.state.bin.load(Ordering::Acquire);

        // Hold the lock the way an exposure pinning its geometry does. On a
        // thread rather than inline, so nothing here holds a guard across an
        // await.
        let (held_tx, held_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let holder = {
            let state = Arc::clone(&device.state);
            std::thread::spawn(move || {
                let _setup_guard = state.frame_setup_lock.lock();
                held_tx.send(()).unwrap();
                release_rx.recv().unwrap();
            })
        };
        held_rx.recv().unwrap();

        let setting = {
            let device = device.clone();
            tokio::spawn(async move { device.set_bin_x(2).await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            !setting.is_finished(),
            "a bin change must not rewrite the pair an exposure is reading"
        );
        assert_eq!(
            device.state.bin.load(Ordering::Acquire),
            before,
            "and nothing of it may have landed either"
        );

        release_tx.send(()).unwrap();
        holder.join().unwrap();
        setting.await.unwrap().unwrap();
        assert_eq!(device.state.bin.load(Ordering::Acquire), 2);
    }

    /// B3, the other half: the pairing only holds if the *capture* side takes
    /// the lock too. Holding it the way `set_bin_x` does must stop an exposure
    /// pinning its geometry — otherwise the setter could still land between the
    /// bin load and the sub-frame derivation, which is the split this lock
    /// exists to prevent.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_exposure_waits_for_the_bin_change_that_would_otherwise_split_it() {
        let device = connected_device(MockCameraHandle::default());

        // Hold the lock the way a bin change does. On a thread rather than
        // inline, so nothing here holds a guard across an await.
        let (held_tx, held_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let holder = {
            let state = Arc::clone(&device.state);
            std::thread::spawn(move || {
                let _setup_guard = state.frame_setup_lock.lock();
                held_tx.send(()).unwrap();
                release_rx.recv().unwrap();
            })
        };
        held_rx.recv().unwrap();

        let exposing = {
            let device = device.clone();
            tokio::spawn(
                async move { device.start_exposure(Duration::from_millis(10), true).await },
            )
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            !exposing.is_finished(),
            "an exposure pinned its geometry while a bin change owned the pair"
        );

        release_tx.send(()).unwrap();
        holder.join().unwrap();
        exposing.await.unwrap().unwrap();
        wait_image_ready(&device).await;
    }

    /// RM1/RM2: a camera that advertises no Raw16 is never handed Raw16. It
    /// offers only the 8-bit mode, and `MaxADU` follows the format actually
    /// delivered.
    #[tokio::test]
    async fn a_camera_without_raw16_offers_only_the_8_bit_mode() {
        let device =
            connected_device(MockCameraHandle::default().with_video_formats(vec![ImageType::Raw8]));
        assert_eq!(device.readout_modes().await.unwrap(), ["Raw8"]);
        assert_eq!(device.max_adu().await.unwrap(), 255);
        assert_eq!(
            device.set_readout_mode(1).await.unwrap_err().code,
            ASCOMErrorCode::INVALID_VALUE
        );
    }

    /// RM3: a camera offering neither raw format has nothing this driver's
    /// single-plane contract can describe, so connect fails.
    #[tokio::test]
    async fn connecting_fails_when_no_raw_download_format_is_advertised() {
        let device = ZwoCamera::new(
            Arc::new(
                MockCameraHandle::default()
                    .with_video_formats(vec![ImageType::Rgb24, ImageType::Y8]),
            ),
            None,
            MaxAduReporting::default(),
        );
        assert_eq!(
            device.set_connected(true).await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
        assert!(!device.connected().await.unwrap());
    }

    /// RM2: selecting the 8-bit mode is what the exposure downloads and what
    /// `MaxADU` describes — the two can never disagree.
    #[tokio::test]
    async fn selecting_the_8_bit_mode_drives_the_download_and_max_adu() {
        let handle = Arc::new(MockCameraHandle::default());
        let device = ZwoCamera::new(handle.clone(), None, MaxAduReporting::default());
        device.set_connected(true).await.unwrap();
        device.set_readout_mode(1).await.unwrap();
        assert_eq!(device.max_adu().await.unwrap(), 255);

        device.set_num_x(64).await.unwrap();
        device.set_num_y(48).await.unwrap();
        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        wait_image_ready(&device).await;
        assert_eq!(
            handle.last_capture_request().unwrap().image_type,
            ImageType::Raw8
        );
        let image = device.image_array().await.unwrap();
        assert_eq!(image.dim().0, 64);
        assert_eq!(image.dim().1, 48);
    }

    #[tokio::test]
    async fn cooling_turns_on_and_reports_power() {
        let device = connected_device(MockCameraHandle::default());
        assert!(device.can_set_ccd_temperature().await.unwrap());
        device.set_set_ccd_temperature(-10.0).await.unwrap();
        assert_eq!(device.set_ccd_temperature().await.unwrap(), -10.0);
        device.set_cooler_on(true).await.unwrap();
        assert!(device.cooler_on().await.unwrap());
        let power = device.cooler_power().await.unwrap();
        assert!((0.0..=100.0).contains(&power), "{power}");
        assert!(device.ccd_temperature().await.unwrap().is_finite());
    }

    #[tokio::test]
    async fn out_of_range_target_temperature_is_rejected() {
        let device = connected_device(MockCameraHandle::default());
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
    async fn cooling_setpoint_members_not_implemented_on_uncooled_model() {
        // The cooler-setpoint members stay gated on `is_cooler_cam`...
        let device = connected_device(MockCameraHandle::default().without_cooler());
        assert!(!device.can_set_ccd_temperature().await.unwrap());
        assert!(!device.can_get_cooler_power().await.unwrap());
        assert_eq!(
            device.set_ccd_temperature().await.unwrap_err().code,
            ASCOMErrorCode::NOT_IMPLEMENTED
        );
        assert_eq!(
            device.cooler_power().await.unwrap_err().code,
            ASCOMErrorCode::NOT_IMPLEMENTED
        );
    }

    #[tokio::test]
    async fn ccd_temperature_reported_on_uncooled_model_with_sensor() {
        // ...but `CCDTemperature` is decoupled: an uncooled camera that still
        // advertises the sensor-temperature control reports a reading (the ASI178
        // hardware behaviour), rather than `NOT_IMPLEMENTED`.
        let device = connected_device(MockCameraHandle::default().without_cooler());
        assert!(device.ccd_temperature().await.unwrap().is_finite());
    }

    #[tokio::test]
    async fn ccd_temperature_not_implemented_without_sensor_control() {
        // A camera that does not advertise `ASI_TEMPERATURE` genuinely has no
        // reading, so `CCDTemperature` is `NOT_IMPLEMENTED`.
        let device =
            connected_device(MockCameraHandle::default().without_control(ControlType::Temperature));
        assert_eq!(
            device.ccd_temperature().await.unwrap_err().code,
            ASCOMErrorCode::NOT_IMPLEMENTED
        );
    }

    #[tokio::test]
    async fn bin_change_rederives_the_roi_and_rejects_unsupported() {
        let device = connected_device(MockCameraHandle::default());
        device.set_num_x(3120).await.unwrap();
        device.set_num_y(2088).await.unwrap();
        device.set_bin_x(2).await.unwrap();
        assert_eq!(device.bin_x().await.unwrap(), 2);
        assert_eq!(device.bin_y().await.unwrap(), 2);
        assert_eq!(device.num_x().await.unwrap(), 1560);
        assert_eq!(device.num_y().await.unwrap(), 1044);
        assert_eq!(
            device.set_bin_x(99).await.unwrap_err().code,
            ASCOMErrorCode::INVALID_VALUE
        );
    }

    #[tokio::test]
    async fn binned_full_frame_passes_geometry_at_high_bins() {
        // ConformU takes the full frame at every bin via NumX = CameraXSize/bin.
        // With the aligned reported size these are valid ASI ROIs even at the
        // bins where the raw sensor size would not divide cleanly: from the raw
        // 6248, the full frames at bins 2, 3 and 4 all break the %8 rule, and
        // ConformU's StartExposure fails at each.
        for bin in [2u8, 3, 4] {
            let device = connected_device(MockCameraHandle::default());
            let w = device.camera_x_size().await.unwrap() / u32::from(bin);
            let h = device.camera_y_size().await.unwrap() / u32::from(bin);
            assert_eq!(w % 8, 0);
            assert_eq!(h % 2, 0);
            device.set_bin_x(bin).await.unwrap();
            device.set_start_x(0).await.unwrap();
            device.set_start_y(0).await.unwrap();
            device.set_num_x(w).await.unwrap();
            device.set_num_y(h).await.unwrap();
            device
                .start_exposure(Duration::from_millis(10), true)
                .await
                .unwrap_or_else(|e| panic!("bin {bin} full frame rejected: {e:?}"));
            wait_image_ready(&device).await;
            assert!(device.image_ready().await.unwrap(), "bin {bin} no image");
        }
    }

    #[tokio::test]
    async fn disconnected_start_exposure_is_not_connected() {
        let device = ZwoCamera::new(
            Arc::new(MockCameraHandle::default()),
            None,
            MaxAduReporting::default(),
        );
        let err = device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::NOT_CONNECTED);
    }

    #[tokio::test]
    async fn dark_frame_is_accepted_on_shutterless_camera() {
        // ASI sensors have no shutter, so a dark is accepted and taken (E4).
        let device = connected_device(MockCameraHandle::default());
        assert!(!device.has_shutter().await.unwrap());
        device.set_num_x(64).await.unwrap();
        device.set_num_y(48).await.unwrap();
        device
            .start_exposure(Duration::from_millis(10), false)
            .await
            .unwrap();
        wait_image_ready(&device).await;
        assert!(device.image_ready().await.unwrap());
    }

    #[tokio::test]
    async fn successful_exposure_produces_image() {
        let device = connected_device(MockCameraHandle::default());
        device.set_num_x(64).await.unwrap();
        device.set_num_y(48).await.unwrap();
        device.set_start_x(0).await.unwrap();
        device.set_start_y(0).await.unwrap();
        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        wait_image_ready(&device).await;
        assert_eq!(device.camera_state().await.unwrap(), CameraState::Idle);
        assert_eq!(device.percent_completed().await.unwrap(), 100);
        device.last_exposure_start_time().await.unwrap();
        let image = device.image_array().await.unwrap();
        assert_eq!(image.dim().0, 64);
        assert_eq!(image.dim().1, 48);
    }

    /// A capture hands the device back in the same critical section that
    /// publishes its result. Held apart, an abort can read this capture's
    /// claim, watch the capture release it and a successor take the device,
    /// and only then bump the generation — stopping nothing and discarding the
    /// successor's frame. `result_lock` is that critical section, so taking it
    /// once the result is published waits for any release riding inside it: by
    /// then the device must already be back.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_capture_hands_the_device_back_with_its_result() {
        let device = connected_device(MockCameraHandle::default());
        device.set_num_x(64).await.unwrap();
        device.set_num_y(48).await.unwrap();
        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        wait_result_published(&device).await;
        // Blocks until the commit's critical section ends, so if the release
        // rides inside it the device is already back by the time this returns.
        let _guard = device.state.result_lock.lock();
        assert!(
            !device.state.exposure_in_flight(),
            "the device was still claimed after its capture published a result: \
             an abort reading that claim would stop a capture that has already \
             finished, and its generation bump would discard the next frame"
        );
    }

    /// The client-visible consequence of the same invariant. Once a capture
    /// has published its frame it no longer owns the device, so an abort that
    /// arrives afterwards has nothing to stop and must leave the frame alone.
    /// Were the release taken outside the commit's critical section, the abort
    /// would find the finished capture's claim still installed, treat the
    /// camera as exposing, and clear a good frame the client had already been
    /// told about.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_abort_leaves_an_already_published_frame_alone() {
        let device = connected_device(MockCameraHandle::default());
        device.set_num_x(64).await.unwrap();
        device.set_num_y(48).await.unwrap();
        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        wait_result_published(&device).await;
        device.abort_exposure().await.unwrap();
        assert!(
            device.image_ready().await.unwrap(),
            "the abort discarded a frame the capture had already committed"
        );
        device.image_array().await.unwrap();
    }

    #[tokio::test]
    async fn out_of_range_duration_is_rejected() {
        let device = connected_device(MockCameraHandle::default());
        device.set_num_x(64).await.unwrap();
        device.set_num_y(48).await.unwrap();
        // 100000 s = 1e11 us, beyond the cached max (2e9 us).
        let err = device
            .start_exposure(Duration::from_secs(100_000), true)
            .await
            .unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_VALUE);
    }

    #[tokio::test]
    async fn mid_exposure_error_transitions_to_error_state() {
        let handle = MockCameraHandle::default();
        handle.fail_capture.store(true, Ordering::SeqCst);
        let device = connected_device(handle);
        device.set_num_x(64).await.unwrap();
        device.set_num_y(48).await.unwrap();
        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        wait_camera_state(&device, CameraState::Error).await;
        assert!(!device.image_ready().await.unwrap());
        assert_eq!(
            device.image_array().await.unwrap_err().code,
            UNSPECIFIED_ERROR
        );
    }

    #[tokio::test]
    async fn reconnect_clears_error_state() {
        let handle = Arc::new(MockCameraHandle::default());
        handle.fail_capture.store(true, Ordering::SeqCst);
        let device = ZwoCamera::new(handle.clone(), None, MaxAduReporting::default());
        device.set_connected(true).await.unwrap();
        device.set_num_x(64).await.unwrap();
        device.set_num_y(48).await.unwrap();
        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        wait_camera_state(&device, CameraState::Error).await;
        device.set_connected(false).await.unwrap();
        handle.fail_capture.store(false, Ordering::SeqCst);
        device.set_connected(true).await.unwrap();
        assert_eq!(device.camera_state().await.unwrap(), CameraState::Idle);
        assert!(!device.image_ready().await.unwrap());
    }

    #[tokio::test]
    async fn second_exposure_while_in_flight_is_rejected() {
        let handle = MockCameraHandle::default();
        let _hold = handle.hold_captures();
        let device = connected_device(handle);
        device.set_num_x(64).await.unwrap();
        device.set_num_y(48).await.unwrap();
        device
            .start_exposure(Duration::from_secs(5), true)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(device.camera_state().await.unwrap(), CameraState::Exposing);
        let err = device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap_err();
        assert_eq!(err.code, ASCOMErrorCode::INVALID_OPERATION);
        device.abort_exposure().await.unwrap();
    }

    #[tokio::test]
    async fn abort_discards_the_frame() {
        let handle = MockCameraHandle::default();
        let _hold = handle.hold_captures();
        let device = connected_device(handle);
        device.set_num_x(64).await.unwrap();
        device.set_num_y(48).await.unwrap();
        device
            .start_exposure(Duration::from_secs(5), true)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        device.abort_exposure().await.unwrap();
        // No fresh frame is ready after an abort. The capture is held, so
        // only the abort can end it; once its claim is gone its commit has
        // run, and what it left behind is what is asserted.
        tokio::time::timeout(Duration::from_secs(30), async {
            while device.state.exposure_in_flight() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the aborted capture never drained");
        assert!(!device.image_ready().await.unwrap());
        assert_eq!(
            device.image_array().await.unwrap_err().code,
            ASCOMErrorCode::INVALID_OPERATION
        );
    }

    #[tokio::test]
    async fn graceful_stop_preserves_the_frame() {
        // ZWO divergence: StopExposure keeps the frame (E8).
        let handle = MockCameraHandle::default();
        let _hold = handle.hold_captures();
        let device = connected_device(handle);
        device.set_num_x(64).await.unwrap();
        device.set_num_y(48).await.unwrap();
        assert!(device.can_stop_exposure().await.unwrap());
        device
            .start_exposure(Duration::from_secs(5), true)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        device.stop_exposure().await.unwrap();
        wait_image_ready(&device).await;
        assert!(device.image_ready().await.unwrap());
        device.image_array().await.unwrap();
    }

    #[tokio::test]
    async fn pulse_guide_capability_and_branches() {
        let device = connected_device(MockCameraHandle::default());
        assert!(device.can_pulse_guide().await.unwrap());
        device
            .pulse_guide(GuideDirection::North, Duration::from_millis(1))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn pulse_guide_reports_in_flight() {
        // ASCOM PulseGuide returns promptly instead of blocking for the
        // pulse, and IsPulseGuiding is true while one is in flight (PG2).
        // The pulse's deadline is the driver's own, on the wall clock, so
        // the pulse is a day long: longer than this test target may run at
        // all, and so longer than any stall the in-flight read can meet.
        // The pulse never ends: runtime shutdown drops the detached stop
        // task, and the mock needs no cleanup.
        // PulseGuide returning promptly is implied by the test finishing.
        let device = connected_device(MockCameraHandle::default());
        assert!(!device.is_pulse_guiding().await.unwrap());
        device
            .pulse_guide(GuideDirection::North, Duration::from_hours(24))
            .await
            .unwrap();
        assert!(device.is_pulse_guiding().await.unwrap());
    }

    #[tokio::test]
    async fn pulse_guide_expires() {
        // Expiry is an event wait, not a point-read: IsPulseGuiding must
        // eventually clear once the wall-clock deadline passes (PG2). The
        // 30 s cap only bounds how long to wait before declaring failure.
        let device = connected_device(MockCameraHandle::default());
        device
            .pulse_guide(GuideDirection::North, Duration::from_millis(50))
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(30), async {
            while device.is_pulse_guiding().await.unwrap() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("pulse did not expire");
    }

    /// Waits until the runtime has `alive` tasks or fewer. The pulses' stop
    /// tasks are the only ones these tests start, so this is when the stops
    /// before the last pulse's have ended; the last pulse outlives the test.
    async fn stops_ended(runtime: &tokio::runtime::RuntimeMetrics, alive: usize) {
        tokio::time::timeout(Duration::from_secs(30), async {
            while runtime.num_alive_tasks() > alive {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("a pulse's stop task did not end");
    }

    #[tokio::test]
    async fn a_pulse_ending_leaves_a_pulse_in_another_direction_guiding() {
        // Each direction keeps its own pulse (PG2): East's stop, which ends
        // after West has started, leaves West guiding.
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default());
        let runtime = tokio::runtime::Handle::current().metrics();
        let idle = runtime.num_alive_tasks();
        device
            .pulse_guide(GuideDirection::East, Duration::from_millis(300))
            .await
            .unwrap();
        device
            .pulse_guide(GuideDirection::West, Duration::from_mins(1))
            .await
            .unwrap();
        stops_ended(&runtime, idle + 1).await;
        assert!(
            device.is_pulse_guiding().await.unwrap(),
            "East's stop ended West's IsPulseGuiding"
        );
        assert!(
            device.state.pulses.lock().slot(St4::East).is_none(),
            "East's stop left its pulse recorded"
        );
        assert_eq!(
            handle.pulse_calls(),
            [
                PulseCall::On(St4::East),
                PulseCall::On(St4::West),
                PulseCall::Off(St4::East)
            ]
        );
    }

    #[tokio::test]
    async fn a_short_pulse_on_one_axis_leaves_a_longer_one_guiding() {
        // A client may pulse both axes at once; the shorter pulse ending does
        // not end IsPulseGuiding for the longer one (PG2).
        let (device, _handle) = connected_device_with_handle(MockCameraHandle::default());
        let runtime = tokio::runtime::Handle::current().metrics();
        let idle = runtime.num_alive_tasks();
        device
            .pulse_guide(GuideDirection::North, Duration::from_mins(1))
            .await
            .unwrap();
        device
            .pulse_guide(GuideDirection::East, Duration::from_millis(20))
            .await
            .unwrap();
        stops_ended(&runtime, idle + 1).await;
        assert!(
            device.is_pulse_guiding().await.unwrap(),
            "East's stop ended North's IsPulseGuiding"
        );
    }

    #[tokio::test]
    async fn a_late_stop_does_not_cut_the_next_pulse_in_its_direction() {
        // The next pulse starts once IsPulseGuiding reads false, which can be
        // while the last pulse's stop is still at the camera, and can go the
        // same way. The stop reaches the camera first and the next pulse's
        // start after it, so the line is on for the next pulse (PG2). The
        // gate holds the first stop at the camera; the second pulse has 50 ms
        // to overtake it, as it could without the pulse order.
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default());
        let runtime = tokio::runtime::Handle::current().metrics();
        let idle = runtime.num_alive_tasks();
        handle.set_pulse_off_gate(true);
        device
            .pulse_guide(GuideDirection::West, Duration::from_millis(20))
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(30), async {
            while handle.pulse_offs_begun() == 0 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("the first pulse's stop did not begin");
        // The deadline ends the pulse's IsPulseGuiding, not its stop.
        assert!(!device.is_pulse_guiding().await.unwrap());
        let (second, ()) = tokio::join!(
            device.pulse_guide(GuideDirection::West, Duration::from_mins(1)),
            async {
                tokio::time::sleep(Duration::from_millis(50)).await;
                handle.set_pulse_off_gate(false);
            }
        );
        second.unwrap();
        stops_ended(&runtime, idle + 1).await;
        assert_eq!(
            handle.pulse_calls(),
            [
                PulseCall::On(St4::West),
                PulseCall::Off(St4::West),
                PulseCall::On(St4::West)
            ],
            "the first pulse's stop reached the camera after the second pulse's start"
        );
        assert!(device.is_pulse_guiding().await.unwrap());
    }

    #[tokio::test]
    async fn a_pulse_started_during_one_in_its_direction_keeps_the_line_on() {
        // A client may start a pulse in a direction already guiding. The
        // earlier pulse's stop leaves the line to the newer pulse, whose own
        // stop ends it (PG2). Whichever takes the pulse order first, the line
        // is on once the earlier stop is done.
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default());
        let runtime = tokio::runtime::Handle::current().metrics();
        let idle = runtime.num_alive_tasks();
        device
            .pulse_guide(GuideDirection::West, Duration::from_millis(300))
            .await
            .unwrap();
        device
            .pulse_guide(GuideDirection::West, Duration::from_mins(1))
            .await
            .unwrap();
        stops_ended(&runtime, idle + 1).await;
        assert_eq!(
            handle.pulse_calls().last(),
            Some(&PulseCall::On(St4::West)),
            "the earlier pulse's stop ended the newer pulse at the camera"
        );
        assert!(device.is_pulse_guiding().await.unwrap());
    }

    #[tokio::test]
    async fn pulse_guide_not_implemented_without_st4() {
        let device = connected_device(MockCameraHandle::default().without_st4());
        assert!(!device.can_pulse_guide().await.unwrap());
        assert_eq!(
            device
                .pulse_guide(GuideDirection::North, Duration::from_millis(1))
                .await
                .unwrap_err()
                .code,
            ASCOMErrorCode::NOT_IMPLEMENTED
        );
    }

    #[tokio::test]
    async fn pulse_guide_disconnected_is_not_connected() {
        let device = ZwoCamera::new(
            Arc::new(MockCameraHandle::default()),
            None,
            MaxAduReporting::default(),
        );
        assert_eq!(
            device
                .pulse_guide(GuideDirection::North, Duration::from_millis(1))
                .await
                .unwrap_err()
                .code,
            ASCOMErrorCode::NOT_CONNECTED
        );
    }

    /// A disconnect and reconnect mid-exposure releases the in-flight slot
    /// (`reset_exposure_state`) while the aborted capture is still draining, so
    /// the next `StartExposure` runs alongside it. The disconnect's abort has to
    /// survive that: with one stop signal shared by the handle, the second
    /// capture would reset it, and the first would run on to completion against
    /// the camera the reconnect had just reopened — the *new* exposure's camera.
    #[tokio::test]
    async fn a_reconnect_does_not_erase_a_superseded_captures_abort() {
        let handle = Arc::new(MockCameraHandle::default());
        // Hold each capture before it can read its stop signal, so the
        // interleaving is forced rather than raced.
        handle.set_capture_gate(true);
        let device = ZwoCamera::new(handle.clone(), None, MaxAduReporting::default());
        device.connect().unwrap();
        device.set_num_x(64).await.unwrap();
        device.set_num_y(48).await.unwrap();
        device
            .start_exposure(Duration::from_secs(5), true)
            .await
            .unwrap();
        wait_captures_started(&handle, 1).await;

        device.set_connected(false).await.unwrap();
        device.set_connected(true).await.unwrap();
        // Connect resets the ROI to the full frame; keep the second exposure as
        // small as the first.
        device.set_num_x(64).await.unwrap();
        device.set_num_y(48).await.unwrap();
        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        wait_captures_started(&handle, 2).await;

        handle.set_capture_gate(false);
        wait_image_ready(&device).await;
        wait_captures_finished(&handle, 2).await;
        assert_eq!(
            handle.capture_outcomes(),
            vec![Some(CaptureOutcome::Aborted), Some(CaptureOutcome::Frame)],
            "the superseded capture must still see the disconnect's abort"
        );
        device.image_array().await.unwrap();
    }

    /// The same drain must not release the in-flight slot the exposure that
    /// replaced it now owns — the device would report `Idle` mid-exposure and
    /// admit a third capture alongside the running one.
    #[tokio::test]
    async fn a_superseded_capture_does_not_release_the_new_exposures_slot() {
        let handle = Arc::new(MockCameraHandle::default());
        handle.set_capture_gate(true);
        let device = ZwoCamera::new(handle.clone(), None, MaxAduReporting::default());
        device.connect().unwrap();
        device.set_num_x(64).await.unwrap();
        device.set_num_y(48).await.unwrap();
        device
            .start_exposure(Duration::from_secs(5), true)
            .await
            .unwrap();
        wait_captures_started(&handle, 1).await;

        device.set_connected(false).await.unwrap();
        device.set_connected(true).await.unwrap();
        device.set_num_x(64).await.unwrap();
        device.set_num_y(48).await.unwrap();
        // The second exposure stays in flight while the first drains — held,
        // not timed, so no stall of the runner can end it under the window.
        let _hold = handle.hold_captures();
        device
            .start_exposure(Duration::from_secs(5), true)
            .await
            .unwrap();
        wait_captures_started(&handle, 2).await;

        handle.set_capture_gate(false);
        tokio::time::timeout(Duration::from_secs(30), async {
            while handle.capture_outcomes().first() != Some(&Some(CaptureOutcome::Aborted)) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the superseded capture never drained, so the assertions below would not test the drain");
        // The drain's post-capture commit runs on the runtime some time after
        // its blocking task returns, so a single sample taken after a fixed nap
        // could sample before it and pass without testing anything. Watch the
        // whole window instead: with the flag released unconditionally the
        // drain clears it at *some* point inside this window, and one `Idle`
        // read is the failure. A longer window can only make the bug easier to
        // catch, never harder.
        for _ in 0..100 {
            assert_eq!(
                device.camera_state().await.unwrap(),
                CameraState::Exposing,
                "the superseded capture's drain released the running exposure's slot"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(
            device
                .start_exposure(Duration::from_millis(10), true)
                .await
                .unwrap_err()
                .code,
            ASCOMErrorCode::INVALID_OPERATION
        );
        device.abort_exposure().await.unwrap();
    }

    /// The in-flight claim and the capture's stop cell are one piece of
    /// state, so an abort can never reach a device that reports itself
    /// exposing and find nothing to signal. Held apart — a flag taken first, a
    /// cell installed a few statements later — that window is real, and an
    /// abort landing inside it is swallowed: the capture then runs out its
    /// whole deadline with the device still claimed, which is precisely the
    /// stall the per-capture cell exists to prevent.
    ///
    /// The interleaving is forced rather than raced. A parked thread holds a
    /// lock `start_exposure` writes on its way out, stalling it at a point that
    /// is inside that window when the two are held apart and safely after the
    /// claim when they are one — either way the device reports `Exposing`
    /// throughout, so the abort below is never a no-op on an idle device.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_abort_reaches_a_capture_the_claim_has_only_just_admitted() {
        let handle = MockCameraHandle::default();
        // Held, so a pass can only come from the abort reaching the capture,
        // never from waiting the capture out.
        let _hold = handle.hold_captures();
        let cam = connected_device(handle);
        cam.set_num_x(64).await.unwrap();
        cam.set_num_y(64).await.unwrap();

        let (parked, is_parked) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel();
        let state = Arc::clone(&cam.state);
        let stall = std::thread::spawn(move || {
            let _guard = state.last_exposure_start_time.lock();
            parked.send(()).unwrap();
            released.recv().unwrap();
        });
        is_parked.recv().unwrap();

        let starter = {
            let cam = cam.clone();
            tokio::spawn(async move { cam.start_exposure(Duration::from_secs(60), true).await })
        };
        wait_camera_state(&cam, CameraState::Exposing).await;
        cam.abort_exposure().await.unwrap();
        release.send(()).unwrap();
        stall.join().unwrap();
        starter.await.unwrap().unwrap();

        let drained = tokio::time::timeout(Duration::from_secs(30), async {
            while cam.state.exposure_in_flight() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .is_ok();
        assert!(!cam.image_ready().await.unwrap());
        // A swallowed abort leaves the capture held and the device claimed;
        // end it here so the device is handed back whichever way this went.
        cam.abort_exposure().await.unwrap();
        assert!(
            drained,
            "the abort never reached the capture: the device stayed claimed"
        );
    }

    #[tokio::test]
    async fn disconnect_cancels_in_flight_exposure() {
        let handle = Arc::new(MockCameraHandle::default());
        let _hold = handle.hold_captures();
        let device = ZwoCamera::new(
            Arc::<MockCameraHandle>::clone(&handle),
            None,
            MaxAduReporting::default(),
        );
        device.connect().unwrap();
        device.set_num_x(64).await.unwrap();
        device.set_num_y(48).await.unwrap();
        device
            .start_exposure(Duration::from_secs(5), true)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        device.set_connected(false).await.unwrap();
        assert!(!device.connected().await.unwrap());
        // The cancellation itself, asserted where it is actually visible: the
        // capture saw its stop and returned no frame. `ImageReady` cannot show
        // this — it is false while a capture is merely still running, and the
        // reconnect below would clear it either way.
        wait_captures_finished(&handle, 1).await;
        assert_eq!(
            handle.capture_outcomes(),
            vec![Some(CaptureOutcome::Aborted)],
            "the disconnect did not reach the in-flight capture"
        );
        // Its state is the ended session's, so it is not readable here at all
        // (E11); what it must not do is survive into the next session as a
        // frame nobody took.
        assert_eq!(
            device.image_ready().await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
        device.set_connected(true).await.unwrap();
        assert!(!device.image_ready().await.unwrap());
    }

    /// E11: the `Error` an E9 left behind belongs to the session that hit it.
    /// Reported across the disconnect it would tell a supervisor polling
    /// `CameraState` that a camera it cannot reach is faulted, and go on saying
    /// so until somebody reconnects the device — the state is cleared at the
    /// start of a connect (C3) and nowhere else.
    #[tokio::test]
    async fn an_errored_camera_answers_not_connected_once_disconnected() {
        let handle = Arc::new(MockCameraHandle::default());
        handle.fail_capture.store(true, Ordering::SeqCst);
        let device = ZwoCamera::new(handle.clone(), None, MaxAduReporting::default());
        device.set_connected(true).await.unwrap();
        device.set_num_x(64).await.unwrap();
        device.set_num_y(48).await.unwrap();
        device
            .start_exposure(Duration::from_millis(10), true)
            .await
            .unwrap();
        wait_camera_state(&device, CameraState::Error).await;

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

    /// E11 before there is any session at all: a device nobody has connected has
    /// no exposure state to report, and `VALUE_NOT_SET` (which says *this
    /// session has not exposed yet*) would be the wrong half of the answer.
    #[tokio::test]
    async fn the_exposure_state_surface_refuses_before_a_first_connect() {
        let device = ZwoCamera::new(
            Arc::new(MockCameraHandle::default()),
            None,
            MaxAduReporting::default(),
        );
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

    /// E12. `info` is cached at enumeration, so every one of these would
    /// otherwise answer from it while disconnected — describing a camera that
    /// may since have been unplugged, with nothing to tell the client apart
    /// from a live answer.
    #[tokio::test]
    async fn the_capability_surface_refuses_for_a_device_the_driver_does_not_hold() {
        let device = ZwoCamera::new(
            Arc::new(MockCameraHandle::default()),
            None,
            MaxAduReporting::default(),
        );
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
            device.can_pulse_guide().await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
        assert_eq!(
            device.can_abort_exposure().await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
        assert_eq!(
            device.can_stop_exposure().await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
        // The other half of the contract: what this driver never implements is
        // its own knowledge, so it answers with no device at all.
        assert!(!device.can_asymmetric_bin().await.unwrap());
    }

    /// The `IsPulseGuiding` half of E12, and the one with a live window: the
    /// deadline is cleared only at the start of a connect, so the pulse below
    /// is still "in flight" when the disconnect lands. Without the check this
    /// reports `true` for a camera nobody is connected to.
    #[tokio::test]
    async fn is_pulse_guiding_refuses_for_the_session_that_ended() {
        let device = connected_device(MockCameraHandle::default());
        device
            .pulse_guide(GuideDirection::North, Duration::from_mins(1))
            .await
            .unwrap();
        assert!(device.is_pulse_guiding().await.unwrap());
        device.set_connected(false).await.unwrap();
        assert_eq!(
            device.is_pulse_guiding().await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
        // The next session starts with no pulse: the connect clears the last
        // session's (C3).
        device.set_connected(true).await.unwrap();
        assert!(!device.is_pulse_guiding().await.unwrap());
    }

    // --- C6: a camera that has left the bus ---------------------------------

    /// A connected device whose camera has just left the bus, and the mock
    /// behind it. Nothing has reached the SDK since.
    fn departed_device() -> (ZwoCamera, Arc<MockCameraHandle>) {
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default());
        handle.leave_bus();
        (device, handle)
    }

    /// `Connected` is the driver's own record of the handle, so nothing
    /// changes the moment the camera goes: the members that never reach the
    /// SDK go on answering (C6's lazy check).
    #[tokio::test]
    async fn a_departed_camera_reads_connected_until_a_call_reaches_the_sdk() {
        let (device, _handle) = departed_device();
        assert!(device.connected().await.unwrap());
        assert_eq!(device.gain().await.unwrap(), 100);
    }

    /// The first SDK call after the camera leaves answers `NOT_CONNECTED`
    /// rather than its call site's code, and from then on the camera reads
    /// disconnected and the members served from cache refuse too (C6).
    #[tokio::test]
    async fn a_departed_camera_reads_disconnected_after_its_next_sdk_call() {
        let (device, _handle) = departed_device();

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
        assert_eq!(
            device.can_set_ccd_temperature().await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
    }

    /// What each member that reaches the SDK answers on a departed camera.
    /// Each runs on a fresh device, since the first one to answer ends the
    /// session for the rest. With `unmarked`, the removal leaves no lost
    /// mark behind.
    async fn departure_answers(unmarked: bool) -> Vec<(&'static str, ASCOMError)> {
        let device = || {
            let (device, handle) = departed_device();
            if unmarked {
                handle.answer_removals_unmarked();
            }
            device
        };
        vec![
            (
                "CCDTemperature",
                device().ccd_temperature().await.unwrap_err(),
            ),
            ("CoolerOn", device().cooler_on().await.unwrap_err()),
            ("CoolerPower", device().cooler_power().await.unwrap_err()),
            (
                "set CoolerOn",
                device().set_cooler_on(true).await.unwrap_err(),
            ),
            (
                "SetCCDTemperature",
                device().set_ccd_temperature().await.unwrap_err(),
            ),
            (
                "set SetCCDTemperature",
                device().set_set_ccd_temperature(-10.0).await.unwrap_err(),
            ),
            (
                "ElectronsPerADU",
                device().electrons_per_adu().await.unwrap_err(),
            ),
            (
                "PulseGuide",
                device()
                    .pulse_guide(GuideDirection::North, Duration::from_millis(1))
                    .await
                    .unwrap_err(),
            ),
        ]
    }

    /// Every member that reaches the SDK reports a departure as the
    /// disconnect it is, whatever code its call site gives any other failure
    /// (C6): `UNSPECIFIED_ERROR` for `CCDTemperature`, `INVALID_VALUE` for
    /// the cooler reads, `INVALID_OPERATION` for the setters,
    /// `ElectronsPerADU` and `PulseGuide`.
    #[tokio::test]
    async fn every_member_that_reaches_the_sdk_reports_a_departure_as_not_connected() {
        for (member, err) in departure_answers(false).await {
            assert_eq!(err.code, ASCOMErrorCode::NOT_CONNECTED, "{member}");
        }
    }

    /// A member the SDK answered `CAMERA_REMOVED` says so from that answer,
    /// not from the session's mark. A reconnect can clear the mark between
    /// the answer and the member's look at the session, which the mock
    /// models by never setting it (C6).
    #[tokio::test]
    async fn a_departure_answers_not_connected_though_the_lost_mark_is_gone() {
        for (member, err) in departure_answers(true).await {
            assert_eq!(err.code, ASCOMErrorCode::NOT_CONNECTED, "{member}");
        }
    }

    /// The other side of the rule: a failure that is not the SDK reporting
    /// the camera removed is that failure, and the session survives it (C6).
    #[tokio::test]
    async fn an_sdk_failure_on_a_camera_still_on_the_bus_leaves_it_connected() {
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default());
        handle.refuse_reads(ControlType::Temperature, true);

        let err = device.ccd_temperature().await.unwrap_err();

        assert_eq!(err.code, UNSPECIFIED_ERROR);
        assert!(device.connected().await.unwrap());
    }

    /// A capture whose camera leaves mid-frame finds out when its readout
    /// reaches the SDK, and the session reads disconnected with no client
    /// call — rather than `CameraState == Error` on a camera that is not
    /// there (C6, E9).
    #[tokio::test]
    async fn a_capture_whose_camera_leaves_mid_frame_reads_disconnected() {
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default());
        let hold = handle.hold_captures();
        device.set_num_x(64).await.unwrap();
        device.set_num_y(48).await.unwrap();
        device
            .start_exposure(Duration::from_millis(300), true)
            .await
            .unwrap();
        // The arm's gain and offset writes: the camera leaves after them,
        // inside the integration, not before the capture reached it.
        wait_control_writes(&handle, 2).await;

        handle.leave_bus();
        // The integration ends, and its readout finds the camera gone.
        drop(hold);

        wait_captures_finished(&handle, 1).await;
        assert_eq!(
            handle.capture_outcomes(),
            vec![Some(CaptureOutcome::Failed)]
        );
        assert!(!device.connected().await.unwrap());
        assert_eq!(
            device.camera_state().await.unwrap_err().code,
            ASCOMErrorCode::NOT_CONNECTED
        );
    }

    /// A camera that leaves during the connect handshake fails the connect
    /// (C2), though the read that met the removal, the gain here, is one the
    /// handshake can do without. The session is lost by then, and a connect
    /// does not hand one out (C6).
    #[tokio::test]
    async fn a_camera_that_leaves_during_the_connect_handshake_fails_the_connect() {
        let handle = Arc::new(MockCameraHandle::default());
        let device = ZwoCamera::new(
            Arc::<MockCameraHandle>::clone(&handle),
            None,
            MaxAduReporting::default(),
        );
        // `ASIGetControlCaps` answers; the gain read after it meets the removal.
        handle.leave_bus_after(1);

        let err = device.set_connected(true).await.unwrap_err();

        assert_eq!(err.code, ASCOMErrorCode::NOT_CONNECTED);
        assert!(!handle.is_open(), "a failed connect closes what it opened");
        assert!(!device.connected().await.unwrap());
    }

    /// `Connected = false` on a departed camera releases it and succeeds
    /// (C6): the driver closes nothing on its own, so this is what lets the
    /// handle go.
    #[tokio::test]
    async fn disconnecting_a_departed_camera_releases_it() {
        let (device, handle) = departed_device();
        device.ccd_temperature().await.unwrap_err();
        assert!(handle.is_open(), "lost is not closed");

        device.set_connected(false).await.unwrap();

        assert!(!handle.is_open());
        assert!(!device.connected().await.unwrap());
    }

    /// `Connected = true` on a departed camera releases the lost session and
    /// connects afresh, which fails while the camera is gone (C2) — never
    /// answering `Ok` with the lost session still held (C6).
    #[tokio::test]
    async fn reconnecting_a_departed_camera_fails_while_it_is_gone() {
        let (device, handle) = departed_device();
        device.ccd_temperature().await.unwrap_err();

        let err = device.set_connected(true).await.unwrap_err();

        assert_eq!(err.code, ASCOMErrorCode::NOT_CONNECTED);
        assert!(!handle.is_open());
        assert!(!device.connected().await.unwrap());
    }

    /// Two `Connected = true` requests after a departure run one after the
    /// other, and the second finds the session the first opened. One fresh
    /// open, then, and not a second release with another `ASIInitCamera`
    /// that would reset the cooler the first session had just come up with
    /// (C5, C6). The test holds the lifecycle lock while both requests pass
    /// their lock-free check, which reads the lost session, so both are
    /// queued behind it when it is let go.
    #[tokio::test]
    #[expect(
        clippy::await_holding_lock,
        reason = "held across the yields on purpose, so both requests queue behind it; only their blocking tasks, on other threads, take it"
    )]
    async fn concurrent_reconnects_after_a_departure_open_one_fresh_session() {
        let (device, handle) = departed_device();
        device.ccd_temperature().await.unwrap_err();
        handle.return_to_bus();
        let opens = handle.opens();

        let held = device.state.lifecycle_lock.lock();
        let requests = [(), ()].map(|()| {
            let device = device.clone();
            tokio::spawn(async move { device.set_connected(true).await })
        });
        // Current-thread runtime: each yield runs both spawned requests up to
        // their blocking transition, which waits on the lock held here.
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        drop(held);
        for request in requests {
            request.await.expect("request task").unwrap();
        }

        assert_eq!(handle.opens(), opens + 1, "one fresh session, opened once");
        assert!(device.connected().await.unwrap());
    }

    /// Once the camera is back, a reconnect is a fresh session: the gain is
    /// reseeded from the camera rather than kept from the lost one (GO4), and
    /// the session is not marked lost (C6).
    #[tokio::test]
    async fn reconnecting_once_the_camera_returns_starts_a_fresh_session() {
        let (device, handle) = connected_device_with_handle(MockCameraHandle::default());
        device.set_gain(300).await.unwrap();
        handle.leave_bus();
        device.ccd_temperature().await.unwrap_err();
        handle.return_to_bus();

        device.set_connected(true).await.unwrap();

        assert!(device.connected().await.unwrap());
        assert!(!handle.is_lost());
        assert_eq!(
            device.gain().await.unwrap(),
            100,
            "the lost session's unarmed gain must not survive the reconnect"
        );
    }
}
