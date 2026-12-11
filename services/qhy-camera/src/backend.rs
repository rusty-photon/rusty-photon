//! The SDK seam: thin traits over the blocking `qhyccd-rs` `Camera` / `FilterWheel`
//! surface the ASCOM devices use, plus production wrappers and a test mock.
//!
//! Why a seam: `qhyccd-rs` returns its own typed `qhyccd_rs::QHYError` and (for the
//! real backend) talks FFI. Funneling every SDK call through [`CameraHandle`] /
//! [`FilterWheelHandle`] (1) collapses that error into a typed [`BackendError`] at
//! one boundary, (2) lets the
//! ASCOM device hold an `Arc<dyn CameraHandle>` so unit tests can substitute a mock
//! with neither hardware nor the simulation runtime, and (3) keeps the `ControlType`
//! vocabulary in one place. Production impls wrap the real `qhyccd-rs` handles
//! (which are `Clone` over an internal `Arc`, so cloning shares the open camera).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use parking_lot::Mutex;
use qhyccd_rs::{CCDChipArea, CCDChipInfo, CfwStatus, ControlType, MechanicalShutter, StreamMode};
use tracing::{debug, warn};

/// A QHYCCD SDK call failed. Carries the underlying error message; the ASCOM
/// device decides the `ASCOMError` per call site (the SDK error kind does not
/// map 1:1 to an ASCOM code).
#[derive(Debug, Clone, thiserror::Error)]
#[error("{0}")]
pub struct BackendError(pub String);

impl BackendError {
    /// Collapse any `Display` error (a `qhyccd-rs` `QHYError`) into the typed seam
    /// error; the `{:#}` alternate format lets a chained error print full context.
    fn from_err(err: impl std::fmt::Display) -> Self {
        Self(format!("{err:#}"))
    }
}

type BackendResult<T> = std::result::Result<T, BackendError>;

/// A downloaded frame the service owns: the pixel bytes plus the dimensions
/// `qhyccd-rs` reports.
///
/// `qhyccd-rs` writes pixels into a caller-owned buffer and returns only a
/// [`qhyccd_rs::FrameInfo`]; this pairs that buffer with the metadata as the
/// currency between [`CameraHandle::get_single_frame`] and the ASCOM device's
/// image conversion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageData {
    /// raw pixel bytes (`bits_per_pixel` / `channels` describe the layout)
    pub data: Vec<u8>,
    /// image width in pixels
    pub width: u32,
    /// image height in pixels
    pub height: u32,
    /// bits per pixel (8 or 16)
    pub bits_per_pixel: u32,
    /// channel count (1 mono, 3 debayered colour)
    pub channels: u32,
}

/// What a presence question settled (C9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// The camera answered for the control every connect requires.
    Present,
    /// The connection is lost: the camera has left the bus.
    Lost,
    /// No verdict: a connect, disconnect or readout-mode change holds the
    /// connection, or the asking device does not hold the handle. An "absent"
    /// heard meanwhile is no more a fact than one from a departed camera.
    Withheld,
}

/// The blocking camera operations the ASCOM `Camera` device drives. Every method
/// is synchronous (the SDK is blocking C FFI); the device offloads the long
/// exposure calls onto `spawn_blocking`.
pub trait CameraHandle: std::fmt::Debug + Send + Sync {
    /// SDK camera id (e.g. `"SIM-QHY178M"` / `"QHY600M-<serial>"`).
    fn id(&self) -> String;

    /// Open this handle's logical connection (a no-op if already open).
    ///
    /// # Errors
    ///
    /// Returns a [`BackendError`] if the SDK cannot open the camera; the
    /// handle stays closed.
    fn open(&self) -> BackendResult<()>;
    /// Close this handle's logical connection (a no-op if not open).
    ///
    /// # Errors
    ///
    /// Returns a [`BackendError`] if the SDK's close fails; the handle counts
    /// as closed regardless.
    fn close(&self) -> BackendResult<()>;
    /// Whether this handle's logical connection is open.
    ///
    /// # Errors
    ///
    /// Never fails in either shipped handle — both answer from their own
    /// connected flag rather than asking the SDK.
    fn is_open(&self) -> BackendResult<bool>;
    /// Whether the device behind this handle's physical connection has left the
    /// bus since that connection was opened (C9). A lost handle may still be
    /// [`open`](Self::is_open) — nothing closes it but a disconnect.
    fn is_lost(&self) -> bool;
    /// Ask whether the device is still on the bus, and mark the physical
    /// connection lost if it is not (C9). Called after an SDK call fails and
    /// after a capability probe, from the thread that made the call. Gives no
    /// verdict on a handle that is not open, or while a connect, disconnect or
    /// readout-mode change holds the [`lifecycle_lock`](Self::lifecycle_lock).
    ///
    /// Returns what the question settled. A request that asked answers from
    /// this rather than from a later read of the connection, which a release
    /// and reconnect by another client may already have replaced.
    fn verify_presence(&self) -> Verdict;
    /// Which physical open the connection behind this handle is on. A request
    /// compares it across its SDK call and its question, so a failure on a
    /// handle a reconnect has since replaced is not judged by the new one.
    fn generation(&self) -> u64;
    /// The connect/disconnect lock for the *physical* connection behind this
    /// handle, shared with any other ASCOM device on it (C8).
    fn lifecycle_lock(&self) -> &tokio::sync::Mutex<()>;
    /// Run the SDK's initialisation (`InitQHYCCD`), which is also where a
    /// selected readout mode reaches the camera (RM1). The SDK reports success
    /// even when its model-specific part fails, so a caller that needs to know
    /// checks the camera's state afterwards (RM3).
    ///
    /// # Errors
    ///
    /// Returns a [`BackendError`] if the camera is not open or the SDK's init
    /// reports a failure.
    fn init(&self) -> BackendResult<()>;

    /// Force single-frame (long-exposure) stream mode.
    ///
    /// # Errors
    ///
    /// Returns a [`BackendError`] if the camera is not open or the SDK rejects
    /// the mode.
    fn set_stream_mode_single(&self) -> BackendResult<()>;
    /// Select readout mode `mode` (an index into the SDK's mode list). The SDK
    /// only records it: the camera is switched by the next [`Self::init`].
    ///
    /// # Errors
    ///
    /// Returns a [`BackendError`] if the camera is not open or the SDK rejects
    /// `mode`.
    fn set_readout_mode(&self, mode: u32) -> BackendResult<()>;
    /// The readout mode index the SDK last recorded — which, until an init has
    /// applied it, need not be the mode the camera is in.
    ///
    /// # Errors
    ///
    /// Returns a [`BackendError`] if the camera is not open or the SDK read
    /// fails.
    fn get_readout_mode(&self) -> BackendResult<u32>;
    /// How many readout modes the SDK lists for this model.
    ///
    /// # Errors
    ///
    /// Returns a [`BackendError`] if the camera is not open or the SDK read
    /// fails.
    fn get_number_of_readout_modes(&self) -> BackendResult<u32>;
    /// The SDK's name for readout mode `index`.
    ///
    /// # Errors
    ///
    /// Returns a [`BackendError`] if the camera is not open or the SDK cannot
    /// answer for `index` — an `index` past its mode count included.
    fn get_readout_mode_name(&self, index: u32) -> BackendResult<String>;

    /// Force 16-bit USB transfer (`ControlType::TransferBit`).
    ///
    /// # Errors
    ///
    /// Returns a [`BackendError`] if the camera is not open, the model has no
    /// `TransferBit` control, or the SDK rejects the write.
    fn set_transfer_bit_16(&self) -> BackendResult<()>;

    /// The SDK's model string.
    ///
    /// # Errors
    ///
    /// Returns a [`BackendError`] if the camera is not open or the SDK read
    /// fails.
    fn get_model(&self) -> BackendResult<String>;
    /// The sensor's chip, pixel, and image dimensions and bit depth
    /// ([`CCDChipInfo`]).
    ///
    /// # Errors
    ///
    /// Returns a [`BackendError`] if the camera is not open or the SDK read
    /// fails.
    fn get_ccd_info(&self) -> BackendResult<CCDChipInfo>;
    /// The sensor's effective (usable) area.
    ///
    /// # Errors
    ///
    /// Returns a [`BackendError`] if the camera is not open or the SDK read
    /// fails.
    fn get_effective_area(&self) -> BackendResult<CCDChipArea>;

    /// `Some(value)` when the control exists. For `ControlType::CamColor` the value is
    /// the Bayer-pattern discriminant; for other controls it is a presence flag.
    fn is_control_available(&self, control: ControlType) -> Option<u32>;
    /// Read `control`'s current value.
    ///
    /// # Errors
    ///
    /// Returns a [`BackendError`] if the camera is not open or the SDK cannot
    /// read `control` (a control the model lacks included).
    fn get_parameter(&self, control: ControlType) -> BackendResult<f64>;
    /// `(min, max, step)` for `control`.
    ///
    /// # Errors
    ///
    /// Returns a [`BackendError`] if the camera is not open or the SDK reports
    /// no range for `control`.
    fn get_parameter_min_max_step(&self, control: ControlType) -> BackendResult<(f64, f64, f64)>;
    /// Write `value` to `control`.
    ///
    /// # Errors
    ///
    /// Returns a [`BackendError`] if the camera is not open or the SDK refuses
    /// the write.
    fn set_parameter(&self, control: ControlType, value: f64) -> BackendResult<()>;

    // Typed accessors — the routine surface for the well-known controls, so the
    // device logic reads `handle.gain()` rather than `handle.get_parameter(
    // ControlType::Gain)`. Provided as defaults over the generic methods above
    // (mirroring `qhyccd_rs::Camera`'s own accessors), so every impl — the
    // production wrapper and the hand-written test mock — inherits them, and a
    // mock's per-control setup answers them. The generic `get_parameter` /
    // `set_parameter` serve any control without a dedicated accessor, and
    // `is_control_available` the capability *probes*.

    /// Current sensor gain (`ControlType::Gain`).
    ///
    /// # Errors
    ///
    /// [`Self::get_parameter`]'s.
    fn gain(&self) -> BackendResult<f64> {
        self.get_parameter(ControlType::Gain)
    }
    /// Set the sensor gain (`ControlType::Gain`).
    ///
    /// # Errors
    ///
    /// [`Self::set_parameter`]'s.
    fn set_gain(&self, gain: f64) -> BackendResult<()> {
        self.set_parameter(ControlType::Gain, gain)
    }
    /// `(min, max, step)` for gain (`ControlType::Gain`).
    ///
    /// # Errors
    ///
    /// [`Self::get_parameter_min_max_step`]'s.
    fn gain_range(&self) -> BackendResult<(f64, f64, f64)> {
        self.get_parameter_min_max_step(ControlType::Gain)
    }
    /// Current sensor offset / black level (`ControlType::Offset`).
    ///
    /// # Errors
    ///
    /// [`Self::get_parameter`]'s.
    fn offset(&self) -> BackendResult<f64> {
        self.get_parameter(ControlType::Offset)
    }
    /// Set the sensor offset / black level (`ControlType::Offset`).
    ///
    /// # Errors
    ///
    /// [`Self::set_parameter`]'s.
    fn set_offset(&self, offset: f64) -> BackendResult<()> {
        self.set_parameter(ControlType::Offset, offset)
    }
    /// `(min, max, step)` for offset (`ControlType::Offset`).
    ///
    /// # Errors
    ///
    /// [`Self::get_parameter_min_max_step`]'s.
    fn offset_range(&self) -> BackendResult<(f64, f64, f64)> {
        self.get_parameter_min_max_step(ControlType::Offset)
    }
    /// Set the exposure time in microseconds (`ControlType::Exposure`).
    ///
    /// # Errors
    ///
    /// [`Self::set_parameter`]'s.
    fn set_exposure_us(&self, exposure_us: f64) -> BackendResult<()> {
        self.set_parameter(ControlType::Exposure, exposure_us)
    }
    /// `(min, max, step)` for exposure in microseconds (`ControlType::Exposure`).
    ///
    /// # Errors
    ///
    /// [`Self::get_parameter_min_max_step`]'s.
    fn exposure_range_us(&self) -> BackendResult<(f64, f64, f64)> {
        self.get_parameter_min_max_step(ControlType::Exposure)
    }
    /// Current sensor temperature in °C (`ControlType::CurTemp`).
    ///
    /// # Errors
    ///
    /// [`Self::get_parameter`]'s.
    fn current_temperature_celsius(&self) -> BackendResult<f64> {
        self.get_parameter(ControlType::CurTemp)
    }
    /// Engage the cooler's auto-regulation to `celsius` (`ControlType::Cooler`).
    ///
    /// # Errors
    ///
    /// [`Self::set_parameter`]'s.
    fn set_target_temperature_celsius(&self, celsius: f64) -> BackendResult<()> {
        self.set_parameter(ControlType::Cooler, celsius)
    }
    /// Set a fixed manual cooler duty cycle (`ControlType::ManualPWM`); `0.0`
    /// stops the cooler.
    ///
    /// # Errors
    ///
    /// [`Self::set_parameter`]'s.
    fn set_manual_cooler_pwm(&self, pwm: f64) -> BackendResult<()> {
        self.set_parameter(ControlType::ManualPWM, pwm)
    }
    /// Current cooler power as the raw SDK PWM, 0–255 (`ControlType::CurPWM`).
    ///
    /// # Errors
    ///
    /// [`Self::get_parameter`]'s.
    fn cooler_power_raw(&self) -> BackendResult<f64> {
        self.get_parameter(ControlType::CurPWM)
    }

    /// Set the binning factors.
    ///
    /// # Errors
    ///
    /// Returns a [`BackendError`] if the camera is not open or the SDK rejects
    /// the binning.
    fn set_bin_mode(&self, bin_x: u32, bin_y: u32) -> BackendResult<()>;
    /// Set the sub-frame to read out.
    ///
    /// # Errors
    ///
    /// Returns a [`BackendError`] if the camera is not open or the SDK rejects
    /// the area.
    fn set_roi(&self, area: CCDChipArea) -> BackendResult<()>;
    /// The sub-frame the SDK will actually read out — what a [`set_roi`]
    /// request became after the SDK adjusted it to the sensor's readout.
    ///
    /// # Errors
    ///
    /// Returns a [`BackendError`] if the camera is not open or the SDK read
    /// fails.
    ///
    /// [`set_roi`]: Self::set_roi
    fn get_current_roi(&self) -> BackendResult<CCDChipArea>;

