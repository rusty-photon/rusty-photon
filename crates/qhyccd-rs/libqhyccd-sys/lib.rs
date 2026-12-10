use std::ffi::c_char;

pub const QHYCCD_PCIE: u32 = 9;
pub const QHYCCD_WINPCAP: u32 = 8;
pub const QHYCCD_QGIGAE: u32 = 7;
pub const QHYCCD_USBSYNC: u32 = 6;
pub const QHYCCD_USBASYNC: u32 = 5;
pub const QHYCCD_COLOR: u32 = 4;
pub const QHYCCD_MONO: u32 = 3;
pub const QHYCCD_COOL: u32 = 2;
pub const QHYCCD_NOTCOO: u32 = 1;
pub const QHYCCD_SUCCESS: u32 = 0;
pub const QHYCCD_ERROR: u32 = u32::MAX;
/// Non-error return of `ExpQHYCCDSingleFrame` (SDK `qhyccderr.h`): the single
/// frame is already captured and may be read immediately without waiting.
///
/// Callers MUST treat it as success, not failure — it is distinct from both
/// `QHYCCD_SUCCESS` (0) and `QHYCCD_ERROR` (0xFFFFFFFF).
pub const QHYCCD_READ_DIRECTLY: u32 = 0x2001;
/// `QHYCCD_ERROR` as the SDK hands it back through `f64` channels
/// (`GetQHYCCDParam`'s error value).
///
/// Written as a literal: `f64::from` is not const, and a `u32::MAX as f64`
/// cast — while const-evaluable — is what this crate family's
/// `as_conversions` policy bans, so the value is spelled out.
/// `4_294_967_295` IS `u32::MAX`, exactly representable in `f64`.
pub const QHYCCD_ERROR_F64: f64 = 4_294_967_295.0;

/// `ControlQHYCCDShutter` status byte `MACHANICALSHUTTER_OPEN`.
///
/// The three `MACHANICALSHUTTER_*` values are `qhyccdstruct.h`'s, in the
/// SDK's own spelling. `qhyccd.h` documents the same byte as shutter
/// positions instead — 0x00 "shutter turn to right", 0x01 "from right turn
/// to middle", 0x02 "from left turn to middle", 0x03 "turn to left", 0xff
/// idle — so which reading a camera follows is the camera's to settle.
pub const MACHANICALSHUTTER_OPEN: u8 = 0;
/// See [`MACHANICALSHUTTER_OPEN`].
pub const MACHANICALSHUTTER_CLOSE: u8 = 1;
/// See [`MACHANICALSHUTTER_OPEN`].
pub const MACHANICALSHUTTER_FREE: u8 = 2;

pub type QhyccdHandle = *const core::ffi::c_void;

