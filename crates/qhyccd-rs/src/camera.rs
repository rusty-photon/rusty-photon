//! The [`Camera`] device and its [`ControlType`] address space, plus the
//! real-hardware handle machinery.
//!
//! This is the device-file-major layout of the sibling `zwo-rs` / `svbony-rs`
//! crates: one file per device, with the camera's behaviour grouped into `impl`
//! blocks (lifecycle, configuration, info, imaging, parameters, readout modes).
//!
//! The real/simulated backend is chosen at **compile time** by the `simulation`
//! feature: every camera method forks into a `#[cfg(not(feature = "simulation"))]`
//! real arm (calling the `libqhyccd-sys` FFI via [`crate::sys`]) and a
//! `#[cfg(feature = "simulation")]` arm (driving a `SimulatedCameraState`).

use std::sync::Arc;

#[cfg(not(feature = "simulation"))]
use std::ffi::{c_char, CStr};

use parking_lot::RwLock;

use crate::quantize;
use crate::Result;
use crate::{CCDChipArea, CCDChipInfo, FrameInfo, MechanicalShutter, QHYError, StreamMode};

#[cfg(not(feature = "simulation"))]
use crate::check;
#[cfg(not(feature = "simulation"))]
use crate::sys::{
    BeginQHYCCDLive, CancelQHYCCDExposing, CancelQHYCCDExposingAndReadout, CloseQHYCCD,
    ControlQHYCCDShutter, ExpQHYCCDSingleFrame, GetQHYCCDChipInfo, GetQHYCCDCurrentROI,
    GetQHYCCDEffectiveArea, GetQHYCCDExposureRemaining, GetQHYCCDFWVersion, GetQHYCCDLiveFrame,
    GetQHYCCDMemLength, GetQHYCCDModel, GetQHYCCDNumberOfReadModes, GetQHYCCDOverScanArea,
    GetQHYCCDParam, GetQHYCCDParamMinMaxStep, GetQHYCCDReadMode, GetQHYCCDReadModeName,
    GetQHYCCDReadModeResolution, GetQHYCCDShutterStatus, GetQHYCCDSingleFrame, GetQHYCCDType,
    InitQHYCCD, IsQHYCCDCFWPlugged, IsQHYCCDControlAvailable, OpenQHYCCD, SetQHYCCDBinMode,
    SetQHYCCDBitsMode, SetQHYCCDDebayerOnOff, SetQHYCCDParam, SetQHYCCDReadMode,
    SetQHYCCDResolution, SetQHYCCDStreamMode, StopQHYCCDLive, QHYCCD_ERROR, QHYCCD_ERROR_F64,
    QHYCCD_READ_DIRECTLY, QHYCCD_SUCCESS,
};

#[cfg(feature = "simulation")]
use crate::simulation::{self, SimulatedCameraState};

// --- filter-wheel position <-> CONTROL_CFWPORT ASCII encoding ------------------
//
// A QHY CFW addresses slots by a single HEX ASCII digit carried on
// `CONTROL_CFWPORT`: slot 0 -> '0' (0x30) .. slot 9 -> '9', slot 10 -> 'A' (0x41)
// .. slot 15 -> 'F' (0x46), up to the SDK's 16 positions. (QHYCCD Filter Wheel
// API manual: '0' == position 1 .. 'F' == position 16; INDI's indi-qhy encodes
// `position - 1` with `"%X"` and decodes with `strtol(.., 16)`.) For slots 0-9
// hex and decimal coincide, so this differs from a plain `+48` decimal offset
// only from slot 10 up — where a decimal offset would command/report the WRONG
// physical slot. Shared by the real accessors and the simulation backend so a
// crate round-trip stays consistent. The codes from slot 10 up rest on the
// manual and indi-qhy, not on a hardware measurement.

/// Slots a `CONTROL_CFWPORT` value can address. This is the encoding's bound,
/// not a chosen limit — one hex digit names sixteen positions and no more — so
/// anything advertising a slot *count* has to agree with it (a test below pins
/// the two together).
///
/// Only a slot *count* needs this; the encoders carry the bound in their own
/// signatures. That is the simulator's config and the test, so the const is
/// scoped to them rather than sitting dead in a real-SDK build.
#[cfg(any(feature = "simulation", test))]
pub const CFW_MAX_SLOTS: u32 = 16;

/// Encode a 0-indexed slot as its `CONTROL_CFWPORT` hex-ASCII code, or `None`
/// for a slot the encoding cannot name. A single hex digit addresses sixteen
/// positions and no more, which is what [`char::from_digit`] enforces here —
/// the bound lives in the return type rather than in this sentence.
pub fn cfw_slot_to_ascii(slot: u32) -> Option<u32> {
    char::from_digit(slot, 16).map(|d| u32::from(d.to_ascii_uppercase()))
}

/// Decode a `CONTROL_CFWPORT` hex-ASCII code back to a 0-indexed slot.
///
/// [`char::to_digit`] is **ASCII-only**: std defines a digit as `0-9`, `a-z`,
/// `A-Z`, so at radix 16 it accepts exactly `0-9`, `A-F`, `a-f` — the codes the
/// wheel can report, in either case — and nothing else, non-ASCII code points
/// included. Any other byte falls back to the legacy decimal decode so a
/// nonstandard value degrades rather than panics.
fn cfw_ascii_to_slot(ascii: u32) -> u32 {
    char::from_u32(ascii)
        .and_then(|c| c.to_digit(16))
        .unwrap_or_else(|| ascii.saturating_sub(0x30))
}

/// The code a QHY CFW's status carries while the wheel is moving: `'N'`.
pub const CFW_MOVING_CODE: u32 = 0x4E;

/// What a QHY CFW's status read says: the slot it names, or that the wheel is
/// moving.
///
/// The CFW answers `'N'` while it moves. The Windows SDK passes that through
/// (measured with 24.01.09, 26.06.04 and 26.07.28 on a QHY178M and a QHY600M).
/// The Linux SDK does not (26.06.04, QHY178M): in transit it names the slot
/// commanded before the move under way, or slot 0 before the process has
/// commanded any, so on Linux a [`CfwStatus::Slot`] does not mean the wheel is
/// at rest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CfwStatus {
    /// The status names this 0-indexed slot.
    Slot(u32),
    /// The status says the wheel is moving (`'N'`).
    Moving,
}