    /// Begin integrating one frame at the exposure set via
    /// [`Self::set_exposure_us`].
    ///
    /// # Errors
    ///
    /// Returns a [`BackendError`] if the camera is not open or the SDK cannot
    /// start the exposure.
    fn start_single_frame_exposure(&self) -> BackendResult<()>;
    /// The byte length of the frame the current settings produce.
    ///
    /// # Errors
    ///
    /// Returns a [`BackendError`] if the camera is not open or the SDK read
    /// fails.
    fn get_image_size(&self) -> BackendResult<usize>;
    /// Download the exposed frame into a fresh `buffer_size`-byte buffer.
    ///
    /// # Errors
    ///
    /// Returns a [`BackendError`] if the camera is not open, `buffer_size` is
    /// smaller than the frame the SDK reports, or the download fails.
    fn get_single_frame(&self, buffer_size: usize) -> BackendResult<ImageData>;
    /// Microseconds of integration still to run.
    ///
    /// # Errors
    ///
    /// Returns a [`BackendError`] if the camera is not open or the SDK read
    /// fails.
    fn get_remaining_exposure_us(&self) -> BackendResult<u32>;
    /// Abort the in-flight exposure and its readout.
    ///
    /// # Errors
    ///
    /// Returns a [`BackendError`] if the camera is not open or the SDK cannot
    /// abort.
    fn abort_exposure_and_readout(&self) -> BackendResult<()>;

    /// Command the mechanical shutter (`ControlQHYCCDShutter`), on a camera
    /// that has one (`CamMechanicalShutter`).
    ///
    /// # Errors
    ///
    /// Returns a [`BackendError`] if the camera is not open or the SDK refuses
    /// the command.
    fn set_shutter(&self, shutter: MechanicalShutter) -> BackendResult<()>;
    /// The status `GetQHYCCDShutterStatus` reports, raw.
    ///
    /// # Errors
    ///
    /// Returns a [`BackendError`] if the camera is not open or the SDK read
    /// fails.
    fn shutter_status(&self) -> BackendResult<u32>;
}

/// The CFW operations the ASCOM `FilterWheel` device drives.
pub trait FilterWheelHandle: std::fmt::Debug + Send + Sync {
    /// SDK id of the camera the wheel is driven through.
    fn id(&self) -> String;
    /// Open this handle's logical connection (a no-op if already open).
    ///
    /// # Errors
    ///
    /// Returns a [`BackendError`] if the SDK cannot open the camera the wheel
    /// hangs off; the handle stays closed.
    fn open(&self) -> BackendResult<()>;
    /// Close this handle's logical connection (a no-op if not open).
    ///
    /// # Errors
    ///
    /// Returns a [`BackendError`] if the SDK's close fails; the handle counts
    /// as closed regardless.
    fn close(&self) -> BackendResult<()>;
    /// Whether this handle's logical connection is open.
    ///
    /// # Errors
    ///
    /// Never fails in either shipped handle — both answer from their own
    /// connected flag rather than asking the SDK.
    fn is_open(&self) -> BackendResult<bool>;
    /// Whether the camera the wheel hangs off has left the bus since its
    /// physical connection was opened (C9, FW4).
    fn is_lost(&self) -> bool;
    /// [`CameraHandle::verify_presence`], asked from the wheel's side of the
    /// shared connection.
    fn verify_presence(&self) -> Verdict;
    /// [`CameraHandle::generation`], for the wheel.
    fn generation(&self) -> u64;
    /// The connect/disconnect lock for the *physical* connection behind this
    /// handle, shared with the Camera device driven through it (C8).
    fn lifecycle_lock(&self) -> &tokio::sync::Mutex<()>;
    /// Number of slots (via `ControlType::CfwSlotsNum`).
    ///
    /// # Errors
    ///
    /// Returns a [`BackendError`] if the camera is not open, has no slot-count
    /// control, or the SDK read fails.
    fn get_number_of_filters(&self) -> BackendResult<u32>;
    /// What the wheel's status reports: the 0-indexed slot it names, or that
    /// the wheel is moving. On the Linux SDK a moving wheel names a slot too
    /// (see [`CfwStatus`]).
    ///
    /// # Errors
    ///
    /// Returns a [`BackendError`] if the camera is not open, reports no wheel
    /// (no `CfwPort` control), or the SDK read fails.
    fn get_position(&self) -> BackendResult<CfwStatus>;
    /// Command a move to a 0-indexed slot.
    ///
    /// # Errors
    ///
    /// Returns a [`BackendError`] if the camera is not open, reports no wheel
    /// (no `CfwPort` control), or the SDK refuses the move.
    fn set_position(&self, position: u32) -> BackendResult<()>;
}

// --- production wrappers over qhyccd-rs ----------------------------------------

/// One physical QHYCCD connection shared by the Camera and (when present) the
/// `FilterWheel` ASCOM devices that map to the same SDK id.
///
/// A QHY CFW is wired to the camera's USB and driven through the camera handle
/// (`ControlType::CfwPort`), so both ASCOM devices must talk to ONE physical
/// `OpenQHYCCD` handle. We refcount logical connects and only `CloseQHYCCD` on
/// the LAST disconnect: opening the same camera id as two handles and closing
/// either one tears down the shared physical device and breaks the other
/// (confirmed on real hardware 2026-06-18 — see `docs/services/qhy-camera.md`
/// "Camera + CFW share one physical handle").
#[derive(Debug)]
pub struct SharedCameraConnection {
    camera: qhyccd_rs::Camera,
    /// Count of logically-connected ASCOM devices (camera + CFW) holding the
    /// physical handle open. Opens once on 0 → 1 and closes on 1 → 0.
    refs: Mutex<u32>,
    /// Serializes connect/disconnect across **both** ASCOM devices on this
    /// physical connection (C8).
    ///
    /// It lives here rather than on either device because here is what the two
    /// share. A lock per device orders each device's own requests and leaves the
    /// pair free to handshake at once — a camera connect asking
    /// `SetQHYCCDStreamMode` / `InitQHYCCD` while the wheel's asks
    /// `CfwSlotsNum`, down one `OpenQHYCCD`. [`Self::refs`] is no substitute: it
    /// serializes the open and the close themselves, not the handshakes either
    /// side of them.
    ///
    /// `tokio`'s rather than `parking_lot`'s because a connect handshake is
    /// awaited. It is taken by `set_connected` and by the camera's readout-mode
    /// change — which runs `InitQHYCCD` too — and by nothing else, so a
    /// `Connected` read never queues behind it. [`Self::verify_presence`] only
    /// tries it.
    lifecycle: tokio::sync::Mutex<()>,
    /// Set once the device behind the open handle has left the bus (C9), and
    /// cleared by the next physical open. Read by both devices' handles, so the
    /// camera and the CFW go from connected to disconnected together whichever
    /// of them noticed.
    lost: AtomicBool,
    /// Serializes presence checks (C9). A check holds the lifecycle lock while
    /// its probe runs, so a second check that only tried that lock would read
    /// the first as a connect in progress, give no verdict, and leak its own
    /// error before the first check marked the connection lost. Taken before
    /// the lifecycle lock, never by a transition, so a real transition is
    /// still refused without waiting.
    presence: Mutex<()>,
    /// Counts physical opens (C9). A request that failed on one handle and
    /// asks its question after a release and reconnect would be judging the
    /// next; comparing this before and after tells it the handle it failed on
    /// is gone.
    generation: AtomicU64,
}

impl SharedCameraConnection {
    #[must_use]
    pub fn new(camera: qhyccd_rs::Camera) -> Arc<Self> {
        Arc::new(Self {
            camera,
            refs: Mutex::new(0),
            lifecycle: tokio::sync::Mutex::new(()),
            lost: AtomicBool::new(false),
            presence: Mutex::new(()),
            generation: AtomicU64::new(0),
        })
    }

    /// Which physical open the connection is on (C9).
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// The shared `qhyccd-rs` camera both ASCOM devices operate through. The CFW
    /// device clones it (the clone shares the same internal handle `Arc`) so a
    /// single `OpenQHYCCD` serves both imaging and filter-wheel control.
    pub const fn camera(&self) -> &qhyccd_rs::Camera {
        &self.camera
    }

    /// The connect/disconnect lock both devices on this connection take (C8).
    pub const fn lifecycle_lock(&self) -> &tokio::sync::Mutex<()> {
        &self.lifecycle
    }

    /// Register a logical connect for `connected` (the calling device's own flag).
    /// The flag read/set AND the refcount mutation happen in ONE critical section
    /// (under `refs`), so they can never desync under concurrent connect/disconnect
    /// of the same device — otherwise a `connect`'s flag-set and a racing
    /// `disconnect`'s ref-drop could interleave, leaking the physical handle and
    /// corrupting the refcount. Physically `open` on the 0 → 1 transition; a no-op
    /// if this device was already connected.
    #[expect(
        clippy::significant_drop_tightening,
        reason = "the refcount transition and the connected-flag store stay under one lock so a connect's flag-set and a racing disconnect's ref-drop cannot interleave"
    )]
    fn connect(&self, connected: &AtomicBool) -> BackendResult<()> {
        let mut refs = self.refs.lock();
        if connected.load(Ordering::SeqCst) {
            return Ok(());
        }
        if *refs == 0 {
            self.release_stale_handle()?;
            self.camera.open().map_err(BackendError::from_err)?;
            // A fresh handle, so whatever the last one lost, this one has not.
            self.lost.store(false, Ordering::SeqCst);
            self.generation.fetch_add(1, Ordering::SeqCst);
        } else {
            // The holder may have made no SDK call since the camera left — a
            // settled wheel answers `Position` from its cache (FW1) — so the
            // join asks first (C9). Asked under the lifecycle lock, which
            // withholds every other verdict: this one is the connect's own and
            // comes before anything it sends, and the holder finished its
            // connect under that lock, so the handle is not in transition.
            if !self.lost.load(Ordering::SeqCst) && !self.answers_for_single_frame() {
                self.mark_lost();
            }
        }
        if self.lost.load(Ordering::SeqCst) {
            // Joining would hand this device a handle the SDK no longer answers
            // for; only a fresh open can give it a working one, and that waits
            // on the device still holding this one (C9).
            warn!(
                camera = %self.camera.id(),
                "connect refused: the camera has left the bus and another device on its \
                 connection still holds it; disconnect every device on it first"
            );
            return Err(BackendError(
                "the camera has left the bus and another device on its connection still holds it; \
                 disconnect every device on it before reconnecting"
                    .to_string(),
            ));
        }
        *refs = refs.saturating_add(1);
        connected.store(true, Ordering::SeqCst);
        Ok(())
    }

    /// Register a logical disconnect for `connected`. Symmetric to
    /// [`Self::connect`]: physically `close` on the 1 → 0 transition; a no-op if
    /// this device was not connected. The flag is cleared and the ref dropped even
    /// if the physical `close` errors, so logical state never desyncs.
    #[expect(
        clippy::significant_drop_tightening,
        reason = "the refcount transition and the connected-flag store stay under one lock so a connect's flag-set and a racing disconnect's ref-drop cannot interleave"
    )]
    fn disconnect(&self, connected: &AtomicBool) -> BackendResult<()> {
        let mut refs = self.refs.lock();
        if !connected.load(Ordering::SeqCst) {
            return Ok(());
        }
        connected.store(false, Ordering::SeqCst);
        // > 0 here: this device held a ref while `connected` was true.
        *refs = refs.saturating_sub(1);
        if *refs == 0 {
            self.camera.close().map_err(BackendError::from_err)?;
        }
        Ok(())
    }

    /// Free a handle the last close failed to, before a physical open (C9).
    ///
    /// A failed `CloseQHYCCD` keeps the SDK's handle, so the camera still reads
    /// open with no device holding it, and `open` would answer "already open"
    /// and hand the next connect that handle instead of a fresh one — after C9,
    /// the departed one, with its lost mark about to be cleared. The close is
    /// tried again; if the SDK still will not free it, there is no fresh handle
    /// to give, and the connect is refused rather than handed the old one. A
    /// restart releases it then.
    fn release_stale_handle(&self) -> BackendResult<()> {
        if !self.camera.is_open().map_err(BackendError::from_err)? {
            return Ok(());
        }
        debug!(camera = %self.camera.id(), "a failed close left the SDK's handle open; closing it before a fresh open");
        self.camera.close().map_err(|e| {
            warn!(
                camera = %self.camera.id(),
                error = %e,
                "connect refused: the SDK still holds a handle an earlier close failed to free; \
                 a restart releases it"
            );
            BackendError::from_err(e)
        })
    }

    /// Whether the device behind the open handle has left the bus (C9).
    fn is_lost(&self) -> bool {
        self.lost.load(Ordering::SeqCst)
    }

    /// Ask whether the device is still on the bus, on behalf of the device whose
    /// flag is `connected`, and mark the connection lost if it is not (C9).
    ///
    /// The SDK has no "device removed" status, so the question is put as the
    /// one probe every connect requires to pass (C1): a camera that answered for
    /// `CamSingleFrameMode` at its handshake has the control, and the SDK stops
    /// answering for it once the device has gone.
    ///
    /// No verdict while the lifecycle lock is held: a connect, a disconnect and
    /// a readout-mode change run `OpenQHYCCD`, `InitQHYCCD` and `CloseQHYCCD`,
    /// and a probe landing among them would be asking a camera in transition.
    /// A false "lost" ends a live session, so it is withheld rather than risked
    /// — a device that really has gone fails again outside those windows. Under
    /// `refs`, the lock the open and the close take, so the probe judges the
    /// physical handle the device's flag vouches for and no other.
    ///
    /// Returns what the question settled, read under the same locks, so it is
    /// the verdict for this handle and not for one a later reconnect opened. A
    /// withheld verdict is reported as such, never as "present".
    fn verify_presence(&self, connected: &AtomicBool) -> Verdict {
        // A concurrent check waits for this one's verdict rather than reading
        // its hold on the lifecycle lock as a transition.
        let _check = self.presence.lock();
        let Ok(_transition) = self.lifecycle.try_lock() else {
            debug!("connection in transition; no presence verdict");
            return self.lost_or(Verdict::Withheld);
        };
        let refs = self.refs.lock();
        if self.lost.load(Ordering::SeqCst) {
            return Verdict::Lost;
        }
        if !connected.load(Ordering::SeqCst) {
            return Verdict::Withheld;
        }
        if self.answers_for_single_frame() {
            return Verdict::Present;
        }
        self.mark_lost();
        drop(refs);
        Verdict::Lost
    }

    /// The presence question itself (C9): whether the camera behind the open
    /// handle still answers for `CamSingleFrameMode`, the control every connect
    /// requires (C1). Asked under `refs`, so it judges the handle the caller
    /// holds that lock over.
    fn answers_for_single_frame(&self) -> bool {
        self.camera
            .is_control_available(ControlType::CamSingleFrameMode)
            .is_some()
    }

    /// Mark the connection lost, under `refs`: from here both devices on it
    /// read disconnected, until a fresh open clears the mark (C9).
    fn mark_lost(&self) {
        self.lost.store(true, Ordering::SeqCst);
        warn!(
            camera = %self.camera.id(),
            "camera no longer answers for a control its connect required; it has left the bus, \
             and every device on its connection now reads disconnected"
        );
    }

    /// [`Verdict::Lost`] if the connection is already lost, `otherwise` if not.
    fn lost_or(&self, otherwise: Verdict) -> Verdict {
        if self.lost.load(Ordering::SeqCst) {
            Verdict::Lost
        } else {
            otherwise
        }
    }
}