// `qhyccd_skip_link` is set by build.rs when QHYCCD_SKIP_NATIVE_LINK is in the
// environment (simulation-only builds). The `#[link]` attribute forces the static
// link at compile time, independently of the build script's directives, so it must
// be gated off too — otherwise an SDK-less simulation build fails with "could not
// find native static library `qhyccd`".
#[cfg_attr(not(qhyccd_skip_link), link(name = "qhyccd", kind = "static"))]
extern "C" {

    pub fn InitQHYCCDResource() -> u32;
    pub fn ScanQHYCCD() -> u32;
    pub fn GetQHYCCDSDKVersion(
        year: *mut u32,
        month: *mut u32,
        day: *mut u32,
        subday: *mut u32,
    ) -> u32;
    pub fn GetQHYCCDId(index: u32, id: *mut c_char) -> u32;
    pub fn OpenQHYCCD(id: *const c_char) -> QhyccdHandle;
    pub fn GetQHYCCDFWVersion(h: QhyccdHandle, buf: *mut u8) -> u32;
    pub fn IsQHYCCDControlAvailable(h: QhyccdHandle, controlId: u32) -> u32;
    pub fn SetQHYCCDReadMode(h: QhyccdHandle, mode: u32) -> u32;
    pub fn SetQHYCCDStreamMode(h: QhyccdHandle, mode: u8) -> u32;
    pub fn InitQHYCCD(h: QhyccdHandle) -> u32;
    pub fn GetQHYCCDChipInfo(
        handle: QhyccdHandle,
        chipw: *mut f64,
        chiph: *mut f64,
        imagew: *mut u32,
        imageh: *mut u32,
        pixelw: *mut f64,
        pixelh: *mut f64,
        bpp: *mut u32,
    ) -> u32;
    pub fn SetQHYCCDBitsMode(handle: QhyccdHandle, bits: u32) -> u32;
    pub fn SetQHYCCDDebayerOnOff(handle: QhyccdHandle, onoff: bool) -> u32;
    pub fn SetQHYCCDBinMode(handle: QhyccdHandle, wbin: u32, hbin: u32) -> u32;
    pub fn SetQHYCCDResolution(handle: QhyccdHandle, x: u32, y: u32, xsize: u32, ysize: u32)
        -> u32;
    pub fn GetQHYCCDParam(handle: QhyccdHandle, controlId: u32) -> f64;
    pub fn SetQHYCCDParam(handle: QhyccdHandle, controlId: u32, value: f64) -> u32;
    pub fn BeginQHYCCDLive(handle: QhyccdHandle) -> u32;
    pub fn GetQHYCCDMemLength(handle: QhyccdHandle) -> u32;
    pub fn GetQHYCCDLiveFrame(
        handle: QhyccdHandle,
        w: *mut u32,
        h: *mut u32,
        bpp: *mut u32,
        channels: *mut u32,
        imgdata: *mut u8,
    ) -> u32;
    pub fn StopQHYCCDLive(handle: QhyccdHandle) -> u32;
    pub fn CloseQHYCCD(handle: QhyccdHandle) -> u32;
    pub fn ReleaseQHYCCDResource() -> u32;
    pub fn GetQHYCCDOverScanArea(
        handle: QhyccdHandle,
        startx: *mut u32,
        starty: *mut u32,
        sizex: *mut u32,
        sizey: *mut u32,
    ) -> u32;
    pub fn GetQHYCCDEffectiveArea(
        handle: QhyccdHandle,
        startx: *mut u32,
        starty: *mut u32,
        sizex: *mut u32,
        sizey: *mut u32,
    ) -> u32;
    pub fn GetQHYCCDCurrentROI(
        handle: QhyccdHandle,
        startx: *mut u32,
        starty: *mut u32,
        sizex: *mut u32,
        sizey: *mut u32,
    ) -> u32;
    pub fn ExpQHYCCDSingleFrame(handle: QhyccdHandle) -> u32;
    pub fn GetQHYCCDSingleFrame(
        handle: QhyccdHandle,
        w: *mut u32,
        h: *mut u32,
        bpp: *mut u32,
        channels: *mut u32,
        imgdata: *mut u8,
    ) -> u32;
    pub fn GetQHYCCDNumberOfReadModes(handle: QhyccdHandle, num_modes: *mut u32) -> u32;
    pub fn GetQHYCCDReadModeResolution(
        handle: QhyccdHandle,
        mode: u32,
        width: *mut u32,
        height: *mut u32,
    ) -> u32;
    pub fn GetQHYCCDReadModeName(handle: QhyccdHandle, mode: u32, name: *mut c_char) -> u32;
    pub fn GetQHYCCDReadMode(handle: QhyccdHandle, mode: *mut u32) -> u32;
    pub fn GetQHYCCDModel(id: *const c_char, model: *mut c_char) -> u32;
    pub fn GetQHYCCDType(handle: QhyccdHandle) -> u32;
    pub fn GetQHYCCDExposureRemaining(handle: QhyccdHandle) -> u32;
    pub fn CancelQHYCCDExposing(handle: QhyccdHandle) -> u32;
    pub fn CancelQHYCCDExposingAndReadout(handle: QhyccdHandle) -> u32;
    pub fn IsQHYCCDCFWPlugged(handle: QhyccdHandle) -> u32;
    pub fn GetQHYCCDParamMinMaxStep(
        handle: QhyccdHandle,
        controlId: u32,
        min: *mut f64,
        max: *mut f64,
        step: *mut f64,
    ) -> u32;
    pub fn GetQHYCCDCFWStatus(handle: QhyccdHandle, status: *mut c_char) -> u32;
    pub fn SendOrder2QHYCCDCFW(handle: QhyccdHandle, order: *const c_char, length: u32) -> u32;
    pub fn ControlQHYCCDShutter(handle: QhyccdHandle, status: u8) -> u32;
    pub fn GetQHYCCDShutterStatus(handle: QhyccdHandle) -> u32;
}