/// Decode a `CONTROL_CFWPORT` status read: `'N'` is the wheel moving, and any
/// other code is a slot, through [`cfw_ascii_to_slot`] and its fallback.
fn cfw_ascii_to_status(ascii: u32) -> CfwStatus {
    if ascii == CFW_MOVING_CODE {
        CfwStatus::Moving
    } else {
        CfwStatus::Slot(cfw_ascii_to_slot(ascii))
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod cfw_encoding_tests {
    use super::{cfw_ascii_to_slot, cfw_ascii_to_status, cfw_slot_to_ascii, CfwStatus};

    #[test]
    fn slot_to_ascii_uses_hex_digits() {
        assert_eq!(cfw_slot_to_ascii(0), Some(u32::from(b'0'))); // 48
        assert_eq!(cfw_slot_to_ascii(9), Some(u32::from(b'9'))); // 57
        assert_eq!(cfw_slot_to_ascii(10), Some(u32::from(b'A'))); // 65, NOT ':' (58)
        assert_eq!(cfw_slot_to_ascii(15), Some(u32::from(b'F'))); // 70
    }

    #[test]
    fn slot_to_ascii_has_no_code_past_the_sixteenth_slot() {
        // The SDK addresses the wheel with one hex digit, so slot 16 is not a
        // slot with an unusual code — it is a slot with no code at all.
        assert_eq!(cfw_slot_to_ascii(16), None);
        assert_eq!(cfw_slot_to_ascii(u32::MAX), None);
    }

    #[test]
    fn max_slots_is_exactly_where_the_encoding_runs_out() {
        // `CFW_MAX_SLOTS` is advertised as a slot count elsewhere (the
        // simulator caps its wheel with it), so it has to stay pinned to the
        // codec rather than drift into a second, independent 16.
        assert!(cfw_slot_to_ascii(super::CFW_MAX_SLOTS - 1).is_some());
        assert_eq!(cfw_slot_to_ascii(super::CFW_MAX_SLOTS), None);
    }

    #[test]
    fn ascii_to_slot_decodes_hex_including_lowercase() {
        assert_eq!(cfw_ascii_to_slot(u32::from(b'0')), 0);
        assert_eq!(cfw_ascii_to_slot(u32::from(b'9')), 9);
        assert_eq!(cfw_ascii_to_slot(u32::from(b'A')), 10);
        assert_eq!(cfw_ascii_to_slot(u32::from(b'f')), 15);
    }

    #[test]
    fn encoding_round_trips_every_slot_0_to_15() {
        for slot in 0..16 {
            let ascii = cfw_slot_to_ascii(slot).unwrap();
            assert_eq!(cfw_ascii_to_slot(ascii), slot);
        }
    }

    #[test]
    fn slots_0_through_9_match_the_legacy_decimal_offset() {
        // Hex and decimal `+48` coincide below 10; they diverge only from slot 10.
        for slot in 0..10 {
            assert_eq!(cfw_slot_to_ascii(slot), Some(slot + 48));
        }
    }

    #[test]
    fn ascii_to_slot_falls_back_to_the_decimal_decode_off_the_hex_range() {
        // Not hex digits, so the fallback carries them: the wheel reporting
        // something nonstandard degrades to a number rather than panicking.
        assert_eq!(cfw_ascii_to_slot(u32::from(b'G')), 23); // 0x47 - 0x30
        assert_eq!(cfw_ascii_to_slot(0), 0); // saturates rather than wrapping
    }

    #[test]
    fn a_status_of_n_is_the_wheel_moving() {
        // Through the slot decode's fallback, 'N' (0x4E) would read as slot 30.
        assert_eq!(cfw_ascii_to_status(u32::from(b'N')), CfwStatus::Moving);
    }

    #[test]
    fn any_other_status_names_a_slot() {
        assert_eq!(cfw_ascii_to_status(u32::from(b'0')), CfwStatus::Slot(0));
        assert_eq!(cfw_ascii_to_status(u32::from(b'F')), CfwStatus::Slot(15));
        assert_eq!(cfw_ascii_to_status(u32::from(b'G')), CfwStatus::Slot(23));
    }
}

// --- ControlType: the SDK CONTROL_ID address space ----------------------------

#[derive(Debug, PartialEq, Eq, Hash, Clone, Copy)]
/// A QHYCCD control (`CONTROL_ID`) addressed by `is_control_available`,
/// `get_parameter`, `set_parameter`, and `get_parameter_min_max_step`.
///
/// Only the controls this workspace actually touches are named; every other
/// SDK `CONTROL_ID` is preserved as [`ControlType::Other`] carrying its raw
/// value. This mirrors the `zwo-rs` / `svbony-rs` `ControlType` shape (a small
/// semantic subset plus an `Other` escape) rather than transcribing the SDK's
/// full ~90-entry enum. Documentation is taken from the QHYCCD SDK
/// (<https://www.qhyccd.cn/file/repository/publish/SDK/code/QHYCCD%20SDK_API_EN_V2.3.pdf>).
///
/// The variants carry no discriminants (a data-carrying enum cannot be
/// `as u32`-cast); the crate maps each to its SDK `CONTROL_ID` internally, in the
/// SDK's own numbering (`Gain == 6`, `CfwPort == 17`, …), the number given
/// beside each variant below.
pub enum ControlType {
    /// `CONTROL_BRIGHTNESS` (0) — image brightness.
    Brightness,
    /// `CONTROL_WBR` (2) — red white balance.
    Wbr,
    /// `CONTROL_WBB` (3) — blue white balance.
    Wbb,
    /// `CONTROL_WBG` (4) — green white balance.
    Wbg,
    /// `CONTROL_GAIN` (6) — sensor gain.
    Gain,
    /// `CONTROL_OFFSET` (7) — sensor offset (black level).
    Offset,
    /// `CONTROL_EXPOSURE` (8) — exposure time in microseconds.
    Exposure,
    /// `CONTROL_SPEED` (9) — readout speed.
    Speed,
    /// `CONTROL_TRANSFERBIT` (10) — USB transfer bit depth (8 or 16).
    TransferBit,
    /// `CONTROL_USBTRAFFIC` (12) — USB traffic / bandwidth control.
    UsbTraffic,
    /// `CONTROL_CURTEMP` (14) — current sensor temperature (°C).
    CurTemp,
    /// `CONTROL_CURPWM` (15) — current cooler PWM (0–255).
    CurPWM,
    /// `CONTROL_MANULPWM` (16) — manual cooler PWM set-point (0–255).
    ManualPWM,
    /// `CONTROL_CFWPORT` (17) — filter-wheel position (ASCII-offset value).
    CfwPort,
    /// `CONTROL_COOLER` (18) — auto-cooling target temperature (°C).
    Cooler,
    /// `CONTROL_CAM_COLOR` (20) — Bayer matrix / colour support.
    CamColor,
    /// `CAM_BIN1X1MODE` (21) — 1×1 binning support.
    CamBin1x1mode,
    /// `CAM_BIN2X2MODE` (22) — 2×2 binning support.
    CamBin2x2mode,
    /// `CAM_BIN3X3MODE` (23) — 3×3 binning support.
    CamBin3x3mode,
    /// `CAM_BIN4X4MODE` (24) — 4×4 binning support.
    CamBin4x4mode,
    /// `CAM_MECHANICALSHUTTER` (25) — mechanical-shutter presence.
    CamMechanicalShutter,
    /// `CAM_8BITS` (34) — 8-bit image output support.
    Cam8bits,
    /// `CAM_16BITS` (35) — 16-bit image output support.
    Cam16bits,
    /// `CONTROL_CFWSLOTSNUM` (44) — number of filter-wheel slots.
    CfwSlotsNum,
    /// `CONTROL_DDR` (48) — DDR frame buffer support (live-mode capture).
    DDR,
    /// `OutputDataActualBits` (55) — actual bit depth of the output data.
    OutputDataActualBits,
    /// `CAM_SINGLEFRAMEMODE` (57) — single-frame capture support.
    CamSingleFrameMode,
    /// `CAM_LIVEVIDEOMODE` (58) — live-video capture support.
    CamLiveVideoMode,
    /// `CAM_IS_COLOR` (59) — colour-sensor flag.
    CamIsColor,
    /// `CAM_BIN6X6MODE` (75) — 6×6 binning support.
    CamBin6x6mode,
    /// `CAM_BIN8X8MODE` (76) — 8×8 binning support.
    CamBin8x8mode,
    /// Any control outside the subset named above; carries the raw SDK
    /// `CONTROL_ID`, in the width the SDK's own `CONTROL_ID` parameter takes.
    Other(u32),
}

impl ControlType {
    /// The SDK `CONTROL_ID` for this control. The numeric values match the
    /// QHYCCD SDK's own numbering.
    ///
    /// Only the real FFI arms (compiled without `simulation`) and the round-trip
    /// test consume this — the simulated backend keys controls by `ControlType`
    /// directly — so it is dead code on a `simulation` non-test build.
    #[must_use]
    #[cfg_attr(
        all(feature = "simulation", not(test)),
        expect(
            dead_code,
            reason = "the simulated backend keys controls by `ControlType`; only the real FFI arms and the round-trip test call this"
        )
    )]
    pub(crate) const fn to_raw(self) -> u32 {
        match self {
            Self::Brightness => 0,
            Self::Wbr => 2,
            Self::Wbb => 3,
            Self::Wbg => 4,
            Self::Gain => 6,
            Self::Offset => 7,
            Self::Exposure => 8,
            Self::Speed => 9,
            Self::TransferBit => 10,
            Self::UsbTraffic => 12,
            Self::CurTemp => 14,
            Self::CurPWM => 15,
            Self::ManualPWM => 16,
            Self::CfwPort => 17,
            Self::Cooler => 18,
            Self::CamColor => 20,
            Self::CamBin1x1mode => 21,
            Self::CamBin2x2mode => 22,
            Self::CamBin3x3mode => 23,
            Self::CamBin4x4mode => 24,
            Self::CamMechanicalShutter => 25,
            Self::Cam8bits => 34,
            Self::Cam16bits => 35,
            Self::CfwSlotsNum => 44,
            Self::DDR => 48,
            Self::OutputDataActualBits => 55,
            Self::CamSingleFrameMode => 57,
            Self::CamLiveVideoMode => 58,
            Self::CamIsColor => 59,
            Self::CamBin6x6mode => 75,
            Self::CamBin8x8mode => 76,
            Self::Other(v) => v,
        }
    }

    /// The [`ControlType`] for an SDK `CONTROL_ID` — the inverse of
    /// [`Self::to_raw`]. Unnamed ids round-trip through [`ControlType::Other`].
    /// No runtime path converts a raw id back to a `ControlType`, so it is
    /// test-only: the round-trip test is its one caller.
    #[cfg(test)]
    #[must_use]
    const fn from_raw(v: u32) -> Self {
        match v {
            0 => Self::Brightness,
            2 => Self::Wbr,
            3 => Self::Wbb,
            4 => Self::Wbg,
            6 => Self::Gain,
            7 => Self::Offset,
            8 => Self::Exposure,
            9 => Self::Speed,
            10 => Self::TransferBit,
            12 => Self::UsbTraffic,
            14 => Self::CurTemp,
            15 => Self::CurPWM,
            16 => Self::ManualPWM,
            17 => Self::CfwPort,
            18 => Self::Cooler,
            20 => Self::CamColor,
            21 => Self::CamBin1x1mode,
            22 => Self::CamBin2x2mode,
            23 => Self::CamBin3x3mode,
            24 => Self::CamBin4x4mode,
            25 => Self::CamMechanicalShutter,
            34 => Self::Cam8bits,
            35 => Self::Cam16bits,
            44 => Self::CfwSlotsNum,
            48 => Self::DDR,
            55 => Self::OutputDataActualBits,
            57 => Self::CamSingleFrameMode,
            58 => Self::CamLiveVideoMode,
            59 => Self::CamIsColor,
            75 => Self::CamBin6x6mode,
            76 => Self::CamBin8x8mode,
            other => Self::Other(other),
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod control_type_tests {
    use super::ControlType;

    /// Every named variant round-trips through its raw SDK `CONTROL_ID`, so the
    /// two hand-written `to_raw`/`from_raw` matches can never silently drift.
    #[test]
    fn named_variants_round_trip() {
        let named = [
            ControlType::Brightness,
            ControlType::Wbr,
            ControlType::Wbb,
            ControlType::Wbg,
            ControlType::Gain,
            ControlType::Offset,
            ControlType::Exposure,
            ControlType::Speed,
            ControlType::TransferBit,
            ControlType::UsbTraffic,
            ControlType::CurTemp,
            ControlType::CurPWM,
            ControlType::ManualPWM,
            ControlType::CfwPort,
            ControlType::Cooler,
            ControlType::CamColor,
            ControlType::CamBin1x1mode,
            ControlType::CamBin2x2mode,
            ControlType::CamBin3x3mode,
            ControlType::CamBin4x4mode,
            ControlType::CamMechanicalShutter,
            ControlType::Cam8bits,
            ControlType::Cam16bits,
            ControlType::CfwSlotsNum,
            ControlType::DDR,
            ControlType::OutputDataActualBits,
            ControlType::CamSingleFrameMode,
            ControlType::CamLiveVideoMode,
            ControlType::CamIsColor,
            ControlType::CamBin6x6mode,
            ControlType::CamBin8x8mode,
        ];
        for control in named {
            assert_eq!(ControlType::from_raw(control.to_raw()), control);
        }
    }

    /// A control id outside the named subset survives as `Other`, and the key
    /// SDK ids keep their documented numeric values.
    #[test]
    fn unnamed_id_survives_as_other() {
        assert_eq!(ControlType::from_raw(1), ControlType::Other(1));
        assert_eq!(ControlType::Other(1).to_raw(), 1);
        assert_eq!(ControlType::Gain.to_raw(), 6);
        assert_eq!(ControlType::CfwPort.to_raw(), 17);
        assert_eq!(ControlType::CamBin8x8mode.to_raw(), 76);
    }
}

// --- real-hardware handle machinery (compiled only without `simulation`) ------
//
// A simulated camera holds a `SimulatedCameraState` instead of a `HandleCell`,
// and every camera method forks at compile time on the feature (see the sibling
// `zwo-rs` / `svbony-rs` crates). These items therefore never touch the
// simulation types and always call the real `libqhyccd-sys` FFI.

// The handle cell below is compiled into the **test** build of the simulation
// variant as well as into every real build. The crate's own tests build the
// simulated library `--cfg test` (there is no real-arm test target — linking one
// would have `bazel coverage` instrument every compiled-out FFI arm as
// never-executed), and the ownership rule this cell carries is the one part of
// the real arm that can be tested without hardware. Only the FFI `Drop` stays
// real-arm-only, so a test cell holds a pointer nothing ever dereferences.
#[cfg(any(not(feature = "simulation"), test))]
#[derive(Debug, PartialEq, Eq, Copy, Clone)]
pub struct QHYCCDHandle {
    pub ptr: *const std::ffi::c_void,
}

// SAFETY: the struct holds a raw pointer (`*const c_void`), which makes it
// `!Send + !Sync` by default — so these impls are REQUIRED for `Camera`
// (whose real backend is `Arc<HandleCell>`) to be `Send + Sync`, which it must be
// to move across the async runtime / blocking threads. The pointer is an opaque
// QHYCCD SDK handle that is never dereferenced in Rust.
//
// What makes sharing it sound is that the handle is unreachable outside
// [`HandleCell::with_handle`], which holds the cell's read lock across the FFI
// call, while `open` / `close` take the write lock. An SDK call therefore cannot
// overlap the `CloseQHYCCD` that frees the handle it is using, whatever the
// driver above does — the guarantee the sibling `zwo-rs` / `svbony-rs` backends
// get from holding their handle mutex across the call.
//
// Two non-close calls on one handle still run concurrently, deliberately: that
// is what QHY drivers do in practice (INDI's `indi-qhy` polls
// `GetQHYCCDParam(CONTROL_CURTEMP)` from its event-loop timer while
// `GetQHYCCDSingleFrame` blocks on its imaging thread, holding no lock), and the
// SDK manual takes no position on it. Excluding a close is the property nobody
// gets for free; indi-qhy buys it with a `pthread_join` before `CloseQHYCCD`.
#[cfg(any(not(feature = "simulation"), test))]
unsafe impl Send for QHYCCDHandle {}
#[cfg(any(not(feature = "simulation"), test))]
unsafe impl Sync for QHYCCDHandle {}

/// RAII owner of one open QHYCCD device handle. Wraps the `RwLock<Option<..>>`
/// cell so a [`Drop`] can close the device when the last strong reference is
/// released — the zwo/svbony convention (`Camera: Drop`); without it a camera
/// dropped while open would leak its handle. The cell is
/// shared as `Arc<HandleCell>` by a [`Camera`] and its clones — including the
/// filter wheel, which a QHY CFW is driven through the *same* camera handle — so
/// `CloseQHYCCD` runs exactly once, on the last clone's drop.
///
/// `Drop` closes only an *open* handle (`Some`), so an explicit
/// [`Camera::close`] (which `take()`s the `Option`) makes it a no-op.
#[cfg(any(not(feature = "simulation"), test))]
#[derive(Debug)]
pub struct HandleCell {
    inner: RwLock<Option<QHYCCDHandle>>,
}

#[cfg(any(not(feature = "simulation"), test))]
impl HandleCell {
    /// A fresh, unopened handle cell.
    pub(crate) const fn new() -> Self {
        Self {
            inner: RwLock::new(None),
        }
    }

    /// Run one SDK call on the open handle, holding the cell's read lock for
    /// exactly as long as the call.
    ///
    /// This is the only route to the handle for an SDK *call*: the cell hands
    /// out no raw lock, and its only other pointer access is
    /// [`Self::close_with`], which holds the write lock. Taking a closure
    /// rather than returning the pointer means the borrow ends with the call,
    /// so scoping the handle to the guard is what the signature makes easy and
    /// a caller has to go out of its way to widen it. That last step is
    /// discipline rather than a guarantee — `T` is unconstrained, so a closure
    /// that returned the pointer would carry it past the guard. Use the handle
    /// inside `f` and let it go. `close_with` takes the write lock, so a close
    /// waits for a call in flight
    /// instead of running `CloseQHYCCD` while another thread is inside the SDK
    /// with that pointer — which would free the device beneath libusb, an error
    /// libusb reports as a `usbi_mutex_lock` assertion and which can corrupt the
    /// context every other QHY device on the bus shares.
    ///
    /// Two calls do not wait for each other — they are both read guards — so a
    /// temperature poll runs during a readout, as `indi-qhy` also does.
    ///
    /// `parking_lot::RwLock` cannot be poisoned, so the only failure is an
    /// unopened handle (`None`), reported as [`QHYError::CameraNotOpen`] to
    /// match the simulation backend. `f` does not run in that case.
    ///
    /// That failure logs at `debug`, not `error`: whether a closed handle is a
    /// problem is the caller's to judge, and for the callers that reach here
    /// most often it is not one. A capability probe — `is_control_available`,
    /// and so ASCOM's `HasShutter` / `CanSetCCDTemperature` above it — asks the
    /// device a question it is entitled to answer "no" to while disconnected,
    /// and takes `CameraNotOpen` as exactly that. Logging it as an error would
    /// fill an unattended rig's log with lines no operator can act on, and
    /// `is_control_available` already reports its own failure at `debug`.
    pub(crate) fn with_handle<T>(&self, f: impl FnOnce(*const std::ffi::c_void) -> T) -> Result<T> {
        // The named guard holds the read lock to end of scope, across the
        // whole SDK call — that is the close-vs-call exclusion. Handing `f`
        // a handle borrowed from the guard (`as_ref`) is the refactor-proofing
        // on top: a change that dropped or narrowed `cell` while the handle
        // reference is in use fails to compile instead of silently shortening
        // the lock.
        let cell = self.inner.read();
        cell.as_ref().map_or_else(
            || {
                tracing::debug!(error = ?QHYError::CameraNotOpen);
                Err(QHYError::CameraNotOpen)
            },
            |handle| Ok(f(handle.ptr)),
        )
    }

    /// Install an open handle, holding the write lock across the SDK's open so
    /// nothing observes a half-open cell.
    pub(crate) fn open_with<F>(&self, f: F) -> Result<()>
    where
        F: FnOnce() -> Result<*const std::ffi::c_void>,
    {
        let mut cell = self.inner.write();
        // Idempotent under the lock, the way `close_with` is. Callers check
        // whether the camera is open before asking for one, but that check
        // cannot be inside this lock, so two opens racing it would both reach
        // the SDK and the second handle would overwrite — and strand — the
        // first. Re-checking here is what makes the pair atomic.
        if cell.is_some() {
            return Ok(());
        }
        *cell = Some(QHYCCDHandle { ptr: f()? });
        drop(cell);
        Ok(())
    }

    /// Release the handle, holding the write lock across the SDK's close so it
    /// cannot run while a call is inside the SDK with that pointer. The cell is
    /// emptied only once the close has succeeded, so a failed close leaves a
    /// handle that is still the SDK's to free rather than one nothing owns. A
    /// cell that holds nothing is left alone.
    pub(crate) fn close_with<F>(&self, f: F) -> Result<()>
    where
        F: FnOnce(*const std::ffi::c_void) -> Result<()>,
    {
        let mut cell = self.inner.write();
        match *cell {
            Some(handle) => {
                f(handle.ptr)?;
                cell.take();
                drop(cell);
                Ok(())
            }
            None => Ok(()),
        }
    }

    /// Whether the cell currently holds an open handle.
    pub(crate) fn is_open(&self) -> bool {
        self.inner.read().is_some()
    }

    /// Whether a close could take the cell right now. A close needs the write
    /// lock, so this is false for exactly as long as a call is in flight.
    #[cfg(test)]
    pub(crate) fn close_could_run(&self) -> bool {
        self.inner.try_write().is_some()
    }

    /// Whether another SDK call could start right now. Calls take read guards,
    /// so this stays true while one is already in flight.
    #[cfg(test)]
    pub(crate) fn call_could_start(&self) -> bool {
        self.inner.try_read().is_some()
    }
}

#[cfg(not(feature = "simulation"))]
impl Drop for HandleCell {
    fn drop(&mut self) {
        // Best-effort last-drop close. `get_mut()` is contention-free — we hold
        // the only strong reference at drop. Closing a `None` handle is skipped,
        // so a prior explicit `close()` (or `Sdk::drop`'s pre-release close)
        // makes this a no-op rather than a double-close.
        if let Some(handle) = self.inner.get_mut().take() {
            match unsafe { crate::sys::CloseQHYCCD(handle.ptr) } {
                crate::sys::QHYCCD_SUCCESS => {}
                _ => {
                    tracing::error!(
                        error = ?crate::QHYError::Sdk { op: "close_camera" },
                        "failed to close camera handle on drop"
                    );
                }
            }
        }
    }
}

// --- the Camera device --------------------------------------------------------

/// The representation of a camera. It is constructed by the SDK and can be used to
/// interact with the camera.
///
/// The real/simulated backend is chosen at **compile time** by the `simulation`
/// feature (matching the sibling `zwo-rs` / `svbony-rs` crates): without it a
/// `Camera` owns a shared FFI `HandleCell`; with it, a shared
/// `SimulatedCameraState`. Both are shared via `Arc` so a `Camera` stays `Clone`
/// and its filter wheel drives the *same* device. Two cameras are equal when they
/// share an `id`, regardless of the live backend.
#[derive(Debug, Clone)]
pub struct Camera {
    id: String,
    /// Real backend (compiled without `simulation`): the shared open-handle cell.
    /// Closed on the last clone's drop (see [`HandleCell`]).
    #[cfg(not(feature = "simulation"))]
    handle: Arc<HandleCell>,
    /// Simulated backend (compiled with `simulation`): the shared mutable device
    /// state, so a `Camera` clone and its filter wheel act on one simulated device.
    #[cfg(feature = "simulation")]
    state: Arc<RwLock<SimulatedCameraState>>,
}

impl PartialEq for Camera {
    /// Two cameras are equal when they share an `id`, regardless of the live
    /// backend handle / simulated state.
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Camera {
    /// Creates a new instance of the camera. The [`Sdk`](crate::Sdk) automatically finds all cameras and provides them in its `cameras()` iterator. Creating
    /// a camera manually should only be needed for rare cases.
    /// # Example
    /// ```no_run
    /// use qhyccd_rs::{Sdk, Camera};
    /// let camera = Camera::new("camera id from sdk".to_string());
    /// println!("Camera: {:?}", camera);
    /// ```
    #[cfg(not(feature = "simulation"))]
    #[must_use]
    pub fn new(id: String) -> Self {
        Self {
            id,
            handle: Arc::new(HandleCell::new()),
        }
    }

    /// Creates a new simulated camera instance
    ///
    /// # Example
    /// ```no_run
    /// use qhyccd_rs::Camera;
    /// use qhyccd_rs::simulation::SimulatedCameraConfig;
    ///
    /// let config = SimulatedCameraConfig::default()
    ///     .with_filter_wheel(5)
    ///     .with_cooler();
    /// let camera = Camera::new_simulated(config);
    /// ```
    #[cfg(feature = "simulation")]
    #[must_use]
    pub fn new_simulated(config: simulation::SimulatedCameraConfig) -> Self {
        let id = config.id.clone();
        Self {
            id,
            state: Arc::new(RwLock::new(SimulatedCameraState::new(config))),
        }
    }

    /// Returns true if this is a simulated camera. Constant per build: every
    /// camera is simulated with the `simulation` feature, and none without it.
    #[cfg(feature = "simulation")]
    #[must_use]
    pub const fn is_simulated(&self) -> bool {
        true
    }

    /// Returns true if this is a simulated camera (always false without the
    /// `simulation` feature).
    #[cfg(not(feature = "simulation"))]
    #[must_use]
    pub const fn is_simulated(&self) -> bool {
        false
    }

    /// Returns the id of the camera
    /// # Example
    /// ```no_run
    /// use qhyccd_rs::Sdk;
    /// let sdk = Sdk::new().expect("SDK::new failed");
    /// let camera = sdk.cameras().last().expect("no camera found");
    /// println!("Camera id: {}", camera.id());
    /// ```
    #[must_use]
    pub const fn id(&self) -> &str {
        self.id.as_str()
    }
}

// --- lifecycle: open / close / init / is_open ------------------------------
impl Camera {
    /// Opens a camera with the given id. The SDK automatically finds all connected cameras upon initialization
    /// but does not call open on the cameras. You have to call open on the camera you want to use. Calling open
    /// on a camera that is already open does not do anything.
    /// # Errors
    /// Returns [`QHYError::InvalidCameraId`] if the id contains an interior
    /// NUL byte, or [`QHYError::Sdk`] if the SDK cannot open the device.
    /// # Example
    /// ```no_run
    /// use qhyccd_rs::{Sdk,Camera};
    /// let sdk = Sdk::new().expect("SDK::new failed");
    /// let camera = sdk.cameras().last().expect("no camera found");
    /// camera.open().expect("open failed");
    /// ```
    pub fn open(&self) -> Result<()> {
        if self.is_open()? {
            return Ok(());
        }
        #[cfg(not(feature = "simulation"))]
        {
            self.handle
                .open_with(|| match std::ffi::CString::new(self.id.clone()) {
                    Ok(c_id) => {
                        let handle = unsafe { OpenQHYCCD(c_id.as_ptr()) };
                        if handle.is_null() {
                            let error = QHYError::Sdk { op: "open_camera" };
                            tracing::error!(error = ?error);
                            return Err(error);
                        }
                        Ok(handle)
                    }
                    Err(error) => {
                        tracing::error!(error = ?error);
                        Err(error.into())
                    }
                })
        }
        #[cfg(feature = "simulation")]
        {
            let mut state = self.state.write();
            // `OpenQHYCCD` finds no device for an id that has left the bus.
            if !state.on_bus() {
                let error = QHYError::Sdk { op: "open_camera" };
                tracing::error!(error = ?error);
                return Err(error);
            }
            state.is_open = true;
            state.cfw_plug_asks = 0;
            drop(state);
            Ok(())
        }
    }

    /// Closes the camera. If you have to call this function, you can then open the camera again by
    /// calling `open`. Calling close on a camera that is not open does not do anything.
    /// # Errors
    /// Returns [`QHYError::Sdk`] if the SDK close fails (the handle is kept,
    /// so the device still has an owner).
    /// # Example
    /// ```no_run
    /// use qhyccd_rs::{Sdk,Camera};
    /// let sdk = Sdk::new().expect("SDK::new failed");
    /// let camera = sdk.cameras().last().expect("no camera found");
    /// camera.open().expect("open failed");
    /// camera.close().expect("close failed");
    /// ```
    pub fn close(&self) -> Result<()> {
        if !self.is_open()? {
            return Ok(());
        }
        #[cfg(not(feature = "simulation"))]
        {
            self.handle
                .close_with(|handle| check(unsafe { CloseQHYCCD(handle) }, "close_camera"))
        }
        #[cfg(feature = "simulation")]
        {
            let mut state = self.state.write();
            // A failed `CloseQHYCCD` keeps the handle, so the camera still reads
            // open (`HandleCell::close_with`).
            if state.close_fails() {
                return Err(QHYError::Sdk { op: "close_camera" });
            }
            state.is_open = false;
            state.is_initialized = false;
            // Real `CloseQHYCCD` destroys the device handle; a later `open()`
            // yields a fresh device with NO retained session state. Clear the
            // per-session imaging state so a `close()` -> `open()` cycle presents a
            // clean device — otherwise a stale `live_mode_active` / `captured_image`
            // / `exposure_start` makes `get_live_frame` / `get_single_frame`
            // falsely succeed with no intervening `begin_live()` / exposure, a
            // false pass real hardware can never produce.
            state.live_mode_active = false;
            state.captured_image = None;
            state.captured_image_metadata = None;
            state.exposure_start = None;
            state.stream_mode = None;
            drop(state);
            Ok(())
        }
    }

    /// initializes the camera to a new session - use this to change from `LiveMode` to `SingleFrameMode` for instance
    /// # Errors
    /// Returns [`QHYError::CameraNotOpen`] if the camera is not open, or
    /// [`QHYError::Sdk`] if the SDK rejects the (re)initialisation.
    /// # Example
    /// ```no_run
    /// use qhyccd_rs::{Sdk, StreamMode};
    /// let sdk = Sdk::new().expect("SDK::new failed");
    /// let camera = sdk.cameras().last().expect("no camera found");
    /// camera.open().expect("open failed");
    /// camera.set_stream_mode(StreamMode::LiveMode).expect("set_stream_mode failed");
    /// camera.init().expect("init failed");
    /// ```
    pub fn init(&self) -> Result<()> {
        #[cfg(not(feature = "simulation"))]
        {
            check(
                self.handle
                    .with_handle(|handle| unsafe { InitQHYCCD(handle) })?,
                "init_camera",
            )
        }
        #[cfg(feature = "simulation")]
        {
            let mut state = self.state.write();
            if !state.answers() {
                return Err(QHYError::CameraNotOpen);
            }
            state.is_initialized = true;
            // Reset ROI to full frame based on current readout mode
            // The mode index is an SDK `u32` and the mode table is a `Vec`. An
            // index this target cannot address falls back to the full chip,
            // exactly as an out-of-range one already does.
            let mode_index = usize::try_from(state.readout_mode).ok();
            let (width, height) = mode_index
                .and_then(|i| state.config.readout_modes.get(i))
                .map_or(
                    (
                        state.config.chip_info.image_width,
                        state.config.chip_info.image_height,
                    ),
                    |(_, res)| *res,
                );
            state.roi = CCDChipArea {
                start_x: 0,
                start_y: 0,
                width,
                height,
            };
            drop(state);
            Ok(())
        }
    }

    /// Returns `true` if the camera is open
    /// # Errors
    /// Infallible on both backends; the `Result` keeps the lifecycle surface
    /// uniform with the sibling camera crates.
    /// # Example
    /// ```no_run
    /// use qhyccd_rs::{Sdk,Camera};
    /// let sdk = Sdk::new().expect("SDK::new failed");
    /// let camera = sdk.cameras().last().expect("no camera found"); // this does not open the camera
    /// camera.open().expect("open failed");
    /// let is_open = camera.is_open();
    /// println!("Is camera open: {:?}", is_open);
    /// ```
    pub fn is_open(&self) -> Result<bool> {
        #[cfg(not(feature = "simulation"))]
        {
            Ok(self.handle.is_open())
        }
        #[cfg(feature = "simulation")]
        {
            let state = self.state.read();
            Ok(state.is_open)
        }
    }
}

// --- configuration: stream mode / readout mode / binning / debayer / ROI / bit mode
impl Camera {
    /// Sets the stream mode of the camera
    /// # Errors
    /// Returns [`QHYError::CameraNotOpen`] if the camera is not open, or
    /// [`QHYError::Sdk`] if the SDK rejects the mode change.
    /// # Example
    /// ```no_run
    /// use qhyccd_rs::{Sdk,Camera,StreamMode};
    /// let sdk = Sdk::new().expect("SDK::new failed");
    /// let camera = sdk.cameras().last().expect("no camera found");
    /// camera.open().expect("open failed");
    /// camera.set_stream_mode(StreamMode::LiveMode).expect("set_stream_mode failed");
    /// ```
    pub fn set_stream_mode(&self, mode: StreamMode) -> Result<()> {
        #[cfg(not(feature = "simulation"))]
        {
            check(
                self.handle
                    .with_handle(|handle| unsafe { SetQHYCCDStreamMode(handle, u8::from(mode)) })?,
                "set_stream_mode",
            )
        }
        #[cfg(feature = "simulation")]
        {
            let mut state = self.state.write();
            if !state.answers() {
                return Err(QHYError::CameraNotOpen);
            }
            state.stream_mode = Some(mode);
            drop(state);
            Ok(())
        }
    }

    /// Sets the readout mode of the camera with the id of the `ReadoutMode` between 0 and the value
    /// returned by `get_number_of_readout_modes`
    /// # Errors
    /// Returns [`QHYError::CameraNotOpen`] if the camera is not open, or
    /// [`QHYError::Sdk`] if the SDK rejects the mode — including an index the
    /// camera does not have.
    /// # Example
    /// ```no_run
    /// use qhyccd_rs::{Sdk,Camera};
    /// let sdk = Sdk::new().expect("SDK::new failed");
    /// let camera = sdk.cameras().last().expect("no camera found");
    /// camera.open().expect("open failed");
    /// camera.set_readout_mode(0).expect("set_readout_mode failed");
    /// ```
    pub fn set_readout_mode(&self, mode: u32) -> Result<()> {
        #[cfg(not(feature = "simulation"))]
        {
            check(
                self.handle
                    .with_handle(|handle| unsafe { SetQHYCCDReadMode(handle, mode) })?,
                "set_readout_mode",
            )
        }
        #[cfg(feature = "simulation")]
        {
            let mut state = self.state.write();
            if !state.answers() {
                return Err(QHYError::CameraNotOpen);
            }
            // An index this target cannot address is out of range by definition.
            if !usize::try_from(mode).is_ok_and(|i| i < state.config.readout_modes.len()) {
                return Err(QHYError::Sdk {
                    op: "set_readout_mode",
                });
            }
            state.readout_mode = mode;
            drop(state);
            Ok(())
        }
    }

    /// Sets the binning mode of the camera
    /// Only symmetric binnings are supported
    /// # Errors
    /// Returns [`QHYError::CameraNotOpen`] if the camera is not open, or
    /// [`QHYError::Sdk`] if the SDK rejects the binning.
    /// # Example
    /// ```no_run
    /// use qhyccd_rs::{Sdk,Camera};
    /// let sdk = Sdk::new().expect("SDK::new failed");
    /// let camera = sdk.cameras().last().expect("no camera found");
    /// camera.open().expect("open failed");
    /// camera.set_bin_mode(1, 1).expect("set_bin_mode failed");
    /// ```
    pub fn set_bin_mode(&self, bin_x: u32, bin_y: u32) -> Result<()> {
        #[cfg(not(feature = "simulation"))]
        {
            check(
                self.handle
                    .with_handle(|handle| unsafe { SetQHYCCDBinMode(handle, bin_x, bin_y) })?,
                "set_bin_mode",
            )
        }
        #[cfg(feature = "simulation")]
        {
            let mut state = self.state.write();
            if !state.answers() {
                return Err(QHYError::CameraNotOpen);
            }
            state.binning = (bin_x, bin_y);
            drop(state);
            Ok(())
        }
    }

    /// Turns the SDK's debayering on or off; not every camera supports it
    /// # Errors
    /// Returns [`QHYError::CameraNotOpen`] if the camera is not open, or
    /// [`QHYError::Sdk`] if the SDK rejects the change (per the note above,
    /// not every camera supports it).
    /// # Example
    /// ```no_run
    /// use qhyccd_rs::{Sdk,Camera};
    /// let sdk = Sdk::new().expect("SDK::new failed");
    /// let camera = sdk.cameras().last().expect("no camera found");
    /// camera.open().expect("open failed");
    /// camera.set_debayer(true).expect("set_debayer failed");
    /// ```
    pub fn set_debayer(&self, on: bool) -> Result<()> {
        #[cfg(not(feature = "simulation"))]
        {
            check(
                self.handle
                    .with_handle(|handle| unsafe { SetQHYCCDDebayerOnOff(handle, on) })?,
                "set_debayer",
            )
        }
        #[cfg(feature = "simulation")]
        {
            let mut state = self.state.write();
            if !state.answers() {
                return Err(QHYError::CameraNotOpen);
            }
            state.debayer_enabled = on;
            drop(state);
            Ok(())
        }
    }

    /// Sets the Region of interest of the camera
    /// # Errors
    /// Returns [`QHYError::CameraNotOpen`] if the camera is not open, or
    /// [`QHYError::Sdk`] if the SDK rejects the region.
    /// # Example
    /// ```no_run
    /// use qhyccd_rs::{Sdk,Camera, CCDChipArea};
    /// let sdk = Sdk::new().expect("SDK::new failed");
    /// let camera = sdk.cameras().last().expect("no camera found");
    /// camera.open().expect("open failed");
    /// let roi = CCDChipArea {
    ///     start_x: 0,
    ///     start_y: 0,
    ///     width: 640,
    ///     height: 480,
    /// };
    /// camera.set_roi(roi).expect("set_roi failed");
    /// ```
    pub fn set_roi(&self, roi: CCDChipArea) -> Result<()> {
        #[cfg(not(feature = "simulation"))]
        {
            check(
                self.handle.with_handle(|handle| unsafe {
                    SetQHYCCDResolution(handle, roi.start_x, roi.start_y, roi.width, roi.height)
                })?,
                "set_roi",
            )
        }
        #[cfg(feature = "simulation")]
        {
            let mut state = self.state.write();
            if !state.answers() {
                return Err(QHYError::CameraNotOpen);
            }
            state.roi = roi;
            drop(state);
            Ok(())
        }
    }

    /// Read back the ROI the SDK is actually reading out.
    ///
    /// This is the region the next frame is laid out in, which is not
    /// necessarily the region the last [`set_roi`](Self::set_roi) asked for:
    /// the SDK is free to adjust a request to what the sensor's readout can
    /// deliver, and a frame unpacked with the requested geometry instead of
    /// this one comes out sheared.
    /// # Errors
    /// Returns [`QHYError::CameraNotOpen`] if the camera is not open, or
    /// [`QHYError::Sdk`] if the SDK call fails.
    /// # Example
    /// ```no_run
    /// use qhyccd_rs::{Sdk,Camera};
    /// let sdk = Sdk::new().expect("SDK::new failed");
    /// let camera = sdk.cameras().last().expect("no camera found");
    /// camera.open().expect("open failed");
    /// let roi = camera.get_current_roi().expect("get_current_roi failed");
    /// println!("Current ROI: {:?}", roi);
    /// ```
    pub fn get_current_roi(&self) -> Result<CCDChipArea> {
        #[cfg(not(feature = "simulation"))]
        {
            let mut start_x: u32 = 0;
            let mut start_y: u32 = 0;
            let mut width: u32 = 0;
            let mut height: u32 = 0;
            let status = self.handle.with_handle(|handle| unsafe {
                GetQHYCCDCurrentROI(
                    handle,
                    &raw mut start_x,
                    &raw mut start_y,
                    &raw mut width,
                    &raw mut height,
                )
            })?;
            if status == QHYCCD_SUCCESS {
                Ok(CCDChipArea {
                    start_x,
                    start_y,
                    width,
                    height,
                })
            } else {
                let error = QHYError::Sdk {
                    op: "get_current_roi",
                };
                tracing::error!(error = ?error);
                Err(error)
            }
        }
        #[cfg(feature = "simulation")]
        {
            let state = self.state.read();
            if !state.answers() {
                return Err(QHYError::CameraNotOpen);
            }
            Ok(state.roi)
        }
    }

    /// Sets the USB transfer mode to either 8 or 16 bit
    ///
    /// # Errors
    /// Returns [`QHYError::CameraNotOpen`] if the camera is not open, or
    /// [`QHYError::Sdk`] if the SDK rejects the depth.
    /// # Example
    /// ```no_run
    /// use qhyccd_rs::{Sdk,Camera};
    /// let sdk = Sdk::new().expect("SDK::new failed");
    /// let camera = sdk.cameras().last().expect("no camera found");
    /// camera.open().expect("open failed");
    /// camera.set_bit_mode(16).expect("set_bit_mode failed");
    /// ```
    pub fn set_bit_mode(&self, mode: u32) -> Result<()> {
        #[cfg(not(feature = "simulation"))]
        {
            check(
                self.handle
                    .with_handle(|handle| unsafe { SetQHYCCDBitsMode(handle, mode) })?,
                "set_bit_mode",
            )
        }
        #[cfg(feature = "simulation")]
        {
            let mut state = self.state.write();
            if !state.answers() {
                return Err(QHYError::CameraNotOpen);
            }
            state.bit_depth = mode;
            drop(state);
            Ok(())
        }
    }
}

// --- device info: model / firmware / type / chip info / overscan / effective area
impl Camera {
    /// Returns the model of the camera, which the SDK reads from the camera's
    /// id (`GetQHYCCDModel(id, …)`): the camera need not be open, so this is
    /// safe to call on one this process has only enumerated.
    /// # Errors
    /// Returns [`QHYError::InvalidCameraId`] if the id contains an interior
    /// NUL byte, [`QHYError::Sdk`] if the SDK call fails or returns an
    /// unterminated string, or [`QHYError::InvalidUtf8`] if the model name is
    /// not UTF-8.
    /// # Example
    /// ```no_run
    /// use qhyccd_rs::{Sdk,Camera};
    /// let sdk = Sdk::new().expect("SDK::new failed");
    /// let camera = sdk.cameras().last().expect("no camera found");
    /// let model = camera.get_model().expect("get_model failed");
    /// println!("Camera model: {}", model);
    /// ```
    pub fn get_model(&self) -> Result<String> {
        #[cfg(not(feature = "simulation"))]
        {
            let c_id = std::ffi::CString::new(self.id.clone())?;
            let mut model: [c_char; 128] = [0; 128];
            let status = unsafe { GetQHYCCDModel(c_id.as_ptr(), model.as_mut_ptr()) };
            if status == QHYCCD_SUCCESS {
                // Bounded decode: the SDK documents no maximum length and no NUL
                // guarantee, so scan for the terminator WITHIN the fixed 128-byte
                // buffer rather than with an unbounded `CStr::from_ptr` (which
                // would over-read past the array if the SDK ever filled all 128
                // bytes without a NUL). A missing terminator becomes a clean
                // error, not UB. 128 matches INDI's `QHYReadModeInfo::label`.
                let bytes =
                    unsafe { std::slice::from_raw_parts(model.as_ptr().cast::<u8>(), model.len()) };
                let model = CStr::from_bytes_until_nul(bytes)
                    .map_err(|_| QHYError::Sdk { op: "get_model" })?
                    .to_str()
                    .inspect_err(|error| tracing::error!(error = ?error))?;
                Ok(model.to_string())
            } else {
                let error = QHYError::Sdk { op: "get_model" };
                tracing::error!(error = ?error);
                Err(error)
            }
        }
        #[cfg(feature = "simulation")]
        {
            Ok(self.state.read().config.model.clone())
        }
    }

    /// Returns the firmware version of the camera
    /// # Errors
    /// Returns [`QHYError::CameraNotOpen`] if the camera is not open, or
    /// [`QHYError::Sdk`] if the SDK call fails.
    /// # Example
    /// ```no_run
    /// use qhyccd_rs::{Sdk,Camera};
    /// let sdk = Sdk::new().expect("SDK::new failed");
    /// let camera = sdk.cameras().last().expect("no camera found");
    /// camera.open().expect("open failed");
    /// let firmware_version = camera.get_firmware_version().expect("get_firmware_version failed");
    /// println!("Firmware version: {}", firmware_version);
    /// ```
    pub fn get_firmware_version(&self) -> Result<String> {
        #[cfg(not(feature = "simulation"))]
        {
            let mut version = [0u8; 32];
            let status = self.handle.with_handle(|handle| unsafe {
                GetQHYCCDFWVersion(handle, version.as_mut_ptr())
            })?;
            if status == QHYCCD_SUCCESS {
                if version[0] >> 4 <= 9 {
                    Ok(format!(
                        "Firmware version: 20{}_{}_{}",
                        u32::from(version[0] >> 4).saturating_add(0x10),
                        version[0] & 0x0F,
                        version[1]
                    ))
                } else {
                    Ok(format!(
                        "Firmware version: 20{}_{}_{}",
                        u32::from(version[0] >> 4),
                        version[0] & 0x0F,
                        version[1]
                    ))
                }
            } else {
                let error = QHYError::Sdk {
                    op: "get_firmware_version",
                };
                tracing::error!(error = ?error);
                Err(error)
            }
        }
        #[cfg(feature = "simulation")]
        {
            let state = self.state.read();
            if !state.answers() {
                return Err(QHYError::CameraNotOpen);
            }
            Ok(state.config.firmware_version.clone())
        }
    }

    /// Not sure what this does, for a QHY178M Cool it returns 4010
    /// # Errors
    /// Returns [`QHYError::CameraNotOpen`] if the camera is not open, or
    /// [`QHYError::Sdk`] if the SDK call fails.
    /// # Example
    /// ```no_run
    /// use qhyccd_rs::{Sdk,Camera};
    /// let sdk = Sdk::new().expect("SDK::new failed");
    /// let camera = sdk.cameras().last().expect("no camera found");
    /// camera.open().expect("open failed");
    /// let camera_type = camera.get_type().expect("get_type failed");
    /// println!("Camera type: {}", camera_type);
    /// ```
    pub fn get_type(&self) -> Result<u32> {
        #[cfg(not(feature = "simulation"))]
        {
            let status = self
                .handle
                .with_handle(|handle| unsafe { GetQHYCCDType(handle) })?;
            match status {
                QHYCCD_ERROR => {
                    let error = QHYError::Sdk { op: "get_type" };
                    tracing::error!(error = ?error);
                    Err(error)
                }
                camera_type => Ok(camera_type),
            }
        }
        #[cfg(feature = "simulation")]
        {
            let state = self.state.read();
            if !state.answers() {
                return Err(QHYError::CameraNotOpen);
            }
            Ok(state.config.camera_type)
        }
    }

    /// Returns the CCD chip information
    /// # Errors
    /// Returns [`QHYError::CameraNotOpen`] if the camera is not open, or
    /// [`QHYError::Sdk`] if the SDK call fails.
    /// # Example
    /// ```no_run
    /// use qhyccd_rs::{Sdk,Camera};
    /// let sdk = Sdk::new().expect("SDK::new failed");
    /// let camera = sdk.cameras().last().expect("no camera found");
    /// camera.open().expect("open failed");
    /// let ccd_info = camera.get_ccd_info().expect("get_ccd_info failed");
    /// println!("CCD info: {:?}", ccd_info);
    /// ```
    pub fn get_ccd_info(&self) -> Result<CCDChipInfo> {
        #[cfg(not(feature = "simulation"))]
        {
            let mut chip_width: f64 = 0.0;
            let mut chip_height: f64 = 0.0;
            let mut image_width: u32 = 0;
            let mut image_height: u32 = 0;
            let mut pixel_width: f64 = 0.0;
            let mut pixel_height: f64 = 0.0;
            let mut bits_per_pixel: u32 = 0;
            let status = self.handle.with_handle(|handle| unsafe {
                GetQHYCCDChipInfo(
                    handle,
                    &raw mut chip_width,
                    &raw mut chip_height,
                    &raw mut image_width,
                    &raw mut image_height,
                    &raw mut pixel_width,
                    &raw mut pixel_height,
                    &raw mut bits_per_pixel,
                )
            })?;
            if status == QHYCCD_SUCCESS {
                Ok(CCDChipInfo {
                    chip_width,
                    chip_height,
                    image_width,
                    image_height,
                    pixel_width,
                    pixel_height,
                    bits_per_pixel,
                })
            } else {
                let error = QHYError::Sdk { op: "get_ccd_info" };
                tracing::error!(error = ?error);
                Err(error)
            }
        }
        #[cfg(feature = "simulation")]
        {
            let state = self.state.read();
            if !state.answers() {
                return Err(QHYError::CameraNotOpen);
            }
            Ok(state.config.chip_info)
        }
    }

    /// Get the overscan area of the chip
    /// # Errors
    /// Returns [`QHYError::CameraNotOpen`] if the camera is not open, or
    /// [`QHYError::Sdk`] if the SDK call fails.
    /// # Example
    /// ```no_run
    /// use qhyccd_rs::{Sdk,Camera};
    /// let sdk = Sdk::new().expect("SDK::new failed");
    /// let camera = sdk.cameras().last().expect("no camera found");
    /// camera.open().expect("open failed");
    /// let overscan_area = camera.get_overscan_area().expect("get_overscan_area failed");
    /// println!("Overscan area: {:?}", overscan_area);
    /// ```
    pub fn get_overscan_area(&self) -> Result<CCDChipArea> {
        #[cfg(not(feature = "simulation"))]
        {
            let mut start_x: u32 = 0;
            let mut start_y: u32 = 0;
            let mut width: u32 = 0;
            let mut height: u32 = 0;
            let status = self.handle.with_handle(|handle| unsafe {
                GetQHYCCDOverScanArea(
                    handle,
                    &raw mut start_x,
                    &raw mut start_y,
                    &raw mut width,
                    &raw mut height,
                )
            })?;
            if status == QHYCCD_SUCCESS {
                Ok(CCDChipArea {
                    start_x,
                    start_y,
                    width,
                    height,
                })
            } else {
                let error = QHYError::Sdk {
                    op: "get_overscan_area",
                };
                tracing::error!(error = ?error);
                Err(error)
            }
        }
        #[cfg(feature = "simulation")]
        {
            let state = self.state.read();
            if !state.answers() {
                return Err(QHYError::CameraNotOpen);
            }
            Ok(state.config.overscan_area)
        }
    }

    /// Get the effective imaging chip area
    /// # Errors
    /// Returns [`QHYError::CameraNotOpen`] if the camera is not open, or
    /// [`QHYError::Sdk`] if the SDK call fails.
    /// # Example
    /// ```no_run
    /// use qhyccd_rs::{Sdk,Camera};
    /// let sdk = Sdk::new().expect("SDK::new failed");
    /// let camera = sdk.cameras().last().expect("no camera found");
    /// camera.open().expect("open failed");
    /// let effective_area = camera.get_effective_area().expect("get_effective_area failed");
    /// println!("Effective area: {:?}", effective_area);
    /// ```
    pub fn get_effective_area(&self) -> Result<CCDChipArea> {
        #[cfg(not(feature = "simulation"))]
        {
            let mut start_x: u32 = 0;
            let mut start_y: u32 = 0;
            let mut width: u32 = 0;
            let mut height: u32 = 0;
            let status = self.handle.with_handle(|handle| unsafe {
                GetQHYCCDEffectiveArea(
                    handle,
                    &raw mut start_x,
                    &raw mut start_y,
                    &raw mut width,
                    &raw mut height,
                )
            })?;
            if status == QHYCCD_SUCCESS {
                Ok(CCDChipArea {
                    start_x,
                    start_y,
                    width,
                    height,
                })
            } else {
                let error = QHYError::Sdk {
                    op: "get_effective_area",
                };
                tracing::error!(error = ?error);
                Err(error)
            }
        }
        #[cfg(feature = "simulation")]
        {
            let state = self.state.read();
            if !state.answers() {
                return Err(QHYError::CameraNotOpen);
            }
            Ok(state.config.effective_area)
        }
    }
}

// --- imaging: live + single-frame capture and exposure control -------------
impl Camera {
    /// Starts Live Video Mode on the camera
    /// # Errors
    /// Returns [`QHYError::CameraNotOpen`] if the camera is not open, or
    /// [`QHYError::Sdk`] if live mode cannot be started.
    /// # Example
    /// ```no_run
    /// use qhyccd_rs::{Sdk,Camera,StreamMode};
    /// let sdk = Sdk::new().expect("SDK::new failed");
    /// let camera = sdk.cameras().last().expect("no camera found");
    /// camera.open().expect("open failed");
    /// camera.set_stream_mode(StreamMode::LiveMode).expect("set_stream_mode failed");
    /// camera.init().expect("init failed");
    /// camera.begin_live().expect("begin_live failed");
    /// ```
    pub fn begin_live(&self) -> Result<()> {
        #[cfg(not(feature = "simulation"))]
        {
            check(
                self.handle
                    .with_handle(|handle| unsafe { BeginQHYCCDLive(handle) })?,
                "begin_live",
            )
        }
        #[cfg(feature = "simulation")]
        {
            let mut state = self.state.write();
            if !state.answers() {
                return Err(QHYError::CameraNotOpen);
            }
            state.live_mode_active = true;
            drop(state);
            Ok(())
        }
    }

    /// Stops Live Video Mode on the camera
    /// # Errors
    /// Returns [`QHYError::CameraNotOpen`] if the camera is not open, or
    /// [`QHYError::Sdk`] if live mode cannot be stopped.
    /// # Example
    /// ```no_run
    /// use qhyccd_rs::{Sdk,Camera,StreamMode};
    /// let sdk = Sdk::new().expect("SDK::new failed");
    /// let camera = sdk.cameras().last().expect("no camera found");
    /// camera.open().expect("open failed");
    /// camera.set_stream_mode(StreamMode::LiveMode).expect("set_stream_mode failed");
    /// camera.init().expect("init failed");
    /// camera.begin_live().expect("begin_live failed");
    /// camera.end_live().expect("end_live failed");
    /// ```
    pub fn end_live(&self) -> Result<()> {
        #[cfg(not(feature = "simulation"))]
        {
            check(
                self.handle
                    .with_handle(|handle| unsafe { StopQHYCCDLive(handle) })?,
                "end_live",
            )
        }
        #[cfg(feature = "simulation")]
        {
            let mut state = self.state.write();
            if !state.answers() {
                return Err(QHYError::CameraNotOpen);
            }
            state.live_mode_active = false;
            drop(state);
            Ok(())
        }
    }

    /// Returns the number of bytes needed to retrieve the image stored in the camera
    /// # Errors
    /// Returns [`QHYError::CameraNotOpen`] if the camera is not open, or
    /// [`QHYError::Sdk`] if the SDK reports an error or a length this target
    /// cannot address.
    /// # Example
    /// ```no_run
    /// use qhyccd_rs::{Sdk,Camera};
    /// let sdk = Sdk::new().expect("SDK::new failed");
    /// let camera = sdk.cameras().last().expect("no camera found");
    /// camera.open().expect("open failed");
    /// let image_size = camera.get_image_size().expect("get_image_size failed");
    /// println!("Image size: {}", image_size);
    /// ```
    pub fn get_image_size(&self) -> Result<usize> {
        #[cfg(not(feature = "simulation"))]
        {
            let status = self
                .handle
                .with_handle(|handle| unsafe { GetQHYCCDMemLength(handle) })?;
            match status {
                QHYCCD_ERROR => {
                    let error = QHYError::Sdk {
                        op: "get_image_size",
                    };
                    tracing::error!(error = ?error);
                    Err(error)
                }
                // Callers allocate this many bytes, so a length this target
                // cannot address is an SDK error rather than a saturated
                // allocation.
                size => usize::try_from(size).map_err(|_| QHYError::Sdk {
                    op: "get_image_size",
                }),
            }
        }
        #[cfg(feature = "simulation")]
        {
            let state = self.state.read();
            if !state.answers() {
                return Err(QHYError::CameraNotOpen);
            }
            Ok(state.calculate_buffer_size())
        }
    }

    /// Downloads the current Live Video Mode frame into the caller-owned `buf`,
    /// returning its [`FrameInfo`] dimensions.
    ///
    /// `buf` must be at least [`get_image_size`](Camera::get_image_size) bytes
    /// for the current frame; a short buffer is rejected with
    /// [`QHYError::BufferTooSmall`] **before** the SDK is called (the FFI would
    /// otherwise write out of bounds). This is the caller-owned-buffer convention
    /// of `zwo-rs` / `svbony-rs`.
    ///
    /// # Live-mode polling
    ///
    /// In live mode a frame arrives asynchronously at the sensor frame rate.
    /// `GetQHYCCDLiveFrame` returns `QHYCCD_ERROR` — mapped here to
    /// `Err(QHYError::Sdk)` — both when **no frame is ready yet** and on a hard
    /// failure; the SDK does not distinguish the two. Callers must therefore
    /// **poll**: treat `Err` as "retry" for a bounded number of attempts (INDI's
    /// indi-qhy retries ~10× at 1 ms) before giving up. The simulation models this
    /// via `SimulatedCameraConfig::with_live_not_ready_probability`.
    /// # Errors
    /// Returns [`QHYError::CameraNotOpen`] if the camera is not open,
    /// [`QHYError::BufferTooSmall`] if `buf` is shorter than the frame, or
    /// [`QHYError::Sdk`] both when no frame is ready yet and on a hard failure
    /// (see the polling note above).
    /// # Example
    /// ```no_run
    /// use std::{thread, time::Duration};
    /// use qhyccd_rs::{Sdk,Camera,StreamMode};
    /// let sdk = Sdk::new().expect("SDK::new failed");
    /// let camera = sdk.cameras().last().expect("no camera found");
    /// camera.open().expect("open failed");
    /// camera.set_stream_mode(StreamMode::LiveMode).expect("set_stream_mode failed");
    /// camera.init().expect("init failed");
    /// camera.begin_live().expect("begin_live failed");
    /// thread::sleep(Duration::from_millis(100));
    /// let buffer_size = camera.get_image_size().expect("get_image_size failed");
    /// let mut buf = vec![0u8; buffer_size];
    /// let info = camera.get_live_frame(&mut buf).expect("get_live_frame failed");
    /// println!("frame: {:?}", info);
    /// ```
    pub fn get_live_frame(&self, buf: &mut [u8]) -> Result<FrameInfo> {
        #[cfg(not(feature = "simulation"))]
        {
            let need = self.get_image_size()?;
            if buf.len() < need {
                let error = QHYError::BufferTooSmall {
                    needed: need,
                    got: buf.len(),
                };
                tracing::error!(error = ?error);
                return Err(error);
            }
            let mut width: u32 = 0;
            let mut height: u32 = 0;
            let mut bpp: u32 = 0;
            let mut channels: u32 = 0;
            let status = self.handle.with_handle(|handle| unsafe {
                GetQHYCCDLiveFrame(
                    handle,
                    &raw mut width,
                    &raw mut height,
                    &raw mut bpp,
                    &raw mut channels,
                    buf.as_mut_ptr(),
                )
            })?;
            if status == QHYCCD_SUCCESS {
                Ok(FrameInfo {
                    width,
                    height,
                    bits_per_pixel: bpp,
                    channels,
                })
            } else {
                let error = QHYError::Sdk {
                    op: "get_live_frame",
                };
                tracing::error!(error = ?error);
                Err(error)
            }
        }
        #[cfg(feature = "simulation")]
        {
            let state = self.state.read();
            if !state.answers() {
                return Err(QHYError::CameraNotOpen);
            }
            if !state.live_mode_active {
                return Err(QHYError::Sdk {
                    op: "get_live_frame",
                });
            }
            // Real GetQHYCCDLiveFrame returns the retryable QHYCCD_ERROR between
            // frames; model that with the configured probability (default 0.0 =
            // always ready) so a consumer's poll/retry loop is exercised.
            if state.roll_live_not_ready() {
                return Err(QHYError::Sdk {
                    op: "get_live_frame",
                });
            }

            let (width, height) = state.get_current_image_dimensions();
            let bpp = state.bit_depth;
            let channels = state.get_channels();
            let even_extent_readout = state.config.even_extent_readout;
            drop(state);

            let generator = simulation::ImageGenerator::default();
            let mut data = if bpp <= 8 {
                generator.generate_8bit(width, height, channels)
            } else {
                generator.generate_16bit(width, height, channels)
            };
            // Live frames come off the same readout as single ones, so they
            // lose the same edge on a camera configured with one.
            if even_extent_readout {
                simulation::blank_odd_edges(
                    &mut data,
                    width,
                    height,
                    channels,
                    if bpp <= 8 { 1 } else { 2 },
                );
            }

            // The bound check and the slice are the same statement, so they
            // cannot drift apart.
            let Some(destination) = buf.get_mut(..data.len()) else {
                let error = QHYError::BufferTooSmall {
                    needed: data.len(),
                    got: buf.len(),
                };
                tracing::error!(error = ?error);
                return Err(error);
            };
            destination.copy_from_slice(&data);

            Ok(FrameInfo {
                width,
                height,
                bits_per_pixel: bpp,
                channels,
            })
        }
    }

    /// Downloads the captured Single Frame Mode image into the caller-owned
    /// `buf`, returning its [`FrameInfo`] dimensions (blocking until the exposure
    /// completes).
    ///
    /// `buf` must be at least [`get_image_size`](Camera::get_image_size) bytes; a
    /// short buffer is rejected with [`QHYError::BufferTooSmall`] without
    /// consuming the captured image. See [`get_live_frame`](Camera::get_live_frame)
    /// for the caller-owned-buffer rationale.
    /// # Errors
    /// Returns [`QHYError::CameraNotOpen`] if the camera is not open,
    /// [`QHYError::BufferTooSmall`] if `buf` is shorter than the image (which
    /// stays held for a retry), or [`QHYError::Sdk`] if the download fails or
    /// no image is available.
    /// # Example
    ///
    /// ```no_run
    /// use qhyccd_rs::{Sdk,Camera,StreamMode,ControlType};
    ///
    /// let sdk = Sdk::new().expect("SDK::new failed");
    /// let camera = sdk.cameras().last().expect("no camera found");
    /// camera.open().expect("open failed");
    /// camera.set_stream_mode(StreamMode::SingleFrameMode).expect("set_stream_mode failed");
    /// camera.init().expect("init failed");
    /// camera.set_parameter(ControlType::Exposure, 10000.0).expect("set_param failed"); // this is in micro seconds
    /// camera.start_single_frame_exposure().expect("start_camera_single_frame_exposure failed");
    /// let buffer_size = camera.get_image_size().expect("get_camera_image_size failed");
    /// let mut buf = vec![0u8; buffer_size];
    /// let info = camera.get_single_frame(&mut buf).expect("get_camera_single_frame failed");
    /// ```
    pub fn get_single_frame(&self, buf: &mut [u8]) -> Result<FrameInfo> {
        #[cfg(not(feature = "simulation"))]
        {
            let need = self.get_image_size()?;
            if buf.len() < need {
                let error = QHYError::BufferTooSmall {
                    needed: need,
                    got: buf.len(),
                };
                tracing::error!(error = ?error);
                return Err(error);
            }
            let mut width: u32 = 0;
            let mut height: u32 = 0;
            let mut bpp: u32 = 0;
            let mut channels: u32 = 0;
            let status = self.handle.with_handle(|handle| unsafe {
                GetQHYCCDSingleFrame(
                    handle,
                    &raw mut width,
                    &raw mut height,
                    &raw mut bpp,
                    &raw mut channels,
                    buf.as_mut_ptr(),
                )
            })?;
            if status == QHYCCD_SUCCESS {
                Ok(FrameInfo {
                    width,
                    height,
                    bits_per_pixel: bpp,
                    channels,
                })
            } else {
                let error = QHYError::Sdk {
                    op: "get_single_frame",
                };
                tracing::error!(error = ?error);
                Err(error)
            }
        }
        #[cfg(feature = "simulation")]
        {
            let mut state = self.state.write();
            if !state.answers() {
                return Err(QHYError::CameraNotOpen);
            }

            // Wait for exposure to complete if one is in progress (like real hardware)
            // But instead of spin-waiting, sleep for the exact remaining time
            while !state.is_exposure_complete() {
                let remaining_us = state.get_remaining_exposure_us();
                if remaining_us > 0 {
                    drop(state); // Release lock while sleeping
                    std::thread::sleep(std::time::Duration::from_micros(u64::from(remaining_us)));
                    // Reacquire lock
                    state = self.state.write();
                } else {
                    break;
                }
            }

            // Copy through the borrow rather than out of a `take`, so a short
            // buffer errors with the image still held rather than losing it.
            {
                let captured_image = state.captured_image.as_ref().ok_or(QHYError::Sdk {
                    op: "get_single_frame: no image available",
                })?;
                let Some(destination) = buf.get_mut(..captured_image.len()) else {
                    let error = QHYError::BufferTooSmall {
                        needed: captured_image.len(),
                        got: buf.len(),
                    };
                    tracing::error!(error = ?error);
                    return Err(error);
                };
                destination.copy_from_slice(captured_image);
            }

            // Delivered: drop the image and its metadata, and clear the exposure.
            state.captured_image = None;
            let metadata = state.captured_image_metadata.take().ok_or(QHYError::Sdk {
                op: "get_single_frame: no image metadata available",
            })?;
            state.exposure_start = None;
            drop(state);

            Ok(FrameInfo {
                width: metadata.width,
                height: metadata.height,
                bits_per_pixel: metadata.bits_per_pixel,
                channels: metadata.channels,
            })
        }
    }

    /// Start a long exposure
    /// Make sure to set the exposure time before calling this function
    /// # Errors
    /// Returns [`QHYError::CameraNotOpen`] if the camera is not open, or
    /// [`QHYError::Sdk`] if the exposure cannot be started.
    /// # Example
    /// ```no_run
    /// use qhyccd_rs::{Sdk,Camera,StreamMode,ControlType};
    /// let sdk = Sdk::new().expect("SDK::new failed");
    /// let camera = sdk.cameras().last().expect("no camera found");
    /// camera.open().expect("open failed");
    /// camera.set_stream_mode(StreamMode::SingleFrameMode).expect("set_stream_mode failed");
    /// camera.init().expect("init failed");
    /// camera.set_parameter(ControlType::Exposure, 10000.0).expect("set_param failed"); // this is in micro seconds
    /// camera.start_single_frame_exposure().expect("start_single_frame_exposure failed");
    /// ```
    pub fn start_single_frame_exposure(&self) -> Result<()> {
        #[cfg(not(feature = "simulation"))]
        {
            // `ExpQHYCCDSingleFrame` has THREE documented returns, not two:
            // `QHYCCD_SUCCESS` (exposure started — wait for it) and
            // `QHYCCD_READ_DIRECTLY` (0x2001 — the frame is already captured and
            // can be read immediately) are BOTH success; only `QHYCCD_ERROR`
            // (0xFFFFFFFF) is a failure. Plain `check()` (== 0 only) would wrongly
            // reject `READ_DIRECTLY`, breaking single-frame capture on the cameras
            // / modes that take that path — INDI's indi-qhy accepts it for the same
            // reason. Reachable only against real hardware: the `simulation` arm
            // always succeeds, so no test in this crate exercises this branch.
            let status = self
                .handle
                .with_handle(|handle| unsafe { ExpQHYCCDSingleFrame(handle) })?;
            match status {
                QHYCCD_SUCCESS | QHYCCD_READ_DIRECTLY => Ok(()),
                _ => {
                    let error = QHYError::Sdk {
                        op: "start_single_frame_exposure",
                    };
                    tracing::error!(error = ?error);
                    Err(error)
                }
            }
        }
        #[cfg(feature = "simulation")]
        {
            let mut state = self.state.write();
            if !state.answers() {
                return Err(QHYError::CameraNotOpen);
            }
            state.start_exposure();
            drop(state);
            Ok(())
        }
    }

    /// Gets the remaining exposure time
    /// it needs to be called from a different thread than the one that called `start_single_frame_exposure`
    /// # Errors
    /// Returns [`QHYError::CameraNotOpen`] if the camera is not open, or
    /// [`QHYError::Sdk`] if the SDK call fails.
    /// # Example
    /// ```no_run
    /// use qhyccd_rs::{Sdk,Camera,StreamMode,ControlType};
    /// let sdk = Sdk::new().expect("SDK::new failed");
    /// let camera = sdk.cameras().last().expect("no camera found");
    /// camera.open().expect("open failed");
    /// camera.set_stream_mode(StreamMode::SingleFrameMode).expect("set_stream_mode failed");
    /// camera.init().expect("init failed");
    /// camera.set_parameter(ControlType::Exposure, 10000.0).expect("set_param failed"); // this is in micro seconds
    /// camera.start_single_frame_exposure().expect("start_single_frame_exposure failed");
    /// let remaining = camera.get_remaining_exposure_us().expect("get_remaining_exposure_us failed");
    /// println!("Remaining exposure time: {}", remaining);
    /// ```
    pub fn get_remaining_exposure_us(&self) -> Result<u32> {
        #[cfg(not(feature = "simulation"))]
        {
            let status = self
                .handle
                .with_handle(|handle| unsafe { GetQHYCCDExposureRemaining(handle) })?;
            match status {
                QHYCCD_ERROR => {
                    let error = QHYError::Sdk {
                        op: "get_remaining_exposure_us",
                    };
                    tracing::error!(error = ?error);
                    Err(error)
                }
                remaining if { remaining <= 100 } => Ok(0),
                remaining => Ok(remaining),
            }
        }
        #[cfg(feature = "simulation")]
        {
            let state = self.state.read();
            if !state.answers() {
                return Err(QHYError::CameraNotOpen);
            }
            Ok(state.get_remaining_exposure_us())
        }
    }

    /// Stops the current exposure
    /// the image data stays in the camera and must be retrieved with `get_single_frame`
    /// # Errors
    /// Returns [`QHYError::CameraNotOpen`] if the camera is not open, or
    /// [`QHYError::Sdk`] if the SDK call fails.
    /// # Example
    /// ```no_run
    /// use qhyccd_rs::{Sdk,Camera,StreamMode,ControlType};
    /// let sdk = Sdk::new().expect("SDK::new failed");
    /// let camera = sdk.cameras().last().expect("no camera found");
    /// camera.open().expect("open failed");
    /// camera.set_stream_mode(StreamMode::SingleFrameMode).expect("set_stream_mode failed");
    /// camera.init().expect("init failed");
    /// camera.set_parameter(ControlType::Exposure, 10000.0).expect("set_param failed"); // this is in micro seconds
    /// camera.start_single_frame_exposure().expect("start_single_frame_exposure failed");
    /// camera.stop_exposure().expect("stop_exposure failed");
    /// ```
    pub fn stop_exposure(&self) -> Result<()> {
        #[cfg(not(feature = "simulation"))]
        {
            check(
                self.handle
                    .with_handle(|handle| unsafe { CancelQHYCCDExposing(handle) })?,
                "stop_exposure",
            )
        }
        #[cfg(feature = "simulation")]
        {
            let mut state = self.state.write();
            if !state.answers() {
                return Err(QHYError::CameraNotOpen);
            }
            state.stop_exposure();
            drop(state);
            Ok(())
        }
    }

    /// Stops the current exposure and discards the image data in the camera
    /// # Errors
    /// Returns [`QHYError::CameraNotOpen`] if the camera is not open, or
    /// [`QHYError::Sdk`] if the SDK call fails.
    /// # Example
    /// ```no_run
    /// use qhyccd_rs::{Sdk,Camera,StreamMode,ControlType};
    /// let sdk = Sdk::new().expect("SDK::new failed");
    /// let camera = sdk.cameras().last().expect("no camera found");
    /// camera.open().expect("open failed");
    /// camera.set_stream_mode(StreamMode::SingleFrameMode).expect("set_stream_mode failed");
    /// camera.init().expect("init failed");
    /// camera.set_parameter(ControlType::Exposure, 10000.0).expect("set_param failed"); // this is in micro seconds
    /// camera.start_single_frame_exposure().expect("start_single_frame_exposure failed");
    /// camera.abort_exposure_and_readout().expect("abort_exposure_and_readout failed");
    /// ```
    pub fn abort_exposure_and_readout(&self) -> Result<()> {
        #[cfg(not(feature = "simulation"))]
        {
            check(
                self.handle
                    .with_handle(|handle| unsafe { CancelQHYCCDExposingAndReadout(handle) })?,
                "abort_exposure_and_readout",
            )
        }
        #[cfg(feature = "simulation")]
        {
            let mut state = self.state.write();
            if !state.answers() {
                return Err(QHYError::CameraNotOpen);
            }
            state.abort_exposure();
            drop(state);
            Ok(())
        }
    }
}

// --- parameters: generic control get/set/availability + typed accessors ----
impl Camera {
    /// Returns information about the control given to the function
    /// # Returns
    /// `None` if the control is not available or the camera is not open;
    /// otherwise the SDK's answer — the Bayer pattern code for
    /// [`ControlType::CamColor`], `QHYCCD_SUCCESS` (0) for any other control
    /// # Example
    /// ```no_run
    /// use qhyccd_rs::{Sdk,Camera,ControlType};
    /// let sdk = Sdk::new().expect("SDK::new failed");
    /// let camera = sdk.cameras().last().expect("no camera found");
    /// camera.open().expect("open failed");
    /// let control = camera.is_control_available(ControlType::Exposure).expect("is_control_available failed");
    /// println!("ControlType: {:?}", control);
    /// ```
    pub fn is_control_available(&self, control: ControlType) -> Option<u32> {
        #[cfg(not(feature = "simulation"))]
        {
            let status = self
                .handle
                .with_handle(|handle| unsafe { IsQHYCCDControlAvailable(handle, control.to_raw()) })
                .ok()?;
            match status {
                QHYCCD_ERROR => {
                    let error = QHYError::IsControlAvailable { control };
                    tracing::debug!(control = ?error);
                    None
                }
                is_supported => Some(is_supported),
            }
        }
        #[cfg(feature = "simulation")]
        {
            let state = self.state.read();
            if !state.answers() {
                return None;
            }
            // For CamColor the payload is the Bayer pattern value; for any other
            // control in supported_controls the real arm passes the raw
            // `IsQHYCCDControlAvailable` status through as the `Some` payload,
            // and that is `QHYCCD_SUCCESS` (0) — so match it.
            let availability = if !state.config.supported_controls.contains_key(&control) {
                None
            } else if control == ControlType::CamColor {
                state.config.bayer_pattern.map(u32::from)
            } else {
                Some(0)
            };
            drop(state);
            availability
        }
    }

    /// Returns the value for a given control
    /// # Errors
    /// Returns [`QHYError::CameraNotOpen`] if the camera is not open,
    /// [`QHYError::GetParameter`] if the control cannot be read, or
    /// [`QHYError::InvalidFilterSlot`] if a filter-wheel read reports a
    /// position outside the sixteen the encoding can name.
    /// # Example
    /// ```no_run
    /// use qhyccd_rs::{Sdk,Camera,ControlType};
    /// let sdk = Sdk::new().expect("SDK::new failed");
    /// let camera = sdk.cameras().last().expect("no camera found");
    /// camera.open().expect("open failed");
    /// let exposure = camera.get_parameter(ControlType::Exposure).expect("get_parameter failed");
    /// println!("Exposure: {}", exposure);
    /// ```
    pub fn get_parameter(&self, control: ControlType) -> Result<f64> {
        #[cfg(not(feature = "simulation"))]
        {
            let res = self
                .handle
                .with_handle(|handle| unsafe { GetQHYCCDParam(handle, control.to_raw()) })?;
            if (res - QHYCCD_ERROR_F64).abs() < f64::EPSILON {
                let error = QHYError::GetParameter { control };
                tracing::error!(error = ?error);
                Err(error)
            } else {
                Ok(res)
            }
        }
        #[cfg(feature = "simulation")]
        {
            // Write lock: reading `CONTROL_CURTEMP` advances the poll-based cooling
            // ramp (`SimulatedCameraState::update_temperature`).
            let mut state = self.state.write();
            if !state.answers() {
                return Err(QHYError::CameraNotOpen);
            }
            // Handle special controls
            match control {
                ControlType::CfwPort => {
                    // Position carried as its hex-ASCII code (see `cfw_slot_to_ascii`),
                    // or the CFW's moving code while the wheel travels; reading
                    // advances the simulated move one poll toward the target.
                    // A wheel with no power reads as one in transit, as the
                    // Windows SDK reports a homing CFW.
                    if !state.cfw_powered() {
                        return Ok(f64::from(CFW_MOVING_CODE));
                    }
                    let slot = match state.poll_filter_wheel() {
                        CfwStatus::Moving => return Ok(f64::from(CFW_MOVING_CODE)),
                        CfwStatus::Slot(slot) => slot,
                    };
                    let Some(ascii) = cfw_slot_to_ascii(slot) else {
                        let error = QHYError::InvalidFilterSlot { slot };
                        tracing::error!(error = ?error);
                        return Err(error);
                    };
                    Ok(f64::from(ascii))
                }
                ControlType::CfwSlotsNum => {
                    if !state.cfw_powered() {
                        return Err(QHYError::GetParameter { control });
                    }
                    Ok(f64::from(state.config.filter_wheel_slots))
                }
                ControlType::CurTemp => {
                    if let Some(reading) = state.scripted_temperature() {
                        return reading;
                    }
                    // Real GetQHYCCDParam(CURTEMP) tracks the CONTROL_COOLER setpoint;
                    // advance one poll-step toward it and report the new value.
                    state.update_temperature();
                    Ok(state.current_temperature)
                }
                ControlType::CurPWM => Ok(state.cooler_pwm),
                ControlType::Cooler => {
                    if state
                        .config
                        .supported_controls
                        .contains_key(&ControlType::Cooler)
                    {
                        Ok(state.target_temperature)
                    } else {
                        let error = QHYError::GetParameter { control };
                        tracing::error!(error = ?error);
                        Err(error)
                    }
                }
                ControlType::OutputDataActualBits => Ok(f64::from(state.bit_depth)),
                _ => state.parameters.get(&control).copied().ok_or_else(|| {
                    let error = QHYError::GetParameter { control };
                    tracing::error!(error = ?error);
                    error
                }),
            }
        }
    }

    /// Returns the min, max and step value for a given control
    /// # Errors
    /// Returns [`QHYError::CameraNotOpen`] if the camera is not open, or
    /// [`QHYError::GetMinMaxStep`] if the range cannot be read.
    /// # Example
    /// ```no_run
    /// use qhyccd_rs::{Sdk,Camera,ControlType};
    /// let sdk = Sdk::new().expect("SDK::new failed");
    /// let camera = sdk.cameras().last().expect("no camera found");
    /// camera.open().expect("open failed");
    /// let (min_exposure, max_exposure, exposure_resolution) = camera.get_parameter_min_max_step(ControlType::Exposure).expect("getting min,max,step failed");
    /// ```
    pub fn get_parameter_min_max_step(&self, control: ControlType) -> Result<(f64, f64, f64)> {
        #[cfg(not(feature = "simulation"))]
        {
            let mut min: f64 = 0.0;
            let mut max: f64 = 0.0;
            let mut step: f64 = 0.0;
            let status = self.handle.with_handle(|handle| unsafe {
                GetQHYCCDParamMinMaxStep(
                    handle,
                    control.to_raw(),
                    &raw mut min,
                    &raw mut max,
                    &raw mut step,
                )
            })?;
            if status == QHYCCD_SUCCESS {
                Ok((min, max, step))
            } else {
                let error = QHYError::GetMinMaxStep { control };
                tracing::error!(error = ?error);
                Err(error)
            }
        }
        #[cfg(feature = "simulation")]
        {
            let state = self.state.read();
            if !state.answers() {
                return Err(QHYError::CameraNotOpen);
            }
            state
                .config
                .supported_controls
                .get(&control)
                .copied()
                .ok_or_else(|| {
                    let error = QHYError::GetMinMaxStep { control };
                    tracing::error!(error = ?error);
                    error
                })
        }
    }

    /// Sets the value for a given control
    /// # Errors
    /// Returns [`QHYError::CameraNotOpen`] if the camera is not open,
    /// [`QHYError::Sdk`] if the SDK rejects the value, or
    /// [`QHYError::InvalidFilterSlot`] for a filter-wheel command naming a
    /// slot outside the encoding.
    /// # Example
    /// ```no_run
    /// use qhyccd_rs::{Sdk,Camera,ControlType};
    /// let sdk = Sdk::new().expect("SDK::new failed");
    /// let camera = sdk.cameras().last().expect("no camera found");
    /// camera.open().expect("open failed");
    /// camera.set_parameter(ControlType::Exposure, 2000000.0).expect("set_parameter failed");
    /// ```
    pub fn set_parameter(&self, control: ControlType, value: f64) -> Result<()> {
        #[cfg(not(feature = "simulation"))]
        {
            check(
                self.handle.with_handle(|handle| unsafe {
                    SetQHYCCDParam(handle, control.to_raw(), value)
                })?,
                "set_parameter",
            )
        }
        #[cfg(feature = "simulation")]
        {
            let mut state = self.state.write();
            if !state.answers() {
                return Err(QHYError::CameraNotOpen);
            }
            // Handle special controls
            match control {
                ControlType::CfwPort => {
                    // Value is the hex-ASCII position code (see `cfw_ascii_to_slot`).
                    // Command a move; the wheel reaches the slot after a few polls
                    // (see `poll_filter_wheel`), not instantly. The decode carries a
                    // legacy fallback with no upper bound, so the command is the
                    // place that rejects a slot the wheel could not report back.
                    state.command_filter_wheel(cfw_ascii_to_slot(quantize::to_u32(value)))?;
                }
                ControlType::Cooler => {
                    state.target_temperature = value;
                }
                ControlType::ManualPWM => {
                    state.cooler_pwm = value;
                }
                ControlType::Exposure => {
                    state.exposure_duration_us = quantize::to_u64(value);
                    state.parameters.insert(control, value);
                }
                _ => {
                    state.parameters.insert(control, value);
                }
            }
            drop(state);
            Ok(())
        }
    }

    /// Convenience function that sets the value for a given control if it is available
    /// # Errors
    /// Returns [`QHYError::IsControlAvailable`] if the control is not
    /// available, or any error [`Camera::set_parameter`] returns.
    /// # Example
    /// ```no_run
    /// use qhyccd_rs::{Sdk,Camera,ControlType};
    ///
    /// let sdk = Sdk::new().expect("SDK::new failed");
    /// let camera = sdk.cameras().last().expect("no camera found");
    /// camera.open().expect("open failed");
    /// camera.set_if_available(ControlType::TransferBit, 16.0).expect("failed to set usb transfer mode");
    /// ```
    pub fn set_if_available(&self, control: ControlType, value: f64) -> Result<()> {
        match self.is_control_available(control) {
            Some(_) => self.set_parameter(control, value),
            None => Err(QHYError::IsControlAvailable { control }),
        }
    }

    /// Returns `true` if a filter wheel is plugged into the given camera
    /// # Errors
    /// Returns [`QHYError::CameraNotOpen`] if the camera is not open, or
    /// [`QHYError::Sdk`] if the SDK reports an unexpected status.
    /// # Example
    /// ```no_run
    /// use qhyccd_rs::{Sdk,Camera,ControlType};
    ///
    /// let sdk = Sdk::new().expect("SDK::new failed");
    /// let camera = sdk.cameras().last().expect("no camera found");
    /// camera.open().expect("open failed");
    /// let is_cfw_plugged_in = camera.is_cfw_plugged_in().expect("is_cfw_plugged_in failed");
    /// println!("Is filter wheel plugged in: {}", is_cfw_plugged_in);
    /// ```
    pub fn is_cfw_plugged_in(&self) -> Result<bool> {
        #[cfg(not(feature = "simulation"))]
        {
            let status = self
                .handle
                .with_handle(|handle| unsafe { IsQHYCCDCFWPlugged(handle) })?;
            match status {
                QHYCCD_SUCCESS => Ok(true),
                QHYCCD_ERROR => Ok(false),
                _ => {
                    let error = QHYError::Sdk {
                        op: "is_cfw_plugged_in",
                    };
                    tracing::error!(error = ?error);
                    Err(error)
                }
            }
        }
        #[cfg(feature = "simulation")]
        {
            let mut state = self.state.write();
            if !state.answers() {
                return Err(QHYError::CameraNotOpen);
            }
            state.cfw_plug_asks = state.cfw_plug_asks.saturating_add(1);
            Ok(state.config.filter_wheel_slots > 0
                && state.cfw_plug_asks > state.config.cfw_plug_misses
                && state.cfw_powered())
        }
    }

    // --- typed accessors ------------------------------------------------------
    //
    // Thin, unit-labelled wrappers over the generic `get_parameter` /
    // `set_parameter` / `get_parameter_min_max_step` surface, mirroring
    // `svbony camera.rs`'s `gain()` / `exposure_us()` / … accessors. They are
    // the routine way to read/write the well-known controls; the generic
    // `*_parameter(ControlType, )` methods serve `Other` and any control
    // without a dedicated accessor. QHY temperatures are already whole °C, so —
    // unlike svbony's 0.1 °C `SVB_*_TEMPERATURE` — no decode is applied.
    // Backend-agnostic: each delegates to a forked method above.

    /// Current sensor gain (`ControlType::Gain`).
    /// # Errors
    /// Returns [`QHYError::GetParameter`] if the control cannot be read, or
    /// [`QHYError::CameraNotOpen`] if the camera is not open.
    pub fn gain(&self) -> Result<f64> {
        self.get_parameter(ControlType::Gain)
    }

    /// Set the sensor gain (`ControlType::Gain`).
    /// # Errors
    /// Returns [`QHYError::Sdk`] if the value is rejected, or
    /// [`QHYError::CameraNotOpen`] if the camera is not open.
    pub fn set_gain(&self, gain: f64) -> Result<()> {
        self.set_parameter(ControlType::Gain, gain)
    }

    /// `(min, max, step)` for gain (`ControlType::Gain`).
    /// # Errors
    /// Returns [`QHYError::GetMinMaxStep`] if the range cannot be read, or
    /// [`QHYError::CameraNotOpen`] if the camera is not open.
    pub fn gain_range(&self) -> Result<(f64, f64, f64)> {
        self.get_parameter_min_max_step(ControlType::Gain)
    }

    /// Current sensor offset / black level (`ControlType::Offset`).
    /// # Errors
    /// Returns [`QHYError::GetParameter`] if the control cannot be read, or
    /// [`QHYError::CameraNotOpen`] if the camera is not open.
    pub fn offset(&self) -> Result<f64> {
        self.get_parameter(ControlType::Offset)
    }

    /// Set the sensor offset / black level (`ControlType::Offset`).
    /// # Errors
    /// Returns [`QHYError::Sdk`] if the value is rejected, or
    /// [`QHYError::CameraNotOpen`] if the camera is not open.
    pub fn set_offset(&self, offset: f64) -> Result<()> {
        self.set_parameter(ControlType::Offset, offset)
    }

    /// `(min, max, step)` for offset (`ControlType::Offset`).
    /// # Errors
    /// Returns [`QHYError::GetMinMaxStep`] if the range cannot be read, or
    /// [`QHYError::CameraNotOpen`] if the camera is not open.
    pub fn offset_range(&self) -> Result<(f64, f64, f64)> {
        self.get_parameter_min_max_step(ControlType::Offset)
    }

    /// Current exposure time in microseconds (`ControlType::Exposure`).
    /// # Errors
    /// Returns [`QHYError::GetParameter`] if the control cannot be read, or
    /// [`QHYError::CameraNotOpen`] if the camera is not open.
    pub fn exposure_us(&self) -> Result<f64> {
        self.get_parameter(ControlType::Exposure)
    }

    /// Set the exposure time in microseconds (`ControlType::Exposure`).
    /// # Errors
    /// Returns [`QHYError::Sdk`] if the value is rejected, or
    /// [`QHYError::CameraNotOpen`] if the camera is not open.
    pub fn set_exposure_us(&self, exposure_us: f64) -> Result<()> {
        self.set_parameter(ControlType::Exposure, exposure_us)
    }

    /// `(min, max, step)` for exposure in microseconds (`ControlType::Exposure`).
    /// # Errors
    /// Returns [`QHYError::GetMinMaxStep`] if the range cannot be read, or
    /// [`QHYError::CameraNotOpen`] if the camera is not open.
    pub fn exposure_range_us(&self) -> Result<(f64, f64, f64)> {
        self.get_parameter_min_max_step(ControlType::Exposure)
    }

    /// Current sensor temperature in °C (`ControlType::CurTemp`). Reported
    /// independently of whether cooling is on.
    /// # Errors
    /// Returns [`QHYError::GetParameter`] if the control cannot be read, or
    /// [`QHYError::CameraNotOpen`] if the camera is not open.
    pub fn current_temperature_celsius(&self) -> Result<f64> {
        self.get_parameter(ControlType::CurTemp)
    }

    /// Engage the cooler's auto-regulation to `celsius` (`ControlType::Cooler`).
    ///
    /// Actuates hardware — callers must respect the workspace's *no actuation on
    /// connect* tenet (never call from a connect/reconnect path; see
    /// [Project Tenets](https://github.com/rusty-photon/rusty-photon/blob/main/docs/workspace.md#project-tenets)).
    /// # Errors
    /// Returns [`QHYError::Sdk`] if the value is rejected, or
    /// [`QHYError::CameraNotOpen`] if the camera is not open.
    pub fn set_target_temperature_celsius(&self, celsius: f64) -> Result<()> {
        self.set_parameter(ControlType::Cooler, celsius)
    }

    /// Set a fixed manual cooler duty cycle, 0–255 (`ControlType::ManualPWM`);
    /// writing `0.0` stops the cooler.
    ///
    /// Actuates hardware — see [`Camera::set_target_temperature_celsius`]'s
    /// tenet note.
    /// # Errors
    /// Returns [`QHYError::Sdk`] if the value is rejected, or
    /// [`QHYError::CameraNotOpen`] if the camera is not open.
    pub fn set_manual_cooler_pwm(&self, pwm: f64) -> Result<()> {
        self.set_parameter(ControlType::ManualPWM, pwm)
    }

    /// Current cooler power as the raw SDK PWM, 0–255 (`ControlType::CurPWM`).
    /// # Errors
    /// Returns [`QHYError::GetParameter`] if the control cannot be read, or
    /// [`QHYError::CameraNotOpen`] if the camera is not open.
    pub fn cooler_power_raw(&self) -> Result<f64> {
        self.get_parameter(ControlType::CurPWM)
    }

    /// Number of filter-wheel slots (`ControlType::CfwSlotsNum`).
    /// # Errors
    /// Returns [`QHYError::GetParameter`] if the slot count cannot be read,
    /// or [`QHYError::CameraNotOpen`] if the camera is not open.
    pub fn cfw_slot_count(&self) -> Result<u32> {
        Ok(quantize::to_u32(
            self.get_parameter(ControlType::CfwSlotsNum)?,
        ))
    }

    /// What the filter wheel's status reports, decoding the SDK's hex-ASCII
    /// `ControlType::CfwPort` value: a 0-indexed slot (`'0'` == slot 0 .. `'F'`
    /// == slot 15), or the wheel moving (`'N'`). See [`CfwStatus`] for what the
    /// Linux SDK reports instead while the wheel moves.
    /// # Errors
    /// Returns [`QHYError::CameraNotOpen`] if the camera is not open,
    /// [`QHYError::GetParameter`] if the position cannot be read, or
    /// [`QHYError::InvalidFilterSlot`] if the reported code names no slot.
    pub fn cfw_position(&self) -> Result<CfwStatus> {
        Ok(cfw_ascii_to_status(quantize::to_u32(
            self.get_parameter(ControlType::CfwPort)?,
        )))
    }

    /// Command the filter wheel to a 0-indexed slot, encoding it as the SDK's
    /// hex-ASCII `ControlType::CfwPort` code (`'0'` == slot 0 .. `'F'` == slot 15).
    /// A slot past the sixteenth has no such code, and is rejected with
    /// [`QHYError::InvalidFilterSlot`] rather than commanded as some other slot.
    ///
    /// Actuates hardware — see [`Camera::set_target_temperature_celsius`]'s
    /// tenet note.
    /// # Errors
    /// Returns [`QHYError::InvalidFilterSlot`] for a slot past the sixteenth
    /// (see above), [`QHYError::Sdk`] if the SDK rejects the move, or
    /// [`QHYError::CameraNotOpen`] if the camera is not open.
    pub fn set_cfw_position(&self, position: u32) -> Result<()> {
        let Some(ascii) = cfw_slot_to_ascii(position) else {
            let error = QHYError::InvalidFilterSlot { slot: position };
            tracing::error!(error = ?error);
            return Err(error);
        };
        self.set_parameter(ControlType::CfwPort, f64::from(ascii))
    }
}

// --- mechanical shutter: command / status ----------------------------------
impl Camera {
    /// Commands the camera's mechanical shutter (`ControlQHYCCDShutter`): close
    /// it for a dark or a bias frame, leave it to the camera for a light
    /// frame. A camera has a shutter when
    /// [`is_control_available`](Self::is_control_available) answers `Some` for
    /// [`ControlType::CamMechanicalShutter`]; the SDK hands the command to the
    /// camera model's own code, so on one without a shutter expect a refusal.
    ///
    /// Actuates hardware — see [`Camera::set_target_temperature_celsius`]'s
    /// tenet note.
    /// # Errors
    /// Returns [`QHYError::CameraNotOpen`] if the camera is not open, or
    /// [`QHYError::Sdk`] if the SDK refuses the command.
    /// # Example
    /// ```no_run
    /// use qhyccd_rs::{Sdk,Camera,ControlType,MechanicalShutter};
    /// let sdk = Sdk::new().expect("SDK::new failed");
    /// let camera = sdk.cameras().last().expect("no camera found");
    /// camera.open().expect("open failed");
    /// if camera.is_control_available(ControlType::CamMechanicalShutter).is_some() {
    ///     camera.set_shutter(MechanicalShutter::Close).expect("set_shutter failed");
    /// }
    /// ```
    pub fn set_shutter(&self, shutter: MechanicalShutter) -> Result<()> {
        #[cfg(not(feature = "simulation"))]
        {
            let status = u8::from(shutter);
            check(
                self.handle
                    .with_handle(|handle| unsafe { ControlQHYCCDShutter(handle, status) })?,
                "set_shutter",
            )
        }
        #[cfg(feature = "simulation")]
        {
            let mut state = self.state.write();
            if !state.answers() {
                return Err(QHYError::CameraNotOpen);
            }
            if !state.has_mechanical_shutter() {
                let error = QHYError::Sdk { op: "set_shutter" };
                tracing::error!(error = ?error);
                return Err(error);
            }
            state.shutter = shutter;
            drop(state);
            Ok(())
        }
    }

    /// The status `GetQHYCCDShutterStatus` reports for the camera's mechanical
    /// shutter, raw. `qhyccd.h` documents it as shutter positions (0x00
    /// "shutter turn to right" … 0x03 "turn to left", 0xff idle) while
    /// `qhyccdstruct.h` names the command byte it answers to as
    /// [`MechanicalShutter`]'s values, so the number is passed through for the
    /// caller to read rather than decoded.
    /// # Errors
    /// Returns [`QHYError::CameraNotOpen`] if the camera is not open, or
    /// [`QHYError::Sdk`] if the SDK answers `QHYCCD_ERROR`.
    /// # Example
    /// ```no_run
    /// use qhyccd_rs::{Sdk,Camera};
    /// let sdk = Sdk::new().expect("SDK::new failed");
    /// let camera = sdk.cameras().last().expect("no camera found");
    /// camera.open().expect("open failed");
    /// let status = camera.get_shutter_status().expect("get_shutter_status failed");
    /// println!("Shutter status: {status:#04x}");
    /// ```
    pub fn get_shutter_status(&self) -> Result<u32> {
        #[cfg(not(feature = "simulation"))]
        {
            let status = self
                .handle
                .with_handle(|handle| unsafe { GetQHYCCDShutterStatus(handle) })?;
            if status == QHYCCD_ERROR {
                let error = QHYError::Sdk {
                    op: "get_shutter_status",
                };
                tracing::error!(error = ?error);
                Err(error)
            } else {
                Ok(status)
            }
        }
        #[cfg(feature = "simulation")]
        {
            let state = self.state.read();
            if !state.answers() {
                return Err(QHYError::CameraNotOpen);
            }
            if !state.has_mechanical_shutter() {
                let error = QHYError::Sdk {
                    op: "get_shutter_status",
                };
                tracing::error!(error = ?error);
                return Err(error);
            }
            Ok(u32::from(u8::from(state.shutter)))
        }
    }
}

// --- readout modes: count / name / resolution / current --------------------
impl Camera {
    /// Returns the number of readout modes of the camera
    /// # Errors
    /// Returns [`QHYError::CameraNotOpen`] if the camera is not open, or
    /// [`QHYError::Sdk`] if the count cannot be read.
    /// # Example
    /// ```no_run
    /// use qhyccd_rs::{Sdk,Camera};
    /// let sdk = Sdk::new().expect("SDK::new failed");
    /// let camera = sdk.cameras().last().expect("no camera found");
    /// camera.open().expect("open failed");
    /// let number_of_readout_modes = camera.get_number_of_readout_modes().expect("get_number_of_readout_modes failed");
    /// println!("Number of readout modes: {}", number_of_readout_modes);
    /// ```
    pub fn get_number_of_readout_modes(&self) -> Result<u32> {
        #[cfg(not(feature = "simulation"))]
        {
            let mut num: u32 = 0;
            let status = self.handle.with_handle(|handle| unsafe {
                GetQHYCCDNumberOfReadModes(handle, &raw mut num)
            })?;
            // Compare on success, not on the `QHYCCD_ERROR` sentinel, so any
            // non-success return is rejected instead of yielding the
            // zero-initialised `num` as a valid "0 readout modes" (aligns with
            // the sibling readout getters + INDI).
            if status == QHYCCD_SUCCESS {
                Ok(num)
            } else {
                let error = QHYError::Sdk {
                    op: "get_number_of_readout_modes",
                };
                tracing::error!(error = ?error);
                Err(error)
            }
        }
        #[cfg(feature = "simulation")]
        {
            let state = self.state.read();
            if !state.answers() {
                return Err(QHYError::CameraNotOpen);
            }
            // The real path reports the count in a `u32` out-parameter, so a
            // configured list too long to fit one is a config the SDK could not
            // have described — the error arm the signature already carries.
            u32::try_from(state.config.readout_modes.len()).map_err(|_| QHYError::Sdk {
                op: "get_number_of_readout_modes",
            })
        }
    }

    /// Returns the readout mode name with the given index. Make sure to check the number of readout modes.
    /// # Errors
    /// Returns [`QHYError::CameraNotOpen`] if the camera is not open,
    /// [`QHYError::Sdk`] if the SDK call fails, the index names no mode, or
    /// the returned string is unterminated, or [`QHYError::InvalidUtf8`] if
    /// it is not UTF-8.
    /// # Example
    /// ```no_run
    /// use qhyccd_rs::{Sdk,Camera};
    /// let sdk = Sdk::new().expect("SDK::new failed");
    /// let camera = sdk.cameras().last().expect("no camera found");
    /// camera.open().expect("open failed");
    /// let readout_mode_name = camera.get_readout_mode_name(0).expect("get_readout_mode_name failed");
    /// println!("Readout mode name: {}", readout_mode_name);
    /// ```
    pub fn get_readout_mode_name(&self, index: u32) -> Result<String> {
        #[cfg(not(feature = "simulation"))]
        {
            let mut name: [c_char; 128] = [0; 128];
            let status = self.handle.with_handle(|handle| unsafe {
                GetQHYCCDReadModeName(handle, index, name.as_mut_ptr())
            })?;
            // Compare on success, not on the `QHYCCD_ERROR` sentinel: reject any
            // non-success return rather than pass a possibly-untouched buffer
            // through (aligns with the sibling readout getters + INDI).
            if status == QHYCCD_SUCCESS {
                // Bounded decode (see `get_model`): scan for the NUL within the
                // fixed 128-byte buffer rather than an unbounded `CStr::from_ptr`.
                let bytes =
                    unsafe { std::slice::from_raw_parts(name.as_ptr().cast::<u8>(), name.len()) };
                let name = CStr::from_bytes_until_nul(bytes)
                    .map_err(|_| QHYError::Sdk {
                        op: "get_readout_mode_name",
                    })?
                    .to_str()
                    .inspect_err(|error| tracing::error!(error = ?error))?;
                Ok(name.to_string())
            } else {
                let error = QHYError::Sdk {
                    op: "get_readout_mode_name",
                };
                tracing::error!(error = ?error);
                Err(error)
            }
        }
        #[cfg(feature = "simulation")]
        {
            let state = self.state.read();
            if !state.answers() {
                return Err(QHYError::CameraNotOpen);
            }
            let name = usize::try_from(index)
                .ok()
                .and_then(|i| state.config.readout_modes.get(i))
                .map(|(name, _)| name.clone());
            drop(state);
            name.ok_or(QHYError::Sdk {
                op: "get_readout_mode_name",
            })
        }
    }

    /// Returns the readout mode resolution with the given index. Make sure to check the number of readout modes.
    /// # Errors
    /// Returns [`QHYError::CameraNotOpen`] if the camera is not open, or
    /// [`QHYError::Sdk`] if the SDK call fails or the index names no mode.
    /// # Example
    /// ```no_run
    /// use qhyccd_rs::{Sdk,Camera};
    /// let sdk = Sdk::new().expect("SDK::new failed");
    /// let camera = sdk.cameras().last().expect("no camera found");
    /// camera.open().expect("open failed");
    /// let (width, height) = camera.get_readout_mode_resolution(0).expect("get_readout_mode_resolution failed");
    /// println!("Readout mode resolution: {}x{}", width, height);
    /// ```
    pub fn get_readout_mode_resolution(&self, index: u32) -> Result<(u32, u32)> {
        #[cfg(not(feature = "simulation"))]
        {
            let mut width: u32 = 0;
            let mut height: u32 = 0;
            let status = self.handle.with_handle(|handle| unsafe {
                GetQHYCCDReadModeResolution(handle, index, &raw mut width, &raw mut height)
            })?;
            if status == QHYCCD_SUCCESS {
                Ok((width, height))
            } else {
                let error = QHYError::Sdk {
                    op: "get_readout_mode_resolution",
                };
                tracing::error!(error = ?error);
                Err(error)
            }
        }
        #[cfg(feature = "simulation")]
        {
            let state = self.state.read();
            if !state.answers() {
                return Err(QHYError::CameraNotOpen);
            }
            let resolution = usize::try_from(index)
                .ok()
                .and_then(|i| state.config.readout_modes.get(i))
                .map(|(_, res)| *res);
            drop(state);
            resolution.ok_or(QHYError::Sdk {
                op: "get_readout_mode_resolution",
            })
        }
    }

    /// Returns the current readout mode
    /// # Errors
    /// Returns [`QHYError::CameraNotOpen`] if the camera is not open, or
    /// [`QHYError::Sdk`] if the SDK call fails.
    /// # Example
    /// ```no_run
    /// use qhyccd_rs::{Sdk,Camera};
    /// let sdk = Sdk::new().expect("SDK::new failed");
    /// let camera = sdk.cameras().last().expect("no camera found");
    /// camera.open().expect("open failed");
    /// let readout_mode = camera.get_readout_mode().expect("get_readout_mode failed");
    /// println!("Readout mode: {}", readout_mode);
    /// ```
    pub fn get_readout_mode(&self) -> Result<u32> {
        #[cfg(not(feature = "simulation"))]
        {
            let mut mode: u32 = 0;
            let status = self
                .handle
                .with_handle(|handle| unsafe { GetQHYCCDReadMode(handle, &raw mut mode) })?;
            if status == QHYCCD_SUCCESS {
                Ok(mode)
            } else {
                let error = QHYError::Sdk {
                    op: "get_readout_mode",
                };
                tracing::error!(error = ?error);
                Err(error)
            }
        }
        #[cfg(feature = "simulation")]
        {
            let state = self.state.read();
            if !state.answers() {
                return Err(QHYError::CameraNotOpen);
            }
            Ok(state.readout_mode)
        }
    }
}

/// The ownership rule the real arm rests on: an SDK call and the `CloseQHYCCD`
/// that would free the handle under it cannot overlap, while two SDK calls can.
///
/// These are the only tests in the crate that reach the real backend's types.
/// They build because [`HandleCell`] is gated `any(not(simulation), test)`
/// rather than on the feature alone, and they need no SDK: nothing here
/// dereferences the handle, and the FFI `Drop` is compiled out in the
/// simulated configuration these tests are built in.
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod handle_cell_tests {
    use super::HandleCell;
    use crate::QHYError;
    use std::sync::mpsc;
    use std::sync::Arc;
    use std::thread;
    use std::time::Duration;

    /// How long a test waits on another thread before calling it wedged. Long
    /// enough that a loaded runner cannot fail it, short enough to report
    /// rather than hang out a test timeout.
    const RENDEZVOUS: Duration = Duration::from_secs(30);

    /// A cell holding a handle no SDK call will ever see: the pointer is null,
    /// `with_handle` only hands it to the closure, and the FFI `Drop` that
    /// would pass it to `CloseQHYCCD` is compiled out here.
    fn open_cell() -> HandleCell {
        let cell = HandleCell::new();
        cell.open_with(|| Ok(std::ptr::null())).unwrap();
        cell
    }

    #[test]
    fn a_call_holds_the_cell_a_close_needs() {
        let cell = open_cell();
        cell.with_handle(|_| {
            assert!(
                !cell.close_could_run(),
                "a close could take the cell while a call was inside the SDK: \
                 `CloseQHYCCD` would free the handle that call is using"
            );
        })
        .unwrap();
        assert!(
            cell.close_could_run(),
            "the cell stayed locked after the call returned, so a close could never run"
        );
    }

    #[test]
    fn calls_do_not_wait_for_each_other() {
        let cell = Arc::new(open_cell());
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();

        let held = Arc::clone(&cell);
        let call = thread::spawn(move || {
            held.with_handle(|_| {
                entered_tx.send(()).unwrap();
                release_rx.recv_timeout(RENDEZVOUS).unwrap();
            })
            .unwrap();
        });

        entered_rx.recv_timeout(RENDEZVOUS).unwrap();
        // Non-blocking on purpose: an exclusive lock would make this test hang
        // out its timeout rather than say what went wrong.
        assert!(
            cell.call_could_start(),
            "a second SDK call was excluded while the first was in flight — a \
             temperature poll would block behind a readout"
        );

        release_tx.send(()).unwrap();
        call.join().unwrap();
    }

    #[test]
    fn an_unopened_cell_refuses_the_call() {
        let cell = HandleCell::new();
        let mut ran = false;
        let err = cell
            .with_handle(|_| {
                ran = true;
            })
            .unwrap_err();
        assert_eq!(err, QHYError::CameraNotOpen);
        assert!(!ran, "the closure reached the SDK with no open handle");
    }

    #[test]
    fn a_close_holds_the_cell_a_call_needs() {
        let cell = open_cell();
        cell.close_with(|_| {
            assert!(
                !cell.call_could_start(),
                "an SDK call could start while `CloseQHYCCD` was running: it \
                 would reach the SDK with a handle being freed"
            );
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn a_closed_cell_refuses_the_next_call() {
        let cell = open_cell();
        cell.close_with(|_| Ok(())).unwrap();
        assert!(!cell.is_open(), "the cell kept the handle a close released");
        assert_eq!(
            cell.with_handle(|_| ()).unwrap_err(),
            QHYError::CameraNotOpen
        );
    }

    #[test]
    fn a_failed_close_keeps_the_handle() {
        let cell = open_cell();
        let err = cell
            .close_with(|_| Err(QHYError::Sdk { op: "close_camera" }))
            .unwrap_err();
        assert_eq!(err, QHYError::Sdk { op: "close_camera" });
        assert!(
            cell.is_open(),
            "a failed close emptied the cell, so the handle the SDK still owns \
             is one nothing will ever free"
        );
    }

    #[test]
    fn closing_nothing_does_not_reach_the_sdk() {
        let cell = HandleCell::new();
        let mut ran = false;
        cell.close_with(|_| {
            ran = true;
            Ok(())
        })
        .unwrap();
        assert!(!ran, "`CloseQHYCCD` ran on a cell that held no handle");
    }

    #[test]
    fn an_unopened_cell_is_not_open() {
        assert!(!HandleCell::new().is_open());
        assert!(open_cell().is_open());
    }

    #[test]
    fn a_second_open_does_not_strand_the_first_handle() {
        // The caller's "is it already open?" check cannot be inside this lock,
        // so an open that wins the race must not be overwritten by one that
        // followed it: the overwritten handle is one the SDK still owns and
        // nothing would ever close.
        let cell = open_cell();
        let mut ran = false;
        cell.open_with(|| {
            ran = true;
            Ok(std::ptr::null())
        })
        .unwrap();
        assert!(
            !ran,
            "a second open reached the SDK on a cell that already held a handle"
        );
    }
}