/// Production [`CameraHandle`] over a [`SharedCameraConnection`].
///
/// Holds its own logical-`connected` flag so `is_open()` reflects THIS device's
/// ASCOM connection state, independent of the shared physical handle (and the
/// CFW).
#[derive(Debug)]
pub struct QhyCameraHandle {
    conn: Arc<SharedCameraConnection>,
    connected: AtomicBool,
}

impl QhyCameraHandle {
    pub const fn new(conn: Arc<SharedCameraConnection>) -> Self {
        Self {
            conn,
            connected: AtomicBool::new(false),
        }
    }
}

impl CameraHandle for QhyCameraHandle {
    fn id(&self) -> String {
        self.conn.camera().id().to_string()
    }
    fn open(&self) -> BackendResult<()> {
        self.conn.connect(&self.connected)
    }
    fn close(&self) -> BackendResult<()> {
        self.conn.disconnect(&self.connected)
    }
    fn is_open(&self) -> BackendResult<bool> {
        Ok(self.connected.load(Ordering::SeqCst))
    }
    fn is_lost(&self) -> bool {
        self.conn.is_lost()
    }
    fn verify_presence(&self) -> Verdict {
        self.conn.verify_presence(&self.connected)
    }
    fn generation(&self) -> u64 {
        self.conn.generation()
    }
    fn lifecycle_lock(&self) -> &tokio::sync::Mutex<()> {
        self.conn.lifecycle_lock()
    }
    fn init(&self) -> BackendResult<()> {
        self.conn.camera().init().map_err(BackendError::from_err)
    }
    fn set_stream_mode_single(&self) -> BackendResult<()> {
        self.conn
            .camera()
            .set_stream_mode(StreamMode::SingleFrameMode)
            .map_err(BackendError::from_err)
    }
    fn set_readout_mode(&self, mode: u32) -> BackendResult<()> {
        self.conn
            .camera()
            .set_readout_mode(mode)
            .map_err(BackendError::from_err)
    }
    fn get_readout_mode(&self) -> BackendResult<u32> {
        self.conn
            .camera()
            .get_readout_mode()
            .map_err(BackendError::from_err)
    }
    fn get_number_of_readout_modes(&self) -> BackendResult<u32> {
        self.conn
            .camera()
            .get_number_of_readout_modes()
            .map_err(BackendError::from_err)
    }
    fn get_readout_mode_name(&self, index: u32) -> BackendResult<String> {
        self.conn
            .camera()
            .get_readout_mode_name(index)
            .map_err(BackendError::from_err)
    }
    fn set_transfer_bit_16(&self) -> BackendResult<()> {
        self.conn
            .camera()
            .set_if_available(ControlType::TransferBit, 16.0)
            .map_err(BackendError::from_err)
    }
    fn get_model(&self) -> BackendResult<String> {
        self.conn
            .camera()
            .get_model()
            .map_err(BackendError::from_err)
    }
    fn get_ccd_info(&self) -> BackendResult<CCDChipInfo> {
        self.conn
            .camera()
            .get_ccd_info()
            .map_err(BackendError::from_err)
    }
    fn get_effective_area(&self) -> BackendResult<CCDChipArea> {
        self.conn
            .camera()
            .get_effective_area()
            .map_err(BackendError::from_err)
    }
    fn is_control_available(&self, control: ControlType) -> Option<u32> {
        self.conn.camera().is_control_available(control)
    }
    fn get_parameter(&self, control: ControlType) -> BackendResult<f64> {
        self.conn
            .camera()
            .get_parameter(control)
            .map_err(BackendError::from_err)
    }
    fn get_parameter_min_max_step(&self, control: ControlType) -> BackendResult<(f64, f64, f64)> {
        self.conn
            .camera()
            .get_parameter_min_max_step(control)
            .map_err(BackendError::from_err)
    }
    fn set_parameter(&self, control: ControlType, value: f64) -> BackendResult<()> {
        self.conn
            .camera()
            .set_parameter(control, value)
            .map_err(BackendError::from_err)
    }
    fn set_bin_mode(&self, bin_x: u32, bin_y: u32) -> BackendResult<()> {
        self.conn
            .camera()
            .set_bin_mode(bin_x, bin_y)
            .map_err(BackendError::from_err)
    }
    fn set_roi(&self, area: CCDChipArea) -> BackendResult<()> {
        self.conn
            .camera()
            .set_roi(area)
            .map_err(BackendError::from_err)
    }
    fn get_current_roi(&self) -> BackendResult<CCDChipArea> {
        self.conn
            .camera()
            .get_current_roi()
            .map_err(BackendError::from_err)
    }
    fn start_single_frame_exposure(&self) -> BackendResult<()> {
        self.conn
            .camera()
            .start_single_frame_exposure()
            .map_err(BackendError::from_err)
    }
    fn get_image_size(&self) -> BackendResult<usize> {
        self.conn
            .camera()
            .get_image_size()
            .map_err(BackendError::from_err)
    }
    fn get_single_frame(&self, buffer_size: usize) -> BackendResult<ImageData> {
        // qhyccd-rs writes pixels into a caller-owned buffer and returns only the
        // frame dimensions; own the buffer here and pair it with that metadata.
        let mut data = vec![0u8; buffer_size];
        let info = self
            .conn
            .camera()
            .get_single_frame(&mut data)
            .map_err(BackendError::from_err)?;
        Ok(ImageData {
            data,
            width: info.width,
            height: info.height,
            bits_per_pixel: info.bits_per_pixel,
            channels: info.channels,
        })
    }
    fn get_remaining_exposure_us(&self) -> BackendResult<u32> {
        self.conn
            .camera()
            .get_remaining_exposure_us()
            .map_err(BackendError::from_err)
    }
    fn abort_exposure_and_readout(&self) -> BackendResult<()> {
        self.conn
            .camera()
            .abort_exposure_and_readout()
            .map_err(BackendError::from_err)
    }
    fn set_shutter(&self, shutter: MechanicalShutter) -> BackendResult<()> {
        self.conn
            .camera()
            .set_shutter(shutter)
            .map_err(BackendError::from_err)
    }
    fn shutter_status(&self) -> BackendResult<u32> {
        self.conn
            .camera()
            .get_shutter_status()
            .map_err(BackendError::from_err)
    }
}

/// Production [`FilterWheelHandle`] over a [`SharedCameraConnection`] (a QHY CFW
/// is driven through the camera handle).
///
/// Shares the physical connection with the Camera device via the refcount, and
/// keeps its own logical-`connected` flag.
#[derive(Debug)]
pub struct QhyFilterWheelHandle {
    conn: Arc<SharedCameraConnection>,
    /// CFW view over a clone of the shared camera (the clone shares the same
    /// internal handle `Arc`); used only for the filter data calls below.
    wheel: qhyccd_rs::FilterWheel,
    connected: AtomicBool,
}

impl QhyFilterWheelHandle {
    pub fn new(conn: Arc<SharedCameraConnection>) -> Self {
        let wheel = qhyccd_rs::FilterWheel::new(conn.camera().clone());
        Self {
            conn,
            wheel,
            connected: AtomicBool::new(false),
        }
    }
}

impl FilterWheelHandle for QhyFilterWheelHandle {
    fn id(&self) -> String {
        self.conn.camera().id().to_string()
    }
    fn open(&self) -> BackendResult<()> {
        self.conn.connect(&self.connected)
    }
    fn close(&self) -> BackendResult<()> {
        self.conn.disconnect(&self.connected)
    }
    fn is_open(&self) -> BackendResult<bool> {
        Ok(self.connected.load(Ordering::SeqCst))
    }
    fn is_lost(&self) -> bool {
        self.conn.is_lost()
    }
    fn verify_presence(&self) -> Verdict {
        self.conn.verify_presence(&self.connected)
    }
    fn generation(&self) -> u64 {
        self.conn.generation()
    }
    fn lifecycle_lock(&self) -> &tokio::sync::Mutex<()> {
        self.conn.lifecycle_lock()
    }
    fn get_number_of_filters(&self) -> BackendResult<u32> {
        self.wheel
            .get_number_of_filters()
            .map_err(BackendError::from_err)
    }
    fn get_position(&self) -> BackendResult<CfwStatus> {
        self.wheel.get_fw_position().map_err(BackendError::from_err)
    }
    fn set_position(&self, position: u32) -> BackendResult<()> {
        self.wheel
            .set_fw_position(position)
            .map_err(BackendError::from_err)
    }
}

// --- test mock -----------------------------------------------------------------

/// A configurable in-memory [`CameraHandle`] / [`FilterWheelHandle`] used by the
/// crate's unit tests, so the device logic — including paths the `qhyccd-rs`
/// simulation cannot easily force, like a mid-exposure SDK error (contract E9) —
/// is exercised without hardware and without any *real* SDK calls. (The static
/// `qhyccd` lib is still linked into the test binary unless
/// `QHYCCD_SKIP_NATIVE_LINK` is set — no Cargo feature gates `libqhyccd-sys`'s
/// link; the mock only replaces the runtime seam.)
#[cfg(test)]
pub(crate) mod mock {
    // `#[cfg(test)]`-gated test-helper infrastructure that never links into a
    // production binary. Excluded from coverage, as the services' `mock`
    // modules and the `#[cfg(test)] mod tests` blocks are, so the figure
    // reflects only production-shipped code — counting these never-shipped
    // mock lines would produce false numbers.
    #![cfg_attr(coverage_nightly, coverage(off))]

    use super::*;
    use parking_lot::Mutex;
    use std::collections::{HashMap, HashSet};
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
    use std::time::Duration;

