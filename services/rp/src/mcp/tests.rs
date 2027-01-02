//! Unit tests of the MCP handler's built-in tools and the blocking
//! helpers in `internals`, against the mock devices and registry
//! builders defined at the top of this file.

use super::built_in::camera::*;
use super::built_in::center_on_target::*;
use super::built_in::cover_calibrator::*;
use super::built_in::filter_wheel::*;
use super::built_in::focuser::*;
use super::built_in::imaging::*;
use super::built_in::mosaics::SlugMove;
use super::built_in::mount::*;
use super::built_in::planner::*;
use super::built_in::plate_solve::*;
use super::built_in::targets::*;
use super::frame_writes::{AnswerAt, WrittenFrame};
use super::handler::McpHandler;
use super::handler::SessionConfig;
use super::inflight::Cancel;
use super::internals::CaptureRequest;
use crate::persistence::writing::tests::taken;
use crate::persistence::{self, CachedPixels, ExposureDocument, ImageCache};
use ascom_alpaca::api::cover_calibrator::{CalibratorStatus, CoverStatus};
use ascom_alpaca::ASCOMError;
use jiff::SignedDuration;
use jiff::Timestamp;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use std::sync::Arc;
use std::time::Duration;

// -----------------------------------------------------------------------
// Mock Device macro
// -----------------------------------------------------------------------

/// Generates Debug + Device impl with stubs for all required methods.
macro_rules! impl_mock_device {
    ($name:ident) => {
        impl std::fmt::Debug for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, stringify!($name))
            }
        }

        #[async_trait::async_trait]
        impl ascom_alpaca::api::Device for $name {
            fn static_name(&self) -> &str {
                "mock"
            }
            fn unique_id(&self) -> &str {
                "mock-id"
            }
            async fn connected(&self) -> ascom_alpaca::ASCOMResult<bool> {
                Ok(true)
            }
            async fn set_connected(&self, _: bool) -> ascom_alpaca::ASCOMResult<()> {
                Ok(())
            }
            async fn description(&self) -> ascom_alpaca::ASCOMResult<String> {
                Ok("mock".into())
            }
            async fn driver_info(&self) -> ascom_alpaca::ASCOMResult<String> {
                Ok("mock".into())
            }
            async fn driver_version(&self) -> ascom_alpaca::ASCOMResult<String> {
                Ok("0.0".into())
            }
        }
    };
}

// -----------------------------------------------------------------------
// MockCamera — single configurable mock for all Camera error-injection
// -----------------------------------------------------------------------

#[derive(Default)]
struct MockCamera {
    fail_start_exposure: bool,
    fail_image_ready: bool,
    fail_image_array: bool,
    fail_max_adu: bool,
    fail_camera_size: bool,
    fail_pixel_size: bool,
    fail_exposure_range: bool,
    /// `0` ⇒ default 65535. Any other value is returned verbatim — set
    /// to `> u16::MAX` to exercise the I32 cache-insert path. Atomic so
    /// a test can switch it mid-session, as a readout-mode change does.
    max_adu_value: std::sync::atomic::AtomicU32,
    /// When set, `max_adu` answers 0, which `max_adu_value` cannot
    /// spell.
    report_zero_max_adu: bool,
    /// When set, `image_ready` reports `false` forever — simulating a
    /// camera that never completes (a failed or wedged exposure).
    never_ready: bool,
    /// When non-zero, `image_ready` reports `false` for the first N
    /// calls and `true` thereafter — models a bounded readout for
    /// progress-notification tests. `0` (default) ⇒ `image_ready`
    /// returns true immediately.
    not_ready_count: u32,
    image_ready_calls: std::sync::atomic::AtomicU32,
    /// When set, `camera_state` reports `Error` — simulating a camera
    /// that failed an exposure (e.g. sky-survey-camera's mount read
    /// timing out). Drives the `do_capture` failed-exposure path.
    report_error_state: bool,
    /// When set, `camera_state` reports `Idle` — simulating an aborted
    /// exposure (the safety enforcer's `AbortExposure` returns the
    /// camera to Idle with no image). Without either state knob the
    /// mock reports `Exposing`, a camera mid-exposure.
    report_idle_state: bool,
    /// Once set, `camera_state` reports `Idle`: a camera whose exposure
    /// ended after a test began, such as one finishing the frame its
    /// driver would not abort.
    idle_now: std::sync::atomic::AtomicBool,
    /// When set, `image_ready` reports `false` for the first N calls
    /// and errors thereafter — drives the aborted-idle re-check's
    /// read-error arm.
    fail_image_ready_after: Option<u32>,
    /// `start_exposure` calls seen — a call that ended before this
    /// never put light on the sensor.
    start_exposure_calls: std::sync::atomic::AtomicU32,
    /// `abort_exposure` calls seen — the stop-class counterpart a
    /// cancelled `do_capture` must issue.
    abort_exposure_calls: std::sync::atomic::AtomicU32,
    /// `Some` ⇒ `gain()` answers it; `None` (default) ⇒ the ASCOM
    /// `NOT_IMPLEMENTED` a driver without the property returns.
    gain: Option<i32>,
    /// Same for `offset()`.
    offset: Option<i32>,
    /// When set, `gain()` fails with a non-`NOT_IMPLEMENTED` error —
    /// a transport blip on a camera that does have the property.
    fail_gain: bool,
    /// When set, every `gain()` after the first fails as `fail_gain`
    /// does: a capture's read-back succeeds and its read once the frame
    /// is ready does not.
    fail_gain_after_first_read: bool,
    gain_reads: std::sync::atomic::AtomicU32,
    /// What `set_gain` / `set_offset` last wrote, which `gain()` /
    /// `offset()` answer from then on. A camera whose `gain` or `offset`
    /// is `None` refuses the write with `NOT_IMPLEMENTED`, as it does
    /// the read.
    written_gain: std::sync::Mutex<Option<i32>>,
    written_offset: std::sync::Mutex<Option<i32>>,
    /// When set, `gain()` keeps answering the configured `gain` after a
    /// write: a driver that clamps the value, or another client writing
    /// between rp's write and its read-back.
    gain_ignores_writes: bool,
    /// When set, `set_gain` refuses every value, as a driver refuses one
    /// outside its range.
    refuse_gain: bool,
    /// `Some` ⇒ `readout_mode()` answers it until `set_readout_mode`
    /// writes another; `None` ⇒ both answer `NOT_IMPLEMENTED`.
    readout_mode: Option<usize>,
    /// What `set_readout_mode` last wrote, which `readout_mode()` answers
    /// from then on.
    written_readout_mode: std::sync::Mutex<Option<usize>>,
    /// When set, `set_readout_mode` refuses every mode, as a driver
    /// refuses one it cannot switch into.
    refuse_readout_mode: bool,
    /// When set, `readout_mode()` keeps answering the configured mode
    /// after a write: a driver that does not take the mode.
    readout_mode_ignores_writes: bool,
    /// When set, every `readout_mode()` after the first fails: a
    /// capture's own read succeeds and its read once the frame is ready
    /// does not.
    fail_readout_mode_after_first_read: bool,
    readout_mode_reads: std::sync::atomic::AtomicU32,
    /// When set, `set_readout_mode` switches the camera and then fails,
    /// as a driver whose switch fails part-way.
    readout_mode_switch_fails_part_way: bool,
    /// When set, the sensor's size and pixel size follow the readout
    /// mode, as a camera whose mode `n` bins in hardware `n + 1` times
    /// on each axis: `CameraXSize`/`CameraYSize` are the full size
    /// divided by `n + 1`, and the pixel size multiplied by it.
    sensor_follows_readout_mode: bool,
    /// `Some` ⇒ `electrons_per_adu()` answers it; `None` ⇒
    /// `NOT_IMPLEMENTED`.
    electrons_per_adu: Option<f64>,
    /// `Some` ⇒ `cooler_power()` answers it, whatever the cached
    /// `CanGetCoolerPower` says — as `OmniSim` answers 0 with it false;
    /// `None` ⇒ `NOT_IMPLEMENTED`.
    cooler_power: Option<f64>,
    /// `Some` ⇒ `ccd_temperature()` answers it; `None` ⇒
    /// `NOT_IMPLEMENTED`, a camera with no temperature sensor.
    ccd_temperature: Option<f64>,
    /// When set, `ccd_temperature()` fails with a non-`NOT_IMPLEMENTED`
    /// error — a camera with a sensor whose read failed.
    fail_ccd_temperature: bool,
    /// How long `ccd_temperature()` takes to answer: a stalled read.
    ccd_temperature_delay: Duration,
    /// `Some` ⇒ `last_exposure_start_time()` answers it, whenever the
    /// exposure ran — a stale or skewed driver clock.
    last_exposure_start: Option<std::time::SystemTime>,
    /// `Some(d)` ⇒ `last_exposure_start_time()` answers the instant
    /// `start_exposure` was called, less `d` — a driver whose clock or
    /// whole-second resolution puts its start a little before rp's.
    /// Takes precedence over `last_exposure_start`; neither set ⇒
    /// `NOT_IMPLEMENTED`.
    exposure_start_lead: Option<Duration>,
    /// The start `exposure_start_lead` stamped, as reported.
    stamped_exposure_start: std::sync::Mutex<Option<std::time::SystemTime>>,
    /// `Some` ⇒ `image_array()` returns this frame (Alpaca's
    /// `(width, height, planes)` shape) instead of the 2 × 2 zeros —
    /// drives the pixel-order and colour-plane capture tests.
    frame: Option<ndarray::Array3<i32>>,
    /// Every geometry property write in the order it arrived, as
    /// `"BinX=2"` / `"StartX=0"` / `"NumX=512"` — one chronological log
    /// rather than per-property finals, so a test can pin the *order*
    /// `apply_frame_geometry` promises and not just the end state.
    geometry_writes: std::sync::Mutex<Vec<String>>,
    /// What `bin_x`/`bin_y` report. `None` (the default) answers
    /// whatever `set_bin_*` last wrote, i.e. an obedient camera; `Some`
    /// answers that pair regardless, modelling a driver that clamps or
    /// another client re-binning between the write and the read-back.
    reports_bin: Option<[u8; 2]>,
    /// When set, `set_bin_x` fails — a camera that rejects the write.
    fail_set_bin: bool,
    /// When set, the first geometry write cancels this handle and then
    /// yields — a cancellation arriving *between* the phase's device
    /// round-trips rather than before any of them. The yield matters:
    /// the mock's writes are otherwise instantly ready, so the whole
    /// phase would complete in one poll and the select would never look
    /// at its cancel branch again.
    cancel_during_geometry: std::sync::Mutex<Option<Cancel>>,
    /// Every exposure start (with the binning the camera was at when it
    /// started) and every frame download, in the order they arrived —
    /// what tells a test whether two captures' exposures overlapped.
    exposure_log: std::sync::Mutex<Vec<String>>,
}

impl MockCamera {
    fn record_geometry_write(&self, property: &str, value: u32) {
        self.geometry_writes
            .lock()
            .unwrap()
            .push(format!("{property}={value}"));
    }

    /// Every geometry write so far, in order.
    fn geometry_writes(&self) -> Vec<String> {
        self.geometry_writes.lock().unwrap().clone()
    }

    /// Every exposure start and frame download so far, in order.
    fn exposure_log(&self) -> Vec<String> {
        self.exposure_log.lock().unwrap().clone()
    }

    /// The factor the sensor's readout mode bins it by in hardware: 1,
    /// unless `sensor_follows_readout_mode` ties it to the mode.
    fn hardware_bin(&self) -> u32 {
        if !self.sensor_follows_readout_mode {
            return 1;
        }
        let mode = self
            .written_readout_mode
            .lock()
            .unwrap()
            .or(self.readout_mode)
            .unwrap_or(0);
        u32::try_from(mode).unwrap().saturating_add(1)
    }

    /// What the camera answers for its binning: the override when one
    /// is configured, else the last `set_bin_*` pair, else `1x1`.
    fn reported_bin(&self) -> [u8; 2] {
        if let Some(reported) = self.reports_bin {
            return reported;
        }
        let mut bin = [1u8, 1u8];
        for write in &*self.geometry_writes.lock().unwrap() {
            for (prefix, axis) in [("BinX=", 0usize), ("BinY=", 1usize)] {
                if let Some(value) = write.strip_prefix(prefix) {
                    bin[axis] = value.parse().expect("mock binning write");
                }
            }
        }
        bin
    }
}

impl_mock_device!(MockCamera);

#[async_trait::async_trait]
impl ascom_alpaca::api::Camera for MockCamera {
    async fn start_exposure(
        &self,
        _duration: Duration,
        _light: bool,
    ) -> ascom_alpaca::ASCOMResult<()> {
        self.start_exposure_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self.fail_start_exposure {
            return Err(ASCOMError::invalid_operation("shutter jammed"));
        }
        if let Some(lead) = self.exposure_start_lead {
            *self.stamped_exposure_start.lock().unwrap() =
                Some(std::time::SystemTime::now() - lead);
        }
        let [bin_x, bin_y] = self.reported_bin();
        self.exposure_log
            .lock()
            .unwrap()
            .push(format!("start {bin_x}x{bin_y}"));
        Ok(())
    }

    async fn abort_exposure(&self) -> ascom_alpaca::ASCOMResult<()> {
        self.abort_exposure_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }

    async fn image_ready(&self) -> ascom_alpaca::ASCOMResult<bool> {
        if self.fail_image_ready {
            return Err(ASCOMError::invalid_operation("readout failed"));
        }
        if let Some(after) = self.fail_image_ready_after {
            let n = self
                .image_ready_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if n >= after {
                return Err(ASCOMError::invalid_operation("link dropped mid-poll"));
            }
            return Ok(false);
        }
        if self.never_ready {
            return Ok(false);
        }
        if self.not_ready_count > 0 {
            let n = self
                .image_ready_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if n < self.not_ready_count {
                return Ok(false);
            }
        }
        Ok(true)
    }

    async fn camera_state(
        &self,
    ) -> ascom_alpaca::ASCOMResult<ascom_alpaca::api::camera::CameraState> {
        use ascom_alpaca::api::camera::CameraState;
        Ok(if self.report_error_state {
            CameraState::Error
        } else if self.report_idle_state || self.idle_now.load(std::sync::atomic::Ordering::SeqCst)
        {
            CameraState::Idle
        } else {
            CameraState::Exposing
        })
    }

    async fn image_array(
        &self,
    ) -> ascom_alpaca::ASCOMResult<ascom_alpaca::api::camera::ImageArray> {
        if self.fail_image_array {
            return Err(ASCOMError::invalid_operation("download timeout"));
        }
        self.exposure_log
            .lock()
            .unwrap()
            .push("download".to_string());
        if let Some(frame) = &self.frame {
            return Ok(frame.clone().into());
        }
        Ok(ndarray::Array3::<i32>::zeros((2, 2, 1)).into())
    }

    async fn max_adu(&self) -> ascom_alpaca::ASCOMResult<u32> {
        if self.fail_max_adu {
            return Err(ASCOMError::invalid_operation("not available"));
        }
        if self.report_zero_max_adu {
            return Ok(0);
        }
        Ok(
            match self.max_adu_value.load(std::sync::atomic::Ordering::SeqCst) {
                0 => 65535,
                max_adu => max_adu,
            },
        )
    }

    async fn camera_x_size(&self) -> ascom_alpaca::ASCOMResult<u32> {
        if self.fail_camera_size {
            return Err(ASCOMError::invalid_operation("sensor error"));
        }
        Ok(MOCK_CAMERA_SENSOR_PX / self.hardware_bin())
    }

    async fn camera_y_size(&self) -> ascom_alpaca::ASCOMResult<u32> {
        if self.fail_camera_size {
            return Err(ASCOMError::invalid_operation("sensor error"));
        }
        Ok(MOCK_CAMERA_SENSOR_PX / self.hardware_bin())
    }

    async fn exposure_max(&self) -> ascom_alpaca::ASCOMResult<Duration> {
        if self.fail_exposure_range {
            return Err(ASCOMError::invalid_operation("range unavailable"));
        }
        Ok(Duration::from_hours(1))
    }

    async fn exposure_min(&self) -> ascom_alpaca::ASCOMResult<Duration> {
        if self.fail_exposure_range {
            return Err(ASCOMError::invalid_operation("range unavailable"));
        }
        Ok(Duration::from_millis(1))
    }

    async fn exposure_resolution(&self) -> ascom_alpaca::ASCOMResult<Duration> {
        Ok(Duration::from_millis(1))
    }

    async fn has_shutter(&self) -> ascom_alpaca::ASCOMResult<bool> {
        Ok(true)
    }

    async fn pixel_size_x(&self) -> ascom_alpaca::ASCOMResult<f64> {
        if self.fail_pixel_size {
            return Err(ASCOMError::invalid_operation("pixel size unavailable"));
        }
        Ok(MOCK_CAMERA_PIXEL_SIZE_UM * f64::from(self.hardware_bin()))
    }

    async fn pixel_size_y(&self) -> ascom_alpaca::ASCOMResult<f64> {
        if self.fail_pixel_size {
            return Err(ASCOMError::invalid_operation("pixel size unavailable"));
        }
        Ok(MOCK_CAMERA_PIXEL_SIZE_UM * f64::from(self.hardware_bin()))
    }

    async fn start_x(&self) -> ascom_alpaca::ASCOMResult<u32> {
        Ok(0)
    }

    async fn set_start_x(&self, start_x: u32) -> ascom_alpaca::ASCOMResult<()> {
        self.record_geometry_write("StartX", start_x);
        Ok(())
    }

    async fn start_y(&self) -> ascom_alpaca::ASCOMResult<u32> {
        Ok(0)
    }

    async fn set_start_y(&self, start_y: u32) -> ascom_alpaca::ASCOMResult<()> {
        self.record_geometry_write("StartY", start_y);
        Ok(())
    }

    async fn bin_x(&self) -> ascom_alpaca::ASCOMResult<u8> {
        Ok(self.reported_bin()[0])
    }

    async fn bin_y(&self) -> ascom_alpaca::ASCOMResult<u8> {
        Ok(self.reported_bin()[1])
    }

    async fn set_bin_x(&self, bin_x: u8) -> ascom_alpaca::ASCOMResult<()> {
        if self.fail_set_bin {
            return Err(ASCOMError::invalid_operation("binning rejected"));
        }
        self.record_geometry_write("BinX", u32::from(bin_x));
        let armed = self.cancel_during_geometry.lock().unwrap().take();
        if let Some(cancel) = armed {
            cancel.cancel(super::inflight::CancelReason::ClientDisconnected);
            tokio::task::yield_now().await;
        }
        Ok(())
    }

    async fn set_bin_y(&self, bin_y: u8) -> ascom_alpaca::ASCOMResult<()> {
        if self.fail_set_bin {
            return Err(ASCOMError::invalid_operation("binning rejected"));
        }
        self.record_geometry_write("BinY", u32::from(bin_y));
        Ok(())
    }

    async fn set_num_x(&self, num_x: u32) -> ascom_alpaca::ASCOMResult<()> {
        self.record_geometry_write("NumX", num_x);
        Ok(())
    }

    async fn set_num_y(&self, num_y: u32) -> ascom_alpaca::ASCOMResult<()> {
        self.record_geometry_write("NumY", num_y);
        Ok(())
    }

    async fn gain(&self) -> ascom_alpaca::ASCOMResult<i32> {
        let earlier_reads = self
            .gain_reads
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self.fail_gain || (self.fail_gain_after_first_read && earlier_reads > 0) {
            return Err(ASCOMError::invalid_operation("device unreachable"));
        }
        let configured = self.gain.ok_or(ASCOMError::NOT_IMPLEMENTED)?;
        if self.gain_ignores_writes {
            return Ok(configured);
        }
        Ok(self.written_gain.lock().unwrap().unwrap_or(configured))
    }

    async fn set_gain(&self, gain: i32) -> ascom_alpaca::ASCOMResult<()> {
        if self.gain.is_none() {
            return Err(ASCOMError::NOT_IMPLEMENTED);
        }
        if self.refuse_gain {
            return Err(ASCOMError::invalid_value(format!(
                "Gain {gain} is outside 0 to 100"
            )));
        }
        self.geometry_writes
            .lock()
            .unwrap()
            .push(format!("Gain={gain}"));
        *self.written_gain.lock().unwrap() = Some(gain);
        Ok(())
    }

    async fn offset(&self) -> ascom_alpaca::ASCOMResult<i32> {
        let configured = self.offset.ok_or(ASCOMError::NOT_IMPLEMENTED)?;
        Ok(self.written_offset.lock().unwrap().unwrap_or(configured))
    }

    async fn set_offset(&self, offset: i32) -> ascom_alpaca::ASCOMResult<()> {
        if self.offset.is_none() {
            return Err(ASCOMError::NOT_IMPLEMENTED);
        }
        self.geometry_writes
            .lock()
            .unwrap()
            .push(format!("Offset={offset}"));
        *self.written_offset.lock().unwrap() = Some(offset);
        Ok(())
    }

    async fn readout_mode(&self) -> ascom_alpaca::ASCOMResult<usize> {
        let configured = self.readout_mode.ok_or(ASCOMError::NOT_IMPLEMENTED)?;
        let earlier_reads = self
            .readout_mode_reads
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self.fail_readout_mode_after_first_read && earlier_reads > 0 {
            return Err(ASCOMError::invalid_operation("device unreachable"));
        }
        if self.readout_mode_ignores_writes {
            return Ok(configured);
        }
        Ok(self
            .written_readout_mode
            .lock()
            .unwrap()
            .unwrap_or(configured))
    }

    async fn set_readout_mode(&self, readout_mode: usize) -> ascom_alpaca::ASCOMResult<()> {
        if self.readout_mode.is_none() {
            return Err(ASCOMError::NOT_IMPLEMENTED);
        }
        if self.refuse_readout_mode {
            return Err(ASCOMError::invalid_operation(format!(
                "cannot switch into readout mode {readout_mode}"
            )));
        }
        self.geometry_writes
            .lock()
            .unwrap()
            .push(format!("ReadoutMode={readout_mode}"));
        *self.written_readout_mode.lock().unwrap() = Some(readout_mode);
        if self.readout_mode_switch_fails_part_way {
            return Err(ASCOMError::invalid_operation(
                "the camera did not initialize in the new mode",
            ));
        }
        Ok(())
    }

    async fn electrons_per_adu(&self) -> ascom_alpaca::ASCOMResult<f64> {
        self.electrons_per_adu.ok_or(ASCOMError::NOT_IMPLEMENTED)
    }

    async fn cooler_power(&self) -> ascom_alpaca::ASCOMResult<f64> {
        self.cooler_power.ok_or(ASCOMError::NOT_IMPLEMENTED)
    }

    async fn ccd_temperature(&self) -> ascom_alpaca::ASCOMResult<f64> {
        if !self.ccd_temperature_delay.is_zero() {
            tokio::time::sleep(self.ccd_temperature_delay).await;
        }
        if self.fail_ccd_temperature {
            return Err(ASCOMError::invalid_operation("temperature unavailable"));
        }
        self.ccd_temperature.ok_or(ASCOMError::NOT_IMPLEMENTED)
    }

    async fn last_exposure_start_time(&self) -> ascom_alpaca::ASCOMResult<std::time::SystemTime> {
        if self.exposure_start_lead.is_some() {
            return self
                .stamped_exposure_start
                .lock()
                .unwrap()
                .ok_or(ASCOMError::NOT_IMPLEMENTED);
        }
        self.last_exposure_start.ok_or(ASCOMError::NOT_IMPLEMENTED)
    }
}

// -----------------------------------------------------------------------
// MockCameraNoMetadata — a camera whose invariant-sensor properties
// must not be read per capture. Implements only the exposure path; every
// invariant-sensor property method panics if called. Pins the `do_capture` ↔
// `CameraEntry`-cache contract: with the cache populated, capture must
// not touch any of them on the device. `max_adu` is not among them: a
// driver may tie it to the readout mode, so a capture reads it live.
// -----------------------------------------------------------------------

#[derive(Default)]
struct MockCameraNoMetadata;

impl_mock_device!(MockCameraNoMetadata);

#[async_trait::async_trait]
impl ascom_alpaca::api::Camera for MockCameraNoMetadata {
    async fn start_exposure(
        &self,
        _duration: Duration,
        _light: bool,
    ) -> ascom_alpaca::ASCOMResult<()> {
        Ok(())
    }

    async fn image_ready(&self) -> ascom_alpaca::ASCOMResult<bool> {
        Ok(true)
    }

    async fn image_array(
        &self,
    ) -> ascom_alpaca::ASCOMResult<ascom_alpaca::api::camera::ImageArray> {
        Ok(ndarray::Array3::<i32>::zeros((2, 2, 1)).into())
    }

    async fn max_adu(&self) -> ascom_alpaca::ASCOMResult<u32> {
        Ok(MOCK_CAMERA_MAX_ADU)
    }

    async fn pixel_size_x(&self) -> ascom_alpaca::ASCOMResult<f64> {
        panic!("do_capture must read pixel_size_x from CameraEntry cache, not the device")
    }

    async fn pixel_size_y(&self) -> ascom_alpaca::ASCOMResult<f64> {
        panic!("do_capture must read pixel_size_y from CameraEntry cache, not the device")
    }

    async fn camera_x_size(&self) -> ascom_alpaca::ASCOMResult<u32> {
        panic!("do_capture must read camera_x_size from CameraEntry cache, not the device")
    }

    async fn camera_y_size(&self) -> ascom_alpaca::ASCOMResult<u32> {
        panic!("do_capture must read camera_y_size from CameraEntry cache, not the device")
    }

    async fn sensor_type(
        &self,
    ) -> ascom_alpaca::ASCOMResult<ascom_alpaca::api::camera::SensorType> {
        panic!("do_capture must read sensor_type from CameraEntry cache, not the device")
    }

    async fn bayer_offset_x(&self) -> ascom_alpaca::ASCOMResult<u8> {
        panic!("do_capture must read bayer_offset_x from CameraEntry cache, not the device")
    }

    async fn bayer_offset_y(&self) -> ascom_alpaca::ASCOMResult<u8> {
        panic!("do_capture must read bayer_offset_y from CameraEntry cache, not the device")
    }

    async fn readout_modes(&self) -> ascom_alpaca::ASCOMResult<Vec<String>> {
        panic!("do_capture must read readout_modes from CameraEntry cache, not the device")
    }

    async fn can_get_cooler_power(&self) -> ascom_alpaca::ASCOMResult<bool> {
        panic!("do_capture must read can_get_cooler_power from CameraEntry cache, not the device")
    }

    async fn exposure_max(&self) -> ascom_alpaca::ASCOMResult<Duration> {
        Ok(Duration::from_hours(1))
    }

    async fn exposure_min(&self) -> ascom_alpaca::ASCOMResult<Duration> {
        Ok(Duration::from_millis(1))
    }

    async fn exposure_resolution(&self) -> ascom_alpaca::ASCOMResult<Duration> {
        Ok(Duration::from_millis(1))
    }

    async fn has_shutter(&self) -> ascom_alpaca::ASCOMResult<bool> {
        Ok(true)
    }

    async fn start_x(&self) -> ascom_alpaca::ASCOMResult<u32> {
        Ok(0)
    }

    async fn set_start_x(&self, _start_x: u32) -> ascom_alpaca::ASCOMResult<()> {
        Ok(())
    }

    async fn start_y(&self) -> ascom_alpaca::ASCOMResult<u32> {
        Ok(0)
    }

    async fn set_start_y(&self, _start_y: u32) -> ascom_alpaca::ASCOMResult<()> {
        Ok(())
    }

    async fn bin_x(&self) -> ascom_alpaca::ASCOMResult<u8> {
        Ok(1)
    }

    async fn bin_y(&self) -> ascom_alpaca::ASCOMResult<u8> {
        Ok(1)
    }

    async fn set_bin_x(&self, _: u8) -> ascom_alpaca::ASCOMResult<()> {
        Ok(())
    }

    async fn set_bin_y(&self, _: u8) -> ascom_alpaca::ASCOMResult<()> {
        Ok(())
    }

    async fn set_num_x(&self, _: u32) -> ascom_alpaca::ASCOMResult<()> {
        Ok(())
    }

    async fn set_num_y(&self, _: u32) -> ascom_alpaca::ASCOMResult<()> {
        Ok(())
    }
}

// -----------------------------------------------------------------------
// MockFilterWheel — single configurable mock for FilterWheel errors
// -----------------------------------------------------------------------

#[derive(Default)]
struct MockFilterWheel {
    fail_set_position: bool,
    fail_position_poll: bool,
    report_moving: bool,
    /// The slot `position()` reports (`Lum` at 0, `Red` at 1 in the
    /// test registry's names).
    position: usize,
    /// A move already under way: `position()` reads moving for this
    /// many more reads, then names `position`. A write while it runs is
    /// refused, as `OmniSim` and qhy-camera refuse one.
    moving_reads: std::sync::atomic::AtomicU32,
    /// One shot: another client's move begins just as the next write
    /// arrives, running this many reads.
    foreign_move_reads: std::sync::atomic::AtomicU32,
    /// The next this many reads fail.
    failed_reads: std::sync::atomic::AtomicU32,
    /// Every write of a slot, each with the reads its move under way
    /// still had to run when it came; one with any left was refused.
    writes: std::sync::Mutex<Vec<(usize, u32)>>,
    /// The last slot a write was taken for.
    taken: std::sync::Mutex<Option<usize>>,
    /// A write lands at once: once one has been taken, `position()`
    /// names the last slot taken, whatever it read before.
    follows_writes: bool,
    /// Every write is refused, as a move begins with it that the next
    /// read sees and the one after sees end: a driver whose answers
    /// flip between moving and at rest.
    flaps: bool,
    /// How long `position()` takes to answer — a slow or wedged wheel,
    /// or a read a test lands a cancellation inside.
    position_delay: Duration,
    /// How long each `set_position()` write takes, likewise.
    write_delay: Duration,
    /// Every write after this many is refused, as a wheel that faults
    /// part way through a night refuses them.
    fail_writes_after: Option<usize>,
}

impl_mock_device!(MockFilterWheel);

#[async_trait::async_trait]
impl ascom_alpaca::api::FilterWheel for MockFilterWheel {
    async fn set_position(&self, position: usize) -> ascom_alpaca::ASCOMResult<()> {
        let foreign = self
            .foreign_move_reads
            .swap(0, std::sync::atomic::Ordering::SeqCst);
        if foreign > 0 {
            self.moving_reads
                .store(foreign, std::sync::atomic::Ordering::SeqCst);
        }
        if self.flaps {
            self.moving_reads
                .store(1, std::sync::atomic::Ordering::SeqCst);
        }
        let under_way = self.moving_reads.load(std::sync::atomic::Ordering::SeqCst);
        let written = {
            let mut writes = self.writes.lock().unwrap();
            writes.push((position, under_way));
            writes.len()
        };
        if self.fail_writes_after.is_some_and(|after| written > after) {
            return Err(ASCOMError::invalid_operation("wheel faulted"));
        }
        if !self.write_delay.is_zero() {
            tokio::time::sleep(self.write_delay).await;
        }
        if self.fail_set_position {
            return Err(ASCOMError::invalid_operation("wheel stuck"));
        }
        if under_way > 0 {
            return Err(ASCOMError::invalid_operation(
                "The FilterWheel is already moving",
            ));
        }
        *self.taken.lock().unwrap() = Some(position);
        Ok(())
    }

    async fn position(&self) -> ascom_alpaca::ASCOMResult<Option<usize>> {
        if !self.position_delay.is_zero() {
            tokio::time::sleep(self.position_delay).await;
        }
        let failing = self
            .failed_reads
            .try_update(
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
                |left| left.checked_sub(1),
            )
            .is_ok();
        if failing || self.fail_position_poll {
            return Err(ASCOMError::invalid_operation("encoder error"));
        }
        if self.follows_writes {
            let taken = *self.taken.lock().unwrap();
            if let Some(slot) = taken {
                return Ok(Some(slot));
            }
        }
        if self.report_moving {
            return Ok(None);
        }
        let travelling = self
            .moving_reads
            .try_update(
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
                |left| left.checked_sub(1),
            )
            .is_ok();
        if travelling {
            return Ok(None);
        }
        Ok(Some(self.position))
    }

    async fn names(&self) -> ascom_alpaca::ASCOMResult<Vec<String>> {
        Ok(vec!["Lum".into(), "Red".into()])
    }

    async fn focus_offsets(&self) -> ascom_alpaca::ASCOMResult<Vec<i32>> {
        Ok(vec![0, 0])
    }
}

// -----------------------------------------------------------------------
// MockCoverCalibrator — single configurable mock for CoverCalibrator
// -----------------------------------------------------------------------

#[derive(Default)]
struct MockCoverCalibrator {
    fail_close_cover: bool,
    fail_open_cover: bool,
    fail_calibrator_on: bool,
    refuse_calibrator_on: bool,
    fail_calibrator_off: bool,
    fail_max_brightness: bool,
    fail_cover_state_poll: bool,
    stuck_cover_moving: bool,
    /// `cover_state` answers `Open` rather than `Closed`, so an
    /// `open_cover` arrives.
    cover_reports_open: bool,
    fail_calibrator_state_poll: bool,
    stuck_calibrator_not_ready: bool,
}

impl_mock_device!(MockCoverCalibrator);

#[async_trait::async_trait]
impl ascom_alpaca::api::CoverCalibrator for MockCoverCalibrator {
    async fn close_cover(&self) -> ascom_alpaca::ASCOMResult<()> {
        if self.fail_close_cover {
            return Err(ASCOMError::invalid_operation("motor fault"));
        }
        Ok(())
    }

    async fn open_cover(&self) -> ascom_alpaca::ASCOMResult<()> {
        if self.fail_open_cover {
            return Err(ASCOMError::invalid_operation("motor fault"));
        }
        Ok(())
    }

    async fn calibrator_on(&self, _brightness: u32) -> ascom_alpaca::ASCOMResult<()> {
        if self.fail_calibrator_on {
            return Err(ASCOMError::invalid_operation("lamp failure"));
        }
        if self.refuse_calibrator_on {
            return Err(ASCOMError::invalid_value(
                "brightness below the panel's minimum",
            ));
        }
        Ok(())
    }

    async fn calibrator_off(&self) -> ascom_alpaca::ASCOMResult<()> {
        if self.fail_calibrator_off {
            return Err(ASCOMError::invalid_operation("stuck on"));
        }
        Ok(())
    }

    async fn cover_state(&self) -> ascom_alpaca::ASCOMResult<CoverStatus> {
        if self.fail_cover_state_poll {
            return Err(ASCOMError::invalid_operation("device unreachable"));
        }
        if self.stuck_cover_moving {
            return Ok(CoverStatus::Moving);
        }
        if self.cover_reports_open {
            return Ok(CoverStatus::Open);
        }
        Ok(CoverStatus::Closed)
    }

    async fn calibrator_state(&self) -> ascom_alpaca::ASCOMResult<CalibratorStatus> {
        if self.fail_calibrator_state_poll {
            return Err(ASCOMError::invalid_operation("device unreachable"));
        }
        if self.stuck_calibrator_not_ready {
            return Ok(CalibratorStatus::NotReady);
        }
        Ok(CalibratorStatus::Off)
    }

    async fn max_brightness(&self) -> ascom_alpaca::ASCOMResult<u32> {
        if self.fail_max_brightness {
            return Err(ASCOMError::invalid_operation("not supported"));
        }
        Ok(255)
    }

    async fn brightness(&self) -> ascom_alpaca::ASCOMResult<u32> {
        Ok(0)
    }
}

// -----------------------------------------------------------------------
// MockFocuser — single configurable mock for Focuser
// -----------------------------------------------------------------------

struct MockFocuser {
    fail_move: bool,
    fail_is_moving: bool,
    fail_position: bool,
    /// `true` ⇒ `move_` never updates the read-back position — models
    /// a driver whose `Position` lags the command (or a mechanism that
    /// stops short), so the settle rule keeps polling to the deadline.
    /// `false` (default) ⇒ `position()` reports the last `move_` target.
    hold_position: bool,
    /// When non-zero, the first N `position()` reads after each
    /// `move_` still report `position_value` — a driver whose
    /// `Position` catches up a poll or two after it reports idle. The
    /// counter restarts on every `move_`, so each leg of a compensated
    /// move lags on its own.
    position_lag_reads: u32,
    position_reads: std::sync::atomic::AtomicU32,
    /// The last `move_` target, or `i64::MIN` while no move has been
    /// commanded (then `position()` reports `position_value`).
    moved_to: std::sync::atomic::AtomicI64,
    /// Every `move_` target in command order — the backlash tests
    /// assert the overshoot leg preceded the target.
    move_targets: std::sync::Mutex<Vec<i32>>,
    /// When set, the first `position()` read that reports the commanded
    /// target cancels this handle (reason `Safety`) and clears itself —
    /// a cancellation arriving exactly as a leg settles.
    cancel_on_settle: std::sync::Mutex<Option<Cancel>>,
    /// `true` ⇒ `temperature()` returns a generic `INVALID_OPERATION`
    /// error (sensor wired but reading failed). Distinct from
    /// `temperature_not_implemented` below.
    fail_temperature: bool,
    /// `true` ⇒ `temperature()` returns `ASCOMError::NOT_IMPLEMENTED`.
    /// Models a focuser that does not implement the `Temperature`
    /// property at all.
    temperature_not_implemented: bool,
    stuck_moving: bool,
    /// When non-zero, `is_moving` reports `true` for the first N calls
    /// and `false` thereafter — models a bounded focuser move for
    /// progress-notification tests, mirroring `MockCamera::not_ready_count`.
    /// `0` (default) keeps the `stuck_moving` behavior.
    is_moving_true_count: u32,
    is_moving_calls: std::sync::atomic::AtomicU32,
    /// `true` ⇒ `is_moving` reports `false` whatever else is set: the
    /// test stops a halted focuser that `stuck_moving` kept going.
    idle_now: std::sync::atomic::AtomicBool,
    /// `halt` calls seen — the stop-class counterpart a cancelled
    /// `do_move_focuser_under` must issue.
    halt_calls: std::sync::atomic::AtomicU32,
    temperature_value: f64,
    position_value: i32,
}

impl Default for MockFocuser {
    fn default() -> Self {
        Self {
            fail_move: false,
            fail_is_moving: false,
            fail_position: false,
            hold_position: false,
            position_lag_reads: 0,
            position_reads: std::sync::atomic::AtomicU32::new(0),
            moved_to: std::sync::atomic::AtomicI64::new(i64::MIN),
            move_targets: std::sync::Mutex::new(Vec::new()),
            cancel_on_settle: std::sync::Mutex::new(None),
            fail_temperature: false,
            temperature_not_implemented: false,
            stuck_moving: false,
            is_moving_true_count: 0,
            is_moving_calls: std::sync::atomic::AtomicU32::new(0),
            idle_now: std::sync::atomic::AtomicBool::new(false),
            halt_calls: std::sync::atomic::AtomicU32::new(0),
            temperature_value: 0.0,
            position_value: 0,
        }
    }
}

impl_mock_device!(MockFocuser);

#[async_trait::async_trait]
impl ascom_alpaca::api::Focuser for MockFocuser {
    async fn absolute(&self) -> ascom_alpaca::ASCOMResult<bool> {
        Ok(true)
    }

    async fn is_moving(&self) -> ascom_alpaca::ASCOMResult<bool> {
        if self.fail_is_moving {
            return Err(ASCOMError::invalid_operation("encoder fault"));
        }
        if self.idle_now.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(false);
        }
        if self.is_moving_true_count > 0 {
            let n = self
                .is_moving_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            return Ok(n < self.is_moving_true_count);
        }
        Ok(self.stuck_moving)
    }

    async fn max_increment(&self) -> ascom_alpaca::ASCOMResult<u32> {
        Ok(100_000)
    }

    async fn max_step(&self) -> ascom_alpaca::ASCOMResult<u32> {
        Ok(100_000)
    }

    async fn position(&self) -> ascom_alpaca::ASCOMResult<i32> {
        if self.fail_position {
            return Err(ASCOMError::invalid_operation("position unavailable"));
        }
        let moved_to = self.moved_to.load(std::sync::atomic::Ordering::SeqCst);
        if moved_to != i64::MIN {
            let reads = self
                .position_reads
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if reads < self.position_lag_reads {
                return Ok(self.position_value);
            }
            if let Some(cancel) = self.cancel_on_settle.lock().unwrap().take() {
                cancel.cancel(super::inflight::CancelReason::Safety);
            }
        }
        Ok(i32::try_from(moved_to).unwrap_or(self.position_value))
    }

    async fn step_size(&self) -> ascom_alpaca::ASCOMResult<f64> {
        Err(ASCOMError::NOT_IMPLEMENTED)
    }

    async fn temp_comp(&self) -> ascom_alpaca::ASCOMResult<bool> {
        Ok(false)
    }

    async fn set_temp_comp(&self, _: bool) -> ascom_alpaca::ASCOMResult<()> {
        Err(ASCOMError::NOT_IMPLEMENTED)
    }

    async fn temp_comp_available(&self) -> ascom_alpaca::ASCOMResult<bool> {
        Ok(false)
    }

    async fn temperature(&self) -> ascom_alpaca::ASCOMResult<f64> {
        if self.temperature_not_implemented {
            return Err(ASCOMError::NOT_IMPLEMENTED);
        }
        if self.fail_temperature {
            return Err(ASCOMError::invalid_operation("sensor failure"));
        }
        Ok(self.temperature_value)
    }

    async fn halt(&self) -> ascom_alpaca::ASCOMResult<()> {
        self.halt_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }

    async fn move_(&self, position: i32) -> ascom_alpaca::ASCOMResult<()> {
        if self.fail_move {
            return Err(ASCOMError::invalid_operation("focuser stuck"));
        }
        self.move_targets.lock().unwrap().push(position);
        self.position_reads
            .store(0, std::sync::atomic::Ordering::SeqCst);
        if !self.hold_position {
            self.moved_to
                .store(i64::from(position), std::sync::atomic::Ordering::SeqCst);
        }
        Ok(())
    }
}

// -----------------------------------------------------------------------
// MockTelescope — single configurable mock for Telescope (mount).
//
// Defaults are "happy path" (capable, tracking on, returns a fixed
// RA/Dec). Set fail_* fields to inject errors per test, or set
// tracking_value / can_set_tracking_value / ra_value / dec_value to
// shape the read responses.
// -----------------------------------------------------------------------

struct MockTelescope {
    fail_slew: bool,
    fail_slewing_poll: bool,
    fail_sync: bool,
    fail_right_ascension: bool,
    fail_declination: bool,
    fail_tracking: bool,
    fail_can_set_tracking: bool,
    fail_set_tracking: bool,
    fail_park: bool,
    fail_unpark: bool,
    fail_at_park: bool,
    fail_can_park: bool,
    fail_can_unpark: bool,
    fail_abort_slew: bool,
    /// `abort_slew` calls seen — the stop-class counterpart a cancelled
    /// `do_slew_blocking` must issue (and a cancelled park must not).
    abort_slew_calls: std::sync::atomic::AtomicU32,
    /// `unpark` calls seen — zero when the body ran with a handle that
    /// was already cancelled.
    unpark_calls: std::sync::atomic::AtomicU32,
    /// `set_tracking` calls seen — same contract as `unpark_calls`.
    set_tracking_calls: std::sync::atomic::AtomicU32,
    /// `slewing()` returns `true` forever — drives the timeout path.
    stuck_slewing: bool,
    /// `slewing()` answers `NOT_IMPLEMENTED` — a mount that cannot slew.
    slewing_not_implemented: bool,
    /// First N `slewing()` calls return a transient error before
    /// behaving normally — drives `poll_slewing_until_idle`'s
    /// transient-tolerance path. Counter is `slewing_calls`.
    slewing_transient_errors: u32,
    /// When non-zero (and `stuck_slewing` is false), `slewing()`
    /// returns `true` for the first N successful calls (after the
    /// transient-error budget is exhausted) and `false` thereafter.
    /// Used by progress-notification tests to model a slew of
    /// bounded duration. `0` (default) means "report idle immediately".
    slewing_true_count: u32,
    slewing_calls: std::sync::atomic::AtomicU32,
    /// When non-zero, `at_park()` returns `false` for the first N
    /// calls and `true` thereafter — models a park of bounded
    /// duration for progress-notification tests. `0` (default)
    /// means "report `at_park` immediately".
    at_park_false_count: u32,
    /// `at_park()` returns `true` for the first N calls and
    /// `at_park_value` thereafter — a driver that answers `unpark` while
    /// it still reads parked. `0` (default) means no such reads.
    at_park_true_count: u32,
    /// `at_park()` never answers — a read stalled on the link.
    at_park_hangs: bool,
    at_park_calls: std::sync::atomic::AtomicU32,
    tracking_value: bool,
    can_set_tracking_value: bool,
    at_park_value: bool,
    can_park_value: bool,
    can_unpark_value: bool,
    ra_value: f64,
    dec_value: f64,
    /// `side_of_pier()`'s answer; `None` (the default) answers
    /// `NOT_IMPLEMENTED`.
    side_of_pier_value: Option<ascom_alpaca::api::telescope::PierSide>,
    /// `sidereal_time()`'s answer, `0.0` by default; `None` answers
    /// `NOT_IMPLEMENTED`.
    sidereal_time_value: Option<f64>,
    /// `destination_side_of_pier()`'s answer, whatever the target;
    /// `None` (the default) answers `NOT_IMPLEMENTED`.
    destination_side_of_pier_value: Option<ascom_alpaca::api::telescope::PierSide>,
    /// `altitude()` and `azimuth()`'s answers; `None` (the default)
    /// answers `NOT_IMPLEMENTED`.
    altitude_value: Option<f64>,
    azimuth_value: Option<f64>,
    /// First N `right_ascension()` calls fail before it answers —
    /// drives `read_mount`'s retry of a failed position read. Counter
    /// is `right_ascension_calls`.
    right_ascension_transient_errors: u32,
    right_ascension_calls: std::sync::atomic::AtomicU32,
}

impl Default for MockTelescope {
    fn default() -> Self {
        Self {
            fail_slew: false,
            fail_slewing_poll: false,
            fail_sync: false,
            fail_right_ascension: false,
            fail_declination: false,
            fail_tracking: false,
            fail_can_set_tracking: false,
            fail_set_tracking: false,
            fail_park: false,
            fail_unpark: false,
            fail_at_park: false,
            fail_can_park: false,
            fail_can_unpark: false,
            fail_abort_slew: false,
            abort_slew_calls: std::sync::atomic::AtomicU32::new(0),
            unpark_calls: std::sync::atomic::AtomicU32::new(0),
            set_tracking_calls: std::sync::atomic::AtomicU32::new(0),
            stuck_slewing: false,
            slewing_not_implemented: false,
            slewing_transient_errors: 0,
            slewing_true_count: 0,
            slewing_calls: std::sync::atomic::AtomicU32::new(0),
            at_park_false_count: 0,
            at_park_true_count: 0,
            at_park_hangs: false,
            at_park_calls: std::sync::atomic::AtomicU32::new(0),
            tracking_value: true,
            can_set_tracking_value: true,
            at_park_value: false,
            can_park_value: true,
            can_unpark_value: true,
            ra_value: 0.0,
            dec_value: 0.0,
            side_of_pier_value: None,
            sidereal_time_value: Some(0.0),
            destination_side_of_pier_value: None,
            altitude_value: None,
            azimuth_value: None,
            right_ascension_transient_errors: 0,
            right_ascension_calls: std::sync::atomic::AtomicU32::new(0),
        }
    }
}

impl_mock_device!(MockTelescope);

#[async_trait::async_trait]
impl ascom_alpaca::api::Telescope for MockTelescope {
    async fn at_home(&self) -> ascom_alpaca::ASCOMResult<bool> {
        Ok(false)
    }

    async fn at_park(&self) -> ascom_alpaca::ASCOMResult<bool> {
        if self.at_park_hangs {
            std::future::pending::<()>().await;
        }
        if self.fail_at_park {
            return Err(ASCOMError::invalid_operation("at_park read failed"));
        }
        let n = self
            .at_park_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self.at_park_false_count > 0 && n < self.at_park_false_count {
            return Ok(false);
        }
        if n < self.at_park_true_count {
            return Ok(true);
        }
        Ok(self.at_park_value)
    }

    async fn can_park(&self) -> ascom_alpaca::ASCOMResult<bool> {
        if self.fail_can_park {
            return Err(ASCOMError::invalid_operation("can_park read failed"));
        }
        Ok(self.can_park_value)
    }

    async fn can_unpark(&self) -> ascom_alpaca::ASCOMResult<bool> {
        if self.fail_can_unpark {
            return Err(ASCOMError::invalid_operation("can_unpark read failed"));
        }
        Ok(self.can_unpark_value)
    }

    async fn park(&self) -> ascom_alpaca::ASCOMResult<()> {
        if self.fail_park {
            return Err(ASCOMError::invalid_operation("park failed"));
        }
        Ok(())
    }

    async fn unpark(&self) -> ascom_alpaca::ASCOMResult<()> {
        self.unpark_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self.fail_unpark {
            return Err(ASCOMError::invalid_operation("unpark failed"));
        }
        Ok(())
    }

    async fn declination(&self) -> ascom_alpaca::ASCOMResult<f64> {
        if self.fail_declination {
            return Err(ASCOMError::invalid_operation("encoder fault"));
        }
        Ok(self.dec_value)
    }

    async fn declination_rate(&self) -> ascom_alpaca::ASCOMResult<f64> {
        Ok(0.0)
    }

    async fn equatorial_system(
        &self,
    ) -> ascom_alpaca::ASCOMResult<ascom_alpaca::api::telescope::EquatorialCoordinateType> {
        Ok(ascom_alpaca::api::telescope::EquatorialCoordinateType::J2000)
    }

    async fn right_ascension(&self) -> ascom_alpaca::ASCOMResult<f64> {
        let n = self
            .right_ascension_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self.fail_right_ascension || n < self.right_ascension_transient_errors {
            return Err(ASCOMError::invalid_operation("encoder fault"));
        }
        Ok(self.ra_value)
    }

    async fn right_ascension_rate(&self) -> ascom_alpaca::ASCOMResult<f64> {
        Ok(0.0)
    }

    async fn sidereal_time(&self) -> ascom_alpaca::ASCOMResult<f64> {
        self.sidereal_time_value.ok_or(ASCOMError::NOT_IMPLEMENTED)
    }

    async fn tracking(&self) -> ascom_alpaca::ASCOMResult<bool> {
        if self.fail_tracking {
            return Err(ASCOMError::invalid_operation("tracking read failed"));
        }
        Ok(self.tracking_value)
    }

    async fn side_of_pier(
        &self,
    ) -> ascom_alpaca::ASCOMResult<ascom_alpaca::api::telescope::PierSide> {
        self.side_of_pier_value.ok_or(ASCOMError::NOT_IMPLEMENTED)
    }

    async fn destination_side_of_pier(
        &self,
        _ra: f64,
        _dec: f64,
    ) -> ascom_alpaca::ASCOMResult<ascom_alpaca::api::telescope::PierSide> {
        self.destination_side_of_pier_value
            .ok_or(ASCOMError::NOT_IMPLEMENTED)
    }

    async fn altitude(&self) -> ascom_alpaca::ASCOMResult<f64> {
        self.altitude_value.ok_or(ASCOMError::NOT_IMPLEMENTED)
    }

    async fn azimuth(&self) -> ascom_alpaca::ASCOMResult<f64> {
        self.azimuth_value.ok_or(ASCOMError::NOT_IMPLEMENTED)
    }

    async fn set_tracking(&self, _: bool) -> ascom_alpaca::ASCOMResult<()> {
        self.set_tracking_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self.fail_set_tracking {
            return Err(ASCOMError::invalid_operation("CanSetTracking is false"));
        }
        Ok(())
    }

    async fn can_set_tracking(&self) -> ascom_alpaca::ASCOMResult<bool> {
        if self.fail_can_set_tracking {
            return Err(ASCOMError::invalid_operation("capability read failed"));
        }
        Ok(self.can_set_tracking_value)
    }

    async fn tracking_rate(
        &self,
    ) -> ascom_alpaca::ASCOMResult<ascom_alpaca::api::telescope::DriveRate> {
        Ok(ascom_alpaca::api::telescope::DriveRate::Sidereal)
    }

    async fn axis_rates(
        &self,
        _axis: ascom_alpaca::api::telescope::TelescopeAxis,
    ) -> ascom_alpaca::ASCOMResult<Vec<std::ops::RangeInclusive<f64>>> {
        Ok(vec![])
    }

    async fn utc_date(&self) -> ascom_alpaca::ASCOMResult<std::time::SystemTime> {
        Ok(std::time::SystemTime::UNIX_EPOCH)
    }

    async fn slewing(&self) -> ascom_alpaca::ASCOMResult<bool> {
        let n = self
            .slewing_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self.slewing_not_implemented {
            return Err(ASCOMError::NOT_IMPLEMENTED);
        }
        if self.fail_slewing_poll || n < self.slewing_transient_errors {
            return Err(ASCOMError::invalid_operation("slewing poll failed"));
        }
        if self.stuck_slewing {
            return Ok(true);
        }
        if self.slewing_true_count > 0 {
            // Successful-call index (after the transient-error budget).
            let success_idx = n - self.slewing_transient_errors;
            if success_idx < self.slewing_true_count {
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn abort_slew(&self) -> ascom_alpaca::ASCOMResult<()> {
        self.abort_slew_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self.fail_abort_slew {
            return Err(ASCOMError::invalid_operation("abort_slew failed"));
        }
        Ok(())
    }

    async fn slew_to_coordinates_async(
        &self,
        _ra: f64,
        _dec: f64,
    ) -> ascom_alpaca::ASCOMResult<()> {
        if self.fail_slew {
            return Err(ASCOMError::invalid_operation("Tracking is off"));
        }
        Ok(())
    }

    async fn sync_to_coordinates(&self, _ra: f64, _dec: f64) -> ascom_alpaca::ASCOMResult<()> {
        if self.fail_sync {
            return Err(ASCOMError::invalid_operation("sync failed"));
        }
        Ok(())
    }
}

// -----------------------------------------------------------------------
// Helper functions
// -----------------------------------------------------------------------

fn test_handler(registry: crate::equipment::EquipmentRegistry) -> McpHandler {
    McpHandler::new(
        Arc::new(registry),
        Arc::new(crate::events::EventBus::from_config(&[], None).unwrap()),
        SessionConfig {
            data_directory: std::env::temp_dir()
                .join("rp-unit-test")
                .to_string_lossy()
                .to_string(),
        },
        ImageCache::new(64, 4, std::path::PathBuf::from("/nonexistent"), 0),
        None,
    )
}

fn assert_tool_error(result: Result<CallToolResult, rmcp::ErrorData>, expected_substr: &str) {
    let call_result = result.expect("tool returned protocol error");
    assert!(
        call_result.is_error.unwrap_or(false),
        "expected is_error=true"
    );
    let text = call_result
        .content
        .first()
        .and_then(|c| c.as_text())
        .map_or("", |tc| tc.text.as_str());
    assert!(
        text.contains(expected_substr),
        "expected error containing '{expected_substr}', got: '{text}'"
    );
}

// -----------------------------------------------------------------------
// Registry builders
// -----------------------------------------------------------------------

/// Pre-populated cache values for the `MockCamera` defaults: the mock
/// reports `pixel_size_* = 3.76 µm` and `camera_*_size = 1024 px`
/// (and `max_adu = 65535`, which a capture reads live). Test helpers stamp the same values onto the
/// `CameraEntry` cache so `do_capture` sees what `connect_camera` would
/// have populated against the real driver — without paying connect-time
/// Alpaca calls in unit tests.
const MOCK_CAMERA_MAX_ADU: u32 = 65535;
const MOCK_CAMERA_PIXEL_SIZE_UM: f64 = 3.76;
const MOCK_CAMERA_SENSOR_PX: u32 = 1024;

/// The driver `Name` the test registry caches for its camera.
const MOCK_CAMERA_NAME: &str = "Mock Camera";

/// Per-call overrides for the cached invariant-metadata fields on
/// `CameraEntry`. Defaults mirror `MockCamera`'s static reads so tests
/// that don't care about metadata get the same shape `connect_camera`
/// would have produced. Tests that want to model a connect-time read
/// failure override the relevant field.
#[derive(Clone, Copy)]
struct CachedCameraMeta {
    pixel_size_x_um: Option<f64>,
    pixel_size_y_um: Option<f64>,
    sensor_width_px: Option<u32>,
    sensor_height_px: Option<u32>,
    max_bin_x: Option<u8>,
    max_bin_y: Option<u8>,
    can_asymmetric_bin: Option<bool>,
    sensor_type: Option<ascom_alpaca::api::camera::SensorType>,
    bayer_offset_x: Option<u8>,
    bayer_offset_y: Option<u8>,
    readout_modes: Option<&'static [&'static str]>,
    facts_readout_mode: Option<usize>,
    can_get_cooler_power: Option<bool>,
}

impl Default for CachedCameraMeta {
    fn default() -> Self {
        Self {
            pixel_size_x_um: Some(MOCK_CAMERA_PIXEL_SIZE_UM),
            pixel_size_y_um: Some(MOCK_CAMERA_PIXEL_SIZE_UM),
            sensor_width_px: Some(MOCK_CAMERA_SENSOR_PX),
            sensor_height_px: Some(MOCK_CAMERA_SENSOR_PX),
            max_bin_x: Some(4),
            max_bin_y: Some(4),
            can_asymmetric_bin: Some(true),
            sensor_type: None,
            bayer_offset_x: None,
            bayer_offset_y: None,
            readout_modes: None,
            facts_readout_mode: None,
            can_get_cooler_power: Some(false),
        }
    }
}

fn camera_registry(cam: Arc<dyn ascom_alpaca::api::Camera>) -> crate::equipment::EquipmentRegistry {
    camera_registry_with_meta(cam, CachedCameraMeta::default())
}

/// A train model with a single camera-only train over the fixture
/// camera "cam", carrying `focal_length_mm` — the optics-block input
/// `do_capture` resolves through `McpHandler::trains`.
fn cam_trains(focal_length_mm: f64) -> crate::equipment::trains::TrainModel {
    let equipment: crate::config::EquipmentConfig = serde_json::from_value(serde_json::json!({
        "cameras": [{"id": "cam", "alpaca_url": "http://localhost:1"}],
        "optical_trains": [
            {"id": "main", "focal_length_mm": focal_length_mm, "devices": ["cam"]}
        ]
    }))
    .unwrap();
    crate::equipment::trains::TrainModel::try_from_equipment(&equipment).unwrap()
}

fn camera_registry_with_meta(
    cam: Arc<dyn ascom_alpaca::api::Camera>,
    meta: CachedCameraMeta,
) -> crate::equipment::EquipmentRegistry {
    crate::equipment::EquipmentRegistry {
        safety_monitors: vec![],
        cameras: vec![crate::equipment::CameraEntry::new(
            "cam".to_string(),
            crate::config::CameraConfig {
                id: "cam".to_string(),
                name: "mock".to_string(),
                alpaca_url: "http://localhost:1".to_string(),
                device_type: String::new(),
                device_number: 0,
                unique_id: None,
                cooler_targets_c: Vec::new(),
                cooler_max_delta_c: None,
                dark_exposures: crate::config::DarkExposures::default(),
                gain: None,
                offset: None,
                readout_time_estimate: None,
                wedge_check: true,
                readout_modes: Vec::new(),
                sensor_width_px: None,
                sensor_height_px: None,
                pixel_size_x_um: None,
                pixel_size_y_um: None,
                max_bin_x: None,
                max_bin_y: None,
                auth: None,
            },
            crate::equipment::DeviceSession::connected_with(
                cam,
                crate::equipment::CameraInvariants {
                    name: Some(MOCK_CAMERA_NAME.to_string()),
                    unique_id: Some("mock-camera".to_string()),
                    driver_version: Some("1.0".to_string()),
                    max_bin_x: meta.max_bin_x,
                    max_bin_y: meta.max_bin_y,
                    can_asymmetric_bin: meta.can_asymmetric_bin,
                    pixel_size_x_um: meta.pixel_size_x_um,
                    pixel_size_y_um: meta.pixel_size_y_um,
                    sensor_width_px: meta.sensor_width_px,
                    sensor_height_px: meta.sensor_height_px,
                    sensor_type: meta.sensor_type,
                    bayer_offset_x: meta.bayer_offset_x,
                    bayer_offset_y: meta.bayer_offset_y,
                    readout_modes: meta
                        .readout_modes
                        .map(|modes| modes.iter().map(ToString::to_string).collect()),
                    facts_readout_mode: meta.facts_readout_mode,
                    can_get_cooler_power: meta.can_get_cooler_power,
                },
            ),
        )],
        filter_wheels: vec![],
        cover_calibrators: vec![],
        focusers: vec![],
        mount: None,
        ..Default::default()
    }
}

fn filter_wheel_registry(
    fw: Arc<dyn ascom_alpaca::api::FilterWheel>,
) -> crate::equipment::EquipmentRegistry {
    crate::equipment::EquipmentRegistry {
        safety_monitors: vec![],
        cameras: vec![],
        filter_wheels: vec![crate::equipment::FilterWheelEntry {
            id: "fw".to_string(),
            config: crate::config::FilterWheelConfig {
                id: "fw".to_string(),
                alpaca_url: "http://localhost:1".to_string(),
                device_number: 0,
                unique_id: None,
                filters: vec!["Lum".into(), "Red".into()],
                auth: None,
            },
            session: crate::equipment::DeviceSession::connected_with(
                fw,
                crate::equipment::FilterWheelInvariants {
                    name: Some("ZWO EFW".to_string()),
                },
            ),
            slot: crate::equipment::DeviceSlot::default(),
        }],
        cover_calibrators: vec![],
        focusers: vec![],
        mount: None,
        ..Default::default()
    }
}

fn calibrator_registry(
    cc: Arc<dyn ascom_alpaca::api::CoverCalibrator>,
) -> crate::equipment::EquipmentRegistry {
    crate::equipment::EquipmentRegistry {
        safety_monitors: vec![],
        cameras: vec![],
        filter_wheels: vec![],
        cover_calibrators: vec![crate::equipment::CoverCalibratorEntry {
            id: "cc".to_string(),
            config: crate::config::CoverCalibratorConfig {
                id: "cc".to_string(),
                alpaca_url: "http://localhost:1".to_string(),
                device_number: 0,
                unique_id: None,
                poll_interval: Duration::from_secs(1),
                auth: None,
            },
            session: crate::equipment::DeviceSession::connected(cc),
        }],
        focusers: vec![],
        mount: None,
        ..Default::default()
    }
}

fn focuser_registry(
    foc: Arc<dyn ascom_alpaca::api::Focuser>,
    min_position: Option<i32>,
    max_position: Option<i32>,
) -> crate::equipment::EquipmentRegistry {
    focuser_registry_with_backlash(foc, min_position, max_position, None)
}

/// The [`focuser_registry`] fixture with no configured bounds, its
/// session carrying the `MaxStep` a connect would have read.
fn focuser_registry_with_max_step(
    foc: Arc<dyn ascom_alpaca::api::Focuser>,
    max_step: i32,
) -> crate::equipment::EquipmentRegistry {
    let mut registry = focuser_registry(foc.clone(), None, None);
    registry.focusers[0].session = crate::equipment::DeviceSession::connected_with(
        foc,
        crate::equipment::FocuserInvariants {
            max_step: Some(max_step),
            ..Default::default()
        },
    );
    registry
}

/// A `focusers[].backlash` block for the registry helpers below.
fn backlash(
    approach: crate::config::focuser::BacklashApproach,
    steps: u32,
) -> crate::config::focuser::BacklashConfig {
    crate::config::focuser::BacklashConfig {
        approach,
        steps: crate::config::focuser::BacklashSteps::try_new(steps).unwrap(),
    }
}

fn focuser_registry_with_backlash(
    foc: Arc<dyn ascom_alpaca::api::Focuser>,
    min_position: Option<i32>,
    max_position: Option<i32>,
    backlash: Option<crate::config::focuser::BacklashConfig>,
) -> crate::equipment::EquipmentRegistry {
    crate::equipment::EquipmentRegistry {
        safety_monitors: vec![],
        cameras: vec![],
        filter_wheels: vec![],
        cover_calibrators: vec![],
        focusers: vec![crate::equipment::FocuserEntry {
            id: "foc".to_string(),
            config: crate::config::FocuserConfig {
                microns_per_step: None,
                id: "foc".to_string(),
                alpaca_url: "http://localhost:1".to_string(),
                device_number: 0,
                unique_id: None,
                min_position,
                max_position,
                steps_per_sec: crate::config::focuser::FocuserStepsPerSec::default(),
                backlash,
                auth: None,
            },
            session: crate::equipment::DeviceSession::connected_with(
                foc,
                crate::equipment::FocuserInvariants::default(),
            ),
            slot: crate::equipment::DeviceSlot::default(),
        }],
        mount: None,
        ..Default::default()
    }
}

fn mount_registry(
    mount: Arc<dyn ascom_alpaca::api::Telescope>,
    settle_after_slew: Option<Duration>,
) -> crate::equipment::EquipmentRegistry {
    crate::equipment::EquipmentRegistry {
        safety_monitors: vec![],
        cameras: vec![],
        filter_wheels: vec![],
        cover_calibrators: vec![],
        focusers: vec![],
        mount: Some(crate::equipment::MountEntry {
            config: crate::config::MountConfig {
                alpaca_url: "http://localhost:1".to_string(),
                device_number: 0,
                unique_id: None,
                settle_after_slew,
                slew_rate_arcsec_per_sec: crate::config::mount::SlewRateArcsecPerSec::default(),
                guiding: None,
                auth: None,
                power_cut_keeps_pose: None,
                meridian_flip: None,
            },
            session: crate::equipment::DeviceSession::connected(mount),
        }),
        ..Default::default()
    }
}

/// A registry holding both a camera ("cam") and the singular mount, so
/// `center_on_target_inner` resolves its devices and emits
/// `centering_started`. The camera reuses `camera_registry`'s shape.
fn camera_mount_registry(
    cam: Arc<dyn ascom_alpaca::api::Camera>,
    mount: Arc<dyn ascom_alpaca::api::Telescope>,
) -> crate::equipment::EquipmentRegistry {
    let mut registry = camera_registry(cam);
    registry.mount = mount_registry(mount, None).mount;
    registry
}

fn empty_registry() -> crate::equipment::EquipmentRegistry {
    crate::equipment::EquipmentRegistry {
        safety_monitors: vec![],
        cameras: vec![],
        filter_wheels: vec![],
        cover_calibrators: vec![],
        focusers: vec![],
        mount: None,
        ..Default::default()
    }
}

fn disconnected_mount_registry() -> crate::equipment::EquipmentRegistry {
    crate::equipment::EquipmentRegistry {
        safety_monitors: vec![],
        cameras: vec![],
        filter_wheels: vec![],
        cover_calibrators: vec![],
        focusers: vec![],
        mount: Some(crate::equipment::MountEntry {
            config: crate::config::MountConfig {
                alpaca_url: "http://localhost:1".to_string(),
                device_number: 0,
                unique_id: None,
                settle_after_slew: None,
                slew_rate_arcsec_per_sec: crate::config::mount::SlewRateArcsecPerSec::default(),
                guiding: None,
                auth: None,
                power_cut_keeps_pose: None,
                meridian_flip: None,
            },
            session: crate::equipment::DeviceSession::disconnected(),
        }),
        ..Default::default()
    }
}

// -----------------------------------------------------------------------
// Capture tests
// -----------------------------------------------------------------------

#[tokio::test]
async fn test_capture_start_exposure_fails() {
    let cam = MockCamera {
        fail_start_exposure: true,
        ..Default::default()
    };
    let handler = test_handler(camera_registry(Arc::new(cam)));
    let result = handler
        .capture_inner(
            CaptureParams {
                gain: None,
                offset: None,
                readout_mode: None,
                binning: None,
                target: None,
                frame_type: None,
                light_source: None,
                camera_id: Some("cam".into()),
                train_id: None,
                duration: Duration::from_millis(100),
                lease_id: None,
                answer_at: AnswerAt::default(),
                measure: None,
                solve: false,
            },
            None,
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "failed to start exposure");
}

#[tokio::test]
async fn test_capture_image_ready_error() {
    let cam = MockCamera {
        fail_image_ready: true,
        ..Default::default()
    };
    let handler = test_handler(camera_registry(Arc::new(cam)));
    let result = handler
        .capture_inner(
            CaptureParams {
                gain: None,
                offset: None,
                readout_mode: None,
                binning: None,
                target: None,
                frame_type: None,
                light_source: None,
                camera_id: Some("cam".into()),
                train_id: None,
                duration: Duration::from_millis(100),
                lease_id: None,
                answer_at: AnswerAt::default(),
                measure: None,
                solve: false,
            },
            None,
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "error checking image ready");
}

#[tokio::test]
async fn test_capture_image_array_fails() {
    let cam = MockCamera {
        fail_image_array: true,
        ..Default::default()
    };
    let handler = test_handler(camera_registry(Arc::new(cam)));
    let result = handler
        .capture_inner(
            CaptureParams {
                gain: None,
                offset: None,
                readout_mode: None,
                binning: None,
                target: None,
                frame_type: None,
                light_source: None,
                camera_id: Some("cam".into()),
                train_id: None,
                duration: Duration::from_millis(100),
                lease_id: None,
                answer_at: AnswerAt::default(),
                measure: None,
                solve: false,
            },
            None,
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "failed to download image array");
}

#[tokio::test]
async fn test_capture_failed_exposure_surfaces_error_not_hang() {
    // A camera that *fails* an exposure reports `CameraState::Error` and
    // leaves `ImageReady` false forever. `do_capture` must surface that
    // as an error rather than polling `ImageReady` indefinitely. `fail_image_array` makes `image_array`
    // carry the stored failure detail, mirroring sky-survey-camera after a
    // follow-mode mount-read timeout. The outer `timeout` guard fails the
    // test loudly (rather than hanging the suite) if the loop regresses.
    let cam = MockCamera {
        never_ready: true,
        report_error_state: true,
        fail_image_array: true,
        ..Default::default()
    };
    let handler = test_handler(camera_registry(Arc::new(cam)));
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        handler.capture_inner(
            CaptureParams {
                gain: None,
                offset: None,
                readout_mode: None,
                binning: None,
                target: None,
                frame_type: None,
                light_source: None,
                camera_id: Some("cam".into()),
                train_id: None,
                duration: Duration::from_millis(100),
                lease_id: None,
                answer_at: AnswerAt::default(),
                measure: None,
                solve: false,
            },
            None,
            &Cancel::never(),
        ),
    )
    .await
    .expect("do_capture hung on a failed exposure instead of returning an error");
    assert_tool_error(result, "exposure failed");
}

#[tokio::test(start_paused = true)]
async fn test_capture_times_out_when_camera_never_ready() {
    // Backstop: a camera wedged not-ready *without* signalling an Error
    // state must still not hang forever — the `duration + CAPTURE_READOUT_
    // GRACE` deadline ends the loop. `start_paused` auto-advances tokio's
    // clock so the ~120 s deadline is reached without real waiting.
    let cam = MockCamera {
        never_ready: true,
        // Neither state knob is set → camera_state == Exposing, so
        // neither the Error branch nor the aborted-idle detection
        // trips and only the deadline can end the loop.
        ..Default::default()
    };
    let handler = test_handler(camera_registry(Arc::new(cam)));
    let result = handler
        .capture_inner(
            CaptureParams {
                gain: None,
                offset: None,
                readout_mode: None,
                binning: None,
                target: None,
                frame_type: None,
                light_source: None,
                camera_id: Some("cam".into()),
                train_id: None,
                duration: Duration::from_millis(100),
                lease_id: None,
                answer_at: AnswerAt::default(),
                measure: None,
                solve: false,
            },
            None,
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "timeout waiting for image_ready");
}

#[tokio::test]
async fn test_capture_surfaces_an_aborted_exposure_instead_of_waiting_out_the_backstop() {
    // A safety abort (AbortExposure) returns the camera to Idle with
    // no image. The poll must surface that within a few cycles — an
    // imaging-train capture holds the motion gate shared, and waiting
    // out the ~120 s readout backstop here would block the recovery
    // slew that follows a safety interruption.
    let cam = MockCamera {
        never_ready: true,
        report_idle_state: true,
        ..Default::default()
    };
    let handler = test_handler(camera_registry(Arc::new(cam)));
    let started = std::time::Instant::now();
    let result = handler
        .capture_inner(
            CaptureParams {
                gain: None,
                offset: None,
                readout_mode: None,
                binning: None,
                target: None,
                frame_type: None,
                light_source: None,
                camera_id: Some("cam".into()),
                train_id: None,
                duration: Duration::from_millis(100),
                lease_id: None,
                answer_at: AnswerAt::default(),
                measure: None,
                solve: false,
            },
            None,
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "exposure aborted: camera is idle with no image");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the aborted exposure must surface promptly, not at the readout backstop"
    );
}

#[tokio::test]
async fn test_capture_surfaces_a_read_error_on_the_aborted_idle_recheck() {
    // The re-check that guards the aborted-idle classification must
    // pass a failed ImageReady read through as a read error — not
    // misreport a transport failure as an aborted exposure.
    let cam = MockCamera {
        report_idle_state: true,
        // Two not-ready polls build the idle streak; the re-check is
        // the third read and errors.
        fail_image_ready_after: Some(2),
        ..Default::default()
    };
    let handler = test_handler(camera_registry(Arc::new(cam)));
    let result = handler
        .capture_inner(
            CaptureParams {
                gain: None,
                offset: None,
                readout_mode: None,
                binning: None,
                target: None,
                frame_type: None,
                light_source: None,
                camera_id: Some("cam".into()),
                train_id: None,
                duration: Duration::from_millis(100),
                lease_id: None,
                answer_at: AnswerAt::default(),
                measure: None,
                solve: false,
            },
            None,
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "error checking image ready: ");
}

// -----------------------------------------------------------------------
// get_camera_info tests
// -----------------------------------------------------------------------

#[tokio::test]
async fn test_get_camera_info_max_adu_read_failure_is_a_tool_error() {
    // `max_adu` is read live; a failed read must surface as a tool_error
    // so consumers don't mistake "absent" for "zero".
    let registry = camera_registry(Arc::new(MockCamera {
        fail_max_adu: true,
        ..Default::default()
    }));
    let handler = test_handler(registry);
    let result = handler
        .get_camera_info(Parameters(CameraIdParams {
            camera_id: "cam".into(),
        }))
        .await;
    assert_tool_error(result, "failed to read max_adu");
}

#[tokio::test]
async fn test_get_camera_info_reads_max_adu_live_and_sensor_from_cache() {
    // Pin the contract that the sensor dimensions come from
    // `CameraEntry`'s connect-time cache, NOT from per-call Alpaca reads,
    // while `max_adu`, which a readout-mode change can change, is read
    // live. We rig the MockCamera so its `camera_size` methods would fail
    // if invoked and report a distinctive `max_adu`, then seed the cache
    // with distinctive sizes.
    let cam = MockCamera {
        max_adu_value: std::sync::atomic::AtomicU32::new(4242),
        fail_camera_size: true,
        ..Default::default()
    };
    let registry = camera_registry_with_meta(
        Arc::new(cam),
        CachedCameraMeta {
            sensor_width_px: Some(3000),
            sensor_height_px: Some(2000),
            sensor_type: Some(ascom_alpaca::api::camera::SensorType::RGGB),
            ..CachedCameraMeta::default()
        },
    );
    let handler = test_handler(registry);
    let result = handler
        .get_camera_info(Parameters(CameraIdParams {
            camera_id: "cam".into(),
        }))
        .await
        .unwrap();
    assert!(!result.is_error.unwrap_or(false));
    let text = result
        .content
        .first()
        .and_then(|c| c.as_text())
        .map(|tc| tc.text.as_str())
        .unwrap();
    let json: serde_json::Value = serde_json::from_str(text).unwrap();
    assert_eq!(json["max_adu"], 4242);
    assert_eq!(json["sensor_x"], 3000);
    assert_eq!(json["sensor_y"], 2000);
    assert_eq!(json["sensor_type"], "RGGB");
}

#[tokio::test]
async fn test_get_camera_info_sensor_size_unavailable_when_cache_none() {
    // Sensor dimensions come from the connect-time cache: a missing
    // `sensor_width_px` or `sensor_height_px` (a failed connect-time
    // read) surfaces as a tool_error, as a failed live `max_adu` read
    // does above.
    let registry = camera_registry_with_meta(
        Arc::new(MockCamera::default()),
        CachedCameraMeta {
            sensor_width_px: None,
            ..CachedCameraMeta::default()
        },
    );
    let handler = test_handler(registry);
    let result = handler
        .get_camera_info(Parameters(CameraIdParams {
            camera_id: "cam".into(),
        }))
        .await;
    assert_tool_error(result, "sensor size unavailable");
}

// -----------------------------------------------------------------------
// set_filter tests
// -----------------------------------------------------------------------

#[tokio::test]
async fn test_set_filter_set_position_fails() {
    let fw = MockFilterWheel {
        fail_set_position: true,
        ..Default::default()
    };
    let handler = test_handler(filter_wheel_registry(Arc::new(fw)));
    let result = handler
        .set_filter_inner(set_filter_to("Red"), &Cancel::never())
        .await;
    assert_tool_error(result, "failed to set filter position");
}

fn set_filter_to(filter_name: &str) -> SetFilterParams {
    SetFilterParams {
        filter_wheel_id: Some("fw".into()),
        train_id: None,
        filter_name: filter_name.into(),
        lease_id: None,
    }
}

fn handler_with_wheel(fw: &Arc<MockFilterWheel>) -> McpHandler {
    test_handler(filter_wheel_registry(
        Arc::clone(fw) as Arc<dyn ascom_alpaca::api::FilterWheel>
    ))
}

/// rp.md § Filter Wheel Tool Details: a wheel written while it travels
/// does not take the new slot, so a move already under way is waited
/// out before the write.
#[tokio::test(start_paused = true)]
async fn set_filter_waits_out_a_move_under_way_before_it_writes() {
    let fw = Arc::new(MockFilterWheel {
        position: 1,
        moving_reads: 3.into(),
        follows_writes: true,
        ..Default::default()
    });
    let handler = handler_with_wheel(&fw);

    let result = handler
        .set_filter_inner(set_filter_to("Lum"), &Cancel::never())
        .await;

    assert_eq!(ok_json(result)["position"], 0);
    assert_eq!(
        *fw.writes.lock().unwrap(),
        vec![(0, 0)],
        "one write, once the move under way had ended"
    );
}

/// The wait is bounded: a wheel still reading moving past the longest
/// move a wheel makes is written all the same, and its driver answers.
#[tokio::test(start_paused = true)]
async fn set_filter_writes_a_wheel_that_reads_moving_past_the_ceiling() {
    let fw = Arc::new(MockFilterWheel {
        report_moving: true,
        follows_writes: true,
        ..Default::default()
    });
    let handler = handler_with_wheel(&fw);
    let started = tokio::time::Instant::now();

    let result = handler
        .set_filter_inner(set_filter_to("Red"), &Cancel::never())
        .await;

    assert_eq!(ok_json(result)["position"], 1);
    assert_eq!(*fw.writes.lock().unwrap(), vec![(1, 0)]);
    assert!(
        started.elapsed() >= MOVE_CEILING,
        "written after {:?}",
        started.elapsed()
    );
}

/// Its own move is bounded too: a wheel that has not reached the slot
/// written by the ceiling fails the call rather than holding it, as when
/// another client's write sent it elsewhere.
#[tokio::test(start_paused = true)]
async fn set_filter_fails_a_move_that_has_not_arrived_by_the_ceiling() {
    let fw = Arc::new(MockFilterWheel::default());
    let handler = handler_with_wheel(&fw);
    let started = tokio::time::Instant::now();

    let result = handler
        .set_filter_inner(set_filter_to("Red"), &Cancel::never())
        .await;

    assert_tool_error(
        result,
        "the filter wheel did not reach Red (slot 1) within 60s",
    );
    assert_eq!(*fw.writes.lock().unwrap(), vec![(1, 0)]);
    assert!(
        started.elapsed() >= MOVE_CEILING,
        "failed after {:?}",
        started.elapsed()
    );
}

/// A wheel that already names the slot asked for is written all the
/// same: a driver's `Position` can be stale, and the write is the
/// command.
#[tokio::test(start_paused = true)]
async fn set_filter_writes_the_slot_the_wheel_already_names() {
    let fw = Arc::new(MockFilterWheel::default());
    let handler = handler_with_wheel(&fw);

    let result = handler
        .set_filter_inner(set_filter_to("Lum"), &Cancel::never())
        .await;

    assert_eq!(ok_json(result)["position"], 0);
    assert_eq!(*fw.writes.lock().unwrap(), vec![(0, 0)]);
}

/// A cancellation while a move under way is waited out ends the call
/// then, inside the pause between two reads, and nothing is written.
#[tokio::test(start_paused = true)]
async fn set_filter_cancelled_while_a_move_is_under_way_writes_nothing() {
    let fw = Arc::new(MockFilterWheel {
        report_moving: true,
        ..Default::default()
    });
    let handler = handler_with_wheel(&fw);
    let cancel = Cancel::never();
    let started = tokio::time::Instant::now();

    let (result, ()) = tokio::join!(
        handler.set_filter_inner(set_filter_to("Red"), &cancel),
        async {
            tokio::time::sleep(Duration::from_millis(350)).await;
            cancel.cancel(super::inflight::CancelReason::ClientDisconnected);
        }
    );

    assert_tool_error(result, "cancelled");
    assert_eq!(
        *fw.writes.lock().unwrap(),
        Vec::<(usize, u32)>::new(),
        "a cancelled call wrote the wheel"
    );
    // Paused time is exact: the cancellation lands at 350 ms, inside the
    // pause from 300 to 400 ms, and that pause answers it there.
    assert_eq!(
        started.elapsed(),
        Duration::from_millis(350),
        "the call ran on past its cancellation"
    );
}

/// A cancellation that lands while the wheel is being read ends the call
/// then, not when the read returns, and writes nothing, though the read
/// would have found the wheel at rest.
#[tokio::test(start_paused = true)]
async fn set_filter_cancelled_during_its_read_answers_at_once_and_writes_nothing() {
    let fw = Arc::new(MockFilterWheel {
        position_delay: Duration::from_secs(10),
        ..Default::default()
    });
    let handler = handler_with_wheel(&fw);
    let cancel = Cancel::never();
    let started = tokio::time::Instant::now();

    let (result, ()) = tokio::join!(
        handler.set_filter_inner(set_filter_to("Red"), &cancel),
        async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            cancel.cancel(super::inflight::CancelReason::ClientDisconnected);
        }
    );

    assert_tool_error(result, "cancelled");
    assert_eq!(
        *fw.writes.lock().unwrap(),
        Vec::<(usize, u32)>::new(),
        "a cancelled call wrote the wheel"
    );
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "the call waited {:?} for a read its cancellation had overtaken",
        started.elapsed()
    );
}

#[tokio::test]
async fn set_filter_cancelled_before_it_begins_writes_nothing() {
    let fw = Arc::new(MockFilterWheel::default());
    let handler = handler_with_wheel(&fw);
    let cancel = Cancel::never();
    cancel.cancel(super::inflight::CancelReason::ClientDisconnected);

    let result = handler
        .set_filter_inner(set_filter_to("Red"), &cancel)
        .await;

    assert_tool_error(result, "cancelled");
    assert_eq!(
        *fw.writes.lock().unwrap(),
        Vec::<(usize, u32)>::new(),
        "a cancelled call wrote the wheel"
    );
}

/// A move that begins between the read that found the wheel at rest and
/// the write gets the write refused; the move is waited out, and the
/// slot written again.
#[tokio::test(start_paused = true)]
async fn set_filter_waits_out_a_move_that_begins_between_its_read_and_its_write() {
    let fw = Arc::new(MockFilterWheel {
        position: 1,
        foreign_move_reads: 3.into(),
        follows_writes: true,
        ..Default::default()
    });
    let handler = handler_with_wheel(&fw);

    let result = handler
        .set_filter_inner(set_filter_to("Lum"), &Cancel::never())
        .await;

    assert_eq!(ok_json(result)["position"], 0);
    assert_eq!(
        *fw.writes.lock().unwrap(),
        vec![(0, 3), (0, 0)],
        "refused while the other move ran, taken once it had ended"
    );
}

/// A read that fails while a move is under way does not let the write
/// through mid-move: the refused write sends `set_filter` back to wait.
#[tokio::test(start_paused = true)]
async fn set_filter_waits_out_a_move_one_failed_read_hid() {
    let fw = Arc::new(MockFilterWheel {
        position: 1,
        moving_reads: 3.into(),
        failed_reads: 1.into(),
        follows_writes: true,
        ..Default::default()
    });
    let handler = handler_with_wheel(&fw);

    let result = handler
        .set_filter_inner(set_filter_to("Lum"), &Cancel::never())
        .await;

    assert_eq!(ok_json(result)["position"], 0);
    assert_eq!(*fw.writes.lock().unwrap(), vec![(0, 3), (0, 0)]);
}

/// The retry is bounded by the ceiling too: a wheel that still moves,
/// and still refuses the write, fails the call with its own answer.
#[tokio::test(start_paused = true)]
async fn set_filter_gives_up_on_a_wheel_still_moving_and_refusing_at_the_ceiling() {
    let fw = Arc::new(MockFilterWheel {
        moving_reads: u32::MAX.into(),
        ..Default::default()
    });
    let handler = handler_with_wheel(&fw);
    let started = tokio::time::Instant::now();

    let result = handler
        .set_filter_inner(set_filter_to("Red"), &Cancel::never())
        .await;

    assert_tool_error(
        result,
        "failed to set filter position: ASCOM error INVALID_OPERATION: The FilterWheel is already moving",
    );
    assert!(
        started.elapsed() >= MOVE_CEILING,
        "gave up after {:?}",
        started.elapsed()
    );
    let writes = fw.writes.lock().unwrap().clone();
    assert_eq!(writes.len(), 1, "writes: {writes:?}");
}

/// A wheel that still reads moving after the write fails the call at
/// the ceiling too.
#[tokio::test(start_paused = true)]
async fn set_filter_fails_a_wheel_that_reads_moving_past_the_ceiling_after_its_write() {
    let fw = Arc::new(MockFilterWheel {
        report_moving: true,
        ..Default::default()
    });
    let handler = handler_with_wheel(&fw);

    let result = handler
        .set_filter_inner(set_filter_to("Red"), &Cancel::never())
        .await;

    assert_tool_error(
        result,
        "the filter wheel did not reach Red (slot 1) within 60s",
    );
    assert_eq!(*fw.writes.lock().unwrap(), vec![(1, 0)]);
}

/// Each retry of a refused write waits a poll interval first, so a
/// driver whose answers flip between moving and at rest is not hammered
/// with writes until the ceiling; without the pause, the cycle of read,
/// refused write and read never yields and the call never answers.
#[tokio::test(start_paused = true)]
async fn set_filter_pauses_before_it_writes_a_flapping_wheel_again() {
    let fw = Arc::new(MockFilterWheel {
        flaps: true,
        ..Default::default()
    });
    let handler = handler_with_wheel(&fw);

    let result = handler
        .set_filter_inner(set_filter_to("Red"), &Cancel::never())
        .await;

    assert_tool_error(result, "The FilterWheel is already moving");
    let writes = fw.writes.lock().unwrap().len();
    let most = MOVE_CEILING.as_millis() / 100 + 1;
    assert!(
        writes as u128 <= most,
        "{writes} writes in {MOVE_CEILING:?}, more than one a poll interval"
    );
}

/// A cancellation that lands while the write is on its way ends the
/// call then, not when the write returns.
#[tokio::test(start_paused = true)]
async fn set_filter_cancelled_during_its_write_answers_at_once() {
    let fw = Arc::new(MockFilterWheel {
        write_delay: Duration::from_secs(10),
        ..Default::default()
    });
    let handler = handler_with_wheel(&fw);
    let cancel = Cancel::never();
    let started = tokio::time::Instant::now();

    let (result, ()) = tokio::join!(
        handler.set_filter_inner(set_filter_to("Red"), &cancel),
        async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            cancel.cancel(super::inflight::CancelReason::ClientDisconnected);
        }
    );

    assert_tool_error(result, "cancelled");
    assert_eq!(
        started.elapsed(),
        Duration::from_millis(100),
        "the call waited for a write its cancellation had overtaken"
    );
}

// -----------------------------------------------------------------------
// CoverCalibrator tests
// -----------------------------------------------------------------------

#[tokio::test]
async fn test_close_cover_command_fails() {
    let cc = MockCoverCalibrator {
        fail_close_cover: true,
        ..Default::default()
    };
    let handler = test_handler(calibrator_registry(Arc::new(cc)));
    let result = handler
        .close_cover_inner(
            CalibratorIdParams {
                calibrator_id: Some("cc".into()),
                train_id: None,
                lease_id: None,
            },
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "failed to close cover");
}

#[tokio::test]
async fn test_close_cover_polling_error() {
    let cc = MockCoverCalibrator {
        fail_cover_state_poll: true,
        ..Default::default()
    };
    let handler = test_handler(calibrator_registry(Arc::new(cc)));
    let result = handler
        .close_cover_inner(
            CalibratorIdParams {
                calibrator_id: Some("cc".into()),
                train_id: None,
                lease_id: None,
            },
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "error polling cover state");
}

#[tokio::test]
async fn test_open_cover_command_fails() {
    let cc = MockCoverCalibrator {
        fail_open_cover: true,
        ..Default::default()
    };
    let handler = test_handler(calibrator_registry(Arc::new(cc)));
    let result = handler
        .open_cover_inner(
            CalibratorIdParams {
                calibrator_id: Some("cc".into()),
                train_id: None,
                lease_id: None,
            },
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "failed to open cover");
}

#[tokio::test]
async fn test_calibrator_on_max_brightness_fails() {
    let cc = MockCoverCalibrator {
        fail_max_brightness: true,
        ..Default::default()
    };
    let handler = test_handler(calibrator_registry(Arc::new(cc)));
    let result = handler
        .calibrator_on_inner(
            CalibratorOnParams {
                calibrator_id: Some("cc".into()),
                train_id: None,
                brightness: None,
                lease_id: None,
            },
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "failed to read max_brightness");
}

#[tokio::test]
async fn test_calibrator_on_command_fails() {
    let cc = MockCoverCalibrator {
        fail_calibrator_on: true,
        ..Default::default()
    };
    let handler = test_handler(calibrator_registry(Arc::new(cc)));
    let result = handler
        .calibrator_on_inner(
            CalibratorOnParams {
                calibrator_id: Some("cc".into()),
                train_id: None,
                brightness: None,
                lease_id: None,
            },
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "failed to turn calibrator on");
}

#[tokio::test]
async fn test_calibrator_on_refusal_relays_the_device_code() {
    let cc = MockCoverCalibrator {
        refuse_calibrator_on: true,
        ..Default::default()
    };
    let handler = test_handler(calibrator_registry(Arc::new(cc)));
    let result = handler
        .calibrator_on_inner(
            CalibratorOnParams {
                calibrator_id: Some("cc".into()),
                train_id: None,
                brightness: Some(1),
                lease_id: None,
            },
            &Cancel::never(),
        )
        .await
        .expect("tool returned protocol error");
    assert_eq!(result.is_error, Some(true));
    assert_eq!(
        result.structured_content,
        Some(serde_json::json!({
            "ascom_error": {
                "code": 0x401,
                "message": "brightness below the panel's minimum",
            }
        }))
    );
    assert_eq!(rp_mcp_client::ascom_error_code(&result), Some(0x401));
}

#[tokio::test]
async fn test_calibrator_off_command_fails() {
    let cc = MockCoverCalibrator {
        fail_calibrator_off: true,
        ..Default::default()
    };
    let handler = test_handler(calibrator_registry(Arc::new(cc)));
    let result = handler
        .calibrator_off_inner(
            CalibratorIdParams {
                calibrator_id: Some("cc".into()),
                train_id: None,
                lease_id: None,
            },
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "failed to turn calibrator off");
}

// -----------------------------------------------------------------------
// Cover move events (rp.md § Event System): `open_cover` and
// `close_cover` each emit `<tool>_started`, then `<tool>_complete` or
// `<tool>_failed`, under one `operation_id`. A call refused before the
// device is touched emits nothing. The bus publishes synchronously, so
// every envelope a call emits is queued by the time it returns.
// -----------------------------------------------------------------------

fn calibrator_params(calibrator_id: &str) -> CalibratorIdParams {
    CalibratorIdParams {
        calibrator_id: Some(calibrator_id.into()),
        train_id: None,
        lease_id: None,
    }
}

/// The call emitted nothing at all: the bus is synchronous, so there is
/// no later emission to wait out.
fn assert_no_event_emitted(
    rx: &mut tokio::sync::broadcast::Receiver<crate::events::EventEnvelope>,
) {
    let next = rx.try_recv();
    assert!(
        matches!(
            next,
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ),
        "a refused cover call must emit no event, got: {next:?}"
    );
}

#[tokio::test]
async fn close_cover_emits_started_then_complete_naming_the_resolved_calibrator() {
    let handler = test_handler(calibrator_registry(
        Arc::new(MockCoverCalibrator::default()),
    ))
    .with_trains(calibrator_trains());
    let mut rx = handler.event_bus.subscribe();

    // Addressed by train: the events name the calibrator it resolves to.
    let result = handler
        .close_cover_inner(
            CalibratorIdParams {
                calibrator_id: None,
                train_id: Some("guide".into()),
                lease_id: None,
            },
            &Cancel::never(),
        )
        .await
        .unwrap();
    assert_eq!(success_json(result)["status"], "closed");

    let started = next_event(&mut rx).await;
    let complete = next_event(&mut rx).await;
    assert_no_more_events(&mut rx).await;
    assert_eq!(started.event, "close_cover_started");
    assert_eq!(
        started.payload,
        serde_json::json!({ "calibrator_id": "cc" })
    );
    assert_eq!(complete.event, "close_cover_complete");
    assert_eq!(
        complete.payload,
        serde_json::json!({ "calibrator_id": "cc", "status": "closed" })
    );
    assert_end_mirrors_start(&started, &complete);
}

#[tokio::test]
async fn open_cover_emits_started_then_complete_under_one_operation_id() {
    let cc = MockCoverCalibrator {
        cover_reports_open: true,
        ..Default::default()
    };
    let handler = test_handler(calibrator_registry(Arc::new(cc)));
    let mut rx = handler.event_bus.subscribe();

    let result = handler
        .open_cover_inner(calibrator_params("cc"), &Cancel::never())
        .await
        .unwrap();
    assert_eq!(success_json(result)["status"], "open");

    let started = next_event(&mut rx).await;
    let complete = next_event(&mut rx).await;
    assert_no_more_events(&mut rx).await;
    assert_eq!(started.event, "open_cover_started");
    assert_eq!(
        started.payload,
        serde_json::json!({ "calibrator_id": "cc" })
    );
    assert_eq!(complete.event, "open_cover_complete");
    assert_eq!(
        complete.payload,
        serde_json::json!({ "calibrator_id": "cc", "status": "open" })
    );
    assert_end_mirrors_start(&started, &complete);
}

#[tokio::test]
async fn open_cover_refused_by_the_device_emits_failed_naming_the_calibrator() {
    let cc = MockCoverCalibrator {
        fail_open_cover: true,
        ..Default::default()
    };
    let handler = test_handler(calibrator_registry(Arc::new(cc)));
    let mut rx = handler.event_bus.subscribe();

    let result = handler
        .open_cover_inner(calibrator_params("cc"), &Cancel::never())
        .await;
    assert_tool_error(result, "failed to open cover");

    let started = next_event(&mut rx).await;
    let failed = next_event(&mut rx).await;
    assert_no_more_events(&mut rx).await;
    assert_eq!(started.event, "open_cover_started");
    assert_eq!(failed.event, "open_cover_failed");
    assert_eq!(failed.payload["calibrator_id"], "cc");
    let error = failed.payload["error"].as_str().unwrap();
    assert!(
        error.starts_with("failed to open cover: ") && error.contains("motor fault"),
        "open_cover_failed must carry the tool's error, got: {error}"
    );
    assert_end_mirrors_start(&started, &failed);
}

#[tokio::test(start_paused = true)]
async fn close_cover_timeout_emits_failed_with_the_timeout() {
    let cc = MockCoverCalibrator {
        stuck_cover_moving: true,
        ..Default::default()
    };
    let handler = test_handler(calibrator_registry(Arc::new(cc)));
    let mut rx = handler.event_bus.subscribe();

    let result = handler
        .close_cover_inner(calibrator_params("cc"), &Cancel::never())
        .await;
    assert_tool_error(result, "timeout waiting for cover to close");

    let started = next_event(&mut rx).await;
    let failed = next_event(&mut rx).await;
    assert_eq!(started.event, "close_cover_started");
    assert_eq!(failed.event, "close_cover_failed");
    assert_eq!(
        failed.payload,
        serde_json::json!({
            "error": "timeout waiting for cover to close",
            "calibrator_id": "cc",
        })
    );
    assert_end_mirrors_start(&started, &failed);
}

#[tokio::test]
async fn a_cancelled_open_cover_emits_failed_with_the_cancel_reason() {
    let handler = test_handler(calibrator_registry(
        Arc::new(MockCoverCalibrator::default()),
    ));
    let mut rx = handler.event_bus.subscribe();
    let cancel = Cancel::never();
    cancel.cancel(super::inflight::CancelReason::Safety);

    let result = handler
        .open_cover_inner(calibrator_params("cc"), &cancel)
        .await;
    assert_tool_error(result, "cancelled: safety");

    let started = next_event(&mut rx).await;
    let failed = next_event(&mut rx).await;
    assert_eq!(started.event, "open_cover_started");
    assert_eq!(failed.event, "open_cover_failed");
    assert_eq!(
        failed.payload,
        serde_json::json!({ "error": "cancelled: safety", "calibrator_id": "cc" })
    );
    assert_end_mirrors_start(&started, &failed);
}

#[tokio::test]
async fn a_cover_call_refused_before_the_device_is_touched_emits_no_event() {
    let handler = test_handler(calibrator_registry(
        Arc::new(MockCoverCalibrator::default()),
    ))
    .with_trains(calibrator_trains());
    let mut rx = handler.event_bus.subscribe();

    let result = handler
        .open_cover_inner(calibrator_params("nope"), &Cancel::never())
        .await;
    assert_tool_error(result, "calibrator not found: nope");
    assert_no_event_emitted(&mut rx);

    let result = handler
        .close_cover_inner(
            CalibratorIdParams {
                calibrator_id: None,
                train_id: Some("bare".into()),
                lease_id: None,
            },
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "train 'bare' has no cover calibrator");
    assert_no_event_emitted(&mut rx);
}

#[tokio::test]
async fn a_cover_call_on_a_disconnected_calibrator_emits_no_event() {
    let mut registry = calibrator_registry(Arc::new(MockCoverCalibrator::default()));
    registry.cover_calibrators[0].session = crate::equipment::DeviceSession::disconnected();
    let handler = test_handler(registry);
    let mut rx = handler.event_bus.subscribe();

    let result = handler
        .close_cover_inner(calibrator_params("cc"), &Cancel::never())
        .await;
    assert_tool_error(result, "calibrator not connected: cc");
    assert_no_event_emitted(&mut rx);
}

// -----------------------------------------------------------------------
// capture — write_fits failure
// -----------------------------------------------------------------------

#[tokio::test]
async fn test_capture_write_fits_fails() {
    let cam = MockCamera::default(); // succeeds through image_array
    let registry = camera_registry(Arc::new(cam));
    // Use an existing file as the "directory" so write_fits fails cross-platform.
    // The capture tool appends /<uuid8>.fits — creating a file inside
    // another file fails on all OSes.
    let blocker = tempfile::NamedTempFile::new().unwrap();
    let handler = McpHandler::new(
        Arc::new(registry),
        Arc::new(crate::events::EventBus::from_config(&[], None).unwrap()),
        SessionConfig {
            data_directory: blocker.path().to_string_lossy().to_string(),
        },
        ImageCache::new(64, 4, std::path::PathBuf::from("/nonexistent"), 0),
        None,
    );
    let result = handler
        .capture_inner(
            CaptureParams {
                gain: None,
                offset: None,
                readout_mode: None,
                binning: None,
                target: None,
                frame_type: None,
                light_source: None,
                camera_id: Some("cam".into()),
                train_id: None,
                duration: Duration::from_millis(100),
                lease_id: None,
                answer_at: AnswerAt::default(),
                measure: None,
                solve: false,
            },
            None,
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "failed to write FITS file");
}

// -----------------------------------------------------------------------
// capture — answering at download and measuring the frame
// (rp.md § Capture Tool Details, Answering at download and Measuring the
// frame)
// -----------------------------------------------------------------------

/// A handler whose one camera, `cam`, writes its frames under
/// `data_directory`, with the cache resolving from the same directory.
fn writing_handler(data_directory: &std::path::Path) -> McpHandler {
    McpHandler::new(
        Arc::new(camera_registry(Arc::new(MockCamera::default()))),
        Arc::new(crate::events::EventBus::from_config(&[], None).unwrap()),
        SessionConfig {
            data_directory: data_directory.to_string_lossy().to_string(),
        },
        ImageCache::new(64, 4, data_directory.to_path_buf(), 0),
        None,
    )
}

fn capture_answering(answer_at: AnswerAt) -> CaptureParams {
    CaptureParams {
        answer_at,
        ..plain_capture_params()
    }
}

/// The next envelope named `name`, skipping the others, failing the
/// test if none comes within a generous bound.
async fn event_named(
    rx: &mut tokio::sync::broadcast::Receiver<crate::events::EventEnvelope>,
    name: &str,
) -> crate::events::EventEnvelope {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let event = rx.recv().await.expect("event channel closed or lagged");
            if event.event == name {
                return event;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no {name} event within 5 s"))
}

#[tokio::test]
async fn a_capture_answering_at_download_returns_a_document_its_lookup_finds() {
    let temp = tempfile::tempdir().unwrap();
    let handler = writing_handler(temp.path());
    let result = handler
        .capture_inner(
            capture_answering(AnswerAt::Downloaded),
            None,
            &Cancel::never(),
        )
        .await
        .unwrap();
    let answer = success_json(result);
    let document_id = answer["document_id"].as_str().unwrap();
    // The lookup waits for the frame's write, so it finds the frame
    // however far the background write has got.
    let resolved = handler
        .image_cache
        .resolve_document(document_id)
        .await
        .unwrap();
    assert_eq!(resolved.document.id, document_id);
    assert!(resolved.fits_path.exists());
}

#[tokio::test]
async fn a_capture_answering_at_download_answers_once_its_camera_s_previous_write_has_ended() {
    let temp = tempfile::tempdir().unwrap();
    let handler = writing_handler(temp.path());
    // The camera's previous frame is still being written.
    let previous_write = handler.frame_writes.order("cam").lock_owned().await;
    let capture = {
        let handler = handler.clone();
        tokio::spawn(async move {
            handler
                .capture_inner(
                    capture_answering(AnswerAt::Downloaded),
                    None,
                    &Cancel::never(),
                )
                .await
        })
    };
    // Downloaded, so being written, but not answered while its write
    // cannot start.
    tokio::time::timeout(Duration::from_secs(5), async {
        while handler
            .image_cache
            .writing()
            .paths_in(temp.path())
            .is_empty()
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the downloaded frame was never entered as being written");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !capture.is_finished(),
        "the capture answered while its camera's previous frame was still being written"
    );
    drop(previous_write);
    let result = tokio::time::timeout(Duration::from_secs(5), capture)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    success_json(result);
}

/// A site under midnight, so its night is dark whatever the wall clock
/// says: on the equator, opposite the Sun.
fn site_at_midnight(now: jiff::Timestamp) -> rp_ephemeris::Site {
    let day = now.as_second().rem_euclid(86_400) as f64 / 86_400.0;
    let longitude = (1.0 - day).mul_add(360.0, 180.0).rem_euclid(360.0) - 180.0;
    rp_ephemeris::Site::new(0.0, longitude).unwrap()
}

/// `get_next_target` asked while the newest frame has no exposure
/// document yet, as `deep_sky` asks it after a capture that answered at
/// download. The sky swamps the read noise 11 times in 5 minutes: enough
/// for a first pass, too little to shorten a goal being taken at 8.
#[tokio::test]
async fn the_sub_in_use_is_the_one_of_the_frame_still_being_written() {
    use rp_ephemeris::Ephemeris as _;
    let now = jiff::Timestamp::now();
    let site = site_at_midnight(now);
    let overhead = rp_ephemeris::ErfarsEphemeris::new().sidereal_time(&site, now);

    let data = tempfile::tempdir().unwrap();
    let published = crate::exposure_model::PublishedExposureModel::load(data.path());
    let in_mode = |mut entry: serde_json::Value| {
        for (field, value) in [
            ("unique_id", "mock-camera"),
            ("readout_mode", "Normal"),
            ("binning", "1x1"),
        ] {
            entry[field] = value.into();
        }
        entry
    };
    let model = serde_json::json!({
        "fitted_at": now,
        "camera_modes": [in_mode(serde_json::json!({
            "driver_version": "1.0", "bias_adu": 500.0, "conversion_gain_e_per_adu": 0.5,
            "read_noise_e": 1.0, "usable_well_e": 21900.0, "measured_at": now
        }))],
        "sky_filters": [{
            "unique_id": "mock-camera", "scale_e_per_s_per_nl": 1e-9,
            "extinction_mag_per_airmass": 0.061, "airmass_term": 0.37,
            "frames": 380, "moonlit_frames": 189, "fitted_at": now
        }],
        "typical_dark_levels": [in_mode(serde_json::json!({
            "rate_e_per_s": 11.0 / 300.0, "targets": 6
        }))],
        "target_highlights": [in_mode(serde_json::json!({
            "target": "test-field", "peak_e_per_s": 1.0,
            "basis": "measured", "frames": 40, "at_least": false
        }))]
    });
    published
        .publish(serde_json::from_value(model).unwrap(), now)
        .await
        .unwrap();

    let mut registry = camera_registry_with_meta(
        Arc::new(MockCamera {
            readout_mode: Some(0),
            ..Default::default()
        }),
        CachedCameraMeta {
            readout_modes: Some(&["Normal"]),
            ..CachedCameraMeta::default()
        },
    );
    registry.cameras[0].config.dark_exposures =
        crate::config::DarkExposures::try_new(&["5m", "8m"].map(str::to_owned)).unwrap();
    let handler = McpHandler::new(
        Arc::new(registry),
        Arc::new(crate::events::EventBus::from_config(&[], None).unwrap()),
        SessionConfig {
            data_directory: data.path().to_string_lossy().to_string(),
        },
        ImageCache::new(64, 4, data.path().to_path_buf(), 0),
        Some(site),
    )
    .with_trains(cam_trains(800.0))
    .with_naming_templates(Some(Arc::new(test_naming_templates())))
    .with_exposure_model(published);
    let goal = serde_json::from_value(serde_json::json!({
        "filter": "", "binning": "1x1", "integration": "6h", "fallback_sub": "5m"
    }))
    .unwrap();
    let target = test_store_target("Test Field", overhead.lst_hours, 0.0, None, vec![goal]);
    let (handler, _store) = with_store_target(handler, target).await;

    let capture = |minutes: u64| {
        let handler = handler.clone();
        async move {
            let params = CaptureParams {
                target: Some("test-field".to_owned()),
                frame_type: Some(rp_vocabulary::FrameType::Light),
                duration: Duration::from_mins(minutes),
                answer_at: AnswerAt::Downloaded,
                ..plain_capture_params()
            };
            let answer = handler.capture_inner(params, None, &Cancel::never()).await;
            success_json(answer.unwrap())
        }
    };
    let next = || async {
        let params = GetNextTargetParams {
            time: None,
            train_id: Some("main".to_owned()),
            current_target: None,
            reacquire: false,
            fallback_exposure: None,
        };
        let answer = ok_json(handler.get_next_target(Parameters(params)).await);
        (
            answer["exposure"]["duration_secs"].as_f64().unwrap(),
            answer["sub"]["chosen_by"].as_str().unwrap().to_owned(),
        )
    };
    let swamped = (300.0, "swamp_target".to_owned());
    let kept = (480.0, "current_sub".to_owned());

    assert_eq!(next().await, swamped);
    capture(5).await;
    handler.image_cache.writing().wait_all().await;
    assert_eq!(next().await, swamped);

    // The camera's writes are held, so the frame of 8 minutes stays
    // without a file or a document.
    let held = handler.frame_writes.order("cam").lock_owned().await;
    let captured = tokio::spawn(capture(8));
    tokio::time::timeout(Duration::from_secs(5), async {
        while handler.image_cache.writing().paths().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the downloaded frame was never entered as being written");
    assert_eq!(next().await, kept);

    drop(held);
    captured.await.unwrap();
    handler.image_cache.writing().wait_all().await;
    assert_eq!(next().await, kept, "once the frame's document is written");
}

#[tokio::test]
async fn a_frame_being_written_counts_toward_the_next_frame_number() {
    let temp = tempfile::tempdir().unwrap();
    let handler = writing_handler(temp.path());
    let file_template = crate::config::naming_template::CompiledTemplate::compile(
        "{target}_{filter}_{binning}_{frame_number}_{exposure_duration}",
    )
    .unwrap();
    let dir = temp.path().join("m31");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("m31_L_1x1_0001_5m_aaaaaaaa.fits"), b"").unwrap();
    let _writing = handler.image_cache.writing().begin(
        "being-written",
        dir.join("m31_L_1x1_0002_5m_bbbbbbbb.fits"),
        taken(),
    );
    let number = super::internals::next_frame_number(
        &file_template,
        &dir,
        &crate::config::naming_template::TemplateFields {
            filter: Some("L".to_owned()),
            binning: Some(rp_targets::Binning { x: 1, y: 1 }),
            exposure_duration: Some(Duration::from_secs(300)),
            ..Default::default()
        },
        handler.image_cache.writing(),
    )
    .await
    .unwrap();
    assert_eq!(number, 3);
}

#[tokio::test]
async fn a_frame_whose_write_ended_counts_once_toward_the_next_frame_number() {
    let temp = tempfile::tempdir().unwrap();
    let handler = writing_handler(temp.path());
    let file_template = crate::config::naming_template::CompiledTemplate::compile(
        "{target}_{filter}_{binning}_{frame_number}_{exposure_duration}",
    )
    .unwrap();
    let dir = temp.path().join("m31");
    std::fs::create_dir_all(&dir).unwrap();
    // On disk already, its guard not yet dropped.
    let path = dir.join("m31_L_1x1_0001_5m_aaaaaaaa.fits");
    std::fs::write(&path, b"").unwrap();
    let _writing = handler
        .image_cache
        .writing()
        .begin("written", path, taken());
    let number = super::internals::next_frame_number(
        &file_template,
        &dir,
        &crate::config::naming_template::TemplateFields {
            filter: Some("L".to_owned()),
            binning: Some(rp_targets::Binning { x: 1, y: 1 }),
            exposure_duration: Some(Duration::from_secs(300)),
            ..Default::default()
        },
        handler.image_cache.writing(),
    )
    .await
    .unwrap();
    assert_eq!(number, 2);
}

#[tokio::test]
async fn an_image_tool_reading_a_frame_being_written_by_path_waits_for_its_write() {
    let temp = tempfile::tempdir().unwrap();
    let handler = writing_handler(temp.path());
    // A frame already on disk, copied into place when the write "ends".
    let written = success_json(
        handler
            .capture_inner(plain_capture_params(), None, &Cancel::never())
            .await
            .unwrap(),
    );
    let source = std::path::PathBuf::from(written["image_path"].as_str().unwrap());
    let path = temp.path().join("being-written.fits");
    let writing = handler
        .image_cache
        .writing()
        .begin("being-written", path.clone(), taken());
    let read = {
        let handler = handler.clone();
        let path = path.to_string_lossy().into_owned();
        tokio::spawn(async move {
            handler
                .measure_basic(Parameters(MeasureBasicParams {
                    document_id: None,
                    image_path: Some(path),
                    threshold_sigma: 5.0,
                    min_area: Some(5),
                    max_area: Some(500),
                }))
                .await
        })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !read.is_finished(),
        "the read did not wait for the frame's write"
    );
    std::fs::copy(&source, &path).unwrap();
    drop(writing);
    let result = tokio::time::timeout(Duration::from_secs(5), read)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    success_json(result);
}

#[tokio::test]
async fn a_failed_write_after_a_download_answer_is_reported_and_fails_the_next_capture() {
    // An existing file as the data directory: creating the frame inside
    // it fails on every OS.
    let blocker = tempfile::NamedTempFile::new().unwrap();
    let handler = writing_handler(blocker.path());
    let mut rx = handler.event_bus.subscribe();

    let answer = success_json(
        handler
            .capture_inner(
                capture_answering(AnswerAt::Downloaded),
                None,
                &Cancel::never(),
            )
            .await
            .unwrap(),
    );
    let document_id = answer["document_id"].as_str().unwrap().to_owned();

    let failed = event_named(&mut rx, "exposure_failed").await;
    assert_eq!(failed.payload["document_id"], document_id.as_str());
    assert_eq!(failed.payload["file_path"], answer["image_path"]);
    assert!(
        failed.payload["error"]
            .as_str()
            .unwrap()
            .contains("failed to write FITS file"),
        "unexpected error: {}",
        failed.payload["error"]
    );

    let next = handler
        .capture_inner(plain_capture_params(), None, &Cancel::never())
        .await;
    assert_tool_error(next, &format!("frame {document_id} was not saved"));
}

#[tokio::test]
async fn a_capture_refused_for_an_earlier_frame_exposes_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let handler = writing_handler(temp.path());
    handler
        .frame_writes
        .keep_failure("cam", "frame a was not saved: disk full".to_owned());
    let mut rx = handler.event_bus.subscribe();
    let result = handler
        .capture_inner(plain_capture_params(), None, &Cancel::never())
        .await;
    assert_tool_error(result, "frame a was not saved: disk full");
    assert_no_more_events(&mut rx).await;
    // Reported once: the next capture is taken.
    success_json(
        handler
            .capture_inner(plain_capture_params(), None, &Cancel::never())
            .await
            .unwrap(),
    );
}

#[tokio::test]
async fn a_capture_answering_once_persisted_reports_its_own_failed_write_and_keeps_nothing() {
    let blocker = tempfile::NamedTempFile::new().unwrap();
    let handler = writing_handler(blocker.path());
    let result = handler
        .capture_inner(plain_capture_params(), None, &Cancel::never())
        .await;
    assert_tool_error(result, "failed to write FITS file");
    assert_eq!(handler.frame_writes.take_failure("cam"), None);
}

#[tokio::test]
async fn a_measured_capture_emits_frame_measured_with_what_the_frame_was_taken_as() {
    let temp = tempfile::tempdir().unwrap();
    let handler = writing_handler(temp.path());
    let mut rx = handler.event_bus.subscribe();
    let params = CaptureParams {
        measure: Some(super::frame_writes::MeasurePolicy {
            min_area: 5,
            max_area: 500,
            threshold_sigma: 5.0,
        }),
        ..plain_capture_params()
    };
    let answer = success_json(
        handler
            .capture_inner(params, None, &Cancel::never())
            .await
            .unwrap(),
    );
    let measured = event_named(&mut rx, "frame_measured").await;
    assert_eq!(measured.payload["document_id"], answer["document_id"]);
    assert_eq!(measured.payload["file_path"], answer["image_path"]);
    assert_eq!(measured.payload["train_id"], serde_json::Value::Null);
    assert_eq!(measured.payload["frame_type"], serde_json::Value::Null);
    assert_eq!(
        measured.payload["frame"],
        serde_json::json!({
            "target": null,
            "filter": null,
            "binning": "1x1",
            "readout_mode": null,
            "duration": "100ms",
            "focuser_position": null,
        })
    );
    assert_eq!(measured.payload["error"], serde_json::Value::Null);
    assert!(measured.payload["pixel_count"].as_u64().unwrap() > 0);
    // The result is recorded with the frame, as measure_basic records it.
    let resolved = handler
        .image_cache
        .resolve_document(answer["document_id"].as_str().unwrap())
        .await
        .unwrap();
    assert!(resolved.document.sections.contains_key("image_analysis"));
}

#[tokio::test]
async fn a_frame_written_while_its_camera_measures_another_is_not_measured() {
    let temp = tempfile::tempdir().unwrap();
    let handler = writing_handler(temp.path());
    let busy = handler.frame_writes.start_measuring("cam").unwrap();
    let mut rx = handler.event_bus.subscribe();
    let params = CaptureParams {
        measure: Some(super::frame_writes::MeasurePolicy {
            min_area: 5,
            max_area: 500,
            threshold_sigma: 5.0,
        }),
        ..plain_capture_params()
    };
    // Answering once persisted, the lane has been asked by the time the
    // call answers.
    success_json(
        handler
            .capture_inner(params, None, &Cancel::never())
            .await
            .unwrap(),
    );
    drop(busy);
    event_named(&mut rx, "exposure_complete").await;
    assert_no_more_events(&mut rx).await;
}

/// Whether `take`, a take of a camera's lane, finds it free within 5 s.
/// A test that holds the bus's emits polls this for the task stopped at
/// its emit: a lane freed before the emit frees, and one dropped after
/// it never does while the emit waits.
async fn the_lane_frees(take: impl Fn() -> bool) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if take() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    false
}

/// `frame_measured` goes out with the camera's measurement lane already
/// free, so the first frame the camera writes after it is measured. With
/// the bus's emits held, the measuring task stops at its emit, and the
/// lane is free by then.
///
/// The measurement runs on a task of its own once the capture answers,
/// so it can finish before the test holds the emits, which leaves
/// nothing to judge: such an attempt is taken again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[expect(
    clippy::await_holding_lock,
    reason = "the held lock is the bus's, held on purpose so the measuring task waits at its emit while the test reads the lane"
)]
async fn the_measurement_lane_is_free_before_frame_measured_goes_out() {
    let temp = tempfile::tempdir().unwrap();
    let handler = writing_handler(temp.path());
    let writes = Arc::clone(&handler.frame_writes);
    let mut rx = handler.event_bus.subscribe();
    for _ in 0..20 {
        let params = CaptureParams {
            measure: Some(super::frame_writes::MeasurePolicy {
                min_area: 5,
                max_area: 500,
                threshold_sigma: 5.0,
            }),
            ..plain_capture_params()
        };
        success_json(
            handler
                .capture_inner(params, None, &Cancel::never())
                .await
                .unwrap(),
        );
        let emits = handler.event_bus.hold_emits();
        let mut measured_already = false;
        while let Ok(event) = rx.try_recv() {
            measured_already |= event.event == "frame_measured";
        }
        if measured_already {
            continue;
        }
        let free = the_lane_frees(|| writes.start_measuring("cam").is_some()).await;
        drop(emits);
        assert!(
            free,
            "the measurement lane was still taken at frame_measured's emit"
        );
        event_named(&mut rx, "frame_measured").await;
        return;
    }
    panic!("every measurement went out before the test could hold the bus's emits");
}

/// A handler that writes frames under `data_directory` and solves them
/// through a mock plate solver `configure` sets up.
fn solving_handler(
    data_directory: &std::path::Path,
    configure: impl FnOnce(&mut MockPlateSolveClient),
) -> McpHandler {
    let mut mock = MockPlateSolveClient::new();
    configure(&mut mock);
    let client: Arc<dyn rp_plate_solver::PlateSolveClient> = Arc::new(mock);
    writing_handler(data_directory).with_plate_solver(Some(client), None)
}

/// Capture one plain frame, answered once persisted, and return its
/// `document_id`, `image_path` and what it was taken as.
async fn written_frame(handler: &McpHandler) -> (String, String, super::frame_writes::FrameKey) {
    let answer = success_json(
        handler
            .capture_inner(plain_capture_params(), None, &Cancel::never())
            .await
            .unwrap(),
    );
    let document_id = answer["document_id"].as_str().unwrap().to_owned();
    let image_path = answer["image_path"].as_str().unwrap().to_owned();
    let document = handler
        .image_cache
        .resolve_document(&document_id)
        .await
        .unwrap()
        .document;
    (
        document_id,
        image_path,
        super::frame_writes::FrameKey::of(&document),
    )
}

#[tokio::test]
async fn a_frame_solved_in_its_lane_reports_on_frame_solved_and_notes_it_with_the_frame() {
    let temp = tempfile::tempdir().unwrap();
    let handler = solving_handler(temp.path(), |mock| {
        mock.expect_solve().times(1).returning(|_| Ok(ok_outcome()));
    });
    let (document_id, image_path, key) = written_frame(&handler).await;
    let mut rx = handler.event_bus.subscribe();

    let (tell, told) = tokio::sync::oneshot::channel();
    handler.start_solving(
        "cam",
        None,
        WrittenFrame {
            document_id: &document_id,
            image_path: &image_path,
            key: &key,
        },
        Some(tell),
        None,
    );

    let solved = event_named(&mut rx, "frame_solved").await;
    told.await.expect("a solution is told of");
    assert_eq!(
        solved.payload,
        serde_json::json!({
            "document_id": document_id,
            "file_path": image_path,
            "train_id": null,
            "frame_type": null,
            "frame": serde_json::to_value(&key).unwrap(),
            "ra_center": 10.6848,
            "dec_center": 41.269,
            "pixel_scale_arcsec": 1.05,
            "rotation_deg": 12.3,
            // An untyped frame records no target to measure from.
            "offset_arcsec": null,
            "error": null,
        })
    );
    assert!(
        solved.operation_id.is_none(),
        "frame_solved is a point event"
    );
    let sections = handler
        .image_cache
        .resolve_document(&document_id)
        .await
        .unwrap()
        .document
        .sections;
    assert_eq!(
        sections["frame_solve"],
        serde_json::json!({ "offset_arcsec": null })
    );
    assert!(
        sections.contains_key("wcs"),
        "the solve writes the wcs section"
    );
    assert_no_more_events(&mut rx).await;
}

/// The fixture camera has 3.76 µm pixels on a 530 mm train. At the
/// target (0°, 0°), the two residuals are in arcseconds along RA and Dec.
async fn solve_light_frame(
    outcome: SolveOutcome,
    bin: u8,
) -> (serde_json::Value, ExposureDocument) {
    let (handler, _dir) =
        mosaic_capture_handler(Arc::new(MockCamera::default()), field_as(None)).await;
    let mut solver = MockPlateSolveClient::new();
    solver
        .expect_solve()
        .once()
        .return_once(move |_| Ok(outcome));
    let handler = handler.with_plate_solver(Some(Arc::new(solver)), None);
    let mut rx = handler.event_bus.subscribe();
    let answer = handler
        .capture_inner(
            CaptureParams {
                solve: true,
                binning: Some(rp_vocabulary::Binning { x: bin, y: bin }),
                ..light_capture("test-field")
            },
            None,
            &Cancel::never(),
        )
        .await;
    ok_json(answer);
    let event = event_named(&mut rx, "frame_solved").await;
    let sidecar =
        std::path::Path::new(event.payload["file_path"].as_str().unwrap()).with_extension("json");
    let document = serde_json::from_slice(&std::fs::read(sidecar).unwrap()).unwrap();
    (event.payload, document)
}

/// A right solution for the fixture frame: 0.1 % off its 1.4633 arcsec
/// per pixel, and 8.5 arcsec from the target.
fn solution_on_scale() -> SolveOutcome {
    SolveOutcome {
        ra_center: 8.2 / 3600.0,
        dec_center: 2.3 / 3600.0,
        pixel_scale_arcsec: 1.4648,
        rotation_deg: -171.661,
        ..ok_outcome()
    }
}

#[tokio::test]
async fn a_solution_on_the_frames_pixel_scale_keeps_its_offset_and_wcs() {
    let (event, doc) = solve_light_frame(solution_on_scale(), 1).await;
    assert!(event["error"].is_null(), "{event}");
    assert!((event["offset_arcsec"].as_f64().unwrap() - 8.5).abs() < 0.1);
    assert_eq!(
        doc.sections["frame_solve"]["offset_arcsec"],
        event["offset_arcsec"]
    );
    assert_eq!(doc.sections["wcs"]["pixel_scale_arcsec"], 1.4648);
}

#[tokio::test]
async fn a_binned_frame_solves_at_the_binned_pixel_scale() {
    let mut solution = solution_on_scale();
    solution.pixel_scale_arcsec *= 2.0;
    let (event, _) = solve_light_frame(solution, 2).await;
    assert!(event["error"].is_null(), "{event}");
}

/// A match to the wrong stars: 5.2 % off the fixture frame's pixel
/// scale, and 205 arcsec from the target.
fn solution_off_scale() -> SolveOutcome {
    SolveOutcome {
        ra_center: 360.0 - 150.2 / 3600.0,
        dec_center: -140.1 / 3600.0,
        pixel_scale_arcsec: 1.3869,
        rotation_deg: -169.358,
        ..ok_outcome()
    }
}

#[tokio::test]
async fn a_solution_off_the_frames_pixel_scale_reports_an_error_without_an_offset_or_wcs() {
    let (event, doc) = solve_light_frame(solution_off_scale(), 1).await;
    assert!(event["offset_arcsec"].is_null(), "{event}");
    let error = event["error"].as_str().unwrap();
    assert_eq!(
        error,
        "plate_solve: solve_failed: solved pixel scale 1.3869 arcsec/pixel is 5.2 % off the \
         1.4633 the train's focal_length_mm (530) gives; a true solution stays within 2 %, and \
         this one would mean focal_length_mm 559.2"
    );
    assert_eq!(
        doc.sections["frame_solve"],
        serde_json::json!({ "error": error })
    );
    assert!(!doc.sections.contains_key("wcs"));
}

/// The fixture rig with one unsolved light frame taken, its solver
/// answering every solve with a solution off the frame's pixel scale.
async fn a_light_frame_and_a_solver_off_its_scale() -> (McpHandler, String, tempfile::TempDir) {
    let (handler, dir) =
        mosaic_capture_handler(Arc::new(MockCamera::default()), field_as(None)).await;
    let mut solver = MockPlateSolveClient::new();
    solver
        .expect_solve()
        .returning(|_| Ok(solution_off_scale()));
    let handler = handler.with_plate_solver(Some(Arc::new(solver)), None);
    let frame = capture_light(&handler, "test-field").await;
    let document_id = frame["document_id"].as_str().unwrap().to_string();
    (handler, document_id, dir)
}

fn solve_of(document_id: &str, fov_hint_deg: Option<f64>) -> Parameters<PlateSolveParams> {
    Parameters(PlateSolveParams {
        document_id: Some(document_id.to_string()),
        image_path: None,
        pointing_hint: None,
        blind: None,
        fov_hint_deg,
        search_radius_deg: None,
        timeout: None,
    })
}

#[tokio::test]
async fn plate_solve_refuses_a_solution_off_the_frames_pixel_scale() {
    let (handler, document_id, _dir) = a_light_frame_and_a_solver_off_its_scale().await;
    let result = handler.plate_solve(solve_of(&document_id, None)).await;
    assert_tool_error(
        result,
        "plate_solve: solve_failed: solved pixel scale 1.3869",
    );
    let document = handler
        .image_cache
        .resolve_document(&document_id)
        .await
        .unwrap()
        .document;
    assert!(!document.sections.contains_key("wcs"));
}

#[tokio::test]
async fn a_call_that_passes_its_own_field_of_view_is_not_held_to_the_frames_pixel_scale() {
    let (handler, document_id, _dir) = a_light_frame_and_a_solver_off_its_scale().await;
    let solved = ok_json(handler.plate_solve(solve_of(&document_id, Some(2.5))).await);
    assert_eq!(solved["pixel_scale_arcsec"], 1.3869);
    let document = handler
        .image_cache
        .resolve_document(&document_id)
        .await
        .unwrap()
        .document;
    assert_eq!(document.sections["wcs"]["pixel_scale_arcsec"], 1.3869);
}

#[tokio::test]
async fn a_frame_that_does_not_solve_reports_the_error_and_notes_it_with_the_frame() {
    let temp = tempfile::tempdir().unwrap();
    let handler = solving_handler(temp.path(), |mock| {
        mock.expect_solve().times(1).returning(|_| {
            Err(SolveError::Wrapper {
                code: "solve_failed".to_string(),
                message: "no stars matched".to_string(),
                details: serde_json::Value::Null,
            })
        });
    });
    let (document_id, image_path, key) = written_frame(&handler).await;
    let mut rx = handler.event_bus.subscribe();

    let (tell, told) = tokio::sync::oneshot::channel();
    handler.start_solving(
        "cam",
        None,
        WrittenFrame {
            document_id: &document_id,
            image_path: &image_path,
            key: &key,
        },
        Some(tell),
        None,
    );

    let solved = event_named(&mut rx, "frame_solved").await;
    told.await.expect_err("there is no solution to tell of");
    let error = solved.payload["error"].as_str().unwrap();
    assert!(error.contains("solve_failed"), "{error}");
    for field in [
        "ra_center",
        "dec_center",
        "pixel_scale_arcsec",
        "rotation_deg",
        "offset_arcsec",
    ] {
        assert_eq!(solved.payload[field], serde_json::Value::Null, "{field}");
    }
    let document = handler
        .image_cache
        .resolve_document(&document_id)
        .await
        .unwrap()
        .document;
    assert_eq!(
        document.sections["frame_solve"]["error"],
        serde_json::json!(error)
    );
    assert!(!document.sections.contains_key("wcs"));
    let document = serde_json::to_value(&document).unwrap();
    assert_eq!(
        crate::planner::frame_records::solved(&document),
        Some(false)
    );
}

#[tokio::test]
async fn a_frame_written_while_its_camera_solves_another_is_not_solved() {
    let temp = tempfile::tempdir().unwrap();
    let handler = solving_handler(temp.path(), |mock| {
        mock.expect_solve().never();
    });
    let (document_id, image_path, key) = written_frame(&handler).await;
    let _busy = handler.frame_writes.start_solving("cam").unwrap();
    let mut rx = handler.event_bus.subscribe();

    handler.start_solving(
        "cam",
        None,
        WrittenFrame {
            document_id: &document_id,
            image_path: &image_path,
            key: &key,
        },
        None,
        None,
    );

    assert_no_more_events(&mut rx).await;
    let sections = handler
        .image_cache
        .resolve_document(&document_id)
        .await
        .unwrap()
        .document
        .sections;
    assert!(!sections.contains_key("frame_solve"));
}

/// `frame_solved` goes out with the camera's solve lane already free, as
/// `frame_measured` does with the measurement lane. The emits are held
/// before the solve starts, so the solving task always stops at its emit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[expect(
    clippy::await_holding_lock,
    reason = "the held lock is the bus's, held on purpose so the solving task waits at its emit while the test reads the lane"
)]
async fn the_solve_lane_is_free_before_frame_solved_goes_out() {
    let temp = tempfile::tempdir().unwrap();
    let handler = solving_handler(temp.path(), |mock| {
        mock.expect_solve().times(1).returning(|_| Ok(ok_outcome()));
    });
    let (document_id, image_path, key) = written_frame(&handler).await;
    let writes = Arc::clone(&handler.frame_writes);
    let mut rx = handler.event_bus.subscribe();
    let emits = handler.event_bus.hold_emits();

    handler.start_solving(
        "cam",
        None,
        WrittenFrame {
            document_id: &document_id,
            image_path: &image_path,
            key: &key,
        },
        None,
        None,
    );

    let free = the_lane_frees(|| writes.start_solving("cam").is_some()).await;
    drop(emits);
    assert!(
        free,
        "the solve lane was still taken at frame_solved's emit"
    );
    event_named(&mut rx, "frame_solved").await;
}

// -----------------------------------------------------------------------
// capture — caches I32 variant when max_adu > u16::MAX
// -----------------------------------------------------------------------

#[tokio::test]
async fn test_capture_caches_i32_when_max_adu_above_u16_max() {
    // Drives the scientific-camera (I32) cache-insert branch in
    // `capture` — exercised by no other test, since OmniSim and the
    // default MockCamera both report max_adu ≤ 65535. Pins the
    // capture invariant: a successful capture leaves the embedded
    // document accessible through the cache entry (the single source
    // of truth) with the matching `max_adu`.
    let cam = MockCamera {
        max_adu_value: std::sync::atomic::AtomicU32::new(1 << 20),
        ..Default::default()
    };
    let registry = camera_registry(Arc::new(cam));
    let temp = tempfile::tempdir().unwrap();
    let cache = ImageCache::new(64, 4, std::path::PathBuf::from("/nonexistent"), 0);
    let handler = McpHandler::new(
        Arc::new(registry),
        Arc::new(crate::events::EventBus::from_config(&[], None).unwrap()),
        SessionConfig {
            data_directory: temp.path().to_string_lossy().to_string(),
        },
        cache.clone(),
        None,
    );
    let result = handler
        .capture_inner(
            CaptureParams {
                gain: None,
                offset: None,
                readout_mode: None,
                binning: None,
                target: None,
                frame_type: None,
                light_source: None,
                camera_id: Some("cam".into()),
                train_id: None,
                duration: Duration::from_millis(100),
                lease_id: None,
                answer_at: AnswerAt::default(),
                measure: None,
                solve: false,
            },
            None,
            &Cancel::never(),
        )
        .await
        .unwrap();
    assert!(!result.is_error.unwrap_or(false));
    let text = result
        .content
        .first()
        .and_then(|c| c.as_text())
        .map(|tc| tc.text.clone())
        .unwrap();
    let json: serde_json::Value = serde_json::from_str(&text).unwrap();
    let doc_id = json["document_id"].as_str().unwrap();
    let cached = cache.get(doc_id).expect("expected cache entry");
    assert_eq!(cached.max_adu, 1 << 20);
    assert!(
        matches!(cached.pixels, CachedPixels::I32(_)),
        "expected I32 variant for max_adu > u16::MAX"
    );
    let doc = cache
        .resolve_document(doc_id)
        .await
        .expect("expected cache entry to carry the document")
        .document;
    assert_eq!(doc.max_adu, Some(1 << 20));
}

// -----------------------------------------------------------------------
// capture — the Alpaca array is transposed into FITS / cache order
// -----------------------------------------------------------------------

/// Build a capture handler over `cam` (a 16-bit `max_adu` unless the
/// test sets another) and a fresh data directory; returns the handler,
/// its cache, and the tempdir keeping the directory alive.
fn u16_capture_handler(
    cam: impl Into<Arc<MockCamera>>,
) -> (McpHandler, ImageCache, tempfile::TempDir) {
    let cam: Arc<MockCamera> = cam.into();
    let registry = camera_registry(cam);
    let temp = tempfile::tempdir().unwrap();
    let cache = ImageCache::new(64, 4, std::path::PathBuf::from("/nonexistent"), 0);
    let handler = McpHandler::new(
        Arc::new(registry),
        Arc::new(crate::events::EventBus::from_config(&[], None).unwrap()),
        SessionConfig {
            data_directory: temp.path().to_string_lossy().to_string(),
        },
        cache.clone(),
        None,
    );
    (handler, cache, temp)
}

fn plain_capture_params() -> CaptureParams {
    CaptureParams {
        gain: None,
        offset: None,
        readout_mode: None,
        binning: None,
        target: None,
        frame_type: None,
        light_source: None,
        camera_id: Some("cam".into()),
        train_id: None,
        duration: Duration::from_millis(100),
        lease_id: None,
        answer_at: AnswerAt::default(),
        measure: None,
        solve: false,
    }
}

/// Alpaca's `image_array` is width-major (`[x][y]`); FITS and the
/// cache are row-major. A 3-wide × 2-high frame whose pixel `(x, y)`
/// holds `10·x + y` must land on disk as rows `0 10 20` / `1 11 21`
/// and in the cache as a `(2, 3)` array indexed `[[y, x]]`.
#[tokio::test]
async fn test_capture_transposes_the_alpaca_array_into_fits_order() {
    let frame =
        ndarray::Array3::from_shape_fn((3, 2, 1), |(x, y, _)| i32::try_from(x * 10 + y).unwrap());
    let (handler, cache, _temp) = u16_capture_handler(MockCamera {
        frame: Some(frame),
        ..MockCamera::default()
    });
    let result = handler
        .capture_inner(plain_capture_params(), None, &Cancel::never())
        .await
        .unwrap();
    assert!(!result.is_error.unwrap_or(false));
    let text = result
        .content
        .first()
        .and_then(|c| c.as_text())
        .map(|tc| tc.text.clone())
        .unwrap();
    let json: serde_json::Value = serde_json::from_str(&text).unwrap();

    let (pixels, width, height) =
        persistence::read_fits_pixels(json["image_path"].as_str().unwrap()).unwrap();
    assert_eq!((width, height), (3, 2), "NAXIS1 = width, NAXIS2 = height");
    assert_eq!(pixels, vec![0, 10, 20, 1, 11, 21], "row-major on disk");

    let cached = cache
        .get(json["document_id"].as_str().unwrap())
        .expect("cache entry");
    assert_eq!((cached.width, cached.height), (3, 2));
    let CachedPixels::U16(arr) = &cached.pixels else {
        panic!("expected the u16 variant");
    };
    assert_eq!(arr.dim(), (2, 3), "(height, width)");
    assert_eq!(arr[[1, 2]], 21, "y=1, x=2");
    assert_eq!(arr[[0, 1]], 10, "y=0, x=1");
}

/// A rank-3 (colour) `image_array` is refused outright: one plane
/// written as the whole frame would silently lose the other two.
#[tokio::test]
async fn test_capture_rejects_a_colour_image_array() {
    let (handler, cache, _temp) = u16_capture_handler(MockCamera {
        frame: Some(ndarray::Array3::<i32>::zeros((2, 2, 3))),
        ..MockCamera::default()
    });
    let result = handler
        .capture_inner(plain_capture_params(), None, &Cancel::never())
        .await;
    assert_tool_error(result, "3 colour planes");
    assert!(
        cache.is_empty(),
        "nothing must be cached for a refused frame"
    );
}

// -----------------------------------------------------------------------
// capture — filename uses 8-char UUID suffix
// -----------------------------------------------------------------------

#[tokio::test]
async fn test_capture_filename_uses_uuid8_suffix() {
    // Pins the on-disk reverse-lookup contract: the FITS basename matches
    // the first 8 hex chars of the document_id, the suffix the disk
    // fallback of rp.md § Document Resolution looks for.
    let cam = MockCamera::default();
    let temp = tempfile::tempdir().unwrap();
    let cache = ImageCache::new(64, 4, std::path::PathBuf::from("/nonexistent"), 0);
    let handler = McpHandler::new(
        Arc::new(camera_registry(Arc::new(cam))),
        Arc::new(crate::events::EventBus::from_config(&[], None).unwrap()),
        SessionConfig {
            data_directory: temp.path().to_string_lossy().to_string(),
        },
        cache,
        None,
    );
    let result = handler
        .capture_inner(
            CaptureParams {
                gain: None,
                offset: None,
                readout_mode: None,
                binning: None,
                target: None,
                frame_type: None,
                light_source: None,
                camera_id: Some("cam".into()),
                train_id: None,
                duration: Duration::from_millis(100),
                lease_id: None,
                answer_at: AnswerAt::default(),
                measure: None,
                solve: false,
            },
            None,
            &Cancel::never(),
        )
        .await
        .unwrap();
    let text = result
        .content
        .first()
        .and_then(|c| c.as_text())
        .map(|tc| tc.text.clone())
        .unwrap();
    let json: serde_json::Value = serde_json::from_str(&text).unwrap();
    let doc_id = json["document_id"].as_str().unwrap().to_string();
    let image_path = json["image_path"].as_str().unwrap().to_string();
    let basename = std::path::Path::new(&image_path)
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert_eq!(
        basename,
        format!("{}.fits", &doc_id[..8]),
        "FITS basename must equal first 8 hex chars of document_id + .fits"
    );
    assert!(
        std::path::Path::new(&image_path).exists(),
        "FITS file should exist at the reported path"
    );
}

// -----------------------------------------------------------------------
// capture — {sensor_temp} in a templated filename
// -----------------------------------------------------------------------

/// One `Dark` through camera "cam" under the documented naming pattern,
/// which names `{sensor_temp}`. The directory is returned beside the
/// outcome so the frame outlives the call.
async fn templated_dark(
    cam: MockCamera,
) -> (
    std::result::Result<(String, String), String>,
    tempfile::TempDir,
) {
    let tmp = tempfile::tempdir().unwrap();
    let handler = McpHandler::new(
        Arc::new(camera_registry(Arc::new(cam))),
        Arc::new(crate::events::EventBus::from_config(&[], None).unwrap()),
        SessionConfig {
            data_directory: tmp.path().to_string_lossy().to_string(),
        },
        ImageCache::new(64, 4, std::path::PathBuf::from("/nonexistent"), 0),
        Some(test_site()),
    )
    .with_naming_templates(Some(Arc::new(test_naming_templates())));
    let request = CaptureRequest {
        frame_type: Some(rp_vocabulary::FrameType::Dark),
        ..capture_request("cam", 1)
    };
    let outcome = handler.do_capture(request, None, &Cancel::never()).await;
    (outcome, tmp)
}

#[tokio::test]
async fn a_camera_with_no_temperature_sensor_files_its_frame_with_sensor_temp_na() {
    let (outcome, _tmp) = templated_dark(MockCamera::default()).await;
    let (image_path, document_id) = outcome.unwrap();

    let file_name = std::path::Path::new(&image_path)
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert_eq!(
        file_name,
        format!(
            "dark_NA_1x1_0001_100ms_fpos_0_NA_{}.fits",
            &document_id[..8]
        )
    );
    let sidecar = persistence::ExposureDocument::sidecar_path_for(&image_path).unwrap();
    let doc = persistence::ExposureDocument::read_sidecar_sync(&sidecar).unwrap();
    assert_eq!(doc.sensor_temperature_c, None);
}

#[tokio::test]
async fn a_camera_with_a_temperature_sensor_files_its_frame_with_the_whole_degree_reading() {
    let cam = MockCamera {
        ccd_temperature: Some(-9.6),
        ..Default::default()
    };
    let (outcome, _tmp) = templated_dark(cam).await;
    let (image_path, document_id) = outcome.unwrap();

    assert!(
        image_path.ends_with(&format!("_fpos_0_-10C_{}.fits", &document_id[..8])),
        "{image_path}"
    );
    let sidecar = persistence::ExposureDocument::sidecar_path_for(&image_path).unwrap();
    let doc = persistence::ExposureDocument::read_sidecar_sync(&sidecar).unwrap();
    assert_eq!(doc.sensor_temperature_c, Some(-9.6));
}

/// Asserts a [`templated_dark`] frame was filed with `{sensor_temp}` as
/// `NA` and its document carries no temperature.
fn assert_filed_without_a_temperature(outcome: std::result::Result<(String, String), String>) {
    let (image_path, document_id) = outcome.unwrap();
    assert!(
        image_path.ends_with(&format!("_fpos_0_NA_{}.fits", &document_id[..8])),
        "{image_path}"
    );
    let sidecar = persistence::ExposureDocument::sidecar_path_for(&image_path).unwrap();
    let doc = persistence::ExposureDocument::read_sidecar_sync(&sidecar).unwrap();
    assert_eq!(doc.sensor_temperature_c, None);
}

#[tokio::test]
async fn a_failed_temperature_read_files_the_frame_with_sensor_temp_na() {
    let cam = MockCamera {
        fail_ccd_temperature: true,
        ..Default::default()
    };
    let (outcome, _tmp) = templated_dark(cam).await;

    assert_filed_without_a_temperature(outcome);
}

#[tokio::test(start_paused = true)]
async fn a_temperature_read_past_the_read_bound_files_the_frame_with_sensor_temp_na() {
    let cam = MockCamera {
        ccd_temperature: Some(-9.6),
        ccd_temperature_delay: Duration::from_mins(1),
        ..Default::default()
    };
    let started = tokio::time::Instant::now();
    let (outcome, _tmp) = templated_dark(cam).await;

    let elapsed = started.elapsed();
    assert!(
        elapsed <= Duration::from_secs(4),
        "the capture must give the read up at its 3 s bound, not wait it out: {elapsed:?}"
    );
    assert_filed_without_a_temperature(outcome);
}

/// Readings a driver can answer as a success that no sensor can have:
/// not a number, infinite, or the −5005.8 °C a wedged QHY178M's SDK
/// reported (qhy-camera.md K2).
const TEMPERATURES_NO_SENSOR_CAN_HAVE: [f64; 4] =
    [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -5005.8];

#[tokio::test]
async fn a_temperature_no_sensor_can_have_files_the_frame_with_sensor_temp_na() {
    for reading in TEMPERATURES_NO_SENSOR_CAN_HAVE {
        let cam = MockCamera {
            ccd_temperature: Some(reading),
            ..Default::default()
        };
        let (outcome, _tmp) = templated_dark(cam).await;

        assert_filed_without_a_temperature(outcome);
    }
}

#[tokio::test]
async fn capture_omits_a_temperature_no_sensor_can_have_from_its_sidecar_and_header() {
    for reading in TEMPERATURES_NO_SENSOR_CAN_HAVE {
        let cam = MockCamera {
            ccd_temperature: Some(reading),
            ..Default::default()
        };
        let temp = tempfile::tempdir().unwrap();
        let doc = capture_into(
            temp.path(),
            camera_registry(Arc::new(cam)),
            crate::equipment::trains::TrainModel::default(),
        )
        .await;

        // Absent, not `null`: read the sidecar as written.
        let sidecar = persistence::ExposureDocument::sidecar_path_for(&doc.file_path).unwrap();
        let json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(sidecar).unwrap()).unwrap();
        assert_eq!(json.get("sensor_temperature_c"), None, "{reading}");
        assert_eq!(
            fits_header_card(&doc.file_path, "CCD-TEMP"),
            None,
            "{reading}"
        );
    }
}

// -----------------------------------------------------------------------
// Train addressing — capture / set_filter / center_on_target
// -----------------------------------------------------------------------

/// One imaging train `main` = [fw, cam] plus `two-wheels` =
/// [fw-a, fw-b, cam2] for the several-wheels ambiguity case.
fn wheel_trains() -> crate::equipment::trains::TrainModel {
    let equipment: crate::config::EquipmentConfig = serde_json::from_value(serde_json::json!({
        "cameras": [
            {"id": "cam", "alpaca_url": "http://localhost:1"},
            {"id": "cam2", "alpaca_url": "http://localhost:1"}
        ],
        "filter_wheels": [
            {"id": "fw", "alpaca_url": "http://localhost:1", "filters": ["Lum"]},
            {"id": "fw-a", "alpaca_url": "http://localhost:1", "filters": ["Lum"]},
            {"id": "fw-b", "alpaca_url": "http://localhost:1", "filters": ["Lum"]}
        ],
        "optical_trains": [
            {"id": "main", "devices": ["fw", "cam"]},
            {"id": "two-wheels", "devices": ["fw-a", "fw-b", "cam2"]}
        ]
    }))
    .unwrap();
    crate::equipment::trains::TrainModel::try_from_equipment(&equipment).unwrap()
}

/// A wheel that takes ten seconds to report its position, in train
/// `main` with camera `cam`; `templated` configures the documented
/// naming pattern, so typed frames name their files from the filter.
fn slow_wheel_handler(templated: bool) -> McpHandler {
    let fw = MockFilterWheel {
        position_delay: Duration::from_secs(10),
        ..Default::default()
    };
    let handler = test_handler(filter_wheel_registry(Arc::new(fw))).with_trains(wheel_trains());
    if templated {
        handler.with_naming_templates(Some(Arc::new(test_naming_templates())))
    } else {
        handler
    }
}

#[tokio::test(start_paused = true)]
async fn an_untemplated_capture_gives_up_on_a_slow_wheel() {
    let err = slow_wheel_handler(false)
        .capture_filter(
            "cam",
            Some(rp_vocabulary::FrameType::Light),
            super::internals::auxiliary_read_deadline(),
        )
        .await
        .unwrap_err();
    assert!(err.contains("no answer within 3s"), "{err}");
}

#[tokio::test(start_paused = true)]
async fn a_templated_capture_waits_a_slow_wheel_out() {
    let read = slow_wheel_handler(true)
        .capture_filter(
            "cam",
            Some(rp_vocabulary::FrameType::Light),
            super::internals::auxiliary_read_deadline(),
        )
        .await
        .unwrap();
    assert_eq!(
        read,
        Some(super::internals::FilterInBeam {
            name: "Lum".to_string(),
            position: 0,
            wavelength_nm: None,
            wheel_name: Some("ZWO EFW".to_string()),
        })
    );
}

#[tokio::test(start_paused = true)]
async fn an_untyped_capture_names_no_file_so_bounds_the_wheel() {
    let err = slow_wheel_handler(true)
        .capture_filter("cam", None, super::internals::auxiliary_read_deadline())
        .await
        .unwrap_err();
    assert!(err.contains("no answer within 3s"), "{err}");
}

#[tokio::test(start_paused = true)]
async fn a_dark_reads_no_filter_however_slow_the_wheel() {
    for templated in [false, true] {
        let read = slow_wheel_handler(templated)
            .capture_filter(
                "cam",
                Some(rp_vocabulary::FrameType::Dark),
                super::internals::auxiliary_read_deadline(),
            )
            .await
            .unwrap();
        assert_eq!(read, None, "templated: {templated}");
    }
}

async fn pointing_of(mount: MockTelescope) -> Option<persistence::MountPointing> {
    super::internals::read_mount(Arc::new(mount)).await.pointing
}

#[tokio::test]
async fn a_still_mount_reports_its_pier_side_and_tracking() {
    let reading = super::internals::read_mount(Arc::new(MockTelescope {
        side_of_pier_value: Some(ascom_alpaca::api::telescope::PierSide::West),
        tracking_value: false,
        ..Default::default()
    }))
    .await;
    assert_eq!(reading.pier_side, Some(persistence::PierSide::West));
    assert_eq!(reading.tracking, Some(false));
}

#[tokio::test]
async fn an_unknown_pier_side_is_left_out_and_the_rest_kept() {
    let reading = super::internals::read_mount(Arc::new(MockTelescope {
        side_of_pier_value: Some(ascom_alpaca::api::telescope::PierSide::Unknown),
        ra_value: 5.5,
        ..Default::default()
    }))
    .await;
    assert_eq!(reading.pier_side, None);
    assert_eq!(reading.tracking, Some(true));
    assert_eq!(reading.pointing.unwrap().ra_hours, 5.5);
}

#[tokio::test]
async fn a_failed_tracking_read_costs_only_tracking() {
    let reading = super::internals::read_mount(Arc::new(MockTelescope {
        fail_tracking: true,
        side_of_pier_value: Some(ascom_alpaca::api::telescope::PierSide::East),
        ..Default::default()
    }))
    .await;
    assert_eq!(reading.tracking, None);
    assert_eq!(reading.pier_side, Some(persistence::PierSide::East));
    assert!(reading.pointing.is_some());
}

#[tokio::test]
async fn a_slewing_mount_reports_no_pier_side_tracking_altitude_or_azimuth() {
    let reading = super::internals::read_mount(Arc::new(MockTelescope {
        stuck_slewing: true,
        side_of_pier_value: Some(ascom_alpaca::api::telescope::PierSide::East),
        altitude_value: Some(38.9),
        azimuth_value: Some(180.0),
        ..Default::default()
    }))
    .await;
    assert_eq!(reading, super::internals::MountReading::default());
}

#[tokio::test]
async fn a_still_mount_reports_its_altitude_and_azimuth() {
    let reading = super::internals::read_mount(Arc::new(MockTelescope {
        altitude_value: Some(62.4),
        azimuth_value: Some(141.7),
        ..Default::default()
    }))
    .await;
    assert_eq!(reading.altitude_degrees, Some(62.4));
    assert_eq!(reading.azimuth_degrees, Some(141.7));
}

#[tokio::test]
async fn an_unreadable_or_non_finite_altitude_or_azimuth_costs_only_itself() {
    let reading = super::internals::read_mount(Arc::new(MockTelescope {
        altitude_value: Some(f64::NAN),
        azimuth_value: None,
        side_of_pier_value: Some(ascom_alpaca::api::telescope::PierSide::East),
        ..Default::default()
    }))
    .await;
    assert_eq!(reading.altitude_degrees, None);
    assert_eq!(reading.azimuth_degrees, None);
    assert_eq!(reading.pier_side, Some(persistence::PierSide::East));
    assert!(reading.pointing.is_some());
}

#[tokio::test]
async fn a_still_mount_reports_its_pointing() {
    let pointing = pointing_of(MockTelescope {
        ra_value: 5.5,
        dec_value: -12.25,
        ..Default::default()
    })
    .await
    .unwrap();
    assert_eq!(pointing.ra_hours, 5.5);
    assert_eq!(pointing.dec_degrees, -12.25);
}

#[tokio::test]
async fn a_mount_that_cannot_slew_counts_as_still() {
    let pointing = pointing_of(MockTelescope {
        slewing_not_implemented: true,
        ra_value: 5.5,
        ..Default::default()
    })
    .await
    .unwrap();
    assert_eq!(pointing.ra_hours, 5.5);
}

#[tokio::test]
async fn a_slewing_mount_reports_no_pointing() {
    let pointing = pointing_of(MockTelescope {
        stuck_slewing: true,
        ..Default::default()
    })
    .await;
    assert_eq!(pointing, None);
}

#[tokio::test(start_paused = true)]
async fn a_mount_that_cannot_say_whether_it_slews_reports_no_pointing() {
    let pointing = pointing_of(MockTelescope {
        fail_slewing_poll: true,
        ..Default::default()
    })
    .await;
    assert_eq!(pointing, None);
}

#[tokio::test(start_paused = true)]
async fn a_mount_read_that_fails_once_is_retried() {
    let pointing = pointing_of(MockTelescope {
        slewing_transient_errors: 1,
        ra_value: 5.5,
        ..Default::default()
    })
    .await;
    assert_eq!(pointing.unwrap().ra_hours, 5.5);
}

#[tokio::test(start_paused = true)]
async fn a_position_read_that_fails_once_is_retried() {
    let mount = Arc::new(MockTelescope {
        right_ascension_transient_errors: 1,
        ra_value: 5.5,
        ..Default::default()
    });
    let reading = super::internals::read_mount(mount.clone()).await;
    assert_eq!(reading.pointing.unwrap().ra_hours, 5.5);
    assert_eq!(
        mount
            .right_ascension_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        2
    );
}

#[tokio::test(start_paused = true)]
async fn a_mount_read_that_keeps_failing_gives_up_after_three_attempts() {
    let mount = Arc::new(MockTelescope {
        fail_slewing_poll: true,
        ..Default::default()
    });
    let reading = super::internals::read_mount(mount.clone()).await;
    assert_eq!(reading, super::internals::MountReading::default());
    assert_eq!(
        mount
            .slewing_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        3
    );
}

#[tokio::test]
async fn a_slewing_mount_is_not_read_again() {
    let mount = Arc::new(MockTelescope {
        stuck_slewing: true,
        ..Default::default()
    });
    super::internals::read_mount(mount.clone()).await;
    assert_eq!(
        mount
            .slewing_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );
}

#[tokio::test(start_paused = true)]
async fn a_failed_coordinate_read_reports_no_pointing() {
    let pointing = pointing_of(MockTelescope {
        fail_declination: true,
        ..Default::default()
    })
    .await;
    assert_eq!(pointing, None);
}

#[tokio::test]
async fn capture_addressed_by_train_resolves_the_terminal_camera() {
    let handler = test_handler(camera_registry(Arc::new(MockCamera::default())))
        .with_trains(cam_trains(1000.0));
    let result = handler
        .capture_inner(
            CaptureParams {
                gain: None,
                offset: None,
                readout_mode: None,
                binning: None,
                target: None,
                frame_type: None,
                light_source: None,
                camera_id: None,
                train_id: Some("main".into()),
                duration: Duration::from_millis(100),
                lease_id: None,
                answer_at: AnswerAt::default(),
                measure: None,
                solve: false,
            },
            None,
            &Cancel::never(),
        )
        .await
        .unwrap();
    assert!(
        !result.is_error.unwrap_or(false),
        "capture failed: {result:?}"
    );
}

#[tokio::test]
async fn capture_rejects_both_camera_and_train_addressing() {
    let handler = test_handler(camera_registry(Arc::new(MockCamera::default())));
    let result = handler
        .capture_inner(
            CaptureParams {
                gain: None,
                offset: None,
                readout_mode: None,
                binning: None,
                target: None,
                frame_type: None,
                light_source: None,
                camera_id: Some("cam".into()),
                train_id: Some("main".into()),
                duration: Duration::from_millis(100),
                lease_id: None,
                answer_at: AnswerAt::default(),
                measure: None,
                solve: false,
            },
            None,
            &Cancel::never(),
        )
        .await;
    assert_tool_error(
        result,
        "capture: train_id is mutually exclusive with camera_id",
    );
}

#[tokio::test]
async fn capture_with_neither_address_names_both_alternatives() {
    let handler = test_handler(camera_registry(Arc::new(MockCamera::default())));
    let result = handler
        .capture_inner(
            CaptureParams {
                gain: None,
                offset: None,
                readout_mode: None,
                binning: None,
                target: None,
                frame_type: None,
                light_source: None,
                camera_id: None,
                train_id: None,
                duration: Duration::from_millis(100),
                lease_id: None,
                answer_at: AnswerAt::default(),
                measure: None,
                solve: false,
            },
            None,
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "capture: pass exactly one of camera_id or train_id");
}

#[tokio::test]
async fn capture_through_an_unknown_train_is_rejected() {
    let handler = test_handler(camera_registry(Arc::new(MockCamera::default())));
    let result = handler
        .capture_inner(
            CaptureParams {
                gain: None,
                offset: None,
                readout_mode: None,
                binning: None,
                target: None,
                frame_type: None,
                light_source: None,
                camera_id: None,
                train_id: Some("nope".into()),
                duration: Duration::from_millis(100),
                lease_id: None,
                answer_at: AnswerAt::default(),
                measure: None,
                solve: false,
            },
            None,
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "train not found: nope");
}

#[tokio::test]
async fn set_filter_addressed_by_train_resolves_the_sole_wheel() {
    let handler = test_handler(filter_wheel_registry(Arc::new(MockFilterWheel::default())))
        .with_trains(wheel_trains());
    let result = handler
        .set_filter_inner(
            SetFilterParams {
                filter_wheel_id: None,
                train_id: Some("main".into()),
                filter_name: "Lum".into(),
                lease_id: None,
            },
            &Cancel::never(),
        )
        .await
        .unwrap();
    assert!(
        !result.is_error.unwrap_or(false),
        "set_filter failed: {result:?}"
    );
    let text = result
        .content
        .first()
        .and_then(|c| c.as_text())
        .map(|tc| tc.text.clone())
        .unwrap();
    let json: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(json["filter_wheel_id"], "fw");
}

#[tokio::test]
async fn set_filter_rejects_both_wheel_and_train_addressing() {
    let handler = test_handler(filter_wheel_registry(Arc::new(MockFilterWheel::default())));
    let result = handler
        .set_filter_inner(
            SetFilterParams {
                filter_wheel_id: Some("fw".into()),
                train_id: Some("main".into()),
                filter_name: "Lum".into(),
                lease_id: None,
            },
            &Cancel::never(),
        )
        .await;
    assert_tool_error(
        result,
        "set_filter: train_id is mutually exclusive with filter_wheel_id",
    );
}

#[tokio::test]
async fn set_filter_with_neither_address_names_both_alternatives() {
    let handler = test_handler(filter_wheel_registry(Arc::new(MockFilterWheel::default())));
    let result = handler
        .set_filter_inner(
            SetFilterParams {
                filter_wheel_id: None,
                train_id: None,
                filter_name: "Lum".into(),
                lease_id: None,
            },
            &Cancel::never(),
        )
        .await;
    assert_tool_error(
        result,
        "set_filter: pass exactly one of filter_wheel_id or train_id",
    );
}

#[tokio::test]
async fn set_filter_through_a_wheelless_train_names_the_train() {
    let handler = test_handler(filter_wheel_registry(Arc::new(MockFilterWheel::default())))
        .with_trains(cam_trains(1000.0));
    let result = handler
        .set_filter_inner(
            SetFilterParams {
                filter_wheel_id: None,
                train_id: Some("main".into()),
                filter_name: "Lum".into(),
                lease_id: None,
            },
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "train 'main' has no filter wheel");
}

#[tokio::test]
async fn set_filter_through_a_train_with_several_wheels_is_ambiguous() {
    let handler = test_handler(filter_wheel_registry(Arc::new(MockFilterWheel::default())))
        .with_trains(wheel_trains());
    let result = handler
        .set_filter_inner(
            SetFilterParams {
                filter_wheel_id: None,
                train_id: Some("two-wheels".into()),
                filter_name: "Lum".into(),
                lease_id: None,
            },
            &Cancel::never(),
        )
        .await;
    assert_tool_error(
        result,
        "train 'two-wheels' has 2 filter wheels; pass filter_wheel_id",
    );
}

#[test]
fn train_addressable_tool_schemas_declare_their_addressing_alternatives() {
    // session-runner's layer-2 catalog validation fails a document
    // fast when a call satisfies none (or several) of a tool's
    // addressing alternatives — but only if the tool's input schema
    // declares them. Presence-only `oneOf` branches (each object
    // carrying nothing but `required`) are the published contract.
    for (schema, expected) in [
        (
            schemars::schema_for!(CaptureParams),
            serde_json::json!([{"required": ["camera_id"]}, {"required": ["train_id"]}]),
        ),
        (
            schemars::schema_for!(SetFilterParams),
            serde_json::json!([{"required": ["filter_wheel_id"]}, {"required": ["train_id"]}]),
        ),
        (
            schemars::schema_for!(CenterOnTargetToolParams),
            serde_json::json!([{"required": ["camera_id"]}, {"required": ["train_id"]}]),
        ),
        (
            schemars::schema_for!(crate::mcp::built_in::rotator::MoveRotatorParams),
            serde_json::json!([{"required": ["rotator_id"]}, {"required": ["train_id"]}]),
        ),
        (
            schemars::schema_for!(crate::mcp::built_in::rotator::RotatorPositionParams),
            serde_json::json!([{"required": ["rotator_id"]}, {"required": ["train_id"]}]),
        ),
    ] {
        let value = serde_json::to_value(&schema).unwrap();
        assert_eq!(
            value["oneOf"], expected,
            "schema missing its addressing oneOf: {value}"
        );
    }
}

#[tokio::test]
async fn center_on_target_rejects_both_camera_and_train_addressing() {
    let handler = test_handler(camera_registry(Arc::new(MockCamera::default())));
    let result = handler
        .center_on_target_inner(
            CenterOnTargetToolParams {
                binning: None,
                camera_id: Some("cam".into()),
                train_id: Some("main".into()),
                ra: Some(1.0),
                dec: Some(10.0),
                duration: Some(Duration::from_millis(100)),
                tolerance_arcsec: Some(60.0),
                max_attempts: Some(3),
                lease_id: None,
            },
            None,
            Cancel::never(),
        )
        .await;
    assert_tool_error(
        result,
        "center_on_target: train_id is mutually exclusive with camera_id",
    );
}

#[tokio::test]
async fn center_on_target_addressed_by_train_resolves_before_mount_checks() {
    // No mount is configured, so a resolved train camera must get as
    // far as the mount-resolution error — proof the train resolved.
    let handler = test_handler(camera_registry(Arc::new(MockCamera::default())))
        .with_trains(cam_trains(1000.0));
    let result = handler
        .center_on_target_inner(
            CenterOnTargetToolParams {
                binning: None,
                camera_id: None,
                train_id: Some("main".into()),
                ra: Some(1.0),
                dec: Some(10.0),
                duration: Some(Duration::from_millis(100)),
                tolerance_arcsec: Some(60.0),
                max_attempts: Some(3),
                lease_id: None,
            },
            None,
            Cancel::never(),
        )
        .await;
    assert_tool_error(result, "no mount configured");
}

/// Camera `cam`, a mount and wheel `fw` (`Lum`, `Red`) in train `main`
/// = [fw, cam], whose `centering` block names `Lum`. No plate solver is
/// configured, so a centring's loop ends at its first solve.
fn centring_handler(fw: &Arc<MockFilterWheel>) -> McpHandler {
    test_handler(centring_registry(fw)).with_trains(centring_trains())
}

/// [`centring_handler`]'s rig writing its frames under `data_directory`,
/// with a plate solver that answers every frame with the centre of
/// [`converging_centre`]'s target, so a centring converges at its first
/// frame.
fn converging_centring_handler(
    fw: &Arc<MockFilterWheel>,
    data_directory: &std::path::Path,
) -> McpHandler {
    let mut mock = MockPlateSolveClient::new();
    mock.expect_solve().returning(|_| Ok(ok_outcome()));
    let client: Arc<dyn rp_plate_solver::PlateSolveClient> = Arc::new(mock);
    McpHandler::new(
        Arc::new(centring_registry(fw)),
        Arc::new(crate::events::EventBus::from_config(&[], None).unwrap()),
        SessionConfig {
            data_directory: data_directory.to_string_lossy().to_string(),
        },
        ImageCache::new(64, 4, data_directory.to_path_buf(), 0),
        None,
    )
    .with_trains(centring_trains())
    .with_plate_solver(Some(client), None)
}

fn centring_registry(fw: &Arc<MockFilterWheel>) -> crate::equipment::EquipmentRegistry {
    let mut registry = camera_mount_registry(
        Arc::new(MockCamera::default()),
        Arc::new(MockTelescope::default()),
    );
    registry.filter_wheels = filter_wheel_registry(fw.clone()).filter_wheels;
    registry
}

fn centring_trains() -> crate::equipment::trains::TrainModel {
    let equipment: crate::config::EquipmentConfig = serde_json::from_value(serde_json::json!({
        "cameras": [{"id": "cam", "alpaca_url": "http://localhost:1"}],
        "filter_wheels": [
            {"id": "fw", "alpaca_url": "http://localhost:1", "filters": ["Lum", "Red"]}
        ],
        "optical_trains": [
            {"id": "main", "centering": {"filter": "Lum"}, "devices": ["fw", "cam"]}
        ]
    }))
    .unwrap();
    crate::equipment::trains::TrainModel::try_from_equipment(&equipment).unwrap()
}

/// A centring through `main` at the centre `ok_outcome` solves every
/// frame to (0.7123 h × 15 ≈ 10.6845°, within the tolerance of
/// 10.6848°).
fn converging_centre() -> CenterOnTargetToolParams {
    CenterOnTargetToolParams {
        ra: Some(0.7123),
        dec: Some(41.269),
        ..centre_through_main()
    }
}

fn centre_through_main() -> CenterOnTargetToolParams {
    CenterOnTargetToolParams {
        binning: None,
        camera_id: None,
        train_id: Some("main".into()),
        ra: Some(1.0),
        dec: Some(10.0),
        duration: Some(Duration::from_millis(100)),
        tolerance_arcsec: Some(60.0),
        max_attempts: Some(3),
        lease_id: None,
    }
}

/// The slots written to `fw`, in order.
fn wheel_writes(fw: &MockFilterWheel) -> Vec<usize> {
    fw.writes
        .lock()
        .unwrap()
        .iter()
        .map(|(slot, _)| *slot)
        .collect()
}

#[tokio::test]
async fn a_centring_passes_over_a_solution_off_the_frames_pixel_scale_without_a_sync_or_a_slew() {
    let mount = Arc::new(MockTelescope {
        fail_sync: true,
        fail_slew: true,
        ..Default::default()
    });
    let handler = handler_with_plate_solver(
        camera_mount_registry(Arc::new(MockCamera::default()), mount),
        |mock| {
            mock.expect_solve()
                .times(2)
                .returning(|_| Ok(solution_off_scale()));
        },
        None,
    )
    .with_trains(cam_trains(530.0));
    let result = handler
        .center_on_target_inner(
            CenterOnTargetToolParams {
                max_attempts: Some(2),
                ..centre_through_main()
            },
            None,
            Cancel::never(),
        )
        .await;
    assert_tool_error(result, "no_solution");
}

#[tokio::test]
async fn a_centring_puts_back_a_slot_the_config_does_not_name() {
    // Slot 2 has no configured name: the put-back goes by the slot.
    let fw = Arc::new(MockFilterWheel {
        position: 2,
        follows_writes: true,
        ..Default::default()
    });
    let result = centring_handler(&fw)
        .center_on_target_inner(centre_through_main(), None, Cancel::never())
        .await;
    assert_tool_error(result, "plate solver");
    assert_eq!(wheel_writes(&fw), vec![0, 2]);
}

#[tokio::test(start_paused = true)]
async fn a_centring_cancelled_while_it_sets_its_filter_answers_at_once_and_puts_the_wheel_back() {
    let fw = Arc::new(MockFilterWheel {
        position: 1,
        follows_writes: true,
        write_delay: Duration::from_secs(5),
        ..Default::default()
    });
    let handler = centring_handler(&fw);
    let cancel = Cancel::never();
    let started = tokio::time::Instant::now();
    let (result, ()) = tokio::join!(
        handler.center_on_target_inner(centre_through_main(), None, cancel.clone()),
        async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            cancel.cancel(super::inflight::CancelReason::Safety);
        }
    );
    assert_eq!(
        started.elapsed(),
        Duration::from_secs(1),
        "the call answers at the cancellation, not after the put-back's 5 s write"
    );
    assert_tool_error(result, "failed to set centring filter Lum");
    wheel_reaches(&fw, 1).await;
    assert_eq!(
        wheel_writes(&fw),
        vec![0, 1],
        "the put-back after a cancellation"
    );
}

/// Wait, in paused time, for `fw` to take a write of `slot`: a put-back a
/// cancelled centring left running on its own task.
async fn wheel_reaches(fw: &MockFilterWheel, slot: usize) {
    tokio::time::timeout(Duration::from_secs(120), async {
        while *fw.taken.lock().unwrap() != Some(slot) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the wheel never took slot {slot}: {:?}", wheel_writes(fw)));
}

#[tokio::test]
async fn a_centring_that_converges_but_cannot_put_the_wheel_back_is_an_error_with_its_iterations() {
    let fw = Arc::new(MockFilterWheel {
        position: 1,
        follows_writes: true,
        fail_writes_after: Some(1),
        ..Default::default()
    });
    let temp = tempfile::tempdir().unwrap();
    let handler = converging_centring_handler(&fw, temp.path());
    let mut rx = handler.event_bus.subscribe();
    let result = handler
        .center_on_target_inner(converging_centre(), None, Cancel::never())
        .await
        .unwrap();

    assert!(result.is_error.unwrap_or(false), "{result:?}");
    let text = result.content[0].as_text().unwrap().text.clone();
    assert!(
        text.starts_with("center_on_target: failed to put filter wheel 'fw' back on Red (slot 1)"),
        "{text}"
    );
    let iterations = &result.structured_content.unwrap()["iterations"];
    assert_eq!(iterations.as_array().unwrap().len(), 1, "{iterations}");
    assert_eq!(iterations[0]["action"], "converged", "{iterations}");
    assert_eq!(wheel_writes(&fw), vec![0, 1]);
    assert_eq!(
        event_named(&mut rx, "centering_failed").await.payload["error"],
        serde_json::json!(text)
    );
}

#[tokio::test]
async fn a_failed_put_back_follows_the_loops_own_error() {
    let fw = Arc::new(MockFilterWheel {
        position: 1,
        follows_writes: true,
        fail_writes_after: Some(1),
        ..Default::default()
    });
    let result = centring_handler(&fw)
        .center_on_target_inner(centre_through_main(), None, Cancel::never())
        .await
        .unwrap();

    let text = result.content[0].as_text().unwrap().text.clone();
    let loop_error = text.find("plate solver").expect(&text);
    let put_back = text
        .find("; center_on_target: failed to put filter wheel 'fw' back on Red (slot 1)")
        .expect(&text);
    assert!(loop_error < put_back, "{text}");
}

/// The unsafe transition ends every lease, then cancels the calls: the
/// put-back goes ahead without the lease that ended under it.
#[tokio::test(start_paused = true)]
async fn a_centring_whose_lease_ends_under_it_puts_the_wheel_back_without_it() {
    let fw = Arc::new(MockFilterWheel {
        position: 1,
        follows_writes: true,
        write_delay: Duration::from_secs(5),
        ..Default::default()
    });
    let handler = centring_handler(&fw);
    ok_text(
        acquire_with(
            &handler,
            super::built_in::train_lease::AcquireTrainLeaseParams {
                claim_mount: true,
                ..lease_params("night")
            },
        )
        .await,
    );
    let cancel = Cancel::never();
    let (result, ()) = tokio::join!(
        handler.center_on_target_inner(
            CenterOnTargetToolParams {
                lease_id: Some("night".into()),
                ..centre_through_main()
            },
            None,
            cancel.clone(),
        ),
        async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            handler
                .leases
                .end_all(&crate::train_lease::LeaseEnd::Safety);
            cancel.cancel(super::inflight::CancelReason::Safety);
        }
    );
    assert_tool_error(result, "failed to set centring filter Lum");
    wheel_reaches(&fw, 1).await;
    assert_eq!(
        wheel_writes(&fw),
        vec![0, 1],
        "the put-back without the lease"
    );
}

/// An operator's force release asks the lease's holder to touch nothing
/// more: the put-back is not tried again without it.
#[tokio::test(start_paused = true)]
async fn a_centring_whose_lease_an_operator_force_released_puts_nothing_back_without_it() {
    let fw = Arc::new(MockFilterWheel {
        position: 1,
        follows_writes: true,
        write_delay: Duration::from_secs(5),
        ..Default::default()
    });
    let handler = centring_handler(&fw);
    let granted = ok_text(
        acquire_with(
            &handler,
            super::built_in::train_lease::AcquireTrainLeaseParams {
                claim_mount: true,
                ..lease_params("night")
            },
        )
        .await,
    );
    let handle = granted["handle"].as_str().unwrap().to_owned();
    let (result, released) = tokio::join!(
        handler.center_on_target_inner(
            CenterOnTargetToolParams {
                lease_id: Some("night".into()),
                ..centre_through_main()
            },
            None,
            Cancel::never(),
        ),
        async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            release_with(&handler, None, Some(&handle)).await
        }
    );
    ok_text(released.unwrap());
    assert_tool_error(
        result,
        "failed to put filter wheel 'fw' back on Red (slot 1)",
    );
    assert_eq!(wheel_writes(&fw), vec![0], "no put-back without the lease");
}

#[tokio::test]
async fn a_centring_refuses_a_wheel_it_cannot_read_before_anything_moves() {
    let fw = Arc::new(MockFilterWheel {
        fail_position_poll: true,
        ..Default::default()
    });
    let handler = centring_handler(&fw);
    let mut rx = handler.event_bus.subscribe();
    let result = handler
        .center_on_target_inner(centre_through_main(), None, Cancel::never())
        .await;
    assert_tool_error(
        result,
        "cannot read the filter wheel to put it back after centring through Lum",
    );
    assert_eq!(wheel_writes(&fw), Vec::<usize>::new());
    assert_no_more_events(&mut rx).await;
}

// -----------------------------------------------------------------------
// capture — optics block in sidecar
// -----------------------------------------------------------------------

async fn capture_and_read_sidecar(
    registry: crate::equipment::EquipmentRegistry,
    trains: crate::equipment::trains::TrainModel,
) -> ExposureDocument {
    let temp = tempfile::tempdir().unwrap();
    let doc = capture_into(temp.path(), registry, trains).await;
    // The directory must outlive the capture and the sidecar read
    // inside `capture_into`; the explicit drop marks the point after
    // both.
    drop(temp);
    doc
}

/// One untyped capture through camera "cam" into `data_directory`,
/// returning the sidecar it wrote; the FITS file stays on disk for as
/// long as the caller keeps the directory.
async fn capture_into(
    data_directory: &std::path::Path,
    registry: crate::equipment::EquipmentRegistry,
    trains: crate::equipment::trains::TrainModel,
) -> ExposureDocument {
    let cache = ImageCache::new(64, 4, std::path::PathBuf::from("/nonexistent"), 0);
    let handler = McpHandler::new(
        Arc::new(registry),
        Arc::new(crate::events::EventBus::from_config(&[], None).unwrap()),
        SessionConfig {
            data_directory: data_directory.to_string_lossy().to_string(),
        },
        cache,
        None,
    )
    .with_trains(trains);
    let result = handler
        .capture_inner(
            CaptureParams {
                gain: None,
                offset: None,
                readout_mode: None,
                binning: None,
                target: None,
                frame_type: None,
                light_source: None,
                camera_id: Some("cam".into()),
                train_id: None,
                duration: Duration::from_millis(100),
                lease_id: None,
                answer_at: AnswerAt::default(),
                measure: None,
                solve: false,
            },
            None,
            &Cancel::never(),
        )
        .await
        .unwrap();
    sidecar_of(&result)
}

/// The sidecar a successful `capture` wrote, read from the
/// `image_path` its result names.
fn sidecar_of(result: &CallToolResult) -> ExposureDocument {
    assert!(
        !result.is_error.unwrap_or(false),
        "capture failed: {result:?}"
    );
    let text = result
        .content
        .first()
        .and_then(|c| c.as_text())
        .map(|tc| tc.text.clone())
        .unwrap();
    let json: serde_json::Value = serde_json::from_str(&text).unwrap();
    let image_path = json["image_path"].as_str().unwrap().to_string();
    let sidecar = persistence::ExposureDocument::sidecar_path_for(&image_path).unwrap();
    persistence::ExposureDocument::read_sidecar_sync(&sidecar).unwrap()
}

// -----------------------------------------------------------------------
// capture — the light source
// -----------------------------------------------------------------------

#[tokio::test]
async fn test_capture_records_the_light_source_it_was_given() {
    use persistence::LightSource;
    use rp_vocabulary::FrameType;
    let (handler, _tmp) = capture_handler(Arc::new(MockCamera::default()));
    let frames = [
        (Some(FrameType::Flat), Some(LightSource::Panel)),
        (Some(FrameType::Flat), Some(LightSource::Sky)),
        (None, Some(LightSource::Panel)),
        (None, Some(LightSource::Sky)),
        (Some(FrameType::Dark), None),
    ];
    for (frame_type, light_source) in frames {
        let result = handler
            .capture_inner(
                CaptureParams {
                    gain: None,
                    offset: None,
                    readout_mode: None,
                    frame_type,
                    light_source,
                    ..plain_capture_params()
                },
                None,
                &Cancel::never(),
            )
            .await
            .unwrap_or_else(|e| panic!("{frame_type:?}/{light_source:?} failed: {e:?}"));
        let doc = sidecar_of(&result);
        assert_eq!(doc.frame_type, frame_type);
        assert_eq!(doc.light_source, light_source);
    }
}

#[tokio::test]
async fn test_capture_refuses_a_light_source_on_a_light_dark_or_bias_frame() {
    use persistence::LightSource;
    use rp_vocabulary::FrameType;
    let handler = test_handler(camera_registry(Arc::new(MockCamera::default())));
    for frame_type in [FrameType::Light, FrameType::Dark, FrameType::Bias] {
        let result = handler
            .capture_inner(
                CaptureParams {
                    gain: None,
                    offset: None,
                    readout_mode: None,
                    frame_type: Some(frame_type),
                    light_source: Some(LightSource::Panel),
                    ..plain_capture_params()
                },
                None,
                &Cancel::never(),
            )
            .await;
        assert_tool_error(result, &format!("not to a {frame_type} frame"));
    }
}

/// One card from a captured frame's FITS header.
fn fits_header_card(path: &str, key: &str) -> Option<rp_fits::writer::KeywordValue> {
    let file = std::fs::File::open(path).unwrap();
    rp_fits::reader::read_primary_keyword(std::io::BufReader::new(file), key).unwrap()
}

// -----------------------------------------------------------------------
// capture — per-frame acquisition facts and the FITS header
// -----------------------------------------------------------------------

#[tokio::test]
async fn test_capture_records_camera_facts_in_sidecar_and_header() {
    use rp_fits::writer::KeywordValue;
    let cam = MockCamera {
        gain: Some(26),
        offset: Some(30),
        ..Default::default()
    };
    let equipment: crate::config::EquipmentConfig = serde_json::from_value(serde_json::json!({
        "cameras": [{"id": "cam", "alpaca_url": "http://localhost:1"}],
        "optical_trains": [{
            "id": "main", "telescope": "Mock Refractor 80", "focal_length_mm": 400.0,
            "aperture_mm": 80.0, "devices": ["cam"]
        }]
    }))
    .unwrap();
    let trains = crate::equipment::trains::TrainModel::try_from_equipment(&equipment).unwrap();
    let temp = tempfile::tempdir().unwrap();
    let doc = capture_into(temp.path(), camera_registry(Arc::new(cam)), trains).await;

    assert_eq!(doc.camera_name.as_deref(), Some(MOCK_CAMERA_NAME));
    assert_eq!(doc.train_id.as_deref(), Some("main"));
    assert_eq!(doc.telescope.as_deref(), Some("Mock Refractor 80"));
    assert_eq!(doc.gain, Some(26));
    assert_eq!(doc.offset, Some(30));
    let card = |key| fits_header_card(&doc.file_path, key);
    assert_eq!(
        card("INSTRUME"),
        Some(KeywordValue::Str(MOCK_CAMERA_NAME.into()))
    );
    assert_eq!(
        card("TELESCOP"),
        Some(KeywordValue::Str("Mock Refractor 80".into()))
    );
    assert_eq!(card("GAIN"), Some(KeywordValue::Int(26)));
    assert_eq!(card("OFFSET"), Some(KeywordValue::Int(30)));
    assert_eq!(card("EXPTIME"), Some(KeywordValue::Float(0.1)));
    assert_eq!(card("XBINNING"), Some(KeywordValue::Int(1)));
    assert_eq!(
        card("XPIXSZ"),
        Some(KeywordValue::Float(MOCK_CAMERA_PIXEL_SIZE_UM))
    );
    assert_eq!(card("FOCALLEN"), Some(KeywordValue::Float(400.0)));
    assert_eq!(card("APTDIA"), Some(KeywordValue::Float(80.0)));
    assert_eq!(card("FOCRATIO"), Some(KeywordValue::Float(5.0)));
    assert_eq!(card("DOC_ID"), Some(KeywordValue::Str(doc.id.clone())));
    // An untyped capture names no frame type, and this rig has no
    // wheel, mount or site.
    for absent in ["IMAGETYP", "OBJECT", "FILTER", "RA", "DEC", "SITELAT"] {
        assert_eq!(card(absent), None, "{absent}");
    }
    drop(temp);
}

#[tokio::test]
async fn test_capture_omits_gain_and_offset_the_driver_lacks() {
    let doc = capture_and_read_sidecar(
        camera_registry(Arc::new(MockCamera::default())),
        crate::equipment::trains::TrainModel::default(),
    )
    .await;
    assert_eq!(doc.gain, None);
    assert_eq!(doc.offset, None);
    assert_eq!(doc.train_id, None);
}

#[tokio::test]
async fn test_capture_omits_gain_when_its_read_fails() {
    let cam = MockCamera {
        fail_gain: true,
        offset: Some(30),
        ..Default::default()
    };
    let doc = capture_and_read_sidecar(
        camera_registry(Arc::new(cam)),
        crate::equipment::trains::TrainModel::default(),
    )
    .await;
    assert_eq!(doc.gain, None);
    assert_eq!(doc.offset, Some(30));
}

/// A colour camera's connect-time facts and its per-capture readout and
/// cooler reads all reach the sidecar.
#[tokio::test]
async fn capture_records_the_cameras_sensor_readout_and_cooler_facts() {
    let cam = MockCamera {
        readout_mode: Some(1),
        electrons_per_adu: Some(1.6),
        cooler_power: Some(38.5),
        ..Default::default()
    };
    let meta = CachedCameraMeta {
        sensor_type: Some(ascom_alpaca::api::camera::SensorType::RGGB),
        bayer_offset_x: Some(1),
        bayer_offset_y: Some(0),
        readout_modes: Some(&["Normal", "High Gain"]),
        can_get_cooler_power: Some(true),
        ..CachedCameraMeta::default()
    };
    let doc = capture_and_read_sidecar(
        camera_registry_with_meta(Arc::new(cam), meta),
        crate::equipment::trains::TrainModel::default(),
    )
    .await;
    assert_eq!(doc.sensor_type, Some(persistence::SensorType::Rggb));
    assert_eq!(doc.bayer_offset_x, Some(1));
    assert_eq!(doc.bayer_offset_y, Some(0));
    assert_eq!(doc.readout_mode, Some(1));
    assert_eq!(doc.readout_mode_name.as_deref(), Some("High Gain"));
    assert_eq!(doc.electrons_per_adu, Some(1.6));
    assert_eq!(doc.cooler_power_pct, Some(38.5));
}

#[tokio::test]
async fn capture_omits_camera_facts_the_driver_lacks() {
    let doc = capture_and_read_sidecar(
        camera_registry(Arc::new(MockCamera::default())),
        crate::equipment::trains::TrainModel::default(),
    )
    .await;
    assert_eq!(doc.sensor_type, None);
    assert_eq!(doc.bayer_offset_x, None);
    assert_eq!(doc.bayer_offset_y, None);
    assert_eq!(doc.readout_mode, None);
    assert_eq!(doc.readout_mode_name, None);
    assert_eq!(doc.electrons_per_adu, None);
    assert_eq!(doc.cooler_power_pct, None);
}

/// A driver that cannot report its cooler power may still answer the
/// read; only a `CanGetCoolerPower` read as true lets it be recorded.
#[tokio::test]
async fn capture_records_no_cooler_power_unless_the_camera_can_report_it() {
    for can_get_cooler_power in [Some(false), None] {
        let cam = MockCamera {
            cooler_power: Some(0.0),
            ..Default::default()
        };
        let meta = CachedCameraMeta {
            can_get_cooler_power,
            ..CachedCameraMeta::default()
        };
        let doc = capture_and_read_sidecar(
            camera_registry_with_meta(Arc::new(cam), meta),
            crate::equipment::trains::TrainModel::default(),
        )
        .await;
        assert_eq!(doc.cooler_power_pct, None, "{can_get_cooler_power:?}");
    }
}

#[tokio::test]
async fn capture_records_a_readout_mode_outside_the_list_without_a_name() {
    let cam = MockCamera {
        readout_mode: Some(2),
        ..Default::default()
    };
    let meta = CachedCameraMeta {
        readout_modes: Some(&["Normal", "High Gain"]),
        ..CachedCameraMeta::default()
    };
    let doc = capture_and_read_sidecar(
        camera_registry_with_meta(Arc::new(cam), meta),
        crate::equipment::trains::TrainModel::default(),
    )
    .await;
    assert_eq!(doc.readout_mode, Some(2));
    assert_eq!(doc.readout_mode_name, None);
}

#[tokio::test]
async fn capture_records_a_readout_mode_without_a_name_when_the_list_is_unknown() {
    let cam = MockCamera {
        readout_mode: Some(0),
        ..Default::default()
    };
    let doc = capture_and_read_sidecar(
        camera_registry(Arc::new(cam)),
        crate::equipment::trains::TrainModel::default(),
    )
    .await;
    assert_eq!(doc.readout_mode, Some(0));
    assert_eq!(doc.readout_mode_name, None);
}

#[tokio::test]
async fn capture_drops_an_electrons_per_adu_that_is_not_positive_and_finite() {
    for electrons_per_adu in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        let cam = MockCamera {
            electrons_per_adu: Some(electrons_per_adu),
            ..Default::default()
        };
        let doc = capture_and_read_sidecar(
            camera_registry(Arc::new(cam)),
            crate::equipment::trains::TrainModel::default(),
        )
        .await;
        assert_eq!(doc.electrons_per_adu, None, "{electrons_per_adu}");
    }
}

#[tokio::test]
async fn capture_drops_a_cooler_power_that_is_not_finite() {
    for cooler_power in [f64::NAN, f64::INFINITY] {
        let cam = MockCamera {
            cooler_power: Some(cooler_power),
            ..Default::default()
        };
        let meta = CachedCameraMeta {
            can_get_cooler_power: Some(true),
            ..CachedCameraMeta::default()
        };
        let doc = capture_and_read_sidecar(
            camera_registry_with_meta(Arc::new(cam), meta),
            crate::equipment::trains::TrainModel::default(),
        )
        .await;
        assert_eq!(doc.cooler_power_pct, None, "{cooler_power}");
    }
}

/// One untyped capture through `handler`'s camera, returning the frame's
/// FITS path and the sidecar it wrote.
async fn capture_frame(handler: &McpHandler) -> (String, ExposureDocument) {
    let result = handler
        .capture_inner(plain_capture_params(), None, &Cancel::never())
        .await
        .unwrap();
    let text = result
        .content
        .first()
        .and_then(|c| c.as_text())
        .map(|tc| tc.text.clone())
        .unwrap();
    let json: serde_json::Value = serde_json::from_str(&text).unwrap();
    let image_path = json["image_path"].as_str().unwrap().to_string();
    let sidecar = persistence::ExposureDocument::sidecar_path_for(&image_path).unwrap();
    let doc = persistence::ExposureDocument::read_sidecar_sync(&sidecar).unwrap();
    (image_path, doc)
}

/// A camera switched from an 8-bit readout mode to a 16-bit one while
/// rp stays connected: the 16-bit frame keeps its pixels and records
/// the ceiling the camera reports for it, not the one it reported
/// earlier in the session.
#[tokio::test]
async fn capture_follows_a_max_adu_the_camera_changes_mid_session() {
    let cam = Arc::new(MockCamera {
        max_adu_value: std::sync::atomic::AtomicU32::new(255),
        frame: Some(ndarray::Array3::from_elem((2, 2, 1), 40000)),
        ..MockCamera::default()
    });
    let (handler, _cache, _temp) = u16_capture_handler(cam.clone());

    let (_, doc) = capture_frame(&handler).await;
    assert_eq!(doc.max_adu, Some(255));

    cam.max_adu_value
        .store(65535, std::sync::atomic::Ordering::SeqCst);
    let (image_path, doc) = capture_frame(&handler).await;
    assert_eq!(doc.max_adu, Some(65535));
    let (pixels, _, _) = persistence::read_fits_pixels(&image_path).unwrap();
    assert_eq!(pixels, vec![40000; 4], "no pixel may be clamped to 255");
}

/// A frame whose `MaxADU` read fails keeps every pixel as delivered in a
/// 32-bit FITS, records no `max_adu`, and is not cached.
#[tokio::test]
async fn capture_writes_an_i32_fits_without_max_adu_when_the_read_fails() {
    let (handler, cache, _temp) = u16_capture_handler(MockCamera {
        fail_max_adu: true,
        frame: Some(ndarray::Array3::from_elem((2, 2, 1), 70000)),
        ..MockCamera::default()
    });
    let (image_path, doc) = capture_frame(&handler).await;
    assert_eq!(doc.max_adu, None);
    assert_eq!(
        fits_header_card(&image_path, "BITPIX"),
        Some(rp_fits::writer::KeywordValue::Int(32))
    );
    let (pixels, _, _) = persistence::read_fits_pixels(&image_path).unwrap();
    assert_eq!(pixels, vec![70000; 4]);
    assert!(
        cache.get(&doc.id).is_none(),
        "an unknown max_adu skips the cache"
    );
}

/// A `MaxADU` of 0 would clamp every pixel to 0; the frame treats it as
/// unknown.
#[tokio::test]
async fn capture_drops_a_max_adu_of_zero() {
    let (handler, _cache, _temp) = u16_capture_handler(MockCamera {
        report_zero_max_adu: true,
        frame: Some(ndarray::Array3::from_elem((2, 2, 1), 1234)),
        ..MockCamera::default()
    });
    let (image_path, doc) = capture_frame(&handler).await;
    assert_eq!(doc.max_adu, None);
    let (pixels, _, _) = persistence::read_fits_pixels(&image_path).unwrap();
    assert_eq!(pixels, vec![1234; 4]);
}

/// The document's exposure start, parsed back.
fn exposure_started_at(doc: &ExposureDocument) -> Timestamp {
    doc.exposure_started_at.as_deref().unwrap().parse().unwrap()
}

#[tokio::test]
async fn test_capture_records_the_drivers_exposure_start() {
    // A driver whose start lands a little before rp's request (a
    // whole-second clock) — within the slack rp allows its window.
    let cam = Arc::new(MockCamera {
        exposure_start_lead: Some(Duration::from_millis(900)),
        ..Default::default()
    });
    let doc = capture_and_read_sidecar(
        camera_registry(cam.clone()),
        crate::equipment::trains::TrainModel::default(),
    )
    .await;
    let driver_start = cam.stamped_exposure_start.lock().unwrap().unwrap();
    let expected = Timestamp::try_from(driver_start).unwrap();
    let recorded = exposure_started_at(&doc);
    assert!(
        (recorded - expected).as_millis().abs() <= 1,
        "recorded {recorded}, driver said {expected}"
    );
}

#[tokio::test]
async fn test_capture_falls_back_to_rp_clock_for_a_stale_driver_start() {
    let stale = std::time::SystemTime::now() - Duration::from_secs(3600);
    let cam = MockCamera {
        last_exposure_start: Some(stale),
        ..Default::default()
    };
    let before = Timestamp::now();
    let doc = capture_and_read_sidecar(
        camera_registry(Arc::new(cam)),
        crate::equipment::trains::TrainModel::default(),
    )
    .await;
    let after = Timestamp::now();
    let recorded = exposure_started_at(&doc);
    // Millisecond precision: `before` may carry sub-millisecond digits
    // the record truncated.
    assert!(
        recorded >= before - SignedDuration::from_millis(1) && recorded <= after,
        "recorded {recorded} outside the call [{before}, {after}]"
    );
}

#[tokio::test]
async fn test_capture_falls_back_to_rp_clock_when_the_driver_has_no_start_time() {
    let before = Timestamp::now();
    let doc = capture_and_read_sidecar(
        camera_registry(Arc::new(MockCamera::default())),
        crate::equipment::trains::TrainModel::default(),
    )
    .await;
    let after = Timestamp::now();
    let recorded = exposure_started_at(&doc);
    assert!(
        recorded >= before - SignedDuration::from_millis(1) && recorded <= after,
        "recorded {recorded} outside the call [{before}, {after}]"
    );
    let captured: Timestamp = doc.captured_at.parse().unwrap();
    assert!(
        recorded <= captured,
        "start {recorded} after capture {captured}"
    );
}

#[tokio::test]
async fn test_capture_persists_optics_when_focal_length_configured() {
    // Mock returns 3.76 µm pixels and 1024×1024 sensor; with a 1000 mm
    // focal length the derivation gives:
    //   pixel_scale = 206.265 × 3.76 / 1000 ≈ 0.7755564 arcsec/px
    //   fov         = 0.7755564 × 1024 / 3600 ≈ 0.220603 deg
    let cam = MockCamera::default();
    let registry = camera_registry(Arc::new(cam));
    let doc = capture_and_read_sidecar(registry, cam_trains(1000.0)).await;
    let optics = doc.optics.expect("optics block should be present");
    assert_eq!(optics.focal_length_mm, Some(1000.0));
    assert_eq!(optics.pixel_size_x_um, Some(3.76));
    assert_eq!(optics.pixel_size_y_um, Some(3.76));
    assert_eq!(optics.sensor_width_px, Some(1024));
    assert_eq!(optics.sensor_height_px, Some(1024));
    let pixel_scale_x = optics.pixel_scale_x_arcsec_per_pixel.unwrap();
    let fov_height = optics.fov_height_deg.unwrap();
    assert!(
        (pixel_scale_x - 0.775_556_4).abs() < 1e-6,
        "pixel_scale_x = {pixel_scale_x}"
    );
    assert!(
        (fov_height - 0.220_603).abs() < 1e-4,
        "fov_height_deg = {fov_height}"
    );
}

#[tokio::test]
async fn test_capture_outside_a_train_records_the_camera_geometry_and_nothing_derived() {
    let cam = MockCamera::default();
    let registry = camera_registry(Arc::new(cam));
    let doc =
        capture_and_read_sidecar(registry, crate::equipment::trains::TrainModel::default()).await;
    let optics = doc.optics.expect("the camera's geometry is still known");
    assert_eq!(
        optics,
        persistence::Optics {
            pixel_size_x_um: Some(MOCK_CAMERA_PIXEL_SIZE_UM),
            pixel_size_y_um: Some(MOCK_CAMERA_PIXEL_SIZE_UM),
            sensor_width_px: Some(MOCK_CAMERA_SENSOR_PX),
            sensor_height_px: Some(MOCK_CAMERA_SENSOR_PX),
            ..persistence::Optics::default()
        }
    );
    assert_eq!(doc.train_devices, None);
}

#[tokio::test]
async fn test_capture_without_a_pixel_size_keeps_the_focal_length_and_sensor_size() {
    // Models a camera whose connect-time `pixel_size_*` read failed:
    // `CameraEntry.pixel_size_*_um` is None, so nothing derived from a
    // pixel pitch is recorded, but the other inputs are.
    let cam = MockCamera::default();
    let registry = camera_registry_with_meta(
        Arc::new(cam),
        CachedCameraMeta {
            pixel_size_x_um: None,
            pixel_size_y_um: None,
            ..CachedCameraMeta::default()
        },
    );
    let doc = capture_and_read_sidecar(registry, cam_trains(1000.0)).await;
    let optics = doc.optics.expect("the focal length is still known");
    assert_eq!(optics.focal_length_mm, Some(1000.0));
    assert_eq!(optics.sensor_width_px, Some(MOCK_CAMERA_SENSOR_PX));
    assert_eq!(optics.pixel_size_x_um, None);
    assert_eq!(optics.pixel_scale_x_arcsec_per_pixel, None);
    assert_eq!(optics.fov_width_deg, None);
}

#[tokio::test]
async fn test_capture_without_a_sensor_size_keeps_the_pixel_scale() {
    // Same shape as the pixel_size case: models a camera whose connect-
    // time `camera_*_size` read failed.
    let cam = MockCamera::default();
    let registry = camera_registry_with_meta(
        Arc::new(cam),
        CachedCameraMeta {
            sensor_width_px: None,
            sensor_height_px: None,
            ..CachedCameraMeta::default()
        },
    );
    let doc = capture_and_read_sidecar(registry, cam_trains(1000.0)).await;
    let optics = doc
        .optics
        .expect("the focal length and pixel size are still known");
    assert_eq!(optics.sensor_height_px, None);
    assert_eq!(optics.fov_height_deg, None);
    assert!(optics.pixel_scale_y_arcsec_per_pixel.is_some());
}

#[tokio::test]
async fn test_capture_with_a_zero_pixel_size_records_and_exports_the_rest() {
    // A driver reporting a pixel size of 0: the sidecar leaves that one
    // value out, keeps the focal length beside it, and the header
    // follows the sidecar rather than the driver's read.
    use rp_fits::writer::KeywordValue;
    let registry = camera_registry_with_meta(
        Arc::new(MockCamera::default()),
        CachedCameraMeta {
            pixel_size_x_um: Some(0.0),
            ..CachedCameraMeta::default()
        },
    );
    let temp = tempfile::tempdir().unwrap();
    let doc = capture_into(temp.path(), registry, cam_trains(1000.0)).await;
    let optics = doc.optics.as_ref().expect("optics block should be present");
    assert_eq!(optics.pixel_size_x_um, None);
    assert_eq!(optics.focal_length_mm, Some(1000.0));
    let card = |key| fits_header_card(&doc.file_path, key);
    assert_eq!(card("XPIXSZ"), None);
    assert_eq!(
        card("YPIXSZ"),
        Some(KeywordValue::Float(MOCK_CAMERA_PIXEL_SIZE_UM))
    );
    assert_eq!(card("FOCALLEN"), Some(KeywordValue::Float(1000.0)));
}

#[tokio::test]
async fn test_capture_does_not_call_invariant_metadata_methods_on_device() {
    // The contract `MockCameraNoMetadata` (above) pins: every
    // invariant-sensor property method panics. With the `CameraEntry`
    // cache populated, `do_capture` must satisfy itself from the cache
    // and never touch the device — so the call must succeed without any
    // panic. A per-capture read of one of these properties panics and
    // fails this test.
    let cam = MockCameraNoMetadata;
    let registry = camera_registry_with_meta(
        Arc::new(cam),
        // Populate the cache with realistic values so the U16-cache path
        // is taken and the optics block is built — exercising every
        // place `do_capture` consumes a cached metadata field.
        CachedCameraMeta::default(),
    );
    let doc = capture_and_read_sidecar(registry, cam_trains(1000.0)).await;
    assert_eq!(doc.max_adu, Some(MOCK_CAMERA_MAX_ADU));
    let optics = doc.optics.expect(
        "optics block should be present (cached pixel/sensor + configured focal_length_mm)",
    );
    assert_eq!(optics.focal_length_mm, Some(1000.0));
    assert_eq!(optics.pixel_size_x_um, Some(MOCK_CAMERA_PIXEL_SIZE_UM));
    assert_eq!(optics.sensor_width_px, Some(MOCK_CAMERA_SENSOR_PX));
}

// -----------------------------------------------------------------------
// persist_capture_artifact — sidecar failure skips cache
// -----------------------------------------------------------------------

#[tokio::test]
async fn test_persist_capture_artifact_skips_cache_on_sidecar_failure() {
    // Pins the sidecar-failure branch in `persist_capture_artifact` (the
    // post-FITS persistence step of `capture`). Contract
    // documented in `docs/services/rp.md` → Capture Tool Details
    // → Sidecar failure contract: write_sidecar fails →
    // `document_persistence_failed` event payload is constructed → cache
    // insert is skipped → `document_id`-keyed lookups return 404.
    //
    // Forcing the failure: `doc.file_path` lives inside a regular file so
    // `create_dir_all(parent)` in write_sidecar errors with NotADirectory.
    // Same trick as the put_section rollback tests in cache.rs.
    let temp = tempfile::tempdir().unwrap();
    let blocker = temp.path().join("blocker");
    std::fs::write(&blocker, b"not a directory").unwrap();

    let cache = ImageCache::new(64, 4, std::path::PathBuf::from("/nonexistent"), 0);
    let handler = McpHandler::new(
        Arc::new(crate::equipment::EquipmentRegistry {
            safety_monitors: vec![],
            cameras: vec![],
            filter_wheels: vec![],
            cover_calibrators: vec![],
            focusers: vec![],
            mount: None,
            ..Default::default()
        }),
        Arc::new(crate::events::EventBus::from_config(&[], None).unwrap()),
        SessionConfig {
            data_directory: temp.path().to_string_lossy().to_string(),
        },
        cache.clone(),
        None,
    );

    let doc = ExposureDocument {
        binning: None,
        target: None,
        frame_type: None,
        id: "doc-fail-1".to_string(),
        captured_at: "2026-04-30T00:00:00Z".to_string(),
        file_path: blocker.join("x.fits").to_string_lossy().into_owned(),
        width: 2,
        height: 2,
        camera_id: Some("cam".into()),
        duration: Some(Duration::from_millis(100)),
        max_adu: Some(65535),
        cooler_setpoint_c: None,
        sensor_temperature_c: None,
        optics: None,
        sections: serde_json::Map::new(),
        ..ExposureDocument::default()
    };
    let cached = CachedPixels::from_i32_pixels(vec![1, 2, 3, 4], 2, 2, 65535);

    handler
        .persist_capture_artifact(doc, cached, Some(65535))
        .await;

    assert!(
        cache.get("doc-fail-1").is_none(),
        "cache must not be populated when sidecar write fails"
    );
}

// -----------------------------------------------------------------------
// Calibrator addressing — calibrator_id / train_id. The device-path
// bodies are covered above; these pin the resolution and the `trains`
// field on the result.
// -----------------------------------------------------------------------

/// The flip-flat `cc` first in `main` = [cc, cam] and `guide` =
/// [cc, cam2] (shared over the OTA), plus `bare` = [cam3] without one.
fn calibrator_trains() -> crate::equipment::trains::TrainModel {
    let equipment: crate::config::EquipmentConfig = serde_json::from_value(serde_json::json!({
        "cameras": [
            {"id": "cam", "alpaca_url": "http://localhost:1"},
            {"id": "cam2", "alpaca_url": "http://localhost:1"},
            {"id": "cam3", "alpaca_url": "http://localhost:1"}
        ],
        "cover_calibrators": [{"id": "cc", "alpaca_url": "http://localhost:1"}],
        "optical_trains": [
            {"id": "main", "devices": ["cc", "cam"]},
            {"id": "guide", "devices": ["cc", "cam2"]},
            {"id": "bare", "devices": ["cam3"]}
        ]
    }))
    .unwrap();
    crate::equipment::trains::TrainModel::try_from_equipment(&equipment).unwrap()
}

fn success_json(result: CallToolResult) -> serde_json::Value {
    assert!(
        !result.is_error.unwrap_or(false),
        "expected success, got: {result:?}"
    );
    let text = result
        .content
        .first()
        .and_then(|c| c.as_text())
        .map(|tc| tc.text.as_str())
        .unwrap();
    serde_json::from_str(text).unwrap()
}

#[tokio::test]
async fn get_cover_state_addressed_by_train_resolves_the_calibrator_and_lists_its_trains() {
    let handler = test_handler(calibrator_registry(
        Arc::new(MockCoverCalibrator::default()),
    ))
    .with_trains(calibrator_trains());
    let result = handler
        .get_cover_state(Parameters(CoverStateParams {
            calibrator_id: None,
            train_id: Some("guide".into()),
        }))
        .await
        .unwrap();
    let json = success_json(result);
    assert_eq!(json["calibrator_id"], "cc");
    assert_eq!(json["cover_state"], "Closed");
    // Both trains behind the shared flip-flat, in config order.
    assert_eq!(json["trains"], serde_json::json!(["main", "guide"]));
}

#[tokio::test]
async fn close_cover_by_calibrator_id_still_reports_the_trains_containing_it() {
    let handler = test_handler(calibrator_registry(
        Arc::new(MockCoverCalibrator::default()),
    ))
    .with_trains(calibrator_trains());
    let result = handler
        .close_cover_inner(
            CalibratorIdParams {
                calibrator_id: Some("cc".into()),
                train_id: None,
                lease_id: None,
            },
            &Cancel::never(),
        )
        .await
        .unwrap();
    let json = success_json(result);
    assert_eq!(json["status"], "closed");
    assert_eq!(json["calibrator_id"], "cc");
    assert_eq!(json["trains"], serde_json::json!(["main", "guide"]));
}

#[tokio::test]
async fn calibrator_outside_every_train_reports_an_empty_trains_list() {
    // No train model at all: the calibrator is addressed by its id
    // alone, and the field is present and empty rather than absent.
    let handler = test_handler(calibrator_registry(
        Arc::new(MockCoverCalibrator::default()),
    ));
    let result = handler
        .calibrator_off_inner(
            CalibratorIdParams {
                calibrator_id: Some("cc".into()),
                train_id: None,
                lease_id: None,
            },
            &Cancel::never(),
        )
        .await
        .unwrap();
    let json = success_json(result);
    assert_eq!(json["trains"], serde_json::json!([]));
}

#[tokio::test]
async fn calibrator_tools_reject_both_or_neither_address() {
    let handler = test_handler(calibrator_registry(
        Arc::new(MockCoverCalibrator::default()),
    ))
    .with_trains(calibrator_trains());
    let result = handler
        .calibrator_on_inner(
            CalibratorOnParams {
                calibrator_id: Some("cc".into()),
                train_id: Some("main".into()),
                brightness: None,
                lease_id: None,
            },
            &Cancel::never(),
        )
        .await;
    assert_tool_error(
        result,
        "calibrator_on: train_id is mutually exclusive with calibrator_id",
    );

    let result = handler
        .open_cover_inner(
            CalibratorIdParams {
                calibrator_id: None,
                train_id: None,
                lease_id: None,
            },
            &Cancel::never(),
        )
        .await;
    assert_tool_error(
        result,
        "open_cover: pass exactly one of calibrator_id or train_id",
    );
}

#[tokio::test]
async fn calibrator_tools_name_an_unknown_train_and_a_train_without_a_calibrator() {
    let handler = test_handler(calibrator_registry(
        Arc::new(MockCoverCalibrator::default()),
    ))
    .with_trains(calibrator_trains());
    let result = handler
        .get_cover_state(Parameters(CoverStateParams {
            calibrator_id: None,
            train_id: Some("nope".into()),
        }))
        .await;
    assert_tool_error(result, "train not found: nope");

    let result = handler
        .get_cover_state(Parameters(CoverStateParams {
            calibrator_id: None,
            train_id: Some("bare".into()),
        }))
        .await;
    assert_tool_error(result, "train 'bare' has no cover calibrator");
}

// -----------------------------------------------------------------------
// get_target_context
// -----------------------------------------------------------------------

#[tokio::test]
async fn get_target_context_names_each_filter_once_and_every_trains_default_angle() {
    use super::built_in::targets::GetTargetContextParams;
    let equipment: crate::config::EquipmentConfig = serde_json::from_value(serde_json::json!({
        "cameras": [
            {"id": "cam", "alpaca_url": "http://localhost:1"},
            {"id": "wide-cam", "alpaca_url": "http://localhost:1"}
        ],
        "optical_trains": [
            {"id": "main", "purpose": "imaging", "default_position_angle_degrees": 254.0,
             "devices": ["cam"]},
            {"id": "wide", "devices": ["wide-cam"]}
        ]
    }))
    .unwrap();
    let trains = crate::equipment::trains::TrainModel::try_from_equipment(&equipment).unwrap();
    // Two wheels naming "Red" both: the roster names it once.
    let mut registry = filter_wheel_registry(Arc::new(MockFilterWheel::default()));
    registry
        .filter_wheels
        .push(crate::equipment::FilterWheelEntry {
            id: "fw2".to_string(),
            config: crate::config::FilterWheelConfig {
                id: "fw2".to_string(),
                alpaca_url: "http://localhost:1".to_string(),
                device_number: 1,
                unique_id: None,
                filters: vec!["Red".into(), "Ha".into()],
                auth: None,
            },
            session: crate::equipment::DeviceSession::connected_with(
                Arc::new(MockFilterWheel::default()),
                crate::equipment::FilterWheelInvariants::default(),
            ),
            slot: crate::equipment::DeviceSlot::default(),
        });
    let handler = test_handler(registry).with_trains(trains);

    let json = success_json(
        handler
            .get_target_context(Parameters(GetTargetContextParams {}))
            .await
            .unwrap(),
    );
    assert_eq!(json["filters"], serde_json::json!(["Lum", "Red", "Ha"]));
    assert_eq!(
        json["trains"],
        serde_json::json!([
            {"train_id": "main", "purpose": "imaging", "default_position_angle_degrees": 254.0,
             "rotator_id": null, "field_of_view_degrees": null, "pixel_scale_arcsec": null,
             "dark_exposures": []},
            {"train_id": "wide", "purpose": "imaging", "default_position_angle_degrees": null,
             "rotator_id": null, "field_of_view_degrees": null, "pixel_scale_arcsec": null,
             "dark_exposures": []}
        ])
    );
}

#[tokio::test]
async fn get_target_context_names_a_trains_sole_rotator_and_its_field() {
    use super::built_in::targets::GetTargetContextParams;
    let equipment: crate::config::EquipmentConfig = serde_json::from_value(serde_json::json!({
        "cameras": [{"id": "cam", "alpaca_url": "http://localhost:1",
                     "sensor_width_px": 9576, "sensor_height_px": 6384,
                     "pixel_size_x_um": 3.76, "pixel_size_y_um": 3.76,
                     "max_bin_x": 4, "max_bin_y": 2}],
        "rotators": [{"id": "falcon", "alpaca_url": "http://localhost:1"}],
        "optical_trains": [
            {"id": "main", "purpose": "imaging", "focal_length_mm": 530.0,
             "devices": ["falcon", "cam"]}
        ]
    }))
    .unwrap();
    let trains = crate::equipment::trains::TrainModel::try_from_equipment(&equipment).unwrap();
    let registry = crate::equipment::EquipmentRegistry {
        cameras: equipment
            .cameras
            .iter()
            .map(|config| {
                crate::equipment::CameraEntry::new(
                    config.id.clone(),
                    config.clone(),
                    crate::equipment::DeviceSession::disconnected(),
                )
            })
            .collect(),
        ..empty_registry()
    };
    let handler = test_handler(registry).with_trains(trains);

    let json = success_json(
        handler
            .get_target_context(Parameters(GetTargetContextParams {}))
            .await
            .unwrap(),
    );
    assert_eq!(json["binnings"], serde_json::json!(["1x1", "2x2"]));
    let train = &json["trains"][0];
    assert_eq!(train["rotator_id"], "falcon", "{json}");
    let field = &train["field_of_view_degrees"];
    let width = field["width"].as_f64().unwrap();
    let height = field["height"].as_f64().unwrap();
    assert!((width - 3.8924).abs() < 1e-4, "{json}");
    assert!((height - 2.5949).abs() < 1e-4, "{json}");
}

#[tokio::test]
async fn get_target_context_without_wheels_or_trains_is_empty() {
    use super::built_in::targets::GetTargetContextParams;
    let json = success_json(
        test_handler(empty_registry())
            .get_target_context(Parameters(GetTargetContextParams {}))
            .await
            .unwrap(),
    );
    assert_eq!(
        json,
        serde_json::json!({
            "filters": [], "readout_modes": [], "binnings": [], "dark_exposures": [], "trains": []
        })
    );
}

// -----------------------------------------------------------------------
// get_train_info
// -----------------------------------------------------------------------

#[tokio::test]
async fn get_train_info_describes_the_members_without_touching_a_device() {
    use super::built_in::trains::GetTrainInfoParams;
    // A registry whose only device is the wheel: the camera and the
    // calibrator are roster ids that never connected, and the read
    // still answers — the train model is config, not device state. A
    // guiding train, the one train that may hold two focusers.
    let equipment: crate::config::EquipmentConfig = serde_json::from_value(serde_json::json!({
        "cameras": [{"id": "cam", "alpaca_url": "http://localhost:1"}],
        "focusers": [
            {"id": "eaf", "alpaca_url": "http://localhost:1"},
            {"id": "helical", "alpaca_url": "http://localhost:1"}
        ],
        "filter_wheels": [{"id": "fw", "alpaca_url": "http://localhost:1", "filters": ["Lum", "Red"]}],
        "rotators": [{"id": "falcon", "alpaca_url": "http://localhost:1"}],
        "cover_calibrators": [{"id": "cc", "alpaca_url": "http://localhost:1"}],
        "mount": {"alpaca_url": "http://localhost:1", "guiding": {"url": "http://127.0.0.1:1"}},
        "optical_trains": [
            {"id": "main", "purpose": "guiding", "focal_length_mm": 360.0,
             "devices": ["cc", "eaf", "fw", "falcon", "helical", "cam"]}
        ]
    }))
    .unwrap();
    let trains = crate::equipment::trains::TrainModel::try_from_equipment(&equipment).unwrap();
    let handler = test_handler(filter_wheel_registry(Arc::new(MockFilterWheel::default())))
        .with_trains(trains);

    let json = success_json(
        handler
            .get_train_info(Parameters(GetTrainInfoParams {
                train_id: "main".into(),
            }))
            .await
            .unwrap(),
    );
    assert_eq!(json["train_id"], "main");
    assert_eq!(json["purpose"], "guiding");
    assert_eq!(json["focal_length_mm"], 360.0);
    assert_eq!(json["camera_id"], "cam");
    assert_eq!(json["filter_wheel_id"], "fw");
    assert_eq!(json["filters"], serde_json::json!(["Lum", "Red"]));
    assert_eq!(json["calibrator_id"], "cc");
    assert_eq!(json["focusers"], serde_json::json!(["eaf", "helical"]));
    // The last focuser in optical order is the train's own — the one
    // its sweep moves and whose probe a temperature event names.
    assert_eq!(json["terminal_focuser_id"], "helical");
    assert_eq!(json["terminal_focuser_shared_with"], serde_json::json!([]));
    assert_eq!(json["rotator_id"], "falcon");
    assert_eq!(
        json["devices"][0],
        serde_json::json!({"id": "cc", "kind": "cover calibrator"})
    );
    assert_eq!(json["devices"][5]["kind"], "camera");
}

#[tokio::test]
async fn get_train_info_names_the_other_trains_its_terminal_focuser_moves() {
    use super::built_in::trains::GetTrainInfoParams;
    // The guiding train's only focuser is the imaging train's: a
    // training run on it would move the imaging train's focus.
    let equipment: crate::config::EquipmentConfig = serde_json::from_value(serde_json::json!({
        "cameras": [
            {"id": "cam", "alpaca_url": "http://localhost:1"},
            {"id": "guide-cam", "alpaca_url": "http://localhost:1"}
        ],
        "focusers": [{"id": "foc", "alpaca_url": "http://localhost:1"}],
        "mount": {"alpaca_url": "http://localhost:1", "guiding": {"url": "http://127.0.0.1:1"}},
        "optical_trains": [
            {"id": "main", "devices": ["foc", "cam"]},
            {"id": "guide", "purpose": "guiding", "devices": ["foc", "guide-cam"]}
        ]
    }))
    .unwrap();
    let handler = test_handler(filter_wheel_registry(Arc::new(MockFilterWheel::default())))
        .with_trains(crate::equipment::trains::TrainModel::try_from_equipment(&equipment).unwrap());
    for (train_id, shared_with) in [("guide", "main"), ("main", "guide")] {
        let json = success_json(
            handler
                .get_train_info(Parameters(GetTrainInfoParams {
                    train_id: train_id.into(),
                }))
                .await
                .unwrap(),
        );
        assert_eq!(json["terminal_focuser_id"], "foc", "{train_id}");
        assert_eq!(
            json["terminal_focuser_shared_with"],
            serde_json::json!([shared_with]),
            "{train_id}"
        );
    }
}

#[tokio::test]
async fn get_train_info_reports_null_for_absent_or_ambiguous_members() {
    use super::built_in::trains::GetTrainInfoParams;
    let handler = test_handler(filter_wheel_registry(Arc::new(MockFilterWheel::default())))
        .with_trains(wheel_trains());
    let json = success_json(
        handler
            .get_train_info(Parameters(GetTrainInfoParams {
                train_id: "two-wheels".into(),
            }))
            .await
            .unwrap(),
    );
    // Two wheels: no sole wheel, so both wheel fields are null; no
    // calibrator, no focuser, no rotator, no focal length.
    assert!(json["filter_wheel_id"].is_null(), "{json}");
    assert!(json["filters"].is_null(), "{json}");
    assert!(json["calibrator_id"].is_null(), "{json}");
    assert!(json["rotator_id"].is_null(), "{json}");
    assert!(json["focal_length_mm"].is_null(), "{json}");
    assert_eq!(json["focusers"], serde_json::json!([]));
    assert!(json["terminal_focuser_id"].is_null(), "{json}");
    assert_eq!(json["terminal_focuser_shared_with"], serde_json::json!([]));
    assert_eq!(json["purpose"], "imaging");

    let result = handler
        .get_train_info(Parameters(GetTrainInfoParams {
            train_id: "nope".into(),
        }))
        .await;
    assert_tool_error(result, "train not found: nope");
}

/// A registry for the optics block: a camera with (or without) a cached
/// pixel size, a focuser with (or without) a cached step size and a
/// configured `microns_per_step`, and a wheel whose second filter
/// carries a wavelength.
fn optics_registry(
    pixel_size_x_um: Option<f64>,
    step_size_um: Option<f64>,
    microns_per_step: Option<f64>,
) -> crate::equipment::EquipmentRegistry {
    let mut registry = camera_registry_with_meta(
        Arc::new(MockCamera::default()),
        CachedCameraMeta {
            pixel_size_x_um,
            ..Default::default()
        },
    );
    registry.focusers.push(crate::equipment::FocuserEntry {
        id: "foc".to_string(),
        config: crate::config::FocuserConfig {
            id: "foc".to_string(),
            alpaca_url: "http://localhost:1".to_string(),
            device_number: 0,
            unique_id: None,
            min_position: None,
            max_position: None,
            steps_per_sec: crate::config::focuser::FocuserStepsPerSec::default(),
            backlash: None,
            microns_per_step: microns_per_step
                .map(|um| crate::config::focuser::MicronsPerStep::try_new(um).unwrap()),
            auth: None,
        },
        session: crate::equipment::DeviceSession::connected_with(
            Arc::new(MockFocuser::default()),
            crate::equipment::FocuserInvariants {
                step_size_um,
                max_step: None,
                ..Default::default()
            },
        ),
        slot: crate::equipment::DeviceSlot::default(),
    });
    registry
        .filter_wheels
        .push(crate::equipment::FilterWheelEntry {
            id: "fw".to_string(),
            config: crate::config::FilterWheelConfig {
                id: "fw".to_string(),
                alpaca_url: "http://localhost:1".to_string(),
                device_number: 0,
                unique_id: None,
                filters: vec![
                    "Lum".into(),
                    crate::config::filter_wheel::FilterEntry::Detailed(
                        crate::config::filter_wheel::FilterDetail {
                            name: "Ha".to_string(),
                            wavelength_nm: crate::config::filter_wheel::WavelengthNm::try_new(
                                656.0,
                            )
                            .unwrap(),
                        },
                    ),
                ],
                auth: None,
            },
            session: crate::equipment::DeviceSession::connected_with(
                Arc::new(MockFilterWheel::default()),
                crate::equipment::FilterWheelInvariants::default(),
            ),
            slot: crate::equipment::DeviceSlot::default(),
        });
    registry
}

/// `main` = [foc, fw, cam] with the given optical facts.
fn optics_trains(
    focal_length_mm: Option<f64>,
    aperture_mm: Option<f64>,
) -> crate::equipment::trains::TrainModel {
    let mut train = serde_json::json!({"id": "main", "devices": ["foc", "fw", "cam"]});
    if let Some(focal_length) = focal_length_mm {
        train["focal_length_mm"] = serde_json::json!(focal_length);
    }
    if let Some(aperture) = aperture_mm {
        train["aperture_mm"] = serde_json::json!(aperture);
    }
    let equipment: crate::config::EquipmentConfig = serde_json::from_value(serde_json::json!({
        "cameras": [{"id": "cam", "alpaca_url": "http://localhost:1"}],
        "focusers": [{"id": "foc", "alpaca_url": "http://localhost:1"}],
        "filter_wheels": [{"id": "fw", "alpaca_url": "http://localhost:1",
                           "filters": ["Lum", {"name": "Ha", "wavelength_nm": 656.0}]}],
        "optical_trains": [train]
    }))
    .unwrap();
    crate::equipment::trains::TrainModel::try_from_equipment(&equipment).unwrap()
}

#[tokio::test]
async fn get_train_info_reports_the_optics_from_config_and_the_cached_reads() {
    use super::built_in::trains::GetTrainInfoParams;
    // The configured microns_per_step wins over the driver's StepSize.
    let handler = test_handler(optics_registry(Some(3.76), Some(20.0), Some(2.5)))
        .with_trains(optics_trains(Some(1000.0), Some(200.0)));
    let json = success_json(
        handler
            .get_train_info(Parameters(GetTrainInfoParams {
                train_id: "main".into(),
            }))
            .await
            .unwrap(),
    );
    let optics = &json["optics"];
    assert_eq!(optics["focal_length_mm"], 1000.0);
    assert_eq!(optics["aperture_mm"], 200.0);
    assert_eq!(optics["focal_ratio"], 5.0);
    assert_eq!(optics["pixel_size_um"], 3.76);
    let scale = optics["pixel_scale_arcsec_per_pixel"].as_f64().unwrap();
    assert!((scale - 206.265 * 3.76 / 1000.0).abs() < 1e-12, "{scale}");
    assert_eq!(optics["microns_per_step"], 2.5);
    assert_eq!(json["filters"], serde_json::json!(["Lum", "Ha"]));
    assert_eq!(
        json["filter_wavelengths_nm"],
        serde_json::json!({"Lum": null, "Ha": 656.0})
    );
}

#[tokio::test]
async fn get_train_info_falls_back_to_the_cached_step_size_and_nulls_unknown_optics() {
    use super::built_in::trains::GetTrainInfoParams;
    // No configured microns_per_step: the driver's StepSize stands in.
    // No pixel size and no aperture: the derivations are null, and so
    // are their inputs — present, never absent.
    let handler = test_handler(optics_registry(None, Some(20.0), None))
        .with_trains(optics_trains(Some(1000.0), None));
    let json = success_json(
        handler
            .get_train_info(Parameters(GetTrainInfoParams {
                train_id: "main".into(),
            }))
            .await
            .unwrap(),
    );
    let optics = json["optics"].as_object().unwrap();
    assert_eq!(optics["microns_per_step"], 20.0);
    assert_eq!(optics["focal_length_mm"], 1000.0);
    for field in [
        "aperture_mm",
        "focal_ratio",
        "pixel_size_um",
        "pixel_scale_arcsec_per_pixel",
    ] {
        assert!(optics.contains_key(field), "{field} must be present");
        assert!(optics[field].is_null(), "{field} must be null: {json}");
    }

    // A driver reporting a zero pixel size is as unknown as no read.
    let handler = test_handler(optics_registry(Some(0.0), None, None))
        .with_trains(optics_trains(Some(1000.0), Some(200.0)));
    let json = success_json(
        handler
            .get_train_info(Parameters(GetTrainInfoParams {
                train_id: "main".into(),
            }))
            .await
            .unwrap(),
    );
    assert!(json["optics"]["pixel_size_um"].is_null(), "{json}");
    assert!(
        json["optics"]["pixel_scale_arcsec_per_pixel"].is_null(),
        "{json}"
    );
    assert!(json["optics"]["microns_per_step"].is_null(), "{json}");
    assert_eq!(json["optics"]["focal_ratio"], 5.0);
}

/// The reference rig's two trains sharing `eaf`: the guide train's plan
/// is its own focuser through `guide-cam`, the imaging train's `eaf`
/// through `main-cam`, guide-coupled because the guiding train holds
/// `eaf` too.
fn refocus_plan_trains() -> crate::equipment::trains::TrainModel {
    let equipment: crate::config::EquipmentConfig = serde_json::from_value(serde_json::json!({
        "cameras": [
            {"id": "main-cam", "alpaca_url": "http://localhost:1"},
            {"id": "guide-cam", "alpaca_url": "http://localhost:1"},
            {"id": "solo-cam", "alpaca_url": "http://localhost:1"}
        ],
        "focusers": [
            {"id": "eaf", "alpaca_url": "http://localhost:1"},
            {"id": "guide-foc", "alpaca_url": "http://localhost:1"}
        ],
        "mount": {"alpaca_url": "http://localhost:1", "guiding": {"url": "http://127.0.0.1:1"}},
        "optical_trains": [
            {"id": "main", "purpose": "imaging", "devices": ["eaf", "main-cam"]},
            {"id": "guide", "purpose": "guiding", "devices": ["eaf", "guide-foc", "guide-cam"]},
            {"id": "solo", "devices": ["solo-cam"]}
        ]
    }))
    .unwrap();
    crate::equipment::trains::TrainModel::try_from_equipment(&equipment).unwrap()
}

#[tokio::test]
async fn get_refocus_plan_answers_the_trains_own_focuser_and_marks_the_guide_coupling() {
    use super::built_in::trains::GetRefocusPlanParams;
    let handler = test_handler(filter_wheel_registry(Arc::new(MockFilterWheel::default())))
        .with_trains(refocus_plan_trains());
    let json = success_json(
        handler
            .get_refocus_plan(Parameters(GetRefocusPlanParams {
                train_id: "guide".into(),
            }))
            .await
            .unwrap(),
    );
    assert_eq!(
        json,
        serde_json::json!({
            "train_id": "guide",
            "guide_coupled": false,
            "steps": [
                {"focuser_id": "guide-foc", "run_train_id": "guide",
                 "camera_id": "guide-cam"}
            ]
        })
    );

    let json = success_json(
        handler
            .get_refocus_plan(Parameters(GetRefocusPlanParams {
                train_id: "main".into(),
            }))
            .await
            .unwrap(),
    );
    assert_eq!(json["guide_coupled"], true);
    assert_eq!(json["steps"].as_array().unwrap().len(), 1);
    assert_eq!(json["steps"][0]["camera_id"], "main-cam");
}

#[tokio::test]
async fn get_refocus_plan_rejects_an_unknown_train_and_one_without_focusers() {
    use super::built_in::trains::GetRefocusPlanParams;
    let handler = test_handler(filter_wheel_registry(Arc::new(MockFilterWheel::default())))
        .with_trains(refocus_plan_trains());
    let result = handler
        .get_refocus_plan(Parameters(GetRefocusPlanParams {
            train_id: "nope".into(),
        }))
        .await;
    assert_tool_error(result, "train not found: nope");
    let result = handler
        .get_refocus_plan(Parameters(GetRefocusPlanParams {
            train_id: "solo".into(),
        }))
        .await;
    assert_tool_error(result, "train 'solo' has no focusers");
}

#[tokio::test]
async fn get_refocus_plan_refuses_a_guiding_train_without_a_focuser_of_its_own() {
    use super::built_in::trains::GetRefocusPlanParams;
    let equipment: crate::config::EquipmentConfig = serde_json::from_value(serde_json::json!({
        "cameras": [
            {"id": "main-cam", "alpaca_url": "http://localhost:1"},
            {"id": "guide-cam", "alpaca_url": "http://localhost:1"}
        ],
        "focusers": [{"id": "eaf", "alpaca_url": "http://localhost:1"}],
        "mount": {"alpaca_url": "http://localhost:1", "guiding": {"url": "http://127.0.0.1:1"}},
        "optical_trains": [
            {"id": "main", "purpose": "imaging", "devices": ["eaf", "main-cam"]},
            {"id": "guide", "purpose": "guiding", "devices": ["eaf", "guide-cam"]}
        ]
    }))
    .unwrap();
    let handler = test_handler(filter_wheel_registry(Arc::new(MockFilterWheel::default())))
        .with_trains(crate::equipment::trains::TrainModel::try_from_equipment(&equipment).unwrap());
    let result = handler
        .get_refocus_plan(Parameters(GetRefocusPlanParams {
            train_id: "guide".into(),
        }))
        .await;
    assert_tool_error(
        result,
        "guiding train 'guide' has no focuser of its own: its terminal focuser 'eaf' is in \
         train 'main', whose sweep focuses it",
    );
}

// -----------------------------------------------------------------------
// get_camera_info — gain / offset
// -----------------------------------------------------------------------

#[tokio::test]
async fn get_camera_info_reports_gain_and_offset_from_the_device() {
    let cam = MockCamera {
        gain: Some(120),
        offset: Some(30),
        ..Default::default()
    };
    let handler = test_handler(camera_registry(Arc::new(cam)));
    let json = success_json(
        handler
            .get_camera_info(Parameters(CameraIdParams {
                camera_id: "cam".into(),
            }))
            .await
            .unwrap(),
    );
    assert_eq!(json["gain"], 120);
    assert_eq!(json["offset"], 30);
}

#[tokio::test]
async fn get_camera_info_reports_null_gain_and_offset_when_the_driver_lacks_them() {
    // The mock's default answers ASCOM NOT_IMPLEMENTED for both, the
    // shape of a CCD driver without a gain property: the fields are
    // present and null, and the call still succeeds.
    let handler = test_handler(camera_registry(Arc::new(MockCamera::default())));
    let json = success_json(
        handler
            .get_camera_info(Parameters(CameraIdParams {
                camera_id: "cam".into(),
            }))
            .await
            .unwrap(),
    );
    assert!(
        json.get("gain").is_some_and(serde_json::Value::is_null),
        "{json}"
    );
    assert!(
        json.get("offset").is_some_and(serde_json::Value::is_null),
        "{json}"
    );
}

#[tokio::test]
async fn get_camera_info_fails_loud_when_the_gain_read_errors() {
    // A camera that has a gain property but cannot be read right now
    // is a tool error, never a null — a transport blip must not be
    // persisted as "this camera has no gain".
    let cam = MockCamera {
        fail_gain: true,
        ..Default::default()
    };
    let handler = test_handler(camera_registry(Arc::new(cam)));
    let result = handler
        .get_camera_info(Parameters(CameraIdParams {
            camera_id: "cam".into(),
        }))
        .await;
    assert_tool_error(result, "failed to read gain: ");
}

// -----------------------------------------------------------------------
// get_camera_info — ccd_temperature_c
// -----------------------------------------------------------------------

#[tokio::test]
async fn get_camera_info_reports_the_sensor_temperature() {
    let cam = MockCamera {
        ccd_temperature: Some(-10.4),
        ..Default::default()
    };
    let handler = test_handler(camera_registry(Arc::new(cam)));
    let json = success_json(
        handler
            .get_camera_info(Parameters(CameraIdParams {
                camera_id: "cam".into(),
            }))
            .await
            .unwrap(),
    );
    assert_eq!(json["ccd_temperature_c"], -10.4);
}

#[tokio::test]
async fn get_camera_info_fails_on_a_temperature_no_sensor_can_have() {
    // A failed read, as for capture: never the `null` that means the
    // driver does not implement the property.
    for reading in TEMPERATURES_NO_SENSOR_CAN_HAVE {
        let cam = MockCamera {
            ccd_temperature: Some(reading),
            ..Default::default()
        };
        let handler = test_handler(camera_registry(Arc::new(cam)));
        let result = handler
            .get_camera_info(Parameters(CameraIdParams {
                camera_id: "cam".into(),
            }))
            .await;
        assert_tool_error(
            result,
            &format!("failed to read CCDTemperature: answered {reading} °C, a temperature no sensor can have"),
        );
    }
}

// -----------------------------------------------------------------------
// get_camera_info — exposure_range fallback
// -----------------------------------------------------------------------

#[tokio::test]
async fn test_get_camera_info_exposure_range_fallback() {
    let cam = MockCamera {
        fail_exposure_range: true,
        ..Default::default()
    };
    let handler = test_handler(camera_registry(Arc::new(cam)));
    let result = handler
        .get_camera_info(Parameters(CameraIdParams {
            camera_id: "cam".into(),
        }))
        .await;
    // This is a soft failure — it falls back to defaults, so the call succeeds
    let call_result = result.unwrap();
    assert!(!call_result.is_error.unwrap_or(false));
    let text = call_result
        .content
        .first()
        .and_then(|c| c.as_text())
        .map_or("", |tc| tc.text.as_str());
    let json: serde_json::Value = serde_json::from_str(text).unwrap();
    assert_eq!(json["exposure_min"], "1ms");
    assert_eq!(json["exposure_max"], "1h");
}

// -----------------------------------------------------------------------
// set_filter — polling error
// -----------------------------------------------------------------------

/// A wheel that cannot be read before the write is written all the
/// same, and the read that fails after it is the answer.
#[tokio::test(start_paused = true)]
async fn test_set_filter_polling_error() {
    let fw = Arc::new(MockFilterWheel {
        fail_position_poll: true,
        ..Default::default()
    });
    let handler = handler_with_wheel(&fw);
    let result = handler
        .set_filter_inner(set_filter_to("Lum"), &Cancel::never())
        .await;
    assert_tool_error(result, "error waiting for filter wheel");
    assert_eq!(*fw.writes.lock().unwrap(), vec![(0, 0)]);
}

// -----------------------------------------------------------------------
// get_filter — errors
// -----------------------------------------------------------------------

#[tokio::test]
async fn test_get_filter_position_error() {
    let fw = MockFilterWheel {
        fail_position_poll: true,
        ..Default::default()
    };
    let handler = test_handler(filter_wheel_registry(Arc::new(fw)));
    let result = handler
        .get_filter(Parameters(FilterWheelIdParams {
            filter_wheel_id: "fw".into(),
        }))
        .await;
    assert_tool_error(result, "failed to get filter position");
}

#[tokio::test]
async fn test_get_filter_wheel_moving() {
    let fw = MockFilterWheel {
        report_moving: true,
        ..Default::default()
    };
    let handler = test_handler(filter_wheel_registry(Arc::new(fw)));
    let result = handler
        .get_filter(Parameters(FilterWheelIdParams {
            filter_wheel_id: "fw".into(),
        }))
        .await;
    assert_tool_error(result, "filter wheel is moving");
}

// -----------------------------------------------------------------------
// Timeout tests (use tokio::time::pause to fast-forward)
// -----------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn test_close_cover_timeout() {
    let cc = MockCoverCalibrator {
        stuck_cover_moving: true,
        ..Default::default()
    };
    let handler = test_handler(calibrator_registry(Arc::new(cc)));
    let result = handler
        .close_cover_inner(
            CalibratorIdParams {
                calibrator_id: Some("cc".into()),
                train_id: None,
                lease_id: None,
            },
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "timeout waiting for cover to close");
}

#[tokio::test(start_paused = true)]
async fn test_open_cover_timeout() {
    let cc = MockCoverCalibrator {
        stuck_cover_moving: true,
        ..Default::default()
    };
    let handler = test_handler(calibrator_registry(Arc::new(cc)));
    let result = handler
        .open_cover_inner(
            CalibratorIdParams {
                calibrator_id: Some("cc".into()),
                train_id: None,
                lease_id: None,
            },
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "timeout waiting for cover to open");
}

#[tokio::test]
async fn test_open_cover_polling_error() {
    let cc = MockCoverCalibrator {
        fail_cover_state_poll: true,
        ..Default::default()
    };
    let handler = test_handler(calibrator_registry(Arc::new(cc)));
    let result = handler
        .open_cover_inner(
            CalibratorIdParams {
                calibrator_id: Some("cc".into()),
                train_id: None,
                lease_id: None,
            },
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "error polling cover state");
}

#[tokio::test(start_paused = true)]
async fn test_calibrator_on_timeout() {
    let cc = MockCoverCalibrator {
        stuck_calibrator_not_ready: true,
        ..Default::default()
    };
    let handler = test_handler(calibrator_registry(Arc::new(cc)));
    let result = handler
        .calibrator_on_inner(
            CalibratorOnParams {
                calibrator_id: Some("cc".into()),
                train_id: None,
                brightness: Some(100),
                lease_id: None,
            },
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "timeout waiting for calibrator to become ready");
}

#[tokio::test]
async fn test_calibrator_on_polling_error() {
    let cc = MockCoverCalibrator {
        fail_calibrator_state_poll: true,
        ..Default::default()
    };
    let handler = test_handler(calibrator_registry(Arc::new(cc)));
    let result = handler
        .calibrator_on_inner(
            CalibratorOnParams {
                calibrator_id: Some("cc".into()),
                train_id: None,
                brightness: Some(100),
                lease_id: None,
            },
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "error polling calibrator state");
}

#[tokio::test(start_paused = true)]
async fn test_calibrator_off_timeout() {
    let cc = MockCoverCalibrator {
        stuck_calibrator_not_ready: true,
        ..Default::default()
    };
    let handler = test_handler(calibrator_registry(Arc::new(cc)));
    let result = handler
        .calibrator_off_inner(
            CalibratorIdParams {
                calibrator_id: Some("cc".into()),
                train_id: None,
                lease_id: None,
            },
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "timeout waiting for calibrator to turn off");
}

#[tokio::test]
async fn test_calibrator_off_polling_error() {
    let cc = MockCoverCalibrator {
        fail_calibrator_state_poll: true,
        ..Default::default()
    };
    let handler = test_handler(calibrator_registry(Arc::new(cc)));
    let result = handler
        .calibrator_off_inner(
            CalibratorIdParams {
                calibrator_id: Some("cc".into()),
                train_id: None,
                lease_id: None,
            },
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "error polling calibrator state");
}

// -----------------------------------------------------------------------
// compute_image_stats error paths
// -----------------------------------------------------------------------

#[tokio::test]
async fn test_compute_image_stats_bad_fits() {
    // Write a non-FITS file so read_fits_pixels fails inside spawn_blocking
    let dir = tempfile::tempdir().unwrap();
    let bad_file = dir.path().join("bad.fits");
    std::fs::write(&bad_file, b"not a fits file").unwrap();

    let handler = test_handler(crate::equipment::EquipmentRegistry {
        safety_monitors: vec![],
        cameras: vec![],
        filter_wheels: vec![],
        cover_calibrators: vec![],
        focusers: vec![],
        mount: None,
        ..Default::default()
    });
    let result = handler
        .compute_image_stats(Parameters(ComputeImageStatsParams {
            image_path: Some(bad_file.to_string_lossy().to_string()),
            document_id: None,
        }))
        .await;
    assert_tool_error(result, "failed to compute stats");
}

#[tokio::test]
async fn test_compute_image_stats_missing_arguments() {
    // Pins the validation contract of rp.md § Built-in Tools ("document_id
    // or image_path"): callers must supply at least one. Mirrors the
    // missing-args branch tested for measure_basic / estimate_background.
    let handler = test_handler(crate::equipment::EquipmentRegistry {
        safety_monitors: vec![],
        cameras: vec![],
        filter_wheels: vec![],
        cover_calibrators: vec![],
        focusers: vec![],
        mount: None,
        ..Default::default()
    });
    let result = handler
        .compute_image_stats(Parameters(ComputeImageStatsParams {
            document_id: None,
            image_path: None,
        }))
        .await;
    assert_tool_error(result, "image_path");
}

#[tokio::test]
async fn test_compute_image_stats_persists_section_via_document_id() {
    // Pins the persistence contract of rp.md § Image Statistics Tool
    // Details: when called with a `document_id` that resolves through
    // the cache, the computed stats are written into the exposure
    // document as an `image_stats` section. Mirrors the section-persistence test
    // shape used by the other imaging tools (measure_basic ->
    // image_analysis, estimate_background -> background, etc).
    let temp = tempfile::tempdir().unwrap();
    let cache = ImageCache::new(64, 4, temp.path().to_path_buf(), 0);

    // Pixels chosen so the resulting stats are unambiguous: pixel_count = 4,
    // min = 100, max = 400, median = (200 + 300) / 2 = 250, mean = 250.0.
    let pixel_buf: Vec<u16> = vec![100, 200, 300, 400];
    let cached_pixels = CachedPixels::from_u16_pixels(pixel_buf, 2, 2).unwrap();

    let document_id = "doc-image-stats-1".to_string();
    let uuid8 = "doc-imgs"; // 8-char-stable suffix for the on-disk basename.
    let file_path = temp
        .path()
        .join(format!("{uuid8}.fits"))
        .to_string_lossy()
        .into_owned();

    let doc = ExposureDocument {
        binning: None,
        target: None,
        frame_type: None,
        id: document_id.clone(),
        captured_at: "2026-05-08T00:00:00Z".to_string(),
        file_path: file_path.clone(),
        width: 2,
        height: 2,
        camera_id: Some("cam".into()),
        duration: Some(Duration::from_millis(100)),
        max_adu: Some(65535),
        cooler_setpoint_c: None,
        sensor_temperature_c: None,
        optics: None,
        sections: serde_json::Map::new(),
        ..ExposureDocument::default()
    };

    cache.insert(
        &document_id,
        crate::persistence::CachedImage::new(
            cached_pixels,
            2,
            2,
            std::path::PathBuf::from(&file_path),
            65535,
            doc,
        ),
    );

    let handler = McpHandler::new(
        Arc::new(crate::equipment::EquipmentRegistry {
            safety_monitors: vec![],
            cameras: vec![],
            filter_wheels: vec![],
            cover_calibrators: vec![],
            focusers: vec![],
            mount: None,
            ..Default::default()
        }),
        Arc::new(crate::events::EventBus::from_config(&[], None).unwrap()),
        SessionConfig {
            data_directory: temp.path().to_string_lossy().to_string(),
        },
        cache.clone(),
        None,
    );

    let call_result = handler
        .compute_image_stats(Parameters(ComputeImageStatsParams {
            document_id: Some(document_id.clone()),
            image_path: None,
        }))
        .await
        .unwrap();
    assert!(!call_result.is_error.unwrap_or(false));

    let payload_text = call_result
        .content
        .first()
        .and_then(|c| c.as_text())
        .map(|tc| tc.text.clone())
        .unwrap();
    let payload: serde_json::Value = serde_json::from_str(&payload_text).unwrap();
    assert_eq!(payload["pixel_count"], 4);
    assert_eq!(payload["min_adu"], 100);
    assert_eq!(payload["max_adu"], 400);
    assert_eq!(payload["median_adu"], 250);
    assert!((payload["mean_adu"].as_f64().unwrap() - 250.0).abs() < 1e-9);

    let updated = cache
        .resolve_document(&document_id)
        .await
        .expect("document should resolve from cache after compute_image_stats")
        .document;
    let section = updated
        .sections
        .get("image_stats")
        .expect("image_stats section must be persisted when document_id is supplied");
    assert_eq!(section["pixel_count"], 4);
    assert_eq!(section["min_adu"], 100);
    assert_eq!(section["max_adu"], 400);
    assert_eq!(section["median_adu"], 250);
}

// -----------------------------------------------------------------------
// set_filter — filter not found
// -----------------------------------------------------------------------

#[tokio::test]
async fn test_set_filter_filter_not_found() {
    let fw = MockFilterWheel::default();
    let handler = test_handler(filter_wheel_registry(Arc::new(fw)));
    let result = handler
        .set_filter_inner(
            SetFilterParams {
                filter_wheel_id: Some("fw".into()),
                train_id: None,
                filter_name: "Ultraviolet".into(), // not in mock's filter list
                lease_id: None,
            },
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "filter not found");
}

// -----------------------------------------------------------------------
// get_filter — success path
// -----------------------------------------------------------------------

#[tokio::test]
async fn test_get_filter_success() {
    let fw = MockFilterWheel::default(); // position() returns Some(0)
    let handler = test_handler(filter_wheel_registry(Arc::new(fw)));
    let result = handler
        .get_filter(Parameters(FilterWheelIdParams {
            filter_wheel_id: "fw".into(),
        }))
        .await;
    let call_result = result.unwrap();
    assert!(!call_result.is_error.unwrap_or(false));
    let text = call_result
        .content
        .first()
        .and_then(|c| c.as_text())
        .map_or("", |tc| tc.text.as_str());
    let json: serde_json::Value = serde_json::from_str(text).unwrap();
    assert_eq!(json["filter_name"], "Lum");
    assert_eq!(json["position"], 0);
}

// -----------------------------------------------------------------------
// CoverCalibrator success paths (covers resolve_device! macro lines)
// -----------------------------------------------------------------------

#[tokio::test]
async fn test_close_cover_success() {
    let cc = MockCoverCalibrator::default(); // cover_state returns Closed
    let handler = test_handler(calibrator_registry(Arc::new(cc)));
    let result = handler
        .close_cover_inner(
            CalibratorIdParams {
                calibrator_id: Some("cc".into()),
                train_id: None,
                lease_id: None,
            },
            &Cancel::never(),
        )
        .await;
    let call_result = result.unwrap();
    assert!(!call_result.is_error.unwrap_or(false));
}

#[tokio::test]
async fn test_get_cover_state_reports_the_state_name() {
    let cc = MockCoverCalibrator::default(); // cover_state returns Closed
    let handler = test_handler(calibrator_registry(Arc::new(cc)));
    let result = handler
        .get_cover_state(Parameters(CoverStateParams {
            calibrator_id: Some("cc".into()),
            train_id: None,
        }))
        .await;
    let body = ok_text(result.unwrap());
    assert_eq!(body["cover_state"], "Closed");
}

#[tokio::test]
async fn test_get_cover_state_reports_a_moving_cover() {
    let cc = MockCoverCalibrator {
        stuck_cover_moving: true,
        ..Default::default()
    };
    let handler = test_handler(calibrator_registry(Arc::new(cc)));
    let result = handler
        .get_cover_state(Parameters(CoverStateParams {
            calibrator_id: Some("cc".into()),
            train_id: None,
        }))
        .await;
    let body = ok_text(result.unwrap());
    assert_eq!(body["cover_state"], "Moving");
}

#[tokio::test]
async fn test_get_cover_state_read_error() {
    let cc = MockCoverCalibrator {
        fail_cover_state_poll: true,
        ..Default::default()
    };
    let handler = test_handler(calibrator_registry(Arc::new(cc)));
    let result = handler
        .get_cover_state(Parameters(CoverStateParams {
            calibrator_id: Some("cc".into()),
            train_id: None,
        }))
        .await;
    assert_tool_error(result, "failed to read cover state");
}

// -----------------------------------------------------------------------
// Focuser tests
// -----------------------------------------------------------------------

fn ok_text(call_result: CallToolResult) -> serde_json::Value {
    assert!(
        !call_result.is_error.unwrap_or(false),
        "expected success, got error: {:?}",
        call_result.content
    );
    let text = call_result
        .content
        .first()
        .and_then(|c| c.as_text())
        .map_or("", |tc| tc.text.as_str());
    serde_json::from_str(text).expect("valid JSON")
}

#[tokio::test]
async fn test_move_focuser_success() {
    let foc = MockFocuser {
        position_value: 4321,
        ..Default::default()
    };
    let handler = test_handler(focuser_registry(Arc::new(foc), None, None));
    let result = handler
        .move_focuser_inner(
            MoveFocuserParams {
                focuser_id: "foc".into(),
                position: 4321,
                lease_id: None,
            },
            None,
            &Cancel::never(),
        )
        .await
        .unwrap();
    let json = ok_text(result);
    assert_eq!(json["actual_position"], 4321);
    assert_eq!(json["focuser_id"], "foc");
}

#[tokio::test]
async fn test_move_focuser_not_found() {
    let foc = MockFocuser::default();
    let handler = test_handler(focuser_registry(Arc::new(foc), None, None));
    let result = handler
        .move_focuser_inner(
            MoveFocuserParams {
                focuser_id: "missing".into(),
                position: 100,
                lease_id: None,
            },
            None,
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "focuser not found");
}

#[tokio::test]
async fn test_move_focuser_below_min_position() {
    let foc = MockFocuser::default();
    let handler = test_handler(focuser_registry(Arc::new(foc), Some(1000), Some(9000)));
    let result = handler
        .move_focuser_inner(
            MoveFocuserParams {
                focuser_id: "foc".into(),
                position: 500,
                lease_id: None,
            },
            None,
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "position out of range");
}

#[tokio::test]
async fn test_move_focuser_above_max_position() {
    let foc = MockFocuser::default();
    let handler = test_handler(focuser_registry(Arc::new(foc), Some(1000), Some(9000)));
    let result = handler
        .move_focuser_inner(
            MoveFocuserParams {
                focuser_id: "foc".into(),
                position: 9500,
                lease_id: None,
            },
            None,
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "position out of range");
}

/// The floor of an absolute focuser's travel is ASCOM's `0`, so a
/// focuser configured without bounds refuses a negative target before
/// commanding anything.
#[tokio::test]
async fn test_move_focuser_below_zero_is_refused_without_configured_bounds() {
    let foc = Arc::new(MockFocuser::default());
    let handler = test_handler(focuser_registry(foc.clone(), None, None));
    let result = handler
        .move_focuser_inner(
            MoveFocuserParams {
                focuser_id: "foc".into(),
                position: -40,
                lease_id: None,
            },
            None,
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "position out of range: -40 < min_position 0");
    assert!(foc.move_targets.lock().unwrap().is_empty());
}

/// The driver's `MaxStep` is the ceiling of a focuser configured
/// without bounds.
#[tokio::test]
async fn test_move_focuser_above_max_step_is_refused_without_configured_bounds() {
    let foc = Arc::new(MockFocuser::default());
    let handler = test_handler(focuser_registry_with_max_step(foc.clone(), 22_000));
    let result = handler
        .move_focuser_inner(
            MoveFocuserParams {
                focuser_id: "foc".into(),
                position: 22_001,
                lease_id: None,
            },
            None,
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "position out of range: 22001 > max_position 22000");
    assert!(foc.move_targets.lock().unwrap().is_empty());
}

#[tokio::test]
async fn test_move_focuser_command_fails() {
    let foc = MockFocuser {
        fail_move: true,
        ..Default::default()
    };
    let handler = test_handler(focuser_registry(Arc::new(foc), None, None));
    let result = handler
        .move_focuser_inner(
            MoveFocuserParams {
                focuser_id: "foc".into(),
                position: 1000,
                lease_id: None,
            },
            None,
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "failed to move focuser");
}

#[tokio::test]
async fn test_move_focuser_is_moving_poll_fails() {
    let foc = MockFocuser {
        fail_is_moving: true,
        ..Default::default()
    };
    let handler = test_handler(focuser_registry(Arc::new(foc), None, None));
    let result = handler
        .move_focuser_inner(
            MoveFocuserParams {
                focuser_id: "foc".into(),
                position: 1000,
                lease_id: None,
            },
            None,
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "error polling focuser is_moving");
}

#[tokio::test]
async fn test_move_focuser_position_read_fails() {
    let foc = MockFocuser {
        fail_position: true,
        ..Default::default()
    };
    let handler = test_handler(focuser_registry(Arc::new(foc), None, None));
    let result = handler
        .move_focuser_inner(
            MoveFocuserParams {
                focuser_id: "foc".into(),
                position: 1000,
                lease_id: None,
            },
            None,
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "failed to read focuser position");
}

/// `is_moving()` stays `true`, the predicted deadline expires, and the
/// move returns the timeout error. With current 0 → target 1000 at the
/// default 500 steps/s the deadline is `max(2 s × 2, 5 s floor) = 5 s`, so
/// the failure lands far under the 120 s fallback ceiling — proof the
/// deadline scales with the move. `start_paused` auto-advances virtual time.
#[tokio::test(start_paused = true)]
async fn test_move_focuser_timeout() {
    let foc = MockFocuser {
        stuck_moving: true,
        ..Default::default()
    };
    let handler = test_handler(focuser_registry(Arc::new(foc), None, None));
    let started_at = tokio::time::Instant::now();
    let result = handler
        .move_focuser_inner(
            MoveFocuserParams {
                focuser_id: "foc".into(),
                position: 1000,
                lease_id: None,
            },
            None,
            &Cancel::never(),
        )
        .await;
    let elapsed = started_at.elapsed();
    assert_tool_error(result, "timeout waiting for focuser to settle");
    assert!(
        elapsed < Duration::from_mins(1),
        "a short move should hit its computed ~5 s deadline, not the 120 s \
         fallback ceiling; elapsed {elapsed:?}"
    );
}

#[tokio::test]
async fn test_move_focuser_not_connected() {
    let registry = crate::equipment::EquipmentRegistry {
        safety_monitors: vec![],
        cameras: vec![],
        filter_wheels: vec![],
        cover_calibrators: vec![],
        focusers: vec![crate::equipment::FocuserEntry {
            id: "foc".to_string(),
            config: crate::config::FocuserConfig {
                microns_per_step: None,
                id: "foc".to_string(),
                alpaca_url: "http://localhost:1".to_string(),
                device_number: 0,
                unique_id: None,
                min_position: None,
                max_position: None,
                steps_per_sec: crate::config::focuser::FocuserStepsPerSec::default(),
                backlash: None,
                auth: None,
            },
            session: crate::equipment::DeviceSession::disconnected(),
            slot: crate::equipment::DeviceSlot::default(),
        }],
        mount: None,
        ..Default::default()
    };
    let handler = test_handler(registry);
    let result = handler
        .move_focuser_inner(
            MoveFocuserParams {
                focuser_id: "foc".into(),
                position: 1000,
                lease_id: None,
            },
            None,
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "focuser not connected");
}

#[tokio::test]
async fn test_get_focuser_position_success() {
    let foc = MockFocuser {
        position_value: 12345,
        ..Default::default()
    };
    let handler = test_handler(focuser_registry(Arc::new(foc), None, None));
    let result = handler
        .get_focuser_position(Parameters(FocuserIdParams {
            focuser_id: "foc".into(),
        }))
        .await
        .unwrap();
    let json = ok_text(result);
    assert_eq!(json["position"], 12345);
}

#[tokio::test]
async fn test_get_focuser_position_reports_configured_bounds_and_backlash() {
    use crate::config::focuser::BacklashApproach;
    let foc = MockFocuser {
        position_value: 12345,
        ..Default::default()
    };
    let handler = test_handler(focuser_registry_with_backlash(
        Arc::new(foc),
        Some(1000),
        Some(60000),
        Some(backlash(BacklashApproach::Out, 100)),
    ));
    let result = handler
        .get_focuser_position(Parameters(FocuserIdParams {
            focuser_id: "foc".into(),
        }))
        .await
        .unwrap();
    let json = ok_text(result);
    assert_eq!(json["position"], 12345);
    assert_eq!(json["min_position"], 1000);
    assert_eq!(json["max_position"], 60000);
    assert_eq!(
        json["backlash"],
        serde_json::json!({
            "approach": "out",
            "steps": 100,
        })
    );
}

/// A focuser configured without bounds reports the driver's travel,
/// `0` to the `MaxStep` its connect read.
#[tokio::test]
async fn test_get_focuser_position_reports_the_driver_travel_when_the_config_sets_no_bounds() {
    let foc = MockFocuser::default();
    let handler = test_handler(focuser_registry_with_max_step(Arc::new(foc), 22_000));
    let result = handler
        .get_focuser_position(Parameters(FocuserIdParams {
            focuser_id: "foc".into(),
        }))
        .await
        .unwrap();
    let json = ok_text(result);
    assert_eq!(json["min_position"], 0);
    assert_eq!(json["max_position"], 22_000);
}

/// With no configured bounds and no `MaxStep` read, the floor still
/// holds and only the ceiling is unknown. All three keys are present —
/// a caller distinguishes "no ceiling" and "no compensation" from a
/// missing key.
#[tokio::test]
async fn test_get_focuser_position_reports_no_ceiling_and_null_backlash_when_nothing_sets_them() {
    let foc = MockFocuser::default();
    let handler = test_handler(focuser_registry(Arc::new(foc), None, None));
    let result = handler
        .get_focuser_position(Parameters(FocuserIdParams {
            focuser_id: "foc".into(),
        }))
        .await
        .unwrap();
    let json = ok_text(result);
    assert_eq!(json["min_position"], 0);
    assert_eq!(json.get("max_position"), Some(&serde_json::Value::Null));
    assert_eq!(json.get("backlash"), Some(&serde_json::Value::Null));
}

#[tokio::test]
async fn test_get_focuser_position_not_connected() {
    let registry = crate::equipment::EquipmentRegistry {
        safety_monitors: vec![],
        cameras: vec![],
        filter_wheels: vec![],
        cover_calibrators: vec![],
        focusers: vec![crate::equipment::FocuserEntry {
            id: "foc".to_string(),
            config: crate::config::FocuserConfig {
                microns_per_step: None,
                id: "foc".to_string(),
                alpaca_url: "http://localhost:1".to_string(),
                device_number: 0,
                unique_id: None,
                min_position: None,
                max_position: None,
                steps_per_sec: crate::config::focuser::FocuserStepsPerSec::default(),
                backlash: None,
                auth: None,
            },
            session: crate::equipment::DeviceSession::disconnected(),
            slot: crate::equipment::DeviceSlot::default(),
        }],
        mount: None,
        ..Default::default()
    };
    let handler = test_handler(registry);
    let result = handler
        .get_focuser_position(Parameters(FocuserIdParams {
            focuser_id: "foc".into(),
        }))
        .await;
    assert_tool_error(result, "focuser not connected");
}

/// `Temperature` is independent of `TempCompAvailable`: a focuser may
/// report a temperature reading regardless of whether temperature
/// compensation is available. The mock leaves `temp_comp_available()`
/// at its default `Ok(false)` to make that decoupling explicit.
#[tokio::test]
async fn test_get_focuser_temperature_returns_value() {
    let foc = MockFocuser {
        temperature_value: 12.5,
        ..Default::default()
    };
    let handler = test_handler(focuser_registry(Arc::new(foc), None, None));
    let result = handler
        .get_focuser_temperature(Parameters(FocuserIdParams {
            focuser_id: "foc".into(),
        }))
        .await
        .unwrap();
    let json = ok_text(result);
    assert_eq!(json["temperature_c"], 12.5);
}

/// `Temperature` returning `NOT_IMPLEMENTED` is the only signal that
/// the property is unsupported on this device; the tool surfaces
/// `temperature_c: null` for that exact case.
#[tokio::test]
async fn test_get_focuser_temperature_null_when_not_implemented() {
    let foc = MockFocuser {
        temperature_not_implemented: true,
        ..Default::default()
    };
    let handler = test_handler(focuser_registry(Arc::new(foc), None, None));
    let result = handler
        .get_focuser_temperature(Parameters(FocuserIdParams {
            focuser_id: "foc".into(),
        }))
        .await
        .unwrap();
    let json = ok_text(result);
    assert!(
        json["temperature_c"].is_null(),
        "expected null temperature_c, got {:?}",
        json["temperature_c"]
    );
}

/// Any non-`NOT_IMPLEMENTED` failure from `temperature()` propagates
/// as a tool error rather than being silently coerced to `null`. This
/// pins the asymmetry between "device says I don't have one" and
/// "device tried to read but the read itself failed".
#[tokio::test]
async fn test_get_focuser_temperature_sensor_fails() {
    let foc = MockFocuser {
        fail_temperature: true,
        ..Default::default()
    };
    let handler = test_handler(focuser_registry(Arc::new(foc), None, None));
    let result = handler
        .get_focuser_temperature(Parameters(FocuserIdParams {
            focuser_id: "foc".into(),
        }))
        .await;
    assert_tool_error(result, "failed to read focuser temperature");
}

/// An id rp does not know names itself in the documented phrase,
/// which focus-model's stand-in temperature sensor reads as a mistyped
/// config rather than a missing probe.
#[tokio::test]
async fn test_get_focuser_temperature_names_an_unknown_focuser() {
    let foc = MockFocuser::default();
    let handler = test_handler(focuser_registry(Arc::new(foc), None, None));
    let result = handler
        .get_focuser_temperature(Parameters(FocuserIdParams {
            focuser_id: "missing".into(),
        }))
        .await;
    assert_tool_error(result, "focuser not found: missing");
}

// -----------------------------------------------------------------------
// Mount tool tests — slew / sync_mount / get_mount_position /
// get_tracking / set_tracking. Singular mount, no mount_id parameter.
// -----------------------------------------------------------------------

#[tokio::test]
async fn test_slew_success() {
    let mount = MockTelescope {
        ra_value: 10.6847,
        dec_value: 41.2689,
        ..Default::default()
    };
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    let result = handler
        .slew_inner(
            SlewParams {
                ra: Some(10.6847),
                dec: Some(41.2689),
                settle_after: None,
                lease_id: None,
            },
            None,
            &Cancel::never(),
        )
        .await
        .unwrap();
    let json = ok_text(result);
    assert_eq!(json["actual_ra"], 10.6847);
    assert_eq!(json["actual_dec"], 41.2689);
}

#[tokio::test]
async fn test_slew_no_mount_configured() {
    let handler = test_handler(empty_registry());
    let result = handler
        .slew_inner(
            SlewParams {
                ra: Some(0.0),
                dec: Some(0.0),
                settle_after: None,
                lease_id: None,
            },
            None,
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "no mount configured");
}

#[tokio::test]
async fn test_slew_mount_not_connected() {
    let handler = test_handler(disconnected_mount_registry());
    let result = handler
        .slew_inner(
            SlewParams {
                ra: Some(0.0),
                dec: Some(0.0),
                settle_after: None,
                lease_id: None,
            },
            None,
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "mount not connected");
}

#[tokio::test]
async fn test_slew_missing_ra() {
    let handler = test_handler(mount_registry(Arc::new(MockTelescope::default()), None));
    let result = handler
        .slew_inner(
            SlewParams {
                ra: None,
                dec: Some(0.0),
                settle_after: None,
                lease_id: None,
            },
            None,
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "missing required parameter: ra");
}

#[tokio::test]
async fn test_slew_missing_dec() {
    let handler = test_handler(mount_registry(Arc::new(MockTelescope::default()), None));
    let result = handler
        .slew_inner(
            SlewParams {
                ra: Some(0.0),
                dec: None,
                settle_after: None,
                lease_id: None,
            },
            None,
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "missing required parameter: dec");
}

#[tokio::test]
async fn test_slew_ra_out_of_range() {
    let handler = test_handler(mount_registry(Arc::new(MockTelescope::default()), None));
    let result = handler
        .slew_inner(
            SlewParams {
                ra: Some(25.0),
                dec: Some(0.0),
                settle_after: None,
                lease_id: None,
            },
            None,
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "ra 25 is outside [0, 24)");
}

#[tokio::test]
async fn test_slew_dec_out_of_range() {
    let handler = test_handler(mount_registry(Arc::new(MockTelescope::default()), None));
    let result = handler
        .slew_inner(
            SlewParams {
                ra: Some(0.0),
                dec: Some(91.0),
                settle_after: None,
                lease_id: None,
            },
            None,
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "dec 91 is outside [-90, 90]");
}

/// Models the ASCOM `InvalidOperationException` that fires when
/// `Tracking == false` and the caller invokes
/// `SlewToCoordinatesAsync` — the natural error path, which the design
/// prefers to a magical `ensure_tracking` parameter.
#[tokio::test]
async fn test_slew_alpaca_error_propagates() {
    let mount = MockTelescope {
        fail_slew: true,
        ..Default::default()
    };
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    let result = handler
        .slew_inner(
            SlewParams {
                ra: Some(0.0),
                dec: Some(0.0),
                settle_after: None,
                lease_id: None,
            },
            None,
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "failed to slew");
}

/// Drives the timeout escalation path: `slewing()` returns `true`
/// indefinitely, the predicted deadline expires, `abort_slew()` is
/// called (best-effort, ignored result), and the tool returns the
/// timeout error. With current pointing == target on the mount's side
/// of the pier (travel 0) the deadline floors at `MIN_SLEW_DEADLINE`
/// (30 s), so the test also asserts the failure lands far under the
/// 300 s fallback ceiling — proof the deadline scales with the slew.
/// `start_paused` lets tokio auto-advance virtual time so the test runs
/// in real-time ms.
#[tokio::test(start_paused = true)]
async fn test_slew_timeout_returns_error_after_abort() {
    let mount = MockTelescope {
        stuck_slewing: true,
        side_of_pier_value: Some(ascom_alpaca::api::telescope::PierSide::East),
        ..Default::default()
    };
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    let started_at = tokio::time::Instant::now();
    let result = handler
        .slew_inner(
            SlewParams {
                ra: Some(0.0),
                dec: Some(0.0),
                settle_after: None,
                lease_id: None,
            },
            None,
            &Cancel::never(),
        )
        .await;
    let elapsed = started_at.elapsed();
    assert_tool_error(result, "timeout waiting for mount to settle");
    assert!(
        elapsed < Duration::from_mins(1),
        "a zero-travel slew should hit the ~30 s MIN_SLEW_DEADLINE floor, \
         not the 300 s fallback ceiling; elapsed {elapsed:?}"
    );
}

/// Per-call `settle_after` overrides the config default. Passes
/// `Duration::ZERO` to skip an otherwise-non-zero config value;
/// behavior of the actual sleep is exercised in BDD where
/// wall-clock timing is observable.
#[tokio::test]
async fn test_slew_per_call_settle_overrides_config() {
    let mount = MockTelescope::default();
    let handler = test_handler(mount_registry(
        Arc::new(mount),
        Some(Duration::from_mins(1)),
    ));
    let result = handler
        .slew_inner(
            SlewParams {
                ra: Some(0.0),
                dec: Some(0.0),
                settle_after: Some(Duration::ZERO),
                lease_id: None,
            },
            None,
            &Cancel::never(),
        )
        .await
        .unwrap();
    assert!(!result.is_error.unwrap_or(false));
}

#[tokio::test]
async fn test_sync_mount_success() {
    let mount = MockTelescope::default();
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    let result = handler
        .sync_mount(Parameters(SyncMountParams {
            ra: Some(0.0),
            dec: Some(0.0),
            lease_id: None,
        }))
        .await
        .unwrap();
    assert!(!result.is_error.unwrap_or(false));
}

#[tokio::test]
async fn test_sync_mount_no_mount_configured() {
    let handler = test_handler(empty_registry());
    let result = handler
        .sync_mount(Parameters(SyncMountParams {
            ra: Some(0.0),
            dec: Some(0.0),
            lease_id: None,
        }))
        .await;
    assert_tool_error(result, "no mount configured");
}

#[tokio::test]
async fn test_sync_mount_alpaca_error() {
    let mount = MockTelescope {
        fail_sync: true,
        ..Default::default()
    };
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    let result = handler
        .sync_mount(Parameters(SyncMountParams {
            ra: Some(0.0),
            dec: Some(0.0),
            lease_id: None,
        }))
        .await;
    assert_tool_error(result, "failed to sync mount");
}

#[tokio::test]
async fn test_sync_mount_ra_out_of_range() {
    let handler = test_handler(mount_registry(Arc::new(MockTelescope::default()), None));
    let result = handler
        .sync_mount(Parameters(SyncMountParams {
            ra: Some(-1.0),
            dec: Some(0.0),
            lease_id: None,
        }))
        .await;
    assert_tool_error(result, "ra -1 is outside [0, 24)");
}

#[tokio::test]
async fn test_get_mount_position_returns_ra_dec() {
    let mount = MockTelescope {
        ra_value: 12.5,
        dec_value: -23.4,
        ..Default::default()
    };
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    let result = handler
        .get_mount_position(Parameters(GetMountPositionParams {}))
        .await
        .unwrap();
    let json = ok_text(result);
    assert_eq!(json["ra"], 12.5);
    assert_eq!(json["dec"], -23.4);
}

#[tokio::test]
async fn test_get_mount_position_no_mount() {
    let handler = test_handler(empty_registry());
    let result = handler
        .get_mount_position(Parameters(GetMountPositionParams {}))
        .await;
    assert_tool_error(result, "no mount configured");
}

#[tokio::test]
async fn test_get_mount_position_ra_read_fails() {
    let mount = MockTelescope {
        fail_right_ascension: true,
        ..Default::default()
    };
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    let result = handler
        .get_mount_position(Parameters(GetMountPositionParams {}))
        .await;
    assert_tool_error(result, "failed to read mount right_ascension");
}

#[tokio::test]
async fn test_get_tracking_returns_state_and_capability() {
    let mount = MockTelescope {
        tracking_value: true,
        can_set_tracking_value: true,
        ..Default::default()
    };
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    let result = handler
        .get_tracking(Parameters(GetTrackingParams {}))
        .await
        .unwrap();
    let json = ok_text(result);
    assert_eq!(json["tracking"], true);
    assert_eq!(json["can_set_tracking"], true);
}

/// Mount that reports `CanSetTracking == false` — surfaces in the
/// tool result rather than failing the call. Workflows can read
/// the field and decide whether to continue.
#[tokio::test]
async fn test_get_tracking_surfaces_can_set_tracking_false() {
    let mount = MockTelescope {
        tracking_value: false,
        can_set_tracking_value: false,
        ..Default::default()
    };
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    let result = handler
        .get_tracking(Parameters(GetTrackingParams {}))
        .await
        .unwrap();
    let json = ok_text(result);
    assert_eq!(json["tracking"], false);
    assert_eq!(json["can_set_tracking"], false);
}

/// Fails loud on `Tracking` read errors (rp.md § Built-in Tools);
/// doesn't try to half-succeed by returning `can_set_tracking` alone.
#[tokio::test]
async fn test_get_tracking_fails_when_tracking_read_errors() {
    let mount = MockTelescope {
        fail_tracking: true,
        ..Default::default()
    };
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    let result = handler.get_tracking(Parameters(GetTrackingParams {})).await;
    assert_tool_error(result, "failed to read mount tracking");
}

#[tokio::test]
async fn test_set_tracking_enables() {
    let mount = MockTelescope::default();
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    let result = handler
        .set_tracking_inner(
            SetTrackingParams {
                enabled: true,
                lease_id: None,
            },
            &Cancel::never(),
        )
        .await
        .unwrap();
    assert!(!result.is_error.unwrap_or(false));
}

#[tokio::test]
async fn test_set_tracking_disables() {
    let mount = MockTelescope::default();
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    let result = handler
        .set_tracking_inner(
            SetTrackingParams {
                enabled: false,
                lease_id: None,
            },
            &Cancel::never(),
        )
        .await
        .unwrap();
    assert!(!result.is_error.unwrap_or(false));
}

/// Models a mount that responds to `set_tracking` with an
/// `InvalidOperationException` (e.g. `CanSetTracking == false`).
/// The error propagates with the friendly prefix.
#[tokio::test]
async fn test_set_tracking_alpaca_error() {
    let mount = MockTelescope {
        fail_set_tracking: true,
        ..Default::default()
    };
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    let result = handler
        .set_tracking_inner(
            SetTrackingParams {
                enabled: true,
                lease_id: None,
            },
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "failed to set tracking");
}

// -----------------------------------------------------------------------
// Mount park / unpark / get_park_state / abort_slew tests.
// Singular mount, no params on any of these tools.
// -----------------------------------------------------------------------

/// Mock's `at_park()` returns true immediately, so the polling
/// loop exits on the first iteration.
#[tokio::test]
async fn test_park_success() {
    let mount = MockTelescope {
        at_park_value: true,
        ..Default::default()
    };
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    let result = handler
        .park_inner(ParkParams { lease_id: None }, None, &Cancel::never())
        .await
        .unwrap();
    assert!(!result.is_error.unwrap_or(false));
}

#[tokio::test]
async fn test_park_no_mount_configured() {
    let handler = test_handler(empty_registry());
    let result = handler
        .park_inner(ParkParams { lease_id: None }, None, &Cancel::never())
        .await;
    assert_tool_error(result, "no mount configured");
}

#[tokio::test]
async fn test_park_mount_not_connected() {
    let handler = test_handler(disconnected_mount_registry());
    let result = handler
        .park_inner(ParkParams { lease_id: None }, None, &Cancel::never())
        .await;
    assert_tool_error(result, "mount not connected");
}

#[tokio::test]
async fn test_park_alpaca_error_propagates() {
    let mount = MockTelescope {
        fail_park: true,
        ..Default::default()
    };
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    let result = handler
        .park_inner(ParkParams { lease_id: None }, None, &Cancel::never())
        .await;
    assert_tool_error(result, "failed to park");
}

/// The predicted deadline expires while `at_park()` keeps returning
/// `false`. Unlike `slew`, `park` does NOT auto-abort — it surfaces the
/// timeout and lets the caller decide. The deadline is the worst-case
/// 180° traverse at the default 7200″/s rate (`90 s × 2 = 180 s`), so the
/// failure lands below the 300 s fallback ceiling. `start_paused` auto-advances
/// virtual time so the test runs in real-time milliseconds.
#[tokio::test(start_paused = true)]
async fn test_park_timeout_does_not_auto_abort() {
    let mount = MockTelescope {
        at_park_value: false,
        ..Default::default()
    };
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    let started_at = tokio::time::Instant::now();
    let result = handler
        .park_inner(ParkParams { lease_id: None }, None, &Cancel::never())
        .await;
    let elapsed = started_at.elapsed();
    assert_tool_error(result, "timeout waiting for mount to park");
    assert!(
        elapsed < Duration::from_secs(250),
        "park should hit its computed worst-case deadline (~180 s at the \
         default rate), not the 300 s fallback ceiling; elapsed {elapsed:?}"
    );
}

/// A mount that reads unparked at the first `AtPark` read answers at
/// once: one read, no pause.
#[tokio::test(start_paused = true)]
async fn unpark_answers_at_once_when_the_mount_reads_unparked() {
    let mount = Arc::new(MockTelescope::default());
    let handler = test_handler(mount_registry(mount.clone(), None));
    let started_at = tokio::time::Instant::now();
    let result = handler
        .unpark_inner(UnparkParams { lease_id: None }, &Cancel::never())
        .await
        .unwrap();
    assert!(!result.is_error.unwrap_or(false), "{result:?}");
    assert_eq!(calls(&mount.unpark_calls), 1);
    assert_eq!(calls(&mount.at_park_calls), 1);
    assert_eq!(started_at.elapsed(), Duration::ZERO);
}

/// A driver that answers `Unpark` while it still reads parked: `unpark`
/// does not answer while `AtPark` reads `true`, and answers at the first
/// read of `false`, 100 ms after each read of `true`.
#[tokio::test(start_paused = true)]
async fn unpark_waits_until_the_mount_reads_unparked() {
    let mount = Arc::new(MockTelescope {
        at_park_true_count: 3,
        ..Default::default()
    });
    let handler = test_handler(mount_registry(mount.clone(), None));
    let started_at = tokio::time::Instant::now();
    let result = handler
        .unpark_inner(UnparkParams { lease_id: None }, &Cancel::never())
        .await
        .unwrap();
    assert!(!result.is_error.unwrap_or(false), "{result:?}");
    assert_eq!(
        calls(&mount.at_park_calls),
        4,
        "three reads of true, then false"
    );
    assert_eq!(started_at.elapsed(), Duration::from_millis(300));
}

/// A mount that still reads parked at the 10 s deadline fails the call,
/// naming the wait, and `unpark_failed` carries the same error.
#[tokio::test(start_paused = true)]
async fn unpark_fails_at_its_deadline_when_the_mount_still_reads_parked() {
    let mount = Arc::new(MockTelescope {
        at_park_value: true,
        ..Default::default()
    });
    let handler = test_handler(mount_registry(mount.clone(), None));
    let mut rx = handler.event_bus.subscribe();
    let started_at = tokio::time::Instant::now();
    let result = handler
        .unpark_inner(UnparkParams { lease_id: None }, &Cancel::never())
        .await;
    let elapsed = started_at.elapsed();

    assert_tool_error(result, "the mount still reads parked 10s after unpark");
    assert!(
        elapsed >= UNPARK_DEADLINE && elapsed < UNPARK_DEADLINE + Duration::from_millis(100),
        "the wait ends at its deadline; elapsed {elapsed:?}"
    );
    assert_eq!(calls(&mount.unpark_calls), 1);
    let started = next_event(&mut rx).await;
    let failed = next_event(&mut rx).await;
    assert_no_more_events(&mut rx).await;
    assert_eq!(started.event, "unpark_started");
    assert_eq!(failed.event, "unpark_failed");
    assert_eq!(
        failed.payload["error"].as_str(),
        Some("the mount still reads parked 10s after unpark")
    );
    assert_end_mirrors_start(&started, &failed);
}

/// A failed `AtPark` read counts as still parked: the wait goes on to the
/// deadline, whose error names the read's failure.
#[tokio::test(start_paused = true)]
async fn unpark_waits_out_failed_at_park_reads_and_names_the_last_one() {
    let mount = Arc::new(MockTelescope {
        fail_at_park: true,
        ..Default::default()
    });
    let handler = test_handler(mount_registry(mount.clone(), None));
    let started_at = tokio::time::Instant::now();
    let result = handler
        .unpark_inner(UnparkParams { lease_id: None }, &Cancel::never())
        .await;
    let elapsed = started_at.elapsed();

    assert_tool_error(
        result,
        "the mount did not read unparked within 10s of unpark; its last AtPark read failed",
    );
    assert!(
        elapsed >= UNPARK_DEADLINE,
        "a failed read does not end the wait; elapsed {elapsed:?}"
    );
}

/// An `AtPark` read still in flight at the deadline is dropped: a read
/// stalled on the link does not hold the call past its 10 s.
#[tokio::test(start_paused = true)]
async fn unpark_drops_an_at_park_read_still_in_flight_at_its_deadline() {
    let mount = Arc::new(MockTelescope {
        at_park_hangs: true,
        ..Default::default()
    });
    let handler = test_handler(mount_registry(mount.clone(), None));
    let started_at = tokio::time::Instant::now();
    let result = tokio::time::timeout(
        UNPARK_DEADLINE * 2,
        handler.unpark_inner(UnparkParams { lease_id: None }, &Cancel::never()),
    )
    .await
    .expect("a stalled AtPark read must not hold unpark past its deadline");

    assert_tool_error(result, "the mount still reads parked 10s after unpark");
    assert_eq!(started_at.elapsed(), UNPARK_DEADLINE);
    assert_eq!(calls(&mount.unpark_calls), 1);
}

#[tokio::test]
async fn test_unpark_no_mount_configured() {
    let handler = test_handler(empty_registry());
    let result = handler
        .unpark_inner(UnparkParams { lease_id: None }, &Cancel::never())
        .await;
    assert_tool_error(result, "no mount configured");
}

#[tokio::test]
async fn test_unpark_alpaca_error() {
    let mount = MockTelescope {
        fail_unpark: true,
        ..Default::default()
    };
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    let result = handler
        .unpark_inner(UnparkParams { lease_id: None }, &Cancel::never())
        .await;
    assert_tool_error(result, "failed to unpark");
}

#[tokio::test]
async fn test_get_park_state_returns_all_fields() {
    let mount = MockTelescope {
        at_park_value: true,
        can_park_value: true,
        can_unpark_value: true,
        ..Default::default()
    };
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    let result = handler
        .get_park_state(Parameters(GetParkStateParams {}))
        .await
        .unwrap();
    let json = ok_text(result);
    assert_eq!(json["at_park"], true);
    assert_eq!(json["can_park"], true);
    assert_eq!(json["can_unpark"], true);
}

/// Fails loud on `at_park` read errors (rp.md § Built-in Tools);
/// doesn't try to half-succeed by returning `can_park` alone.
#[tokio::test]
async fn test_get_park_state_fails_when_at_park_read_errors() {
    let mount = MockTelescope {
        fail_at_park: true,
        ..Default::default()
    };
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    let result = handler
        .get_park_state(Parameters(GetParkStateParams {}))
        .await;
    assert_tool_error(result, "failed to read mount at_park");
}

#[tokio::test]
async fn test_get_park_state_fails_when_can_park_read_errors() {
    let mount = MockTelescope {
        fail_can_park: true,
        ..Default::default()
    };
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    let result = handler
        .get_park_state(Parameters(GetParkStateParams {}))
        .await;
    assert_tool_error(result, "failed to read mount can_park");
}

#[tokio::test]
async fn test_get_park_state_fails_when_can_unpark_read_errors() {
    let mount = MockTelescope {
        fail_can_unpark: true,
        ..Default::default()
    };
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    let result = handler
        .get_park_state(Parameters(GetParkStateParams {}))
        .await;
    assert_tool_error(result, "failed to read mount can_unpark");
}

/// `park()` succeeds, but the very first `at_park()` poll errors
/// — covers the `Err` arm of the polling loop.
#[tokio::test]
async fn test_park_at_park_poll_fails() {
    let mount = MockTelescope {
        fail_at_park: true,
        ..Default::default()
    };
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    let result = handler
        .park_inner(ParkParams { lease_id: None }, None, &Cancel::never())
        .await;
    assert_tool_error(result, "error polling mount at_park");
}

/// `do_slew_blocking` polls `Slewing`; this covers the
/// `PollIdleError::Read` arm. A *persistent* `slewing()` read error
/// (here every call fails) is tolerated for
/// `SLEWING_READ_ERROR_TOLERANCE` ticks, then surfaces — `start_paused`
/// so those ticks cost no wall-clock time.
#[tokio::test(start_paused = true)]
async fn test_slew_polling_error_propagates() {
    let mount = MockTelescope {
        fail_slewing_poll: true,
        ..Default::default()
    };
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    let result = handler
        .slew_inner(
            SlewParams {
                ra: Some(0.0),
                dec: Some(0.0),
                settle_after: None,
                lease_id: None,
            },
            None,
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "error polling mount slewing");
}

/// A *transient* `slewing()` read error mid-slew (fewer than
/// `SLEWING_READ_ERROR_TOLERANCE` consecutive failures) is tolerated —
/// the poll keeps going and reports idle once the reads recover —
/// rather than aborting the slew (and the whole `center_on_target`
/// loop) on a single hiccup
/// ([§ `center_on_target` Contract](../../../../docs/services/rp.md#center_on_target-contract)).
#[tokio::test(start_paused = true)]
async fn poll_slewing_tolerates_transient_read_errors_then_idles() {
    let mount = MockTelescope {
        slewing_transient_errors: 3,
        stuck_slewing: false,
        ..Default::default()
    };
    super::internals::poll_slewing_until_idle(
        &mount,
        Duration::from_mins(5),
        None,
        &Cancel::never(),
    )
    .await
    .expect("transient slewing() errors below the tolerance must not abort the slew");
}

#[tokio::test]
async fn test_abort_slew_success() {
    let mount = MockTelescope::default();
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    let result = handler
        .abort_slew(Parameters(AbortSlewParams { lease_id: None }))
        .await
        .unwrap();
    assert!(!result.is_error.unwrap_or(false));
}

#[tokio::test]
async fn test_abort_slew_no_mount_configured() {
    let handler = test_handler(empty_registry());
    let result = handler
        .abort_slew(Parameters(AbortSlewParams { lease_id: None }))
        .await;
    assert_tool_error(result, "no mount configured");
}

/// Models a mount that returns `InvalidOperation` from `abort_slew`
/// (e.g. when not currently slewing). The error propagates with
/// the friendly prefix.
#[tokio::test]
async fn test_abort_slew_alpaca_error() {
    let mount = MockTelescope {
        fail_abort_slew: true,
        ..Default::default()
    };
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    let result = handler
        .abort_slew(Parameters(AbortSlewParams { lease_id: None }))
        .await;
    assert_tool_error(result, "failed to abort slew");
}

// -----------------------------------------------------------------------
// Planner tools — error paths
//
// The ephemeris/planner tools share two common failure shapes: missing
// site config (most of them require it) and parameter validation
// (range / format). One unit test per branch is enough to pin the
// wiring; the math itself is covered by the primitives.rs /
// decision.rs unit tests.
// -----------------------------------------------------------------------

fn test_handler_with_site(site: rp_ephemeris::Site) -> McpHandler {
    McpHandler::new(
        Arc::new(empty_registry()),
        Arc::new(crate::events::EventBus::from_config(&[], None).unwrap()),
        SessionConfig {
            data_directory: std::env::temp_dir()
                .join("rp-planner-unit-test")
                .to_string_lossy()
                .to_string(),
        },
        ImageCache::new(64, 4, std::path::PathBuf::from("/nonexistent"), 0),
        Some(site),
    )
}

fn test_site() -> rp_ephemeris::Site {
    rp_ephemeris::Site::new(51.0786, -0.2944).unwrap()
}

/// An instant of astronomical night at [`test_site`] — the March
/// equinox, the Sun near −28°. `get_next_target` recommends no target
/// while the Sun is above `planner.max_sun_altitude_degrees`, so a test
/// of what it recommends asks at this time, not at the wall clock.
const NIGHT_AT_TEST_SITE: &str = "2026-03-20T22:00:00Z";

#[tokio::test]
async fn compute_alt_az_errors_when_site_absent() {
    let h = test_handler(empty_registry());
    let r = h
        .compute_alt_az(Parameters(AltAzParams {
            ra: 0.7,
            dec: 41.0,
            time: None,
        }))
        .await;
    assert_tool_error(r, "site not configured");
}

#[tokio::test]
async fn compute_alt_az_errors_on_out_of_range_inputs() {
    let h = test_handler_with_site(test_site());
    let r = h
        .compute_alt_az(Parameters(AltAzParams {
            ra: 30.0,
            dec: 0.0,
            time: None,
        }))
        .await;
    assert_tool_error(r, "ra 30 is outside [0, 24)");
}

#[tokio::test]
async fn compute_alt_az_errors_on_bad_time() {
    let h = test_handler_with_site(test_site());
    let r = h
        .compute_alt_az(Parameters(AltAzParams {
            ra: 0.0,
            dec: 0.0,
            time: Some("not a time".into()),
        }))
        .await;
    assert_tool_error(r, "RFC3339");
}

#[tokio::test]
async fn compute_transit_errors_when_site_absent() {
    let h = test_handler(empty_registry());
    let r = h
        .compute_transit(Parameters(TransitParams {
            ra: 0.0,
            dec: 0.0,
            date: "2026-05-03".into(),
        }))
        .await;
    assert_tool_error(r, "site not configured");
}

#[tokio::test]
async fn compute_transit_errors_on_bad_date() {
    let h = test_handler_with_site(test_site());
    let r = h
        .compute_transit(Parameters(TransitParams {
            ra: 0.0,
            dec: 0.0,
            date: "tomorrow".into(),
        }))
        .await;
    assert_tool_error(r, "YYYY-MM-DD");
}

#[tokio::test]
async fn compute_rise_set_errors_on_out_of_range_min_alt() {
    let h = test_handler_with_site(test_site());
    let r = h
        .compute_rise_set(Parameters(RiseSetParams {
            ra: 0.0,
            dec: 0.0,
            date: "2026-05-03".into(),
            min_alt_degrees: 200.0,
        }))
        .await;
    assert_tool_error(r, "min_alt_degrees");
}

#[tokio::test]
async fn compute_rise_set_errors_when_site_absent() {
    let h = test_handler(empty_registry());
    let r = h
        .compute_rise_set(Parameters(RiseSetParams {
            ra: 0.0,
            dec: 0.0,
            date: "2026-05-03".into(),
            min_alt_degrees: 0.0,
        }))
        .await;
    assert_tool_error(r, "site not configured");
}

#[tokio::test]
async fn compute_meridian_flip_errors_when_site_absent() {
    let h = test_handler(empty_registry());
    let r = h
        .compute_meridian_flip(Parameters(MeridianFlipParams {
            ra: 0.0,
            dec: 0.0,
            time: None,
            side_of_pier: "unknown".into(),
        }))
        .await;
    assert_tool_error(r, "site not configured");
}

#[tokio::test]
async fn compute_meridian_flip_errors_on_bad_side_of_pier() {
    let h = test_handler_with_site(test_site());
    let r = h
        .compute_meridian_flip(Parameters(MeridianFlipParams {
            ra: 0.0,
            dec: 0.0,
            time: None,
            side_of_pier: "middle".into(),
        }))
        .await;
    assert_tool_error(r, "side_of_pier");
}

#[tokio::test]
async fn get_sun_position_errors_when_site_absent() {
    let h = test_handler(empty_registry());
    let r = h
        .get_sun_position(Parameters(TimeOnlyParams { time: None }))
        .await;
    assert_tool_error(r, "site not configured");
}

#[tokio::test]
async fn get_twilight_errors_when_site_absent() {
    let h = test_handler(empty_registry());
    let r = h
        .get_twilight(Parameters(TwilightParams {
            date: "2026-12-21".into(),
            kind: "civil".into(),
        }))
        .await;
    assert_tool_error(r, "site not configured");
}

#[tokio::test]
async fn get_moon_position_errors_when_site_absent() {
    let h = test_handler(empty_registry());
    let r = h
        .get_moon_position(Parameters(TimeOnlyParams { time: None }))
        .await;
    assert_tool_error(r, "site not configured");
}

#[tokio::test]
async fn compute_moon_separation_errors_on_bad_inputs() {
    let h = test_handler(empty_registry());
    let r = h
        .compute_moon_separation(Parameters(MoonSeparationParams {
            ra: 100.0,
            dec: 0.0,
            time: None,
        }))
        .await;
    assert_tool_error(r, "ra 100 is outside [0, 24)");
}

#[tokio::test]
async fn get_local_sidereal_time_errors_when_site_absent() {
    let h = test_handler(empty_registry());
    let r = h
        .get_local_sidereal_time(Parameters(TimeOnlyParams { time: None }))
        .await;
    assert_tool_error(r, "site not configured");
}

#[tokio::test]
async fn get_site_errors_when_site_absent() {
    let h = test_handler(empty_registry());
    let r = h.get_site(Parameters(GetSiteParams {})).await;
    assert_tool_error(r, "site not configured");
}

#[tokio::test]
async fn get_site_reports_the_configured_coordinates() {
    let h = test_handler_with_site(test_site());
    let v = ok_json(h.get_site(Parameters(GetSiteParams {})).await);
    assert_eq!(v["latitude_degrees"], 51.0786);
    assert_eq!(v["longitude_degrees"], -0.2944);
}

#[tokio::test]
async fn get_target_status_errors_when_site_absent() {
    let h = test_handler(empty_registry());
    let r = h
        .get_target_status(Parameters(GetTargetStatusParams {
            target_name: Some("M 31".into()),
            ra: None,
            dec: None,
            time: None,
        }))
        .await;
    assert_tool_error(r, "site not configured");
}

#[tokio::test]
async fn get_target_status_errors_on_unknown_name() {
    let h = test_handler_with_site(test_site());
    let r = h
        .get_target_status(Parameters(GetTargetStatusParams {
            target_name: Some("M 999".into()),
            ra: None,
            dec: None,
            time: None,
        }))
        .await;
    // The catalog miss path returns a structured `target_not_found`
    // payload as a CallToolResult::error.
    let call_result = r.expect("tool returned protocol error");
    assert!(call_result.is_error.unwrap_or(false));
    let text = call_result
        .content
        .first()
        .and_then(|c| c.as_text())
        .map(|t| t.text.clone())
        .unwrap();
    assert!(text.contains("target_not_found"), "got: {text}");
}

#[tokio::test]
async fn get_target_status_errors_when_neither_name_nor_radec_supplied() {
    let h = test_handler_with_site(test_site());
    let r = h
        .get_target_status(Parameters(GetTargetStatusParams {
            target_name: None,
            ra: None,
            dec: None,
            time: None,
        }))
        .await;
    assert_tool_error(r, "supply exactly one");
}

#[tokio::test]
async fn get_target_status_accepts_radec_form() {
    let h = test_handler_with_site(test_site());
    let r = h
        .get_target_status(Parameters(GetTargetStatusParams {
            target_name: None,
            ra: Some(2.530_194_4),
            dec: Some(89.264_111_1),
            time: None,
        }))
        .await
        .expect("tool returned protocol error");
    assert!(!r.is_error.unwrap_or(false), "expected success");
}

#[tokio::test]
async fn get_next_target_errors_when_site_absent() {
    let h = test_handler(empty_registry());
    let r = h
        .get_next_target(Parameters(GetNextTargetParams {
            time: None,
            train_id: None,
            current_target: None,
            reacquire: false,
            fallback_exposure: None,
        }))
        .await;
    assert_tool_error(r, "site not configured");
}

#[tokio::test]
async fn list_frames_errors_when_site_absent() {
    let r = test_handler(empty_registry())
        .list_frames(Parameters(ListFramesParams {
            train_id: "main".into(),
            first_night: None,
            last_night: None,
            limit: None,
        }))
        .await;
    assert_tool_error(r, "site not configured");
}

#[tokio::test]
async fn list_frames_refuses_a_last_night_that_is_no_date_and_a_page_too_long() {
    let h = test_handler_with_site(test_site()).with_trains(wheel_trains());
    let ask = |last_night: Option<&str>, limit| {
        h.list_frames(Parameters(ListFramesParams {
            train_id: "main".into(),
            first_night: None,
            last_night: last_night.map(str::to_owned),
            limit,
        }))
    };
    assert_tool_error(
        ask(Some("today"), None).await,
        "last_night \"today\" is not a YYYY-MM-DD night date",
    );
    assert_tool_error(
        ask(None, Some(5001)).await,
        "limit must be 1 to 5000, not 5001",
    );
}

#[tokio::test]
async fn get_flats_needed_errors_when_site_absent() {
    let h = test_handler(empty_registry());
    let r = h
        .get_flats_needed(Parameters(GetFlatsNeededParams {
            train_id: "main".into(),
            count: 25,
            night: None,
            time: None,
        }))
        .await;
    assert_tool_error(r, "site not configured");
}

#[tokio::test]
async fn get_flats_needed_refuses_a_count_of_zero() {
    let h = test_handler_with_site(test_site()).with_trains(wheel_trains());
    let r = h
        .get_flats_needed(Parameters(GetFlatsNeededParams {
            train_id: "main".into(),
            count: 0,
            night: None,
            time: None,
        }))
        .await;
    assert_tool_error(r, "count must be at least 1");
}

#[tokio::test]
async fn get_flats_needed_refuses_a_night_that_is_no_date() {
    let h = test_handler_with_site(test_site()).with_trains(wheel_trains());
    let r = h
        .get_flats_needed(Parameters(GetFlatsNeededParams {
            train_id: "main".into(),
            count: 25,
            night: Some("last night".into()),
            time: None,
        }))
        .await;
    assert_tool_error(r, "is not a YYYY-MM-DD night date");
}

#[tokio::test]
async fn get_flats_needed_refuses_a_time_that_does_not_parse() {
    let h = test_handler_with_site(test_site()).with_trains(wheel_trains());
    let r = h
        .get_flats_needed(Parameters(GetFlatsNeededParams {
            train_id: "main".into(),
            count: 25,
            night: None,
            time: Some("soon".into()),
        }))
        .await;
    let result = r.expect("tool returned protocol error");
    assert!(result.is_error.unwrap_or(false), "expected is_error=true");
}

#[tokio::test]
async fn get_next_target_with_no_targets_returns_no_targets_configured() {
    let h = test_handler_with_site(test_site());
    let r = h
        .get_next_target(Parameters(GetNextTargetParams {
            time: None,
            train_id: None,
            current_target: None,
            reacquire: false,
            fallback_exposure: None,
        }))
        .await
        .expect("tool returned protocol error");
    let text = r
        .content
        .first()
        .and_then(|c| c.as_text())
        .map(|t| t.text.clone())
        .unwrap();
    assert!(text.contains("no_targets_configured"), "got: {text}");
}

// -----------------------------------------------------------------------
// record_exposure / get_session_progress — the progress readbacks
// behind plan rotation and the all-goals-met end_of_session (derived
// from the frames on disk, never counted). The derivation and selection
// math is covered by progress.rs / decision.rs unit tests; these pin
// the tool wiring (store sharing, goal lookup, error arms).
// -----------------------------------------------------------------------

/// A handler backed by a real (temp) target store holding a single
/// always-visible target (`scheduling.min_altitude` -90 survives any
/// sky), display name `"Test Field"` (slug `testfield`), with a Red×1 +
/// Blue×1 goal set. Returns the handler and the `TempDir` the store's
/// redb file lives in — keep the dir bound for the handler's lifetime.
async fn handler_with_planned_target() -> (McpHandler, tempfile::TempDir) {
    handler_with_store_target(test_store_target(
        "Test Field",
        0.0,
        0.0,
        Some(-90.0),
        vec![store_goal("Red", 120, 1), store_goal("Blue", 60, 1)],
    ))
    .await
}

/// Opens a temp redb store, upserts `target`, and wires it onto a
/// site-configured handler (the store is the planner's only target
/// source).
async fn handler_with_store_target(target: rp_targets::Target) -> (McpHandler, tempfile::TempDir) {
    handler_with_store_target_and_defaults(target, crate::config::TargetStoreConfig::default())
        .await
}

/// As [`handler_with_store_target`], with explicit target-store
/// settings — for the scenarios that configure `default_grading`.
///
/// The handler's data directory is the same temp dir, and the
/// documented naming templates are compiled onto it, so
/// [`seed_frame`] can place frames the progress scan will find (rp.md
/// § Progress derivation). The `TempDir` is returned so the caller
/// keeps it alive for the test's duration.
async fn handler_with_store_target_and_defaults(
    target: rp_targets::Target,
    defaults: crate::config::TargetStoreConfig,
) -> (McpHandler, tempfile::TempDir) {
    use rp_targets::TargetStore;
    let dir = tempfile::tempdir().unwrap();
    let store = rp_targets::RedbTargetStore::open(dir.path().join("targets.redb"))
        .await
        .unwrap();
    store.upsert_target(target).await.unwrap();
    let store: Arc<dyn rp_targets::TargetStore> = Arc::new(store);
    let mut h = test_handler_with_site(test_site());
    h.session_config.data_directory = dir.path().to_string_lossy().to_string();
    let h = h
        .with_target_store(Some(store), defaults)
        .with_naming_templates(Some(Arc::new(test_naming_templates())));
    (h, dir)
}

/// The documented default `directory_pattern` / `file_naming_pattern`
/// pair (rp.md § Persistence), compiled.
fn test_naming_templates() -> crate::config::naming_template::NamingTemplates {
    crate::config::naming_template::NamingTemplates::from_session_config(
        &crate::config::session::SessionConfig {
        data_directory: String::new(),
        file_naming_pattern: Some(
            "{target}_{filter}_{binning}_{frame_number}_{exposure_duration}_fpos_{filter_position}_{sensor_temp}"
                .to_string(),
            ),
            // The default `directory_pattern` applies whenever
            // `file_naming_pattern` is set.
            directory_pattern: None,
            session_state_file: None,
        },
    )
    .unwrap()
    .unwrap()
}

/// Write one empty `.fits` frame at `relative` under the handler's data
/// directory, optionally with a sidecar carrying a `grading` section.
/// The scan reads filenames and sidecars, never pixels.
fn seed_frame(dir: &tempfile::TempDir, relative: &str, grading: Option<serde_json::Value>) {
    let mut path = dir.path().to_path_buf();
    for component in relative.split('/') {
        path.push(component);
    }
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"").unwrap();
    if let Some(grading) = grading {
        std::fs::write(
            path.with_extension("json"),
            serde_json::to_vec(&serde_json::json!({ "sections": { "grading": grading } })).unwrap(),
        )
        .unwrap();
    }
}

/// One acquisition goal in the store's typed shape.
fn store_goal(filter: &str, secs: u64, desired_count: u32) -> rp_targets::AcquisitionGoal {
    rp_targets::AcquisitionGoal {
        filter: filter.to_string(),
        binning: rp_targets::Binning { x: 1, y: 1 },
        quota: rp_targets::GoalQuota::Frames {
            exposure_duration: Duration::from_secs(secs),
            desired_count,
        },
        readout_mode: None,
        gain: None,
        offset: None,
    }
}

/// A store `Target` from a display name, coordinates, an optional
/// per-target altitude floor, and goals. `active: true` so the planner
/// sees it. The slug comes from `from_display_name`, the same derivation
/// `add_target` uses — a fixture that minted slugs its own way would
/// hide a mismatch between the lookup and the store.
fn test_store_target(
    display_name: &str,
    ra_hours: f64,
    dec_degrees: f64,
    min_altitude_degrees: Option<f64>,
    goals: Vec<rp_targets::AcquisitionGoal>,
) -> rp_targets::Target {
    rp_targets::Target {
        slug: rp_targets::TargetSlug::from_display_name(display_name).unwrap(),
        display_name: display_name.to_string(),
        coord: rp_targets::IcrsCoord::try_new(ra_hours, dec_degrees).unwrap(),
        catalog_ref: None,
        object_type: None,
        magnitude: None,
        size_arcmin: None,
        position_angle_degrees: None,
        mosaic: None,
        active: true,
        goals,
        scheduling: min_altitude_degrees.map(|m| rp_targets::SchedulingConstraints {
            min_altitude_degrees: Some(m),
            ..Default::default()
        }),
        grading: None,
        notes: None,
        created_at: "2026-01-01T00:00:00Z".to_string(),
        updated_at: "2026-01-01T00:00:00Z".to_string(),
        created_by: "operator".to_string(),
        updated_by: "operator".to_string(),
    }
}

#[tokio::test]
async fn record_exposure_errors_for_an_unknown_target() {
    let (h, _store_dir) = handler_with_planned_target().await;
    let r = h
        .record_exposure(Parameters(RecordExposureParams {
            target: "no-such-field".into(),
            filter: Some("Red".into()),
        }))
        .await;
    assert_tool_error(r, "unknown target");
}

#[tokio::test]
async fn record_exposure_reports_derived_progress_without_incrementing() {
    let (h, store_dir) = handler_with_planned_target().await;
    seed_frame(
        &store_dir,
        "test-field/2026-07-30/Light/test-field_Red_1x1_0001_2m_fpos_1_-10C_aaaaaaa1.fits",
        None,
    );
    let call = |filter: Option<&str>| {
        let filter = filter.map(String::from);
        h.record_exposure(Parameters(RecordExposureParams {
            target: "test-field".into(),
            filter,
        }))
    };
    let v = ok_json(call(Some("Red")).await);
    assert_eq!(v["target"], "test-field");
    assert_eq!(v["filter"], "Red");
    assert_eq!(v["progress"][0]["filter"], "Red");
    assert_eq!(v["progress"][0]["good"], 1);
    assert_eq!(v["progress"][0]["total"], 1);
    assert_eq!(v["progress"][0]["desired_count"], 1);
    assert_eq!(v["progress"][1]["filter"], "Blue");
    assert_eq!(v["progress"][1]["good"], 0);

    // Calling again changes nothing — the frame on disk is the count,
    // and `record_exposure` increments nothing.
    let v = ok_json(call(Some("Red")).await);
    assert_eq!(v["progress"][0]["good"], 1);

    // An unfiltered frame echoes its filter back as null; the progress
    // payload is the target's, not the filter's.
    let v = ok_json(call(None).await);
    assert!(v["filter"].is_null());
    assert_eq!(v["progress"][0]["good"], 1);
}

#[tokio::test]
async fn get_session_progress_reports_every_configured_target() {
    let (h, store_dir) = handler_with_planned_target().await;
    seed_frame(
        &store_dir,
        "test-field/2026-07-30/Light/test-field_Red_1x1_0001_2m_fpos_1_-10C_aaaaaaa1.fits",
        None,
    );
    let v = ok_json(
        h.get_session_progress(Parameters(GetSessionProgressParams {}))
            .await,
    );
    assert_eq!(
        v["progress"]["test-field"][0],
        serde_json::json!({
            "filter": "Red", "binning": "1x1", "exposure_duration": "2m",
            "desired_count": 1, "good": 1, "total": 1
        })
    );
    assert_eq!(
        v["progress"]["test-field"][1],
        serde_json::json!({
            "filter": "Blue", "binning": "1x1", "exposure_duration": "1m",
            "desired_count": 1, "good": 0, "total": 0
        }),
        "every goal appears, captured or not"
    );
}

#[tokio::test]
async fn get_next_target_rotates_the_plan_and_ends_when_goals_are_met() {
    // The tool-level loop an orchestrator drives: recommend Red,
    // capture writes the frame, recommend Blue, capture writes that
    // one, end_of_session — the plan rotates off the frames on disk.
    let (h, store_dir) = handler_with_planned_target().await;
    let next = || {
        h.get_next_target(Parameters(GetNextTargetParams {
            time: Some(NIGHT_AT_TEST_SITE.to_string()),
            train_id: None,
            current_target: None,
            reacquire: false,
            fallback_exposure: None,
        }))
    };
    let v = ok_json(next().await);
    assert_eq!(v["exposure"]["filter"], "Red");
    assert_eq!(v["exposure"]["duration_secs"], 120.0);

    seed_frame(
        &store_dir,
        "test-field/2026-07-30/Light/test-field_Red_1x1_0001_2m_fpos_1_-10C_aaaaaaa1.fits",
        None,
    );
    let v = ok_json(next().await);
    assert_eq!(
        v["exposure"]["filter"], "Blue",
        "the met Red goal rotates the plan"
    );
    assert_eq!(v["exposure"]["duration_secs"], 60.0);

    seed_frame(
        &store_dir,
        "test-field/2026-07-30/Light/test-field_Blue_1x1_0001_1m_fpos_2_-10C_bbbbbbb1.fits",
        None,
    );
    let v = ok_json(next().await);
    assert_eq!(v["reason"], "end_of_session");
    assert!(v["target"].is_null());
}

#[tokio::test]
async fn a_rejected_frame_does_not_end_the_session() {
    // Same loop, but the only frame is graded out: `total` advances and
    // `good` does not, so the goal is unmet and the target stays in the
    // rotation (rp.md § Decision Logic — exhaustion is judged on good).
    let (h, store_dir) = handler_with_store_target_and_defaults(
        test_store_target(
            "Test Field",
            0.0,
            0.0,
            Some(-90.0),
            vec![store_goal("Red", 120, 1)],
        ),
        crate::config::TargetStoreConfig {
            default_grading: Some(rp_targets::GradingThresholds {
                max_hfr_pixels: Some(3.0),
                ..Default::default()
            }),
            ..Default::default()
        },
    )
    .await;
    seed_frame(
        &store_dir,
        "test-field/2026-07-30/Light/test-field_Red_1x1_0001_2m_fpos_1_-10C_aaaaaaa1.fits",
        Some(serde_json::json!({ "hfr": 9.9 })),
    );
    let v = ok_json(
        h.get_next_target(Parameters(GetNextTargetParams {
            time: Some(NIGHT_AT_TEST_SITE.to_string()),
            train_id: None,
            current_target: None,
            reacquire: false,
            fallback_exposure: None,
        }))
        .await,
    );
    assert_eq!(v["reason"], "best_transiting_candidate");
    assert_eq!(v["exposure"]["filter"], "Red");
}

#[tokio::test]
async fn get_target_status_reports_progress_for_a_configured_target() {
    // Stored under its catalog name so the same string both resolves
    // coordinates and (derived to `m-31`) matches the progress map.
    let (h, store_dir) = handler_with_store_target(test_store_target(
        "M 31",
        0.7123,
        41.269,
        None,
        vec![store_goal("Red", 120, 4)],
    ))
    .await;
    seed_frame(
        &store_dir,
        "m-31/2026-07-30/Light/m-31_Red_1x1_0001_2m_fpos_1_-10C_aaaaaaa1.fits",
        None,
    );
    let v = ok_json(
        h.get_target_status(Parameters(GetTargetStatusParams {
            target_name: Some("M 31".into()),
            ra: None,
            dec: None,
            time: None,
        }))
        .await,
    );
    assert_eq!(
        v["progress"][0],
        serde_json::json!({
            "filter": "Red", "binning": "1x1", "exposure_duration": "2m",
            "desired_count": 4, "good": 1, "total": 1
        })
    );
    // A case-variant spelling resolves through the catalog to the
    // same canonical name, and the progress lookup must follow it —
    // "m 31" answers with "M 31"'s progress, not null.
    let v = ok_json(
        h.get_target_status(Parameters(GetTargetStatusParams {
            target_name: Some("m 31".into()),
            ra: None,
            dec: None,
            time: None,
        }))
        .await,
    );
    assert_eq!(v["target_name"], "M 31");
    assert_eq!(
        v["progress"][0]["good"], 1,
        "progress must match via the catalog-resolved name"
    );
}

#[tokio::test]
async fn get_meridian_status_errors_when_site_absent() {
    let h = test_handler(empty_registry());
    let r = h
        .get_meridian_status(Parameters(GetMeridianStatusParams { time: None }))
        .await;
    assert_tool_error(r, "site not configured");
}

#[tokio::test]
async fn get_meridian_status_errors_when_mount_absent() {
    let h = test_handler_with_site(test_site());
    let r = h
        .get_meridian_status(Parameters(GetMeridianStatusParams { time: None }))
        .await;
    // empty_registry has no mount, so `resolve_mount` returns the
    // standard "mount not configured" error.
    assert_tool_error(r, "mount");
}

// -----------------------------------------------------------------------
// Planner tools — happy paths (cover the success-return arms in
// `built_in/planner.rs`; value correctness is covered by primitives.rs /
// convenience.rs unit tests).
// -----------------------------------------------------------------------

fn handler_with_site_and_mount() -> McpHandler {
    let mock = MockTelescope::default();
    let mount_cfg = crate::config::MountConfig {
        alpaca_url: "http://unused".into(),
        device_number: 0,
        unique_id: None,
        settle_after_slew: None,
        slew_rate_arcsec_per_sec: crate::config::mount::SlewRateArcsecPerSec::default(),
        guiding: None,
        auth: None,
        power_cut_keeps_pose: None,
        meridian_flip: None,
    };
    // Skip the connect-time HTTP fetch by hand-building a registry
    // with the mock device wired in directly.
    let registry = crate::equipment::EquipmentRegistry {
        safety_monitors: vec![],
        cameras: vec![],
        filter_wheels: vec![],
        cover_calibrators: vec![],
        focusers: vec![],
        mount: Some(crate::equipment::MountEntry {
            config: mount_cfg,
            session: crate::equipment::DeviceSession::connected(Arc::new(mock)),
        }),
        ..Default::default()
    };
    McpHandler::new(
        Arc::new(registry),
        Arc::new(crate::events::EventBus::from_config(&[], None).unwrap()),
        SessionConfig {
            data_directory: std::env::temp_dir()
                .join("rp-planner-happy-test")
                .to_string_lossy()
                .to_string(),
        },
        ImageCache::new(64, 4, std::path::PathBuf::from("/nonexistent"), 0),
        Some(test_site()),
    )
}

/// Yank the JSON payload from a successful `CallToolResult`.
fn ok_json(r: Result<CallToolResult, rmcp::ErrorData>) -> serde_json::Value {
    let call_result = r.expect("tool returned protocol error");
    assert!(
        !call_result.is_error.unwrap_or(false),
        "expected success, got error: {call_result:?}"
    );
    let text = call_result
        .content
        .first()
        .and_then(|c| c.as_text())
        .map(|t| t.text.clone())
        .expect("expected text content");
    serde_json::from_str(&text).expect("response was not valid JSON")
}

const TEST_TIME: &str = "2026-05-03T22:00:00Z";

#[tokio::test]
async fn compute_alt_az_happy_path() {
    let h = test_handler_with_site(test_site());
    let v = ok_json(
        h.compute_alt_az(Parameters(AltAzParams {
            ra: 2.530_194_4,
            dec: 89.264_111_1,
            time: Some(TEST_TIME.into()),
        }))
        .await,
    );
    assert!(v["altitude_degrees"].as_f64().is_some());
    assert!(v["azimuth_degrees"].as_f64().is_some());
}

#[tokio::test]
async fn compute_transit_happy_path() {
    let h = test_handler_with_site(test_site());
    let v = ok_json(
        h.compute_transit(Parameters(TransitParams {
            ra: 0.7123,
            dec: 41.27,
            date: "2026-11-01".into(),
        }))
        .await,
    );
    assert!(v.get("transit_utc").is_some());
}

#[tokio::test]
async fn compute_rise_set_happy_path() {
    let h = test_handler_with_site(test_site());
    let v = ok_json(
        h.compute_rise_set(Parameters(RiseSetParams {
            ra: 0.7123,
            dec: 41.27,
            date: "2026-11-01".into(),
            min_alt_degrees: 30.0,
        }))
        .await,
    );
    assert!(v.get("rise_utc").is_some());
    assert!(v.get("set_utc").is_some());
}

#[tokio::test]
async fn compute_meridian_flip_happy_path() {
    let h = test_handler_with_site(test_site());
    let v = ok_json(
        h.compute_meridian_flip(Parameters(MeridianFlipParams {
            ra: 0.7123,
            dec: 41.27,
            time: Some(TEST_TIME.into()),
            side_of_pier: "east".into(),
        }))
        .await,
    );
    assert!(v["time_to_flip_seconds"].as_i64().is_some());
}

#[tokio::test]
async fn get_sun_position_happy_path() {
    let h = test_handler_with_site(test_site());
    let v = ok_json(
        h.get_sun_position(Parameters(TimeOnlyParams {
            time: Some(TEST_TIME.into()),
        }))
        .await,
    );
    assert!(v["ra_hours"].as_f64().is_some());
    assert!(v["dec_degrees"].as_f64().is_some());
}

#[tokio::test]
async fn get_twilight_happy_path() {
    let h = test_handler_with_site(test_site());
    let v = ok_json(
        h.get_twilight(Parameters(TwilightParams {
            date: "2026-12-21".into(),
            kind: "civil".into(),
        }))
        .await,
    );
    assert_eq!(v["kind"], "civil");
}

#[tokio::test]
async fn get_moon_position_happy_path() {
    let h = test_handler_with_site(test_site());
    let v = ok_json(
        h.get_moon_position(Parameters(TimeOnlyParams {
            time: Some(TEST_TIME.into()),
        }))
        .await,
    );
    assert!(v["phase_degrees"].as_f64().is_some());
    assert!(v["illumination_fraction"].as_f64().is_some());
}

#[tokio::test]
async fn compute_moon_separation_happy_path() {
    let h = test_handler_with_site(test_site());
    let v = ok_json(
        h.compute_moon_separation(Parameters(MoonSeparationParams {
            ra: 0.7123,
            dec: 41.27,
            time: Some(TEST_TIME.into()),
        }))
        .await,
    );
    let sep = v["separation_degrees"].as_f64().unwrap();
    assert!((0.0..=180.0).contains(&sep));
}

#[tokio::test]
async fn get_local_sidereal_time_happy_path() {
    let h = test_handler_with_site(test_site());
    let v = ok_json(
        h.get_local_sidereal_time(Parameters(TimeOnlyParams {
            time: Some(TEST_TIME.into()),
        }))
        .await,
    );
    let lst = v["lst_hours"].as_f64().unwrap();
    assert!((0.0..24.0).contains(&lst));
}

#[tokio::test]
async fn get_target_status_happy_path_via_catalog() {
    let h = test_handler_with_site(test_site());
    let v = ok_json(
        h.get_target_status(Parameters(GetTargetStatusParams {
            target_name: Some("M 31".into()),
            ra: None,
            dec: None,
            time: Some(TEST_TIME.into()),
        }))
        .await,
    );
    assert_eq!(v["target_name"], "M 31");
    assert!(v["altitude_degrees"].as_f64().is_some());
}

#[tokio::test]
async fn get_meridian_status_happy_path() {
    // MockTelescope doesn't implement side_of_pier, which returns
    // NOT_IMPLEMENTED — get_meridian_status maps that to "unknown"
    // and surfaces the JSON. Exercises the success arm + the
    // NOT_IMPLEMENTED → Unknown branch in one shot.
    let h = handler_with_site_and_mount();
    let v = ok_json(
        h.get_meridian_status(Parameters(GetMeridianStatusParams {
            time: Some(TEST_TIME.into()),
        }))
        .await,
    );
    assert!(v["time_to_flip_seconds"].is_number());
    assert_eq!(v["side_of_pier"], "unknown");
    assert!(v["mount_ra_hours"].as_f64().is_some());
}

// -----------------------------------------------------------------------
// plate_solve tests
// -----------------------------------------------------------------------
//
// These exercise the MCP handler against `MockPlateSolveClient`. The
// handler resolves devices, validates hints, calls the client, maps
// SolveError → MCP error, and attempts persistence. End-to-end
// wire-format coverage lives in the BDD suite (`plate_solve.feature`)
// against `PlateSolverStub`; the unit layer pins the per-code error
// shape and the mount-hint conversion deterministically.

use rp_plate_solver::{MockPlateSolveClient, SolveError, SolveOutcome};

fn ok_outcome() -> SolveOutcome {
    SolveOutcome {
        ra_center: 10.6848,
        dec_center: 41.269,
        pixel_scale_arcsec: 1.05,
        rotation_deg: 12.3,
        solver: "stub".to_string(),
        wcs_matrix: None,
    }
}

/// Build a handler with a configured plate-solver client. Pass
/// `expectations` to wire up `mock.expect_solve()` calls before the
/// handler is built; pass `None` for `default_search_radius_deg`
/// when the test doesn't care about the config-default path.
fn handler_with_plate_solver(
    registry: crate::equipment::EquipmentRegistry,
    configure: impl FnOnce(&mut MockPlateSolveClient),
    default_search_radius_deg: Option<f64>,
) -> McpHandler {
    let mut mock = MockPlateSolveClient::new();
    configure(&mut mock);
    let client: Arc<dyn rp_plate_solver::PlateSolveClient> = Arc::new(mock);
    test_handler(registry).with_plate_solver(Some(client), default_search_radius_deg)
}

#[tokio::test]
async fn plate_solve_happy_path_image_path() {
    let handler = handler_with_plate_solver(
        empty_registry(),
        |mock| {
            mock.expect_solve()
                .withf(|req| req.fits_path == "/tmp/x.fits")
                .returning(|_| Ok(ok_outcome()));
        },
        None,
    );
    let result = handler
        .plate_solve(Parameters(PlateSolveParams {
            document_id: None,
            image_path: Some("/tmp/x.fits".to_string()),
            pointing_hint: None,
            blind: None,
            fov_hint_deg: None,
            search_radius_deg: None,
            timeout: None,
        }))
        .await
        .unwrap();
    let json = ok_text(result);
    assert_eq!(json["ra_center"], 10.6848);
    assert_eq!(json["dec_center"], 41.269);
    assert_eq!(json["pixel_scale_arcsec"], 1.05);
    assert_eq!(json["rotation_deg"], 12.3);
    assert_eq!(json["solver"], "stub");
    // The wrapper returned no matrix; the output carries an explicit
    // null rather than omitting the key. Index-style access yields
    // Null for a missing key too, so check presence first.
    let wcs = json
        .as_object()
        .unwrap()
        .get("wcs_matrix")
        .expect("wcs_matrix key must be present");
    assert!(wcs.is_null());
}

#[tokio::test]
async fn plate_solve_forwards_populated_wcs_matrix() {
    let handler = handler_with_plate_solver(
        empty_registry(),
        |mock| {
            mock.expect_solve().returning(|_| {
                Ok(SolveOutcome {
                    wcs_matrix: Some(rp_plate_solver::WcsMatrix {
                        crpix1: 512.0,
                        crpix2: 384.0,
                        cd1_1: -2.91e-4,
                        cd1_2: 1.2e-6,
                        cd2_1: 1.1e-6,
                        cd2_2: 2.91e-4,
                    }),
                    ..ok_outcome()
                })
            });
        },
        None,
    );
    let result = handler
        .plate_solve(Parameters(PlateSolveParams {
            document_id: None,
            image_path: Some("/tmp/x.fits".to_string()),
            pointing_hint: None,
            blind: None,
            fov_hint_deg: None,
            search_radius_deg: None,
            timeout: None,
        }))
        .await
        .unwrap();
    let json = ok_text(result);
    assert_eq!(json["wcs_matrix"]["crpix1"], 512.0);
    assert_eq!(json["wcs_matrix"]["crpix2"], 384.0);
    assert_eq!(json["wcs_matrix"]["cd1_1"], -2.91e-4);
    assert_eq!(json["wcs_matrix"]["cd1_2"], 1.2e-6);
    assert_eq!(json["wcs_matrix"]["cd2_1"], 1.1e-6);
    assert_eq!(json["wcs_matrix"]["cd2_2"], 2.91e-4);
}

#[tokio::test]
async fn plate_solve_neither_document_id_nor_image_path_errors() {
    let handler = handler_with_plate_solver(empty_registry(), |_| {}, None);
    let result = handler
        .plate_solve(Parameters(PlateSolveParams {
            document_id: None,
            image_path: None,
            pointing_hint: None,
            blind: None,
            fov_hint_deg: None,
            search_radius_deg: None,
            timeout: None,
        }))
        .await;
    assert_tool_error(result, "image_path");
}

#[tokio::test]
async fn plate_solve_unconfigured_returns_not_configured_error() {
    // No `with_plate_solver` call ⇒ tool reports not configured
    // even when a path is supplied.
    let handler = test_handler(empty_registry());
    let result = handler
        .plate_solve(Parameters(PlateSolveParams {
            document_id: None,
            image_path: Some("/tmp/x.fits".to_string()),
            pointing_hint: None,
            blind: None,
            fov_hint_deg: None,
            search_radius_deg: None,
            timeout: None,
        }))
        .await;
    assert_tool_error(result, "plate solver not configured");
}

#[tokio::test]
async fn plate_solve_blind_refuses_a_pointing_hint() {
    let handler = handler_with_plate_solver(empty_registry(), |_| {}, None);
    let result = handler
        .plate_solve(Parameters(PlateSolveParams {
            document_id: None,
            image_path: Some("/tmp/x.fits".to_string()),
            pointing_hint: Some(PointingHint {
                ra_deg: 1.0,
                dec_deg: 2.0,
            }),
            blind: Some(true),
            fov_hint_deg: None,
            search_radius_deg: None,
            timeout: None,
        }))
        .await;
    assert_tool_error(result, "blind excludes pointing_hint");
}

#[tokio::test]
async fn plate_solve_blind_refuses_a_search_radius() {
    let handler = handler_with_plate_solver(empty_registry(), |_| {}, None);
    let result = handler
        .plate_solve(Parameters(PlateSolveParams {
            document_id: None,
            image_path: Some("/tmp/x.fits".to_string()),
            pointing_hint: None,
            blind: Some(true),
            fov_hint_deg: None,
            search_radius_deg: Some(2.5),
            timeout: None,
        }))
        .await;
    assert_tool_error(result, "blind excludes search_radius_deg");
}

#[tokio::test]
async fn plate_solve_blind_sends_a_blind_request() {
    let handler = handler_with_plate_solver(
        empty_registry(),
        |mock| {
            mock.expect_solve()
                .withf(|req| req.blind && req.ra_hint.is_none() && req.dec_hint.is_none())
                .returning(|_| Ok(ok_outcome()));
        },
        None,
    );
    let result = handler
        .plate_solve(Parameters(PlateSolveParams {
            document_id: None,
            image_path: Some("/tmp/x.fits".to_string()),
            pointing_hint: None,
            blind: Some(true),
            fov_hint_deg: None,
            search_radius_deg: None,
            timeout: None,
        }))
        .await
        .unwrap();
    assert!(!result.is_error.unwrap_or(false));
}

#[tokio::test]
async fn plate_solve_explicit_pointing_hint_forwards_verbatim() {
    let handler = handler_with_plate_solver(
        empty_registry(),
        |mock| {
            mock.expect_solve()
                .withf(|req| req.ra_hint == Some(120.5) && req.dec_hint == Some(-30.1))
                .returning(|_| Ok(ok_outcome()));
        },
        None,
    );
    let result = handler
        .plate_solve(Parameters(PlateSolveParams {
            document_id: None,
            image_path: Some("/tmp/x.fits".to_string()),
            pointing_hint: Some(PointingHint {
                ra_deg: 120.5,
                dec_deg: -30.1,
            }),
            blind: None,
            fov_hint_deg: None,
            search_radius_deg: None,
            timeout: None,
        }))
        .await
        .unwrap();
    assert!(!result.is_error.unwrap_or(false));
}

#[tokio::test]
async fn plate_solve_optional_fields_forwarded_verbatim() {
    let handler = handler_with_plate_solver(
        empty_registry(),
        |mock| {
            mock.expect_solve()
                .withf(|req| {
                    req.fov_hint_deg == Some(1.5)
                        && req.search_radius_deg == Some(2.0)
                        && req.timeout == Some(Duration::from_secs(45))
                })
                .returning(|_| Ok(ok_outcome()));
        },
        None,
    );
    let result = handler
        .plate_solve(Parameters(PlateSolveParams {
            document_id: None,
            image_path: Some("/tmp/x.fits".to_string()),
            pointing_hint: Some(PointingHint {
                ra_deg: 120.5,
                dec_deg: -30.1,
            }),
            blind: None,
            fov_hint_deg: Some(1.5),
            search_radius_deg: Some(2.0),
            timeout: Some(Duration::from_secs(45)),
        }))
        .await
        .unwrap();
    assert!(!result.is_error.unwrap_or(false));
}

#[tokio::test]
async fn plate_solve_config_default_search_radius_applied_when_omitted() {
    let handler = handler_with_plate_solver(
        empty_registry(),
        |mock| {
            mock.expect_solve()
                .withf(|req| req.search_radius_deg == Some(4.0))
                .returning(|_| Ok(ok_outcome()));
        },
        Some(4.0),
    );
    let result = handler
        .plate_solve(Parameters(PlateSolveParams {
            document_id: None,
            image_path: Some("/tmp/x.fits".to_string()),
            pointing_hint: Some(PointingHint {
                ra_deg: 120.5,
                dec_deg: -30.1,
            }),
            blind: None,
            fov_hint_deg: None,
            search_radius_deg: None,
            timeout: None,
        }))
        .await
        .unwrap();
    assert!(!result.is_error.unwrap_or(false));
}

#[tokio::test]
async fn plate_solve_per_call_search_radius_overrides_config_default() {
    let handler = handler_with_plate_solver(
        empty_registry(),
        |mock| {
            mock.expect_solve()
                .withf(|req| req.search_radius_deg == Some(2.5))
                .returning(|_| Ok(ok_outcome()));
        },
        Some(4.0),
    );
    let result = handler
        .plate_solve(Parameters(PlateSolveParams {
            document_id: None,
            image_path: Some("/tmp/x.fits".to_string()),
            pointing_hint: Some(PointingHint {
                ra_deg: 120.5,
                dec_deg: -30.1,
            }),
            blind: None,
            fov_hint_deg: None,
            search_radius_deg: Some(2.5),
            timeout: None,
        }))
        .await
        .unwrap();
    assert!(!result.is_error.unwrap_or(false));
}

#[tokio::test]
async fn plate_solve_frame_without_a_record_is_solved_blind() {
    // No sidecar beside /tmp/x.fits, so no recorded position: the solve
    // is blind and the configured default radius stays home.
    let handler = handler_with_plate_solver(
        empty_registry(),
        |mock| {
            mock.expect_solve()
                .withf(|req| {
                    req.blind
                        && req.ra_hint.is_none()
                        && req.dec_hint.is_none()
                        && req.fov_hint_deg.is_none()
                        && req.search_radius_deg.is_none()
                })
                .returning(|_| Ok(ok_outcome()));
        },
        Some(4.0),
    );
    let result = handler
        .plate_solve(Parameters(PlateSolveParams {
            document_id: None,
            image_path: Some("/tmp/x.fits".to_string()),
            pointing_hint: None,
            blind: None,
            fov_hint_deg: None,
            search_radius_deg: None,
            timeout: None,
        }))
        .await
        .unwrap();
    assert!(!result.is_error.unwrap_or(false));
}

#[tokio::test]
async fn plate_solve_drops_a_per_call_radius_when_there_is_no_position() {
    let handler = handler_with_plate_solver(
        empty_registry(),
        |mock| {
            mock.expect_solve()
                .withf(|req| req.blind && req.search_radius_deg.is_none())
                .returning(|_| Ok(ok_outcome()));
        },
        None,
    );
    let result = handler
        .plate_solve(Parameters(PlateSolveParams {
            document_id: None,
            image_path: Some("/tmp/x.fits".to_string()),
            pointing_hint: None,
            blind: None,
            fov_hint_deg: None,
            search_radius_deg: Some(2.5),
            timeout: None,
        }))
        .await
        .unwrap();
    assert!(!result.is_error.unwrap_or(false));
}

// --- check_solve_scale: a solution held to the frame's pixel scale -------

/// A frame of 1.5 arcsec unbinned pixels at 500 mm, binned `bin`.
fn scaled_frame(bin: u8) -> ExposureDocument {
    ExposureDocument {
        binning: Some(rp_vocabulary::Binning { x: bin, y: bin }),
        optics: Some(persistence::Optics {
            focal_length_mm: Some(500.0),
            pixel_scale_x_arcsec_per_pixel: Some(1.5),
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[test]
fn a_scale_within_two_percent_of_the_optics_passes_either_side() {
    super::internals::check_solve_scale(&scaled_frame(1), 1.5 * 1.019).unwrap();
    super::internals::check_solve_scale(&scaled_frame(1), 1.5 * 0.981).unwrap();
}

#[test]
fn a_scale_more_than_two_percent_from_the_optics_is_refused_either_side() {
    super::internals::check_solve_scale(&scaled_frame(1), 1.5 * 1.021).unwrap_err();
    super::internals::check_solve_scale(&scaled_frame(1), 1.5 * 0.979).unwrap_err();
}

#[test]
fn a_binned_frame_is_held_to_its_binned_scale() {
    super::internals::check_solve_scale(&scaled_frame(2), 3.0).unwrap();
    super::internals::check_solve_scale(&scaled_frame(2), 1.5).unwrap_err();
}

#[test]
fn the_refusal_names_both_scales_the_focal_length_and_the_one_the_solution_means() {
    let refusal = super::internals::check_solve_scale(&scaled_frame(2), 3.3).unwrap_err();
    assert_eq!(
        refusal.to_string(),
        "plate_solve: solve_failed: solved pixel scale 3.3000 arcsec/pixel is 10.0 % off the \
         3.0000 the train's focal_length_mm (500) gives; a true solution stays within 2 %, and \
         this one would mean focal_length_mm 454.5"
    );
}

#[test]
fn a_refusal_without_a_recorded_focal_length_names_the_frames_optics() {
    let mut frame = scaled_frame(1);
    frame.optics.as_mut().unwrap().focal_length_mm = None;
    let refusal = super::internals::check_solve_scale(&frame, 1.65).unwrap_err();
    assert_eq!(
        refusal.to_string(),
        "plate_solve: solve_failed: solved pixel scale 1.6500 arcsec/pixel is 10.0 % off the \
         1.5000 the frame's optics give; a true solution stays within 2 %"
    );
}

#[test]
fn a_frame_that_records_no_scale_or_no_binning_is_held_to_none() {
    let no_optics = ExposureDocument {
        optics: None,
        ..scaled_frame(1)
    };
    super::internals::check_solve_scale(&no_optics, 9.0).unwrap();
    let mut no_scale = scaled_frame(1);
    no_scale
        .optics
        .as_mut()
        .unwrap()
        .pixel_scale_x_arcsec_per_pixel = None;
    super::internals::check_solve_scale(&no_scale, 9.0).unwrap();
    let no_binning = ExposureDocument {
        binning: None,
        ..scaled_frame(1)
    };
    super::internals::check_solve_scale(&no_binning, 9.0).unwrap();
}

// --- resolve_solve_hints: the frame's record as the hint source ---------

fn solve_input(
    pointing_hint: Option<(f64, f64)>,
    blind: bool,
    fov_hint_deg: Option<f64>,
) -> super::internals::DoPlateSolveInput<'static> {
    super::internals::DoPlateSolveInput {
        document_id: Some("doc"),
        image_path: None,
        pointing_hint,
        blind,
        fov_hint_deg,
        search_radius_deg: None,
        timeout: None,
    }
}

fn recorded_frame(ra_hours: f64, dec_degrees: f64, fov_height_deg: f64) -> ExposureDocument {
    ExposureDocument {
        pointing: Some(persistence::MountPointing {
            ra_hours,
            dec_degrees,
        }),
        optics: Some(persistence::Optics {
            fov_height_deg: Some(fov_height_deg),
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[test]
fn test_resolve_solve_hints_takes_the_recorded_pointing_in_degrees() {
    let doc = recorded_frame(10.6848, 41.269, 1.2);
    let hints =
        super::internals::resolve_solve_hints(&solve_input(None, false, None), Some(&doc), None);
    assert!((hints.ra_hint.unwrap() - 160.272).abs() < 1e-9);
    assert_eq!(hints.dec_hint, Some(41.269));
    assert!(!hints.blind);
}

#[test]
fn test_resolve_solve_hints_folds_a_recorded_24h_ra_to_zero() {
    let doc = recorded_frame(24.0, 10.0, 1.2);
    let hints =
        super::internals::resolve_solve_hints(&solve_input(None, false, None), Some(&doc), None);
    assert_eq!(hints.ra_hint, Some(0.0));
}

#[test]
fn test_resolve_solve_hints_takes_the_recorded_fov() {
    let doc = recorded_frame(10.6848, 41.269, 1.2);
    let hints =
        super::internals::resolve_solve_hints(&solve_input(None, false, None), Some(&doc), None);
    assert_eq!(hints.fov_hint_deg, Some(1.2));
}

#[test]
fn test_resolve_solve_hints_explicit_pointing_hint_wins_over_the_record() {
    let doc = recorded_frame(10.6848, 41.269, 1.2);
    let hints = super::internals::resolve_solve_hints(
        &solve_input(Some((120.5, -30.1)), false, None),
        Some(&doc),
        None,
    );
    assert_eq!(hints.ra_hint, Some(120.5));
    assert_eq!(hints.dec_hint, Some(-30.1));
}

#[test]
fn test_resolve_solve_hints_explicit_fov_wins_over_the_record() {
    let doc = recorded_frame(10.6848, 41.269, 1.2);
    let hints = super::internals::resolve_solve_hints(
        &solve_input(None, false, Some(0.5)),
        Some(&doc),
        None,
    );
    assert_eq!(hints.fov_hint_deg, Some(0.5));
}

#[test]
fn test_resolve_solve_hints_blind_ignores_the_recorded_pointing() {
    let doc = recorded_frame(10.6848, 41.269, 1.2);
    let hints = super::internals::resolve_solve_hints(
        &solve_input(None, true, None),
        Some(&doc),
        Some(4.0),
    );
    assert!(hints.blind);
    assert_eq!(hints.ra_hint, None);
    assert_eq!(hints.dec_hint, None);
    assert_eq!(hints.search_radius_deg, None);
}

#[test]
fn test_resolve_solve_hints_blind_keeps_the_recorded_fov() {
    let doc = recorded_frame(10.6848, 41.269, 1.2);
    let hints =
        super::internals::resolve_solve_hints(&solve_input(None, true, None), Some(&doc), None);
    assert_eq!(hints.fov_hint_deg, Some(1.2));
}

#[test]
fn test_resolve_solve_hints_recorded_position_takes_the_config_radius() {
    let doc = recorded_frame(10.6848, 41.269, 1.2);
    let hints = super::internals::resolve_solve_hints(
        &solve_input(None, false, None),
        Some(&doc),
        Some(4.0),
    );
    assert_eq!(hints.search_radius_deg, Some(4.0));
}

#[test]
fn test_resolve_solve_hints_record_without_pointing_is_blind() {
    let doc = ExposureDocument::default();
    let hints = super::internals::resolve_solve_hints(
        &solve_input(None, false, None),
        Some(&doc),
        Some(4.0),
    );
    assert!(hints.blind);
    assert_eq!(hints.search_radius_deg, None);
}

#[test]
fn test_resolve_solve_hints_declination_past_a_pole_is_no_position() {
    let doc = recorded_frame(10.6848, 91.0, 1.2);
    let hints =
        super::internals::resolve_solve_hints(&solve_input(None, false, None), Some(&doc), None);
    assert!(hints.blind);
    assert_eq!(hints.ra_hint, None);
}

#[tokio::test]
async fn plate_solve_propagates_wrapper_solve_failed() {
    let handler = handler_with_plate_solver(
        empty_registry(),
        |mock| {
            mock.expect_solve().returning(|_| {
                Err(SolveError::Wrapper {
                    code: "solve_failed".to_string(),
                    message: "ASTAP exited with code 1".to_string(),
                    details: serde_json::Value::Null,
                })
            });
        },
        None,
    );
    let result = handler
        .plate_solve(Parameters(PlateSolveParams {
            document_id: None,
            image_path: Some("/tmp/x.fits".to_string()),
            pointing_hint: None,
            blind: None,
            fov_hint_deg: None,
            search_radius_deg: None,
            timeout: None,
        }))
        .await;
    assert_tool_error(result, "solve_failed");
}

#[tokio::test]
async fn plate_solve_propagates_wrapper_solve_failed_with_details() {
    let handler = handler_with_plate_solver(
        empty_registry(),
        |mock| {
            mock.expect_solve().returning(|_| {
                Err(SolveError::Wrapper {
                    code: "solve_failed".to_string(),
                    message: "ASTAP exited with code 1".to_string(),
                    details: serde_json::json!({"stderr_tail": "no stars found"}),
                })
            });
        },
        None,
    );
    let result = handler
        .plate_solve(Parameters(PlateSolveParams {
            document_id: None,
            image_path: Some("/tmp/x.fits".to_string()),
            pointing_hint: None,
            blind: None,
            fov_hint_deg: None,
            search_radius_deg: None,
            timeout: None,
        }))
        .await;
    assert_tool_error(result, "no stars found");
}

/// What `do_plate_solve` returns when the client fails with `error`.
async fn do_plate_solve_failure(
    error: impl Fn() -> SolveError + Send + 'static,
) -> crate::imaging::tools::center_on_target::SolveFailure {
    let handler = handler_with_plate_solver(
        empty_registry(),
        move |mock| {
            mock.expect_solve().returning(move |_| Err(error()));
        },
        None,
    );
    let input = super::internals::DoPlateSolveInput {
        document_id: None,
        image_path: Some("/tmp/x.fits"),
        pointing_hint: None,
        blind: false,
        fov_hint_deg: None,
        search_radius_deg: None,
        timeout: None,
    };
    match handler.do_plate_solve(input).await {
        Ok(_) => panic!("expected the solve to fail"),
        Err(failure) => failure,
    }
}

fn wrapper_error(code: &'static str) -> impl Fn() -> SolveError + Send + 'static {
    move || SolveError::Wrapper {
        code: code.to_string(),
        message: "ASTAP exited with code 1".to_string(),
        details: serde_json::Value::Null,
    }
}

/// A `solve_failed` is a frame the solver found no solution for, which
/// `center_on_target` records and moves past (rp.md § `center_on_target`
/// Contract).
#[tokio::test]
async fn do_plate_solve_classes_solve_failed_as_no_solution() {
    assert_eq!(
        do_plate_solve_failure(wrapper_error("solve_failed")).await,
        crate::imaging::tools::center_on_target::SolveFailure::NoSolution(
            "plate_solve: solve_failed: ASTAP exited with code 1".to_string()
        )
    );
}

#[tokio::test]
async fn do_plate_solve_classes_every_other_wrapper_code_as_failed() {
    for code in [
        "solver_fault",
        "solve_timeout",
        "internal",
        "fits_not_found",
        "invalid_request",
    ] {
        assert_eq!(
            do_plate_solve_failure(wrapper_error(code)).await,
            crate::imaging::tools::center_on_target::SolveFailure::Failed(format!(
                "plate_solve: {code}: ASTAP exited with code 1"
            )),
        );
    }
}

#[tokio::test]
async fn do_plate_solve_classes_an_unreachable_solver_as_failed() {
    assert!(matches!(
        do_plate_solve_failure(|| SolveError::ServiceUnreachable("connection refused".to_string()))
            .await,
        crate::imaging::tools::center_on_target::SolveFailure::Failed(_)
    ));
}

#[tokio::test]
async fn plate_solve_maps_service_unreachable_to_distinct_error() {
    let handler = handler_with_plate_solver(
        empty_registry(),
        |mock| {
            mock.expect_solve().returning(|_| {
                Err(SolveError::ServiceUnreachable(
                    "connection refused".to_string(),
                ))
            });
        },
        None,
    );
    let result = handler
        .plate_solve(Parameters(PlateSolveParams {
            document_id: None,
            image_path: Some("/tmp/x.fits".to_string()),
            pointing_hint: None,
            blind: None,
            fov_hint_deg: None,
            search_radius_deg: None,
            timeout: None,
        }))
        .await;
    assert_tool_error(result, "service unreachable");
}

#[tokio::test]
async fn plate_solve_maps_internal_error_with_internal_prefix() {
    let handler = handler_with_plate_solver(
        empty_registry(),
        |mock| {
            mock.expect_solve()
                .returning(|_| Err(SolveError::Internal("broken pipe".to_string())));
        },
        None,
    );
    let result = handler
        .plate_solve(Parameters(PlateSolveParams {
            document_id: None,
            image_path: Some("/tmp/x.fits".to_string()),
            pointing_hint: None,
            blind: None,
            fov_hint_deg: None,
            search_radius_deg: None,
            timeout: None,
        }))
        .await;
    assert_tool_error(result, "internal");
}

/// Minimal mock rotator for the rotate-while-guiding ladder tests:
/// moves land instantly (`is_moving` false), `position` reports
/// `position_value` before a move and the last commanded angle after.
#[derive(Default)]
struct MockRotator {
    fail_position: bool,
    fail_move: bool,
    /// `is_moving` reports `true` forever.
    moving: bool,
    /// `is_moving` fails.
    fail_is_moving: bool,
    /// `true` ⇒ `is_moving` reports `false` whatever `moving` says: the
    /// test stops a halted rotator that `moving` kept going.
    idle_now: std::sync::atomic::AtomicBool,
    /// `halt` calls seen.
    halt_calls: std::sync::atomic::AtomicU32,
    position_value: std::sync::Mutex<f64>,
}

impl_mock_device!(MockRotator);

#[async_trait::async_trait]
impl ascom_alpaca::api::Rotator for MockRotator {
    async fn can_reverse(&self) -> ascom_alpaca::ASCOMResult<bool> {
        Ok(false)
    }

    async fn is_moving(&self) -> ascom_alpaca::ASCOMResult<bool> {
        if self.fail_is_moving {
            return Err(ASCOMError::invalid_operation("encoder fault"));
        }
        if self.idle_now.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(false);
        }
        Ok(self.moving)
    }

    async fn halt(&self) -> ascom_alpaca::ASCOMResult<()> {
        self.halt_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }

    async fn position(&self) -> ascom_alpaca::ASCOMResult<f64> {
        if self.fail_position {
            return Err(ASCOMError::invalid_operation("position unavailable"));
        }
        Ok(*self.position_value.lock().unwrap())
    }

    async fn mechanical_position(&self) -> ascom_alpaca::ASCOMResult<f64> {
        Ok(*self.position_value.lock().unwrap())
    }

    async fn move_absolute(&self, position: f64) -> ascom_alpaca::ASCOMResult<()> {
        if self.fail_move {
            return Err(ASCOMError::invalid_operation("motor fault"));
        }
        *self.position_value.lock().unwrap() = position;
        Ok(())
    }

    async fn reverse(&self) -> ascom_alpaca::ASCOMResult<bool> {
        Ok(false)
    }

    async fn set_reverse(&self, _: bool) -> ascom_alpaca::ASCOMResult<()> {
        Err(ASCOMError::NOT_IMPLEMENTED)
    }

    async fn target_position(&self) -> ascom_alpaca::ASCOMResult<f64> {
        Ok(*self.position_value.lock().unwrap())
    }

    async fn move_(&self, _: f64) -> ascom_alpaca::ASCOMResult<()> {
        Err(ASCOMError::NOT_IMPLEMENTED)
    }

    async fn move_mechanical(&self, _: f64) -> ascom_alpaca::ASCOMResult<()> {
        Err(ASCOMError::NOT_IMPLEMENTED)
    }

    async fn sync(&self, _: f64) -> ascom_alpaca::ASCOMResult<()> {
        Err(ASCOMError::NOT_IMPLEMENTED)
    }
}

fn rotator_registry(
    rot: Arc<dyn ascom_alpaca::api::Rotator>,
) -> crate::equipment::EquipmentRegistry {
    crate::equipment::EquipmentRegistry {
        rotators: vec![crate::equipment::RotatorEntry {
            id: "rot".to_string(),
            config: crate::config::RotatorConfig {
                id: "rot".to_string(),
                name: None,
                alpaca_url: "http://localhost:1".to_string(),
                device_number: 0,
                unique_id: None,
                auth: None,
            },
            session: crate::equipment::DeviceSession::connected_with(
                rot,
                crate::equipment::RotatorInvariants::default(),
            ),
            slot: crate::equipment::DeviceSlot::default(),
        }],
        ..Default::default()
    }
}

/// A guiding train containing the mock rotator "rot" (terminating in
/// an offline camera) — the ladder-engagement shape.
fn rotator_guiding_trains() -> crate::equipment::trains::TrainModel {
    let equipment: crate::config::EquipmentConfig = serde_json::from_value(serde_json::json!({
        "cameras": [{"id": "gcam", "alpaca_url": "http://localhost:1"}],
        "rotators": [{"id": "rot", "alpaca_url": "http://localhost:1"}],
        "mount": {
            "alpaca_url": "http://localhost:1",
            "guiding": {"url": "http://localhost:1"}
        },
        "optical_trains": [
            {"id": "guide", "purpose": "guiding", "devices": ["rot", "gcam"]}
        ]
    }))
    .unwrap();
    crate::equipment::trains::TrainModel::try_from_equipment(&equipment).unwrap()
}

fn move_rot_params(angle: f64) -> MoveRotatorParams {
    MoveRotatorParams {
        rotator_id: Some("rot".to_string()),
        train_id: None,
        angle: Some(angle),
        lease_id: None,
    }
}

/// The fixture camera entry under another id.
fn camera_entry_named(id: &str) -> crate::equipment::CameraEntry {
    let mut entry = camera_registry(Arc::new(MockCamera::default()))
        .cameras
        .remove(0);
    entry.id = id.to_string();
    entry.config.id = id.to_string();
    entry
}

/// The ladder's rig: the rotator "rot", the guiding train's camera
/// "gcam" and the mount, each a connected mock, so the devices check
/// of a start finds rp's side of both identities.
fn ladder_registry(rot: MockRotator) -> crate::equipment::EquipmentRegistry {
    let mut registry = rotator_registry(Arc::new(rot));
    registry.cameras = vec![camera_entry_named("gcam")];
    registry.mount = mount_registry(Arc::new(MockTelescope::default()), None).mount;
    registry
}

/// The `unique_id` every mock device lists (`impl_mock_device!`).
const MOCK_UNIQUE_ID: &str = "mock-id";

/// What a guider answers `devices` with.
fn guider_devices(mount: Option<&str>, camera: Option<&str>) -> rp_guider::GuiderDevices {
    let device = |id: Option<&str>| {
        Some(rp_guider::GuiderDevice {
            unique_id: id.map(str::to_string),
        })
    };
    rp_guider::GuiderDevices {
        camera: device(camera),
        mount: device(mount),
    }
}

fn stats_in(state: rp_guider::GuiderState) -> GuidingStats {
    GuidingStats::in_state(state)
}

fn guider_down() -> GuiderError {
    GuiderError::ServiceUnreachable("connection refused".to_string())
}

/// The names of the events on `rx` so far, oldest first.
fn drain_event_names(
    rx: &mut tokio::sync::broadcast::Receiver<crate::events::EventEnvelope>,
) -> Vec<String> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .map(|envelope| envelope.event)
        .collect()
}

fn ladder_handler(rot: MockRotator, configure: impl FnOnce(&mut MockGuiderClient)) -> McpHandler {
    let mut mock = MockGuiderClient::new();
    configure(&mut mock);
    let client: Arc<dyn rp_guider::GuiderClient> = Arc::new(mock);
    test_handler(ladder_registry(rot))
        .with_trains(rotator_guiding_trains())
        .with_guider(Some(client), GuiderDefaults::default())
}

/// A guider that guides and takes the ladder's pause.
fn expect_guiding_and_pause(mock: &mut MockGuiderClient) {
    mock.expect_guiding_stats()
        .returning(|| Ok(stats_in(rp_guider::GuiderState::Guiding)));
    mock.expect_pause_guiding()
        .with(mockall::predicate::eq(false))
        .times(1)
        .returning(|_| Ok(rp_guider::GuiderState::Paused));
}

async fn ladder_result(handler: &McpHandler, angle: f64) -> serde_json::Value {
    let json = ok_text(
        handler
            .move_rotator_inner(move_rot_params(angle), &Cancel::never())
            .await
            .unwrap(),
    );
    json["guiding_ladder"].clone()
}

/// `-0.0 == 0.0`, so the serialized angle is what the test reads: the
/// device moves to `0.0`, the started event carries `0.0`, and the
/// result reads back what the device was handed.
#[tokio::test]
async fn move_rotator_takes_a_negative_zero_angle_as_zero() {
    let handler = test_handler(rotator_registry(Arc::new(MockRotator::default())));
    let mut rx = handler.event_bus.subscribe();
    let json = ok_text(
        handler
            .move_rotator_inner(move_rot_params(-0.0), &Cancel::never())
            .await
            .unwrap(),
    );
    assert_eq!(serde_json::to_string(&json["angle"]).unwrap(), "0.0");
    let started = rx.try_recv().unwrap();
    assert_eq!(started.event, "move_rotator_started");
    assert_eq!(
        serde_json::to_string(&started.payload["angle"]).unwrap(),
        "0.0"
    );
}

#[tokio::test]
async fn ladder_pause_failure_aborts_before_any_motion() {
    let handler = ladder_handler(MockRotator::default(), |mock| {
        mock.expect_guiding_stats()
            .returning(|| Ok(stats_in(rp_guider::GuiderState::Guiding)));
        mock.expect_pause_guiding()
            .returning(|_| Err(GuiderError::Internal("boom".to_string())));
    });
    let mut rx = handler.event_bus.subscribe();
    let result = handler
        .move_rotator_inner(move_rot_params(10.0), &Cancel::never())
        .await;
    assert_tool_error(result, "failed to pause guiding before rotating");

    // The pause is part of the operation: the triple must surface
    // even though the rotator never moved.
    let started = rx.try_recv().unwrap();
    assert_eq!(started.event, "move_rotator_started");
    assert_eq!(started.payload["guiding_paused"], true);
    let failed = rx.try_recv().unwrap();
    assert_eq!(failed.event, "move_rotator_failed");
}

#[tokio::test]
async fn ladder_pre_move_read_failure_resumes_and_errors() {
    let rot = MockRotator {
        fail_position: true,
        ..Default::default()
    };
    let handler = ladder_handler(rot, |mock| {
        expect_guiding_and_pause(mock);
        mock.expect_resume_guiding()
            .times(1)
            .returning(|| Ok(rp_guider::GuiderState::Guiding));
    });
    let result = handler
        .move_rotator_inner(move_rot_params(10.0), &Cancel::never())
        .await;
    assert_tool_error(result, "failed to read the pre-move sky angle");
}

#[tokio::test]
async fn ladder_pre_move_read_failure_names_a_failed_resume_too() {
    let rot = MockRotator {
        fail_position: true,
        ..Default::default()
    };
    let handler = ladder_handler(rot, |mock| {
        expect_guiding_and_pause(mock);
        mock.expect_resume_guiding()
            .times(1)
            .returning(|| Err(guider_down()));
    });
    let result = handler
        .move_rotator_inner(move_rot_params(10.0), &Cancel::never())
        .await;
    assert_tool_error(result, "also failed to resume guiding");
}

#[tokio::test]
async fn ladder_move_failure_still_reselects_and_resumes() {
    let rot = MockRotator {
        fail_move: true,
        ..Default::default()
    };
    let handler = ladder_handler(rot, |mock| {
        expect_guiding_and_pause(mock);
        mock.expect_reselect_star()
            .times(1)
            .returning(|| Ok(rp_guider::GuiderState::Paused));
        mock.expect_resume_guiding()
            .times(1)
            .returning(|| Ok(rp_guider::GuiderState::Guiding));
    });
    let result = handler
        .move_rotator_inner(move_rot_params(10.0), &Cancel::never())
        .await;
    assert_tool_error(result, "failed to move rotator");
}

#[tokio::test]
async fn ladder_move_failure_resumes_even_when_the_reselection_fails() {
    let rot = MockRotator {
        fail_move: true,
        ..Default::default()
    };
    let handler = ladder_handler(rot, |mock| {
        expect_guiding_and_pause(mock);
        mock.expect_reselect_star()
            .times(1)
            .returning(|| Err(guider_down()));
        mock.expect_resume_guiding()
            .times(1)
            .returning(|| Ok(rp_guider::GuiderState::Guiding));
    });
    let result = handler
        .move_rotator_inner(move_rot_params(10.0), &Cancel::never())
        .await;
    // The move's error leads; the re-selection's failure is only logged.
    assert_tool_error(result, "failed to move rotator");
}

#[tokio::test]
async fn ladder_move_failure_sends_nothing_to_a_run_it_did_not_pause() {
    let rot = MockRotator {
        fail_move: true,
        ..Default::default()
    };
    // No pause, re-selection or resume is expected: the mock panics on
    // any of them.
    let handler = ladder_handler(rot, |mock| {
        mock.expect_guiding_stats()
            .returning(|| Ok(stats_in(rp_guider::GuiderState::Paused)));
    });
    let result = handler
        .move_rotator_inner(move_rot_params(10.0), &Cancel::never())
        .await;
    assert_tool_error(result, "failed to move rotator");
}

#[tokio::test]
async fn ladder_at_or_below_the_threshold_reselects_and_resumes() {
    let handler = ladder_handler(MockRotator::default(), |mock| {
        expect_guiding_and_pause(mock);
        mock.expect_reselect_star()
            .times(1)
            .returning(|| Ok(rp_guider::GuiderState::Paused));
        mock.expect_resume_guiding()
            .times(1)
            .returning(|| Ok(rp_guider::GuiderState::Guiding));
    });
    let mut rx = handler.event_bus.subscribe();
    // A 2° turn stays under the 5° threshold: the calibrations are kept.
    let ladder = ladder_result(&handler, 2.0).await;
    assert_eq!(ladder["calibration_cleared"], false);
    assert_eq!(ladder["guiding_restarted"], false);
    assert!((ladder["delta_deg"].as_f64().unwrap() - 2.0).abs() < 1e-9);
    assert_eq!(
        drain_event_names(&mut rx),
        ["move_rotator_started", "move_rotator_complete"]
    );
}

/// A turn of exactly the threshold keeps the calibrations: 3.05° to
/// 8.05° is 5° to the hundredth, though the bare difference computes as
/// 5.000000000000001. The guider has no stop, clear or start expected,
/// so any of them fails the test.
#[tokio::test]
async fn ladder_a_turn_of_exactly_the_threshold_keeps_the_calibrations() {
    let rot = MockRotator {
        position_value: std::sync::Mutex::new(3.05),
        ..Default::default()
    };
    let handler = ladder_handler(rot, |mock| {
        expect_guiding_and_pause(mock);
        mock.expect_reselect_star()
            .times(1)
            .returning(|| Ok(rp_guider::GuiderState::Paused));
        mock.expect_resume_guiding()
            .times(1)
            .returning(|| Ok(rp_guider::GuiderState::Guiding));
    });
    let ladder = ladder_result(&handler, 8.05).await;
    assert_eq!(ladder["delta_deg"], 5.0);
    assert_eq!(ladder["calibration_cleared"], false);
    assert_eq!(ladder["guiding_restarted"], false);
}

#[tokio::test]
async fn ladder_resume_failure_at_or_below_the_threshold_is_a_hard_error() {
    let handler = ladder_handler(MockRotator::default(), |mock| {
        expect_guiding_and_pause(mock);
        mock.expect_reselect_star()
            .returning(|| Ok(rp_guider::GuiderState::Paused));
        mock.expect_resume_guiding()
            .returning(|| Err(GuiderError::Internal("gone".to_string())));
    });
    let result = handler
        .move_rotator_inner(move_rot_params(2.0), &Cancel::never())
        .await;
    assert_tool_error(result, "failed to resume guiding after rotating");
}

#[tokio::test]
async fn ladder_reselect_failure_still_resumes_and_is_a_hard_error() {
    let handler = ladder_handler(MockRotator::default(), |mock| {
        expect_guiding_and_pause(mock);
        mock.expect_reselect_star()
            .times(1)
            .returning(|| Err(GuiderError::Internal("no frame".to_string())));
        mock.expect_resume_guiding()
            .times(1)
            .returning(|| Ok(rp_guider::GuiderState::Guiding));
    });
    let result = handler
        .move_rotator_inner(move_rot_params(2.0), &Cancel::never())
        .await;
    assert_tool_error(result, "failed to re-select the guide stars");
}

#[tokio::test]
async fn ladder_above_the_threshold_stops_clears_and_starts_again() {
    let handler = ladder_handler(MockRotator::default(), |mock| {
        expect_guiding_and_pause(mock);
        let mut order = mockall::Sequence::new();
        mock.expect_stop_guiding()
            .times(1)
            .in_sequence(&mut order)
            .returning(|| Ok(rp_guider::GuiderState::Idle));
        mock.expect_clear_calibration()
            .times(1)
            .in_sequence(&mut order)
            .returning(|| Ok(rp_guider::GuiderState::Idle));
        mock.expect_devices()
            .times(1)
            .in_sequence(&mut order)
            .returning(|| Ok(guider_devices(Some(MOCK_UNIQUE_ID), Some(MOCK_UNIQUE_ID))));
        mock.expect_start_guiding()
            .withf(|request| !request.recalibrate)
            .times(1)
            .in_sequence(&mut order)
            .returning(|_| Ok(settled_outcome()));
    });
    let mut rx = handler.event_bus.subscribe();
    let ladder = ladder_result(&handler, 90.0).await;
    assert_eq!(ladder["calibration_cleared"], true);
    assert_eq!(ladder["guiding_restarted"], true);
    assert!((ladder["delta_deg"].as_f64().unwrap() - 90.0).abs() < 1e-9);
    // The ladder's stop and its start emit what `stop_guiding` and
    // `start_guiding` emit.
    assert_eq!(
        drain_event_names(&mut rx),
        [
            "move_rotator_started",
            "guide_stopped",
            "guide_started",
            "guide_settled",
            "move_rotator_complete"
        ]
    );
}

#[tokio::test]
async fn ladder_restart_carries_the_configured_settle_values() {
    let mut mock = MockGuiderClient::new();
    expect_guiding_and_pause(&mut mock);
    mock.expect_stop_guiding()
        .returning(|| Ok(rp_guider::GuiderState::Idle));
    mock.expect_clear_calibration()
        .returning(|| Ok(rp_guider::GuiderState::Idle));
    mock.expect_devices()
        .returning(|| Ok(guider_devices(Some(MOCK_UNIQUE_ID), Some(MOCK_UNIQUE_ID))));
    mock.expect_start_guiding()
        .withf(|request| {
            let settle = request.settle.as_ref().expect("settle expected");
            settle.pixels == Some(0.8)
                && settle.time == Some(Duration::from_secs(8))
                && settle.timeout == Some(Duration::from_secs(40))
        })
        .times(1)
        .returning(|_| Ok(settled_outcome()));
    let client: Arc<dyn rp_guider::GuiderClient> = Arc::new(mock);
    let defaults = GuiderDefaults {
        settle_pixels: Some(0.8),
        settle_time: Some(Duration::from_secs(8)),
        settle_timeout: Some(Duration::from_secs(40)),
        ..GuiderDefaults::default()
    };
    let handler = test_handler(ladder_registry(MockRotator::default()))
        .with_trains(rotator_guiding_trains())
        .with_guider(Some(client), defaults);
    let ladder = ladder_result(&handler, 90.0).await;
    assert_eq!(ladder["guiding_restarted"], true);
}

#[tokio::test]
async fn ladder_stop_failure_is_a_hard_error_and_clears_nothing() {
    // No clear is expected: the mock panics on one.
    let handler = ladder_handler(MockRotator::default(), |mock| {
        expect_guiding_and_pause(mock);
        mock.expect_stop_guiding()
            .times(1)
            .returning(|| Err(guider_down()));
    });
    let mut rx = handler.event_bus.subscribe();
    let result = handler
        .move_rotator_inner(move_rot_params(90.0), &Cancel::never())
        .await;
    assert_tool_error(
        result,
        "failed to stop guiding before clearing the calibrations",
    );
    // A stop the guider did not answer is no `guide_stopped`.
    assert_eq!(
        drain_event_names(&mut rx),
        ["move_rotator_started", "move_rotator_failed"]
    );
}

#[tokio::test]
async fn ladder_clear_failure_is_a_hard_error_and_starts_nothing() {
    // No start is expected: the mock panics on one.
    let handler = ladder_handler(MockRotator::default(), |mock| {
        expect_guiding_and_pause(mock);
        mock.expect_stop_guiding()
            .times(1)
            .returning(|| Ok(rp_guider::GuiderState::Idle));
        mock.expect_clear_calibration()
            .times(1)
            .returning(|| Err(GuiderError::Internal("store".to_string())));
    });
    let result = handler
        .move_rotator_inner(move_rot_params(90.0), &Cancel::never())
        .await;
    assert_tool_error(result, "failed to clear the guider's calibrations");
}

#[tokio::test]
async fn ladder_start_failure_is_a_hard_error_with_guide_failed() {
    let handler = ladder_handler(MockRotator::default(), |mock| {
        expect_guiding_and_pause(mock);
        mock.expect_stop_guiding()
            .returning(|| Ok(rp_guider::GuiderState::Idle));
        mock.expect_clear_calibration()
            .returning(|| Ok(rp_guider::GuiderState::Idle));
        mock.expect_devices()
            .returning(|| Ok(guider_devices(Some(MOCK_UNIQUE_ID), Some(MOCK_UNIQUE_ID))));
        mock.expect_start_guiding().times(1).returning(|_| {
            Err(GuiderError::Service {
                code: "no_stars".to_string(),
                message: "no star to guide on".to_string(),
                details: serde_json::Value::Null,
            })
        });
    });
    let mut rx = handler.event_bus.subscribe();
    let result = handler
        .move_rotator_inner(move_rot_params(90.0), &Cancel::never())
        .await;
    assert_tool_error(result, "move_rotator: no_stars: no star to guide on");
    assert_eq!(
        drain_event_names(&mut rx),
        [
            "move_rotator_started",
            "guide_stopped",
            "guide_started",
            "guide_failed",
            "move_rotator_failed"
        ]
    );
}

#[tokio::test]
async fn ladder_start_refused_by_the_devices_check_asks_the_guider_for_no_start() {
    // No start is expected: the mock panics on one.
    let handler = ladder_handler(MockRotator::default(), |mock| {
        expect_guiding_and_pause(mock);
        mock.expect_stop_guiding()
            .returning(|| Ok(rp_guider::GuiderState::Idle));
        mock.expect_clear_calibration()
            .returning(|| Ok(rp_guider::GuiderState::Idle));
        mock.expect_devices()
            .returning(|| Ok(guider_devices(Some("another-mount"), Some(MOCK_UNIQUE_ID))));
    });
    let mut rx = handler.event_bus.subscribe();
    let result = handler
        .move_rotator_inner(move_rot_params(90.0), &Cancel::never())
        .await;
    assert_tool_error(
        result,
        "move_rotator: the guider's mount 'another-mount' is not rp's mount 'mock-id'",
    );
    assert_eq!(
        drain_event_names(&mut rx),
        [
            "move_rotator_started",
            "guide_stopped",
            "move_rotator_failed"
        ]
    );
}

#[tokio::test]
async fn ladder_stops_and_clears_a_run_it_did_not_pause_and_does_not_start_it() {
    for state in [
        rp_guider::GuiderState::Paused,
        rp_guider::GuiderState::StarLost,
        rp_guider::GuiderState::Calibrating,
    ] {
        // No pause and no start is expected: the mock panics on either.
        let handler = ladder_handler(MockRotator::default(), |mock| {
            mock.expect_guiding_stats()
                .returning(move || Ok(stats_in(state)));
            mock.expect_stop_guiding()
                .times(1)
                .returning(|| Ok(rp_guider::GuiderState::Idle));
            mock.expect_clear_calibration()
                .times(1)
                .returning(|| Ok(rp_guider::GuiderState::Idle));
        });
        let mut rx = handler.event_bus.subscribe();
        let ladder = ladder_result(&handler, 90.0).await;
        assert_eq!(ladder["calibration_cleared"], true, "{state}");
        assert_eq!(ladder["guiding_restarted"], false, "{state}");
        let started = rx.try_recv().unwrap();
        assert_eq!(started.event, "move_rotator_started");
        assert_eq!(started.payload["guiding_paused"], false, "{state}");
        assert_eq!(
            drain_event_names(&mut rx),
            ["guide_stopped", "move_rotator_complete"],
            "{state}"
        );
    }
}

#[tokio::test]
async fn ladder_leaves_a_run_it_did_not_pause_alone_at_or_below_the_threshold() {
    // Nothing but the state read is expected: the mock panics on more.
    let handler = ladder_handler(MockRotator::default(), |mock| {
        mock.expect_guiding_stats()
            .returning(|| Ok(stats_in(rp_guider::GuiderState::Paused)));
    });
    let ladder = ladder_result(&handler, 2.0).await;
    assert_eq!(ladder["calibration_cleared"], false);
    assert_eq!(ladder["guiding_restarted"], false);
}

#[tokio::test]
async fn ladder_clears_the_calibrations_of_a_guider_in_no_run_without_a_stop() {
    for state in [
        rp_guider::GuiderState::Idle,
        rp_guider::GuiderState::Looping,
    ] {
        // No stop is expected: the mock panics on one.
        let handler = ladder_handler(MockRotator::default(), |mock| {
            mock.expect_guiding_stats()
                .returning(move || Ok(stats_in(state)));
            mock.expect_clear_calibration()
                .times(1)
                .returning(|| Ok(rp_guider::GuiderState::Idle));
        });
        let ladder = ladder_result(&handler, 90.0).await;
        assert_eq!(ladder["calibration_cleared"], true, "{state}");
        assert_eq!(ladder["guiding_restarted"], false, "{state}");
    }
}

#[tokio::test]
async fn ladder_goes_on_as_for_a_guider_in_no_run_when_the_state_read_fails() {
    // At or below the threshold nothing is sent...
    let handler = ladder_handler(MockRotator::default(), |mock| {
        mock.expect_guiding_stats().returning(|| Err(guider_down()));
    });
    let mut rx = handler.event_bus.subscribe();
    let ladder = ladder_result(&handler, 2.0).await;
    assert_eq!(ladder["calibration_cleared"], false);
    assert_eq!(ladder["guiding_restarted"], false);
    let started = rx.try_recv().unwrap();
    assert_eq!(started.payload["guiding_paused"], false);

    // ...and above it the clear is still owed.
    let handler = ladder_handler(MockRotator::default(), |mock| {
        mock.expect_guiding_stats().returning(|| Err(guider_down()));
        mock.expect_clear_calibration()
            .times(1)
            .returning(|| Ok(rp_guider::GuiderState::Idle));
    });
    let ladder = ladder_result(&handler, 45.0).await;
    assert_eq!(ladder["calibration_cleared"], true);
    assert_eq!(ladder["guiding_restarted"], false);
}

#[tokio::test]
async fn ladder_guider_down_after_a_turn_above_the_threshold_is_a_failed_clear() {
    let handler = ladder_handler(MockRotator::default(), |mock| {
        mock.expect_guiding_stats().returning(|| Err(guider_down()));
        mock.expect_clear_calibration()
            .times(1)
            .returning(|| Err(guider_down()));
    });
    let result = handler
        .move_rotator_inner(move_rot_params(45.0), &Cancel::never())
        .await;
    assert_tool_error(result, "failed to clear the guider's calibrations");
}

fn guiding_stats_active() -> rp_guider::GuidingStats {
    rp_guider::GuidingStats::in_state(rp_guider::GuiderState::Guiding)
}

// -----------------------------------------------------------------------
// Rotator tool addressing. The happy-path move (device motion, poll,
// events, moved_trains) runs against OmniSim in rotator.feature; these
// pin the shared addressing/validation paths that need no device.
// -----------------------------------------------------------------------

use super::built_in::rotator::{MoveRotatorParams, RotatorPositionParams};

fn move_rotator_params(
    rotator_id: Option<&str>,
    train_id: Option<&str>,
    angle: Option<f64>,
) -> MoveRotatorParams {
    MoveRotatorParams {
        rotator_id: rotator_id.map(str::to_string),
        train_id: train_id.map(str::to_string),
        angle,
        lease_id: None,
    }
}

/// One two-rotator train over an offline roster: [r1, r2, cam].
fn two_rotator_trains() -> crate::equipment::trains::TrainModel {
    let equipment: crate::config::EquipmentConfig = serde_json::from_value(serde_json::json!({
        "cameras": [{"id": "cam", "alpaca_url": "http://localhost:1"}],
        "rotators": [
            {"id": "r1", "alpaca_url": "http://localhost:1"},
            {"id": "r2", "alpaca_url": "http://localhost:1"}
        ],
        "optical_trains": [
            {"id": "main", "devices": ["r1", "r2", "cam"]}
        ]
    }))
    .unwrap();
    crate::equipment::trains::TrainModel::try_from_equipment(&equipment).unwrap()
}

#[tokio::test]
async fn move_rotator_rejects_both_addressing_forms() {
    let handler = test_handler(empty_registry());
    let result = handler
        .move_rotator_inner(
            move_rotator_params(Some("r"), Some("main"), Some(5.0)),
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "exactly one of rotator_id or train_id");
}

#[tokio::test]
async fn move_rotator_rejects_missing_addressing() {
    let handler = test_handler(empty_registry());
    let result = handler
        .move_rotator_inner(move_rotator_params(None, None, Some(5.0)), &Cancel::never())
        .await;
    assert_tool_error(result, "exactly one of rotator_id or train_id");
}

#[tokio::test]
async fn move_rotator_requires_an_angle() {
    let handler = test_handler(empty_registry());
    let result = handler
        .move_rotator_inner(move_rotator_params(Some("r"), None, None), &Cancel::never())
        .await;
    assert_tool_error(result, "missing required parameter: angle");
}

#[tokio::test]
async fn move_rotator_validates_the_angle_before_device_resolution() {
    // The rotator does not exist in the registry; an in-range angle
    // would error "rotator not found", so the "angle out of range"
    // error proves the validation order.
    let handler = test_handler(empty_registry());
    for bad in [360.0, -0.1, f64::NAN, f64::INFINITY] {
        let result = handler
            .move_rotator_inner(
                move_rotator_params(Some("r"), None, Some(bad)),
                &Cancel::never(),
            )
            .await;
        assert_tool_error(result, "angle out of range");
    }
}

#[tokio::test]
async fn move_rotator_rejects_an_unknown_rotator() {
    let handler = test_handler(empty_registry());
    let result = handler
        .move_rotator_inner(
            move_rotator_params(Some("r"), None, Some(5.0)),
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "rotator not found: r");
}

#[tokio::test]
async fn move_rotator_rejects_an_unknown_train() {
    let handler = test_handler(empty_registry());
    let result = handler
        .move_rotator_inner(
            move_rotator_params(None, Some("nonexistent"), Some(5.0)),
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "train not found");
}

#[tokio::test]
async fn move_rotator_rejects_a_train_without_a_rotator() {
    let handler = test_handler(empty_registry()).with_trains(cam_trains(200.0));
    let result = handler
        .move_rotator_inner(
            move_rotator_params(None, Some("main"), Some(5.0)),
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "has no rotator");
}

#[tokio::test]
async fn move_rotator_asks_for_the_explicit_id_on_a_two_rotator_train() {
    let handler = test_handler(empty_registry()).with_trains(two_rotator_trains());
    let result = handler
        .move_rotator_inner(
            move_rotator_params(None, Some("main"), Some(5.0)),
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "pass rotator_id");
}

#[tokio::test]
async fn get_rotator_position_shares_the_addressing_resolution() {
    let handler = test_handler(empty_registry()).with_trains(cam_trains(200.0));
    let result = handler
        .get_rotator_position(Parameters(RotatorPositionParams {
            rotator_id: None,
            train_id: Some("main".to_string()),
        }))
        .await;
    assert_tool_error(result, "has no rotator");
}

// -----------------------------------------------------------------------
// Progress-notification emission from long-running blocking helpers.
//
// Each poll loop in `mcp/internals.rs` emits `notifications/progress`
// every `PROGRESS_INTERVAL` while it runs, so a `progressToken`-bearing
// client sees a long tool advance (see `mcp/progress.rs`). These tests
// drive each helper against a mock that reports "not done yet" for a
// controlled number of poll iterations and count emissions on a test
// sink.
//
// -----------------------------------------------------------------------

/// `do_slew_blocking` against a mount that reports `slewing == true`
/// for ~12 s of simulated time and then `false` must fire at least
/// two progress notifications (one each at the 5 s and 10 s marks,
/// per `PROGRESS_INTERVAL == 5 s`).
#[tokio::test(start_paused = true)]
async fn do_slew_blocking_emits_progress_during_slew() {
    // 120 polls × 100 ms tick ≈ 12 s of simulated `slewing()==true`.
    // After 12 s of activity, `PROGRESS_INTERVAL == 5 s` produces a
    // tick at 5 s and at 10 s — assert ≥ 2 emissions. current == target
    // on the mount's side of the pier (travel 0) so the deadline is the
    // `MIN_SLEW_DEADLINE` floor (30 s), comfortably above the 12 s
    // simulated slew — and a canary: a floor dropped below ~12 s would
    // make this slew time out.
    let mount = MockTelescope {
        slewing_true_count: 120,
        side_of_pier_value: Some(ascom_alpaca::api::telescope::PierSide::East),
        ..Default::default()
    };
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    let emitter = super::progress::test_support::CountingProgressEmitter::default();
    let (actual_ra, actual_dec) = handler
        .do_slew_blocking(0.0, 0.0, Duration::ZERO, Some(&emitter), &Cancel::never())
        .await
        .expect("slew completes when the mount reports idle");
    assert_eq!(actual_ra, 0.0);
    assert_eq!(actual_dec, 0.0);
    assert!(
        emitter.count() >= 2,
        "expected ≥ 2 progress notifications over ~12 s of slew, got {}",
        emitter.count()
    );
}

/// `do_park_blocking` against a mount that reports `at_park == false`
/// for ~12 s of simulated time and then `true` must fire at least two
/// progress notifications, same shape as the slew test.
#[tokio::test(start_paused = true)]
async fn do_park_blocking_emits_progress_during_park() {
    let mount = MockTelescope {
        at_park_false_count: 120,
        at_park_value: true,
        ..Default::default()
    };
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    let emitter = super::progress::test_support::CountingProgressEmitter::default();
    handler
        .do_park_blocking(Some(&emitter), &Cancel::never())
        .await
        .expect("park completes when the mount reports at_park");
    assert!(
        emitter.count() >= 2,
        "expected ≥ 2 progress notifications over ~12 s of park, got {}",
        emitter.count()
    );
}

/// `do_capture` against a camera whose `image_ready` returns `false`
/// for ~12 s and then `true` must fire at least two progress
/// notifications during the readout-wait poll loop.
///
/// Uses the same `temp_dir`-redirected `SessionConfig` shape as the
/// other `do_capture` tests so the FITS write inside `do_capture`
/// lands in a sandbox.
#[tokio::test(start_paused = true)]
async fn do_capture_emits_progress_during_readout_wait() {
    let cam = MockCamera {
        not_ready_count: 120,
        ..Default::default()
    };
    let tmp = tempfile::tempdir().expect("temp dir");
    let mut handler = test_handler(camera_registry(Arc::new(cam)));
    handler.session_config = SessionConfig {
        data_directory: tmp.path().to_string_lossy().to_string(),
    };
    let emitter = super::progress::test_support::CountingProgressEmitter::default();
    let (_image_path, _document_id) = handler
        .do_capture(
            CaptureRequest {
                gain: None,
                offset: None,
                readout_mode: None,
                camera_id: "cam",
                duration: Duration::from_millis(50),
                binning: rp_vocabulary::Binning { x: 1, y: 1 },
                target: None,
                frame_type: None,
                light_source: None,
                lease_id: None,
            },
            Some(&emitter),
            &Cancel::never(),
        )
        .await
        .expect("capture completes when image_ready flips true");
    assert!(
        emitter.count() >= 2,
        "expected ≥ 2 progress notifications over ~12 s of readout wait, got {}",
        emitter.count()
    );
}

/// A typed capture's target is resolved before its exposure starts: with
/// no target store, the capture is refused over the store, not over the
/// camera's failing `start_exposure`, which it never reaches.
#[tokio::test]
async fn do_capture_refuses_a_target_without_a_store_before_starting_the_exposure() {
    let cam = MockCamera {
        fail_start_exposure: true,
        ..Default::default()
    };
    let handler = test_handler(camera_registry(Arc::new(cam)));
    let err = handler
        .do_capture(
            CaptureRequest {
                gain: None,
                offset: None,
                readout_mode: None,
                camera_id: "cam",
                duration: Duration::from_mins(5),
                binning: rp_vocabulary::Binning { x: 1, y: 1 },
                target: Some("m33"),
                frame_type: Some(rp_vocabulary::FrameType::Light),
                light_source: None,
                lease_id: None,
            },
            None,
            &Cancel::never(),
        )
        .await
        .unwrap_err();
    assert_eq!(err, "capture: target store not configured");
}

/// `None` for the progress emitter is the default for unit tests and
/// for MCP clients that didn't send a `progressToken`. The helpers
/// must remain functionally identical — pin that the slew still
/// completes correctly when no sink is supplied.
#[tokio::test(start_paused = true)]
async fn do_slew_blocking_with_none_emitter_is_a_noop() {
    let mount = MockTelescope {
        slewing_true_count: 5,
        ..Default::default()
    };
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    let result = handler
        .do_slew_blocking(0.0, 0.0, Duration::ZERO, None, &Cancel::never())
        .await;
    result.expect("slew with None emitter still completes");
}

/// `ProgressSink::from_peer_and_meta` returns `None` when `_meta`
/// carries no `progressToken`. The helper is consequently a no-op for
/// any client (or BDD harness) that doesn't opt in.
#[test]
fn progress_sink_returns_none_without_progress_token() {
    // Build an empty RequestMetaObject — no progressToken set. We can't
    // easily construct a real `Peer<RoleServer>` from outside rmcp (its
    // constructor is `pub(crate)`), but the meta-only path through
    // `RequestMetaObject::get_progress_token()` is enough to pin the
    // contract: any None on the meta side must turn into a None sink.
    let meta = rmcp::model::RequestMetaObject::default();
    assert!(
        meta.get_progress_token().is_none(),
        "default RequestMetaObject should not carry a progressToken"
    );
}

/// Companion to `do_capture_emits_progress_during_readout_wait`. With a
/// `duration` longer than `PROGRESS_INTERVAL`, every tick fired while the
/// camera is still shuttering falls in the `elapsed < duration` arm, so
/// the emitted phase is `"exposing"` — the branch the 50 ms-duration
/// readout test never reaches.
#[tokio::test(start_paused = true)]
async fn do_capture_emits_exposing_phase_before_readout() {
    // `not_ready_count: 120` ≈ 12 s of `image_ready==false`; a 60 s
    // `duration` keeps the 5 s and 10 s emit marks inside the exposure
    // window, so each is tagged `"exposing"`.
    let cam = MockCamera {
        not_ready_count: 120,
        ..Default::default()
    };
    let tmp = tempfile::tempdir().expect("temp dir");
    let mut handler = test_handler(camera_registry(Arc::new(cam)));
    handler.session_config = SessionConfig {
        data_directory: tmp.path().to_string_lossy().to_string(),
    };
    let emitter = super::progress::test_support::CountingProgressEmitter::default();
    handler
        .do_capture(
            CaptureRequest {
                gain: None,
                offset: None,
                readout_mode: None,
                camera_id: "cam",
                duration: Duration::from_mins(1),
                binning: rp_vocabulary::Binning { x: 1, y: 1 },
                target: None,
                frame_type: None,
                light_source: None,
                lease_id: None,
            },
            Some(&emitter),
            &Cancel::never(),
        )
        .await
        .expect("capture completes when image_ready flips true");
    assert!(
        emitter.count() >= 2,
        "expected ≥ 2 progress notifications during the exposure window, got {}",
        emitter.count()
    );
    assert!(
        emitter
            .records()
            .iter()
            .any(|(_, _, msg)| msg.as_deref() == Some("exposing")),
        "expected at least one tick tagged \"exposing\", got {:?}",
        emitter.records()
    );
}

/// `do_move_focuser_under` against a focuser that reports
/// `is_moving == true` for ~12 s and then `false` must fire at least two
/// progress notifications (5 s + 10 s marks) tagged `"focuser_moving"`
/// during the settle poll — the focuser counterpart to the slew/park/
/// capture progress tests. The target (10000) sits far enough from the
/// current position (4321) that the predicted deadline
/// (`5679 / 500 × 2 ≈ 22.7 s`) comfortably covers the 12 s move; the mock
/// reads back the target once it reports idle.
#[tokio::test(start_paused = true)]
async fn do_move_focuser_blocking_emits_progress_during_move() {
    let foc = MockFocuser {
        is_moving_true_count: 120,
        position_value: 4321,
        ..Default::default()
    };
    let handler = test_handler(focuser_registry(Arc::new(foc), None, None));
    let emitter = super::progress::test_support::CountingProgressEmitter::default();
    let outcome = handler
        .do_move_focuser_under("foc", 10000, None, Some(&emitter), &Cancel::never())
        .await
        .expect("move completes when the focuser reports idle");
    assert_eq!(outcome.position, 10000);
    assert!(!outcome.backlash_compensated);
    assert!(
        emitter.count() >= 2,
        "expected ≥ 2 progress notifications over ~12 s of focuser move, got {}",
        emitter.count()
    );
    assert!(
        emitter
            .records()
            .iter()
            .any(|(_, _, msg)| msg.as_deref() == Some("focuser_moving")),
        "expected at least one tick tagged \"focuser_moving\", got {:?}",
        emitter.records()
    );
}

/// `do_slew_blocking` with a `settle_after` longer than
/// `PROGRESS_INTERVAL` emits one `"settling"` tick even when the slew
/// itself finishes immediately — covers the settle-phase emit that the
/// during-slew test (zero settle) never reaches.
#[tokio::test(start_paused = true)]
async fn do_slew_blocking_emits_progress_during_settle() {
    // `slewing_true_count: 0` ⇒ the mount reports idle on the first poll,
    // so `poll_slewing_until_idle` returns without emitting; the only tick
    // is the settle one (`settle_after == 10 s >= PROGRESS_INTERVAL`).
    let mount = MockTelescope {
        slewing_true_count: 0,
        ..Default::default()
    };
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    let emitter = super::progress::test_support::CountingProgressEmitter::default();
    handler
        .do_slew_blocking(
            0.0,
            0.0,
            Duration::from_secs(10),
            Some(&emitter),
            &Cancel::never(),
        )
        .await
        .expect("slew + settle completes");
    assert!(
        emitter
            .records()
            .iter()
            .any(|(_, _, msg)| msg.as_deref() == Some("settling")),
        "expected a tick tagged \"settling\", got {:?}",
        emitter.records()
    );
}

/// Complement to the settle test: a non-zero `settle_after` *below*
/// `PROGRESS_INTERVAL` enters the `Some(sink)` block but skips the emit
/// (the `settle_after >= PROGRESS_INTERVAL` guard is false), so no tick
/// is sent. Pins the short-settle branch so brief corrective slews don't
/// spam progress.
#[tokio::test(start_paused = true)]
async fn do_slew_blocking_skips_settle_tick_below_interval() {
    let mount = MockTelescope {
        slewing_true_count: 0,
        ..Default::default()
    };
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    let emitter = super::progress::test_support::CountingProgressEmitter::default();
    handler
        .do_slew_blocking(
            0.0,
            0.0,
            Duration::from_secs(2),
            Some(&emitter),
            &Cancel::never(),
        )
        .await
        .expect("slew + short settle completes");
    assert_eq!(
        emitter.count(),
        0,
        "a settle below PROGRESS_INTERVAL must emit no tick, got {:?}",
        emitter.records()
    );
}

/// Exercises the *live* `ProgressSink::emit` (not the `CountingProgressEmitter`
/// double): builds a real `Peer<RoleServer>` via `serve_directly` over an
/// in-memory tokio duplex. `serve_directly` skips the init handshake, so no
/// client is required — the server end backs the peer, and the client end is
/// held open (unread) so the single outbound notification buffers instead of
/// erroring. Pins that `from_peer_and_meta` yields a sink when a
/// `progressToken` is present and that `emit` performs a `notify_progress`
/// send without panicking. A 5 s timeout guards against a transport wedge.
#[tokio::test]
async fn progress_sink_emit_sends_via_real_peer() {
    use super::progress::{ProgressEmitter, ProgressSink};
    use rmcp::model::{NumberOrString, ProgressToken, RequestMetaObject};

    let (server_io, _client_io) = tokio::io::duplex(4096);
    let (rx, tx) = tokio::io::split(server_io);
    let service = test_handler(camera_registry(Arc::new(MockCamera::default())));
    let running = rmcp::service::serve_directly(service, (rx, tx), None);
    let peer = running.peer().clone();

    let meta = RequestMetaObject::with_progress_token(ProgressToken(NumberOrString::Number(1)));
    let sink = ProgressSink::from_peer_and_meta(peer, &meta)
        .expect("meta carries a progressToken => Some(sink)");

    tokio::time::timeout(
        Duration::from_secs(5),
        sink.emit(5.0, Some(60.0), Some("exposing".to_string())),
    )
    .await
    .expect("emit completed within the timeout");

    // `_client_io` and `running` are held to here so the session worker is
    // alive (and the duplex buffer un-closed) while the notification drains;
    // both shut down on drop at end of scope.
    drop(running);
}

// -----------------------------------------------------------------------
// Operation-event triple tests (rp.md § Event Envelope)
//
// Each blocking helper emits a `*_started` envelope at entry and a
// `*_complete` / `*_failed` envelope at exit, all sharing one
// `operation_id`. The assertion seam is the `EventBus` broadcast
// `Receiver` — exercising the real production fan-out path with no
// test-only abstraction. `emit_operation` publishes
// synchronously, so by the time a helper returns its envelopes are
// already queued on a receiver that subscribed beforehand.
// -----------------------------------------------------------------------

/// Drain the next envelope, failing the test (rather than hanging) if
/// none is queued within a generous bound.
async fn next_event(
    rx: &mut tokio::sync::broadcast::Receiver<crate::events::EventEnvelope>,
) -> crate::events::EventEnvelope {
    tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .expect("expected an operation event but the channel stayed empty")
        .expect("event channel closed or lagged")
}

/// Assert the channel has no further envelope queued.
async fn assert_no_more_events(
    rx: &mut tokio::sync::broadcast::Receiver<crate::events::EventEnvelope>,
) {
    assert!(
        tokio::time::timeout(Duration::from_millis(50), rx.recv())
            .await
            .is_err(),
        "expected no further operation events on the bus"
    );
}

/// Assertions common to every `*_complete` / `*_failed` envelope: it
/// shares the started envelope's `operation_id`, carries a fresh
/// `event_id` and a strictly greater `event_seq`, has the full timing
/// trio, and never carries the deadline fields (those ride only the
/// matching `*_started`, and only for operations with a predictive
/// deadline). The start envelope's deadline fields are asserted
/// per-operation by that operation's own test.
fn assert_end_mirrors_start(
    start: &crate::events::EventEnvelope,
    end: &crate::events::EventEnvelope,
) {
    assert_eq!(
        start.operation_id, end.operation_id,
        "started and ended envelopes must share one operation_id"
    );
    assert!(start.operation_id.is_some(), "operation_id must be present");
    assert_ne!(
        start.event_id, end.event_id,
        "each emission carries its own event_id"
    );
    assert!(
        end.event_seq > start.event_seq,
        "event_seq is monotonic across the triple"
    );
    assert!(start.started_at.is_some(), "started_at present on start");
    assert!(end.started_at.is_some(), "started_at echoed on end");
    assert!(end.ended_at.is_some(), "ended_at present on end");
    assert!(end.elapsed_ms.is_some(), "elapsed_ms present on end");
    assert!(
        start.ended_at.is_none(),
        "no ended_at on the start envelope"
    );
    // The matching `*_started` envelope carries deadline fields only for
    // operations with a predictive deadline (slew, park, move_focuser,
    // exposure, centering, and guide/dither when a settle timeout is
    // resolved); every other operation's start must
    // still omit them. Slew/park/move_focuser/exposure/centering always
    // predict, so those are keyed off the event name (each such
    // operation's start is asserted present by its own test). Guide/dither
    // predict only conditionally, so those are keyed off whether the start
    // envelope actually carries a deadline — that way any guide/dither test
    // built on `GuiderDefaults::default()` (no settle timeout) gets its
    // omission checked here for free, not just by the one dedicated test
    // (`start_guiding_without_a_settle_timeout_omits_the_deadline`).
    let has_predictive_deadline = start.event.starts_with("slew")
        || start.event.starts_with("park")
        || start.event.starts_with("move_focuser")
        || start.event.starts_with("exposure")
        || start.event.starts_with("centering")
        || ((start.event.starts_with("guide") || start.event.starts_with("dither"))
            && start.predicted_duration_ms.is_some());
    if !has_predictive_deadline {
        assert!(
            start.predicted_duration_ms.is_none(),
            "{} start envelope must omit predicted_duration_ms",
            start.event
        );
        assert!(
            start.max_duration_ms.is_none(),
            "{} start envelope must omit max_duration_ms",
            start.event
        );
    }
    assert!(
        end.predicted_duration_ms.is_none(),
        "the end envelope must not carry predicted_duration_ms"
    );
    assert!(
        end.max_duration_ms.is_none(),
        "the end envelope must not carry max_duration_ms"
    );
}

#[tokio::test]
async fn slew_emits_started_complete_triple() {
    // Sidereal time 0 h puts the target at hour angle 13.3 h, east of
    // the meridian: imaged from pier West, the side the mount is on.
    let mount = MockTelescope {
        ra_value: 10.6847,
        dec_value: 41.2689,
        side_of_pier_value: Some(ascom_alpaca::api::telescope::PierSide::West),
        ..Default::default()
    };
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    let mut rx = handler.event_bus.subscribe();

    let (actual_ra, actual_dec) = handler
        .do_slew_blocking(10.6847, 41.2689, Duration::ZERO, None, &Cancel::never())
        .await
        .unwrap();
    assert_eq!(actual_ra, 10.6847);
    assert_eq!(actual_dec, 41.2689);

    let started = next_event(&mut rx).await;
    let complete = next_event(&mut rx).await;
    assert_no_more_events(&mut rx).await;

    assert_eq!(started.event, "slew_started");
    assert_eq!(complete.event, "slew_complete");
    assert_eq!(started.payload["ra"], 10.6847);
    assert_eq!(started.payload["dec"], 41.2689);
    assert_eq!(complete.payload["actual_ra"], 10.6847);
    assert_eq!(complete.payload["actual_dec"], 41.2689);
    assert_end_mirrors_start(&started, &complete);

    // current == target (the mock reports the slew target as its current
    // pointing) on the mount's side of the pier, so the travel is 0:
    // predicted floors at 0 ms and max at the 30 s MIN_SLEW_DEADLINE
    // floor.
    assert_eq!(started.predicted_duration_ms, Some(0));
    assert_eq!(started.max_duration_ms, Some(30000));
}

/// The `slew_started` envelope carries a deadline sized from the axis
/// travel to the target. Current pointing (0h, 0°) → target (0h, 60°) on
/// pier East, the target on the meridian, turns the declination axis 60°
/// = 216000″; at the default 7200″/s rate with no settle, predicted =
/// 30 s and max = max(30 × 3, 30 s floor) = 90 s (target chosen large
/// enough that `predicted × 3` clears the floor, so the travel scaling —
/// not the floor — is what's asserted).
#[tokio::test]
async fn slew_started_carries_travel_scaled_deadline() {
    let mount = MockTelescope {
        ra_value: 0.0,
        dec_value: 0.0,
        side_of_pier_value: Some(ascom_alpaca::api::telescope::PierSide::East),
        ..Default::default()
    };
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    let mut rx = handler.event_bus.subscribe();

    handler
        .do_slew_blocking(0.0, 60.0, Duration::ZERO, None, &Cancel::never())
        .await
        .unwrap();

    let started = next_event(&mut rx).await;
    assert_eq!(started.event, "slew_started");
    assert_eq!(
        started.predicted_duration_ms,
        Some(30000),
        "60° / 7200 arcsec·s⁻¹ = 30 s predicted"
    );
    assert_eq!(
        started.max_duration_ms,
        Some(90000),
        "max = predicted × 3 = 90 s (above the 30 s floor)"
    );
}

/// A mount pointing at the California Nebula (RA 4.02 h, Dec +36.5°) on
/// pier East, slewing to vdB 34 (RA 5.27 h, Dec +34.3°): 15.5° apart on
/// the sky and 1.25 h apart in hour angle. Sidereal time 4.46 h puts the
/// nebula 0.44 h west of the meridian and vdB 34 0.81 h east of it.
fn mount_west_of_the_meridian_on_pier_east() -> MockTelescope {
    MockTelescope {
        ra_value: 4.02,
        dec_value: 36.5,
        side_of_pier_value: Some(ascom_alpaca::api::telescope::PierSide::East),
        sidereal_time_value: Some(4.46),
        ..Default::default()
    }
}

/// The `(predicted_duration_ms, max_duration_ms)` the `slew_started` of
/// a slew to vdB 34 carries, from a handler at `site`.
async fn deadline_of_slew_to_vdb_34(
    mount: MockTelescope,
    site: Option<rp_ephemeris::Site>,
) -> (Option<u64>, Option<u64>) {
    let handler = McpHandler::new(
        Arc::new(mount_registry(Arc::new(mount), None)),
        Arc::new(crate::events::EventBus::from_config(&[], None).unwrap()),
        SessionConfig {
            data_directory: std::env::temp_dir()
                .join("rp-unit-test")
                .to_string_lossy()
                .to_string(),
        },
        ImageCache::new(64, 4, std::path::PathBuf::from("/nonexistent"), 0),
        site,
    );
    let mut rx = handler.event_bus.subscribe();
    handler
        .do_slew_blocking(5.27, 34.3, Duration::ZERO, None, &Cancel::never())
        .await
        .unwrap();
    let started = next_event(&mut rx).await;
    assert_eq!(started.event, "slew_started");
    (started.predicted_duration_ms, started.max_duration_ms)
}

/// A 15° slew across the meridian changes pier side, so its deadline is
/// sized for the flip: the right ascension axis turns 180° − 18.75° =
/// 161.25°, more than the declination axis's 109.2° over the north pole,
/// so predicted = 161.25° / 2°/s = 80.625 s and max = 241.875 s.
#[tokio::test]
async fn slew_across_the_meridian_is_sized_for_the_flip() {
    let deadline =
        deadline_of_slew_to_vdb_34(mount_west_of_the_meridian_on_pier_east(), Some(test_site()))
            .await;
    assert_eq!(deadline, (Some(80_625), Some(241_875)));
}

/// The same 15° slew with both targets west of the meridian stays on
/// pier East: 18.75° of right ascension, so the deadline is the 30 s
/// floor, as a slew sized by its distance on the sky has.
#[tokio::test]
async fn slew_on_its_side_of_the_pier_keeps_the_floor() {
    let mount = MockTelescope {
        sidereal_time_value: Some(6.02),
        ..mount_west_of_the_meridian_on_pier_east()
    };
    let deadline = deadline_of_slew_to_vdb_34(mount, Some(test_site())).await;
    assert_eq!(deadline, (Some(9_375), Some(30_000)));
}

/// A mount on pier West whose driver answers `destination` for a slew to
/// any target.
fn mount_on_pier_west_sent_to(
    destination: Option<ascom_alpaca::api::telescope::PierSide>,
) -> MockTelescope {
    MockTelescope {
        side_of_pier_value: Some(ascom_alpaca::api::telescope::PierSide::West),
        destination_side_of_pier_value: destination,
        ..Default::default()
    }
}

/// Slew `mount` to a target keeping its pier side: how the slew ended,
/// and the names of the events it emitted.
async fn slew_keeping_pier_side(
    mount: MockTelescope,
) -> (
    Result<(f64, f64), crate::imaging::tools::center_on_target::SlewFailure>,
    Vec<String>,
) {
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    let mut rx = handler.event_bus.subscribe();
    let slewed = handler
        .do_slew_keeping_pier_side(5.0, 20.0, Duration::ZERO, None, &Cancel::never())
        .await;
    let mut events = Vec::new();
    while let Ok(envelope) = rx.try_recv() {
        events.push(envelope.event);
    }
    (slewed, events)
}

#[tokio::test]
async fn slew_keeping_its_pier_side_is_not_made_across_the_pier() {
    use crate::meridian_flip::Side;

    let mount = mount_on_pier_west_sent_to(Some(ascom_alpaca::api::telescope::PierSide::East));
    let (slewed, events) = slew_keeping_pier_side(mount).await;
    assert_eq!(
        slewed.unwrap_err(),
        crate::imaging::tools::center_on_target::SlewFailure::PierSideChange {
            from: Side::West,
            to: Side::East,
        }
    );
    assert_eq!(events, Vec::<String>::new());
}

#[tokio::test]
async fn slew_keeping_its_pier_side_is_made_on_its_side() {
    let mount = mount_on_pier_west_sent_to(Some(ascom_alpaca::api::telescope::PierSide::West));
    let (slewed, events) = slew_keeping_pier_side(mount).await;
    slewed.unwrap();
    assert_eq!(events, vec!["slew_started", "slew_complete"]);
}

/// A driver that cannot predict its slews holds none of them up.
#[tokio::test]
async fn slew_keeping_its_pier_side_is_made_when_the_driver_cannot_predict() {
    let (slewed, _events) = slew_keeping_pier_side(mount_on_pier_west_sent_to(None)).await;
    slewed.unwrap();
}

/// The `slew` tool goes where the driver takes it: an acquisition's slew
/// is the one that changes sides.
#[tokio::test]
async fn slew_free_to_change_its_pier_side_is_made_across_the_pier() {
    let mount = mount_on_pier_west_sent_to(Some(ascom_alpaca::api::telescope::PierSide::East));
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    handler
        .do_slew_blocking(5.0, 20.0, Duration::ZERO, None, &Cancel::never())
        .await
        .unwrap();
}

/// Without its sidereal time the driver's prediction of the other side
/// is enough to size the slew for the flip.
#[tokio::test]
async fn slew_the_driver_predicts_across_the_pier_is_sized_for_the_flip() {
    let mount = MockTelescope {
        sidereal_time_value: None,
        destination_side_of_pier_value: Some(ascom_alpaca::api::telescope::PierSide::West),
        ..mount_west_of_the_meridian_on_pier_east()
    };
    let deadline = deadline_of_slew_to_vdb_34(mount, Some(test_site())).await;
    assert_eq!(deadline, (Some(80_625), Some(241_875)));
}

/// With no `site` the pole the declination axis goes over is unknown, so
/// the flip is sized over the farther one: 180° + 70.8° = 250.8°.
#[tokio::test]
async fn slew_across_the_meridian_without_a_site_goes_over_the_farther_pole() {
    let deadline =
        deadline_of_slew_to_vdb_34(mount_west_of_the_meridian_on_pier_east(), None).await;
    assert_eq!(deadline, (Some(125_400), Some(376_200)));
}

/// A mount that reports no pier side cannot say which way round the pier
/// the slew goes, so it is sized for `park`'s worst case, 180°: predicted
/// = 90 s and max = 270 s.
#[tokio::test]
async fn slew_of_a_mount_reporting_no_side_is_sized_for_the_worst_case() {
    let mount = MockTelescope {
        side_of_pier_value: None,
        ..mount_west_of_the_meridian_on_pier_east()
    };
    let deadline = deadline_of_slew_to_vdb_34(mount, Some(test_site())).await;
    assert_eq!(deadline, (Some(90_000), Some(270_000)));
}

/// A mount that reports its side but neither its sidereal time nor a
/// prediction for the target is sized for the worst case too.
#[tokio::test]
async fn slew_without_hour_angle_or_prediction_is_sized_for_the_worst_case() {
    let mount = MockTelescope {
        sidereal_time_value: None,
        ..mount_west_of_the_meridian_on_pier_east()
    };
    let deadline = deadline_of_slew_to_vdb_34(mount, Some(test_site())).await;
    assert_eq!(deadline, (Some(90_000), Some(270_000)));
}

/// When the pre-slew pointing read fails the deadline can't
/// be predicted, so `slew_started` omits the deadline fields and the slew
/// proceeds on the fallback ceiling. (Here the same failing read also
/// fails the post-slew read, so the operation ends in error — the point
/// under test is that the started envelope carries no deadline fields.)
#[tokio::test]
async fn slew_started_omits_deadline_when_pointing_read_fails() {
    let mount = MockTelescope {
        fail_right_ascension: true,
        ..Default::default()
    };
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    let mut rx = handler.event_bus.subscribe();

    let err = handler
        .do_slew_blocking(0.0, 10.0, Duration::ZERO, None, &Cancel::never())
        .await
        .unwrap_err();
    assert!(err.contains("right_ascension"), "got: {err}");

    let started = next_event(&mut rx).await;
    assert_eq!(started.event, "slew_started");
    assert!(
        started.predicted_duration_ms.is_none(),
        "fallback path must omit predicted_duration_ms"
    );
    assert!(
        started.max_duration_ms.is_none(),
        "fallback path must omit max_duration_ms"
    );
}

/// A finite, positive, but absurdly small slew rate makes
/// `travel / rate` a *finite* value far too large for `Duration` to hold
/// — the case a bare `is_finite()` check misses (it slips through to
/// `Duration::from_secs_f64`, which panics on overflow). `compute_slew_deadline`
/// rejects it via `try_from_secs_f64` and falls back (300 s ceiling,
/// deadline fields omitted) rather than crashing.
#[tokio::test]
async fn slew_deadline_overflow_falls_back_without_panic() {
    let registry = crate::equipment::EquipmentRegistry {
        safety_monitors: vec![],
        cameras: vec![],
        filter_wheels: vec![],
        cover_calibrators: vec![],
        focusers: vec![],
        mount: Some(crate::equipment::MountEntry {
            config: crate::config::MountConfig {
                alpaca_url: "http://localhost:1".to_string(),
                device_number: 0,
                unique_id: None,
                settle_after_slew: None,
                slew_rate_arcsec_per_sec: crate::config::mount::SlewRateArcsecPerSec::try_new(
                    1e-20,
                )
                .unwrap(),
                guiding: None,
                auth: None,
                power_cut_keeps_pose: None,
                meridian_flip: None,
            },
            session: crate::equipment::DeviceSession::connected(Arc::new(MockTelescope::default())),
        }),
        ..Default::default()
    };
    let handler = test_handler(registry);
    let mut rx = handler.event_bus.subscribe();

    // The mock reports no pier side, so the travel is the 180° worst
    // case: 180° / 1e-20 arcsec·s⁻¹ ≈ 6.5e25 s — finite but far beyond
    // Duration's range, so the prediction is rejected and the slew
    // completes on the fallback deadline.
    handler
        .do_slew_blocking(0.0, 80.0, Duration::ZERO, None, &Cancel::never())
        .await
        .unwrap();

    let started = next_event(&mut rx).await;
    assert_eq!(started.event, "slew_started");
    assert!(
        started.predicted_duration_ms.is_none(),
        "overflow must fall back and omit predicted_duration_ms"
    );
    assert!(started.max_duration_ms.is_none());
}

#[tokio::test]
async fn slew_failure_emits_started_then_failed() {
    let mount = MockTelescope {
        fail_slew: true,
        ..Default::default()
    };
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    let mut rx = handler.event_bus.subscribe();

    let err = handler
        .do_slew_blocking(0.0, 0.0, Duration::ZERO, None, &Cancel::never())
        .await
        .unwrap_err();
    assert!(err.contains("failed to slew"));

    let started = next_event(&mut rx).await;
    let failed = next_event(&mut rx).await;
    assert_no_more_events(&mut rx).await;

    assert_eq!(started.event, "slew_started");
    assert_eq!(failed.event, "slew_failed");
    assert!(failed.payload["error"]
        .as_str()
        .unwrap()
        .contains("failed to slew"));
    assert_end_mirrors_start(&started, &failed);
}

#[tokio::test]
async fn park_emits_started_complete_triple() {
    let mount = MockTelescope {
        at_park_value: true,
        ..Default::default()
    };
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    let mut rx = handler.event_bus.subscribe();

    handler
        .do_park_blocking(None, &Cancel::never())
        .await
        .unwrap();

    let started = next_event(&mut rx).await;
    let complete = next_event(&mut rx).await;
    assert_no_more_events(&mut rx).await;

    assert_eq!(started.event, "park_started");
    assert_eq!(complete.event, "park_complete");
    assert_end_mirrors_start(&started, &complete);

    // No park coordinates are knowable via Alpaca, so the deadline is
    // the worst-case 180° traverse at the default 7200″/s rate: predicted =
    // 648000″ / 7200 = 90 s, max = 90 × 2 = 180 s (above the 60 s floor).
    assert_eq!(started.predicted_duration_ms, Some(90000));
    assert_eq!(started.max_duration_ms, Some(180_000));
}

#[tokio::test]
async fn move_focuser_emits_started_complete_triple() {
    let foc = MockFocuser {
        position_value: 4321,
        ..Default::default()
    };
    let handler = test_handler(focuser_registry(Arc::new(foc), None, None));
    let mut rx = handler.event_bus.subscribe();

    let outcome = handler
        .do_move_focuser_under("foc", 4321, None, None, &Cancel::never())
        .await
        .unwrap();
    assert_eq!(outcome.position, 4321);

    let started = next_event(&mut rx).await;
    let complete = next_event(&mut rx).await;
    assert_no_more_events(&mut rx).await;

    assert_eq!(started.event, "move_focuser_started");
    assert_eq!(complete.event, "move_focuser_complete");
    assert_eq!(started.payload["focuser_id"], "foc");
    assert_eq!(started.payload["position"], 4321);
    assert_eq!(complete.payload["position"], 4321);
    assert_end_mirrors_start(&started, &complete);

    // Current == target (4321) ⇒ distance 0, so predicted floors at
    // 0 ms and max at the 5 s MIN_FOCUSER_DEADLINE floor.
    assert_eq!(started.predicted_duration_ms, Some(0));
    assert_eq!(started.max_duration_ms, Some(5000));
}

/// The `move_focuser_started` envelope carries a deadline sized from
/// the step travel. Current 0 → target 10000 at the default 500 steps/s is
/// predicted = 20 s and max = max(20 × 2, 5 s floor) = 40 s (target chosen
/// large enough that `predicted × 2` clears the floor, so the distance
/// scaling — not the floor — is what's asserted).
#[tokio::test]
async fn move_focuser_started_carries_distance_scaled_deadline() {
    let foc = MockFocuser {
        position_value: 0,
        ..Default::default()
    };
    let handler = test_handler(focuser_registry(Arc::new(foc), None, None));
    let mut rx = handler.event_bus.subscribe();

    handler
        .do_move_focuser_under("foc", 10000, None, None, &Cancel::never())
        .await
        .unwrap();

    let started = next_event(&mut rx).await;
    assert_eq!(started.event, "move_focuser_started");
    assert_eq!(
        started.predicted_duration_ms,
        Some(20000),
        "10000 steps / 500 steps·s⁻¹ = 20 s predicted"
    );
    assert_eq!(
        started.max_duration_ms,
        Some(40000),
        "max = predicted × 2 = 40 s (above the 5 s floor)"
    );
}

/// When the pre-move position read fails the deadline can't
/// be predicted, so `move_focuser_started` omits the deadline fields and the
/// move proceeds on the fallback ceiling. (Here the same failing read also
/// fails the post-move read, so the operation ends in error — the point
/// under test is that the started envelope carries no deadline fields.)
#[tokio::test]
async fn move_focuser_started_omits_deadline_when_position_read_fails() {
    let foc = MockFocuser {
        fail_position: true,
        ..Default::default()
    };
    let handler = test_handler(focuser_registry(Arc::new(foc), None, None));
    let mut rx = handler.event_bus.subscribe();

    let _ = handler
        .do_move_focuser_under("foc", 1000, None, None, &Cancel::never())
        .await;

    let started = next_event(&mut rx).await;
    assert_eq!(started.event, "move_focuser_started");
    assert!(
        started.predicted_duration_ms.is_none(),
        "fallback path must omit predicted_duration_ms"
    );
    assert!(
        started.max_duration_ms.is_none(),
        "fallback path must omit max_duration_ms"
    );
}

#[tokio::test]
async fn move_focuser_failure_emits_started_then_failed() {
    let foc = MockFocuser {
        fail_move: true,
        ..Default::default()
    };
    let handler = test_handler(focuser_registry(Arc::new(foc), None, None));
    let mut rx = handler.event_bus.subscribe();

    let err = handler
        .do_move_focuser_under("foc", 1000, None, None, &Cancel::never())
        .await
        .unwrap_err();
    assert!(err.contains("failed to move focuser"));

    let started = next_event(&mut rx).await;
    let failed = next_event(&mut rx).await;
    assert_no_more_events(&mut rx).await;

    assert_eq!(started.event, "move_focuser_started");
    assert_eq!(failed.event, "move_focuser_failed");
    assert_end_mirrors_start(&started, &failed);
}

// ---- backlash compensation + the settle rule (rp.md § Focuser Tool Details) ----

#[test]
fn plan_focuser_legs_without_a_block_is_a_single_leg() {
    use super::internals::plan_focuser_legs;
    assert_eq!(
        plan_focuser_legs(1000, 500, None, (None, None)),
        (vec![500], false)
    );
    assert_eq!(
        plan_focuser_legs(1000, 1500, None, (None, None)),
        (vec![1500], false)
    );
}

#[test]
fn plan_focuser_legs_overshoots_a_move_against_an_outward_approach() {
    use super::internals::plan_focuser_legs;
    use crate::config::focuser::BacklashApproach;
    let block = backlash(BacklashApproach::Out, 100);
    assert_eq!(
        plan_focuser_legs(1000, 500, Some(&block), (None, None)),
        (vec![400, 500], true)
    );
    // Already travelling outward: single leg.
    assert_eq!(
        plan_focuser_legs(1000, 1500, Some(&block), (None, None)),
        (vec![1500], false)
    );
    // Zero distance: single leg.
    assert_eq!(
        plan_focuser_legs(1000, 1000, Some(&block), (None, None)),
        (vec![1000], false)
    );
}

#[test]
fn plan_focuser_legs_overshoots_a_move_against_an_inward_approach() {
    use super::internals::plan_focuser_legs;
    use crate::config::focuser::BacklashApproach;
    let block = backlash(BacklashApproach::In, 100);
    assert_eq!(
        plan_focuser_legs(1000, 1500, Some(&block), (None, None)),
        (vec![1600, 1500], true)
    );
    assert_eq!(
        plan_focuser_legs(1000, 500, Some(&block), (None, None)),
        (vec![500], false)
    );
}

#[test]
fn plan_focuser_legs_clamps_the_overshoot_to_the_bounds() {
    use super::internals::plan_focuser_legs;
    use crate::config::focuser::BacklashApproach;
    let outward = backlash(BacklashApproach::Out, 500);
    // Room left below the target: clamped, still compensated.
    assert_eq!(
        plan_focuser_legs(1000, 900, Some(&outward), (Some(800), None)),
        (vec![800, 900], true)
    );
    // Target on the bound: nowhere to overshoot.
    assert_eq!(
        plan_focuser_legs(1000, 800, Some(&outward), (Some(800), None)),
        (vec![800], false)
    );
    let inward = backlash(BacklashApproach::In, 500);
    assert_eq!(
        plan_focuser_legs(1000, 1100, Some(&inward), (None, Some(1200))),
        (vec![1200, 1100], true)
    );
    assert_eq!(
        plan_focuser_legs(1000, 1200, Some(&inward), (None, Some(1200))),
        (vec![1200], false)
    );
}

/// A compensated move through the blocking helper: the focuser is
/// commanded to the overshoot first and then the target, the started
/// envelope flags the compensation and sizes its deadline from both
/// legs (1000 → 400 → 500 = 700 steps at 500 steps/s = 1.4 s predicted,
/// each leg's max floored at 5 s, 10 s in all), and the outcome reports
/// the target.
#[tokio::test]
async fn do_move_focuser_blocking_compensates_a_move_against_the_approach() {
    use crate::config::focuser::BacklashApproach;
    let foc = Arc::new(MockFocuser {
        position_value: 1000,
        ..Default::default()
    });
    let handler = test_handler(focuser_registry_with_backlash(
        foc.clone(),
        None,
        None,
        Some(backlash(BacklashApproach::Out, 100)),
    ));
    let mut rx = handler.event_bus.subscribe();

    let outcome = handler
        .do_move_focuser_under("foc", 500, None, None, &Cancel::never())
        .await
        .unwrap();
    assert_eq!(
        outcome,
        super::internals::FocuserMoveOutcome {
            position: 500,
            backlash_compensated: true,
        }
    );
    assert_eq!(*foc.move_targets.lock().unwrap(), vec![400, 500]);

    let started = next_event(&mut rx).await;
    let complete = next_event(&mut rx).await;
    assert_no_more_events(&mut rx).await;
    assert_eq!(started.event, "move_focuser_started");
    assert_eq!(started.payload["backlash_compensated"], true);
    assert_eq!(started.payload["position"], 500);
    // 600 then 100 steps at the default 500 steps/s: 1.4 s predicted
    // in total, and each leg's ceiling floors at 5 s, summed.
    assert_eq!(started.predicted_duration_ms, Some(1400));
    assert_eq!(started.max_duration_ms, Some(10_000));
    assert_eq!(complete.event, "move_focuser_complete");
    assert_eq!(complete.payload["position"], 500);
}

#[tokio::test]
async fn do_move_focuser_blocking_in_the_approach_direction_is_a_single_leg() {
    use crate::config::focuser::BacklashApproach;
    let foc = Arc::new(MockFocuser {
        position_value: 1000,
        ..Default::default()
    });
    let handler = test_handler(focuser_registry_with_backlash(
        foc.clone(),
        None,
        None,
        Some(backlash(BacklashApproach::Out, 100)),
    ));
    let mut rx = handler.event_bus.subscribe();

    let outcome = handler
        .do_move_focuser_under("foc", 1500, None, None, &Cancel::never())
        .await
        .unwrap();
    assert_eq!(
        outcome,
        super::internals::FocuserMoveOutcome {
            position: 1500,
            backlash_compensated: false,
        }
    );
    assert_eq!(*foc.move_targets.lock().unwrap(), vec![1500]);
    let started = next_event(&mut rx).await;
    assert_eq!(started.payload["backlash_compensated"], false);
}

/// A focuser configured without bounds still clamps an overshoot leg at
/// the floor of its travel: an outward approach to 50 from 100 passes
/// below the target only as far as 0.
#[tokio::test]
async fn do_move_focuser_blocking_clamps_the_overshoot_at_zero_without_configured_bounds() {
    use crate::config::focuser::BacklashApproach;
    let foc = Arc::new(MockFocuser {
        position_value: 100,
        ..Default::default()
    });
    let handler = test_handler(focuser_registry_with_backlash(
        foc.clone(),
        None,
        None,
        Some(backlash(BacklashApproach::Out, 200)),
    ));

    let outcome = handler
        .do_move_focuser_under("foc", 50, None, None, &Cancel::never())
        .await
        .unwrap();
    assert!(outcome.backlash_compensated);
    assert_eq!(*foc.move_targets.lock().unwrap(), vec![0, 50]);
}

/// The settle rule: a driver whose position read lags its idle report
/// by two polls does not end the call with the pre-move position; the
/// call waits for the read-back to reach the target.
#[tokio::test(start_paused = true)]
async fn do_move_focuser_blocking_waits_for_the_position_to_catch_up() {
    let foc = Arc::new(MockFocuser {
        position_value: 0,
        position_lag_reads: 2,
        ..Default::default()
    });
    let handler = test_handler(focuser_registry(foc, None, None));
    let outcome = handler
        .do_move_focuser_under("foc", 1000, None, None, &Cancel::never())
        .await
        .unwrap();
    assert_eq!(outcome.position, 1000);
}

/// Each leg of a compensated move settles on its own: the target leg
/// waits through its own lagging reads instead of inheriting the
/// overshoot leg's settle.
#[tokio::test(start_paused = true)]
async fn do_move_focuser_blocking_settles_every_leg_of_a_compensated_move() {
    use crate::config::focuser::BacklashApproach;
    let foc = Arc::new(MockFocuser {
        position_value: 1000,
        position_lag_reads: 2,
        ..Default::default()
    });
    let handler = test_handler(focuser_registry_with_backlash(
        foc.clone(),
        None,
        None,
        Some(backlash(BacklashApproach::Out, 100)),
    ));
    let outcome = handler
        .do_move_focuser_under("foc", 500, None, None, &Cancel::never())
        .await
        .unwrap();
    assert_eq!(outcome.position, 500);
    assert_eq!(*foc.move_targets.lock().unwrap(), vec![400, 500]);
    // Two lagging reads plus the settling read, counted from the
    // target leg's own `move_`; the overshoot leg's reads were reset
    // away when that second `move_` was commanded.
    assert_eq!(
        foc.position_reads.load(std::sync::atomic::Ordering::SeqCst),
        3
    );
}

/// A leg that stalls to its deadline does not starve the next one:
/// the return leg of a compensated move still runs on its own budget
/// (the 5 s floor here) instead of returning a stale read-back on its
/// first poll.
#[tokio::test(start_paused = true)]
async fn do_move_focuser_blocking_gives_each_leg_its_own_deadline() {
    use crate::config::focuser::BacklashApproach;
    let foc = Arc::new(MockFocuser {
        position_value: 1000,
        position_lag_reads: u32::MAX,
        ..Default::default()
    });
    let handler = test_handler(focuser_registry_with_backlash(
        foc.clone(),
        None,
        None,
        Some(backlash(BacklashApproach::Out, 100)),
    ));
    let started_at = tokio::time::Instant::now();
    let outcome = handler
        .do_move_focuser_under("foc", 500, None, None, &Cancel::never())
        .await
        .unwrap();
    assert_eq!(outcome.position, 1000);
    assert_eq!(*foc.move_targets.lock().unwrap(), vec![400, 500]);
    assert!(
        started_at.elapsed() >= Duration::from_secs(10),
        "both legs must poll to their own 5 s floor, elapsed {:?}",
        started_at.elapsed()
    );
}

/// Idle but short of the target for the whole deadline: the call
/// succeeds with the read-back position rather than the request, and
/// only after the deadline (the 5 s floor here) has elapsed.
#[tokio::test(start_paused = true)]
async fn do_move_focuser_blocking_reports_the_read_back_when_the_focuser_stops_short() {
    let foc = Arc::new(MockFocuser {
        position_value: 0,
        hold_position: true,
        ..Default::default()
    });
    let handler = test_handler(focuser_registry(foc, None, None));
    let started_at = tokio::time::Instant::now();
    let outcome = handler
        .do_move_focuser_under("foc", 1000, None, None, &Cancel::never())
        .await
        .unwrap();
    assert_eq!(outcome.position, 0);
    assert!(
        started_at.elapsed() >= Duration::from_secs(5),
        "the settle rule must keep polling to the deadline, elapsed {:?}",
        started_at.elapsed()
    );
}

#[tokio::test]
async fn move_focuser_tool_reports_backlash_compensated() {
    use crate::config::focuser::BacklashApproach;
    let foc = MockFocuser {
        position_value: 1000,
        ..Default::default()
    };
    let handler = test_handler(focuser_registry_with_backlash(
        Arc::new(foc),
        None,
        None,
        Some(backlash(BacklashApproach::Out, 50)),
    ));
    let result = handler
        .move_focuser_inner(
            MoveFocuserParams {
                focuser_id: "foc".into(),
                position: 900,
                lease_id: None,
            },
            None,
            &Cancel::never(),
        )
        .await
        .unwrap();
    let json = ok_text(result);
    assert_eq!(json["actual_position"], 900);
    assert_eq!(json["backlash_compensated"], true);
}

#[tokio::test]
async fn sync_mount_emits_complete_only_no_started() {
    // Sync is instant per ASCOM, so the helper emits the
    // `sync_mount_complete` / `sync_mount_failed` pair *without* a
    // `_started` (rp.md § Events).
    let mount = MockTelescope::default();
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    let mut rx = handler.event_bus.subscribe();

    handler.do_sync_mount(5.0, -10.0).await.unwrap();

    let complete = next_event(&mut rx).await;
    assert_no_more_events(&mut rx).await;

    assert_eq!(complete.event, "sync_mount_complete");
    assert!(complete.operation_id.is_some());
    assert!(complete.ended_at.is_some());
    assert_eq!(complete.payload["ra"], 5.0);
    assert_eq!(complete.payload["dec"], -10.0);
    assert!(complete.predicted_duration_ms.is_none());
}

#[tokio::test]
async fn sync_mount_failure_emits_failed_only() {
    let mount = MockTelescope {
        fail_sync: true,
        ..Default::default()
    };
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    let mut rx = handler.event_bus.subscribe();

    let err = handler.do_sync_mount(5.0, -10.0).await.unwrap_err();
    assert!(err.contains("failed to sync mount"));

    let failed = next_event(&mut rx).await;
    assert_no_more_events(&mut rx).await;

    assert_eq!(failed.event, "sync_mount_failed");
    assert!(failed.payload["error"]
        .as_str()
        .unwrap()
        .contains("failed to sync mount"));
    assert!(failed.elapsed_ms.is_some());
}

// -----------------------------------------------------------------------
// capture — the frame geometry rp writes before every exposure
// (rp.md § Capture Tool Details, "Binning")
// -----------------------------------------------------------------------

/// Capture through `cam`, returning the mock so the test can read back
/// what geometry was written. `binning` is the tool-level parameter,
/// so `None` exercises the omitted-parameter default.
async fn capture_with_binning(
    cam: Arc<MockCamera>,
    binning: Option<&str>,
) -> Result<CallToolResult, rmcp::ErrorData> {
    let handler = test_handler(camera_registry(cam as Arc<dyn ascom_alpaca::api::Camera>));
    handler
        .capture_inner(
            CaptureParams {
                gain: None,
                offset: None,
                readout_mode: None,
                binning: binning.map(|b| b.parse().expect("test binning")),
                target: None,
                frame_type: None,
                light_source: None,
                camera_id: Some("cam".into()),
                train_id: None,
                duration: Duration::from_millis(10),
                lease_id: None,
                answer_at: AnswerAt::default(),
                measure: None,
                solve: false,
            },
            None,
            &Cancel::never(),
        )
        .await
}

#[tokio::test]
async fn capture_writes_the_binning_then_the_origin_then_the_full_frame_size() {
    // The order is the contract, not an implementation detail: a driver
    // need not rescale its subframe on a bin change, and it validates
    // the subframe size against the current origin. Asserting the
    // chronological log rather than per-property finals is what
    // distinguishes this from writing the size first.
    let cam = Arc::new(MockCamera::default());
    let result = capture_with_binning(Arc::clone(&cam), Some("2x2")).await;
    assert!(!result.unwrap().is_error.unwrap_or(false));

    // MOCK_CAMERA_SENSOR_PX is the unbinned sensor: 1024 / 2 per axis.
    assert_eq!(
        cam.geometry_writes(),
        ["BinX=2", "BinY=2", "StartX=0", "StartY=0", "NumX=512", "NumY=512"]
    );
}

#[tokio::test]
async fn capture_without_a_binning_writes_1x1_and_the_whole_sensor() {
    let cam = Arc::new(MockCamera::default());
    let result = capture_with_binning(Arc::clone(&cam), None).await;
    assert!(!result.unwrap().is_error.unwrap_or(false));

    assert_eq!(
        cam.geometry_writes(),
        [
            "BinX=1".to_string(),
            "BinY=1".to_string(),
            "StartX=0".to_string(),
            "StartY=0".to_string(),
            format!("NumX={MOCK_CAMERA_SENSOR_PX}"),
            format!("NumY={MOCK_CAMERA_SENSOR_PX}"),
        ],
        "an omitted binning is still written — rp never inherits what it finds"
    );
}

#[tokio::test]
async fn capture_records_the_binning_the_camera_reports() {
    // `reports_bin` answers independently of what was written, so an
    // implementation that recorded the *requested* value would pass
    // this unchanged only by accident. Reporting the requested pair is
    // the success path; the mismatch path is covered above.
    let cam = Arc::new(MockCamera {
        reports_bin: Some([2, 2]),
        ..Default::default()
    });
    let handler = test_handler(camera_registry(
        Arc::clone(&cam) as Arc<dyn ascom_alpaca::api::Camera>
    ));
    let (_image_path, document_id) = handler
        .do_capture(
            CaptureRequest {
                gain: None,
                offset: None,
                readout_mode: None,
                camera_id: "cam",
                duration: Duration::from_millis(10),
                binning: rp_vocabulary::Binning { x: 2, y: 2 },
                target: None,
                frame_type: None,
                light_source: None,
                lease_id: None,
            },
            None,
            &Cancel::never(),
        )
        .await
        .unwrap();

    let doc = handler
        .image_cache
        .resolve_document(&document_id)
        .await
        .unwrap()
        .document;
    assert_eq!(doc.binning, Some(rp_vocabulary::Binning { x: 2, y: 2 }));
}

#[tokio::test]
async fn a_binning_above_the_cameras_maximum_is_rejected_before_any_write() {
    let cam = Arc::new(MockCamera::default());
    let handler = test_handler(camera_registry(
        Arc::clone(&cam) as Arc<dyn ascom_alpaca::api::Camera>
    ));
    let mut rx = handler.event_bus.subscribe();

    let result = handler
        .capture_inner(
            CaptureParams {
                gain: None,
                offset: None,
                readout_mode: None,
                binning: Some("5x5".parse().unwrap()),
                target: None,
                frame_type: None,
                light_source: None,
                camera_id: Some("cam".into()),
                train_id: None,
                duration: Duration::from_millis(10),
                lease_id: None,
                answer_at: AnswerAt::default(),
                measure: None,
                solve: false,
            },
            None,
            &Cancel::never(),
        )
        .await;

    assert_tool_error(result, "this camera bins at most 4 on x");
    assert!(
        cam.geometry_writes().is_empty(),
        "validation must precede every write"
    );
    assert_no_more_events(&mut rx).await;
}

#[tokio::test]
async fn a_zero_binning_factor_is_rejected() {
    let result = capture_with_binning(Arc::new(MockCamera::default()), Some("0x0")).await;
    assert_tool_error(result, "at least 1x1");
}

/// `capture` through `cam` at the `gain` and the `offset` named, with
/// the handler, so a test can read the document it wrote.
async fn capture_at_settings(
    cam: &Arc<MockCamera>,
    gain: Option<i32>,
    offset: Option<i32>,
) -> (McpHandler, Result<CallToolResult, rmcp::ErrorData>) {
    let handler = test_handler(camera_registry(
        Arc::clone(cam) as Arc<dyn ascom_alpaca::api::Camera>
    ));
    let result = handler
        .capture_inner(
            CaptureParams {
                gain,
                offset,
                readout_mode: None,
                binning: None,
                target: None,
                frame_type: None,
                light_source: None,
                camera_id: Some("cam".into()),
                train_id: None,
                duration: Duration::from_millis(10),
                lease_id: None,
                answer_at: AnswerAt::default(),
                measure: None,
                solve: false,
            },
            None,
            &Cancel::never(),
        )
        .await;
    (handler, result)
}

/// The document a successful capture answered with.
async fn captured_document(
    handler: &McpHandler,
    result: Result<CallToolResult, rmcp::ErrorData>,
) -> persistence::ExposureDocument {
    let body = success_json(result.unwrap());
    let document_id = body["document_id"].as_str().unwrap().to_string();
    handler
        .image_cache
        .resolve_document(&document_id)
        .await
        .unwrap()
        .document
}

#[tokio::test]
async fn capture_writes_the_gain_then_the_offset_after_the_geometry() {
    let cam = Arc::new(MockCamera {
        gain: Some(0),
        offset: Some(0),
        ..Default::default()
    });
    let (handler, result) = capture_at_settings(&cam, Some(30), Some(10)).await;
    let doc = captured_document(&handler, result).await;

    assert_eq!(
        cam.geometry_writes(),
        [
            "BinX=1".to_string(),
            "BinY=1".to_string(),
            "StartX=0".to_string(),
            "StartY=0".to_string(),
            format!("NumX={MOCK_CAMERA_SENSOR_PX}"),
            format!("NumY={MOCK_CAMERA_SENSOR_PX}"),
            "Gain=30".to_string(),
            "Offset=10".to_string(),
        ]
    );
    assert_eq!((doc.gain, doc.offset), (Some(30), Some(10)));
}

#[tokio::test]
async fn a_capture_that_names_neither_writes_neither_and_records_what_it_reads() {
    let cam = Arc::new(MockCamera {
        gain: Some(5),
        offset: Some(7),
        ..Default::default()
    });
    let (handler, result) = capture_at_settings(&cam, None, None).await;
    let doc = captured_document(&handler, result).await;

    assert!(
        !cam.geometry_writes()
            .iter()
            .any(|write| write.starts_with("Gain=") || write.starts_with("Offset=")),
        "a capture that names neither wrote one: {:?}",
        cam.geometry_writes()
    );
    assert_eq!((doc.gain, doc.offset), (Some(5), Some(7)));
}

/// The readout modes a two-mode test camera lists.
const TWO_MODES: &[&str] = &["Normal", "High Gain"];

/// Capture through the fixture camera `cam`, which lists `modes`, naming
/// `readout_mode` and nothing else; the camera terminates a train, so the
/// document carries an `optics` block.
async fn capture_in_mode(
    cam: &Arc<MockCamera>,
    modes: Option<&'static [&'static str]>,
    readout_mode: Option<ReadoutModeRequest>,
) -> (McpHandler, Result<CallToolResult, rmcp::ErrorData>) {
    let handler = test_handler(camera_registry_with_meta(
        Arc::clone(cam) as Arc<dyn ascom_alpaca::api::Camera>,
        CachedCameraMeta {
            readout_modes: modes,
            // Connect read the facts in the mode the camera starts in.
            facts_readout_mode: cam.readout_mode,
            ..CachedCameraMeta::default()
        },
    ))
    .with_trains(cam_trains(1000.0));
    let result = capture_with_mode(&handler, readout_mode).await;
    (handler, result)
}

async fn capture_with_mode(
    handler: &McpHandler,
    readout_mode: Option<ReadoutModeRequest>,
) -> Result<CallToolResult, rmcp::ErrorData> {
    handler
        .capture_inner(
            CaptureParams {
                gain: None,
                offset: None,
                readout_mode,
                binning: None,
                target: None,
                frame_type: None,
                light_source: None,
                camera_id: Some("cam".into()),
                train_id: None,
                duration: Duration::from_millis(10),
                lease_id: None,
                answer_at: AnswerAt::default(),
                measure: None,
                solve: false,
            },
            None,
            &Cancel::never(),
        )
        .await
}

fn exposures_started(cam: &MockCamera) -> u32 {
    cam.start_exposure_calls
        .load(std::sync::atomic::Ordering::SeqCst)
}

#[tokio::test]
async fn capture_writes_the_readout_mode_before_the_geometry_and_the_gain() {
    let cam = Arc::new(MockCamera {
        readout_mode: Some(0),
        gain: Some(0),
        ..Default::default()
    });
    let handler = test_handler(camera_registry_with_meta(
        Arc::clone(&cam) as Arc<dyn ascom_alpaca::api::Camera>,
        CachedCameraMeta {
            readout_modes: Some(TWO_MODES),
            ..CachedCameraMeta::default()
        },
    ));
    let result = handler
        .capture_inner(
            CaptureParams {
                gain: Some(30),
                offset: None,
                readout_mode: Some(ReadoutModeRequest::Name("High Gain".into())),
                binning: None,
                target: None,
                frame_type: None,
                light_source: None,
                camera_id: Some("cam".into()),
                train_id: None,
                duration: Duration::from_millis(10),
                lease_id: None,
                answer_at: AnswerAt::default(),
                measure: None,
                solve: false,
            },
            None,
            &Cancel::never(),
        )
        .await;
    let doc = captured_document(&handler, result).await;

    assert_eq!(
        cam.geometry_writes(),
        [
            "ReadoutMode=1".to_string(),
            "BinX=1".to_string(),
            "BinY=1".to_string(),
            "StartX=0".to_string(),
            "StartY=0".to_string(),
            format!("NumX={MOCK_CAMERA_SENSOR_PX}"),
            format!("NumY={MOCK_CAMERA_SENSOR_PX}"),
            "Gain=30".to_string(),
        ]
    );
    assert_eq!(doc.readout_mode, Some(1));
    assert_eq!(doc.readout_mode_name.as_deref(), Some("High Gain"));
}

#[tokio::test]
async fn a_readout_mode_named_by_index_is_set_and_recorded() {
    let cam = Arc::new(MockCamera {
        readout_mode: Some(0),
        ..Default::default()
    });
    let (handler, result) =
        capture_in_mode(&cam, Some(TWO_MODES), Some(ReadoutModeRequest::Index(1))).await;
    let doc = captured_document(&handler, result).await;

    assert_eq!(
        cam.geometry_writes().first().map(String::as_str),
        Some("ReadoutMode=1")
    );
    assert_eq!(doc.readout_mode, Some(1));
}

#[tokio::test]
async fn a_camera_already_in_the_readout_mode_is_not_written_to() {
    let cam = Arc::new(MockCamera {
        readout_mode: Some(1),
        ..Default::default()
    });
    let (handler, result) = capture_in_mode(
        &cam,
        Some(TWO_MODES),
        Some(ReadoutModeRequest::Name("High Gain".into())),
    )
    .await;
    let doc = captured_document(&handler, result).await;

    assert!(
        !cam.geometry_writes()
            .iter()
            .any(|w| w.starts_with("ReadoutMode")),
        "{:?}",
        cam.geometry_writes()
    );
    assert_eq!(doc.readout_mode, Some(1));
}

#[tokio::test]
async fn a_capture_naming_no_readout_mode_leaves_the_camera_in_its_mode() {
    let cam = Arc::new(MockCamera {
        readout_mode: Some(1),
        ..Default::default()
    });
    let (handler, result) = capture_in_mode(&cam, Some(TWO_MODES), None).await;
    let doc = captured_document(&handler, result).await;

    assert!(!cam
        .geometry_writes()
        .iter()
        .any(|w| w.starts_with("ReadoutMode")));
    assert_eq!(doc.readout_mode_name.as_deref(), Some("High Gain"));
}

#[tokio::test]
async fn a_readout_mode_name_the_camera_does_not_list_exposes_nothing() {
    let cam = Arc::new(MockCamera {
        readout_mode: Some(0),
        ..Default::default()
    });
    let (_handler, result) = capture_in_mode(
        &cam,
        Some(TWO_MODES),
        Some(ReadoutModeRequest::Name("Turbo".into())),
    )
    .await;

    assert_tool_error(
        result,
        "readout mode \"Turbo\" is not one of this camera's readout modes (0: Normal, 1: High Gain)",
    );
    assert!(
        cam.geometry_writes().is_empty(),
        "{:?}",
        cam.geometry_writes()
    );
    assert_eq!(exposures_started(&cam), 0);
}

#[tokio::test]
async fn a_readout_mode_index_outside_the_list_exposes_nothing() {
    let cam = Arc::new(MockCamera {
        readout_mode: Some(0),
        ..Default::default()
    });
    let (_handler, result) =
        capture_in_mode(&cam, Some(TWO_MODES), Some(ReadoutModeRequest::Index(2))).await;

    assert_tool_error(
        result,
        "readout mode 2 is outside this camera's readout modes",
    );
    assert_eq!(exposures_started(&cam), 0);
}

#[tokio::test]
async fn a_readout_mode_name_is_refused_while_the_camera_s_list_is_unknown() {
    let cam = Arc::new(MockCamera {
        readout_mode: Some(0),
        ..Default::default()
    });
    let (_handler, result) = capture_in_mode(
        &cam,
        None,
        Some(ReadoutModeRequest::Name("High Gain".into())),
    )
    .await;

    assert_tool_error(result, "ReadoutModes could not be read when it connected");
    assert_eq!(exposures_started(&cam), 0);
}

#[tokio::test]
async fn a_readout_mode_on_a_camera_without_one_fails_naming_the_property() {
    let cam = Arc::new(MockCamera::default());
    let (_handler, result) = capture_in_mode(&cam, None, Some(ReadoutModeRequest::Index(1))).await;

    assert_tool_error(result, "the camera does not implement ReadoutMode");
    assert_eq!(exposures_started(&cam), 0);
}

#[tokio::test]
async fn a_readout_mode_the_driver_refuses_fails_the_capture_with_the_drivers_error() {
    let cam = Arc::new(MockCamera {
        readout_mode: Some(0),
        refuse_readout_mode: true,
        ..Default::default()
    });
    let (_handler, result) =
        capture_in_mode(&cam, Some(TWO_MODES), Some(ReadoutModeRequest::Index(1))).await;

    assert_tool_error(result, "failed to set readout mode 1 (High Gain): ");
    assert_eq!(exposures_started(&cam), 0);
}

#[tokio::test]
async fn a_readout_mode_read_back_that_differs_exposes_nothing() {
    let cam = Arc::new(MockCamera {
        readout_mode: Some(0),
        readout_mode_ignores_writes: true,
        ..Default::default()
    });
    let (_handler, result) =
        capture_in_mode(&cam, Some(TWO_MODES), Some(ReadoutModeRequest::Index(1))).await;

    assert_tool_error(
        result,
        "camera reads readout mode 0 after being set to 1 (High Gain)",
    );
    assert_eq!(exposures_started(&cam), 0);
}

#[tokio::test]
async fn a_switch_of_readout_mode_re_reads_the_sensor_the_mode_describes() {
    let cam = Arc::new(MockCamera {
        readout_mode: Some(0),
        sensor_follows_readout_mode: true,
        ..Default::default()
    });
    let (handler, result) =
        capture_in_mode(&cam, Some(TWO_MODES), Some(ReadoutModeRequest::Index(1))).await;
    let doc = captured_document(&handler, result).await;

    // Mode 1 bins the sensor twice in hardware: the subframe is the
    // new mode's full frame, and the optics describe its pixels.
    let half = MOCK_CAMERA_SENSOR_PX / 2;
    assert!(
        cam.geometry_writes().contains(&format!("NumX={half}")),
        "{:?}",
        cam.geometry_writes()
    );
    let optics = doc.optics.unwrap();
    assert_eq!(optics.sensor_width_px, Some(half));
    assert_eq!(
        optics.pixel_size_x_um,
        Some(MOCK_CAMERA_PIXEL_SIZE_UM * 2.0)
    );
}

#[tokio::test]
async fn a_camera_another_client_switched_has_its_sensor_re_read_with_nothing_written() {
    // The camera is in mode 1, but the cached facts were read in mode 0.
    let cam = Arc::new(MockCamera {
        readout_mode: Some(1),
        sensor_follows_readout_mode: true,
        ..Default::default()
    });
    let handler = test_handler(camera_registry_with_meta(
        Arc::clone(&cam) as Arc<dyn ascom_alpaca::api::Camera>,
        CachedCameraMeta {
            readout_modes: Some(TWO_MODES),
            facts_readout_mode: Some(0),
            ..CachedCameraMeta::default()
        },
    ))
    .with_trains(cam_trains(1000.0));
    let doc = captured_document(
        &handler,
        capture_with_mode(&handler, Some(ReadoutModeRequest::Index(1))).await,
    )
    .await;

    let half = MOCK_CAMERA_SENSOR_PX / 2;
    assert!(
        !cam.geometry_writes()
            .iter()
            .any(|w| w.starts_with("ReadoutMode")),
        "{:?}",
        cam.geometry_writes()
    );
    assert!(
        cam.geometry_writes().contains(&format!("NumX={half}")),
        "{:?}",
        cam.geometry_writes()
    );
    assert_eq!(doc.optics.unwrap().sensor_width_px, Some(half));
}

#[tokio::test]
async fn a_named_setting_whose_read_after_the_frame_fails_is_recorded_as_named() {
    let cam = Arc::new(MockCamera {
        gain: Some(0),
        fail_gain_after_first_read: true,
        ..Default::default()
    });
    let (handler, result) = capture_at_settings(&cam, Some(30), None).await;
    let doc = captured_document(&handler, result).await;

    assert_eq!(doc.gain, Some(30));
}

#[tokio::test]
async fn a_named_readout_mode_whose_read_after_the_frame_fails_is_recorded_as_named() {
    let cam = Arc::new(MockCamera {
        readout_mode: Some(1),
        fail_readout_mode_after_first_read: true,
        ..Default::default()
    });
    // The camera is in the mode and its facts were read in it, so the
    // capture's one read is its check; the read once the frame is ready
    // is the one that fails.
    let handler = test_handler(camera_registry_with_meta(
        Arc::clone(&cam) as Arc<dyn ascom_alpaca::api::Camera>,
        CachedCameraMeta {
            readout_modes: Some(TWO_MODES),
            facts_readout_mode: Some(1),
            ..CachedCameraMeta::default()
        },
    ));
    let doc = captured_document(
        &handler,
        capture_with_mode(&handler, Some(ReadoutModeRequest::Name("High Gain".into()))).await,
    )
    .await;
    assert_eq!(doc.readout_mode, Some(1));
    assert_eq!(doc.readout_mode_name.as_deref(), Some("High Gain"));
}

#[tokio::test]
async fn a_capture_naming_no_mode_after_a_switch_describes_the_mode_the_camera_is_in() {
    let cam = Arc::new(MockCamera {
        readout_mode: Some(0),
        sensor_follows_readout_mode: true,
        ..Default::default()
    });
    let (handler, switched) =
        capture_in_mode(&cam, Some(TWO_MODES), Some(ReadoutModeRequest::Index(1))).await;
    captured_document(&handler, switched).await;

    let doc = captured_document(&handler, capture_with_mode(&handler, None).await).await;

    let half = MOCK_CAMERA_SENSOR_PX / 2;
    assert_eq!(
        cam.geometry_writes()
            .iter()
            .filter(|w| **w == format!("NumX={half}"))
            .count(),
        2,
        "both captures size the subframe for mode 1: {:?}",
        cam.geometry_writes()
    );
    assert_eq!(
        doc.optics.unwrap().pixel_size_x_um,
        Some(MOCK_CAMERA_PIXEL_SIZE_UM * 2.0)
    );
}

#[tokio::test]
async fn a_switch_that_fails_part_way_still_re_reads_the_sensor_for_later_captures() {
    let cam = Arc::new(MockCamera {
        readout_mode: Some(0),
        sensor_follows_readout_mode: true,
        readout_mode_switch_fails_part_way: true,
        ..Default::default()
    });
    let (handler, failed) =
        capture_in_mode(&cam, Some(TWO_MODES), Some(ReadoutModeRequest::Index(1))).await;
    assert_tool_error(failed, "failed to set readout mode 1 (High Gain): ");

    let doc = captured_document(&handler, capture_with_mode(&handler, None).await).await;

    // The camera is in mode 1 after all, and the next capture describes it.
    let half = MOCK_CAMERA_SENSOR_PX / 2;
    assert!(
        cam.geometry_writes().contains(&format!("NumX={half}")),
        "{:?}",
        cam.geometry_writes()
    );
    assert_eq!(doc.optics.unwrap().sensor_width_px, Some(half));
}

#[tokio::test]
async fn get_camera_info_reports_the_readout_mode_and_its_name() {
    let cam = MockCamera {
        readout_mode: Some(1),
        ..Default::default()
    };
    let handler = test_handler(camera_registry_with_meta(
        Arc::new(cam),
        CachedCameraMeta {
            readout_modes: Some(TWO_MODES),
            ..CachedCameraMeta::default()
        },
    ));
    let json = success_json(
        handler
            .get_camera_info(Parameters(CameraIdParams {
                camera_id: "cam".into(),
            }))
            .await
            .unwrap(),
    );
    assert_eq!(json["readout_mode"], 1);
    assert_eq!(json["readout_mode_name"], "High Gain");
    assert_eq!(
        json["readout_modes"],
        serde_json::json!(["Normal", "High Gain"])
    );
}

#[tokio::test]
async fn get_camera_info_reports_a_null_readout_mode_when_the_driver_lacks_one() {
    let handler = test_handler(camera_registry(Arc::new(MockCamera::default())));
    let json = success_json(
        handler
            .get_camera_info(Parameters(CameraIdParams {
                camera_id: "cam".into(),
            }))
            .await
            .unwrap(),
    );
    assert!(json["readout_mode"].is_null(), "{json}");
    assert!(json["readout_mode_name"].is_null(), "{json}");
}

#[tokio::test]
async fn a_gain_on_a_camera_without_one_fails_before_anything_is_exposed() {
    let cam = Arc::new(MockCamera::default());
    let handler = test_handler(camera_registry(
        Arc::clone(&cam) as Arc<dyn ascom_alpaca::api::Camera>
    ));
    let mut rx = handler.event_bus.subscribe();
    let result = handler
        .capture_inner(
            CaptureParams {
                gain: Some(30),
                offset: None,
                readout_mode: None,
                binning: None,
                target: None,
                frame_type: None,
                light_source: None,
                camera_id: Some("cam".into()),
                train_id: None,
                duration: Duration::from_millis(10),
                lease_id: None,
                answer_at: AnswerAt::default(),
                measure: None,
                solve: false,
            },
            None,
            &Cancel::never(),
        )
        .await;

    assert_tool_error(result, "the camera does not implement Gain");
    assert_no_more_events(&mut rx).await;
    assert_eq!(
        cam.start_exposure_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

#[tokio::test]
async fn an_offset_on_a_camera_without_one_fails_naming_the_offset() {
    let cam = Arc::new(MockCamera {
        gain: Some(0),
        ..Default::default()
    });
    let (_handler, result) = capture_at_settings(&cam, None, Some(10)).await;

    assert_tool_error(result, "the camera does not implement Offset");
    assert_eq!(
        cam.start_exposure_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

#[tokio::test]
async fn a_gain_the_driver_refuses_fails_the_capture_with_the_drivers_error() {
    let cam = Arc::new(MockCamera {
        gain: Some(0),
        offset: Some(0),
        refuse_gain: true,
        ..Default::default()
    });
    let (_handler, result) = capture_at_settings(&cam, Some(300), Some(10)).await;

    assert_tool_error(result, "failed to set gain 300");
    assert!(
        !cam.geometry_writes()
            .iter()
            .any(|write| write.starts_with("Offset=")),
        "the offset was written after the gain failed"
    );
    assert_eq!(
        cam.start_exposure_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

#[tokio::test]
async fn a_gain_that_reads_back_otherwise_fails_before_anything_is_exposed() {
    let cam = Arc::new(MockCamera {
        gain: Some(0),
        gain_ignores_writes: true,
        ..Default::default()
    });
    let (_handler, result) = capture_at_settings(&cam, Some(30), None).await;

    assert_tool_error(result, "camera reads gain 0 after being set to 30");
    assert_eq!(
        cam.start_exposure_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

#[tokio::test]
async fn a_gain_whose_read_back_fails_fails_the_capture() {
    let cam = Arc::new(MockCamera {
        gain: Some(0),
        fail_gain: true,
        ..Default::default()
    });
    let (_handler, result) = capture_at_settings(&cam, Some(30), None).await;

    assert_tool_error(result, "failed to read the gain back");
    assert_eq!(
        cam.start_exposure_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

#[tokio::test]
async fn an_asymmetric_binning_is_rejected_on_a_camera_that_cannot_do_it() {
    let cam = Arc::new(MockCamera::default());
    let handler = test_handler(camera_registry_with_meta(
        Arc::clone(&cam) as Arc<dyn ascom_alpaca::api::Camera>,
        CachedCameraMeta {
            can_asymmetric_bin: Some(false),
            ..CachedCameraMeta::default()
        },
    ));
    let result = handler
        .capture_inner(
            CaptureParams {
                gain: None,
                offset: None,
                readout_mode: None,
                binning: Some("2x1".parse().unwrap()),
                target: None,
                frame_type: None,
                light_source: None,
                camera_id: Some("cam".into()),
                train_id: None,
                duration: Duration::from_millis(10),
                lease_id: None,
                answer_at: AnswerAt::default(),
                measure: None,
                solve: false,
            },
            None,
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "CanAsymmetricBin false");
}

#[tokio::test]
async fn an_asymmetric_binning_is_accepted_when_the_camera_reports_it_can() {
    let cam = Arc::new(MockCamera::default());
    let result = capture_with_binning(Arc::clone(&cam), Some("2x1")).await;
    assert!(!result.unwrap().is_error.unwrap_or(false));
    assert_eq!(
        cam.geometry_writes(),
        [
            "BinX=2",
            "BinY=1",
            "StartX=0",
            "StartY=0",
            "NumX=512",
            "NumY=1024"
        ]
    );
}

#[tokio::test]
async fn an_unreadable_binning_envelope_leaves_the_driver_as_the_backstop() {
    // A connect-time capability read that failed must not make an
    // otherwise legal capture impossible.
    let cam = Arc::new(MockCamera::default());
    let handler = test_handler(camera_registry_with_meta(
        Arc::clone(&cam) as Arc<dyn ascom_alpaca::api::Camera>,
        CachedCameraMeta {
            max_bin_x: None,
            max_bin_y: None,
            can_asymmetric_bin: None,
            ..CachedCameraMeta::default()
        },
    ));
    let result = handler
        .capture_inner(
            CaptureParams {
                gain: None,
                offset: None,
                readout_mode: None,
                binning: Some("5x5".parse().unwrap()),
                target: None,
                frame_type: None,
                light_source: None,
                camera_id: Some("cam".into()),
                train_id: None,
                duration: Duration::from_millis(10),
                lease_id: None,
                answer_at: AnswerAt::default(),
                measure: None,
                solve: false,
            },
            None,
            &Cancel::never(),
        )
        .await;
    assert!(!result.unwrap().is_error.unwrap_or(false));
    assert_eq!(
        cam.geometry_writes().first().map(String::as_str),
        Some("BinX=5")
    );
}

#[tokio::test]
async fn a_sensor_size_missing_from_the_cache_is_re_read_rather_than_skipped() {
    // Leaving the subframe alone would hand back a frame still carrying
    // whatever crop another client left, which is the guarantee this
    // whole path exists to make. A connect-time read that failed is
    // re-read here instead.
    let cam = Arc::new(MockCamera::default());
    let handler = test_handler(camera_registry_with_meta(
        Arc::clone(&cam) as Arc<dyn ascom_alpaca::api::Camera>,
        CachedCameraMeta {
            sensor_width_px: None,
            sensor_height_px: None,
            ..CachedCameraMeta::default()
        },
    ));
    let result = handler
        .capture_inner(
            CaptureParams {
                gain: None,
                offset: None,
                readout_mode: None,
                binning: Some("2x2".parse().unwrap()),
                target: None,
                frame_type: None,
                light_source: None,
                camera_id: Some("cam".into()),
                train_id: None,
                duration: Duration::from_millis(10),
                lease_id: None,
                answer_at: AnswerAt::default(),
                measure: None,
                solve: false,
            },
            None,
            &Cancel::never(),
        )
        .await;
    assert!(!result.unwrap().is_error.unwrap_or(false));
    assert_eq!(
        cam.geometry_writes(),
        ["BinX=2", "BinY=2", "StartX=0", "StartY=0", "NumX=512", "NumY=512"]
    );
}

#[tokio::test]
async fn a_sensor_size_neither_cached_nor_readable_fails_the_capture() {
    let cam = Arc::new(MockCamera {
        fail_camera_size: true,
        ..Default::default()
    });
    let handler = test_handler(camera_registry_with_meta(
        Arc::clone(&cam) as Arc<dyn ascom_alpaca::api::Camera>,
        CachedCameraMeta {
            sensor_width_px: None,
            sensor_height_px: None,
            ..CachedCameraMeta::default()
        },
    ));
    let result = handler
        .capture_inner(
            CaptureParams {
                gain: None,
                offset: None,
                readout_mode: None,
                binning: None,
                target: None,
                frame_type: None,
                light_source: None,
                camera_id: Some("cam".into()),
                train_id: None,
                duration: Duration::from_millis(10),
                lease_id: None,
                answer_at: AnswerAt::default(),
                measure: None,
                solve: false,
            },
            None,
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "failed to read the sensor width");
}

#[tokio::test]
async fn a_camera_that_lands_on_a_different_binning_fails_the_capture() {
    // A driver that clamps (or another client re-binning between the
    // write and the read-back) would otherwise get a frame sized for
    // the requested factors while the sensor is at different ones —
    // a crop, filed under a binning nobody asked for.
    let cam = Arc::new(MockCamera {
        reports_bin: Some([1, 1]),
        ..Default::default()
    });
    let handler = test_handler(camera_registry(
        Arc::clone(&cam) as Arc<dyn ascom_alpaca::api::Camera>
    ));
    let mut rx = handler.event_bus.subscribe();
    let result = handler
        .capture_inner(
            CaptureParams {
                gain: None,
                offset: None,
                readout_mode: None,
                binning: Some("2x2".parse().unwrap()),
                target: None,
                frame_type: None,
                light_source: None,
                camera_id: Some("cam".into()),
                train_id: None,
                duration: Duration::from_millis(10),
                lease_id: None,
                answer_at: AnswerAt::default(),
                measure: None,
                solve: false,
            },
            None,
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "camera is at binning 1x1 after being set to 2x2");
    assert!(
        !cam.geometry_writes().iter().any(|w| w.starts_with("Num")),
        "the subframe must not be sized from a binning the camera is not at"
    );
    assert_no_more_events(&mut rx).await;
}

#[tokio::test]
async fn only_the_axis_whose_limit_failed_to_read_loses_its_check() {
    // The two limits are independent cached reads; one missing must not
    // disable the one that is known.
    let cam = Arc::new(MockCamera::default());
    let handler = test_handler(camera_registry_with_meta(
        Arc::clone(&cam) as Arc<dyn ascom_alpaca::api::Camera>,
        CachedCameraMeta {
            max_bin_y: None,
            ..CachedCameraMeta::default()
        },
    ));
    let result = handler
        .capture_inner(
            CaptureParams {
                gain: None,
                offset: None,
                readout_mode: None,
                binning: Some("5x1".parse().unwrap()),
                target: None,
                frame_type: None,
                light_source: None,
                camera_id: Some("cam".into()),
                train_id: None,
                duration: Duration::from_millis(10),
                lease_id: None,
                answer_at: AnswerAt::default(),
                measure: None,
                solve: false,
            },
            None,
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "this camera bins at most 4 on x");
}

#[tokio::test]
async fn a_camera_that_refuses_the_binning_write_fails_the_capture_without_events() {
    let cam = Arc::new(MockCamera {
        fail_set_bin: true,
        ..Default::default()
    });
    let handler = test_handler(camera_registry(
        Arc::clone(&cam) as Arc<dyn ascom_alpaca::api::Camera>
    ));
    let mut rx = handler.event_bus.subscribe();

    let result = handler
        .capture_inner(
            CaptureParams {
                gain: None,
                offset: None,
                readout_mode: None,
                binning: Some("2x2".parse().unwrap()),
                target: None,
                frame_type: None,
                light_source: None,
                camera_id: Some("cam".into()),
                train_id: None,
                duration: Duration::from_millis(10),
                lease_id: None,
                answer_at: AnswerAt::default(),
                measure: None,
                solve: false,
            },
            None,
            &Cancel::never(),
        )
        .await;

    assert_tool_error(result, "failed to set binning 2x2");
    assert_no_more_events(&mut rx).await;
}

#[tokio::test]
async fn a_capture_cancelled_during_the_geometry_writes_never_exposes() {
    // The cancellation lands *between* device round-trips: the mock
    // cancels on its first write and yields, so the phase is genuinely
    // in flight. An implementation that only checked the handle on
    // entry would pass the test below but fail this one.
    let cancel = Cancel::never();
    let cam = Arc::new(MockCamera {
        cancel_during_geometry: std::sync::Mutex::new(Some(cancel.clone())),
        ..Default::default()
    });
    let handler = test_handler(camera_registry(
        Arc::clone(&cam) as Arc<dyn ascom_alpaca::api::Camera>
    ));
    let mut rx = handler.event_bus.subscribe();

    let result = handler
        .capture_inner(
            CaptureParams {
                gain: None,
                offset: None,
                readout_mode: None,
                binning: Some("2x2".parse().unwrap()),
                target: None,
                frame_type: None,
                light_source: None,
                camera_id: Some("cam".into()),
                train_id: None,
                duration: Duration::from_millis(10),
                lease_id: None,
                answer_at: AnswerAt::default(),
                measure: None,
                solve: false,
            },
            None,
            &cancel,
        )
        .await;

    assert_tool_error(result, "cancelled");
    // The binning pair goes out as one concurrent `set_bin`, so both
    // axes land; what must not follow is the subframe.
    let writes = cam.geometry_writes();
    assert!(
        !writes.is_empty(),
        "the phase must have started before the cancellation landed"
    );
    assert!(
        !writes
            .iter()
            .any(|write| write.starts_with("Start") || write.starts_with("Num")),
        "the phase must stop where the cancellation landed, not run to the end: {writes:?}"
    );
    assert_eq!(
        calls(&cam.start_exposure_calls),
        0,
        "a cancelled call must not start an exposure"
    );
    assert_no_more_events(&mut rx).await;
}

#[tokio::test]
async fn a_capture_cancelled_before_the_geometry_writes_never_touches_the_camera() {
    // The other half: a handle already cancelled on entry is taken by
    // the biased branch before the first write goes out.
    let cam = Arc::new(MockCamera::default());
    let handler = test_handler(camera_registry(
        Arc::clone(&cam) as Arc<dyn ascom_alpaca::api::Camera>
    ));
    let mut rx = handler.event_bus.subscribe();

    let cancel = Cancel::never();
    cancel.cancel(super::inflight::CancelReason::ClientDisconnected);
    let result = handler
        .capture_inner(
            CaptureParams {
                gain: None,
                offset: None,
                readout_mode: None,
                binning: Some("2x2".parse().unwrap()),
                target: None,
                frame_type: None,
                light_source: None,
                camera_id: Some("cam".into()),
                train_id: None,
                duration: Duration::from_millis(10),
                lease_id: None,
                answer_at: AnswerAt::default(),
                measure: None,
                solve: false,
            },
            None,
            &cancel,
        )
        .await;

    assert_tool_error(result, "cancelled");
    assert!(
        cam.geometry_writes().is_empty(),
        "an already-cancelled call must not write geometry at all"
    );
    assert_eq!(calls(&cam.start_exposure_calls), 0);
    assert_no_more_events(&mut rx).await;
}

#[tokio::test]
async fn center_on_target_rejects_a_binning_the_camera_cannot_do_before_any_motion() {
    // Every other parameter error on this tool lands before motion; an
    // impossible binning must not instead arrive as a centering
    // started/failed pair after the first capture.
    let handler = test_handler(camera_mount_registry(
        Arc::new(MockCamera::default()),
        Arc::new(MockTelescope::default()),
    ));
    let mut rx = handler.event_bus.subscribe();
    let result = handler
        .center_on_target_inner(
            CenterOnTargetToolParams {
                binning: Some("5x5".parse().unwrap()),
                camera_id: Some("cam".into()),
                train_id: None,
                ra: Some(1.0),
                dec: Some(10.0),
                duration: Some(Duration::from_millis(10)),
                tolerance_arcsec: Some(60.0),
                max_attempts: Some(3),
                lease_id: None,
            },
            None,
            Cancel::never(),
        )
        .await;

    assert_tool_error(result, "this camera bins at most 4 on x");
    assert_no_more_events(&mut rx).await;
}

#[tokio::test]
async fn capture_emits_exposure_triple_with_shared_operation_id() {
    // `exposure_started` / `exposure_complete` share one operation_id on
    // the envelope, and their payloads are the ones rp.md § Events lists.
    let handler = test_handler(camera_registry(Arc::new(MockCamera::default())));
    let mut rx = handler.event_bus.subscribe();

    let (image_path, document_id) = handler
        .do_capture(
            CaptureRequest {
                gain: None,
                offset: None,
                readout_mode: None,
                camera_id: "cam",
                duration: Duration::from_millis(100),
                binning: rp_vocabulary::Binning { x: 1, y: 1 },
                target: None,
                frame_type: None,
                light_source: None,
                lease_id: None,
            },
            None,
            &Cancel::never(),
        )
        .await
        .unwrap();

    let started = next_event(&mut rx).await;
    let complete = next_event(&mut rx).await;
    assert_no_more_events(&mut rx).await;

    assert_eq!(started.event, "exposure_started");
    assert_eq!(complete.event, "exposure_complete");
    assert_eq!(started.payload["camera_id"], "cam");
    assert!(started.payload["duration"].is_string());
    assert_eq!(complete.payload["document_id"], document_id);
    assert_eq!(complete.payload["file_path"], image_path);
    assert_eq!(
        complete.payload["train_id"],
        serde_json::Value::Null,
        "the camera ends no train"
    );
    assert_eq!(
        complete.payload["frame_type"],
        serde_json::Value::Null,
        "the capture names no frame_type"
    );
    assert_end_mirrors_start(&started, &complete);

    // The exposure deadline rides `exposure_started`. The camera has
    // no configured `readout_time_estimate`, so the 15 s default applies:
    // predicted = 100 ms + 15 s = 15100 ms; max = predicted + 30 s headroom.
    assert_eq!(started.predicted_duration_ms, Some(15_100));
    assert_eq!(started.max_duration_ms, Some(45_100));
}

#[tokio::test]
async fn capture_failure_emits_exposure_failed() {
    let cam = MockCamera {
        fail_start_exposure: true,
        ..Default::default()
    };
    let handler = test_handler(camera_registry(Arc::new(cam)));
    let mut rx = handler.event_bus.subscribe();

    let err = handler
        .do_capture(
            CaptureRequest {
                gain: None,
                offset: None,
                readout_mode: None,
                camera_id: "cam",
                duration: Duration::from_millis(100),
                binning: rp_vocabulary::Binning { x: 1, y: 1 },
                target: None,
                frame_type: None,
                light_source: None,
                lease_id: None,
            },
            None,
            &Cancel::never(),
        )
        .await
        .unwrap_err();
    assert!(err.contains("failed to start exposure"));

    let started = next_event(&mut rx).await;
    let failed = next_event(&mut rx).await;
    assert_no_more_events(&mut rx).await;

    assert_eq!(started.event, "exposure_started");
    assert_eq!(failed.event, "exposure_failed");
    assert!(failed.payload["error"]
        .as_str()
        .unwrap()
        .contains("failed to start exposure"));
    assert_end_mirrors_start(&started, &failed);

    // The deadline is sized from the request, not the camera's success, so a
    // failed exposure still advertises it on `exposure_started`.
    assert_eq!(started.predicted_duration_ms, Some(15_100));
    assert_eq!(started.max_duration_ms, Some(45_100));
}

#[test]
fn exposure_deadlines_add_readout_and_headroom() {
    // predicted = duration + readout_estimate; max = predicted + 30 s.
    let (predicted_ms, max_ms) =
        super::internals::exposure_deadlines(Duration::from_mins(5), Duration::from_secs(8));
    assert_eq!(predicted_ms, 308_000, "300 s exposure + 8 s readout");
    assert_eq!(max_ms, 338_000, "predicted + 30 s readout headroom");
}

#[test]
fn centering_deadlines_compose_per_iteration_over_max_attempts() {
    // per_iter = capture + solve + slew_overhead; predicted = per_iter
    // (single-pass convergence); max = max_attempts × per_iter.
    let (predicted_ms, max_ms) = super::internals::centering_deadlines(
        5,
        Duration::from_millis(100),
        Duration::from_secs(30),
        Duration::from_secs(10),
    );
    assert_eq!(
        predicted_ms, 40_100,
        "100 ms capture + 30 s solve + 10 s slew"
    );
    assert_eq!(max_ms, 200_500, "5 attempts × 40_100 ms");
}

#[tokio::test]
async fn centering_started_carries_outer_loop_deadline() {
    // `center_on_target` stamps the outer-loop deadline on
    // `centering_started` from the default centering config (30 s solve,
    // 10 s slew overhead) and the call's duration + max_attempts. The loop
    // then fails (no plate solver configured), but the started event — the
    // first on the bus — carries the deadline regardless.
    let handler = test_handler(camera_mount_registry(
        Arc::new(MockCamera::default()),
        Arc::new(MockTelescope::default()),
    ));
    let mut rx = handler.event_bus.subscribe();

    let _ = handler
        .center_on_target_inner(
            CenterOnTargetToolParams {
                binning: None,
                camera_id: Some("cam".to_string()),
                train_id: None,
                ra: Some(0.7123),
                dec: Some(41.269),
                duration: Some(Duration::from_millis(100)),
                tolerance_arcsec: Some(60.0),
                max_attempts: Some(5),
                lease_id: None,
            },
            None,
            Cancel::never(),
        )
        .await;

    let started = next_event(&mut rx).await;
    assert_eq!(started.event, "centering_started");
    assert_eq!(started.payload["max_attempts"], 5);
    // per_iter = 100 ms + 30 s + 10 s = 40_100 ms; max = 5 × per_iter.
    assert_eq!(started.predicted_duration_ms, Some(40_100));
    assert_eq!(started.max_duration_ms, Some(200_500));
}

#[tokio::test]
async fn unpark_emits_started_complete_triple() {
    let mount = MockTelescope::default();
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    let mut rx = handler.event_bus.subscribe();

    let result = handler
        .unpark_inner(UnparkParams { lease_id: None }, &Cancel::never())
        .await
        .unwrap();
    assert!(!result.is_error.unwrap_or(false));

    let started = next_event(&mut rx).await;
    let complete = next_event(&mut rx).await;
    assert_no_more_events(&mut rx).await;

    assert_eq!(started.event, "unpark_started");
    assert_eq!(complete.event, "unpark_complete");
    assert_end_mirrors_start(&started, &complete);
}

#[tokio::test]
async fn unpark_failure_emits_started_then_failed() {
    let mount = MockTelescope {
        fail_unpark: true,
        ..Default::default()
    };
    let handler = test_handler(mount_registry(Arc::new(mount), None));
    let mut rx = handler.event_bus.subscribe();

    let result = handler
        .unpark_inner(UnparkParams { lease_id: None }, &Cancel::never())
        .await
        .unwrap();
    assert!(result.is_error.unwrap_or(false));

    let started = next_event(&mut rx).await;
    let failed = next_event(&mut rx).await;
    assert_no_more_events(&mut rx).await;

    assert_eq!(started.event, "unpark_started");
    assert_eq!(failed.event, "unpark_failed");
    assert!(failed.payload["error"]
        .as_str()
        .unwrap()
        .contains("failed to unpark"));
    assert_end_mirrors_start(&started, &failed);
}

// ---------------------------------------------------------------------------
// Guider tools (start_guiding / stop_guiding / dither / pause_guiding /
// resume_guiding / get_guiding_stats)
//
// These exercise the MCP handler against `MockGuiderClient`: settle
// merging (per-call > config default > omitted), the dither-amount
// fallback, the per-code error mapping, and the guide/dither event
// triples. End-to-end wire-format coverage lives in the BDD suite
// (`guiding_tools.feature`, `guiding_dither.feature`) against
// `GuiderStub`.
// ---------------------------------------------------------------------------

use crate::config::GuiderDefaults;
use crate::mcp::built_in::guider::{
    DitherParams, DitherUnit, GetGuidingStatsParams, PauseGuidingParams, ResumeGuidingParams,
    StartGuidingParams, StopGuidingParams,
};
use rp_guider::{GuiderError, GuidingStats, MockGuiderClient, SettledOutcome};

fn settled_outcome() -> SettledOutcome {
    SettledOutcome {
        state: rp_guider::GuiderState::Guiding,
        rms_ra_px: Some(0.3),
        rms_dec_px: Some(0.4),
        total_rms_px: Some(0.5),
        rms_ra_arcsec: Some(1.2),
        rms_dec_arcsec: Some(1.6),
        total_rms_arcsec: Some(2.0),
        sample_count: 12,
    }
}

fn start_params_empty() -> StartGuidingParams {
    StartGuidingParams {
        recalibrate: None,
        settle_pixels: None,
        settle_time: None,
        settle_timeout: None,
        lease_id: None,
    }
}

fn dither_params_empty() -> DitherParams {
    DitherParams {
        pixels: None,
        unit: None,
        ra_only: None,
        settle_pixels: None,
        settle_time: None,
        settle_timeout: None,
        lease_id: None,
    }
}

// -----------------------------------------------------------------------
// Mount motion gate wiring tests (rp.md § Mount Motion Gate)
// -----------------------------------------------------------------------
// The gate's own queueing semantics are pinned in motion_gate.rs; these
// pin the call-site wiring — which tools acquire which mode, that the
// `*_started` envelope stays post-acquire, and that un-trained cameras
// bypass the gate.

#[tokio::test(start_paused = true)]
async fn dither_takes_the_gate_exclusively_and_waits_for_shared_holders() {
    let handler = handler_with_guider(
        |mock| {
            mock.expect_dither().returning(|_| Ok(settled_outcome()));
        },
        GuiderDefaults::default(),
    );
    let mut rx = handler.event_bus.subscribe();
    let shared = handler.motion_gate.shared().await;

    let dither = {
        let handler = handler.clone();
        tokio::spawn(async move {
            handler
                .dither_inner(
                    DitherParams {
                        pixels: Some(3.0),
                        ..dither_params_empty()
                    },
                    &Cancel::never(),
                )
                .await
        })
    };

    // The pending event proves dither requested exclusive while the
    // shared holder was live — and, per the gate contract, only after
    // entering the fair queue.
    let envelope = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("expected mount_motion_pending while the shared holder is live")
        .unwrap();
    assert_eq!(envelope.event, "mount_motion_pending");
    assert_eq!(envelope.payload["operation"], "dither");
    assert!(
        !dither.is_finished(),
        "dither must still be waiting on the gate"
    );

    drop(shared);
    let json = ok_text(dither.await.unwrap().unwrap());
    assert_eq!(json["state"], "guiding");

    // dither_started must be the next emission — after the acquire,
    // never while queued.
    let started = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("expected dither_started after the gate released")
        .unwrap();
    assert_eq!(started.event, "dither_started");
}

#[tokio::test(start_paused = true)]
async fn slew_takes_the_gate_exclusively_before_resolving_the_mount() {
    let handler = test_handler(empty_registry());
    let mut rx = handler.event_bus.subscribe();
    let shared = handler.motion_gate.shared().await;

    let slew = {
        let handler = handler.clone();
        tokio::spawn(async move {
            handler
                .slew_inner(
                    SlewParams {
                        ra: Some(10.0),
                        dec: Some(45.0),
                        settle_after: None,
                        lease_id: None,
                    },
                    None,
                    &Cancel::never(),
                )
                .await
        })
    };

    let envelope = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("expected mount_motion_pending while the shared holder is live")
        .unwrap();
    assert_eq!(envelope.event, "mount_motion_pending");
    assert_eq!(envelope.payload["operation"], "slew");
    assert!(
        !slew.is_finished(),
        "slew must still be waiting on the gate"
    );

    // With no mount configured the slew then fails — after the gate,
    // which is exactly the documented acquire-before-pointing-read
    // ordering.
    drop(shared);
    assert_tool_error(slew.await.unwrap(), "no mount configured");
}

#[tokio::test(start_paused = true)]
async fn capture_through_an_imaging_train_camera_waits_for_motion() {
    let handler = test_handler(camera_registry(Arc::new(MockCamera::default())))
        .with_trains(cam_trains(1000.0));
    let exclusive = handler.motion_gate.exclusive("test").await;

    let capture = {
        let handler = handler.clone();
        tokio::spawn(async move {
            handler
                .capture_inner(
                    CaptureParams {
                        gain: None,
                        offset: None,
                        readout_mode: None,
                        binning: None,
                        target: None,
                        frame_type: None,
                        light_source: None,
                        camera_id: Some("cam".into()),
                        train_id: None,
                        duration: Duration::from_millis(100),
                        lease_id: None,
                        answer_at: AnswerAt::default(),
                        measure: None,
                        solve: false,
                    },
                    None,
                    &Cancel::never(),
                )
                .await
        })
    };

    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !capture.is_finished(),
        "imaging-train capture must wait behind the exclusive holder"
    );

    drop(exclusive);
    let json = ok_text(capture.await.unwrap().unwrap());
    assert!(
        json["image_path"].as_str().is_some(),
        "capture must complete once the motion released the gate"
    );
}

#[tokio::test(start_paused = true)]
async fn capture_through_an_untrained_camera_ignores_the_gate() {
    let handler = test_handler(camera_registry(Arc::new(MockCamera::default())));
    let _exclusive = handler.motion_gate.exclusive("test").await;

    let result = tokio::time::timeout(
        Duration::from_secs(30),
        handler.capture_inner(
            CaptureParams {
                gain: None,
                offset: None,
                readout_mode: None,
                binning: None,
                target: None,
                frame_type: None,
                light_source: None,
                camera_id: Some("cam".into()),
                train_id: None,
                duration: Duration::from_millis(100),
                lease_id: None,
                answer_at: AnswerAt::default(),
                measure: None,
                solve: false,
            },
            None,
            &Cancel::never(),
        ),
    )
    .await
    .expect("an un-trained capture must not wait on the gate")
    .unwrap();
    let json = ok_text(result);
    assert!(json["image_path"].as_str().is_some());
}

// -----------------------------------------------------------------------
// Same-camera capture serialization (rp.md § Capture Tool Details,
// "Binning" → Concurrency)
// -----------------------------------------------------------------------
// The slot's queueing is tokio's mutex; these pin how `do_capture` uses
// it — held until the frame is downloaded, per camera, taken before the
// motion gate, and left when the call is cancelled.

/// A handler over the mock camera "cam" whose FITS writes land in a
/// sandbox, with the sandbox's guard.
fn capture_handler(cam: Arc<MockCamera>) -> (McpHandler, tempfile::TempDir) {
    let tmp = tempfile::tempdir().expect("temp dir");
    let mut handler = test_handler(camera_registry(cam));
    handler.session_config = SessionConfig {
        data_directory: tmp.path().to_string_lossy().to_string(),
    };
    (handler, tmp)
}

/// [`capture_handler`] with a target store holding `target`, for a
/// capture that names a target: the store is read before the camera is
/// claimed. The `TempDir` holds the store.
async fn with_store_target(
    handler: McpHandler,
    target: rp_targets::Target,
) -> (McpHandler, tempfile::TempDir) {
    use rp_targets::TargetStore;
    let dir = tempfile::tempdir().unwrap();
    let store = rp_targets::RedbTargetStore::open(dir.path().join("targets.redb"))
        .await
        .unwrap();
    store.upsert_target(target).await.unwrap();
    let store: Arc<dyn rp_targets::TargetStore> = Arc::new(store);
    let handler =
        handler.with_target_store(Some(store), crate::config::TargetStoreConfig::default());
    (handler, dir)
}

fn capture_request(camera_id: &str, binning: u8) -> CaptureRequest<'_> {
    CaptureRequest {
        gain: None,
        offset: None,
        readout_mode: None,
        camera_id,
        duration: Duration::from_millis(100),
        binning: rp_vocabulary::Binning {
            x: binning,
            y: binning,
        },
        target: None,
        frame_type: None,
        light_source: None,
        lease_id: None,
    }
}

/// A dark, a bias or a panel flat holds its camera's indoor slot while
/// it exposes, which keeps the unsafe transition's exposure abort off
/// it; a frame that needs the sky leaves the slot free (rp.md
/// § `SafetyMonitor` Polling, step 3).
#[tokio::test(start_paused = true)]
async fn only_a_frame_that_needs_no_sky_holds_the_indoor_slot_while_it_exposes() {
    use persistence::LightSource;
    use rp_vocabulary::FrameType;
    // A Light frame names a target the store knows, as it must to reach
    // its exposure.
    let frames = [
        (Some(FrameType::Dark), None, None, true),
        (Some(FrameType::Bias), None, None, true),
        (Some(FrameType::Flat), Some(LightSource::Panel), None, true),
        (None, Some(LightSource::Panel), None, true),
        (Some(FrameType::Flat), Some(LightSource::Sky), None, false),
        (Some(FrameType::Light), None, Some("test-field"), false),
        (None, None, None, false),
    ];
    for (frame_type, light_source, target, holds) in frames {
        let cam = Arc::new(MockCamera {
            never_ready: true,
            ..Default::default()
        });
        let (handler, _tmp) = capture_handler(cam.clone());
        let (handler, _store_dir) = with_store_target(
            handler,
            test_store_target("Test Field", 0.0, 0.0, None, vec![]),
        )
        .await;
        let capture = {
            let handler = handler.clone();
            tokio::spawn(async move {
                let request = CaptureRequest {
                    gain: None,
                    offset: None,
                    readout_mode: None,
                    target,
                    frame_type,
                    light_source,
                    ..capture_request("cam", 1)
                };
                handler.do_capture(request, None, &Cancel::never()).await
            })
        };
        while calls(&cam.start_exposure_calls) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let entry = handler.equipment.find_camera("cam").unwrap();
        assert_eq!(
            entry.try_indoor_slot().is_none(),
            holds,
            "{frame_type:?}/{light_source:?}"
        );
        capture.abort();
        let _ = capture.await;
        assert!(
            entry.try_indoor_slot().is_some(),
            "{frame_type:?}/{light_source:?}: the indoor slot outlived its capture"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn capture_through_a_busy_camera_waits_for_it_before_touching_it() {
    let cam = Arc::new(MockCamera::default());
    let (handler, _tmp) = capture_handler(cam.clone());
    let slot = handler
        .equipment
        .find_camera("cam")
        .unwrap()
        .capture_slot()
        .await;

    let capture = {
        let handler = handler.clone();
        tokio::spawn(async move {
            handler
                .do_capture(capture_request("cam", 2), None, &Cancel::never())
                .await
        })
    };

    for _ in 0..20 {
        assert!(
            cam.geometry_writes().is_empty() && calls(&cam.start_exposure_calls) == 0,
            "a capture queued behind a busy camera touched it: {:?}",
            cam.geometry_writes()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    drop(slot);
    capture
        .await
        .unwrap()
        .expect("the queued capture runs once the camera is free");
    assert_eq!(calls(&cam.start_exposure_calls), 1);
}

#[tokio::test(start_paused = true)]
async fn capture_queued_across_a_reconnect_runs_against_the_reestablished_session() {
    let lost = Arc::new(MockCamera::default());
    let reestablished = Arc::new(MockCamera::default());
    let (handler, _tmp) = capture_handler(lost.clone());
    let entry = handler.equipment.find_camera("cam").unwrap();
    let slot = entry.capture_slot().await;

    let capture = {
        let handler = handler.clone();
        tokio::spawn(async move {
            handler
                .do_capture(capture_request("cam", 1), None, &Cancel::never())
                .await
        })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !capture.is_finished(),
        "the capture must still be queued on the camera"
    );
    let handle: Arc<dyn ascom_alpaca::api::Camera> = reestablished.clone();
    entry.session.install(handle, entry.invariants());

    drop(slot);
    capture
        .await
        .unwrap()
        .expect("the queued capture runs once the camera is free");
    assert_eq!(
        calls(&reestablished.start_exposure_calls),
        1,
        "the exposure must run on the session live when the capture got the camera"
    );
    assert_eq!(
        calls(&lost.start_exposure_calls),
        0,
        "the session the capture queued on was replaced while it waited"
    );
}

#[tokio::test(start_paused = true)]
async fn capture_cancelled_while_queued_leaves_without_touching_the_camera() {
    let cam = Arc::new(MockCamera::default());
    let (handler, _tmp) = capture_handler(cam.clone());
    let _slot = handler
        .equipment
        .find_camera("cam")
        .unwrap()
        .capture_slot()
        .await;
    let cancel = Cancel::never();
    cancel_later(&cancel, super::inflight::CancelReason::ClientDisconnected);
    let started = tokio::time::Instant::now();

    // The slot is never released, so a wait that ignored the cancel
    // would hang; the timeout turns that into a failure.
    let err = tokio::time::timeout(
        Duration::from_mins(1),
        handler.do_capture(capture_request("cam", 1), None, &cancel),
    )
    .await
    .expect("a capture cancelled while queued must not wait for the camera")
    .expect_err("a capture cancelled while queued must fail");

    assert_eq!(err, "cancelled: client disconnected");
    assert_eq!(
        started.elapsed(),
        CANCEL_AT,
        "the queued call must leave as the cancel lands, not when the camera frees"
    );
    assert_eq!(cam.geometry_writes(), Vec::<String>::new());
    assert_eq!(calls(&cam.start_exposure_calls), 0);
    assert_eq!(
        calls(&cam.abort_exposure_calls),
        0,
        "nothing was exposing for this call to abort"
    );
}

/// A capture handler over camera `cam` and a wheel `fw` (train `main`)
/// whose position read takes `wheel_delay`; `templated` configures the
/// documented naming pattern, so a typed frame waits the wheel out.
fn wheel_capture_handler(
    wheel_delay: Duration,
    templated: bool,
) -> (McpHandler, tempfile::TempDir) {
    let fw = MockFilterWheel {
        position_delay: wheel_delay,
        ..Default::default()
    };
    let mut registry = camera_registry(Arc::new(MockCamera::default()));
    registry.filter_wheels = filter_wheel_registry(Arc::new(fw)).filter_wheels;
    let tmp = tempfile::tempdir().unwrap();
    let mut handler = test_handler(registry);
    handler.session_config = SessionConfig {
        data_directory: tmp.path().to_string_lossy().to_string(),
    };
    let handler = handler.with_trains(wheel_trains());
    let handler = if templated {
        handler.with_naming_templates(Some(Arc::new(test_naming_templates())))
    } else {
        handler
    };
    (handler, tmp)
}

#[tokio::test(start_paused = true)]
async fn capture_cancelled_behind_a_wedged_wheel_leaves_within_the_read_bound() {
    // A templated Flat waits the wheel out rather than time it; a cancel
    // still releases the camera once the reads pass their 3 s bound,
    // not when the wheel answers a minute later.
    let (handler, _tmp) = wheel_capture_handler(Duration::from_mins(1), true);
    let cancel = Cancel::never();
    cancel_later(&cancel, super::inflight::CancelReason::Safety);
    let started = tokio::time::Instant::now();

    let request = CaptureRequest {
        gain: None,
        offset: None,
        readout_mode: None,
        frame_type: Some(rp_vocabulary::FrameType::Flat),
        light_source: None,
        ..capture_request("cam", 1)
    };
    let err = handler
        .do_capture(request, None, &cancel)
        .await
        .expect_err("a cancelled capture must fail");

    assert_eq!(err, "cancelled: safety");
    let elapsed = started.elapsed();
    assert!(
        elapsed > CANCEL_AT,
        "the finished frame's reads get their bound before a cancel cuts them: {elapsed:?}"
    );
    assert!(
        elapsed <= Duration::from_secs(4),
        "the capture must leave at the read bound, not when the wheel answers: {elapsed:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_cancel_behind_a_bounded_read_keeps_the_frame_once_the_read_gives_up() {
    // Untemplated, so the wheel read is bounded: it gives up at the
    // reads' deadline, the very instant the cancel's wait ends, and the
    // reads win the tie — the frame is kept, without its filter.
    let (handler, _tmp) = wheel_capture_handler(Duration::from_mins(1), false);
    let cancel = Cancel::never();
    cancel_later(&cancel, super::inflight::CancelReason::Safety);

    let (image_path, _document_id) = handler
        .do_capture(capture_request("cam", 1), None, &cancel)
        .await
        .unwrap();

    let sidecar = persistence::ExposureDocument::sidecar_path_for(&image_path).unwrap();
    let doc = persistence::ExposureDocument::read_sidecar_sync(&sidecar).unwrap();
    assert_eq!(doc.filter, None);
}

#[tokio::test(start_paused = true)]
async fn a_cancel_behind_a_stalled_temperature_read_keeps_the_frame_once_the_read_gives_up() {
    // The temperature read is bounded like the frame's other reads: it
    // gives up at the reads' deadline, the very instant the cancel's
    // wait ends, and the reads win the tie — the frame is kept, without
    // its temperature.
    let cam = Arc::new(MockCamera {
        ccd_temperature: Some(-9.6),
        ccd_temperature_delay: Duration::from_mins(1),
        ..Default::default()
    });
    let (handler, _tmp) = capture_handler(cam);
    let cancel = Cancel::never();
    cancel_later(&cancel, super::inflight::CancelReason::Safety);

    let (image_path, _document_id) = handler
        .do_capture(capture_request("cam", 1), None, &cancel)
        .await
        .unwrap();

    let sidecar = persistence::ExposureDocument::sidecar_path_for(&image_path).unwrap();
    let doc = persistence::ExposureDocument::read_sidecar_sync(&sidecar).unwrap();
    assert_eq!(doc.sensor_temperature_c, None);
}

#[tokio::test(start_paused = true)]
async fn a_cancel_while_healthy_reads_finish_keeps_the_finished_frame() {
    // The exposure is done and the wheel answers in 2 s, inside the
    // bound: the cancel at 1 s stops nothing physical, so the frame is
    // read out and kept.
    let (handler, _tmp) = wheel_capture_handler(Duration::from_secs(2), false);
    let cancel = Cancel::never();
    cancel_later(&cancel, super::inflight::CancelReason::ClientDisconnected);

    let (image_path, _document_id) = handler
        .do_capture(capture_request("cam", 1), None, &cancel)
        .await
        .unwrap();

    let sidecar = persistence::ExposureDocument::sidecar_path_for(&image_path).unwrap();
    let doc = persistence::ExposureDocument::read_sidecar_sync(&sidecar).unwrap();
    assert_eq!(doc.filter.as_deref(), Some("Lum"));
}

#[tokio::test(start_paused = true)]
async fn capture_queued_behind_a_busy_camera_holds_no_motion_gate_permit() {
    let (handler, _tmp) = capture_handler(Arc::new(MockCamera::default()));
    let handler = handler.with_trains(cam_trains(1000.0));
    let slot = handler
        .equipment
        .find_camera("cam")
        .unwrap()
        .capture_slot()
        .await;

    let capture = {
        let handler = handler.clone();
        tokio::spawn(async move {
            handler
                .do_capture(capture_request("cam", 1), None, &Cancel::never())
                .await
        })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !capture.is_finished(),
        "the capture must still be queued on the camera"
    );

    let exclusive = tokio::time::timeout(
        Duration::from_secs(1),
        handler.motion_gate.exclusive("slew"),
    )
    .await
    .expect("a mount motion must not wait on a capture queued behind a busy camera");

    drop(exclusive);
    drop(slot);
    capture
        .await
        .unwrap()
        .expect("the queued capture runs once the camera and the gate are free");
}

#[tokio::test(start_paused = true)]
async fn overlapping_captures_through_one_camera_expose_one_after_the_other() {
    // Three seconds of polls keep the first exposure in flight while
    // the second capture arrives; the counter is shared, so the second
    // exposure is ready at its first poll.
    let cam = Arc::new(MockCamera {
        not_ready_count: 30,
        ..Default::default()
    });
    let (handler, _tmp) = capture_handler(cam.clone());
    let cancel = Cancel::never();

    // `join!` polls in argument order, so the 2x2 capture takes the
    // camera first.
    let (first, second) = tokio::join!(
        handler.do_capture(capture_request("cam", 2), None, &cancel),
        handler.do_capture(capture_request("cam", 1), None, &cancel),
    );

    first.expect("the capture that took the camera first completes");
    second.expect("the capture queued behind it completes instead of failing");
    assert_eq!(
        cam.exposure_log(),
        vec!["start 2x2", "download", "start 1x1", "download"],
        "the second exposure must start only once the first frame is downloaded, at its own binning"
    );
}

#[tokio::test(start_paused = true)]
async fn captures_through_different_cameras_do_not_wait_for_each_other() {
    let free = Arc::new(MockCamera::default());
    let mut registry = camera_registry(Arc::new(MockCamera::default()));
    let mut other = camera_registry(free.clone()).cameras.remove(0);
    other.id = "other-cam".to_string();
    registry.cameras.push(other);
    let tmp = tempfile::tempdir().expect("temp dir");
    let mut handler = test_handler(registry);
    handler.session_config = SessionConfig {
        data_directory: tmp.path().to_string_lossy().to_string(),
    };
    let _slot = handler
        .equipment
        .find_camera("cam")
        .unwrap()
        .capture_slot()
        .await;

    tokio::time::timeout(
        Duration::from_secs(30),
        handler.do_capture(capture_request("other-cam", 1), None, &Cancel::never()),
    )
    .await
    .expect("a capture through another camera must not wait on this one's slot")
    .expect("the capture through the free camera completes");
    assert_eq!(calls(&free.start_exposure_calls), 1);
}

/// The `unique_id` the guider of `handler_with_guider` reports for its
/// camera: none of rp's, as the devices check wants of a rig with no
/// guiding train.
const GUIDER_CAMERA_ID: &str = "guider-cam-id";

/// Build a handler with a configured guider client and a connected
/// mount. Pass `configure` to wire up mock expectations before the
/// handler is built.
///
/// The guider answers `devices` with rp's mount and a camera of its
/// own, so a start passes the devices check; mockall takes the first
/// matching expectation, so one `configure` sets on `devices` wins
/// over this default.
fn handler_with_guider(
    configure: impl FnOnce(&mut MockGuiderClient),
    defaults: GuiderDefaults,
) -> McpHandler {
    let mut mock = MockGuiderClient::new();
    configure(&mut mock);
    mock.expect_devices()
        .returning(|| Ok(guider_devices(Some(MOCK_UNIQUE_ID), Some(GUIDER_CAMERA_ID))));
    let client: Arc<dyn rp_guider::GuiderClient> = Arc::new(mock);
    test_handler(mount_registry(Arc::new(MockTelescope::default()), None))
        .with_guider(Some(client), defaults)
}

#[tokio::test]
async fn start_guiding_returns_the_settled_snapshot() {
    let handler = handler_with_guider(
        |mock| {
            mock.expect_start_guiding()
                .withf(|req| !req.recalibrate && req.settle.is_none())
                .returning(|_| Ok(settled_outcome()));
        },
        GuiderDefaults::default(),
    );
    let result = handler
        .start_guiding_inner(start_params_empty(), &Cancel::never())
        .await
        .unwrap();
    let json = ok_text(result);
    assert_eq!(json["state"], "guiding");
    assert_eq!(json["rms_ra_px"], 0.3);
    assert_eq!(json["rms_dec_px"], 0.4);
    assert_eq!(json["total_rms_px"], 0.5);
    assert_eq!(json["sample_count"], 12);
}

#[tokio::test]
async fn start_guiding_forwards_config_settle_defaults() {
    let defaults = GuiderDefaults {
        settle_pixels: Some(0.8),
        settle_time: Some(Duration::from_secs(8)),
        settle_timeout: Some(Duration::from_secs(40)),
        dither_pixels: None,
        ..GuiderDefaults::default()
    };
    let handler = handler_with_guider(
        |mock| {
            mock.expect_start_guiding()
                .withf(|req| {
                    let settle = req.settle.as_ref().expect("settle expected");
                    settle.pixels == Some(0.8)
                        && settle.time == Some(Duration::from_secs(8))
                        && settle.timeout == Some(Duration::from_secs(40))
                })
                .returning(|_| Ok(settled_outcome()));
        },
        defaults,
    );
    let result = handler
        .start_guiding_inner(start_params_empty(), &Cancel::never())
        .await
        .unwrap();
    assert!(!result.is_error.unwrap_or(false));
}

#[tokio::test]
async fn start_guiding_per_call_settle_overrides_config_field_by_field() {
    let defaults = GuiderDefaults {
        settle_pixels: Some(0.8),
        settle_time: Some(Duration::from_secs(8)),
        settle_timeout: Some(Duration::from_secs(40)),
        dither_pixels: None,
        ..GuiderDefaults::default()
    };
    let handler = handler_with_guider(
        |mock| {
            mock.expect_start_guiding()
                .withf(|req| {
                    let settle = req.settle.as_ref().expect("settle expected");
                    // pixels and timeout from the call; time from config.
                    settle.pixels == Some(1.5)
                        && settle.time == Some(Duration::from_secs(8))
                        && settle.timeout == Some(Duration::from_secs(20))
                })
                .returning(|_| Ok(settled_outcome()));
        },
        defaults,
    );
    let result = handler
        .start_guiding_inner(
            StartGuidingParams {
                recalibrate: None,
                settle_pixels: Some(1.5),
                settle_time: None,
                settle_timeout: Some(Duration::from_secs(20)),
                lease_id: None,
            },
            &Cancel::never(),
        )
        .await
        .unwrap();
    assert!(!result.is_error.unwrap_or(false));
}

#[tokio::test]
async fn start_guiding_emits_started_and_settled_with_the_settle_deadline() {
    let defaults = GuiderDefaults {
        settle_pixels: None,
        settle_time: Some(Duration::from_secs(8)),
        settle_timeout: Some(Duration::from_secs(40)),
        dither_pixels: None,
        ..GuiderDefaults::default()
    };
    let handler = handler_with_guider(
        |mock| {
            mock.expect_start_guiding()
                .returning(|_| Ok(settled_outcome()));
        },
        defaults,
    );
    let mut rx = handler.event_bus.subscribe();

    let result = handler
        .start_guiding_inner(start_params_empty(), &Cancel::never())
        .await
        .unwrap();
    assert!(!result.is_error.unwrap_or(false));

    let started = next_event(&mut rx).await;
    let settled = next_event(&mut rx).await;
    assert_no_more_events(&mut rx).await;

    assert_eq!(started.event, "guide_started");
    // predicted = settle_time; max = calibration_timeout (10 min) +
    // settle_timeout + the 15 s the guider's answer gets past it.
    assert_eq!(started.predicted_duration_ms, Some(8_000));
    assert_eq!(started.max_duration_ms, Some(655_000));
    assert_eq!(settled.event, "guide_settled");
    assert_eq!(settled.payload["total_rms_px"], 0.5);
    assert_eq!(settled.payload["sample_count"], 12);
    assert_end_mirrors_start(&started, &settled);
}

#[tokio::test]
async fn start_guiding_clamps_predicted_duration_to_the_timeout_when_settle_time_exceeds_it() {
    // A misconfigured settle_time longer than settle_timeout must
    // never produce predicted_duration_ms > max_duration_ms — the
    // guider service itself does not validate that ordering.
    let defaults = GuiderDefaults {
        settle_pixels: None,
        settle_time: Some(Duration::from_mins(2)),
        settle_timeout: Some(Duration::from_secs(40)),
        dither_pixels: None,
        ..GuiderDefaults::default()
    };
    let handler = handler_with_guider(
        |mock| {
            mock.expect_start_guiding()
                .returning(|_| Ok(settled_outcome()));
        },
        defaults,
    );
    let mut rx = handler.event_bus.subscribe();

    handler
        .start_guiding_inner(start_params_empty(), &Cancel::never())
        .await
        .unwrap();

    let started = next_event(&mut rx).await;
    // predicted clamps down to the timeout (40s), not the oversized
    // settle_time (120s); max stays calibration_timeout + timeout +
    // the 15 s margin.
    assert_eq!(started.predicted_duration_ms, Some(40_000));
    assert_eq!(started.max_duration_ms, Some(655_000));
    assert!(started.predicted_duration_ms <= started.max_duration_ms);
}

#[tokio::test]
async fn start_guiding_saturates_instead_of_overflowing_on_an_extreme_settle_timeout() {
    // An operator-configured settle_timeout near Duration::MAX must not
    // panic the process via `Duration`'s overflow-checked `Add` (the
    // additions on top of it saturate instead), and the resulting
    // millisecond count must saturate to u64::MAX rather than silently
    // truncating (as a bare `as u64` cast on the u128 millis would).
    let defaults = GuiderDefaults {
        settle_pixels: None,
        settle_time: None,
        settle_timeout: Some(Duration::MAX),
        dither_pixels: None,
        ..GuiderDefaults::default()
    };
    let handler = handler_with_guider(
        |mock| {
            mock.expect_start_guiding()
                .returning(|_| Ok(settled_outcome()));
        },
        defaults,
    );
    let mut rx = handler.event_bus.subscribe();

    handler
        .start_guiding_inner(start_params_empty(), &Cancel::never())
        .await
        .unwrap();

    let started = next_event(&mut rx).await;
    assert_eq!(started.predicted_duration_ms, Some(u64::MAX));
    assert_eq!(started.max_duration_ms, Some(u64::MAX));
}

#[tokio::test]
async fn start_guiding_without_a_settle_timeout_omits_the_deadline() {
    let handler = handler_with_guider(
        |mock| {
            mock.expect_start_guiding()
                .returning(|_| Ok(settled_outcome()));
        },
        GuiderDefaults::default(),
    );
    let mut rx = handler.event_bus.subscribe();

    handler
        .start_guiding_inner(start_params_empty(), &Cancel::never())
        .await
        .unwrap();

    let started = next_event(&mut rx).await;
    assert_eq!(started.event, "guide_started");
    assert!(started.predicted_duration_ms.is_none());
    assert!(started.max_duration_ms.is_none());
}

#[tokio::test]
async fn start_guiding_failure_maps_the_envelope_and_emits_guide_failed() {
    let handler = handler_with_guider(
        |mock| {
            mock.expect_start_guiding().returning(|_| {
                Err(GuiderError::Service {
                    code: "guide_failed".to_string(),
                    message: "no guide star".to_string(),
                    details: serde_json::Value::Null,
                })
            });
        },
        GuiderDefaults::default(),
    );
    let mut rx = handler.event_bus.subscribe();

    let result = handler
        .start_guiding_inner(start_params_empty(), &Cancel::never())
        .await;
    assert_tool_error(result, "guide_failed: no guide star");

    let started = next_event(&mut rx).await;
    let failed = next_event(&mut rx).await;
    assert_eq!(started.event, "guide_started");
    assert_eq!(failed.event, "guide_failed");
    assert!(failed.payload["error"]
        .as_str()
        .unwrap()
        .contains("no guide star"));
    assert_end_mirrors_start(&started, &failed);
}

#[tokio::test]
async fn start_guiding_unreachable_service_maps_to_service_unreachable() {
    let handler = handler_with_guider(
        |mock| {
            mock.expect_start_guiding().returning(|_| {
                Err(GuiderError::ServiceUnreachable(
                    "connection refused".to_string(),
                ))
            });
        },
        GuiderDefaults::default(),
    );
    let result = handler
        .start_guiding_inner(start_params_empty(), &Cancel::never())
        .await;
    assert_tool_error(result, "service unreachable");
}

#[tokio::test]
async fn dither_uses_the_pixels_parameter() {
    let handler = handler_with_guider(
        |mock| {
            mock.expect_dither()
                .withf(|req| req.amount == rp_guider::DitherAmount::Px(5.0) && req.ra_only)
                .returning(|_| Ok(settled_outcome()));
        },
        GuiderDefaults::default(),
    );
    let result = handler
        .dither_inner(
            DitherParams {
                pixels: Some(5.0),
                ra_only: Some(true),
                ..dither_params_empty()
            },
            &Cancel::never(),
        )
        .await
        .unwrap();
    let json = ok_text(result);
    assert_eq!(json["state"], "guiding");
}

#[tokio::test]
async fn dither_falls_back_to_the_configured_dither_pixels() {
    let defaults = GuiderDefaults {
        dither_pixels: Some(3.5),
        ..GuiderDefaults::default()
    };
    let handler = handler_with_guider(
        |mock| {
            mock.expect_dither()
                .withf(|req| req.amount == rp_guider::DitherAmount::Px(3.5) && !req.ra_only)
                .returning(|_| Ok(settled_outcome()));
        },
        defaults,
    );
    let result = handler
        .dither_inner(dither_params_empty(), &Cancel::never())
        .await
        .unwrap();
    assert!(!result.is_error.unwrap_or(false));
}

#[tokio::test]
async fn dither_with_no_amount_available_errors_without_an_rpc() {
    // No expectation on the mock: reaching the client would panic.
    let handler = handler_with_guider(|_| {}, GuiderDefaults::default());
    let result = handler
        .dither_inner(dither_params_empty(), &Cancel::never())
        .await;
    assert_tool_error(result, "dither_pixels");
}

/// Registry with two disconnected cameras carrying cached pixel
/// sizes: "guide-cam" 3.76 µm and "main-cam" 2.9 µm. The dither unit
/// conversion reads only the cached connect-time values, so both
/// entries are left disconnected — the slot keeps a lost session's
/// handle and cache paired until a re-establish replaces them, which
/// is what makes the cached pixel size readable here. The mock handle
/// each slot holds is never called.
fn lost_session(
    cam: Arc<dyn ascom_alpaca::api::Camera>,
    invariants: crate::equipment::CameraInvariants,
) -> crate::equipment::DeviceSession<
    dyn ascom_alpaca::api::Camera,
    crate::equipment::CameraInvariants,
> {
    let session = crate::equipment::DeviceSession::connected_with(cam, invariants);
    session.mark_disconnected();
    session
}

fn dither_dual_camera_registry() -> crate::equipment::EquipmentRegistry {
    let entry = |id: &str, pixel_size_x_um: f64| {
        crate::equipment::CameraEntry::new(
            id.to_string(),
            crate::config::CameraConfig {
                id: id.to_string(),
                name: "mock".to_string(),
                alpaca_url: "http://localhost:1".to_string(),
                device_type: String::new(),
                device_number: 0,
                unique_id: None,
                cooler_targets_c: Vec::new(),
                cooler_max_delta_c: None,
                dark_exposures: crate::config::DarkExposures::default(),
                gain: None,
                offset: None,
                readout_time_estimate: None,
                wedge_check: true,
                readout_modes: Vec::new(),
                sensor_width_px: None,
                sensor_height_px: None,
                pixel_size_x_um: None,
                pixel_size_y_um: None,
                max_bin_x: None,
                max_bin_y: None,
                auth: None,
            },
            lost_session(
                Arc::new(MockCamera::default()),
                crate::equipment::CameraInvariants {
                    name: None,
                    max_bin_x: Some(4),
                    max_bin_y: Some(4),
                    can_asymmetric_bin: Some(true),
                    pixel_size_x_um: Some(pixel_size_x_um),
                    pixel_size_y_um: Some(pixel_size_x_um),
                    sensor_width_px: None,
                    sensor_height_px: None,
                    ..Default::default()
                },
            ),
        )
    };
    crate::equipment::EquipmentRegistry {
        cameras: vec![entry("guide-cam", 3.76), entry("main-cam", 2.9)],
        ..Default::default()
    }
}

/// A guiding train (200 mm, "guide-cam") and optionally one imaging
/// train (1000 mm, "main-cam") — the dither unit-conversion inputs.
fn dither_trains(include_imaging: bool) -> crate::equipment::trains::TrainModel {
    let mut trains = vec![serde_json::json!(
        {"id": "guide", "purpose": "guiding", "focal_length_mm": 200.0,
         "devices": ["guide-cam"]}
    )];
    if include_imaging {
        trains.push(serde_json::json!(
            {"id": "main", "focal_length_mm": 1000.0, "devices": ["main-cam"]}
        ));
    }
    let equipment: crate::config::EquipmentConfig = serde_json::from_value(serde_json::json!({
        "cameras": [
            {"id": "guide-cam", "alpaca_url": "http://localhost:1"},
            {"id": "main-cam", "alpaca_url": "http://localhost:1"}
        ],
        "mount": {
            "alpaca_url": "http://localhost:1",
            "guiding": {"url": "http://localhost:1"}
        },
        "optical_trains": trains
    }))
    .unwrap();
    crate::equipment::trains::TrainModel::try_from_equipment(&equipment).unwrap()
}

/// A handler over the two dither cameras whose guider accepts only a
/// dither of `expected` (within a rounding error).
fn dither_handler_with_trains(
    expected: rp_guider::DitherAmount,
    include_imaging: bool,
) -> McpHandler {
    use rp_guider::DitherAmount::{Arcsec, Px};
    let mut mock = MockGuiderClient::new();
    mock.expect_dither()
        .withf(move |req| match (req.amount, expected) {
            (Px(sent), Px(wanted)) | (Arcsec(sent), Arcsec(wanted)) => (sent - wanted).abs() < 1e-9,
            _ => false,
        })
        .returning(|_| Ok(settled_outcome()));
    let client: Arc<dyn rp_guider::GuiderClient> = Arc::new(mock);
    test_handler(dither_dual_camera_registry())
        .with_guider(Some(client), GuiderDefaults::default())
        .with_trains(dither_trains(include_imaging))
}

#[tokio::test]
async fn dither_sends_arcseconds_as_they_are() {
    // The guider converts by its own pixel scale: rp's trains are not
    // read, and none is needed.
    let handler = handler_with_guider(
        |mock| {
            mock.expect_dither()
                .withf(|req| req.amount == rp_guider::DitherAmount::Arcsec(10.0))
                .returning(|_| Ok(settled_outcome()));
        },
        GuiderDefaults::default(),
    );
    let result = handler
        .dither_inner(
            DitherParams {
                pixels: Some(10.0),
                unit: Some(DitherUnit::Arcsec),
                ..dither_params_empty()
            },
            &Cancel::never(),
        )
        .await
        .unwrap();
    assert!(!result.is_error.unwrap_or(false));
}

#[tokio::test]
async fn dither_sends_main_px_as_arcseconds_at_the_imaging_train_pixel_scale() {
    // 10 main-camera px at the imaging train's scale,
    // 206.265 × 2.9 µm / 1000 mm ≈ 0.5982 ″/px.
    let expected = rp_guider::DitherAmount::Arcsec(10.0 * (206.265 * 2.9 / 1000.0));
    let handler = dither_handler_with_trains(expected, true);
    let result = handler
        .dither_inner(
            DitherParams {
                pixels: Some(10.0),
                unit: Some(DitherUnit::MainPx),
                ..dither_params_empty()
            },
            &Cancel::never(),
        )
        .await
        .unwrap();
    assert!(!result.is_error.unwrap_or(false));
}

#[tokio::test]
async fn dither_sends_guide_px_as_they_are_whatever_the_trains() {
    let handler = dither_handler_with_trains(rp_guider::DitherAmount::Px(4.0), true);
    let result = handler
        .dither_inner(
            DitherParams {
                pixels: Some(4.0),
                unit: Some(DitherUnit::GuidePx),
                ..dither_params_empty()
            },
            &Cancel::never(),
        )
        .await
        .unwrap();
    assert!(!result.is_error.unwrap_or(false));
}

#[tokio::test]
async fn dither_main_px_without_an_imaging_train_errors_without_an_rpc() {
    // A guiding train alone; no mock expectation — reaching the client
    // would panic.
    let handler = test_handler(dither_dual_camera_registry())
        .with_guider(
            Some(Arc::new(MockGuiderClient::new())),
            GuiderDefaults::default(),
        )
        .with_trains(dither_trains(false));
    let result = handler
        .dither_inner(
            DitherParams {
                pixels: Some(10.0),
                unit: Some(DitherUnit::MainPx),
                ..dither_params_empty()
            },
            &Cancel::never(),
        )
        .await;
    assert_tool_error(
        result,
        "dither: unit 'main_px' requires exactly one imaging train (found none)",
    );
}

#[tokio::test]
async fn dither_unit_without_explicit_pixels_errors_without_an_rpc() {
    let handler = handler_with_guider(
        |_| {},
        GuiderDefaults {
            dither_pixels: Some(3.5),
            ..GuiderDefaults::default()
        },
    );
    let result = handler
        .dither_inner(
            DitherParams {
                unit: Some(DitherUnit::Arcsec),
                ..dither_params_empty()
            },
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "explicit pixels");
}

#[tokio::test]
async fn dither_emits_started_and_settled() {
    let handler = handler_with_guider(
        |mock| {
            mock.expect_dither().returning(|_| Ok(settled_outcome()));
        },
        GuiderDefaults::default(),
    );
    let mut rx = handler.event_bus.subscribe();

    handler
        .dither_inner(
            DitherParams {
                pixels: Some(5.0),
                ..dither_params_empty()
            },
            &Cancel::never(),
        )
        .await
        .unwrap();

    let started = next_event(&mut rx).await;
    let settled = next_event(&mut rx).await;
    assert_no_more_events(&mut rx).await;

    assert_eq!(started.event, "dither_started");
    assert_eq!(started.payload["amount_px"], 5.0);
    assert_eq!(started.payload["amount_arcsec"], serde_json::Value::Null);
    assert_eq!(started.payload["ra_only"], false);
    assert_eq!(settled.event, "dither_settled");
    assert_end_mirrors_start(&started, &settled);
}

#[tokio::test]
async fn dither_failure_emits_dither_failed() {
    let handler = handler_with_guider(
        |mock| {
            mock.expect_dither().returning(|_| {
                Err(GuiderError::Service {
                    code: "not_guiding".to_string(),
                    message: "a dither needs a guiding run".to_string(),
                    details: serde_json::Value::Null,
                })
            });
        },
        GuiderDefaults::default(),
    );
    let mut rx = handler.event_bus.subscribe();

    let result = handler
        .dither_inner(
            DitherParams {
                pixels: Some(5.0),
                ..dither_params_empty()
            },
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "not_guiding");

    let started = next_event(&mut rx).await;
    let failed = next_event(&mut rx).await;
    assert_eq!(started.event, "dither_started");
    assert_eq!(failed.event, "dither_failed");
}

#[tokio::test]
async fn stop_guiding_emits_guide_stopped_with_reason_requested() {
    let handler = handler_with_guider(
        |mock| {
            mock.expect_stop_guiding()
                .returning(|| Ok(rp_guider::GuiderState::Idle));
        },
        GuiderDefaults::default(),
    );
    let mut rx = handler.event_bus.subscribe();

    let result = handler
        .stop_guiding(Parameters(StopGuidingParams { lease_id: None }))
        .await
        .unwrap();
    let json = ok_text(result);
    assert_eq!(json["state"], "idle");

    let stopped = next_event(&mut rx).await;
    assert_no_more_events(&mut rx).await;
    assert_eq!(stopped.event, "guide_stopped");
    assert_eq!(stopped.payload["reason"], "requested");
    assert_eq!(stopped.payload["stop_reason"], serde_json::Value::Null);
    assert!(stopped.operation_id.is_none(), "point event, no operation");
}

#[tokio::test]
async fn stop_guiding_failure_errors_without_the_stopped_event() {
    let handler = handler_with_guider(
        |mock| {
            mock.expect_stop_guiding().returning(|| {
                Err(GuiderError::Service {
                    code: "stop_timeout".to_string(),
                    message: "the stop took longer than stop_timeout".to_string(),
                    details: serde_json::Value::Null,
                })
            });
        },
        GuiderDefaults::default(),
    );
    let mut rx = handler.event_bus.subscribe();

    let result = handler
        .stop_guiding(Parameters(StopGuidingParams { lease_id: None }))
        .await;
    assert_tool_error(result, "stop_timeout");
    assert_no_more_events(&mut rx).await;
}

#[tokio::test]
async fn pause_guiding_forwards_full() {
    let handler = handler_with_guider(
        |mock| {
            mock.expect_pause_guiding()
                .withf(|&full| full)
                .returning(|_| Ok(rp_guider::GuiderState::Paused));
        },
        GuiderDefaults::default(),
    );
    let result = handler
        .pause_guiding(Parameters(PauseGuidingParams {
            full: Some(true),
            lease_id: None,
        }))
        .await
        .unwrap();
    let json = ok_text(result);
    assert_eq!(json["state"], "paused");
}

#[tokio::test]
async fn resume_guiding_answers_the_state_the_guider_resumed_into() {
    for state in [
        rp_guider::GuiderState::Guiding,
        rp_guider::GuiderState::StarLost,
    ] {
        let handler = handler_with_guider(
            |mock| {
                mock.expect_resume_guiding().returning(move || Ok(state));
            },
            GuiderDefaults::default(),
        );
        let result = handler
            .resume_guiding_inner(ResumeGuidingParams { lease_id: None }, &Cancel::never())
            .await
            .unwrap();
        let json = ok_text(result);
        assert_eq!(json["state"], state.as_str());
    }
}

#[tokio::test]
async fn pause_and_resume_failures_carry_the_guiders_refusal() {
    let not_guiding = || GuiderError::Service {
        code: "not_guiding".to_string(),
        message: "no run to pause".to_string(),
        details: serde_json::Value::Null,
    };
    let handler = handler_with_guider(
        |mock| {
            mock.expect_pause_guiding()
                .returning(move |_| Err(not_guiding()));
            mock.expect_resume_guiding()
                .returning(move || Err(not_guiding()));
        },
        GuiderDefaults::default(),
    );
    assert_tool_error(
        handler
            .pause_guiding(Parameters(PauseGuidingParams {
                full: None,
                lease_id: None,
            }))
            .await,
        "pause_guiding: not_guiding: no run to pause",
    );
    assert_tool_error(
        handler
            .resume_guiding_inner(ResumeGuidingParams { lease_id: None }, &Cancel::never())
            .await,
        "resume_guiding: not_guiding: no run to pause",
    );
}

#[tokio::test]
async fn get_guiding_stats_passes_the_snapshot_through() {
    let handler = handler_with_guider(
        |mock| {
            mock.expect_guiding_stats().returning(|| {
                Ok(GuidingStats {
                    rms_ra_px: Some(0.3),
                    rms_dec_px: Some(0.4),
                    total_rms_px: Some(0.5),
                    sample_count: 12,
                    last_stop: Some(rp_guider::LastStop {
                        reason: "mount_slewing".to_string(),
                        at: "2026-11-12T03:20:01Z".to_string(),
                        message: "the mount slewed".to_string(),
                    }),
                    ..stats_in(rp_guider::GuiderState::Guiding)
                })
            });
        },
        GuiderDefaults::default(),
    );
    let result = handler
        .get_guiding_stats(Parameters(GetGuidingStatsParams {}))
        .await
        .unwrap();
    let json = ok_text(result);
    assert_eq!(json["state"], "guiding");
    assert_eq!(json["guiding"], true);
    assert_eq!(json["settling"], false);
    assert_eq!(json["rms_ra_px"], 0.3);
    assert_eq!(json["sample_count"], 12);
    // Never-sampled telemetry stays null, not stale numbers.
    assert_eq!(json["snr"], serde_json::Value::Null);
    assert_eq!(json["star_mass"], serde_json::Value::Null);
    assert_eq!(json["last_stop"]["reason"], "mount_slewing");
    // The running totals are the sidecar's, not the tool's.
    assert!(json.get("totals").is_none(), "{json}");
}

#[tokio::test]
async fn get_guiding_stats_failure_carries_the_guiders_error() {
    let handler = handler_with_guider(
        |mock| {
            mock.expect_guiding_stats().returning(|| Err(guider_down()));
        },
        GuiderDefaults::default(),
    );
    assert_tool_error(
        handler
            .get_guiding_stats(Parameters(GetGuidingStatsParams {}))
            .await,
        "get_guiding_stats: service unreachable: connection refused",
    );
}

#[tokio::test]
async fn every_guider_tool_reports_not_configured_without_a_guider_block() {
    // No `with_guider` call ⇒ each of the six tools errors cleanly.
    let handler = test_handler(empty_registry());
    assert_tool_error(
        handler
            .start_guiding_inner(start_params_empty(), &Cancel::never())
            .await,
        "start_guiding: guider not configured",
    );
    assert_tool_error(
        handler
            .stop_guiding(Parameters(StopGuidingParams { lease_id: None }))
            .await,
        "stop_guiding: guider not configured",
    );
    assert_tool_error(
        handler
            .dither_inner(
                DitherParams {
                    pixels: Some(5.0),
                    ..dither_params_empty()
                },
                &Cancel::never(),
            )
            .await,
        "dither: guider not configured",
    );
    assert_tool_error(
        handler
            .pause_guiding(Parameters(PauseGuidingParams {
                full: None,
                lease_id: None,
            }))
            .await,
        "pause_guiding: guider not configured",
    );
    assert_tool_error(
        handler
            .resume_guiding_inner(ResumeGuidingParams { lease_id: None }, &Cancel::never())
            .await,
        "resume_guiding: guider not configured",
    );
    assert_tool_error(
        handler
            .get_guiding_stats(Parameters(GetGuidingStatsParams {}))
            .await,
        "get_guiding_stats: guider not configured",
    );
}

/// The on-disk reverse-lookup key is derived from the UUID's `time_low`
/// field (`naming_template::uuid8_of`, which `capture` mints the suffix
/// with and the disk fallback looks for), and rp.md § Document Resolution
/// names it as the document id's first eight characters. The two must
/// agree, or a frame named for one is not found by the other.
#[test]
fn test_uuid8_disk_key_matches_the_document_id_prefix() {
    for _ in 0..1_000 {
        let uuid = uuid::Uuid::new_v4();
        let written = format!("{:08x}", uuid.as_fields().0);
        let read_back = uuid.to_string();
        let read_back = read_back.get(..8).unwrap();
        assert_eq!(written, read_back, "uuid8 mismatch for {uuid}");
    }
}

// -----------------------------------------------------------------------
// Cancellation (rp.md § Safety → In-Flight Tool Calls): every blocking
// helper races its poll loop against the call's `Cancel`, stops within
// one tick, issues its stop-class counterpart where one exists, and
// answers `cancelled: <reason>`. `start_paused` auto-advances virtual
// time, so the cancel lands at exactly `CANCEL_AT` and the helper's
// return time measures its reaction.
// -----------------------------------------------------------------------

/// When the scripted cancellation fires, in virtual time.
const CANCEL_AT: Duration = Duration::from_secs(1);

/// The poll tick every helper sleeps between device reads.
const POLL_TICK: Duration = Duration::from_millis(100);

/// Cancel `cancel` with `reason` after [`CANCEL_AT`] of virtual time.
fn cancel_later(cancel: &Cancel, reason: super::inflight::CancelReason) {
    let cancel = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(CANCEL_AT).await;
        cancel.cancel(reason);
    });
}

fn calls(counter: &std::sync::atomic::AtomicU32) -> u32 {
    counter.load(std::sync::atomic::Ordering::SeqCst)
}

#[tokio::test(start_paused = true)]
async fn do_slew_blocking_cancelled_aborts_the_slew_within_one_tick() {
    let mount = Arc::new(MockTelescope {
        stuck_slewing: true,
        ..Default::default()
    });
    let handler = test_handler(mount_registry(mount.clone(), None));
    let cancel = Cancel::never();
    cancel_later(&cancel, super::inflight::CancelReason::Safety);
    let started = tokio::time::Instant::now();

    let err = handler
        .do_slew_blocking(0.0, 0.0, Duration::ZERO, None, &cancel)
        .await
        .expect_err("a cancelled slew must fail");

    assert_eq!(err, "cancelled: safety");
    assert_eq!(
        calls(&mount.abort_slew_calls),
        1,
        "the slew must be aborted"
    );
    assert!(
        started.elapsed() <= CANCEL_AT + POLL_TICK,
        "the loop kept polling after the cancel: {:?}",
        started.elapsed()
    );
}

#[tokio::test(start_paused = true)]
async fn do_slew_blocking_cancelled_during_settle_returns_without_aborting() {
    // The mount reports idle at once; the 30 s settle is where the
    // cancel lands. Nothing is moving, so nothing is aborted.
    let mount = Arc::new(MockTelescope::default());
    let handler = test_handler(mount_registry(mount.clone(), None));
    let cancel = Cancel::never();
    cancel_later(&cancel, super::inflight::CancelReason::Safety);

    let err = handler
        .do_slew_blocking(0.0, 0.0, Duration::from_secs(30), None, &cancel)
        .await
        .expect_err("a slew cancelled mid-settle must fail");

    assert_eq!(err, "cancelled: safety");
    assert_eq!(calls(&mount.abort_slew_calls), 0);
}

#[tokio::test(start_paused = true)]
async fn do_park_blocking_cancelled_stops_waiting_without_aborting() {
    let mount = Arc::new(MockTelescope {
        at_park_false_count: u32::MAX,
        ..Default::default()
    });
    let handler = test_handler(mount_registry(mount.clone(), None));
    let cancel = Cancel::never();
    cancel_later(&cancel, super::inflight::CancelReason::ClientDisconnected);
    let started = tokio::time::Instant::now();

    let err = handler
        .do_park_blocking(None, &cancel)
        .await
        .expect_err("a cancelled park wait must fail");

    assert_eq!(err, "cancelled: client disconnected");
    assert_eq!(
        calls(&mount.abort_slew_calls),
        0,
        "a park is never aborted on cancellation"
    );
    assert!(started.elapsed() <= CANCEL_AT + POLL_TICK);
}

#[tokio::test(start_paused = true)]
async fn poll_slewing_until_idle_cancelled_reports_cancelled_to_the_caller() {
    let mount = MockTelescope {
        stuck_slewing: true,
        ..Default::default()
    };
    let cancel = Cancel::never();
    cancel_later(&cancel, super::inflight::CancelReason::Safety);

    let err =
        super::internals::poll_slewing_until_idle(&mount, Duration::from_mins(5), None, &cancel)
            .await
            .expect_err("a cancelled poll must fail");

    assert!(
        matches!(err, super::internals::PollIdleError::Cancelled),
        "the abort decision belongs to the caller, not the poll"
    );
    assert_eq!(calls(&mount.abort_slew_calls), 0);
}

#[tokio::test(start_paused = true)]
async fn do_capture_cancelled_aborts_the_exposure_within_one_tick() {
    let cam = Arc::new(MockCamera {
        never_ready: true,
        ..Default::default()
    });
    let tmp = tempfile::tempdir().expect("temp dir");
    let mut handler = test_handler(camera_registry(cam.clone()));
    handler.session_config = SessionConfig {
        data_directory: tmp.path().to_string_lossy().to_string(),
    };
    let cancel = Cancel::never();
    cancel_later(&cancel, super::inflight::CancelReason::ClientDisconnected);
    let started = tokio::time::Instant::now();

    let err = handler
        .do_capture(
            CaptureRequest {
                gain: None,
                offset: None,
                readout_mode: None,
                camera_id: "cam",
                duration: Duration::from_secs(10),
                binning: rp_vocabulary::Binning { x: 1, y: 1 },
                target: None,
                frame_type: None,
                light_source: None,
                lease_id: None,
            },
            None,
            &cancel,
        )
        .await
        .expect_err("a cancelled capture must fail");

    assert_eq!(err, "cancelled: client disconnected");
    assert_eq!(
        calls(&cam.abort_exposure_calls),
        1,
        "the exposure must be aborted"
    );
    assert!(started.elapsed() <= CANCEL_AT + POLL_TICK);
}

#[tokio::test(start_paused = true)]
async fn do_move_focuser_blocking_cancelled_halts_the_focuser_within_one_tick() {
    let foc = Arc::new(MockFocuser {
        stuck_moving: true,
        ..Default::default()
    });
    let handler = test_handler(focuser_registry(foc.clone(), None, None));
    let cancel = Cancel::never();
    cancel_later(&cancel, super::inflight::CancelReason::Safety);
    let started = tokio::time::Instant::now();

    let err = handler
        .do_move_focuser_under("foc", 1000, None, None, &cancel)
        .await
        .expect_err("a cancelled focuser move must fail");

    assert_eq!(err, "cancelled: safety");
    assert_eq!(calls(&foc.halt_calls), 1, "the move must be halted");
    assert!(started.elapsed() <= CANCEL_AT + POLL_TICK);
}

/// A handle that is already cancelled when the helper starts must
/// return before touching the device: no `Move` is commanded and there
/// is nothing to halt.
#[tokio::test]
async fn do_move_focuser_blocking_with_a_cancelled_handle_never_moves() {
    let foc = Arc::new(MockFocuser::default());
    let handler = test_handler(focuser_registry(foc.clone(), None, None));
    let cancel = Cancel::never();
    cancel.cancel(super::inflight::CancelReason::Safety);

    let err = handler
        .do_move_focuser_under("foc", 1000, None, None, &cancel)
        .await
        .expect_err("an already-cancelled focuser move must fail");

    assert_eq!(err, "cancelled: safety");
    assert!(foc.move_targets.lock().unwrap().is_empty());
    assert_eq!(calls(&foc.halt_calls), 0);
}

/// A cancellation that lands as the overshoot leg settles must not
/// command the return leg: the loop checks the handle before every
/// `Move`, so only the first leg was ever issued and nothing is halted.
#[tokio::test]
async fn do_move_focuser_blocking_cancelled_between_legs_commands_no_second_leg() {
    use crate::config::focuser::BacklashApproach;
    let cancel = Cancel::never();
    let foc = Arc::new(MockFocuser {
        position_value: 1000,
        cancel_on_settle: std::sync::Mutex::new(Some(cancel.clone())),
        ..Default::default()
    });
    let handler = test_handler(focuser_registry_with_backlash(
        foc.clone(),
        None,
        None,
        Some(backlash(BacklashApproach::Out, 100)),
    ));

    let err = handler
        .do_move_focuser_under("foc", 500, None, None, &cancel)
        .await
        .expect_err("a move cancelled between its legs must fail");

    assert_eq!(err, "cancelled: safety");
    assert_eq!(*foc.move_targets.lock().unwrap(), vec![400]);
    assert_eq!(calls(&foc.halt_calls), 0);
}

/// A move cancelled between its legs leaves the focuser idle at the
/// overshoot, and its `move_focuser_failed` says so.
#[tokio::test]
async fn a_move_cancelled_between_its_legs_reports_the_overshoot_as_where_it_stands() {
    use crate::config::focuser::BacklashApproach;
    let cancel = Cancel::never();
    let foc = Arc::new(MockFocuser {
        position_value: 1000,
        cancel_on_settle: std::sync::Mutex::new(Some(cancel.clone())),
        ..Default::default()
    });
    let handler = test_handler(focuser_registry_with_backlash(
        foc.clone(),
        None,
        None,
        Some(backlash(BacklashApproach::Out, 100)),
    ));
    let mut rx = handler.event_bus.subscribe();

    handler
        .do_move_focuser_under("foc", 500, None, None, &cancel)
        .await
        .expect_err("a move cancelled between its legs must fail");

    let started = next_event(&mut rx).await;
    let failed = next_event(&mut rx).await;
    assert_eq!(failed.event, "move_focuser_failed");
    assert_end_mirrors_start(&started, &failed);
    assert_eq!(failed.payload["error"], "cancelled: safety");
    assert_eq!(failed.payload["position"], 400);
}

/// The put-back queued behind a cancelled move is not commanded while
/// the halted focuser still reads moving: a ZWO EAF answers a `Move`
/// sent then without an error and never makes it.
#[tokio::test(start_paused = true)]
async fn a_move_queued_behind_a_cancelled_one_is_commanded_once_the_focuser_stops() {
    let foc = Arc::new(MockFocuser {
        stuck_moving: true,
        ..Default::default()
    });
    let handler = test_handler(focuser_registry(foc.clone(), None, None));
    let cancel = Cancel::never();
    cancel_later(&cancel, super::inflight::CancelReason::ClientDisconnected);
    let err = handler
        .do_move_focuser_under("foc", 1000, None, None, &cancel)
        .await
        .expect_err("a cancelled focuser move must fail");
    assert_eq!(err, "cancelled: client disconnected");

    let put_back = {
        let handler = handler.clone();
        tokio::spawn(async move {
            handler
                .do_move_focuser_under("foc", 500, None, None, &Cancel::never())
                .await
        })
    };
    // Inside the move's 5 s ceiling, which ends about 4 s from here.
    for _ in 0..30 {
        assert_eq!(
            *foc.move_targets.lock().unwrap(),
            vec![1000],
            "the put-back was commanded while the halted focuser still read moving"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    foc.idle_now
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let outcome = tokio::time::timeout(Duration::from_secs(10), put_back)
        .await
        .expect("the put-back stayed queued after the focuser stopped")
        .unwrap()
        .unwrap();
    assert_eq!(outcome.position, 500);
    assert_eq!(*foc.move_targets.lock().unwrap(), vec![1000, 500]);
}

/// A cancelled move's `move_focuser_failed` waits for the focuser to
/// stop, and carries where it came to rest.
#[tokio::test(start_paused = true)]
async fn a_cancelled_moves_failed_event_follows_the_stop_and_carries_where_it_came_to_rest() {
    let foc = Arc::new(MockFocuser {
        stuck_moving: true,
        hold_position: true,
        position_value: 250,
        ..Default::default()
    });
    let handler = test_handler(focuser_registry(foc.clone(), None, None));
    let mut rx = handler.event_bus.subscribe();
    let cancel = Cancel::never();
    cancel_later(&cancel, super::inflight::CancelReason::Safety);
    handler
        .do_move_focuser_under("foc", 1000, None, None, &cancel)
        .await
        .expect_err("a cancelled focuser move must fail");

    let started = next_event(&mut rx).await;
    assert_eq!(started.event, "move_focuser_started");
    assert!(
        tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .is_err(),
        "move_focuser_failed was emitted while the halted focuser still read moving"
    );

    foc.idle_now
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let failed = next_event(&mut rx).await;
    assert_eq!(failed.event, "move_focuser_failed");
    assert_end_mirrors_start(&started, &failed);
    assert_eq!(failed.payload["error"], "cancelled: safety");
    assert_eq!(failed.payload["position"], 250);
    assert_no_more_events(&mut rx).await;
}

/// A focuser that never reads idle after its `Halt` keeps the slot
/// only until the move's ceiling, and the event then names no rest
/// position.
#[tokio::test(start_paused = true)]
async fn a_cancelled_move_whose_focuser_never_stops_gives_its_slot_back_at_the_ceiling() {
    let foc = Arc::new(MockFocuser {
        stuck_moving: true,
        ..Default::default()
    });
    let handler = test_handler(focuser_registry(foc.clone(), None, None));
    let mut rx = handler.event_bus.subscribe();
    let cancel = Cancel::never();
    cancel_later(&cancel, super::inflight::CancelReason::Safety);
    handler
        .do_move_focuser_under("foc", 5000, None, None, &cancel)
        .await
        .expect_err("a cancelled focuser move must fail");

    // 5000 steps at the default 500 steps/s is 10 s, 20 s with the
    // headroom, from the leg's start about CANCEL_AT ago: later than the
    // 5 s grace from now.
    let entry = handler.equipment.find_focuser("foc").unwrap();
    let before = tokio::time::timeout(
        Duration::from_millis(18_500),
        entry.slot.take("focuser", "foc"),
    );
    assert!(
        before.await.is_err(),
        "the slot went back before the move's ceiling"
    );
    tokio::time::timeout(Duration::from_secs(1), entry.slot.take("focuser", "foc"))
        .await
        .expect("the slot stayed held past the move's ceiling");

    let _started = next_event(&mut rx).await;
    let failed = next_event(&mut rx).await;
    assert_eq!(failed.event, "move_focuser_failed");
    assert_eq!(failed.payload["position"], serde_json::Value::Null);
}

/// A focuser still moving at its leg's deadline is halted, and the
/// move keeps its slot until the focuser reads idle; the event then
/// carries where it came to rest.
#[tokio::test(start_paused = true)]
async fn a_focuser_still_moving_at_its_deadline_is_halted_and_kept_until_it_stops() {
    let foc = Arc::new(MockFocuser {
        stuck_moving: true,
        hold_position: true,
        position_value: 250,
        ..Default::default()
    });
    let handler = test_handler(focuser_registry(foc.clone(), None, None));
    let mut rx = handler.event_bus.subscribe();

    let err = handler
        .do_move_focuser_under("foc", 1000, None, None, &Cancel::never())
        .await
        .expect_err("a move still moving at its deadline must fail");
    assert_eq!(err, "timeout waiting for focuser to settle");
    assert_eq!(calls(&foc.halt_calls), 1, "the move must be halted");

    // The 5 s deadline has passed, so the 5 s grace from now bounds it.
    let entry = handler.equipment.find_focuser("foc").unwrap();
    let early = tokio::time::timeout(Duration::from_secs(4), entry.slot.take("focuser", "foc"));
    assert!(
        early.await.is_err(),
        "the slot went back while the halted focuser still read moving"
    );
    foc.idle_now
        .store(true, std::sync::atomic::Ordering::SeqCst);
    tokio::time::timeout(
        Duration::from_millis(500),
        entry.slot.take("focuser", "foc"),
    )
    .await
    .expect("the slot stayed held after the focuser stopped");

    let started = next_event(&mut rx).await;
    let failed = next_event(&mut rx).await;
    assert_eq!(failed.event, "move_focuser_failed");
    assert_end_mirrors_start(&started, &failed);
    assert_eq!(
        failed.payload["error"],
        "timeout waiting for focuser to settle"
    );
    assert_eq!(failed.payload["position"], 250);
}

/// A move whose `IsMoving` read fails may have left the focuser moving:
/// it halts nothing, and keeps the slot until its bound.
#[tokio::test(start_paused = true)]
async fn a_focuser_move_whose_is_moving_read_fails_keeps_its_slot_until_its_bound() {
    let foc = Arc::new(MockFocuser {
        fail_is_moving: true,
        ..Default::default()
    });
    let handler = test_handler(focuser_registry(foc.clone(), None, None));
    let mut rx = handler.event_bus.subscribe();

    let err = handler
        .do_move_focuser_under("foc", 1000, None, None, &Cancel::never())
        .await
        .expect_err("a move whose IsMoving read fails must fail");
    assert!(
        err.contains("error polling focuser is_moving"),
        "got: {err}"
    );
    assert_eq!(calls(&foc.halt_calls), 0);

    // The first read fails one poll tick in, so the 5 s grace from then
    // outlasts the move's 5 s ceiling by that tick.
    let entry = handler.equipment.find_focuser("foc").unwrap();
    let before = tokio::time::timeout(
        Duration::from_millis(4500),
        entry.slot.take("focuser", "foc"),
    );
    assert!(before.await.is_err(), "the slot went back before its bound");
    tokio::time::timeout(Duration::from_secs(1), entry.slot.take("focuser", "foc"))
        .await
        .expect("the slot stayed held past its bound");

    let _started = next_event(&mut rx).await;
    let failed = next_event(&mut rx).await;
    assert_eq!(failed.event, "move_focuser_failed");
    assert_eq!(failed.payload["position"], serde_json::Value::Null);
}

/// The rotation queued behind a cancelled one is not commanded while
/// the halted rotator still reads moving.
#[tokio::test(start_paused = true)]
async fn a_rotation_queued_behind_a_cancelled_one_is_commanded_once_the_rotator_stops() {
    let rot = Arc::new(MockRotator {
        moving: true,
        ..Default::default()
    });
    let handler = test_handler(rotator_registry(rot.clone()));
    let cancel = Cancel::never();
    cancel_later(&cancel, super::inflight::CancelReason::ClientDisconnected);
    let result = handler
        .move_rotator_inner(move_rot_params(90.0), &cancel)
        .await;
    assert_tool_error(result, "cancelled: client disconnected");
    assert_eq!(calls(&rot.halt_calls), 1, "the rotation must be halted");

    let queued = {
        let handler = handler.clone();
        tokio::spawn(async move {
            handler
                .move_rotator_inner(move_rot_params(180.0), &Cancel::never())
                .await
        })
    };
    for _ in 0..30 {
        assert_eq!(
            *rot.position_value.lock().unwrap(),
            90.0,
            "the queued rotation was commanded while the halted rotator still read moving"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    rot.idle_now
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let result = tokio::time::timeout(Duration::from_secs(10), queued)
        .await
        .expect("the queued rotation stayed queued after the rotator stopped")
        .unwrap();
    assert_eq!(ok_json(result)["angle"], 180.0);
}

/// A cancelled rotation's `move_rotator_failed` waits for the rotator
/// to stop, and carries the angles it came to rest at.
#[tokio::test(start_paused = true)]
async fn a_cancelled_rotations_failed_event_follows_the_stop_and_carries_its_angles() {
    let rot = Arc::new(MockRotator {
        moving: true,
        ..Default::default()
    });
    let handler = test_handler(rotator_registry(rot.clone()));
    let mut rx = handler.event_bus.subscribe();
    let cancel = Cancel::never();
    cancel_later(&cancel, super::inflight::CancelReason::Safety);
    let result = handler
        .move_rotator_inner(move_rot_params(90.0), &cancel)
        .await;
    assert_tool_error(result, "cancelled: safety");

    let started = next_event(&mut rx).await;
    assert_eq!(started.event, "move_rotator_started");
    assert!(
        tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .is_err(),
        "move_rotator_failed was emitted while the halted rotator still read moving"
    );

    rot.idle_now
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let failed = next_event(&mut rx).await;
    assert_eq!(failed.event, "move_rotator_failed");
    assert_end_mirrors_start(&started, &failed);
    assert_eq!(failed.payload["error"], "cancelled: safety");
    assert_eq!(failed.payload["angle"], 90.0);
    assert_eq!(failed.payload["mechanical_angle"], 90.0);
    assert_no_more_events(&mut rx).await;
}

/// A rotator still moving at the 120 s ceiling is halted, and the move
/// keeps the slot until the rotator reads idle.
#[tokio::test(start_paused = true)]
async fn a_rotator_still_moving_at_its_ceiling_is_halted_and_kept_until_it_stops() {
    let rot = Arc::new(MockRotator {
        moving: true,
        ..Default::default()
    });
    let handler = test_handler(rotator_registry(rot.clone()));
    let result = handler
        .move_rotator_inner(move_rot_params(90.0), &Cancel::never())
        .await;
    assert_tool_error(result, "timeout waiting for rotator to settle");
    assert_eq!(calls(&rot.halt_calls), 1, "the rotation must be halted");

    let entry = handler.equipment.find_rotator("rot").unwrap();
    let early = tokio::time::timeout(Duration::from_secs(4), entry.slot.take("rotator", "rot"));
    assert!(
        early.await.is_err(),
        "the slot went back while the halted rotator still read moving"
    );
    rot.idle_now
        .store(true, std::sync::atomic::Ordering::SeqCst);
    tokio::time::timeout(
        Duration::from_millis(500),
        entry.slot.take("rotator", "rot"),
    )
    .await
    .expect("the slot stayed held after the rotator stopped");
}

/// A rotation whose `IsMoving` read fails may have left the rotator
/// moving: it halts nothing, keeps the slot until the 120 s ceiling, and
/// the event then names no angles.
#[tokio::test(start_paused = true)]
async fn a_rotation_whose_is_moving_read_fails_keeps_its_slot_until_the_ceiling() {
    let rot = Arc::new(MockRotator {
        fail_is_moving: true,
        ..Default::default()
    });
    let handler = test_handler(rotator_registry(rot.clone()));
    let mut rx = handler.event_bus.subscribe();
    let result = handler
        .move_rotator_inner(move_rot_params(90.0), &Cancel::never())
        .await;
    assert_tool_error(result, "error polling rotator is_moving");
    assert_eq!(calls(&rot.halt_calls), 0);

    let entry = handler.equipment.find_rotator("rot").unwrap();
    let before = tokio::time::timeout(Duration::from_secs(118), entry.slot.take("rotator", "rot"));
    assert!(
        before.await.is_err(),
        "the slot went back before the ceiling"
    );
    tokio::time::timeout(Duration::from_secs(3), entry.slot.take("rotator", "rot"))
        .await
        .expect("the slot stayed held past the ceiling");

    let _started = next_event(&mut rx).await;
    let failed = next_event(&mut rx).await;
    assert_eq!(failed.event, "move_rotator_failed");
    assert_eq!(failed.payload["angle"], serde_json::Value::Null);
    assert_eq!(failed.payload["mechanical_angle"], serde_json::Value::Null);
}

/// A handle that is already cancelled when the helper starts must
/// return before touching the device: the slew never begins.
#[tokio::test]
async fn do_slew_blocking_with_a_cancelled_handle_never_slews() {
    let mount = Arc::new(MockTelescope::default());
    let handler = test_handler(mount_registry(mount.clone(), None));
    let cancel = Cancel::never();
    cancel.cancel(super::inflight::CancelReason::Safety);

    let err = handler
        .do_slew_blocking(0.0, 0.0, Duration::ZERO, None, &cancel)
        .await
        .expect_err("an already-cancelled slew must fail");

    assert_eq!(err, "cancelled: safety");
    assert_eq!(calls(&mount.abort_slew_calls), 0, "nothing was moving");
}

/// `unpark` is gated: a handle already cancelled when the body runs must
/// leave `AtPark` untouched and report the cancellation on the event
/// stream, so the enforcer's own park is never raced by a late unpark.
#[tokio::test]
async fn unpark_inner_with_a_cancelled_handle_never_unparks() {
    let mount = Arc::new(MockTelescope {
        at_park_value: true,
        ..Default::default()
    });
    let handler = test_handler(mount_registry(mount.clone(), None));
    let mut rx = handler.event_bus.subscribe();
    let cancel = Cancel::never();
    cancel.cancel(super::inflight::CancelReason::Safety);

    let result = handler
        .unpark_inner(UnparkParams { lease_id: None }, &cancel)
        .await;

    assert_tool_error(result, "cancelled: safety");
    assert_eq!(
        calls(&mount.unpark_calls),
        0,
        "the driver must not be asked to unpark"
    );
    let started = next_event(&mut rx).await;
    let failed = next_event(&mut rx).await;
    assert_no_more_events(&mut rx).await;
    assert_eq!(started.event, "unpark_started");
    assert_eq!(failed.event, "unpark_failed");
    assert_eq!(failed.payload["error"].as_str(), Some("cancelled: safety"));
    assert_end_mirrors_start(&started, &failed);
}

/// A cancel landing while `unpark` waits for the mount to read unparked
/// ends the wait at once with the cancellation; the driver's unpark has
/// been made.
#[tokio::test(start_paused = true)]
async fn unpark_cancelled_during_its_at_park_wait_ends_the_wait() {
    let mount = Arc::new(MockTelescope {
        at_park_value: true,
        ..Default::default()
    });
    let handler = test_handler(mount_registry(mount.clone(), None));
    let mut rx = handler.event_bus.subscribe();
    let cancel = Cancel::never();
    let started_at = tokio::time::Instant::now();

    let (result, ()) = tokio::join!(
        handler.unpark_inner(UnparkParams { lease_id: None }, &cancel),
        async {
            tokio::time::sleep(Duration::from_millis(1050)).await;
            cancel.cancel(super::inflight::CancelReason::Safety);
        }
    );

    assert_tool_error(result, "cancelled: safety");
    assert_eq!(started_at.elapsed(), Duration::from_millis(1050));
    assert_eq!(calls(&mount.unpark_calls), 1);
    let started = next_event(&mut rx).await;
    let failed = next_event(&mut rx).await;
    assert_no_more_events(&mut rx).await;
    assert_eq!(started.event, "unpark_started");
    assert_eq!(failed.event, "unpark_failed");
    assert_eq!(failed.payload["error"].as_str(), Some("cancelled: safety"));
}

/// A cancel landing while an `AtPark` read of the wait is in flight ends
/// the call at once, without waiting the read out.
#[tokio::test(start_paused = true)]
async fn unpark_cancelled_during_an_at_park_read_ends_the_wait() {
    let mount = Arc::new(MockTelescope {
        at_park_hangs: true,
        ..Default::default()
    });
    let handler = test_handler(mount_registry(mount.clone(), None));
    let cancel = Cancel::never();
    let started_at = tokio::time::Instant::now();

    let (result, ()) = tokio::join!(
        handler.unpark_inner(UnparkParams { lease_id: None }, &cancel),
        async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            cancel.cancel(super::inflight::CancelReason::Safety);
        }
    );

    assert_tool_error(result, "cancelled: safety");
    assert_eq!(started_at.elapsed(), Duration::from_secs(1));
    assert_eq!(calls(&mount.unpark_calls), 1);
}

/// `set_tracking` is gated: a handle already cancelled when the body runs
/// must leave the tracking drive untouched.
#[tokio::test]
async fn set_tracking_inner_with_a_cancelled_handle_never_touches_the_drive() {
    let mount = Arc::new(MockTelescope::default());
    let handler = test_handler(mount_registry(mount.clone(), None));
    let cancel = Cancel::never();
    cancel.cancel(super::inflight::CancelReason::ClientDisconnected);

    let result = handler
        .set_tracking_inner(
            SetTrackingParams {
                enabled: true,
                lease_id: None,
            },
            &cancel,
        )
        .await;

    assert_tool_error(result, "cancelled: client disconnected");
    assert_eq!(
        calls(&mount.set_tracking_calls),
        0,
        "the driver must not be asked to change tracking"
    );
}

// -----------------------------------------------------------------------
// Dither cancellation (rp.md § Mount Motion Gate + § In-Flight Tool
// Calls): a call cancelled while queued never reaches the guider; a
// call cancelled mid-settle answers at once and sends the guider's
// dither abort, but its motion permit stays held until the guider has
// answered the dither request, bounded by the tail cap.
// -----------------------------------------------------------------------

/// A guider whose `dither` blocks until [`ReleasableDitherGuider::release`]
/// is called — stands in for a guider still pulsing the mount towards
/// the new lock position after rp stopped waiting. Its `abort_dither`
/// only counts the call, so a test decides when the dither answers.
#[derive(Default)]
struct ReleasableDitherGuider {
    release: tokio::sync::Notify,
    dither_calls: std::sync::atomic::AtomicU32,
    abort_calls: std::sync::atomic::AtomicU32,
}

impl ReleasableDitherGuider {
    fn release(&self) {
        self.release.notify_one();
    }
}

#[async_trait::async_trait]
impl rp_guider::GuiderClient for ReleasableDitherGuider {
    async fn start_guiding(
        &self,
        _request: rp_guider::StartGuidingRequest,
    ) -> Result<SettledOutcome, GuiderError> {
        panic!("not exercised by these tests")
    }

    async fn stop_guiding(&self) -> Result<rp_guider::GuiderState, GuiderError> {
        panic!("not exercised by these tests")
    }

    async fn pause_guiding(&self, _full: bool) -> Result<rp_guider::GuiderState, GuiderError> {
        panic!("not exercised by these tests")
    }

    async fn resume_guiding(&self) -> Result<rp_guider::GuiderState, GuiderError> {
        panic!("not exercised by these tests")
    }

    async fn dither(
        &self,
        _request: rp_guider::DitherRequest,
    ) -> Result<SettledOutcome, GuiderError> {
        self.dither_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.release.notified().await;
        Ok(settled_outcome())
    }

    async fn abort_dither(&self) -> Result<bool, GuiderError> {
        self.abort_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(true)
    }

    async fn guiding_stats(&self) -> Result<rp_guider::GuidingStats, GuiderError> {
        panic!("not exercised by these tests")
    }

    async fn guiding_metrics(&self) -> Result<rp_guider::GuidingMetrics, GuiderError> {
        panic!("not exercised by these tests")
    }

    async fn devices(&self) -> Result<rp_guider::GuiderDevices, GuiderError> {
        panic!("not exercised by these tests")
    }

    async fn clear_calibration(&self) -> Result<rp_guider::GuiderState, GuiderError> {
        panic!("not exercised by these tests")
    }

    async fn reselect_star(&self) -> Result<rp_guider::GuiderState, GuiderError> {
        panic!("not exercised by these tests")
    }
}

fn handler_with_releasable_guider() -> (McpHandler, Arc<ReleasableDitherGuider>) {
    let guider = Arc::new(ReleasableDitherGuider::default());
    let client: Arc<dyn rp_guider::GuiderClient> = guider.clone();
    let handler =
        test_handler(empty_registry()).with_guider(Some(client), GuiderDefaults::default());
    (handler, guider)
}

#[tokio::test(start_paused = true)]
async fn dither_cancelled_while_queued_on_the_gate_returns_without_an_rpc() {
    let handler = handler_with_guider(
        |mock| {
            mock.expect_dither().times(0);
        },
        GuiderDefaults::default(),
    );
    let mut rx = handler.event_bus.subscribe();
    let shared = handler.motion_gate.shared().await;
    let cancel = Cancel::never();

    let dither = {
        let handler = handler.clone();
        let cancel = cancel.clone();
        tokio::spawn(async move {
            handler
                .dither_inner(
                    DitherParams {
                        pixels: Some(3.0),
                        ..dither_params_empty()
                    },
                    &cancel,
                )
                .await
        })
    };
    let pending = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("expected mount_motion_pending while the shared holder is live")
        .unwrap();
    assert_eq!(pending.event, "mount_motion_pending");

    cancel.cancel(super::inflight::CancelReason::Safety);
    let result = tokio::time::timeout(Duration::from_secs(5), dither)
        .await
        .expect("a dither cancelled while queued must return promptly")
        .unwrap();
    assert_tool_error(result, "cancelled: safety");
    // No `dither_started`, so no `dither_failed` either: nothing began.
    assert_no_more_events(&mut rx).await;
    drop(shared);
}

#[tokio::test(start_paused = true)]
async fn dither_cancelled_mid_settle_keeps_the_gate_exclusive_until_the_guider_settles() {
    let (handler, guider) = handler_with_releasable_guider();
    let mut rx = handler.event_bus.subscribe();
    let cancel = Cancel::never();
    cancel_later(&cancel, super::inflight::CancelReason::ClientDisconnected);
    let started_at = tokio::time::Instant::now();

    let result = handler
        .dither_inner(
            DitherParams {
                pixels: Some(3.0),
                ..dither_params_empty()
            },
            &cancel,
        )
        .await;

    assert_tool_error(result, "cancelled: client disconnected");
    assert!(
        started_at.elapsed() <= CANCEL_AT + POLL_TICK,
        "the body must answer as soon as the cancel lands, not wait for the settle"
    );
    assert_eq!(calls(&guider.dither_calls), 1);
    let started = next_event(&mut rx).await;
    let failed = next_event(&mut rx).await;
    assert_eq!(started.event, "dither_started");
    assert_eq!(failed.event, "dither_failed");
    assert_eq!(
        failed.payload["error"].as_str(),
        Some("cancelled: client disconnected")
    );

    // The guider is still settling: a capture must not get the gate.
    assert!(
        tokio::time::timeout(Duration::from_secs(1), handler.motion_gate.shared())
            .await
            .is_err(),
        "the motion permit must outlive the cancelled body while the guider is still settling"
    );
    assert_eq!(
        calls(&guider.abort_calls),
        1,
        "a cancelled dither sends the guider's dither abort"
    );

    guider.release();
    let _shared = tokio::time::timeout(Duration::from_secs(5), handler.motion_gate.shared())
        .await
        .expect("the permit must release once the guider has answered the dither");
}

#[tokio::test(start_paused = true)]
async fn dither_tail_holder_releases_the_gate_at_the_cap_when_the_guider_never_settles() {
    let (handler, _guider) = handler_with_releasable_guider();
    let cancel = Cancel::never();
    cancel_later(&cancel, super::inflight::CancelReason::Safety);
    let settle_timeout = Duration::from_secs(5);

    let result = handler
        .dither_inner(
            DitherParams {
                pixels: Some(3.0),
                settle_timeout: Some(settle_timeout),
                ..dither_params_empty()
            },
            &cancel,
        )
        .await;
    assert_tool_error(result, "cancelled: safety");

    // Held past the settle timeout itself (the guider's answer gets
    // a margin past it)...
    assert!(
        tokio::time::timeout(settle_timeout, handler.motion_gate.shared())
            .await
            .is_err(),
        "the permit must be held through the settle timeout"
    );
    // ...but never past the cap: a wedged guider must not wedge the gate.
    let _shared = tokio::time::timeout(Duration::from_secs(60), handler.motion_gate.shared())
        .await
        .expect("the tail holder must release the permit at its cap");
}

// -----------------------------------------------------------------------
// get_next_target's filter-batching tie-break reads the wheel (rp.md
// § Decision Logic bullet 4). The ranking itself is decision.rs's; these
// pin the wheel resolution (train's sole wheel / the rig's only wheel)
// and the neutral outcomes (failed read, moving, ambiguous train).
// -----------------------------------------------------------------------

/// Two always-visible targets at the same coordinates with untouched
/// goals — an exact tie all the way down to bullet 4, where store order
/// ("alpha-lum" before "beta-red") decides unless the wheel says
/// otherwise — behind the test registry's wheel `fw` (`Lum` at 0, `Red`
/// at 1) and the `wheel_trains()` model, whose `main` train holds that
/// wheel alone and whose `two-wheels` train holds two.
async fn handler_with_tied_targets_and_wheel(
    fw: MockFilterWheel,
) -> (McpHandler, tempfile::TempDir) {
    use rp_targets::TargetStore;
    let dir = tempfile::tempdir().unwrap();
    let store = rp_targets::RedbTargetStore::open(dir.path().join("targets.redb"))
        .await
        .unwrap();
    for (name, filter) in [("Alpha Lum", "Lum"), ("Beta Red", "Red")] {
        store
            .upsert_target(test_store_target(
                name,
                0.0,
                0.0,
                Some(-90.0),
                vec![store_goal(filter, 60, 2)],
            ))
            .await
            .unwrap();
    }
    let store: Arc<dyn rp_targets::TargetStore> = Arc::new(store);
    let h = McpHandler::new(
        Arc::new(filter_wheel_registry(Arc::new(fw))),
        Arc::new(crate::events::EventBus::from_config(&[], None).unwrap()),
        SessionConfig {
            data_directory: dir.path().to_string_lossy().to_string(),
        },
        ImageCache::new(64, 4, std::path::PathBuf::from("/nonexistent"), 0),
        Some(test_site()),
    )
    .with_trains(wheel_trains())
    .with_target_store(Some(store), crate::config::TargetStoreConfig::default())
    .with_naming_templates(Some(Arc::new(test_naming_templates())));
    (h, dir)
}

async fn recommended(h: &McpHandler, train_id: Option<&str>) -> String {
    let v = ok_json(
        h.get_next_target(Parameters(GetNextTargetParams {
            time: Some(NIGHT_AT_TEST_SITE.to_string()),
            train_id: train_id.map(String::from),
            current_target: None,
            reacquire: false,
            fallback_exposure: None,
        }))
        .await,
    );
    v["target"]["slug"]
        .as_str()
        .unwrap_or_else(|| panic!("no target in {v}"))
        .to_string()
}

#[tokio::test]
async fn get_next_target_prefers_the_filter_in_the_train_wheel() {
    let (h, _dir) = handler_with_tied_targets_and_wheel(MockFilterWheel {
        position: 1,
        ..Default::default()
    })
    .await;
    assert_eq!(
        recommended(&h, Some("main")).await,
        "beta-red",
        "Red is in the wheel, so the Red goal wins the tie"
    );
}

#[tokio::test]
async fn get_next_target_reads_the_only_wheel_when_no_train_is_named() {
    let (h, _dir) = handler_with_tied_targets_and_wheel(MockFilterWheel {
        position: 1,
        ..Default::default()
    })
    .await;
    assert_eq!(recommended(&h, None).await, "beta-red");
}

#[tokio::test]
async fn a_wheel_read_failure_leaves_the_tie_break_neutral() {
    let (h, _dir) = handler_with_tied_targets_and_wheel(MockFilterWheel {
        position: 1,
        fail_position_poll: true,
        ..Default::default()
    })
    .await;
    assert_eq!(
        recommended(&h, Some("main")).await,
        "alpha-lum",
        "an unreadable wheel abstains; store order decides"
    );
}

#[tokio::test]
async fn a_moving_wheel_leaves_the_tie_break_neutral() {
    let (h, _dir) = handler_with_tied_targets_and_wheel(MockFilterWheel {
        position: 1,
        report_moving: true,
        ..Default::default()
    })
    .await;
    assert_eq!(recommended(&h, Some("main")).await, "alpha-lum");
}

#[tokio::test]
async fn a_train_without_a_sole_wheel_leaves_the_tie_break_neutral() {
    let (h, _dir) = handler_with_tied_targets_and_wheel(MockFilterWheel {
        position: 1,
        ..Default::default()
    })
    .await;
    assert_eq!(
        recommended(&h, Some("two-wheels")).await,
        "alpha-lum",
        "an ambiguous train reads no wheel"
    );
}

#[tokio::test]
async fn a_wheelless_rig_leaves_the_tie_break_neutral() {
    let (h, _dir) = handler_with_store_target(test_store_target(
        "Alpha Lum",
        0.0,
        0.0,
        Some(-90.0),
        vec![store_goal("Lum", 60, 2)],
    ))
    .await;
    // No wheel in the roster and no train named: the recommendation
    // still comes, with bullet 4 abstaining.
    assert_eq!(recommended(&h, None).await, "alpha-lum");
}

// -----------------------------------------------------------------------
// get_next_target's meridian hold (rp.md § Decision Logic bullet 5): it
// acts only on a mount that reports a pier side.
// -----------------------------------------------------------------------

/// The hold a planner call takes on a rig whose mount answers
/// `SideOfPier` with `side` (`None`: `NOT_IMPLEMENTED`).
async fn meridian_hold_on(
    side: Option<ascom_alpaca::api::telescope::PierSide>,
) -> Option<crate::planner::decision::MeridianHold> {
    let mount = MockTelescope {
        side_of_pier_value: side,
        ..Default::default()
    };
    test_handler(mount_registry(Arc::new(mount), None))
        .meridian_hold_for_planner()
        .await
}

#[tokio::test]
async fn a_mount_that_reports_a_pier_side_takes_the_configured_meridian_hold() {
    use ascom_alpaca::api::telescope::PierSide;

    let defaults = crate::planner::decision::MeridianHold {
        before: Duration::from_mins(30),
        after: Duration::from_mins(5),
    };
    assert_eq!(meridian_hold_on(Some(PierSide::East)).await, Some(defaults));
    assert_eq!(meridian_hold_on(Some(PierSide::West)).await, Some(defaults));

    let configured = crate::planner::decision::MeridianHold {
        before: Duration::from_mins(45),
        after: Duration::from_mins(2),
    };
    let mount = MockTelescope {
        side_of_pier_value: Some(PierSide::West),
        ..Default::default()
    };
    let h =
        test_handler(mount_registry(Arc::new(mount), None)).with_planner_meridian_hold(configured);
    assert_eq!(h.meridian_hold_for_planner().await, Some(configured));
}

#[tokio::test]
async fn a_mount_that_reports_no_pier_side_takes_no_meridian_hold() {
    use ascom_alpaca::api::telescope::PierSide;

    assert_eq!(meridian_hold_on(Some(PierSide::Unknown)).await, None);
    assert_eq!(
        meridian_hold_on(None).await,
        None,
        "a mount that does not implement SideOfPier"
    );
}

#[tokio::test]
async fn a_rig_without_a_connected_mount_takes_no_meridian_hold() {
    assert_eq!(
        test_handler(empty_registry())
            .meridian_hold_for_planner()
            .await,
        None
    );
    assert_eq!(
        test_handler(disconnected_mount_registry())
            .meridian_hold_for_planner()
            .await,
        None
    );
}

/// What `get_meridian_status` answers as `crossing` with the mount, which
/// reports `side`, pointing `minutes` of hour angle past the meridian.
async fn status_crossing(
    side: Option<ascom_alpaca::api::telescope::PierSide>,
    minutes: f64,
) -> serde_json::Value {
    use rp_ephemeris::Ephemeris;

    let time: jiff::Timestamp = TEST_TIME.parse().unwrap();
    let lst = rp_ephemeris::ErfarsEphemeris::new()
        .sidereal_time(&test_site(), time)
        .lst_hours;
    let mount = MockTelescope {
        side_of_pier_value: side,
        ra_value: (lst - minutes / 60.0).rem_euclid(24.0),
        ..Default::default()
    };
    let mut h = test_handler(mount_registry(Arc::new(mount), None));
    h.site = Some(test_site());
    let status = ok_json(
        h.get_meridian_status(Parameters(GetMeridianStatusParams {
            time: Some(TEST_TIME.into()),
        }))
        .await,
    );
    status["crossing"].clone()
}

#[tokio::test]
async fn the_meridian_status_reads_crossing_while_the_pointing_cannot_be_acquired() {
    use ascom_alpaca::api::telescope::PierSide;

    // The planner's window: 5 minutes ahead of the transit to 5 past it.
    for side in [PierSide::East, PierSide::West] {
        for (minutes, crossing) in [(-6.0, false), (-4.0, true), (4.0, true), (6.0, false)] {
            assert_eq!(
                status_crossing(Some(side), minutes).await,
                crossing,
                "{side:?}, {minutes} min past the meridian"
            );
        }
    }
    assert_eq!(status_crossing(Some(PierSide::Unknown), 0.0).await, false);
    assert_eq!(status_crossing(None, 0.0).await, false);
}

// -----------------------------------------------------------------------
// start_cooldown / start_warmup / get_cooling_status — the tool wrappers
// over the cooling controller (rp.md § Camera Cooling). The controller's own semantics
// are pinned in cooling.rs; these pin the wiring and the result shape.
// -----------------------------------------------------------------------

#[tokio::test]
async fn cooling_tools_report_not_configured_without_a_controller() {
    let h = test_handler(empty_registry());
    assert_tool_error(
        h.start_cooldown(Parameters(
            super::built_in::cooling::StartCooldownParams::default(),
        ))
        .await,
        "camera cooling is not configured",
    );
    assert_tool_error(
        h.start_warmup(Parameters(
            super::built_in::cooling::StartWarmupParams::default(),
        ))
        .await,
        "camera cooling is not configured",
    );
    assert_tool_error(
        h.get_cooling_status(Parameters(cooling_status_of("main-cam")))
            .await,
        "camera cooling is not configured",
    );
}

fn cooling_status_of(camera_id: &str) -> super::built_in::cooling::GetCoolingStatusParams {
    super::built_in::cooling::GetCoolingStatusParams {
        camera_id: Some(camera_id.to_owned()),
        train_id: None,
    }
}

#[tokio::test]
async fn get_cooling_status_answers_for_one_known_camera() {
    use crate::cooling::test_support::{controller_for, stub_router, CoolerSim, Sim};
    let sim: Sim = Arc::new(std::sync::Mutex::new(CoolerSim::new()));
    let stub = crate::equipment::test_support::spawn_stub(stub_router(sim)).await;
    let (cooling, _rx) = controller_for(&stub.url(), &[-10]).await;
    let h = test_handler(empty_registry()).with_cooling(cooling);

    assert_eq!(
        ok_json(
            h.get_cooling_status(Parameters(cooling_status_of("main-cam")))
                .await
        ),
        serde_json::json!({ "camera_id": "main-cam", "state": "off", "setpoint_c": null })
    );
    assert_tool_error(
        h.get_cooling_status(Parameters(cooling_status_of("no-such-cam")))
            .await,
        "camera not found: no-such-cam",
    );
    assert_tool_error(
        h.get_cooling_status(Parameters(
            super::built_in::cooling::GetCoolingStatusParams::default(),
        ))
        .await,
        "get_cooling_status: pass exactly one of camera_id or train_id",
    );
}

#[tokio::test]
async fn cooling_tools_answer_with_the_cameras_they_drive() {
    use crate::cooling::test_support::{controller_for, stub_router, CoolerSim, Sim};
    let sim: Sim = Arc::new(std::sync::Mutex::new(CoolerSim::new()));
    let stub = crate::equipment::test_support::spawn_stub(stub_router(sim.clone())).await;
    let (cooling, _rx) = controller_for(&stub.url(), &[-10]).await;
    let h = test_handler(empty_registry()).with_cooling(cooling.clone());

    let v = ok_json(
        h.start_cooldown(Parameters(
            super::built_in::cooling::StartCooldownParams::default(),
        ))
        .await,
    );
    assert_eq!(v["cameras"], serde_json::json!(["main-cam"]));
    // The pass commands the rung within its first poll; wait for it so
    // the warm-up below has something commanded to ramp from.
    for _ in 0..100 {
        if cooling.rung_for("main-cam").is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(cooling.rung_for("main-cam"), Some(-10));

    let v = ok_json(
        h.start_warmup(Parameters(
            super::built_in::cooling::StartWarmupParams::default(),
        ))
        .await,
    );
    assert_eq!(v["cameras"], serde_json::json!(["main-cam"]));
    assert_eq!(
        cooling.rung_for("main-cam"),
        None,
        "the rung clears at once"
    );
}

// -----------------------------------------------------------------------
// Train lease (rp.md § Train Lease) and the cancelled-capture wind-down
// (rp.md § Capture Tool Details, Concurrency)
// -----------------------------------------------------------------------

/// One train over the fixture focuser "foc" and camera "cam", with the
/// given purpose.
fn lease_trains(purpose: &str) -> crate::equipment::trains::TrainModel {
    let equipment: crate::config::EquipmentConfig = serde_json::from_value(serde_json::json!({
        "cameras": [{"id": "cam", "alpaca_url": "http://localhost:1"}],
        "focusers": [{"id": "foc", "alpaca_url": "http://localhost:1"}],
        "mount": {"alpaca_url": "http://localhost:1", "guiding": {"url": "http://localhost:1"}},
        "optical_trains": [{"id": "main", "purpose": purpose, "devices": ["foc", "cam"]}]
    }))
    .unwrap();
    crate::equipment::trains::TrainModel::try_from_equipment(&equipment).unwrap()
}

/// A handler over `cam` and a mock focuser, in one train of `purpose`.
fn lease_handler(cam: Arc<dyn ascom_alpaca::api::Camera>, purpose: &str) -> McpHandler {
    let mut registry = camera_registry(cam);
    registry.focusers = focuser_registry(Arc::new(MockFocuser::default()), None, None).focusers;
    test_handler(registry).with_trains(lease_trains(purpose))
}

fn lease_params(lease_id: &str) -> super::built_in::train_lease::AcquireTrainLeaseParams {
    super::built_in::train_lease::AcquireTrainLeaseParams {
        lease_id: lease_id.into(),
        train_ids: vec!["main".into()],
        claim_mount: false,
        idle: None,
        holder: None,
    }
}

async fn acquire_with(
    handler: &McpHandler,
    params: super::built_in::train_lease::AcquireTrainLeaseParams,
) -> CallToolResult {
    handler
        .acquire_train_lease_inner(params, &Cancel::never())
        .await
        .unwrap()
}

async fn acquire_lease(handler: &McpHandler, lease_id: &str) -> CallToolResult {
    acquire_with(handler, lease_params(lease_id)).await
}

async fn release_with(
    handler: &McpHandler,
    lease_id: Option<&str>,
    handle: Option<&str>,
) -> Result<CallToolResult, rmcp::ErrorData> {
    handler
        .release_train_lease(Parameters(
            super::built_in::train_lease::ReleaseTrainLeaseParams {
                lease_id: lease_id.map(str::to_string),
                handle: handle.map(str::to_string),
            },
        ))
        .await
}

fn lease_capture(lease_id: Option<&str>) -> CaptureParams {
    CaptureParams {
        gain: None,
        offset: None,
        readout_mode: None,
        binning: None,
        target: None,
        frame_type: None,
        light_source: None,
        camera_id: Some("cam".into()),
        train_id: None,
        duration: Duration::from_millis(100),
        lease_id: lease_id.map(str::to_string),
        answer_at: AnswerAt::default(),
        measure: None,
        solve: false,
    }
}

#[tokio::test]
async fn an_acquire_answers_what_the_lease_holds_and_takes_no_gate_permit() {
    let handler = lease_handler(Arc::new(MockCamera::default()), "imaging");

    let json = ok_text(acquire_lease(&handler, "a").await);
    assert_eq!(json["lease_id"], "a");
    assert!(json["handle"].as_str().unwrap().starts_with("lease-"));
    assert_eq!(json["trains"], serde_json::json!(["main"]));
    assert_eq!(json["devices"], serde_json::json!(["foc", "cam"]));
    assert_eq!(json["cameras"], serde_json::json!(["cam"]));
    assert_eq!(json["mount"], false, "an acquire that claims nothing");
    assert_eq!(json["idle"], "1m");
    assert_eq!(json["holder"], "unnamed");

    tokio::time::timeout(
        Duration::from_millis(100),
        handler.motion_gate.exclusive("slew"),
    )
    .await
    .expect("a lease held the motion gate");
}

#[tokio::test]
async fn an_acquire_that_claims_the_mount_reads_true_and_one_with_no_mount_false() {
    let handler = lease_handler(Arc::new(MockCamera::default()), "imaging");
    let mut params = lease_params("a");
    params.claim_mount = true;
    // The fixture registry has no mount: the claim claims nothing.
    let json = ok_text(acquire_with(&handler, params).await);
    assert_eq!(json["mount"], false);
}

#[tokio::test]
async fn an_acquire_with_an_idle_window_out_of_range_is_refused() {
    let handler = lease_handler(Arc::new(MockCamera::default()), "imaging");
    for idle in [Duration::ZERO, Duration::from_secs(3601)] {
        let mut params = lease_params("a");
        params.idle = Some(idle);
        assert_tool_error(
            Ok(acquire_with(&handler, params).await),
            "acquire_train_lease: idle must be more than 0 s and at most 1h",
        );
    }
}

#[tokio::test]
async fn a_release_names_exactly_one_of_the_id_and_the_handle() {
    let handler = lease_handler(Arc::new(MockCamera::default()), "imaging");
    for (lease_id, handle) in [(None, None), (Some("a"), Some("lease-00000000"))] {
        assert_tool_error(
            release_with(&handler, lease_id, handle).await,
            "release_train_lease: name exactly one of lease_id and handle",
        );
    }
}

#[tokio::test]
async fn a_force_release_by_the_handle_ends_the_lease_and_the_listing_forgets_it() {
    let handler = lease_handler(Arc::new(MockCamera::default()), "imaging");
    let granted = ok_text(acquire_lease(&handler, "a").await);
    let handle = granted["handle"].as_str().unwrap();

    let listed = ok_text(handler.list_train_leases().await.unwrap());
    assert_eq!(listed["leases"][0]["handle"], handle);
    assert!(
        !listed.to_string().contains("\"a\""),
        "the listing names the id"
    );

    let released = ok_text(release_with(&handler, None, Some(handle)).await.unwrap());
    assert_eq!(released["released"], true);
    let listed = ok_text(handler.list_train_leases().await.unwrap());
    assert_eq!(listed["leases"], serde_json::json!([]));
    assert_tool_error(
        handler
            .move_focuser_inner(
                MoveFocuserParams {
                    focuser_id: "foc".into(),
                    position: 1000,
                    lease_id: Some("a".into()),
                },
                None,
                &Cancel::never(),
            )
            .await,
        "move_focuser: lease 'a' is not held: released by an operator, by its handle",
    );
}

#[tokio::test]
async fn a_capture_under_the_lease_runs_and_one_naming_none_is_refused_at_once() {
    let cam = Arc::new(MockCamera::default());
    let handler = lease_handler(cam.clone(), "imaging");
    ok_text(acquire_lease(&handler, "a").await);

    let under = handler
        .capture_inner(lease_capture(Some("a")), None, &Cancel::never())
        .await
        .unwrap();
    ok_text(under);
    let exposures = calls(&cam.start_exposure_calls);

    assert_tool_error(
        handler
            .capture_inner(lease_capture(None), None, &Cancel::never())
            .await,
        "capture: camera 'cam' in train 'main' is held by lease lease-",
    );
    assert_eq!(
        calls(&cam.start_exposure_calls),
        exposures,
        "a refused capture exposed"
    );
}

#[tokio::test(start_paused = true)]
async fn a_capture_under_the_lease_waits_for_mount_motion_as_any_capture() {
    let handler = lease_handler(Arc::new(MockCamera::default()), "imaging");
    ok_text(acquire_lease(&handler, "a").await);
    let exclusive = handler.motion_gate.exclusive("test").await;

    let capture = {
        let handler = handler.clone();
        tokio::spawn(async move {
            handler
                .capture_inner(lease_capture(Some("a")), None, &Cancel::never())
                .await
        })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !capture.is_finished(),
        "a capture under a lease ran under a mount motion"
    );

    drop(exclusive);
    ok_text(capture.await.unwrap().unwrap());
}

#[tokio::test]
async fn a_move_naming_no_lease_is_refused_at_once_naming_the_lease() {
    let handler = lease_handler(Arc::new(MockCamera::default()), "imaging");
    ok_text(acquire_lease(&handler, "a").await);
    let move_to = |lease_id: Option<&str>| MoveFocuserParams {
        focuser_id: "foc".into(),
        position: 1000,
        lease_id: lease_id.map(str::to_string),
    };

    ok_text(
        handler
            .move_focuser_inner(move_to(Some("a")), None, &Cancel::never())
            .await
            .unwrap(),
    );
    assert_tool_error(
        handler
            .move_focuser_inner(move_to(None), None, &Cancel::never())
            .await,
        "move_focuser: focuser 'foc' in train 'main' is held by lease lease-",
    );
}

#[tokio::test]
async fn a_check_of_a_leased_camera_without_the_lease_is_a_tool_error_not_a_verdict() {
    let handler = lease_handler(Arc::new(MockCamera::default()), "imaging");
    ok_text(acquire_lease(&handler, "a").await);

    assert_tool_error(
        handler
            .check_camera_inner(
                CheckCameraParams {
                    camera_id: "cam".into(),
                    duration: None,
                    lease_id: None,
                },
                &Cancel::never(),
            )
            .await,
        "check_camera: camera 'cam' in train 'main' is held by lease lease-",
    );
}

/// A fake guider, idle, whose camera is the fixture camera "cam".
fn lease_guider() -> Arc<crate::test_guider::FakeGuider> {
    let guider = crate::test_guider::FakeGuider::default();
    *guider.devices.lock().unwrap() =
        Some(guider_devices(Some(MOCK_UNIQUE_ID), Some(MOCK_UNIQUE_ID)));
    Arc::new(guider)
}

/// [`lease_handler`] over a guiding train on `cam`, with `guider`
/// configured.
fn guided_handler(
    cam: Arc<dyn ascom_alpaca::api::Camera>,
    guider: &Arc<crate::test_guider::FakeGuider>,
) -> McpHandler {
    let client: Arc<dyn rp_guider::GuiderClient> = guider.clone();
    lease_handler(cam, "guiding").with_guider(Some(client), GuiderDefaults::default())
}

/// [`guided_handler`] over a mock camera.
fn guided_lease_handler(guider: &Arc<crate::test_guider::FakeGuider>) -> McpHandler {
    guided_handler(Arc::new(MockCamera::default()), guider)
}

fn set_guider_stats(guider: &crate::test_guider::FakeGuider, stats: crate::test_guider::Stats) {
    *guider.stats.lock().unwrap() = stats;
}

#[tokio::test]
async fn a_guiding_trains_lease_reads_no_guider() {
    use crate::test_guider::Stats;
    let guider = lease_guider();
    set_guider_stats(&guider, Stats::In(rp_guider::GuiderState::Looping));
    let handler = guided_lease_handler(&guider);

    ok_text(acquire_lease(&handler, "a").await);

    assert_eq!(guider.stats_reads(), 0, "a lease read the guider");
}

#[tokio::test]
async fn a_start_of_guiding_without_the_lease_is_refused_while_a_lease_holds_the_guiding_train() {
    let guider = lease_guider();
    let handler = guided_lease_handler(&guider);
    ok_text(acquire_lease(&handler, "a").await);

    let result = handler
        .start_guiding_inner(
            StartGuidingParams {
                recalibrate: None,
                settle_pixels: None,
                settle_time: None,
                settle_timeout: None,
                lease_id: None,
            },
            &Cancel::never(),
        )
        .await;

    assert_tool_error(
        result,
        "start_guiding: camera 'cam' in train 'main' is held by lease lease-",
    );
}

/// `rp` keeps no guard between a capture through the guide camera and
/// the guider's run (rp.md § The guide camera and the guider's run):
/// keeping them apart is the workflow's.
#[tokio::test]
async fn a_capture_through_the_guide_camera_goes_ahead_whatever_the_guider_reads() {
    use crate::test_guider::Stats;
    for stats in [
        Stats::In(rp_guider::GuiderState::Guiding),
        Stats::In(rp_guider::GuiderState::Looping),
        Stats::Unreachable,
    ] {
        let cam = Arc::new(MockCamera::default());
        let guider = lease_guider();
        set_guider_stats(&guider, stats);
        let handler = guided_handler(cam.clone(), &guider);

        handler
            .do_capture(capture_request("cam", 1), None, &Cancel::never())
            .await
            .unwrap_or_else(|e| panic!("a capture with the guider {stats:?} was refused: {e}"));

        assert_eq!(calls(&cam.start_exposure_calls), 1, "{stats:?}");
    }
}

#[tokio::test]
async fn a_capture_under_a_guiding_trains_lease_goes_ahead_while_the_guider_guides() {
    use crate::test_guider::Stats;
    let cam = Arc::new(MockCamera::default());
    let guider = lease_guider();
    let handler = guided_handler(cam.clone(), &guider);
    ok_text(acquire_lease(&handler, "a").await);
    set_guider_stats(&guider, Stats::In(rp_guider::GuiderState::Guiding));

    ok_text(
        handler
            .capture_inner(lease_capture(Some("a")), None, &Cancel::never())
            .await
            .unwrap(),
    );

    assert_eq!(calls(&cam.start_exposure_calls), 1);
}

#[tokio::test(start_paused = true)]
async fn a_capture_through_a_guiding_trains_camera_waits_for_motion() {
    let handler = lease_handler(Arc::new(MockCamera::default()), "guiding");
    let exclusive = handler.motion_gate.exclusive("test").await;

    let capture = {
        let handler = handler.clone();
        tokio::spawn(async move {
            handler
                .capture_inner(lease_capture(None), None, &Cancel::never())
                .await
        })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !capture.is_finished(),
        "a guiding-train capture ran under a mount motion"
    );

    drop(exclusive);
    ok_text(capture.await.unwrap().unwrap());
}

#[tokio::test(start_paused = true)]
async fn a_cancelled_capture_gives_the_gate_back_at_once_and_its_slot_once_the_camera_idles() {
    let cam = Arc::new(MockCamera {
        never_ready: true,
        ..Default::default()
    });
    let handler = test_handler(camera_registry(cam.clone())).with_trains(cam_trains(1000.0));
    let cancel = Cancel::never();
    cancel_later(&cancel, super::inflight::CancelReason::ClientDisconnected);

    let err = handler
        .do_capture(capture_request("cam", 1), None, &cancel)
        .await
        .expect_err("a cancelled capture must fail");
    assert_eq!(err, "cancelled: client disconnected");
    assert_eq!(calls(&cam.abort_exposure_calls), 1);

    tokio::time::timeout(
        Duration::from_millis(1),
        handler.motion_gate.exclusive("slew"),
    )
    .await
    .expect("a cancelled capture kept the gate");
    let entry = handler.equipment.find_camera("cam").unwrap();
    let early = tokio::time::timeout(Duration::from_secs(1), entry.capture_slot());
    assert!(
        early.await.is_err(),
        "the slot went back while the camera was still exposing"
    );

    cam.idle_now
        .store(true, std::sync::atomic::Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(1), entry.capture_slot())
        .await
        .expect("the slot stayed held after the camera went idle");
}

#[tokio::test(start_paused = true)]
async fn a_cancelled_capture_whose_camera_never_idles_gives_its_slot_back_at_the_backstop() {
    let cam = Arc::new(MockCamera {
        never_ready: true,
        ..Default::default()
    });
    let handler = test_handler(camera_registry(cam.clone()));
    let cancel = Cancel::never();
    cancel_later(&cancel, super::inflight::CancelReason::Safety);
    handler
        .do_capture(capture_request("cam", 1), None, &cancel)
        .await
        .expect_err("a cancelled capture must fail");

    // The backstop is the exposure's 100 ms plus 120 s from its start,
    // about CANCEL_AT before now.
    let entry = handler.equipment.find_camera("cam").unwrap();
    let before = tokio::time::timeout(Duration::from_secs(117), entry.capture_slot());
    assert!(
        before.await.is_err(),
        "the slot went back before the backstop"
    );
    tokio::time::timeout(Duration::from_secs(5), entry.capture_slot())
        .await
        .expect("the slot stayed held past the backstop");
}

#[tokio::test(start_paused = true)]
async fn a_capture_past_its_readout_backstop_aborts_and_keeps_its_slot_until_the_camera_idles() {
    let cam = Arc::new(MockCamera {
        never_ready: true,
        ..Default::default()
    });
    let handler = test_handler(camera_registry(cam.clone()));

    let err = handler
        .do_capture(capture_request("cam", 1), None, &Cancel::never())
        .await
        .expect_err("a frame never ready must fail the capture");
    assert!(err.contains("timeout waiting for image_ready"), "{err}");
    assert_eq!(
        calls(&cam.abort_exposure_calls),
        1,
        "the backstop aborts the exposure"
    );

    let entry = handler.equipment.find_camera("cam").unwrap();
    let early = tokio::time::timeout(Duration::from_secs(1), entry.capture_slot());
    assert!(
        early.await.is_err(),
        "the slot went back while the camera was still exposing"
    );
    cam.idle_now
        .store(true, std::sync::atomic::Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(1), entry.capture_slot())
        .await
        .expect("the slot stayed held after the camera went idle");
}

#[tokio::test(start_paused = true)]
async fn a_capture_past_its_backstop_whose_camera_never_idles_gives_its_slot_back_after_the_halt_grace(
) {
    let cam = Arc::new(MockCamera {
        never_ready: true,
        ..Default::default()
    });
    let handler = test_handler(camera_registry(cam.clone()));
    handler
        .do_capture(capture_request("cam", 1), None, &Cancel::never())
        .await
        .expect_err("a frame never ready must fail the capture");

    // The backstop has passed, so the bound is HALT_GRACE (5 s) from the
    // abort.
    let entry = handler.equipment.find_camera("cam").unwrap();
    let before = tokio::time::timeout(Duration::from_secs(4), entry.capture_slot());
    assert!(
        before.await.is_err(),
        "the slot went back before the abort had its grace"
    );
    tokio::time::timeout(Duration::from_secs(2), entry.capture_slot())
        .await
        .expect("the slot stayed held past the grace");
}

#[tokio::test(start_paused = true)]
async fn a_capture_whose_image_ready_read_fails_aborts_and_keeps_its_slot_until_the_camera_idles() {
    let cam = Arc::new(MockCamera {
        fail_image_ready: true,
        ..Default::default()
    });
    let handler = test_handler(camera_registry(cam.clone()));

    let err = handler
        .do_capture(capture_request("cam", 1), None, &Cancel::never())
        .await
        .expect_err("an unreadable ImageReady must fail the capture");
    assert!(err.contains("error checking image ready"), "{err}");
    assert_eq!(
        calls(&cam.abort_exposure_calls),
        1,
        "the capture aborts the exposure it can no longer see"
    );

    let entry = handler.equipment.find_camera("cam").unwrap();
    let early = tokio::time::timeout(Duration::from_secs(1), entry.capture_slot());
    assert!(
        early.await.is_err(),
        "the slot went back while the camera was still exposing"
    );
    cam.idle_now
        .store(true, std::sync::atomic::Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(1), entry.capture_slot())
        .await
        .expect("the slot stayed held after the camera went idle");
}

#[tokio::test(start_paused = true)]
async fn a_capture_whose_exposure_ended_without_a_frame_sends_no_abort_and_gives_its_slot_back_at_once(
) {
    let ended = [
        (
            MockCamera {
                never_ready: true,
                report_error_state: true,
                ..Default::default()
            },
            "a camera reading Error",
        ),
        (
            MockCamera {
                never_ready: true,
                report_idle_state: true,
                ..Default::default()
            },
            "a camera reading Idle with no image",
        ),
    ];
    for (cam, why) in ended {
        let cam = Arc::new(cam);
        let handler = test_handler(camera_registry(cam.clone()));
        handler
            .do_capture(capture_request("cam", 1), None, &Cancel::never())
            .await
            .expect_err("an exposure that ended without a frame must fail the capture");
        assert_eq!(calls(&cam.abort_exposure_calls), 0, "{why}");
        let entry = handler.equipment.find_camera("cam").unwrap();
        tokio::time::timeout(Duration::from_millis(1), entry.capture_slot())
            .await
            .unwrap_or_else(|_| panic!("{why}: the slot stayed held"));
    }
}

#[tokio::test(start_paused = true)]
async fn a_move_of_a_reserved_focuser_is_refused_from_the_reservation_on() {
    // The acquire reserves the focuser before it waits on anything: a
    // move naming no lease is refused even while the acquire is still
    // held up at the camera, with the focuser's own slot free.
    let handler = lease_handler(Arc::new(MockCamera::default()), "imaging");
    let camera_held = handler
        .equipment
        .find_camera("cam")
        .unwrap()
        .capture_slot()
        .await;
    let acquire = {
        let handler = handler.clone();
        tokio::spawn(async move { acquire_lease(&handler, "a").await })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;

    assert_tool_error(
        handler
            .move_focuser_inner(
                MoveFocuserParams {
                    focuser_id: "foc".into(),
                    position: 1000,
                    lease_id: None,
                },
                None,
                &Cancel::never(),
            )
            .await,
        "move_focuser: focuser 'foc' in train 'main' is held by lease lease-",
    );
    assert!(
        !acquire.is_finished(),
        "the acquire did not wait for the camera"
    );

    drop(camera_held);
    ok_text(acquire.await.unwrap());
}

// -----------------------------------------------------------------------
// Rig state (rp.md § Core Fields, Rig state)
// -----------------------------------------------------------------------

/// A safety monitor whose `IsSafe` answers `is_safe`, or fails.
struct MockSafetyMonitor {
    is_safe: Option<bool>,
}

impl_mock_device!(MockSafetyMonitor);

#[async_trait::async_trait]
impl ascom_alpaca::api::SafetyMonitor for MockSafetyMonitor {
    async fn is_safe(&self) -> ascom_alpaca::ASCOMResult<bool> {
        self.is_safe
            .ok_or_else(|| ASCOMError::invalid_operation("sensor offline"))
    }
}

/// An observing-conditions device with a thermometer and a hygrometer
/// and no other sensor; `None` fails that read.
struct MockConditions {
    temperature: Option<f64>,
    humidity: Option<f64>,
}

impl_mock_device!(MockConditions);

#[async_trait::async_trait]
impl ascom_alpaca::api::ObservingConditions for MockConditions {
    async fn average_period(&self) -> ascom_alpaca::ASCOMResult<f64> {
        Ok(0.0)
    }

    async fn temperature(&self) -> ascom_alpaca::ASCOMResult<f64> {
        self.temperature
            .ok_or_else(|| ASCOMError::invalid_operation("thermometer offline"))
    }

    async fn humidity(&self) -> ascom_alpaca::ASCOMResult<f64> {
        self.humidity
            .ok_or_else(|| ASCOMError::invalid_operation("hygrometer offline"))
    }
}

fn rig_config<T: serde::de::DeserializeOwned>(id: &str) -> T {
    serde_json::from_value(serde_json::json!({"id": id, "alpaca_url": "http://localhost:1"}))
        .unwrap()
}

/// The name a rig device's session reported when established: its id
/// in capitals, so a test can tell which device's name a frame copied.
fn rig_name(id: &str) -> String {
    id.to_uppercase()
}

fn rig_focuser(id: &str, focuser: Option<MockFocuser>) -> crate::equipment::FocuserEntry {
    let session = match focuser {
        Some(focuser) => crate::equipment::DeviceSession::connected_with(
            Arc::new(focuser) as Arc<dyn ascom_alpaca::api::Focuser>,
            crate::equipment::FocuserInvariants {
                name: Some(rig_name(id)),
                ..Default::default()
            },
        ),
        None => crate::equipment::DeviceSession::disconnected(),
    };
    crate::equipment::FocuserEntry {
        id: id.to_string(),
        config: rig_config(id),
        session,
        slot: crate::equipment::DeviceSlot::default(),
    }
}

fn rig_rotator(id: &str, rotator: MockRotator) -> crate::equipment::RotatorEntry {
    crate::equipment::RotatorEntry {
        id: id.to_string(),
        config: rig_config(id),
        session: crate::equipment::DeviceSession::connected_with(
            Arc::new(rotator) as Arc<dyn ascom_alpaca::api::Rotator>,
            crate::equipment::RotatorInvariants {
                name: Some(rig_name(id)),
                step_size_degrees: Some(0.5),
            },
        ),
        slot: crate::equipment::DeviceSlot::default(),
    }
}

fn rig_monitor(id: &str, is_safe: Option<bool>) -> crate::equipment::SafetyMonitorEntry {
    crate::equipment::SafetyMonitorEntry {
        id: id.to_string(),
        config: rig_config(id),
        session: crate::equipment::DeviceSession::connected(
            Arc::new(MockSafetyMonitor { is_safe }) as Arc<dyn ascom_alpaca::api::SafetyMonitor>,
        ),
    }
}

fn rig_conditions(
    id: &str,
    conditions: MockConditions,
) -> crate::equipment::ObservingConditionsEntry {
    crate::equipment::ObservingConditionsEntry {
        id: id.to_string(),
        config: rig_config(id),
        session: crate::equipment::DeviceSession::connected(
            Arc::new(conditions) as Arc<dyn ascom_alpaca::api::ObservingConditions>
        ),
    }
}

/// Train "main": focusers "foc-a" and "foc-b", rotator "rot", camera
/// "cam", in that optical order — a guiding train, the one train that
/// may hold two focusers.
fn rig_trains() -> crate::equipment::trains::TrainModel {
    let equipment: crate::config::EquipmentConfig = serde_json::from_value(serde_json::json!({
        "cameras": [{"id": "cam", "alpaca_url": "http://localhost:1"}],
        "focusers": [
            {"id": "foc-a", "alpaca_url": "http://localhost:1"},
            {"id": "foc-b", "alpaca_url": "http://localhost:1"}
        ],
        "rotators": [{"id": "rot", "alpaca_url": "http://localhost:1"}],
        "mount": {"alpaca_url": "http://localhost:1", "guiding": {"url": "http://127.0.0.1:1"}},
        "optical_trains": [
            {"id": "main", "purpose": "guiding", "devices": ["foc-a", "foc-b", "rot", "cam"]}
        ]
    }))
    .unwrap();
    crate::equipment::trains::TrainModel::try_from_equipment(&equipment).unwrap()
}

async fn rig_state_of(
    registry: crate::equipment::EquipmentRegistry,
    camera_id: &str,
) -> super::rig_state::RigState {
    test_handler(registry)
        .with_trains(rig_trains())
        .read_rig_state(camera_id, None, super::internals::auxiliary_read_deadline())
        .await
}

#[tokio::test]
async fn a_ready_frame_records_each_train_focuser_and_rotator_in_optical_order() {
    let registry = crate::equipment::EquipmentRegistry {
        focusers: vec![
            rig_focuser(
                "foc-b",
                Some(MockFocuser {
                    position_value: 900,
                    temperature_not_implemented: true,
                    ..Default::default()
                }),
            ),
            rig_focuser(
                "foc-a",
                Some(MockFocuser {
                    position_value: 21450,
                    temperature_value: 3.8,
                    ..Default::default()
                }),
            ),
        ],
        rotators: vec![rig_rotator(
            "rot",
            MockRotator {
                position_value: std::sync::Mutex::new(92.0),
                ..Default::default()
            },
        )],
        ..Default::default()
    };
    let rig = rig_state_of(registry, "cam").await;
    assert_eq!(
        rig.focusers.unwrap(),
        vec![
            persistence::ExposureFocuser {
                id: "foc-a".to_string(),
                name: Some("FOC-A".to_string()),
                position: Some(21450),
                temperature_c: Some(3.8),
            },
            persistence::ExposureFocuser {
                id: "foc-b".to_string(),
                name: Some("FOC-B".to_string()),
                position: Some(900),
                temperature_c: None,
            },
        ]
    );
    assert_eq!(
        rig.rotators.unwrap(),
        vec![persistence::ExposureRotator {
            id: "rot".to_string(),
            name: Some("ROT".to_string()),
            angle_degrees: Some(92.0),
            mechanical_angle_degrees: Some(92.0),
            step_size_degrees: Some(0.5),
        }]
    );
}

#[tokio::test]
async fn a_moving_focuser_records_its_temperature_but_no_position() {
    let registry = crate::equipment::EquipmentRegistry {
        focusers: vec![rig_focuser(
            "foc-a",
            Some(MockFocuser {
                stuck_moving: true,
                position_value: 21450,
                temperature_value: 4.5,
                ..Default::default()
            }),
        )],
        ..Default::default()
    };
    let focusers = rig_state_of(registry, "cam").await.focusers.unwrap();
    assert_eq!(focusers[0].position, None);
    assert_eq!(focusers[0].temperature_c, Some(4.5));
}

#[tokio::test]
async fn a_focuser_that_cannot_say_whether_it_moves_records_no_position() {
    let registry = crate::equipment::EquipmentRegistry {
        focusers: vec![rig_focuser(
            "foc-a",
            Some(MockFocuser {
                fail_is_moving: true,
                temperature_not_implemented: true,
                ..Default::default()
            }),
        )],
        ..Default::default()
    };
    assert_eq!(rig_state_of(registry, "cam").await.focusers, None);
}

#[tokio::test]
async fn focusers_with_no_reading_or_no_session_are_left_out() {
    let registry = crate::equipment::EquipmentRegistry {
        focusers: vec![
            rig_focuser(
                "foc-a",
                Some(MockFocuser {
                    fail_position: true,
                    fail_temperature: true,
                    ..Default::default()
                }),
            ),
            rig_focuser("foc-b", None),
        ],
        ..Default::default()
    };
    assert_eq!(rig_state_of(registry, "cam").await.focusers, None);
}

#[tokio::test]
async fn a_moving_rotator_is_left_out() {
    let registry = crate::equipment::EquipmentRegistry {
        rotators: vec![rig_rotator(
            "rot",
            MockRotator {
                moving: true,
                ..Default::default()
            },
        )],
        ..Default::default()
    };
    assert_eq!(rig_state_of(registry, "cam").await.rotators, None);
}

#[tokio::test]
async fn a_camera_outside_every_train_records_no_focusers_or_rotators() {
    let registry = crate::equipment::EquipmentRegistry {
        focusers: vec![rig_focuser("foc-a", Some(MockFocuser::default()))],
        rotators: vec![rig_rotator("rot", MockRotator::default())],
        ..Default::default()
    };
    let rig = rig_state_of(registry, "other-cam").await;
    assert_eq!(rig.focusers, None);
    assert_eq!(rig.rotators, None);
}

#[tokio::test]
async fn a_conditions_device_records_only_the_finite_sensors_it_reports() {
    let registry = crate::equipment::EquipmentRegistry {
        observing_conditions: vec![rig_conditions(
            "weather",
            MockConditions {
                temperature: Some(4.1),
                humidity: Some(f64::NAN),
            },
        )],
        ..Default::default()
    };
    assert_eq!(
        rig_state_of(registry, "cam")
            .await
            .observing_conditions
            .unwrap(),
        vec![persistence::ExposureObservingConditions {
            id: "weather".to_string(),
            temperature_c: Some(4.1),
            ..Default::default()
        }]
    );
}

#[tokio::test]
async fn a_conditions_device_with_no_reading_is_left_out() {
    let registry = crate::equipment::EquipmentRegistry {
        observing_conditions: vec![rig_conditions(
            "weather",
            MockConditions {
                temperature: None,
                humidity: None,
            },
        )],
        ..Default::default()
    };
    assert_eq!(
        rig_state_of(registry, "cam").await.observing_conditions,
        None
    );
}

// -----------------------------------------------------------------------
// get_observing_conditions (rp.md § Observing Conditions Tool Details)
// -----------------------------------------------------------------------

/// An observing-conditions device whose every read panics: a driver
/// bug, which must cost the call its readings and nothing else.
struct PanickingConditions;

impl_mock_device!(PanickingConditions);

#[async_trait::async_trait]
impl ascom_alpaca::api::ObservingConditions for PanickingConditions {
    async fn average_period(&self) -> ascom_alpaca::ASCOMResult<f64> {
        Ok(0.0)
    }

    async fn temperature(&self) -> ascom_alpaca::ASCOMResult<f64> {
        panic!("the mock thermometer panics")
    }
}

fn disconnected_conditions(id: &str) -> crate::equipment::ObservingConditionsEntry {
    crate::equipment::ObservingConditionsEntry {
        id: id.to_string(),
        config: rig_config(id),
        session: crate::equipment::DeviceSession::disconnected(),
    }
}

#[tokio::test]
async fn get_observing_conditions_answers_every_device_in_config_order() {
    let registry = crate::equipment::EquipmentRegistry {
        observing_conditions: vec![
            rig_conditions(
                "weather",
                MockConditions {
                    temperature: Some(4.1),
                    humidity: Some(f64::NAN),
                },
            ),
            disconnected_conditions("cloud"),
            rig_conditions(
                "silent",
                MockConditions {
                    temperature: None,
                    humidity: None,
                },
            ),
        ],
        ..Default::default()
    };
    let result = ok_json(test_handler(registry).get_observing_conditions().await);
    assert_eq!(
        result,
        serde_json::json!({"observing_conditions": [
            {"id": "weather", "connected": true, "temperature_c": 4.1},
            {"id": "cloud", "connected": false},
            {"id": "silent", "connected": true},
        ]})
    );
}

#[tokio::test]
async fn get_observing_conditions_keeps_the_entry_of_a_device_whose_read_panics() {
    let registry = crate::equipment::EquipmentRegistry {
        observing_conditions: vec![crate::equipment::ObservingConditionsEntry {
            id: "broken".to_string(),
            config: rig_config("broken"),
            session: crate::equipment::DeviceSession::connected(
                Arc::new(PanickingConditions) as Arc<dyn ascom_alpaca::api::ObservingConditions>
            ),
        }],
        ..Default::default()
    };
    let result = ok_json(test_handler(registry).get_observing_conditions().await);
    assert_eq!(
        result,
        serde_json::json!({"observing_conditions": [{"id": "broken", "connected": true}]})
    );
}

#[tokio::test]
async fn each_safety_monitor_records_its_reading_and_a_failed_read_is_left_out() {
    let registry = crate::equipment::EquipmentRegistry {
        safety_monitors: vec![
            rig_monitor("roof", Some(true)),
            rig_monitor("rain", None),
            rig_monitor("clouds", Some(false)),
        ],
        ..Default::default()
    };
    assert_eq!(
        rig_state_of(registry, "cam").await.safety_monitors.unwrap(),
        vec![
            persistence::ExposureSafetyMonitor {
                id: "roof".to_string(),
                is_safe: true,
            },
            persistence::ExposureSafetyMonitor {
                id: "clouds".to_string(),
                is_safe: false,
            },
        ]
    );
}

#[tokio::test]
async fn no_guider_means_no_guiding() {
    let rig = rig_state_of(crate::equipment::EquipmentRegistry::default(), "cam").await;
    assert_eq!(rig.guiding, None);
}

fn guiding_stats_with_steps(guide_steps: u64) -> rp_guider::GuidingStats {
    rp_guider::GuidingStats {
        totals: rp_guider::GuidingTotals {
            epoch: "e".to_string(),
            guide_steps,
            ra_samples: guide_steps,
            ra_sum_sq_px2: 0.25 * f64::from(u32::try_from(guide_steps).unwrap()),
            dec_samples: guide_steps,
            dec_sum_sq_px2: 0.0,
            star_lost: 0,
            interruptions: 0,
            relative_flux_frames: 0,
            relative_flux_sum: 0.0,
            selections: 1,
        },
        ..guiding_stats_active()
    }
}

#[tokio::test]
async fn the_guider_is_read_as_the_exposure_starts_and_again_once_the_frame_is_ready() {
    let mut guider = rp_guider::MockGuiderClient::new();
    let mut reads = 0_u64;
    guider.expect_guiding_stats().times(2).returning(move || {
        reads += 1;
        Ok(guiding_stats_with_steps(reads * 4))
    });
    let handler = test_handler(crate::equipment::EquipmentRegistry::default())
        .with_guider(Some(Arc::new(guider)), GuiderDefaults::default());
    let start = handler.start_guiding_read();
    let rig = handler
        .read_rig_state("cam", start, super::internals::auxiliary_read_deadline())
        .await;
    assert_eq!(
        rig.guiding.unwrap(),
        persistence::ExposureGuiding {
            guided_throughout: true,
            guide_steps: Some(4),
            rms_ra_px: Some(0.5),
            rms_dec_px: Some(0.0),
            total_rms_px: Some(0.5),
            star_lost: Some(0),
            ..persistence::ExposureGuiding::default()
        }
    );
}

#[tokio::test]
async fn a_failed_guider_read_leaves_guiding_out() {
    let mut guider = rp_guider::MockGuiderClient::new();
    guider.expect_guiding_stats().returning(|| {
        Err(rp_guider::GuiderError::ServiceUnreachable(
            "down".to_string(),
        ))
    });
    let handler = test_handler(crate::equipment::EquipmentRegistry::default())
        .with_guider(Some(Arc::new(guider)), GuiderDefaults::default());
    let start = handler.start_guiding_read();
    let rig = handler
        .read_rig_state("cam", start, super::internals::auxiliary_read_deadline())
        .await;
    assert_eq!(rig.guiding, None);
}

// -----------------------------------------------------------------------
// check_camera (rp.md § Checking a camera for a wedge)
// -----------------------------------------------------------------------

/// A 2 × 2 frame with one lit pixel: a camera that read out.
fn lit_frame() -> ndarray::Array3<i32> {
    let mut frame = ndarray::Array3::<i32>::zeros((2, 2, 1));
    frame[[1, 0, 0]] = 312;
    frame
}

/// A handler whose data directory is a fresh temp dir, so a test can
/// prove `check_camera` writes nothing there.
fn check_handler(cam: MockCamera) -> (McpHandler, tempfile::TempDir) {
    let tmp = tempfile::tempdir().expect("temp dir");
    let mut handler = test_handler(camera_registry(Arc::new(cam)));
    handler.session_config = SessionConfig {
        data_directory: tmp.path().to_string_lossy().to_string(),
    };
    (handler, tmp)
}

async fn check(handler: &McpHandler, duration: &str) -> serde_json::Value {
    ok_json(
        handler
            .check_camera_inner(
                CheckCameraParams {
                    camera_id: "cam".to_string(),
                    duration: Some(duration.to_string()),
                    lease_id: None,
                },
                &Cancel::never(),
            )
            .await,
    )
}

#[tokio::test]
async fn a_frame_that_reads_out_in_time_with_light_is_ok_and_keeps_nothing() {
    let (handler, tmp) = check_handler(MockCamera {
        frame: Some(lit_frame()),
        ..Default::default()
    });
    let result = check(&handler, "100ms").await;
    assert_eq!(result["verdict"], "ok", "{result}");
    assert_eq!(result["camera_id"], "cam", "{result}");
    assert!(result["elapsed_s"].as_f64().is_some(), "{result}");
    assert!(result.get("error").is_none(), "{result}");
    let written: Vec<_> = std::fs::read_dir(tmp.path()).unwrap().collect();
    assert!(written.is_empty(), "check_camera wrote {written:?}");
}

#[tokio::test]
async fn an_all_zero_frame_is_a_wedge() {
    let (handler, _tmp) = check_handler(MockCamera::default());
    let result = check(&handler, "100ms").await;
    assert_eq!(result["verdict"], "wedged", "{result}");
    assert!(result.get("error").is_none(), "{result}");
}

/// The default readout estimate is 15 s, so a 1 s frame is late after
/// 46 s; this one is ready after about 60 s, as a wedged camera's is.
#[tokio::test(start_paused = true)]
async fn a_frame_ready_past_the_advisory_maximum_is_a_wedge() {
    let (handler, _tmp) = check_handler(MockCamera {
        frame: Some(lit_frame()),
        not_ready_count: 600,
        ..Default::default()
    });
    let result = check(&handler, "1s").await;
    assert_eq!(result["verdict"], "wedged", "{result}");
    let elapsed = result["elapsed_s"].as_f64().unwrap();
    assert!(elapsed > 46.0, "elapsed {elapsed} s");
}

#[tokio::test(start_paused = true)]
async fn a_frame_never_ready_by_the_backstop_is_a_wedge_and_its_exposure_is_aborted() {
    let cam = Arc::new(MockCamera {
        never_ready: true,
        ..Default::default()
    });
    let tmp = tempfile::tempdir().expect("temp dir");
    let mut handler = test_handler(camera_registry(cam.clone()));
    handler.session_config = SessionConfig {
        data_directory: tmp.path().to_string_lossy().to_string(),
    };
    let result = check(&handler, "1s").await;
    assert_eq!(result["verdict"], "wedged", "{result}");
    assert!(
        result["elapsed_s"].as_f64().unwrap() >= 121.0,
        "the wait runs to duration + 120 s: {result}"
    );
    assert_eq!(
        cam.abort_exposure_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the backstop aborts the exposure"
    );
}

#[tokio::test(start_paused = true)]
async fn a_check_whose_image_ready_read_fails_aborts_and_keeps_the_slot_until_the_camera_idles() {
    let cam = Arc::new(MockCamera {
        fail_image_ready: true,
        ..Default::default()
    });
    let tmp = tempfile::tempdir().expect("temp dir");
    let mut handler = test_handler(camera_registry(cam.clone()));
    handler.session_config = SessionConfig {
        data_directory: tmp.path().to_string_lossy().to_string(),
    };

    let result = check(&handler, "1s").await;
    assert_eq!(result["verdict"], "unavailable", "{result}");
    assert_eq!(
        calls(&cam.abort_exposure_calls),
        1,
        "the check aborts the exposure it can no longer see"
    );

    let entry = handler.equipment.find_camera("cam").unwrap();
    let early = tokio::time::timeout(Duration::from_secs(1), entry.capture_slot());
    assert!(
        early.await.is_err(),
        "the slot went back while the camera was still exposing"
    );
    cam.idle_now
        .store(true, std::sync::atomic::Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(1), entry.capture_slot())
        .await
        .expect("the slot stayed held after the camera went idle");
}

#[tokio::test]
async fn a_camera_that_fails_to_start_the_exposure_is_unavailable_not_wedged() {
    let (handler, _tmp) = check_handler(MockCamera {
        fail_start_exposure: true,
        ..Default::default()
    });
    let result = check(&handler, "100ms").await;
    assert_eq!(result["verdict"], "unavailable", "{result}");
    assert!(result["elapsed_s"].is_null(), "{result}");
    assert!(
        result["error"]
            .as_str()
            .is_some_and(|e| e.contains("failed to start exposure")),
        "{result}"
    );
}

#[tokio::test]
async fn a_camera_whose_exposure_fails_is_unavailable() {
    let (handler, _tmp) = check_handler(MockCamera {
        never_ready: true,
        report_error_state: true,
        ..Default::default()
    });
    let result = check(&handler, "100ms").await;
    assert_eq!(result["verdict"], "unavailable", "{result}");
}

#[tokio::test]
async fn check_camera_refuses_a_camera_rp_does_not_know() {
    let (handler, _tmp) = check_handler(MockCamera::default());
    let result = handler
        .check_camera_inner(
            CheckCameraParams {
                camera_id: "no-such-cam".to_string(),
                duration: None,
                lease_id: None,
            },
            &Cancel::never(),
        )
        .await;
    assert_tool_error(result, "camera not found: no-such-cam");
}

#[test]
fn the_verdict_counts_a_frame_late_only_past_duration_readout_and_margin() {
    use super::internals::{frame_verdict, CheckVerdict};
    let (duration, readout) = (Duration::from_secs(1), Duration::from_secs(15));
    assert_eq!(
        frame_verdict(Duration::from_secs(46), duration, readout, false),
        CheckVerdict::Ok
    );
    assert_eq!(
        frame_verdict(Duration::from_millis(46_001), duration, readout, false),
        CheckVerdict::Wedged
    );
    assert_eq!(
        frame_verdict(Duration::from_secs(2), duration, readout, true),
        CheckVerdict::Wedged
    );
}

// -----------------------------------------------------------------------
// power_up
// -----------------------------------------------------------------------

/// A power box with one output, "Camera Power", off, whose `GetSwitch`
/// fails once a write has gone through.
struct ReadBackFailingSwitch {
    on: std::sync::atomic::AtomicBool,
    written: std::sync::atomic::AtomicBool,
}

impl_mock_device!(ReadBackFailingSwitch);

#[async_trait::async_trait]
impl ascom_alpaca::api::Switch for ReadBackFailingSwitch {
    async fn max_switch(&self) -> ascom_alpaca::ASCOMResult<usize> {
        Ok(1)
    }
    async fn can_write(&self, _id: usize) -> ascom_alpaca::ASCOMResult<bool> {
        Ok(true)
    }
    async fn get_switch(&self, _id: usize) -> ascom_alpaca::ASCOMResult<bool> {
        if self.written.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(ASCOMError::invalid_operation("serial read timed out"));
        }
        Ok(self.on.load(std::sync::atomic::Ordering::SeqCst))
    }
    async fn get_switch_description(&self, _id: usize) -> ascom_alpaca::ASCOMResult<String> {
        Ok("camera".to_string())
    }
    async fn get_switch_name(&self, _id: usize) -> ascom_alpaca::ASCOMResult<String> {
        Ok("Camera Power".to_string())
    }
    async fn get_switch_value(&self, _id: usize) -> ascom_alpaca::ASCOMResult<f64> {
        Err(ASCOMError::NOT_IMPLEMENTED)
    }
    async fn min_switch_value(&self, _id: usize) -> ascom_alpaca::ASCOMResult<f64> {
        Ok(0.0)
    }
    async fn max_switch_value(&self, _id: usize) -> ascom_alpaca::ASCOMResult<f64> {
        Ok(1.0)
    }
    async fn set_switch(&self, _id: usize, state: bool) -> ascom_alpaca::ASCOMResult<()> {
        self.on.store(state, std::sync::atomic::Ordering::SeqCst);
        self.written
            .store(true, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
    async fn state_change_complete(&self, _id: usize) -> ascom_alpaca::ASCOMResult<bool> {
        Ok(true)
    }
    async fn switch_step(&self, _id: usize) -> ascom_alpaca::ASCOMResult<f64> {
        Ok(1.0)
    }
}

fn switch_registry(sw: Arc<dyn ascom_alpaca::api::Switch>) -> crate::equipment::EquipmentRegistry {
    crate::equipment::EquipmentRegistry {
        switches: vec![crate::equipment::SwitchEntry {
            id: "power-box".to_string(),
            config: crate::config::SwitchConfig {
                id: "power-box".to_string(),
                name: None,
                alpaca_url: "http://localhost:1".to_string(),
                device_number: 0,
                unique_id: None,
                auth: None,
                outputs: vec![crate::config::OutputConfig {
                    name: "Camera Power".to_string(),
                    devices: Vec::new(),
                    protected: None,
                    daily: true,
                }],
            },
            session: crate::equipment::DeviceSession::connected(sw),
        }],
        ..Default::default()
    }
}

#[tokio::test(start_paused = true)]
async fn a_write_whose_read_back_fails_still_counts_as_switched_and_settles() {
    let sw = Arc::new(ReadBackFailingSwitch {
        on: std::sync::atomic::AtomicBool::new(false),
        written: std::sync::atomic::AtomicBool::new(false),
    });
    let handler = test_handler(switch_registry(sw.clone()));
    let started = tokio::time::Instant::now();
    let result = handler
        .power_up(Parameters(super::built_in::power::PowerUpParams {
            outputs: None,
            settle: Some("20s".to_string()),
            lease_id: None,
        }))
        .await
        .unwrap();
    let elapsed = started.elapsed();
    let json = success_json(result);
    let output = &json["outputs"][0];
    assert_eq!(output["output"], "Camera Power");
    assert_eq!(output["switched"], true, "{json}");
    assert_eq!(output["on"], serde_json::Value::Null, "{json}");
    assert!(
        output["error"]
            .as_str()
            .unwrap()
            .contains("could not read it back"),
        "{json}"
    );
    assert!(sw.on.load(std::sync::atomic::Ordering::SeqCst));
    assert!(
        elapsed >= std::time::Duration::from_secs(20),
        "power_up returned after {elapsed:?}, before its 20 s settle"
    );
}

// -----------------------------------------------------------------------
// acknowledge_meridian_flip (rp.md § Meridian Flip Watch)
// -----------------------------------------------------------------------

/// A mount on pier West ten minutes past the meridian whose driver
/// cannot predict its slews: the watch finds the flip due.
fn mount_past_the_meridian_on_pier_west() -> MockTelescope {
    MockTelescope {
        side_of_pier_value: Some(ascom_alpaca::api::telescope::PierSide::West),
        ra_value: 24.0 - 10.0 / 60.0,
        ..MockTelescope::default()
    }
}

fn meridian_flip_state() -> Arc<crate::meridian_flip::MeridianFlip> {
    Arc::new(crate::meridian_flip::MeridianFlip::new(
        &crate::config::MeridianFlipConfig::default(),
    ))
}

#[tokio::test]
async fn acknowledge_meridian_flip_errors_without_a_mount() {
    let h = test_handler(empty_registry()).with_meridian_flip(Some(meridian_flip_state()));
    assert_tool_error(
        Ok(h.acknowledge_meridian_flip_inner(
            &super::built_in::mount::AcknowledgeMeridianFlipParams::default(),
            &rmcp::model::RequestId::Number(1),
        )),
        "no mount configured",
    );
}

#[tokio::test]
async fn acknowledge_meridian_flip_errors_with_the_watch_off() {
    let h = test_handler(mount_registry(
        Arc::new(mount_past_the_meridian_on_pier_west()),
        None,
    ));
    assert_tool_error(
        Ok(h.acknowledge_meridian_flip_inner(
            &super::built_in::mount::AcknowledgeMeridianFlipParams::default(),
            &rmcp::model::RequestId::Number(1),
        )),
        "equipment.mount.meridian_flip.enabled",
    );
}

#[tokio::test]
async fn acknowledge_meridian_flip_with_none_due_changes_nothing() {
    let flip = meridian_flip_state();
    let h = test_handler(mount_registry(
        Arc::new(mount_past_the_meridian_on_pier_west()),
        None,
    ))
    .with_meridian_flip(Some(flip.clone()));
    let v = success_json(h.acknowledge_meridian_flip_inner(
        &super::built_in::mount::AcknowledgeMeridianFlipParams::default(),
        &rmcp::model::RequestId::Number(1),
    ));
    assert_eq!(v["acknowledged"], false);
    assert_eq!(v["state"], "idle");
    assert_eq!(flip.state(), crate::meridian_flip::FlipState::Idle);
    assert!(h.in_flight.is_empty());
}

#[tokio::test]
async fn acknowledge_meridian_flip_while_due_answers_at_once_and_flips_in_the_background() {
    let flip = meridian_flip_state();
    let h = test_handler(mount_registry(
        Arc::new(mount_past_the_meridian_on_pier_west()),
        None,
    ))
    .with_meridian_flip(Some(flip.clone()));
    crate::meridian_flip::MeridianFlipWatch::new(
        flip.clone(),
        h.equipment.clone(),
        h.event_bus.clone(),
    )
    .pass_once()
    .await;
    assert_eq!(flip.state().name(), "due");
    let mut events = h.event_bus.subscribe();

    let v = success_json(h.acknowledge_meridian_flip_inner(
        &super::built_in::mount::AcknowledgeMeridianFlipParams::default(),
        &rmcp::model::RequestId::Number(7),
    ));
    assert_eq!(v["acknowledged"], true);
    let operation_id = v["operation_id"].as_str().unwrap().to_owned();

    // The mock driver moves nothing, so the flip ends failed — under the
    // operation id the acknowledgement answered, unregistered once done.
    let ended = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let envelope = events.recv().await.unwrap();
            if envelope.event == "meridian_flip_complete"
                || envelope.event == "meridian_flip_failed"
            {
                return envelope;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(ended.event, "meridian_flip_failed");
    assert_eq!(ended.operation_id.as_deref(), Some(operation_id.as_str()));
    assert_eq!(flip.state(), crate::meridian_flip::FlipState::Failed);
    tokio::time::timeout(Duration::from_secs(1), async {
        while !h.in_flight.is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

/// While the flip runs it is a gated entry of the registry, which the
/// unsafe transition cancels.
#[tokio::test]
async fn an_acknowledged_flip_is_a_gated_entry_the_unsafe_transition_cancels() {
    let flip = meridian_flip_state();
    let mount = MockTelescope {
        stuck_slewing: true,
        ..mount_past_the_meridian_on_pier_west()
    };
    let h =
        test_handler(mount_registry(Arc::new(mount), None)).with_meridian_flip(Some(flip.clone()));
    // A slewing mount reads not due, so the state is put where a pass
    // that found the flip due would leave it.
    flip.mark_due(crate::meridian_flip::Side::West);
    let mut events = h.event_bus.subscribe();
    success_json(h.acknowledge_meridian_flip_inner(
        &super::built_in::mount::AcknowledgeMeridianFlipParams::default(),
        &rmcp::model::RequestId::Number(9),
    ));
    assert_eq!(h.in_flight.len(), 1);

    // Let the flip reach its slew poll, then sweep.
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if events.recv().await.unwrap().event == "meridian_flip_started" {
                return;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(h.in_flight.cancel_for_safety().await, 1);
    assert!(h.in_flight.is_empty());
    let failed = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let envelope = events.recv().await.unwrap();
            if envelope.event == "meridian_flip_failed" {
                return envelope;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(failed.payload["error"], "cancelled: safety");
}

/// An acknowledgement that lands after the unsafe transition swept the
/// registry starts a flip that is already cancelled: it moves nothing.
#[tokio::test]
async fn an_acknowledgement_after_the_gate_closed_starts_a_cancelled_flip() {
    let flip = meridian_flip_state();
    let safety = Arc::new(crate::safety::SafetyStatus::default());
    safety.set_overall(false);
    let h = test_handler(mount_registry(
        Arc::new(mount_past_the_meridian_on_pier_west()),
        None,
    ))
    .with_safety_status(safety)
    .with_meridian_flip(Some(flip.clone()));
    flip.mark_due(crate::meridian_flip::Side::West);
    let mut events = h.event_bus.subscribe();

    let v = success_json(h.acknowledge_meridian_flip_inner(
        &super::built_in::mount::AcknowledgeMeridianFlipParams::default(),
        &rmcp::model::RequestId::Number(11),
    ));
    assert_eq!(v["acknowledged"], true);

    let ended = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let envelope = events.recv().await.unwrap();
            assert_ne!(
                envelope.event, "meridian_flip_started",
                "a cancelled flip must not start moving the mount"
            );
            if envelope.event == "meridian_flip_failed" {
                return envelope;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(ended.payload["error"], "cancelled: safety");
    assert_eq!(flip.state(), crate::meridian_flip::FlipState::Failed);
}

// --- Mosaics: the writes that would strand a panel's frames (rp.md
// § Mosaics, Writing the block) ---------------------------------------

/// A 1 × 2 mosaic of `main` at `overlap_percent`.
fn one_by_two(overlap_percent: u8) -> rp_targets::Mosaic {
    rp_targets::Mosaic {
        train_id: "main".to_string(),
        columns: 1,
        rows: 2,
        overlap_percent,
        numbers: None,
        anchor: None,
    }
}

/// A `columns` × `rows` mosaic of `main` at 15 %, its cells numbered
/// `numbers` and laid out round `anchor`.
fn numbered_grid(
    columns: u8,
    rows: u8,
    numbers: &[u16],
    anchor: Option<u16>,
) -> rp_targets::Mosaic {
    rp_targets::Mosaic {
        columns,
        rows,
        numbers: Some(numbers.to_vec()),
        anchor,
        ..one_by_two(15)
    }
}

/// The planned target `test-field` with the block `mosaic`.
fn field_as(mosaic: Option<rp_targets::Mosaic>) -> rp_targets::Target {
    rp_targets::Target {
        mosaic,
        ..test_store_target(
            "Test Field",
            0.0,
            0.0,
            Some(-90.0),
            vec![store_goal("Red", 120, 1)],
        )
    }
}

/// The path of a Light frame of `slug`, taken as the `index`th.
fn light_frame(slug: &str, index: u32) -> String {
    format!("{slug}/2026-07-30/Light/{slug}_Red_1x1_{index:04}_2m_fpos_1_-10C_aaaaaaa{index}.fits")
}

fn panel_slug(text: &str) -> rp_targets::TargetSlug {
    rp_targets::TargetSlug::new(text).unwrap()
}

/// A target with Light frames under its own slug cannot become a mosaic
/// without an anchor panel: no panel would count them.
#[tokio::test]
async fn a_target_with_light_frames_cannot_become_a_mosaic_without_an_anchor() {
    let (h, dir) = handler_with_planned_target().await;
    let (single, mosaic) = (field_as(None), field_as(Some(one_by_two(15))));
    let moving = h.check_mosaic_change(Some(&single), &mosaic).await.unwrap();
    assert_eq!(moving, None);
    seed_frame(&dir, &light_frame("test-field", 1), None);
    let err = h
        .check_mosaic_change(Some(&single), &mosaic)
        .await
        .unwrap_err();
    assert_eq!(
        err,
        "mosaic: `test-field` has 1 Light frames under its own slug, which no panel of a \
         mosaic counts; make the mosaic a new target beside it"
    );
}

/// With an anchor panel its frames move into the panel's slug.
#[tokio::test]
async fn a_target_with_light_frames_becomes_a_mosaic_round_its_anchor_by_moving_them() {
    let (h, dir) = handler_with_planned_target().await;
    seed_frame(&dir, &light_frame("test-field", 1), None);
    seed_frame(&dir, &light_frame("test-field", 2), None);
    let grown = field_as(Some(numbered_grid(1, 2, &[2, 1], Some(1))));
    let moving = h
        .check_mosaic_change(Some(&field_as(None)), &grown)
        .await
        .unwrap();
    assert_eq!(
        moving,
        Some(SlugMove {
            from: panel_slug("test-field"),
            to: panel_slug("test-field--p1"),
            light_frames: 2,
        })
    );
}

/// A mosaic cleared to a single frame keeps its anchor panel's frames by
/// moving them back, and no other panel's.
#[tokio::test]
async fn a_mosaic_is_cleared_to_its_anchor_while_no_other_panel_has_frames() {
    let (h, dir) = handler_with_planned_target().await;
    seed_frame(&dir, &light_frame("test-field--p1", 1), None);
    let single = field_as(None);
    let anchored = field_as(Some(numbered_grid(1, 2, &[1, 2], Some(1))));
    let moving = h
        .check_mosaic_change(Some(&anchored), &single)
        .await
        .unwrap();
    assert_eq!(
        moving,
        Some(SlugMove {
            from: panel_slug("test-field--p1"),
            to: panel_slug("test-field"),
            light_frames: 1,
        })
    );
    let unanchored = field_as(Some(one_by_two(15)));
    let err = h
        .check_mosaic_change(Some(&unanchored), &single)
        .await
        .unwrap_err();
    assert!(
        err.contains("a single frame counts no panel's frames"),
        "{err}"
    );

    seed_frame(&dir, &light_frame("test-field--p2", 2), None);
    let err = h
        .check_mosaic_change(Some(&anchored), &single)
        .await
        .unwrap_err();
    assert!(
        err.contains("have Light frames (test-field--p2: 1); a single frame counts its anchor"),
        "{err}"
    );
}

/// A grid grown over frames a deleted mosaic left under a new panel's slug
/// is refused as making the mosaic is, and its own panels' frames are not
/// taken for such frames.
#[tokio::test]
async fn a_grid_grown_onto_frames_left_under_a_new_panels_slug_is_refused() {
    let (h, dir) = handler_with_planned_target().await;
    seed_frame(&dir, &light_frame("test-field--p2", 1), None);
    let before = field_as(Some(one_by_two(15)));
    let grown = field_as(Some(numbered_grid(2, 2, &[3, 1, 4, 2], None)));
    h.check_mosaic_change(Some(&before), &grown).await.unwrap();
    seed_frame(&dir, &light_frame("test-field--p3", 2), None);
    let err = h
        .check_mosaic_change(Some(&before), &grown)
        .await
        .unwrap_err();
    assert!(
        err.contains("already hold Light frames (test-field--p3: 1)"),
        "{err}"
    );
}

/// A stored target whose slug has a panel's shape keeps its own row: a
/// mosaic whose panel would take that slug is refused.
#[tokio::test]
async fn a_mosaic_whose_panel_slug_names_a_stored_target_is_refused() {
    let (h, _dir) = handler_with_store_target(test_store_target(
        "Test Field--p1",
        0.0,
        0.0,
        Some(-90.0),
        vec![store_goal("Red", 120, 1)],
    ))
    .await;
    for mosaic in [one_by_two(15), numbered_grid(1, 2, &[1, 2], Some(1))] {
        let err = h
            .check_mosaic_change(None, &field_as(Some(mosaic)))
            .await
            .unwrap_err();
        assert!(
            err.contains("`test-field--p1` is the slug of a target of its own"),
            "{err}"
        );
    }
}

/// A deleted mosaic's frames stay under its panels' slugs; a new mosaic
/// of the same slug would count them toward panels that may lie elsewhere,
/// its anchor panel among them.
#[tokio::test]
async fn a_new_mosaic_does_not_adopt_frames_left_under_its_panels_slugs() {
    let (h, dir) = handler_with_planned_target().await;
    seed_frame(&dir, &light_frame("test-field--p2", 1), None);
    for mosaic in [one_by_two(15), numbered_grid(1, 2, &[1, 2], Some(2))] {
        let err = h
            .check_mosaic_change(None, &field_as(Some(mosaic)))
            .await
            .unwrap_err();
        assert!(
            err.contains(
                "the slugs of `test-field`'s panels already hold Light frames (test-field--p2: 1)"
            ),
            "{err}"
        );
    }
}

/// Only Light frames are stranded: a calibration frame filed under the
/// target's slug counts toward no goal either way.
#[tokio::test]
async fn a_targets_calibration_frames_do_not_keep_it_from_becoming_a_mosaic() {
    let (h, dir) = handler_with_planned_target().await;
    seed_frame(
        &dir,
        "test-field/2026-07-30/Flat/test-field_Red_1x1_0001_2s_fpos_1_-10C_aaaaaaa1.fits",
        None,
    );
    h.check_mosaic_change(None, &field_as(Some(one_by_two(15))))
        .await
        .unwrap();
}

/// While panels have Light frames, a write keeps each one's number, field
/// and place, and is accepted for everything else.
#[tokio::test]
async fn a_grid_keeps_the_panels_that_have_frames_at_their_places() {
    let anchored = || numbered_grid(1, 2, &[1, 2], Some(1));
    let centred = || one_by_two(15);
    let wide = |mosaic| rp_targets::Mosaic {
        train_id: "wide".to_string(),
        ..mosaic
    };
    let (every, second): (&[u32], &[u32]) = (&[1, 2], &[2]);
    for (what, before, after, panels, refused) in [
        // Accepted: the grid grown on any side, or shrunk, round the panels.
        (
            "grown on top",
            anchored(),
            numbered_grid(1, 3, &[3, 1, 2], Some(1)),
            every,
            None,
        ),
        (
            "grown to the left",
            anchored(),
            numbered_grid(2, 2, &[3, 1, 4, 2], Some(1)),
            every,
            None,
        ),
        (
            "grown without an anchor",
            centred(),
            numbered_grid(1, 3, &[3, 1, 2], None),
            every,
            None,
        ),
        (
            "shrunk past a panel without frames",
            numbered_grid(1, 3, &[1, 2, 3], None),
            numbered_grid(1, 2, &[2, 3], None),
            second,
            None,
        ),
        ("a new overlap", centred(), one_by_two(30), every, None),
        (
            "grown without numbers round an anchor, which fixes its place",
            rp_targets::Mosaic {
                anchor: Some(1),
                ..one_by_two(15)
            },
            rp_targets::Mosaic {
                rows: 3,
                anchor: Some(1),
                ..one_by_two(15)
            },
            every,
            None,
        ),
        // Refused.
        (
            "grown with neither numbers nor an anchor",
            one_by_two(15),
            rp_targets::Mosaic {
                rows: 3,
                ..one_by_two(15)
            },
            every,
            Some("does not say which cell each panel has"),
        ),
        (
            "shrunk with neither numbers nor an anchor",
            rp_targets::Mosaic {
                rows: 3,
                ..one_by_two(15)
            },
            one_by_two(15),
            second,
            Some("does not say which cell each panel has"),
        ),
        (
            "another train",
            anchored(),
            wide(anchored()),
            second,
            Some("a new train_id"),
        ),
        (
            "a panel's number gone",
            anchored(),
            numbered_grid(1, 2, &[1, 3], Some(1)),
            second,
            Some("the new grid has no panel 2"),
        ),
        (
            "the anchor dropped",
            anchored(),
            centred(),
            second,
            Some("a new anchor, or none"),
        ),
        (
            "another anchor",
            anchored(),
            numbered_grid(1, 2, &[1, 2], Some(2)),
            second,
            Some("a new anchor, or none"),
        ),
        (
            "two panels swapped",
            centred(),
            numbered_grid(1, 2, &[2, 1], None),
            every,
            Some("from its place among the others"),
        ),
        (
            "a row for a column",
            centred(),
            numbered_grid(2, 1, &[1, 2], None),
            every,
            Some("from its place among the others"),
        ),
        (
            "the numbers it had left out",
            numbered_grid(2, 2, &[3, 1, 4, 2], None),
            rp_targets::Mosaic {
                columns: 2,
                ..one_by_two(15)
            },
            every,
            Some("from its place among the others"),
        ),
        // The anchor holds the grid's place, frames under it or not.
        (
            "a panel moved round an anchor without frames",
            anchored(),
            numbered_grid(1, 2, &[2, 1], Some(1)),
            second,
            Some("from its place among the others"),
        ),
    ] {
        let (h, dir) = handler_with_planned_target().await;
        let (before, after) = (field_as(Some(before)), field_as(Some(after)));
        // No panel has frames: every change is accepted.
        let moving = h.check_mosaic_change(Some(&before), &after).await.unwrap();
        assert_eq!(moving, None, "{what}");
        for panel in panels {
            seed_frame(
                &dir,
                &light_frame(&format!("test-field--p{panel}"), *panel),
                None,
            );
        }
        let checked = h.check_mosaic_change(Some(&before), &after).await;
        match refused {
            None => assert_eq!(checked, Ok(None), "{what}"),
            Some(why) => {
                let err = checked.unwrap_err();
                assert!(err.contains("test-field--p2: 1"), "{what}: {err}");
                assert!(err.contains(why), "{what}: {err}");
                assert!(err.contains("a new target beside it"), "{what}: {err}");
            }
        }
    }
}

/// `main` with a rotator before its camera, mounted at 0° unless turned.
fn rotator_trains() -> crate::equipment::trains::TrainModel {
    let equipment: crate::config::EquipmentConfig = serde_json::from_value(serde_json::json!({
        "cameras": [{"id": "cam", "alpaca_url": "http://localhost:1"}],
        "rotators": [{"id": "rot", "alpaca_url": "http://localhost:1"}],
        "optical_trains": [
            {"id": "main", "focal_length_mm": 530.0, "devices": ["rot", "cam"]}
        ]
    }))
    .unwrap();
    crate::equipment::trains::TrainModel::try_from_equipment(&equipment).unwrap()
}

/// A new angle that runs the grid's cells from another corner would give
/// each number to the opposite cell's place. On a train without a rotator
/// the target's angle turns nothing.
#[tokio::test]
async fn an_angle_that_numbers_the_cells_from_another_corner_is_refused_over_frames() {
    let at = |angle: f64| rp_targets::Target {
        position_angle_degrees: Some(angle),
        ..field_as(Some(one_by_two(15)))
    };
    let (h, dir) = handler_with_planned_target().await;
    let turning = h.clone().with_trains(rotator_trains());
    let fixed = h.clone().with_trains(cam_trains(530.0));
    turning
        .check_mosaic_change(Some(&at(80.0)), &at(100.0))
        .await
        .unwrap();
    seed_frame(&dir, &light_frame("test-field--p1", 1), None);
    let err = turning
        .check_mosaic_change(Some(&at(80.0)), &at(100.0))
        .await
        .unwrap_err();
    assert!(err.contains("the new position_angle_degrees"), "{err}");
    turning
        .check_mosaic_change(Some(&at(80.0)), &at(60.0))
        .await
        .unwrap();
    fixed
        .check_mosaic_change(Some(&at(80.0)), &at(100.0))
        .await
        .unwrap();
    // A train rp does not have, as `h` has none, may turn its camera.
    h.check_mosaic_change(Some(&at(80.0)), &at(100.0))
        .await
        .unwrap_err();
}

/// Frames under the mosaic's own slug strand nothing a grid change
/// could, so they do not keep a grid.
#[tokio::test]
async fn frames_under_a_mosaics_own_slug_do_not_keep_its_grid() {
    let (h, dir) = handler_with_planned_target().await;
    seed_frame(&dir, &light_frame("test-field", 1), None);
    let taller = rp_targets::Mosaic {
        rows: 3,
        ..one_by_two(15)
    };
    h.check_mosaic_change(
        Some(&field_as(Some(one_by_two(15)))),
        &field_as(Some(taller)),
    )
    .await
    .unwrap();
}

// --- Mosaics: moving a target's frames, and the target's lock (rp.md
// § Mosaics, Renaming the target's frames and The target's lock) -------

/// A handler whose one camera ends the train `main` of known field, with
/// `target` in a store beside the frames it writes under the documented
/// naming patterns.
async fn mosaic_capture_handler(
    cam: Arc<MockCamera>,
    target: rp_targets::Target,
) -> (McpHandler, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let store = rp_targets::RedbTargetStore::open(dir.path().join("targets.redb"))
        .await
        .unwrap();
    let store: Arc<dyn rp_targets::TargetStore> = Arc::new(store);
    store.upsert_target(target).await.unwrap();
    let handler = McpHandler::new(
        Arc::new(camera_registry(cam)),
        Arc::new(crate::events::EventBus::from_config(&[], None).unwrap()),
        SessionConfig {
            data_directory: dir.path().to_string_lossy().to_string(),
        },
        ImageCache::new(64, 4, dir.path().to_path_buf(), 3),
        Some(test_site()),
    )
    .with_trains(cam_trains(530.0))
    .with_target_store(Some(store), crate::config::TargetStoreConfig::default())
    .with_naming_templates(Some(Arc::new(test_naming_templates())));
    (handler, dir)
}

/// `update_target` of `test-field` with `fields`.
async fn update_field(
    h: &McpHandler,
    fields: serde_json::Value,
) -> Result<CallToolResult, rmcp::ErrorData> {
    let mut params = serde_json::json!({ "slug": "test-field" });
    params
        .as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    h.update_target(Parameters(serde_json::from_value(params).unwrap()))
        .await
}

/// A 1 × 2 grid grown round the target's own frame, as `update_target`
/// takes it.
fn grown_block() -> serde_json::Value {
    serde_json::json!({
        "mosaic": {
            "train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15,
            "numbers": [1, 2], "anchor": 1
        }
    })
}

/// A Light capture of `target`, which writes one frame.
fn light_capture(target: &str) -> CaptureParams {
    CaptureParams {
        target: Some(target.to_string()),
        frame_type: Some(rp_vocabulary::FrameType::Light),
        ..plain_capture_params()
    }
}

async fn capture_light(h: &McpHandler, target: &str) -> serde_json::Value {
    let answer = h
        .capture_inner(light_capture(target), None, &Cancel::never())
        .await
        .unwrap();
    success_json(answer)
}

/// The names of the frames under `slug`, on any night, and of the files
/// beside them.
fn files_under(dir: &tempfile::TempDir, slug: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut directories = vec![dir.path().join(slug)];
    while let Some(directory) = directories.pop() {
        let Ok(entries) = std::fs::read_dir(directory) else {
            continue;
        };
        for entry in entries {
            let path = entry.unwrap().path();
            if path.is_dir() {
                directories.push(path);
            } else {
                names.push(path.file_name().unwrap().to_str().unwrap().to_string());
            }
        }
    }
    names.sort();
    names
}

async fn read_field(h: &McpHandler) -> serde_json::Value {
    let read = h
        .get_target(Parameters(GetTargetParams {
            slug: "test-field".into(),
        }))
        .await;
    ok_json(read)
}

#[tokio::test]
async fn update_target_grows_a_target_with_frames_into_a_mosaic_and_back() {
    let (h, dir) = mosaic_capture_handler(Arc::new(MockCamera::default()), field_as(None)).await;
    seed_frame(&dir, &light_frame("test-field", 1), None);
    seed_frame(&dir, &light_frame("test-field", 2), None);
    let v = read_field(&h).await;
    assert_eq!(v["light_frames"], 2, "a single target carries its own: {v}");

    ok_json(update_field(&h, grown_block()).await);
    assert_eq!(files_under(&dir, "test-field"), Vec::<String>::new());
    assert_eq!(files_under(&dir, "test-field--p1").len(), 2);
    let v = read_field(&h).await;
    assert_eq!(v.get("light_frames"), None, "{v}");
    let panels = v["panels"].as_array().unwrap();
    assert_eq!(panels.len(), 2, "{v}");
    assert_eq!(panels[0]["anchor"], true);
    assert_eq!(panels[0]["light_frames"], 2);
    assert_eq!(panels[0]["progress"][0]["good"], 2);
    assert_eq!(panels[0]["coord"], v["target"]["coord"]);
    assert_eq!(panels[1].get("anchor"), None);
    assert_eq!(panels[1]["light_frames"], 0);

    ok_json(update_field(&h, serde_json::json!({ "mosaic": null })).await);
    assert_eq!(files_under(&dir, "test-field").len(), 2);
    assert_eq!(files_under(&dir, "test-field--p1"), Vec::<String>::new());
    assert_eq!(read_field(&h).await["light_frames"], 2);
}

/// Only `update_target` moves frames: an add that would need a move is
/// refused, whether it edits the row in place or re-adopts frames a
/// deleted target left.
#[tokio::test]
async fn add_target_never_moves_frames() {
    let (h, dir) = mosaic_capture_handler(Arc::new(MockCamera::default()), field_as(None)).await;
    seed_frame(&dir, &light_frame("test-field", 1), None);
    let add = |mosaic: serde_json::Value| {
        let mut params = serde_json::json!({
            "display_name": "Test Field", "ra_hours": 0.0, "dec_degrees": 0.0
        });
        if !mosaic.is_null() {
            params["mosaic"] = mosaic;
        }
        h.add_target(Parameters(serde_json::from_value(params).unwrap()))
    };
    let grown = || grown_block()["mosaic"].clone();
    assert_tool_error(add(grown()).await, "with update_target");
    assert_eq!(files_under(&dir, "test-field").len(), 1);

    // Cleared by an add that names no mosaic: its frames would move back.
    ok_json(update_field(&h, grown_block()).await);
    assert_tool_error(add(serde_json::Value::Null).await, "with update_target");
    assert_eq!(files_under(&dir, "test-field--p1").len(), 1);
    ok_json(update_field(&h, serde_json::json!({ "mosaic": null })).await);

    ok_json(
        h.delete_target(Parameters(DeleteTargetParams {
            slug: "test-field".into(),
        }))
        .await,
    );
    assert_tool_error(add(grown()).await, "with update_target");
    let v = ok_json(add(serde_json::Value::Null).await);
    assert_eq!(v["created"], true, "a single frame re-adopts them: {v}");
}

/// An add chooses its slug before it holds the slug's lock: one another
/// add takes in between is that target's, and the add chooses again.
#[tokio::test]
async fn an_add_whose_slug_another_takes_first_takes_the_next() {
    let (h, _dir) = mosaic_capture_handler(Arc::new(MockCamera::default()), field_as(None)).await;
    let other = panel_slug("m31");
    let held = h.target_locks.alone(&other).await;
    let adding = {
        let h = h.clone();
        tokio::spawn(async move {
            let params = serde_json::json!({
                "display_name": "M31", "ra_hours": 0.712, "dec_degrees": 41.269
            });
            h.add_target(Parameters(serde_json::from_value(params).unwrap()))
                .await
        })
    };
    assert_waits(&adding, "the add wrote a slug another write holds").await;
    let store = h.target_store.clone().unwrap();
    let elsewhere = test_store_target("M31", 12.0, 0.0, None, vec![]);
    store.upsert_target(elsewhere.clone()).await.unwrap();
    drop(held);
    let v = ok_json(ended(adding).await);
    assert_eq!(v["slug"], "m31-2");
    assert_eq!(v["created"], true);
    let kept = store.get_target(&other).await.unwrap().unwrap();
    assert_eq!(kept.coord, elsewhere.coord);
}

/// An import refreshes the row as it stands once it holds the target's
/// lock, so a mosaic made while it waited stays.
#[tokio::test]
async fn an_import_refreshes_the_row_as_a_write_before_it_left_it() {
    let mut pending = field_as(None);
    pending.active = false;
    pending.updated_by = "bridge".to_string();
    let (h, _dir) = mosaic_capture_handler(Arc::new(MockCamera::default()), pending.clone()).await;
    let held = h.target_locks.alone(&pending.slug).await;
    let importing = {
        let h = h.clone();
        tokio::spawn(async move {
            let params = serde_json::json!({
                "ra_hours": 0.0, "dec_degrees": 0.001,
                "source": {
                    "kind": "bridge", "client": "192.0.2.10:52441",
                    "received_at": "2026-08-01T00:00:00Z"
                }
            });
            h.add_target(Parameters(serde_json::from_value(params).unwrap()))
                .await
        })
    };
    assert_waits(&importing, "the import wrote a row another write holds").await;
    let store = h.target_store.clone().unwrap();
    pending.mosaic = Some(one_by_two(15));
    store.upsert_target(pending.clone()).await.unwrap();
    drop(held);
    let v = ok_json(ended(importing).await);
    assert_eq!(v["created"], false, "{v}");
    let row = store.get_target(&pending.slug).await.unwrap().unwrap();
    assert_eq!(row.mosaic, pending.mosaic);
    assert_eq!(row.coord.dec_degrees(), 0.001);
}

/// A run that chose the target before it grew goes on in the anchor
/// panel, and one that chose the anchor panel before the target shrank
/// goes on in the target.
#[tokio::test]
async fn a_light_capture_follows_its_target_into_the_anchor_panel_and_back() {
    let (h, dir) = mosaic_capture_handler(Arc::new(MockCamera::default()), field_as(None)).await;
    capture_light(&h, "test-field").await;
    ok_json(update_field(&h, grown_block()).await);

    let answer = capture_light(&h, "test-field").await;
    let document = h
        .image_cache
        .resolve_document(answer["document_id"].as_str().unwrap())
        .await
        .unwrap()
        .document;
    let target = document.target.unwrap();
    assert_eq!(target.slug, "test-field--p1");
    assert_eq!(target.mosaic.unwrap().panel, 1);
    let v = read_field(&h).await;
    assert_eq!(v["panels"][0]["light_frames"], 2, "{v}");

    ok_json(update_field(&h, serde_json::json!({ "mosaic": null })).await);
    capture_light(&h, "test-field--p1").await;
    assert_eq!(read_field(&h).await["light_frames"], 3);
    assert_eq!(files_under(&dir, "test-field--p1"), Vec::<String>::new());
    let recorded = h
        .record_exposure(Parameters(RecordExposureParams {
            target: "test-field--p1".into(),
            filter: None,
        }))
        .await;
    assert_eq!(ok_json(recorded)["target"], "test-field");
    // Another panel of the mosaic it was points elsewhere.
    let other = h
        .capture_inner(light_capture("test-field--p2"), None, &Cancel::never())
        .await;
    assert_tool_error(other, "unknown target 'test-field--p2'");
}

/// A mosaic without an anchor panel has none standing where its own slug
/// points.
#[tokio::test]
async fn a_light_capture_naming_a_mosaic_without_an_anchor_is_refused() {
    let cam = Arc::new(MockCamera::default());
    let mosaic = numbered_grid(1, 2, &[4, 2], None);
    let (h, _dir) = mosaic_capture_handler(cam.clone(), field_as(Some(mosaic))).await;
    let result = h
        .capture_inner(light_capture("test-field"), None, &Cancel::never())
        .await;
    assert_tool_error(result, "name a panel, such as 'test-field--p4'");
    assert_eq!(calls(&cam.start_exposure_calls), 0);
}

/// Panics with `what` if `task` ends within a window long enough for it to
/// have run.
async fn assert_waits<T>(task: &tokio::task::JoinHandle<T>, what: &str) {
    for _ in 0..40 {
        assert!(!task.is_finished(), "{what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn ended<T>(task: tokio::task::JoinHandle<T>) -> T {
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("the task did not end")
        .unwrap()
}

/// A write that moves the frames waits for a capture in flight, so the
/// frame that capture writes is moved with the rest; one that leaves the
/// mosaic and the angle as they are goes on beside it.
#[tokio::test]
async fn a_write_that_moves_the_frames_waits_for_a_capture_in_flight() {
    let (h, dir) = mosaic_capture_handler(Arc::new(MockCamera::default()), field_as(None)).await;
    // The frame is downloaded and cannot be written until this is let go.
    let unwritten = h.frame_writes.order("cam").lock_owned().await;
    let capture = {
        let h = h.clone();
        tokio::spawn(async move { capture_light(&h, "test-field").await })
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        while h.image_cache.writing().paths().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the downloaded frame was never entered as being written");

    ok_json(update_field(&h, serde_json::json!({ "notes": "clouds at two" })).await);
    let growing = {
        let h = h.clone();
        tokio::spawn(async move { update_field(&h, grown_block()).await })
    };
    assert_waits(&growing, "the frames moved under a capture in flight").await;

    drop(unwritten);
    ended(capture).await;
    ok_json(ended(growing).await);
    assert_eq!(files_under(&dir, "test-field"), Vec::<String>::new());
    // The frame and its sidecar.
    assert_eq!(files_under(&dir, "test-field--p1").len(), 2);
}

/// A capture that comes during a move waits for it, and resolves its slug
/// after it: its frame is the anchor panel's.
#[tokio::test]
async fn a_capture_that_comes_during_a_move_resolves_its_slug_after_it() {
    let cam = Arc::new(MockCamera::default());
    let (h, dir) = mosaic_capture_handler(cam.clone(), field_as(None)).await;
    let moving = h.target_locks.alone(&panel_slug("test-field")).await;
    let capture = {
        let h = h.clone();
        tokio::spawn(async move { capture_light(&h, "test-field").await })
    };
    assert_waits(&capture, "a capture resolved its slug during a move").await;
    assert_eq!(calls(&cam.start_exposure_calls), 0);
    let grown = field_as(Some(numbered_grid(1, 2, &[1, 2], Some(1))));
    let store = h.target_store.clone().unwrap();
    store.upsert_target(grown).await.unwrap();
    drop(moving);
    ended(capture).await;
    assert_eq!(files_under(&dir, "test-field"), Vec::<String>::new());
    assert_eq!(files_under(&dir, "test-field--p1").len(), 2);
}

/// A capture cancelled while it waits for a move answers at once.
#[tokio::test]
async fn a_capture_cancelled_while_a_move_holds_its_target_ends() {
    let (h, _dir) = mosaic_capture_handler(Arc::new(MockCamera::default()), field_as(None)).await;
    let _moving = h.target_locks.alone(&panel_slug("test-field")).await;
    let cancel = Cancel::never();
    cancel.cancel(super::inflight::CancelReason::ClientDisconnected);
    let result = h
        .capture_inner(light_capture("test-field"), None, &cancel)
        .await;
    assert_tool_error(result, "cancelled");
}

/// A frame's solve reads its files after the capture has answered, so it
/// holds the target's lock until it ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_that_moves_the_frames_waits_for_a_frames_solve() {
    let (solve_ends, solving) = std::sync::mpsc::channel::<()>();
    let solving = std::sync::Mutex::new(solving);
    let mut solver = MockPlateSolveClient::new();
    solver.expect_solve().times(1).returning(move |_| {
        let _ = solving.lock().unwrap().recv();
        Ok(solution_on_scale())
    });
    let (h, dir) = mosaic_capture_handler(Arc::new(MockCamera::default()), field_as(None)).await;
    let h = h.with_plate_solver(Some(Arc::new(solver)), None);
    let answer = h
        .capture_inner(
            CaptureParams {
                solve: true,
                ..light_capture("test-field")
            },
            None,
            &Cancel::never(),
        )
        .await
        .unwrap();
    let document_id = success_json(answer)["document_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let growing = {
        let h = h.clone();
        tokio::spawn(async move { update_field(&h, grown_block()).await })
    };
    assert_waits(&growing, "the frames moved under a solve in progress").await;
    solve_ends.send(()).unwrap();
    ok_json(ended(growing).await);
    // The solution went to the sidecar before the move took it along.
    assert_eq!(files_under(&dir, "test-field"), Vec::<String>::new());
    let resolved = h.image_cache.resolve_document(&document_id).await.unwrap();
    assert!(resolved.document.sections.contains_key("wcs"));
}

/// A frame's measurement reads its files and writes its sidecar after the
/// capture has answered, so it holds the target's lock until it ends.
#[tokio::test]
async fn a_frames_measurement_holds_its_targets_lock() {
    let (h, _dir) = mosaic_capture_handler(Arc::new(MockCamera::default()), field_as(None)).await;
    // The measurement waits here to look its frame up.
    let names = h.image_cache.hold_names().await;
    let answer = h
        .capture_inner(
            CaptureParams {
                measure: Some(
                    serde_json::from_value(serde_json::json!({ "min_area": 5, "max_area": 500 }))
                        .unwrap(),
                ),
                ..light_capture("test-field")
            },
            None,
            &Cancel::never(),
        )
        .await;
    ok_json(answer);
    let alone = {
        let h = h.clone();
        tokio::spawn(async move {
            let _alone = h.target_locks.alone(&panel_slug("test-field")).await;
        })
    };
    assert_waits(&alone, "a measurement in progress held no lock").await;
    drop(names);
    ended(alone).await;
}

/// The highlight of a frame's target is replaced once the frame is solved,
/// in the sidecar the frame has then, so its measurement holds the target's
/// lock for that after the solve has let go of it. The solve is stopped at
/// its event, where it has let go and has not told of its solution yet.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_highlight_still_to_be_replaced_holds_its_targets_lock() {
    let (solve_ends, solving) = std::sync::mpsc::channel::<()>();
    let solving = std::sync::Mutex::new(solving);
    let mut solver = MockPlateSolveClient::new();
    solver.expect_solve().times(1).returning(move |_| {
        let _ = solving.lock().unwrap().recv();
        Ok(solution_on_scale())
    });
    let (h, _dir) = mosaic_capture_handler(Arc::new(MockCamera::default()), field_as(None)).await;
    let h = h.with_plate_solver(Some(Arc::new(solver)), None);
    let mut rx = h.event_bus.subscribe();
    let measure = serde_json::json!({ "min_area": 5, "max_area": 500 });
    let answer = h
        .capture_inner(
            CaptureParams {
                measure: Some(serde_json::from_value(measure).unwrap()),
                solve: true,
                ..light_capture("test-field")
            },
            None,
            &Cancel::never(),
        )
        .await;
    ok_json(answer);
    let measured = event_named(&mut rx, "frame_measured").await;
    assert_eq!(measured.payload["error"], serde_json::json!(null));

    let (held, holding) = std::sync::mpsc::channel::<()>();
    let (let_go, letting_go) = std::sync::mpsc::channel::<()>();
    let bus = h.event_bus.clone();
    let emits = std::thread::spawn(move || {
        let _emits = bus.hold_emits();
        held.send(()).unwrap();
        letting_go.recv().unwrap();
    });
    holding.recv().unwrap();
    solve_ends.send(()).unwrap();
    assert!(the_lane_frees(|| h.frame_writes.start_solving("cam").is_some()).await);
    let alone = {
        let h = h.clone();
        tokio::spawn(async move {
            let _alone = h.target_locks.alone(&panel_slug("test-field")).await;
        })
    };
    assert_waits(
        &alone,
        "the lock was free before the highlight was replaced",
    )
    .await;
    let_go.send(()).unwrap();
    emits.join().unwrap();
    ended(alone).await;
}

/// A target removed while a frame of it exposes changes nothing about the
/// frame, so the delete does not wait for it; but a move of its frames that
/// was cut short is settled while the row is there to judge it by.
#[tokio::test]
async fn delete_target_goes_on_beside_a_capture_and_settles_a_move_cut_short() {
    let delete = |h: McpHandler| async move {
        h.delete_target(Parameters(DeleteTargetParams {
            slug: "test-field".into(),
        }))
        .await
    };
    let grown = field_as(Some(numbered_grid(1, 2, &[1, 2], Some(1))));
    let (h, _dir) = mosaic_capture_handler(Arc::new(MockCamera::default()), grown.clone()).await;
    let capturing = h.target_locks.together(&panel_slug("test-field--p1")).await;
    let deleted = ended(tokio::spawn(delete(h.clone()))).await;
    assert_eq!(ok_json(deleted)["deleted"], true);
    drop(capturing);

    // The row says the move is made, so its last file goes to the panel.
    let (h, dir) = mosaic_capture_handler(Arc::new(MockCamera::default()), grown).await;
    seed_frame(&dir, &light_frame("test-field", 1), None);
    let journal = dir.path().join("targets.redb.test-field.move.json");
    std::fs::write(
        &journal,
        serde_json::json!({
            "target": "test-field",
            "mosaic": grown_block()["mosaic"],
            "files": [{
                "from": light_frame("test-field", 1), "to": light_frame("test-field--p1", 1)
            }]
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(ok_json(delete(h).await)["deleted"], true);
    assert!(!journal.exists());
    assert_eq!(files_under(&dir, "test-field--p1").len(), 1);
}

/// `record_grading` of `document_id` with `grade`.
async fn record_grade(
    h: &McpHandler,
    document_id: &str,
    grade: serde_json::Value,
) -> Result<CallToolResult, rmcp::ErrorData> {
    let params = serde_json::json!({ "document_id": document_id, "grade": grade });
    h.record_grading(Parameters(serde_json::from_value(params).unwrap()))
        .await
}

/// The sidecar of the one frame under `slug`.
fn only_sidecar(dir: &tempfile::TempDir, slug: &str) -> ExposureDocument {
    let night = std::fs::read_dir(dir.path().join(slug))
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    let sidecar = std::fs::read_dir(night.path().join("Light"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .unwrap();
    ExposureDocument::read_sidecar_sync(&sidecar).unwrap()
}

/// The sidecar and the record `rp` holds in memory are one record, and a
/// grade replaces the one before it whole.
#[tokio::test]
async fn a_grade_is_stored_in_the_sidecar_and_in_memory_replacing_an_earlier_one() {
    let (h, dir) = mosaic_capture_handler(Arc::new(MockCamera::default()), field_as(None)).await;
    let answer = capture_light(&h, "test-field").await;
    let document_id = answer["document_id"].as_str().unwrap();
    let first = serde_json::json!({ "transparency": 0.5, "hfr_ratio": 1.0 });
    assert_eq!(
        ok_json(record_grade(&h, document_id, first).await),
        serde_json::json!({
            "document_id": document_id, "verdict": "rejected", "failing": ["transparency"],
            "fits_header": "written"
        })
    );
    let second = serde_json::json!({ "no_transparency": "short_run" });
    assert_eq!(
        ok_json(record_grade(&h, document_id, second).await),
        serde_json::json!({
            "document_id": document_id, "verdict": "good", "failing": [], "fits_header": "written"
        })
    );

    let cached = h.image_cache.get(document_id).unwrap();
    let held = cached.document.read().await.sections["grading"].clone();
    assert_eq!(only_sidecar(&dir, "test-field").sections["grading"], held);
    assert_eq!(held["no_transparency"], "short_run");
    assert_eq!(held["transparency"], serde_json::Value::Null);
    assert_eq!(held["hfr_ratio"], serde_json::Value::Null);
    let graded_at: jiff::Timestamp = held["graded_at"].as_str().unwrap().parse().unwrap();
    assert!(graded_at <= jiff::Timestamp::now());
}

/// A frame taken for a target that grew into a mosaic still names the
/// target, and a panel's names the panel: both are the mosaic's frames.
#[tokio::test]
async fn a_panels_frame_is_judged_at_its_mosaics_thresholds() {
    let (h, _dir) = mosaic_capture_handler(
        Arc::new(MockCamera::default()),
        rp_targets::Target {
            grading: Some(rp_targets::GradingThresholds {
                min_transparency: Some(0.4),
                ..Default::default()
            }),
            ..field_as(Some(one_by_two(15)))
        },
    )
    .await;
    let answer = capture_light(&h, "test-field--p2").await;
    let document_id = answer["document_id"].as_str().unwrap();
    for (transparency, verdict) in [(0.5, "good"), (0.3, "rejected")] {
        let grade = serde_json::json!({ "transparency": transparency });
        let answer = ok_json(record_grade(&h, document_id, grade).await);
        assert_eq!(answer["verdict"], verdict, "{transparency}");
    }
}

/// The grade is stored all the same, so the night it belongs to can be
/// graded whole.
#[tokio::test]
async fn a_frame_of_a_deleted_target_is_judged_at_the_configs_thresholds() {
    let (mut h, _dir) = mosaic_capture_handler(
        Arc::new(MockCamera::default()),
        rp_targets::Target {
            grading: Some(rp_targets::GradingThresholds {
                min_transparency: Some(0.4),
                ..Default::default()
            }),
            ..field_as(None)
        },
    )
    .await;
    h.target_store_defaults.default_grading = Some(rp_targets::GradingThresholds {
        min_transparency: Some(0.6),
        ..Default::default()
    });
    let answer = capture_light(&h, "test-field").await;
    let document_id = answer["document_id"].as_str().unwrap();
    let grade = || serde_json::json!({ "transparency": 0.5 });
    let own = ok_json(record_grade(&h, document_id, grade()).await);
    assert_eq!(own["verdict"], "good");
    let deleted = h.delete_target(Parameters(DeleteTargetParams {
        slug: "test-field".into(),
    }));
    assert_eq!(ok_json(deleted.await)["deleted"], true);
    let config = ok_json(record_grade(&h, document_id, grade()).await);
    assert_eq!(config["verdict"], "rejected");
}

#[tokio::test]
async fn record_grading_refuses_a_document_it_does_not_hold_and_one_not_of_a_light_frame() {
    let (h, _dir) = mosaic_capture_handler(Arc::new(MockCamera::default()), field_as(None)).await;
    let absent = "5b0d1c52-6f1c-4d0e-9d6f-0d9b6c1f2a3e";
    assert_tool_error(
        record_grade(&h, absent, serde_json::json!({})).await,
        &format!("document not found: {absent}"),
    );
    for frame_type in [Some(rp_vocabulary::FrameType::Dark), None] {
        let params = CaptureParams {
            frame_type,
            ..plain_capture_params()
        };
        let taken = h.capture_inner(params, None, &Cancel::never()).await;
        let answer = success_json(taken.unwrap());
        let document_id = answer["document_id"].as_str().unwrap();
        assert_tool_error(
            record_grade(&h, document_id, serde_json::json!({})).await,
            "is not of a Light frame",
        );
        let resolved = h.image_cache.resolve_document(document_id).await.unwrap();
        assert!(!resolved.document.sections.contains_key("grading"));
    }
}

/// The grade in memory and in the sidecar, and the verdict and the worth in
/// the FITS header, of the one frame under `test-field`.
async fn grade_held(
    h: &McpHandler,
    dir: &tempfile::TempDir,
    document_id: &str,
) -> (
    serde_json::Value,
    [Option<rp_fits::writer::KeywordValue>; 2],
) {
    let resolved = h.image_cache.resolve_document(document_id).await.unwrap();
    let held = resolved.document.sections.get("grading");
    assert_eq!(
        only_sidecar(dir, "test-field").sections.get("grading"),
        held
    );
    let path = resolved.fits_path.to_str().unwrap();
    let cards = ["RPGRADE", "RPWORTH"].map(|key| fits_header_card(path, key));
    (held.cloned().unwrap_or_default(), cards)
}

/// A grade that takes a figure back takes it out of the header as well, of
/// a frame in memory and of one that is only on disk.
#[tokio::test]
async fn the_header_follows_the_document_from_grade_to_grade() {
    use rp_fits::writer::KeywordValue;
    let (mut h, dir) =
        mosaic_capture_handler(Arc::new(MockCamera::default()), field_as(None)).await;
    let answer = capture_light(&h, "test-field").await;
    let document_id = answer["document_id"].as_str().unwrap();
    let text = |value: &str| Some(KeywordValue::Str(value.to_owned()));
    for cache in [
        h.image_cache.clone(),
        ImageCache::new(64, 4, dir.path().to_path_buf(), 3),
    ] {
        h.image_cache = cache;
        for (grade, verdict, worth) in [
            (
                serde_json::json!({ "transparency": 0.5, "worth": 0.25 }),
                "rejected",
                Some(0.25),
            ),
            (
                serde_json::json!({ "no_transparency": "unsolved" }),
                "good",
                None,
            ),
        ] {
            let answer = ok_json(record_grade(&h, document_id, grade).await);
            assert_eq!(answer["fits_header"], "written");
            let (held, cards) = grade_held(&h, &dir, document_id).await;
            assert_eq!(held["fits_header"], "written");
            assert_eq!(cards, [text(verdict), worth.map(KeywordValue::Float)]);
        }
    }
}

/// What the header says, its document says: a grade the document did not
/// take does not reach the header.
#[tokio::test]
async fn a_grade_that_is_not_stored_leaves_the_header() {
    use rp_fits::writer::KeywordValue;
    let (h, dir) = mosaic_capture_handler(Arc::new(MockCamera::default()), field_as(None)).await;
    let answer = capture_light(&h, "test-field").await;
    let document_id = answer["document_id"].as_str().unwrap();
    let fits = answer["image_path"].as_str().unwrap();
    // A directory in the sidecar's place refuses the write.
    let sidecar = std::path::Path::new(fits).with_extension("json");
    std::fs::remove_file(&sidecar).unwrap();
    std::fs::create_dir(&sidecar).unwrap();
    assert_tool_error(
        record_grade(&h, document_id, serde_json::json!({ "transparency": 0.5 })).await,
        "the grade was not stored",
    );
    assert_eq!(
        fits_header_card(fits, "RPGRADE"),
        Some(KeywordValue::Str("ungraded".into()))
    );
    drop(dir);
}

/// The document is stored before the header is written and calls it behind,
/// so a stop in between leaves a header that a later grade writes.
#[tokio::test]
async fn a_header_that_cannot_be_written_is_behind_and_written_by_a_later_grade() {
    use rp_fits::writer::KeywordValue;
    let (h, dir) = mosaic_capture_handler(Arc::new(MockCamera::default()), field_as(None)).await;
    let answer = capture_light(&h, "test-field").await;
    let document_id = answer["document_id"].as_str().unwrap();
    let fits = answer["image_path"].as_str().unwrap();
    let writable = std::fs::metadata(fits).unwrap().permissions();
    let mut protected = writable.clone();
    protected.set_readonly(true);
    std::fs::set_permissions(fits, protected).unwrap();
    let grade = || serde_json::json!({ "transparency": 0.5, "worth": 0.25 });
    let behind = ok_json(record_grade(&h, document_id, grade()).await);
    let held = grade_held(&h, &dir, document_id).await;
    std::fs::set_permissions(fits, writable).unwrap();
    assert_eq!(behind["verdict"], "rejected");
    assert_eq!(behind["fits_header"], "behind");
    assert_eq!(held.0["fits_header"], "behind");
    assert_eq!(held.0["transparency"], 0.5);
    assert_eq!(held.1, [Some(KeywordValue::Str("ungraded".into())), None]);
    let written = ok_json(record_grade(&h, document_id, grade()).await);
    assert_eq!(written["fits_header"], "written");
}

/// No later grade could write one, so neither is behind.
#[tokio::test]
async fn a_header_of_no_file_of_the_frames_is_unconfirmed() {
    let (h, dir) = mosaic_capture_handler(Arc::new(MockCamera::default()), field_as(None)).await;
    let answer = capture_light(&h, "test-field").await;
    let document_id = answer["document_id"].as_str().unwrap();
    std::fs::remove_file(answer["image_path"].as_str().unwrap()).unwrap();
    let graded = ok_json(record_grade(&h, document_id, serde_json::json!({ "hfr": 2.0 })).await);
    assert_eq!(graded["fits_header"], "unconfirmed");
    let stored = &only_sidecar(&dir, "test-field").sections["grading"];
    assert_eq!(stored["fits_header"], "unconfirmed");
}

/// The caller asked for the grade to be kept, so a grade that was not is an
/// error and not a verdict.
#[tokio::test]
async fn a_grade_that_could_not_be_stored_is_an_error() {
    let (h, dir) = mosaic_capture_handler(Arc::new(MockCamera::default()), field_as(None)).await;
    let answer = capture_light(&h, "test-field").await;
    let document_id = answer["document_id"].as_str().unwrap();
    // A file where the sidecar's directory belongs refuses the write on
    // every platform.
    std::fs::remove_dir_all(dir.path().join("test-field")).unwrap();
    std::fs::write(dir.path().join("test-field"), b"").unwrap();
    assert_tool_error(
        record_grade(&h, document_id, serde_json::json!({ "hfr": 2.0 })).await,
        "the grade was not stored",
    );
}

/// The cache remembers where it wrote a frame, and a move takes the frame
/// away: the next lookup finds it under its new name, and a section goes to
/// the sidecar beside it.
#[tokio::test]
async fn a_cached_frame_is_found_under_its_new_name_after_a_move() {
    let (h, dir) = mosaic_capture_handler(Arc::new(MockCamera::default()), field_as(None)).await;
    let answer = capture_light(&h, "test-field").await;
    let document_id = answer["document_id"].as_str().unwrap();
    assert!(h.image_cache.get(document_id).is_some());
    ok_json(update_field(&h, grown_block()).await);

    let resolved = h.image_cache.resolve_document(document_id).await.unwrap();
    assert!(
        resolved
            .fits_path
            .starts_with(dir.path().join("test-field--p1")),
        "{resolved:?}"
    );
    h.image_cache
        .put_section(document_id, "grading", serde_json::json!({ "hfr": 2.0 }))
        .await
        .unwrap();
    assert_eq!(files_under(&dir, "test-field"), Vec::<String>::new());
    let sidecar =
        ExposureDocument::read_sidecar_sync(&resolved.fits_path.with_extension("json")).unwrap();
    assert_eq!(sidecar.sections["grading"]["hfr"], 2.0);
    // What the sidecar records of the capture is as it was taken.
    assert_eq!(sidecar.target.unwrap().slug, "test-field");
}

/// A move cut short whose undo could not end leaves its journal. The next
/// write that changes the mosaic settles it first, since its own change
/// would leave the journal nothing to be judged by.
#[tokio::test]
async fn a_change_of_the_mosaic_settles_an_earlier_move_first() {
    let (h, dir) = mosaic_capture_handler(Arc::new(MockCamera::default()), field_as(None)).await;
    seed_frame(&dir, &light_frame("test-field--p1", 1), None);
    let journal = dir.path().join("targets.redb.test-field.move.json");
    std::fs::write(
        &journal,
        serde_json::json!({
            "target": "test-field",
            "mosaic": grown_block()["mosaic"],
            "files": [{
                "from": light_frame("test-field", 1), "to": light_frame("test-field--p1", 1)
            }]
        })
        .to_string(),
    )
    .unwrap();
    // A write that leaves the mosaic as it is has no part in it.
    ok_json(update_field(&h, serde_json::json!({ "notes": "clear" })).await);
    assert!(journal.exists());

    ok_json(update_field(&h, serde_json::json!({ "position_angle_degrees": 12.0 })).await);
    assert!(!journal.exists());
    assert_eq!(files_under(&dir, "test-field").len(), 1);

    // One that cannot be settled refuses the change, naming the journal.
    std::fs::write(&journal, b"{").unwrap();
    assert_tool_error(
        update_field(&h, grown_block()).await,
        "targets.redb.test-field.move.json",
    );
    assert_eq!(files_under(&dir, "test-field").len(), 1);
}

/// A rename that fails refuses the write, and the target is as it was.
#[tokio::test]
async fn a_failed_rename_refuses_the_update_and_leaves_the_target_as_it_was() {
    let (h, dir) = mosaic_capture_handler(Arc::new(MockCamera::default()), field_as(None)).await;
    for index in 1..=3 {
        seed_frame(&dir, &light_frame("test-field", index), None);
    }
    let taken = light_frame("test-field--p1", 2).replace(".fits", ".ini");
    seed_frame(
        &dir,
        &light_frame("test-field", 2).replace(".fits", ".ini"),
        None,
    );
    seed_frame(&dir, &taken, None);
    assert_tool_error(
        update_field(&h, grown_block()).await,
        "already there; the renames made are undone",
    );
    let v = read_field(&h).await;
    assert_eq!(v["target"]["mosaic"], serde_json::Value::Null);
    assert_eq!(v["light_frames"], 3);
}

/// A panel is named by its number, which need not run with the cells.
#[tokio::test]
async fn a_panel_resolves_by_its_number_whatever_its_cell() {
    let mosaic = numbered_grid(1, 3, &[7, 1, 2], Some(1));
    let (h, _dir) =
        mosaic_capture_handler(Arc::new(MockCamera::default()), field_as(Some(mosaic))).await;
    let anchor = h.resolve_slug(&panel_slug("test-field--p1")).await.unwrap();
    assert_eq!(anchor.target.coord, field_as(None).coord);
    let top = h.resolve_slug(&panel_slug("test-field--p7")).await.unwrap();
    assert!(top.target.coord.dec_degrees() > 0.0, "{:?}", top.target);
    let err = h
        .resolve_slug(&panel_slug("test-field--p3"))
        .await
        .unwrap_err();
    assert!(err.contains("has 3 panels, none of them number 3"), "{err}");
}

/// `record_exposure` takes a panel's slug only while `rp` can place the
/// panel; a mosaic whose train it does not have has no panels.
#[tokio::test]
async fn record_exposure_refuses_a_panel_rp_cannot_place() {
    let mut target = test_store_target(
        "Test Field",
        0.0,
        0.0,
        Some(-90.0),
        vec![store_goal("Red", 120, 1)],
    );
    target.mosaic = Some(one_by_two(15));
    let (h, _dir) = handler_with_store_target(target).await;
    let r = h
        .record_exposure(Parameters(RecordExposureParams {
            target: "test-field--p1".into(),
            filter: Some("Red".into()),
        }))
        .await;
    assert_tool_error(r, "unknown target");
}

/// The mosaic's own slug reads the mosaic's progress, summed over its
/// panels.
#[tokio::test]
async fn record_exposure_on_a_mosaic_reads_its_panels_summed() {
    let mut target = test_store_target(
        "Test Field",
        0.0,
        0.0,
        Some(-90.0),
        vec![store_goal("Red", 120, 3)],
    );
    target.mosaic = Some(one_by_two(15));
    let (h, dir) = handler_with_store_target(target).await;
    seed_frame(
        &dir,
        "test-field--p1/2026-07-30/Light/test-field--p1_Red_1x1_0001_2m_fpos_1_-10C_aaaaaaa1.fits",
        None,
    );
    seed_frame(
        &dir,
        "test-field--p2/2026-07-30/Light/test-field--p2_Red_1x1_0001_2m_fpos_1_-10C_aaaaaaa2.fits",
        None,
    );
    let v = success_json(
        h.record_exposure(Parameters(RecordExposureParams {
            target: "test-field".into(),
            filter: Some("Red".into()),
        }))
        .await
        .unwrap(),
    );
    assert_eq!(v["progress"][0]["desired_count"], 6);
    assert_eq!(v["progress"][0]["good"], 2);
    assert_eq!(v["progress"][0]["total"], 2);
}