    /// A mock SDK call — an `open`, or a wheel's status read — held until this
    /// drops. A test whose assertion fails while the call is held then fails at
    /// once, instead of leaving the runtime's shutdown to wait out the held
    /// call's one-minute backstop.
    #[must_use = "the call is released as soon as the hold is dropped"]
    pub struct CallHold<'a>(&'a AtomicBool);

    impl Drop for CallHold<'_> {
        fn drop(&mut self) {
            self.0.store(false, Ordering::SeqCst);
        }
    }

    /// Drive `request` until `parked` reports it is inside the SDK, then drop
    /// it, which is what an Alpaca client going away mid-request does. Waiting
    /// for the park rather than a fixed interval keeps a slow runner from
    /// dropping the request before it got there.
    ///
    /// # Panics
    ///
    /// If the request finishes instead of parking, or has not parked within
    /// 30 s.
    pub async fn drop_once_parked<F>(request: F, parked: impl Fn() -> bool)
    where
        F: std::future::Future,
        F::Output: std::fmt::Debug,
    {
        tokio::pin!(request);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        while !parked() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the request never parked in the SDK"
            );
            tokio::select! {
                finished = &mut request => panic!("the request finished instead of parking: {finished:?}"),
                () = tokio::time::sleep(Duration::from_millis(1)) => {}
            }
        }
    }

    /// One readout mode in the mock's table: its name, and the sensor the camera
    /// has once an init has switched it into this mode.
    #[derive(Debug, Clone)]
    pub struct MockReadoutMode {
        pub name: String,
        pub ccd_info: CCDChipInfo,
        /// At bin 1, in chip coordinates.
        pub effective_area: CCDChipArea,
    }

    #[derive(Debug)]
    pub struct MockCameraHandle {
        pub id: String,
        pub model: String,
        open: AtomicBool,
        /// Controls reported available; for `CamColor`, the stored value is the
        /// Bayer discriminant returned by `is_control_available`.
        controls: Mutex<HashMap<ControlType, u32>>,
        params: Mutex<HashMap<ControlType, f64>>,
        ranges: Mutex<HashMap<ControlType, (f64, f64, f64)>>,
        /// The chip the SDK reports for the mode the last init applied.
        ccd_info: Mutex<CCDChipInfo>,
        /// The effective area at bin 1 for that same mode — reported scaled by
        /// the bin, as the SDK reports it.
        effective_area: Mutex<CCDChipArea>,
        /// The SDK's mode table: each mode's name, and the sensor an init
        /// switches the mock into once that mode is the one recorded.
        readout_modes: Mutex<Vec<MockReadoutMode>>,
        /// The mode `set_readout_mode` last recorded. It is what
        /// `get_readout_mode` reports, as the SDK's own read does, whether or
        /// not an init has applied it yet.
        recorded_mode: AtomicU32,
        /// The mode the last init applied — the one the camera is in.
        applied_mode: AtomicU32,
        /// Make `init` reset gain and offset to 0, as some models' init does
        /// (qhy-camera.md RM4), so the next exposure has something to put back.
        pub init_resets_gain_offset: AtomicBool,
        /// Make `init` switch the cooler off, as the SDK does inside every init
        /// when `qhyccd.ini` sets `disable_auto_cooler` (RM4).
        pub init_stops_cooler: AtomicBool,
        /// Make `set_readout_mode` report success and record nothing, so the
        /// driver's check that the SDK holds the mode it was given is reached
        /// (RM3).
        pub ignore_readout_mode_writes: AtomicBool,
        /// Make the best-effort 16-bit transfer write fail.
        pub fail_transfer_bit: AtomicBool,
        /// Controls whose `get_parameter` fails — a gain or offset the camera
        /// will not report when a connect or a mode change reads it, say.
        fail_reads: Mutex<HashSet<ControlType>>,
        /// Controls whose `set_parameter` fails — the gain or offset an
        /// exposure arms, or the cooler target a readout-mode change
        /// re-asserts after its init, say.
        fail_writes: Mutex<HashSet<ControlType>>,
        /// Every configuration call the driver makes, in order — the mode,
        /// stream mode, init, transfer depth, parameter, bin and ROI writes —
        /// so a test can assert the sequence a readout-mode change runs, and
        /// that a request that should not have reached the camera did not.
        calls: Mutex<Vec<String>>,
        /// The mechanical shutter's last command, `None` until one is sent.
        /// A camera given `CamMechanicalShutter` takes `set_shutter`; one
        /// without refuses it, as `qhyccd-rs`'s simulated camera does.
        shutter: Mutex<Option<MechanicalShutter>>,
        /// Make `set_shutter` fail on a camera with a shutter, as an SDK that
        /// refuses the command would.
        pub fail_shutter: AtomicBool,
        roi: Mutex<CCDChipArea>,
        bin: Mutex<(u32, u32)>,
        /// E9 injection: make the next single-frame exposure fail.
        pub fail_single_frame: AtomicBool,
        /// Make `start_single_frame_exposure` fail, so the driver's handling of a
        /// capture that never even starts can be exercised.
        pub fail_start: AtomicBool,
        /// Make `get_remaining_exposure_us` fail, so the driver's fall-through to
        /// the readout when the camera will not report its progress is exercised.
        pub fail_remaining: AtomicBool,
        /// Make `abort_exposure_and_readout` fail, mimicking an SDK that refuses
        /// the cancel.
        pub fail_abort: AtomicBool,
        /// Panic inside `get_single_frame`, standing in for an SDK call that dies
        /// on its blocking thread. The device must still come back to rest.
        pub panic_in_readout: AtomicBool,
        /// C2 injection: make the post-open handshake (`get_ccd_info`) fail.
        pub fail_handshake: AtomicBool,
        /// Closes the handle inside the *next* `is_control_available`, so a
        /// test can put a disconnect in the one place it cannot otherwise
        /// reach: after a capability probe has been dispatched and before its
        /// answer is used. Consumed on use (a `swap`), so one arming affects
        /// one probe. Set through [`close_during_next_probe`](Self::close_during_next_probe).
        close_during_probe: AtomicBool,
        /// Make control *writes* (`set_bin_mode` / `set_readout_mode`) fail, to
        /// exercise the SDK-failure → `INVALID_OPERATION` mapping of the
        /// exposure that arms a bin and of the readout-mode setter.
        pub fail_set_controls: AtomicBool,
        /// Make `set_roi` fail, so a `StartExposure` the SDK refuses *after*
        /// the device has been claimed can be exercised.
        pub fail_set_roi: AtomicBool,
        /// Holds `set_roi` open until a test releases it, the way
        /// [`close_held`](Self::hold_close) holds the close. Lets a test drop a
        /// `StartExposure` while it is demonstrably inside the arming call.
        set_roi_held: AtomicBool,
        /// Set while `set_roi` is executing, so a test can wait for a held
        /// arming call to be *in* the SDK instead of guessing.
        in_set_roi: AtomicBool,
        /// Make `set_exposure_us` fail, the second half of that claimed-then-
        /// refused path.
        pub fail_set_exposure: AtomicBool,
        /// Latches once `abort_exposure_and_readout` has been issued, so a test
        /// can assert the SDK cancel *did* reach the device (just not too early).
        pub aborted: AtomicBool,
        /// Counts exposures the camera accepted, so a test can wait for a
        /// capture to be past its start before changing what the camera does.
        pub exposures_started: AtomicU32,
        /// Set while `get_single_frame` is executing, so a test can catch an SDK
        /// cancel issued under a live readout — the exact contract violation
        /// (`qhyccd.h`: "Host software must not readout the data") this backend
        /// exists to police.
        in_readout: AtomicBool,
        /// Holds the readout open until a test releases it. A test that needs a
        /// readout demonstrably in flight cannot get there by sleeping: CI
        /// deliberately overcommits CPU, so a fixed budget races a readout it
        /// may have already missed.
        readout_held: AtomicBool,
        /// Latches if `abort_exposure_and_readout` ever lands while `in_readout`.
        pub aborted_during_readout: AtomicBool,
        /// Holds the SDK cancel open until a test releases it, the way
        /// [`readout_held`](Self::hold_readout) holds the readout. Lets a test
        /// keep an abort inside the SDK while a second abort arrives, rather
        /// than racing that interleaving.
        abort_held: AtomicBool,
        /// Set while `abort_exposure_and_readout` is executing, so a test can
        /// wait for a held abort to be *in* the SDK instead of guessing.
        in_abort: AtomicBool,
        /// Holds `close` open until a test releases it, the way
        /// [`abort_held`](Self::hold_abort) holds the SDK cancel. Lets a test
        /// drive a `StartExposure` past a disconnect that is demonstrably
        /// mid-close rather than racing that interleaving.
        close_held: AtomicBool,
        /// Set while `close` is executing, so a test can wait for a held close
        /// to be *in* the handle instead of guessing.
        in_close: AtomicBool,
        /// Make `close` fail, to exercise the disconnect path that must still
        /// hand the device back before propagating the error.
        pub fail_close: AtomicBool,
        /// Counts `close` calls. `is_open()` cannot stand in for it: a close of
        /// an already-closed handle writes the same flag again, so a test
        /// asserting that something *did not* close has nothing to read without
        /// this.
        pub close_calls: AtomicU32,
        /// Holds `init` open until a test releases it, the way
        /// [`close_held`](Self::hold_close) holds the close. `InitQHYCCD` is the
        /// long call in the connect handshake — seconds on real hardware — so
        /// this is where a test parks a connect that has already opened the
        /// handle and has yet to publish anything.
        init_held: AtomicBool,
        /// Set while `init` is executing, so a test can wait for a held
        /// handshake to be *in* the SDK instead of guessing.
        in_init: AtomicBool,
        /// Counts `init` calls — one per connect handshake, which is how a test
        /// tells a single handshake from several racing ones.
        pub init_calls: AtomicU32,
        /// Holds `open` **before** it publishes the connected flag, so every
        /// request issued behind the held one still reads a closed handle. That
        /// is the window C8 is about: parking a connect any later lets the ones
        /// behind it see an open device and return without a handshake, which is
        /// the very thing under test.
        open_held: AtomicBool,
        /// Set while `open` is parked, so a test can wait for the window to be
        /// open instead of guessing.
        in_open: AtomicBool,
        /// Stands in for the lock the shipped handle takes from its
        /// `SharedCameraConnection`. Its own by default; hand the same one to the
        /// partner mock with `with_lifecycle` to put both on one physical
        /// connection the way `build()` does.
        lifecycle: Arc<tokio::sync::Mutex<()>>,
        /// Holds the **offset** range read open until a test releases it.
        /// `open_handshake` asks for the exposure range, then the gain and its
        /// range, then the offset and its range, so this is its last question to
        /// the device: it parks a connect that has read everything and published
        /// nothing, the one window in which an early publish is visible. Holding
        /// an earlier read instead would park it a question or more short, and a
        /// publish placed between the two would slip through.
        offset_range_held: AtomicBool,
        /// Set while a held offset range read is executing, so a test can wait
        /// for it to be *in* the SDK instead of guessing.
        in_offset_range: AtomicBool,
        /// Counts `get_single_frame` calls, so a test can assert that an abort
        /// during the exposure skips the readout entirely.
        pub single_frame_calls: AtomicU32,
        /// The byte every frame is filled with. Zero by default — a blank
        /// frame, which the driver treats as a failed readout — so a test that
        /// needs a frame a real sensor would give sets it non-zero.
        pub frame_fill: AtomicU8,
        /// Counts `get_image_size` calls, a departed camera's refusals
        /// included, so a test can assert that a readout was never entered.
        pub image_size_calls: AtomicU32,
        /// Microseconds the camera claims are left. Non-zero keeps the driver in
        /// its cancellable wait, mimicking a camera still integrating.
        remaining_exposure_us: AtomicU32,
        /// Counts `get_remaining_exposure_us` calls, so a test can prove the
        /// driver really entered its poll loop rather than passing straight
        /// through on host-side timing alone.
        pub remaining_calls: AtomicU32,
        /// Holds every `get_parameter` inside the SDK, standing in for the USB
        /// round-trip a real property read makes. A test uses it to keep a
        /// read in flight until something else has run, so where the driver
        /// runs the read is observable.
        parameter_reads_held: AtomicBool,
        /// The camera has left the bus (C9): its handle stays open, every SDK
        /// call on it fails, `is_control_available` answers `None` for every
        /// control, and it cannot be opened — the shape a camera whose power or
        /// cable is cut leaves behind. Set through [`leave_bus`](Self::leave_bus).
        departed: AtomicBool,
        /// The connection's lost mark, kept and judged as
        /// `SharedCameraConnection` keeps and judges it.
        lost: AtomicBool,
        /// Counts `verify_presence` calls, so a test can tell a request that
        /// asked the question from one that did not.
        pub presence_checks: AtomicU32,
        /// Clears a "lost" verdict right after `verify_presence` gives it, as a
        /// release and reconnect by another client landing in that window
        /// would, so a test can check the asking request still answers from
        /// its own verdict.
        pub reconnect_lands_after_verdict: AtomicBool,
        /// Serializes presence checks, as `SharedCameraConnection` does.
        presence: Mutex<()>,
        /// Counts fresh opens, as `SharedCameraConnection::generation` does.
        generation: AtomicU64,
        /// One shot: a release and reconnect by another client landing after a
        /// request's SDK call failed but before its presence question, so the
        /// question would be put to the fresh handle.
        pub reconnect_lands_before_verdict: AtomicBool,
    }

    impl Default for MockCameraHandle {
        fn default() -> Self {
            // Mirrors the `qhyccd-rs` QHY178M-Simulated: 3072x2048, 16-bit mono,
            // cooler, gain/offset, single readout mode, bins 1 & 2, shutterless.
            let mut controls = HashMap::new();
            for c in [
                ControlType::Gain,
                ControlType::Offset,
                ControlType::Exposure,
                ControlType::CamSingleFrameMode,
                ControlType::CamBin1x1mode,
                ControlType::CamBin2x2mode,
                ControlType::Cooler,
                ControlType::CurTemp,
                ControlType::CurPWM,
                ControlType::ManualPWM,
                ControlType::TransferBit,
            ] {
                controls.insert(c, 1);
            }
            let mut ranges = HashMap::new();
            ranges.insert(ControlType::Gain, (0.0, 100.0, 1.0));
            ranges.insert(ControlType::Offset, (0.0, 255.0, 1.0));
            ranges.insert(ControlType::Exposure, (1.0, 3_600_000_000.0, 1.0));
            let mut params = HashMap::new();
            params.insert(ControlType::Gain, 10.0);
            params.insert(ControlType::Offset, 10.0);
            params.insert(ControlType::CurTemp, 20.0);
            params.insert(ControlType::CurPWM, 0.0);
            params.insert(ControlType::OutputDataActualBits, 16.0);
            let area = CCDChipArea {
                start_x: 0,
                start_y: 0,
                width: 3072,
                height: 2048,
            };
            let chip = CCDChipInfo {
                // um, matching the real SDK (chip dims ≈ image_dim × pixel_size).
                chip_width: 7372.8,  // um (3072 × 2.4)
                chip_height: 4915.2, // um (2048 × 2.4)
                image_width: 3072,
                image_height: 2048,
                pixel_width: 2.4,
                pixel_height: 2.4,
                bits_per_pixel: 16,
            };
            Self {
                id: "SIM-QHY178M".to_string(),
                model: "QHY178M-Simulated".to_string(),
                open: AtomicBool::new(false),
                controls: Mutex::new(controls),
                params: Mutex::new(params),
                ranges: Mutex::new(ranges),
                ccd_info: Mutex::new(chip),
                effective_area: Mutex::new(area),
                readout_modes: Mutex::new(vec![MockReadoutMode {
                    name: "Standard".to_string(),
                    ccd_info: chip,
                    effective_area: area,
                }]),
                recorded_mode: AtomicU32::new(0),
                applied_mode: AtomicU32::new(0),
                init_resets_gain_offset: AtomicBool::new(false),
                init_stops_cooler: AtomicBool::new(false),
                ignore_readout_mode_writes: AtomicBool::new(false),
                fail_transfer_bit: AtomicBool::new(false),
                fail_reads: Mutex::new(HashSet::new()),
                fail_writes: Mutex::new(HashSet::new()),
                calls: Mutex::new(Vec::new()),
                shutter: Mutex::new(None),
                fail_shutter: AtomicBool::new(false),
                roi: Mutex::new(area),
                bin: Mutex::new((1, 1)),
                fail_single_frame: AtomicBool::new(false),
                fail_start: AtomicBool::new(false),
                fail_remaining: AtomicBool::new(false),
                fail_abort: AtomicBool::new(false),
                panic_in_readout: AtomicBool::new(false),
                fail_handshake: AtomicBool::new(false),
                close_during_probe: AtomicBool::new(false),
                fail_set_controls: AtomicBool::new(false),
                fail_set_roi: AtomicBool::new(false),
                set_roi_held: AtomicBool::new(false),
                in_set_roi: AtomicBool::new(false),
                fail_set_exposure: AtomicBool::new(false),
                aborted: AtomicBool::new(false),
                exposures_started: AtomicU32::new(0),
                in_readout: AtomicBool::new(false),
                readout_held: AtomicBool::new(false),
                aborted_during_readout: AtomicBool::new(false),
                abort_held: AtomicBool::new(false),
                in_abort: AtomicBool::new(false),
                close_held: AtomicBool::new(false),
                in_close: AtomicBool::new(false),
                fail_close: AtomicBool::new(false),
                close_calls: AtomicU32::new(0),
                init_held: AtomicBool::new(false),
                in_init: AtomicBool::new(false),
                init_calls: AtomicU32::new(0),
                open_held: AtomicBool::new(false),
                in_open: AtomicBool::new(false),
                lifecycle: Arc::new(tokio::sync::Mutex::new(())),
                offset_range_held: AtomicBool::new(false),
                in_offset_range: AtomicBool::new(false),
                single_frame_calls: AtomicU32::new(0),
                frame_fill: AtomicU8::new(0),
                image_size_calls: AtomicU32::new(0),
                remaining_exposure_us: AtomicU32::new(0),
                remaining_calls: AtomicU32::new(0),
                parameter_reads_held: AtomicBool::new(false),
                departed: AtomicBool::new(false),
                lost: AtomicBool::new(false),
                presence_checks: AtomicU32::new(0),
                reconnect_lands_after_verdict: AtomicBool::new(false),
                presence: Mutex::new(()),
                generation: AtomicU64::new(0),
                reconnect_lands_before_verdict: AtomicBool::new(false),
            }
        }
    }

    impl MockCameraHandle {
        /// Drop a control so it reports unavailable (e.g. remove `Gain` to test
        /// the `NOT_IMPLEMENTED` gate).
        pub fn without_control(self, control: ControlType) -> Self {
            self.controls.lock().remove(&control);
            self
        }
        /// Drop a control on an already-constructed mock, so a *reconnect*
        /// observes a camera that no longer advertises it.
        pub fn remove_control(&self, control: ControlType) {
            self.controls.lock().remove(&control);
        }
        /// Add a control with a presence/value (e.g. `CamColor` → Bayer code, or
        /// `CamMechanicalShutter` to report a shutter).
        pub fn with_control(self, control: ControlType, value: u32) -> Self {
            self.controls.lock().insert(control, value);
            self
        }
        /// Override a control's `(min, max, step)` range (e.g. a gain range too
        /// wide for ASCOM's `i32`, to test that the control is left
        /// unadvertised rather than clamped).
        pub fn with_range(self, control: ControlType, range: (f64, f64, f64)) -> Self {
            self.ranges.lock().insert(control, range);
            self
        }
        /// Override a numeric parameter returned by `get_parameter` (e.g. set
        /// `OutputDataActualBits` to 0 to mimic the QHY5III715C's SDK quirk).
        pub fn with_param(self, control: ControlType, value: f64) -> Self {
            self.params.lock().insert(control, value);
            self
        }
        /// Read back a parameter value as last written via `set_parameter`
        /// (test introspection, e.g. to assert which cooler control a call
        /// wrote to). Note the routing in `set_parameter`: a
        /// `ControlType::ManualPWM` write lands under `ControlType::CurPWM`, not
        /// `ControlType::ManualPWM` — query `CurPWM` to observe it.
        pub fn param(&self, control: ControlType) -> Option<f64> {
            self.params.lock().get(&control).copied()
        }
        /// Park every `get_parameter` inside the SDK until
        /// [`release_parameter_reads`](Self::release_parameter_reads). A read
        /// that takes no time is indistinguishable wherever the driver runs
        /// it.
        pub fn hold_parameter_reads(&self) {
            self.parameter_reads_held.store(true, Ordering::SeqCst);
        }
        /// Let the `get_parameter` calls parked by
        /// [`hold_parameter_reads`](Self::hold_parameter_reads) answer.
        pub fn release_parameter_reads(&self) {
            self.parameter_reads_held.store(false, Ordering::SeqCst);
        }
        /// Hold the readout open once it starts, until
        /// [`release_readout`](Self::release_readout). Pair it with
        /// [`is_in_readout`](Self::is_in_readout) to put a test *inside* the
        /// uninterruptible window rather than timing a guess at it.
        pub fn hold_readout(&self) {
            self.readout_held.store(true, Ordering::SeqCst);
        }
        /// Let a held readout finish.
        pub fn release_readout(&self) {
            self.readout_held.store(false, Ordering::SeqCst);
        }
        /// Whether `get_single_frame` is executing right now.
        pub fn is_in_readout(&self) -> bool {
            self.in_readout.load(Ordering::SeqCst)
        }
        /// Report `us` microseconds still to integrate; a non-zero value keeps
        /// the driver in its cancellable wait.
        pub fn set_remaining_exposure_us(&self, us: u32) {
            self.remaining_exposure_us.store(us, Ordering::SeqCst);
        }
        /// Hold the SDK cancel open once it starts, until
        /// [`release_abort`](Self::release_abort). Pair it with
        /// [`is_in_abort`](Self::is_in_abort) to keep an abort demonstrably
        /// inside the SDK while the test drives something else past it.
        pub fn hold_abort(&self) {
            self.abort_held.store(true, Ordering::SeqCst);
        }
        /// Let a held SDK cancel finish.
        pub fn release_abort(&self) {
            self.abort_held.store(false, Ordering::SeqCst);
        }
        /// Whether `abort_exposure_and_readout` is executing right now.
        pub fn is_in_abort(&self) -> bool {
            self.in_abort.load(Ordering::SeqCst)
        }
        /// Leave the camera binned, the way a previous session or another client
        /// does. `get_effective_area` then reports a bin-scaled frame until
        /// something puts the camera back to 1x1.
        pub fn preset_bin(&self, bin_x: u32, bin_y: u32) {
            *self.bin.lock() = (bin_x, bin_y);
        }
        /// The binning the camera is actually in, so a test can tell what the
        /// driver pushed to the device from what it merely cached.
        pub fn bin(&self) -> (u32, u32) {
            *self.bin.lock()
        }
        /// Leave a parameter where something other than the driver put it — a
        /// previous session, another client, an init on the models that reset
        /// gain and offset — without recording a call. [`param`](Self::param)
        /// then tells what the driver sent from what it found.
        pub fn preset_param(&self, control: ControlType, value: f64) {
            self.params.lock().insert(control, value);
        }
        /// Make the SDK report `area` as the effective area — an empty one is how
        /// a wedged camera reports. It is the area of the mode in force, so the
        /// next init into that mode reports it too.
        pub fn set_effective_area(&self, area: CCDChipArea) {
            *self.effective_area.lock() = area;
            let applied = self.applied_mode.load(Ordering::SeqCst) as usize;
            if let Some(mode) = self.readout_modes.lock().get_mut(applied) {
                mode.effective_area = area;
            }
        }
        /// Add readout mode `name` to the SDK's table: a sensor of `ccd_info`
        /// with `effective_area` (at bin 1, in chip coordinates), which the
        /// camera takes on once an init runs with this mode recorded.
        pub fn with_readout_mode(
            self,
            name: &str,
            ccd_info: CCDChipInfo,
            effective_area: CCDChipArea,
        ) -> Self {
            self.readout_modes.lock().push(MockReadoutMode {
                name: name.to_string(),
                ccd_info,
                effective_area,
            });
            self
        }
        /// The mode the last init applied — the one the camera is in, which
        /// `get_readout_mode` does not tell you.
        pub fn applied_mode(&self) -> u32 {
            self.applied_mode.load(Ordering::SeqCst)
        }
        /// Change a control's `(min, max, step)` on a mock already in use, so a
        /// driver that re-reads it can be told apart from one that does not.
        pub fn set_range(&self, control: ControlType, range: (f64, f64, f64)) {
            self.ranges.lock().insert(control, range);
        }
        /// Make every read of `control` fail.
        pub fn fail_reads_of(&self, control: ControlType) {
            self.fail_reads.lock().insert(control);
        }
        /// Make every write of `control` fail.
        pub fn fail_writes_of(&self, control: ControlType) {
            self.fail_writes.lock().insert(control);
        }
        /// Let writes of `control` through again, after
        /// [`fail_writes_of`](Self::fail_writes_of).
        pub fn allow_writes_of(&self, control: ControlType) {
            self.fail_writes.lock().remove(&control);
        }
        /// Every configuration call so far, in order.
        pub fn calls(&self) -> Vec<String> {
            self.calls.lock().clone()
        }
        /// Forget the calls so far, so a test can look at what one request made.
        pub fn clear_calls(&self) {
            self.calls.lock().clear();
        }
        /// The mechanical shutter's last command, `None` until one is sent.
        pub fn shutter(&self) -> Option<MechanicalShutter> {
            *self.shutter.lock()
        }
        /// Whether the camera reports a mechanical shutter.
        fn has_shutter(&self) -> bool {
            self.controls
                .lock()
                .contains_key(&ControlType::CamMechanicalShutter)
        }
        /// The presence verdict itself, without the hook: lost if already so,
        /// no verdict under the lifecycle lock or on a handle that is not open,
        /// and a probe of `CamSingleFrameMode` otherwise.
        fn verdict(&self) -> Verdict {
            let _check = self.presence.lock();
            let Ok(_transition) = self.lifecycle.try_lock() else {
                return if self.lost.load(Ordering::SeqCst) {
                    Verdict::Lost
                } else {
                    Verdict::Withheld
                };
            };
            if self.lost.load(Ordering::SeqCst) {
                return Verdict::Lost;
            }
            if !self.open.load(Ordering::SeqCst) {
                return Verdict::Withheld;
            }
            if self
                .is_control_available(ControlType::CamSingleFrameMode)
                .is_some()
            {
                return Verdict::Present;
            }
            self.lost.store(true, Ordering::SeqCst);
            Verdict::Lost
        }
        /// Take the camera off the bus with its handle still open (C9).
        pub fn leave_bus(&self) {
            self.departed.store(true, Ordering::SeqCst);
        }
        /// Put the camera back on the bus. A handle the departure left behind
        /// stays lost; only a fresh open clears that.
        pub fn return_to_bus(&self) {
            self.departed.store(false, Ordering::SeqCst);
        }
        /// The error every SDK call on a departed camera answers with.
        fn on_bus(&self) -> BackendResult<()> {
            if self.departed.load(Ordering::SeqCst) {
                return Err(BackendError("simulated SDK error: no device".to_string()));
            }
            Ok(())
        }
        fn record(&self, call: String) {
            self.calls.lock().push(call);
        }
        /// Hold `close` open once it starts, until
        /// [`release_close`](Self::release_close). Pair it with
        /// [`is_in_close`](Self::is_in_close) to keep a disconnect demonstrably
        /// mid-close while the test drives something else past it.
        pub fn hold_close(&self) {
            self.close_held.store(true, Ordering::SeqCst);
        }
        /// Arm the disconnect-inside-the-probe seam: the next
        /// `is_control_available` closes the handle and still answers, which is
        /// the interleaving `probe_handle`'s post-check exists for (E11).
        pub fn close_during_next_probe(&self) {
            self.close_during_probe.store(true, Ordering::SeqCst);
        }
        /// Let a held close finish.
        pub fn release_close(&self) {
            self.close_held.store(false, Ordering::SeqCst);
        }
        /// Hold `set_roi` open once it starts, until
        /// [`release_set_roi`](Self::release_set_roi). Pair it with
        /// [`is_in_set_roi`](Self::is_in_set_roi) to drop a `StartExposure`
        /// while its arming call is demonstrably in flight.
        pub fn hold_set_roi(&self) {
            self.set_roi_held.store(true, Ordering::SeqCst);
        }
        /// Let a held `set_roi` finish.
        pub fn release_set_roi(&self) {
            self.set_roi_held.store(false, Ordering::SeqCst);
        }
        /// Whether `set_roi` is executing right now.
        pub fn is_in_set_roi(&self) -> bool {
            self.in_set_roi.load(Ordering::SeqCst)
        }
        /// Whether `close` is executing right now.
        pub fn is_in_close(&self) -> bool {
            self.in_close.load(Ordering::SeqCst)
        }
        /// Share one connect/disconnect lock with the partner mock, standing in
        /// for two ASCOM devices on one physical connection.
        #[must_use]
        pub fn with_lifecycle(mut self, lifecycle: Arc<tokio::sync::Mutex<()>>) -> Self {
            self.lifecycle = lifecycle;
            self
        }

        /// Park `open` before it publishes the connected flag, until
        /// [`release_open`](Self::release_open).
        pub fn hold_open(&self) {
            self.open_held.store(true, Ordering::SeqCst);
        }

        /// Let an `open` parked by [`hold_open`](Self::hold_open) publish.
        pub fn release_open(&self) {
            self.open_held.store(false, Ordering::SeqCst);
        }

        /// [`hold_open`](Self::hold_open), released when the returned hold
        /// drops, however the test ends.
        pub fn hold_open_until_dropped(&self) -> CallHold<'_> {
            self.hold_open();
            CallHold(&self.open_held)
        }

        /// Whether an `open` is currently parked.
        pub fn is_in_open(&self) -> bool {
            self.in_open.load(Ordering::SeqCst)
        }

        /// Hold `init` open once the handshake reaches it, until
        /// [`release_init`](Self::release_init). Pair it with
        /// [`is_in_init`](Self::is_in_init) to keep a connect demonstrably
        /// between its open and its caches while the test drives another
        /// request past it.
        pub fn hold_init(&self) {
            self.init_held.store(true, Ordering::SeqCst);
        }
        /// Let a held handshake finish.
        pub fn release_init(&self) {
            self.init_held.store(false, Ordering::SeqCst);
        }
        /// Whether `init` is executing right now.
        pub fn is_in_init(&self) -> bool {
            self.in_init.load(Ordering::SeqCst)
        }
        /// Hold the offset range read open once the handshake reaches it, until
        /// [`release_offset_range`](Self::release_offset_range). Pair it with
        /// [`is_in_offset_range`](Self::is_in_offset_range) to keep a connect
        /// demonstrably between its last SDK read and its caches.
        pub fn hold_offset_range(&self) {
            self.offset_range_held.store(true, Ordering::SeqCst);
        }
        /// Let a held offset range read finish.
        pub fn release_offset_range(&self) {
            self.offset_range_held.store(false, Ordering::SeqCst);
        }
        /// Whether the offset range read is executing right now.
        pub fn is_in_offset_range(&self) -> bool {
            self.in_offset_range.load(Ordering::SeqCst)
        }
    }

    impl CameraHandle for MockCameraHandle {
        fn id(&self) -> String {
            self.id.clone()
        }
        fn open(&self) -> BackendResult<()> {
            self.in_open.store(true, Ordering::SeqCst);
            // Same shape (and same runaway backstop) as the held init below, but
            // ahead of the store: a request parked here has not yet told anyone
            // the device is open.
            let deadline = std::time::Instant::now() + Duration::from_mins(1);
            while self.open_held.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(1));
            }
            self.in_open.store(false, Ordering::SeqCst);
            // `OpenQHYCCD` finds nothing for a camera that has left the bus.
            self.on_bus()?;
            // A fresh open is a fresh handle, as `SharedCameraConnection`'s is.
            if !self.open.swap(true, Ordering::SeqCst) {
                self.lost.store(false, Ordering::SeqCst);
                self.generation.fetch_add(1, Ordering::SeqCst);
            }
            Ok(())
        }
        fn close(&self) -> BackendResult<()> {
            self.close_calls.fetch_add(1, Ordering::SeqCst);
            // Cleared FIRST, where `SharedCameraConnection::disconnect` clears
            // the per-device flag: before the SDK's `CloseQHYCCD` rather than
            // after it, and left clear when that call fails. So the handle
            // reports itself closed for the whole length of a close and after
            // one that errored, which is what lets a test stand a request up in
            // the window the real handle actually has — the window where the
            // session is still the running one on a device already gone.
            self.open.store(false, Ordering::SeqCst);
            self.in_close.store(true, Ordering::SeqCst);
            // Same shape (and same runaway backstop) as the held abort below.
            let deadline = std::time::Instant::now() + Duration::from_mins(1);
            while self.close_held.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(1));
            }
            self.in_close.store(false, Ordering::SeqCst);
            if self.fail_close.load(Ordering::SeqCst) {
                return Err(BackendError("simulated close failure".to_string()));
            }
            Ok(())
        }
        fn is_open(&self) -> BackendResult<bool> {
            Ok(self.open.load(Ordering::SeqCst))
        }
        fn is_lost(&self) -> bool {
            self.lost.load(Ordering::SeqCst)
        }
        /// `SharedCameraConnection::verify_presence`'s rule, on the mock's own
        /// flags: no verdict while the lifecycle lock is held or on a handle
        /// that is not open, and a probe of `CamSingleFrameMode` otherwise.
        fn verify_presence(&self) -> Verdict {
            self.presence_checks.fetch_add(1, Ordering::SeqCst);
            if self
                .reconnect_lands_before_verdict
                .swap(false, Ordering::SeqCst)
            {
                // The camera is back and freshly opened: a new handle, which
                // has lost nothing.
                self.departed.store(false, Ordering::SeqCst);
                self.lost.store(false, Ordering::SeqCst);
                self.generation.fetch_add(1, Ordering::SeqCst);
            }
            let verdict = self.verdict();
            if verdict == Verdict::Lost && self.reconnect_lands_after_verdict.load(Ordering::SeqCst)
            {
                // Another client's release and reconnect, landing between the
                // verdict and anything the asking request reads afterwards.
                self.lost.store(false, Ordering::SeqCst);
            }
            verdict
        }
        fn generation(&self) -> u64 {
            self.generation.load(Ordering::SeqCst)
        }
        fn lifecycle_lock(&self) -> &tokio::sync::Mutex<()> {
            &self.lifecycle
        }
        /// Where the recorded mode reaches the camera, as it does in the SDK:
        /// the mode's sensor becomes the one `get_ccd_info` and
        /// `get_effective_area` describe, and the exposure time and the
        /// transfer depth go back to the SDK's defaults (qhy-camera.md, *What a
        /// readout-mode change is to the SDK*). Gain, offset and the cooler
        /// survive unless a test asks for the models that do not keep them.
        fn init(&self) -> BackendResult<()> {
            self.on_bus()?;
            self.record("init".to_string());
            self.init_calls.fetch_add(1, Ordering::SeqCst);
            self.in_init.store(true, Ordering::SeqCst);
            // Same shape (and same runaway backstop) as the held close above.
            let deadline = std::time::Instant::now() + Duration::from_mins(1);
            while self.init_held.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(1));
            }
            let recorded = self.recorded_mode.load(Ordering::SeqCst);
            if let Some(mode) = self.readout_modes.lock().get(recorded as usize) {
                *self.ccd_info.lock() = mode.ccd_info;
                *self.effective_area.lock() = mode.effective_area;
            }
            self.applied_mode.store(recorded, Ordering::SeqCst);
            self.ccd_info.lock().bits_per_pixel = 16;
            let mut params = self.params.lock();
            params.insert(ControlType::Exposure, 5_000_000.0);
            if self.init_resets_gain_offset.load(Ordering::SeqCst) {
                params.insert(ControlType::Gain, 0.0);
                params.insert(ControlType::Offset, 0.0);
            }
            if self.init_stops_cooler.load(Ordering::SeqCst) {
                params.remove(&ControlType::Cooler);
                params.insert(ControlType::CurPWM, 0.0);
            }
            drop(params);
            self.in_init.store(false, Ordering::SeqCst);
            Ok(())
        }
        fn set_stream_mode_single(&self) -> BackendResult<()> {
            self.on_bus()?;
            self.record("set_stream_mode_single".to_string());
            Ok(())
        }
        /// Records the mode and nothing else, as the SDK does: the camera is
        /// switched by the next [`init`](Self::init).
        fn set_readout_mode(&self, mode: u32) -> BackendResult<()> {
            self.on_bus()?;
            self.record(format!("set_readout_mode({mode})"));
            if self.fail_set_controls.load(Ordering::SeqCst) {
                return Err(BackendError(
                    "simulated set_readout_mode failure".to_string(),
                ));
            }
            if (mode as usize) >= self.readout_modes.lock().len() {
                return Err(BackendError("readout mode out of range".to_string()));
            }
            if !self.ignore_readout_mode_writes.load(Ordering::SeqCst) {
                self.recorded_mode.store(mode, Ordering::SeqCst);
            }
            Ok(())
        }
        fn get_readout_mode(&self) -> BackendResult<u32> {
            Ok(self.recorded_mode.load(Ordering::SeqCst))
        }
        fn get_number_of_readout_modes(&self) -> BackendResult<u32> {
            Ok(self.readout_modes.lock().len() as u32)
        }
        fn get_readout_mode_name(&self, index: u32) -> BackendResult<String> {
            self.readout_modes
                .lock()
                .get(index as usize)
                .map(|mode| mode.name.clone())
                .ok_or_else(|| BackendError("readout mode index out of range".to_string()))
        }
        fn set_transfer_bit_16(&self) -> BackendResult<()> {
            self.record("set_transfer_bit_16".to_string());
            if self.fail_transfer_bit.load(Ordering::SeqCst) {
                return Err(BackendError("simulated transfer bit failure".to_string()));
            }
            Ok(())
        }
        fn get_model(&self) -> BackendResult<String> {
            Ok(self.model.clone())
        }
        fn get_ccd_info(&self) -> BackendResult<CCDChipInfo> {
            self.on_bus()?;
            if self.fail_handshake.load(Ordering::SeqCst) {
                return Err(BackendError("simulated handshake failure".to_string()));
            }
            Ok(*self.ccd_info.lock())
        }
        /// Scaled by the current binning, as the real SDK reports it: the value
        /// depends on device state the previous session left behind, not just on
        /// the sensor. The origin scales with the sizes — at bin 2 the SDK
        /// manual's 40-pixel overscan border becomes a 20-pixel one.
        fn get_effective_area(&self) -> BackendResult<CCDChipArea> {
            self.on_bus()?;
            let area = *self.effective_area.lock();
            let (bx, by) = *self.bin.lock();
            Ok(CCDChipArea {
                start_x: area.start_x / bx.max(1),
                start_y: area.start_y / by.max(1),
                width: area.width / bx.max(1),
                height: area.height / by.max(1),
            })
        }
        fn get_current_roi(&self) -> BackendResult<CCDChipArea> {
            Ok(*self.roi.lock())
        }
        /// Closes the handle from *inside* the probe when a test asked for it,
        /// standing in for a disconnect that landed while the call was in the
        /// SDK. The answer still comes back — `is_control_available` reports a
        /// missing control and a dead handle alike, as `None` — which is the
        /// whole reason `probe_handle` re-checks afterwards (E11).
        fn is_control_available(&self, control: ControlType) -> Option<u32> {
            if self.close_during_probe.swap(false, Ordering::SeqCst) {
                self.open.store(false, Ordering::SeqCst);
            }
            if self.departed.load(Ordering::SeqCst) {
                return None;
            }
            self.controls.lock().get(&control).copied()
        }
        fn get_parameter(&self, control: ControlType) -> BackendResult<f64> {
            self.on_bus()?;
            if self.fail_reads.lock().contains(&control) {
                return Err(BackendError(format!("simulated {control:?} read failure")));
            }
            // Same shape (and same runaway backstop) as the held open above.
            let deadline = std::time::Instant::now() + Duration::from_mins(1);
            while self.parameter_reads_held.load(Ordering::SeqCst)
                && std::time::Instant::now() < deadline
            {
                std::thread::sleep(Duration::from_millis(1));
            }
            self.params
                .lock()
                .get(&control)
                .copied()
                .ok_or_else(|| BackendError(format!("no parameter {control:?}")))
        }
        fn get_parameter_min_max_step(
            &self,
            control: ControlType,
        ) -> BackendResult<(f64, f64, f64)> {
            self.on_bus()?;
            if control == ControlType::Offset && self.offset_range_held.load(Ordering::SeqCst) {
                self.in_offset_range.store(true, Ordering::SeqCst);
                // Same shape (and same runaway backstop) as the held close above.
                let deadline = std::time::Instant::now() + Duration::from_mins(1);
                while self.offset_range_held.load(Ordering::SeqCst)
                    && std::time::Instant::now() < deadline
                {
                    std::thread::sleep(Duration::from_millis(1));
                }
                self.in_offset_range.store(false, Ordering::SeqCst);
            }
            self.ranges
                .lock()
                .get(&control)
                .copied()
                .ok_or_else(|| BackendError(format!("no range for {control:?}")))
        }
        fn set_parameter(&self, control: ControlType, value: f64) -> BackendResult<()> {
            self.on_bus()?;
            self.record(format!("set_parameter({control:?})"));
            if self.fail_writes.lock().contains(&control) {
                return Err(BackendError(format!("simulated {control:?} write failure")));
            }
            // Mirror the simulation's cooler routing so device-level cooling tests
            // observe the same coupling as the live backend.
            match control {
                ControlType::ManualPWM => {
                    self.params.lock().insert(ControlType::CurPWM, value);
                }
                ControlType::Cooler => {
                    self.params.lock().insert(ControlType::Cooler, value);
                }
                _ => {
                    self.params.lock().insert(control, value);
                }
            }
            Ok(())
        }
        fn set_bin_mode(&self, bin_x: u32, bin_y: u32) -> BackendResult<()> {
            self.on_bus()?;
            self.record(format!("set_bin_mode({bin_x}, {bin_y})"));
            if self.fail_set_controls.load(Ordering::SeqCst) {
                return Err(BackendError("simulated set_bin_mode failure".to_string()));
            }
            *self.bin.lock() = (bin_x, bin_y);
            Ok(())
        }
        fn set_roi(&self, area: CCDChipArea) -> BackendResult<()> {
            self.on_bus()?;
            self.record("set_roi".to_string());
            self.in_set_roi.store(true, Ordering::SeqCst);
            // Same shape (and same runaway backstop) as the held close above.
            let deadline = std::time::Instant::now() + Duration::from_mins(1);
            while self.set_roi_held.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(1));
            }
            // Cleared once the call is actually over, on both paths: a test
            // waiting on this flag is asking whether arming is still inside the
            // SDK, and clearing it before the refusal check and the store would
            // answer "no" while the call was still running.
            let result = if self.fail_set_roi.load(Ordering::SeqCst) {
                Err(BackendError("simulated set_roi failure".to_string()))
            } else {
                *self.roi.lock() = area;
                Ok(())
            };
            self.in_set_roi.store(false, Ordering::SeqCst);
            result
        }
        fn set_exposure_us(&self, exposure_us: f64) -> BackendResult<()> {
            self.on_bus()?;
            if self.fail_set_exposure.load(Ordering::SeqCst) {
                return Err(BackendError("simulated set_exposure failure".to_string()));
            }
            self.set_parameter(ControlType::Exposure, exposure_us)
        }
        fn start_single_frame_exposure(&self) -> BackendResult<()> {
            self.on_bus()?;
            if self.fail_start.load(Ordering::SeqCst) {
                return Err(BackendError("simulated exposure start failure".to_string()));
            }
            self.aborted.store(false, Ordering::SeqCst);
            self.exposures_started.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn get_image_size(&self) -> BackendResult<usize> {
            self.image_size_calls.fetch_add(1, Ordering::SeqCst);
            self.on_bus()?;
            let roi = *self.roi.lock();
            Ok((roi.width * roi.height * 2) as usize)
        }
        // Panicking mid-readout is the behaviour under test, not a defect.
        #[allow(clippy::panic_in_result_fn)]
        fn get_single_frame(&self, _buffer_size: usize) -> BackendResult<ImageData> {
            self.on_bus()?;
            // The real `GetQHYCCDSingleFrame` is NOT cancellable: once the readout
            // starts it runs to completion, which is why the driver must never
            // issue an SDK cancel while this is in flight. A held readout blocks
            // until released — no abort checks — so tests feel the same
            // uninterruptible window the hardware has.
            self.single_frame_calls.fetch_add(1, Ordering::SeqCst);
            self.in_readout.store(true, Ordering::SeqCst);
            // Held readouts wait here. The deadline is a backstop against a test
            // that forgets to release: a hung readout would otherwise wedge the
            // whole suite rather than fail one case.
            let deadline = std::time::Instant::now() + Duration::from_mins(1);
            while self.readout_held.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(1));
            }
            if self.panic_in_readout.load(Ordering::SeqCst) {
                self.in_readout.store(false, Ordering::SeqCst);
                panic!("simulated SDK panic during readout");
            }
            self.in_readout.store(false, Ordering::SeqCst);
            if self.fail_single_frame.load(Ordering::SeqCst) {
                return Err(BackendError("simulated capture failure".to_string()));
            }
            let roi = *self.roi.lock();
            Ok(ImageData {
                data: vec![
                    self.frame_fill.load(Ordering::SeqCst);
                    (roi.width * roi.height * 2) as usize
                ],
                width: roi.width,
                height: roi.height,
                bits_per_pixel: 16,
                channels: 1,
            })
        }
        fn get_remaining_exposure_us(&self) -> BackendResult<u32> {
            self.on_bus()?;
            self.remaining_calls.fetch_add(1, Ordering::SeqCst);
            if self.fail_remaining.load(Ordering::SeqCst) {
                return Err(BackendError(
                    "simulated exposure-remaining failure".to_string(),
                ));
            }
            Ok(self.remaining_exposure_us.load(Ordering::SeqCst))
        }
        fn abort_exposure_and_readout(&self) -> BackendResult<()> {
            self.on_bus()?;
            if self.in_readout.load(Ordering::SeqCst) {
                self.aborted_during_readout.store(true, Ordering::SeqCst);
            }
            self.aborted.store(true, Ordering::SeqCst);
            self.in_abort.store(true, Ordering::SeqCst);
            // Same shape (and same runaway backstop) as the held readout above.
            let deadline = std::time::Instant::now() + Duration::from_mins(1);
            while self.abort_held.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(1));
            }
            self.in_abort.store(false, Ordering::SeqCst);
            if self.fail_abort.load(Ordering::SeqCst) {
                return Err(BackendError("simulated abort failure".to_string()));
            }
            Ok(())
        }
        fn set_shutter(&self, shutter: MechanicalShutter) -> BackendResult<()> {
            self.on_bus()?;
            self.record(format!("set_shutter({shutter:?})"));
            if !self.has_shutter() {
                return Err(BackendError(
                    "simulated SDK error: no mechanical shutter".to_string(),
                ));
            }
            if self.fail_shutter.load(Ordering::SeqCst) {
                return Err(BackendError("simulated shutter refusal".to_string()));
            }
            *self.shutter.lock() = Some(shutter);
            Ok(())
        }
        fn shutter_status(&self) -> BackendResult<u32> {
            self.on_bus()?;
            if !self.has_shutter() {
                return Err(BackendError(
                    "simulated SDK error: no mechanical shutter".to_string(),
                ));
            }
            let shutter = self.shutter().unwrap_or(MechanicalShutter::Free);
            Ok(u32::from(u8::from(shutter)))
        }
    }

    #[derive(Debug)]
    pub struct MockFilterWheelHandle {
        pub id: String,
        open: AtomicBool,
        filters: u32,
        position: Mutex<u32>,
        /// Make the post-open handshake (`get_number_of_filters`) fail, so the
        /// `connect` cleanup path (close-on-failed-handshake) can be tested.
        pub fail_handshake: AtomicBool,
        /// Counts `get_position` calls, so a test can assert that a settled
        /// wheel answers `Position` without the SDK round-trip.
        pub get_position_calls: AtomicU32,
        /// Counts post-open handshake reads — one per connect, which is how a
        /// test tells a single connect from several racing ones.
        pub handshake_calls: AtomicU32,
        /// Holds `open` **before** it publishes the connected flag, on the same
        /// terms and for the same reason as the camera mock's.
        open_held: AtomicBool,
        /// Set while `open` is parked.
        in_open: AtomicBool,
        /// Holds `close` open until a test releases it, standing in for the ~1 s
        /// `CloseQHYCCD` on real hardware — the longest a lifecycle transition
        /// ever owns the shared connection.
        close_held: AtomicBool,
        /// Set while `close` is parked.
        in_close: AtomicBool,
        /// Stands in for the lock the shipped handle takes from its
        /// `SharedCameraConnection`. Its own by default; hand the same one to the
        /// partner mock with `with_lifecycle` to put both on one physical
        /// connection the way `build()` does.
        lifecycle: Arc<tokio::sync::Mutex<()>>,
        /// When set, `set_position` parks the target instead of applying it, so a
        /// move can be observed in flight; [`complete_move`](Self::complete_move)
        /// then lands it. A command to the slot the wheel stands on lands at
        /// once all the same: a CFW sent to its own slot does not move.
        pub defer_move: AtomicBool,
        /// One shot: the next move that would travel is dropped, as a CFW drops
        /// one sent straight after a status read or while it travels (FW5). The
        /// SDK takes the slot and the wheel stays where it is, its status naming
        /// that slot at rest.
        pub drop_next_move: AtomicBool,
        /// One shot: the next command the SDK is sent fails.
        pub fail_next_move: AtomicBool,
        pending: Mutex<Option<u32>>,
        /// The slot last commanded, which the SDK keeps across a close and
        /// re-open, as the real one does for as long as its process runs.
        commanded: Mutex<Option<u32>>,
        /// What the status names while the move in `pending` travels: the slot
        /// commanded before it, or slot 0 before any — the Linux SDK's answer.
        transit: Mutex<u32>,
        /// The slot commanded before the last one, or slot 0 before any: what
        /// the Linux SDK's status names while the wheel has no 12 V (FW9).
        previous: Mutex<u32>,
        /// The wheel's 12 V is cut: it drops every command, and its status
        /// names [`previous`](Self::previous), or reports it moving where the
        /// SDK passes the CFW's `'N'` through. Set through
        /// [`cut_power`](Self::cut_power).
        unpowered: AtomicBool,
        /// The status reports a travelling wheel as moving instead, as the
        /// Windows SDK passes the CFW's `'N'` through.
        pub reports_moving: AtomicBool,
        /// Every slot commanded, oldest first.
        commands: Mutex<Vec<u32>>,
        /// What every status read answers while set, whatever the wheel does.
        status_override: Mutex<Option<CfwStatus>>,
        /// The camera the wheel hangs off has left the bus (C9, FW4): every
        /// wheel call fails and the wheel cannot be opened, while its handle
        /// stays open. Set through [`leave_bus`](Self::leave_bus).
        departed: AtomicBool,
        /// The connection's lost mark, as the camera mock keeps it.
        lost: AtomicBool,
        /// [`MockCameraHandle::reconnect_lands_after_verdict`], for the wheel.
        pub reconnect_lands_after_verdict: AtomicBool,
        /// Serializes presence checks, as `SharedCameraConnection` does.
        presence: Mutex<()>,
        /// Counts fresh opens, as `SharedCameraConnection::generation` does.
        generation: AtomicU64,
        /// One shot: a release and reconnect by another client landing after a
        /// request's SDK call failed but before its presence question, so the
        /// question would be put to the fresh handle.
        pub reconnect_lands_before_verdict: AtomicBool,
        /// When each status read returned and each move was sent, so a test
        /// can measure the rest between them (FW5).
        reads_returned: Mutex<Vec<std::time::Instant>>,
        moves_sent: Mutex<Vec<std::time::Instant>>,
        /// Holds `get_position` inside the SDK until the test's hold drops, so
        /// a move can be sent while a status read is in flight.
        read_held: AtomicBool,
        /// Set while `get_position` is parked.
        in_read: AtomicBool,
    }

    impl MockFilterWheelHandle {
        pub fn new(id: &str, filters: u32) -> Self {
            Self {
                id: id.to_string(),
                open: AtomicBool::new(false),
                filters,
                position: Mutex::new(0),
                fail_handshake: AtomicBool::new(false),
                get_position_calls: AtomicU32::new(0),
                handshake_calls: AtomicU32::new(0),
                open_held: AtomicBool::new(false),
                in_open: AtomicBool::new(false),
                close_held: AtomicBool::new(false),
                in_close: AtomicBool::new(false),
                lifecycle: Arc::new(tokio::sync::Mutex::new(())),
                defer_move: AtomicBool::new(false),
                drop_next_move: AtomicBool::new(false),
                fail_next_move: AtomicBool::new(false),
                pending: Mutex::new(None),
                commanded: Mutex::new(None),
                transit: Mutex::new(0),
                previous: Mutex::new(0),
                unpowered: AtomicBool::new(false),
                reports_moving: AtomicBool::new(false),
                commands: Mutex::new(Vec::new()),
                status_override: Mutex::new(None),
                departed: AtomicBool::new(false),
                lost: AtomicBool::new(false),
                reconnect_lands_after_verdict: AtomicBool::new(false),
                presence: Mutex::new(()),
                generation: AtomicU64::new(0),
                reconnect_lands_before_verdict: AtomicBool::new(false),
                reads_returned: Mutex::new(Vec::new()),
                moves_sent: Mutex::new(Vec::new()),
                read_held: AtomicBool::new(false),
                in_read: AtomicBool::new(false),
            }
        }

        /// When each status read returned, oldest first.
        pub fn reads_returned(&self) -> Vec<std::time::Instant> {
            self.reads_returned.lock().clone()
        }

        /// When each move was sent, oldest first.
        pub fn moves_sent(&self) -> Vec<std::time::Instant> {
            self.moves_sent.lock().clone()
        }

        /// Every slot commanded, oldest first.
        pub fn commands(&self) -> Vec<u32> {
            self.commands.lock().clone()
        }

        /// Have every status read answer `status` (`None` lifts it).
        pub fn override_status(&self, status: Option<CfwStatus>) {
            *self.status_override.lock() = status;
        }

        /// Park `get_position` inside the SDK until the returned hold drops.
        pub fn hold_read_until_dropped(&self) -> CallHold<'_> {
            self.read_held.store(true, Ordering::SeqCst);
            CallHold(&self.read_held)
        }

        /// Whether a status read is currently parked.
        pub fn is_in_read(&self) -> bool {
            self.in_read.load(Ordering::SeqCst)
        }

        /// Cut the wheel's 12 V, its camera still on USB (FW9).
        pub fn cut_power(&self) {
            self.unpowered.store(true, Ordering::SeqCst);
        }

        /// Restore the wheel's 12 V. It has homed: it rests on slot 0, and a
        /// move it was making is forgotten (C5).
        pub fn restore_power(&self) {
            self.unpowered.store(false, Ordering::SeqCst);
            *self.position.lock() = 0;
            *self.pending.lock() = None;
        }

        /// Take the camera the wheel hangs off off the bus, with the wheel's
        /// handle still open (C9, FW4).
        pub fn leave_bus(&self) {
            self.departed.store(true, Ordering::SeqCst);
        }

        /// The error every wheel call answers with once the camera has gone.
        fn on_bus(&self) -> BackendResult<()> {
            if self.departed.load(Ordering::SeqCst) {
                return Err(BackendError("simulated SDK error: no device".to_string()));
            }
            Ok(())
        }

        /// Seed the slot the wheel stands on — also one outside the wheel's own
        /// slot count, which is what the CFW status decode makes of a
        /// nonstandard status byte other than `'N'`.
        pub fn set_reported_position(&self, position: u32) {
            *self.position.lock() = position;
        }

        /// Share one connect/disconnect lock with the partner mock, standing in
        /// for two ASCOM devices on one physical connection.
        #[must_use]
        pub fn with_lifecycle(mut self, lifecycle: Arc<tokio::sync::Mutex<()>>) -> Self {
            self.lifecycle = lifecycle;
            self
        }

        /// Park `open` before it publishes the connected flag, until
        /// [`release_open`](Self::release_open).
        pub fn hold_open(&self) {
            self.open_held.store(true, Ordering::SeqCst);
        }

        /// Let an `open` parked by [`hold_open`](Self::hold_open) publish.
        pub fn release_open(&self) {
            self.open_held.store(false, Ordering::SeqCst);
        }

        /// [`hold_open`](Self::hold_open), released when the returned hold
        /// drops, however the test ends.
        pub fn hold_open_until_dropped(&self) -> CallHold<'_> {
            self.hold_open();
            CallHold(&self.open_held)
        }

        /// Whether an `open` is currently parked.
        pub fn is_in_open(&self) -> bool {
            self.in_open.load(Ordering::SeqCst)
        }

        /// Park `close`, until [`release_close`](Self::release_close).
        pub fn hold_close(&self) {
            self.close_held.store(true, Ordering::SeqCst);
        }

        /// Let a close parked by [`hold_close`](Self::hold_close) finish.
        pub fn release_close(&self) {
            self.close_held.store(false, Ordering::SeqCst);
        }

        /// Whether a `close` is currently parked.
        pub fn is_in_close(&self) -> bool {
            self.in_close.load(Ordering::SeqCst)
        }

        /// Land a move parked by [`defer_move`](Self::defer_move).
        pub fn complete_move(&self) {
            if let Some(position) = self.pending.lock().take() {
                *self.position.lock() = position;
            }
        }
    }

    impl FilterWheelHandle for MockFilterWheelHandle {
        fn id(&self) -> String {
            self.id.clone()
        }
        fn open(&self) -> BackendResult<()> {
            self.in_open.store(true, Ordering::SeqCst);
            let deadline = std::time::Instant::now() + Duration::from_mins(1);
            while self.open_held.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(1));
            }
            self.in_open.store(false, Ordering::SeqCst);
            self.on_bus()?;
            if !self.open.swap(true, Ordering::SeqCst) {
                self.lost.store(false, Ordering::SeqCst);
                self.generation.fetch_add(1, Ordering::SeqCst);
            }
            Ok(())
        }
        fn close(&self) -> BackendResult<()> {
            // Cleared first, where `SharedCameraConnection::disconnect` clears it,
            // then parked over the span the real `CloseQHYCCD` occupies.
            self.open.store(false, Ordering::SeqCst);
            self.in_close.store(true, Ordering::SeqCst);
            let deadline = std::time::Instant::now() + Duration::from_mins(1);
            while self.close_held.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(1));
            }
            self.in_close.store(false, Ordering::SeqCst);
            Ok(())
        }
        fn is_open(&self) -> BackendResult<bool> {
            Ok(self.open.load(Ordering::SeqCst))
        }
        fn is_lost(&self) -> bool {
            self.lost.load(Ordering::SeqCst)
        }
        /// The camera mock's rule; the wheel has no control to probe, so the
        /// departure itself is the answer the probe would give.
        fn verify_presence(&self) -> Verdict {
            if self
                .reconnect_lands_before_verdict
                .swap(false, Ordering::SeqCst)
            {
                self.departed.store(false, Ordering::SeqCst);
                self.lost.store(false, Ordering::SeqCst);
                self.generation.fetch_add(1, Ordering::SeqCst);
            }
            let verdict = {
                let _check = self.presence.lock();
                if let Ok(_transition) = self.lifecycle.try_lock() {
                    if self.open.load(Ordering::SeqCst) && self.departed.load(Ordering::SeqCst) {
                        self.lost.store(true, Ordering::SeqCst);
                    }
                    if self.lost.load(Ordering::SeqCst) {
                        Verdict::Lost
                    } else if self.open.load(Ordering::SeqCst) {
                        Verdict::Present
                    } else {
                        Verdict::Withheld
                    }
                } else if self.lost.load(Ordering::SeqCst) {
                    Verdict::Lost
                } else {
                    Verdict::Withheld
                }
            };
            if verdict == Verdict::Lost && self.reconnect_lands_after_verdict.load(Ordering::SeqCst)
            {
                self.lost.store(false, Ordering::SeqCst);
            }
            verdict
        }
        fn generation(&self) -> u64 {
            self.generation.load(Ordering::SeqCst)
        }
        fn lifecycle_lock(&self) -> &tokio::sync::Mutex<()> {
            &self.lifecycle
        }
        fn get_number_of_filters(&self) -> BackendResult<u32> {
            self.handshake_calls.fetch_add(1, Ordering::SeqCst);
            self.on_bus()?;
            if self.fail_handshake.load(Ordering::SeqCst) {
                return Err(BackendError("simulated handshake failure".to_string()));
            }
            // A wheel with no 12 V does not answer for its slot count (FW9).
            if self.unpowered.load(Ordering::SeqCst) {
                return Err(BackendError(
                    "simulated slot count with no power".to_string(),
                ));
            }
            Ok(self.filters)
        }
        fn get_position(&self) -> BackendResult<CfwStatus> {
            self.get_position_calls.fetch_add(1, Ordering::SeqCst);
            self.in_read.store(true, Ordering::SeqCst);
            let deadline = std::time::Instant::now() + Duration::from_mins(1);
            while self.read_held.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(1));
            }
            self.in_read.store(false, Ordering::SeqCst);
            let read = self.on_bus().map(|()| {
                if let Some(status) = *self.status_override.lock() {
                    status
                } else if self.unpowered.load(Ordering::SeqCst) {
                    if self.reports_moving.load(Ordering::SeqCst) {
                        CfwStatus::Moving
                    } else {
                        CfwStatus::Slot(*self.previous.lock())
                    }
                } else if self.pending.lock().is_none() {
                    CfwStatus::Slot(*self.position.lock())
                } else if self.reports_moving.load(Ordering::SeqCst) {
                    CfwStatus::Moving
                } else {
                    CfwStatus::Slot(*self.transit.lock())
                }
            });
            self.reads_returned.lock().push(std::time::Instant::now());
            read
        }
        fn set_position(&self, position: u32) -> BackendResult<()> {
            self.moves_sent.lock().push(std::time::Instant::now());
            self.on_bus()?;
            if self.fail_next_move.swap(false, Ordering::SeqCst) {
                return Err(BackendError("simulated move failure".to_string()));
            }
            self.commands.lock().push(position);
            let before = self.commanded.lock().replace(position).unwrap_or(0);
            *self.previous.lock() = before;
            if self.unpowered.load(Ordering::SeqCst) {
                return Ok(());
            }
            if position != *self.position.lock()
                && self.drop_next_move.swap(false, Ordering::SeqCst)
            {
                return Ok(());
            }
            if self.defer_move.load(Ordering::SeqCst) && position != *self.position.lock() {
                *self.transit.lock() = before;
                *self.pending.lock() = Some(position);
            } else {
                *self.position.lock() = position;
            }
            Ok(())
        }
    }
}

// --- shared-connection refcount tests ------------------------------------------

/// Tests for [`SharedCameraConnection`] — the refcount that makes the Camera and
/// `FilterWheel` devices share ONE physical handle so disconnecting one does not
/// tear down the other, as closing either of two independent handles does on
/// real hardware (docs/services/qhy-camera.md "Camera + CFW share one physical
/// handle"). They exercise the refcount against the `qhyccd-rs` simulation
/// backend (`Sdk::new()` enumerates a QHY178M-Simulated camera, opening
/// nothing; its CFW is found only by `Sdk::probe_filter_wheels`), so they need
/// no hardware.
///
/// Gated on `feature = "simulation"`, which `cargo test --all-features` and
/// the Bazel `qhy-camera_unit_test` target (built on the simulated SDK) both
/// turn on: without it `Sdk::new()` scans USB and finds no camera.
#[cfg(all(test, feature = "simulation"))]
#[cfg_attr(coverage_nightly, coverage(off))]
#[allow(clippy::expect_used)]
mod conn_tests {
    use super::*;

    fn sim_camera() -> qhyccd_rs::Camera {
        let sdk = qhyccd_rs::Sdk::new().expect("simulated SDK");
        let camera = sdk.cameras().next().expect("simulated camera").clone();
        camera
    }

    #[test]
    fn cfw_disconnect_keeps_camera_physically_open() {
        let conn = SharedCameraConnection::new(sim_camera());
        let cam = QhyCameraHandle::new(conn.clone());
        let fw = QhyFilterWheelHandle::new(conn.clone());

        // Nothing connected yet → physically closed.
        assert!(!conn.camera().is_open().unwrap());
        cam.open().unwrap();
        fw.open().unwrap();
        assert!(cam.is_open().unwrap() && fw.is_open().unwrap());
        assert!(conn.camera().is_open().unwrap(), "physical handle open");

        // Disconnecting the CFW must NOT close the shared physical handle while
        // the camera is still connected — with two independent handles it does,
        // and the camera's next exposure fails.
        fw.close().unwrap();
        assert!(!fw.is_open().unwrap());
        assert!(cam.is_open().unwrap());
        assert!(
            conn.camera().is_open().unwrap(),
            "camera must stay physically open after CFW disconnect"
        );

        // The last disconnect drops the refcount to 0 and closes physically.
        cam.close().unwrap();
        assert!(!cam.is_open().unwrap());
        assert!(
            !conn.camera().is_open().unwrap(),
            "physical handle closed on last disconnect"
        );
    }

    #[test]
    fn camera_disconnect_keeps_cfw_physically_open() {
        let conn = SharedCameraConnection::new(sim_camera());
        let cam = QhyCameraHandle::new(conn.clone());
        let fw = QhyFilterWheelHandle::new(conn.clone());
        cam.open().unwrap();
        fw.open().unwrap();

        // Symmetric direction: disconnecting the camera leaves the CFW usable.
        cam.close().unwrap();
        assert!(!cam.is_open().unwrap());
        assert!(fw.is_open().unwrap());
        assert!(
            conn.camera().is_open().unwrap(),
            "CFW keeps the handle open"
        );
        // CFW data calls still work through the shared handle.
        fw.get_number_of_filters().unwrap();

        fw.close().unwrap();
        assert!(!conn.camera().is_open().unwrap());
    }

    #[test]
    fn redundant_open_does_not_double_count_the_refcount() {
        let conn = SharedCameraConnection::new(sim_camera());
        let cam = QhyCameraHandle::new(conn.clone());
        cam.open().unwrap();
        cam.open().unwrap(); // idempotent: must not push the refcount to 2
        cam.close().unwrap();
        assert!(
            !conn.camera().is_open().unwrap(),
            "a single close after redundant opens must fully close the device"
        );
    }

    #[test]
    fn concurrent_connect_disconnect_keeps_refcount_consistent() {
        // The per-device flag and the shared refcount must move together under
        // one lock. Hammer open/close on both devices from many threads; since
        // every open is immediately matched by a close, both devices end
        // disconnected and the shared handle MUST be physically closed (refs
        // back to 0). A desync (flag set without the matching ref bump, or
        // vice-versa) would leak it open.
        let conn = SharedCameraConnection::new(sim_camera());
        let cam = QhyCameraHandle::new(conn.clone());
        let fw = QhyFilterWheelHandle::new(conn.clone());
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    for _ in 0..3_000 {
                        let _ = cam.open();
                        let _ = cam.close();
                        let _ = fw.open();
                        let _ = fw.close();
                    }
                });
            }
        });
        assert!(!cam.is_open().unwrap());
        assert!(!fw.is_open().unwrap());
        assert!(
            !conn.camera().is_open().unwrap(),
            "physical handle must be closed once both devices are disconnected — \
             a flag/refcount desync would leak it open"
        );
    }

    /// A simulated camera with a CFW that leaves the bus while `departure`
    /// exists, and the camera and wheel handles on one connection over it.
    fn departing_pair(
        departure: &std::path::Path,
    ) -> (
        Arc<SharedCameraConnection>,
        QhyCameraHandle,
        QhyFilterWheelHandle,
    ) {
        let camera = qhyccd_rs::Camera::new_simulated(
            qhyccd_rs::simulation::SimulatedCameraConfig::default()
                .with_filter_wheel(7)
                .with_departure_file(departure),
        );
        let conn = SharedCameraConnection::new(camera);
        let cam = QhyCameraHandle::new(conn.clone());
        let fw = QhyFilterWheelHandle::new(conn.clone());
        (conn, cam, fw)
    }

    #[test]
    fn a_camera_still_on_the_bus_is_not_marked_lost() {
        let dir = tempfile::tempdir().expect("temp dir");
        let (_conn, cam, _fw) = departing_pair(&dir.path().join("departed"));
        cam.open().unwrap();

        assert_eq!(cam.verify_presence(), Verdict::Present);

        assert!(!cam.is_lost());
    }

    #[test]
    fn a_departed_camera_marks_the_connection_lost_for_both_devices() {
        let dir = tempfile::tempdir().expect("temp dir");
        let departure = dir.path().join("departed");
        let (conn, cam, fw) = departing_pair(&departure);
        cam.open().unwrap();
        fw.open().unwrap();

        std::fs::write(&departure, b"").unwrap();
        assert_eq!(fw.verify_presence(), Verdict::Lost);

        assert!(cam.is_lost() && fw.is_lost());
        // Lost is not closed: both devices still hold the handle, and nothing
        // but their disconnects lets it go.
        assert!(cam.is_open().unwrap() && fw.is_open().unwrap());
        assert!(conn.camera().is_open().unwrap());
    }

    /// The generation names the physical open (C9): it moves when the handle is
    /// opened afresh, and not when a second device joins the open one or one
    /// of two lets go.
    #[test]
    fn a_fresh_physical_open_starts_a_new_generation() {
        let conn = SharedCameraConnection::new(sim_camera());
        let cam = QhyCameraHandle::new(conn.clone());
        let fw = QhyFilterWheelHandle::new(conn.clone());
        let before = conn.generation();

        cam.open().unwrap();
        let first = conn.generation();
        fw.open().unwrap();
        fw.close().unwrap();

        assert_eq!(first, before + 1, "a physical open starts a generation");
        assert_eq!(conn.generation(), first, "joining and leaving do not");
        cam.close().unwrap();
        cam.open().unwrap();
        assert_eq!(conn.generation(), first + 1, "the next physical open does");
    }

    /// Two requests failing at once on a departed camera both answer from the
    /// verdict (C9). The first check holds the lifecycle lock while its probe
    /// runs; the second waits for that verdict instead of reading the hold as
    /// a transition and answering "not lost" before the first marks it.
    #[test]
    fn a_concurrent_presence_check_waits_for_the_verdict_in_progress() {
        let dir = tempfile::tempdir().expect("temp dir");
        let departure = dir.path().join("departed");
        let (conn, cam, fw) = departing_pair(&departure);
        cam.open().unwrap();
        fw.open().unwrap();
        std::fs::write(&departure, b"").unwrap();
        let (cam, fw) = (Arc::new(cam), Arc::new(fw));

        // Park the first check inside its question: its probe runs under
        // `refs`, which the test holds. The test watches the presence lock
        // rather than trying the lifecycle lock, which would compete with the
        // check for it and could hand it a "transition" of the test's making.
        let refs = conn.refs.lock();
        let first = std::thread::spawn({
            let cam = Arc::clone(&cam);
            move || cam.verify_presence()
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !conn.presence.is_locked() {
            assert!(
                std::time::Instant::now() < deadline,
                "the first check never began"
            );
            std::thread::yield_now();
        }
        // Nothing else takes the lifecycle lock here, so the first check takes
        // it at once and parks on `refs`; the pause gives it the moment it
        // needs, so the second check cannot reach the lock first.
        std::thread::sleep(std::time::Duration::from_millis(50));
        let second = std::thread::spawn({
            let fw = Arc::clone(&fw);
            move || fw.verify_presence()
        });
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(
            !second.is_finished(),
            "the second check answered before the verdict in progress was in"
        );

        drop(refs);
        assert_eq!(
            first.join().unwrap(),
            Verdict::Lost,
            "the first check found the camera gone"
        );
        assert_eq!(
            second.join().unwrap(),
            Verdict::Lost,
            "the second check answered from that verdict"
        );
    }

    #[test]
    fn presence_is_not_judged_for_a_device_that_does_not_hold_the_handle() {
        let dir = tempfile::tempdir().expect("temp dir");
        let departure = dir.path().join("departed");
        let (_conn, cam, fw) = departing_pair(&departure);
        fw.open().unwrap();

        std::fs::write(&departure, b"").unwrap();
        assert_eq!(cam.verify_presence(), Verdict::Withheld);

        assert!(!cam.is_lost(), "the camera holds nothing to judge");
    }

    #[test]
    fn presence_is_not_judged_while_a_transition_holds_the_lifecycle_lock() {
        let dir = tempfile::tempdir().expect("temp dir");
        let departure = dir.path().join("departed");
        let (conn, cam, _fw) = departing_pair(&departure);
        cam.open().unwrap();
        std::fs::write(&departure, b"").unwrap();

        let transition = conn.lifecycle_lock().try_lock().expect("lock free");
        assert_eq!(cam.verify_presence(), Verdict::Withheld);
        assert!(
            !cam.is_lost(),
            "a probe inside a transition gives no verdict"
        );

        drop(transition);
        assert_eq!(cam.verify_presence(), Verdict::Lost);
        assert!(cam.is_lost());
    }

    #[test]
    fn a_connect_cannot_join_a_connection_another_device_holds_lost() {
        let dir = tempfile::tempdir().expect("temp dir");
        let departure = dir.path().join("departed");
        let (_conn, cam, fw) = departing_pair(&departure);
        cam.open().unwrap();
        fw.open().unwrap();
        std::fs::write(&departure, b"").unwrap();
        cam.verify_presence();
        std::fs::remove_file(&departure).unwrap();

        cam.close().unwrap();
        let refused = cam.open().unwrap_err();

        assert!(
            refused.0.contains("left the bus"),
            "unexpected refusal: {refused}"
        );
        assert!(!cam.is_open().unwrap());
    }

    /// A camera that leaves the bus while only its wheel holds the handle is
    /// noticed by nothing the wheel answers from cache (C9, FW1). Its connect
    /// would join the departed handle, so the join asks first, and the answer
    /// ends the wheel's session too.
    #[test]
    fn a_camera_joining_a_handle_its_camera_has_left_marks_the_connection_lost() {
        let dir = tempfile::tempdir().expect("temp dir");
        let departure = dir.path().join("departed");
        let (conn, cam, fw) = departing_pair(&departure);
        fw.open().unwrap();
        cam.open().unwrap();
        std::fs::write(&departure, b"").unwrap();
        cam.close().unwrap();
        let generation = conn.generation();

        let refused = cam.open().unwrap_err();

        assert!(
            refused.0.contains("left the bus"),
            "unexpected refusal: {refused}"
        );
        assert!(cam.is_lost() && fw.is_lost());
        assert!(!cam.is_open().unwrap(), "the camera did not join");
        // Lost is not closed: the wheel still holds the handle until its own
        // disconnect lets it go.
        assert!(fw.is_open().unwrap() && conn.camera().is_open().unwrap());
        assert_eq!(conn.generation(), generation, "nothing was opened");
    }

    #[test]
    fn a_wheel_joining_a_handle_its_camera_has_left_marks_the_connection_lost() {
        let dir = tempfile::tempdir().expect("temp dir");
        let departure = dir.path().join("departed");
        let (_conn, cam, fw) = departing_pair(&departure);
        cam.open().unwrap();
        std::fs::write(&departure, b"").unwrap();

        let refused = fw.open().unwrap_err();

        assert!(
            refused.0.contains("left the bus"),
            "unexpected refusal: {refused}"
        );
        assert!(cam.is_lost() && fw.is_lost());
        assert!(!fw.is_open().unwrap(), "the wheel did not join");
    }

    /// The device that held the departed handle releases it and opens afresh,
    /// and the device refused at the join then joins the fresh handle.
    #[test]
    fn a_device_refused_at_the_join_joins_the_handle_its_holder_reopens() {
        let dir = tempfile::tempdir().expect("temp dir");
        let departure = dir.path().join("departed");
        let (_conn, cam, fw) = departing_pair(&departure);
        fw.open().unwrap();
        std::fs::write(&departure, b"").unwrap();
        cam.open().unwrap_err();
        std::fs::remove_file(&departure).unwrap();

        fw.close().unwrap();
        fw.open().unwrap();
        cam.open().unwrap();

        assert!(!cam.is_lost() && !fw.is_lost());
        assert_eq!(cam.verify_presence(), Verdict::Present);
    }

    #[test]
    fn a_fresh_open_after_every_device_let_go_clears_the_lost_mark() {
        let dir = tempfile::tempdir().expect("temp dir");
        let departure = dir.path().join("departed");
        let (conn, cam, fw) = departing_pair(&departure);
        cam.open().unwrap();
        fw.open().unwrap();
        std::fs::write(&departure, b"").unwrap();
        cam.verify_presence();
        assert!(cam.is_lost());
        cam.close().unwrap();
        fw.close().unwrap();
        assert!(!conn.camera().is_open().unwrap(), "physically closed");

        std::fs::remove_file(&departure).unwrap();
        cam.open().unwrap();

        assert!(!cam.is_lost() && !fw.is_lost());
    }

    #[test]
    fn a_departed_camera_cannot_be_reopened() {
        let dir = tempfile::tempdir().expect("temp dir");
        let departure = dir.path().join("departed");
        let (_conn, cam, _fw) = departing_pair(&departure);
        std::fs::write(&departure, b"").unwrap();

        cam.open().unwrap_err();

        assert!(!cam.is_open().unwrap());
    }

    /// A camera that departs and whose close then fails leaves the SDK's handle
    /// behind (C9). Reopened as it was, that handle would be the departed one
    /// with its lost mark cleared, so the close is retried first, and the
    /// connect refused while the SDK still will not free it.
    #[test]
    fn a_handle_a_failed_close_left_behind_is_freed_before_a_fresh_open() {
        let dir = tempfile::tempdir().expect("temp dir");
        let departure = dir.path().join("departed");
        let close_fails = dir.path().join("close-fails");
        let camera = qhyccd_rs::Camera::new_simulated(
            qhyccd_rs::simulation::SimulatedCameraConfig::default()
                .with_departure_file(&departure)
                .with_close_failure_file(&close_fails),
        );
        let conn = SharedCameraConnection::new(camera);
        let cam = QhyCameraHandle::new(conn.clone());
        cam.open().unwrap();
        std::fs::write(&departure, b"").unwrap();
        cam.verify_presence();
        assert!(cam.is_lost());
        std::fs::write(&close_fails, b"").unwrap();
        cam.close().unwrap_err();
        assert!(!cam.is_open().unwrap(), "the device let go of its session");
        assert!(conn.camera().is_open().unwrap(), "the SDK kept the handle");
        std::fs::remove_file(&departure).unwrap();

        cam.open().unwrap_err();
        assert!(
            cam.is_lost(),
            "the departed handle was not handed back as fresh"
        );
        assert!(!cam.is_open().unwrap());

        std::fs::remove_file(&close_fails).unwrap();
        cam.open().unwrap();
        assert!(!cam.is_lost(), "a fresh open clears the lost mark");
        assert!(conn.camera().is_open().unwrap());
    }
}
