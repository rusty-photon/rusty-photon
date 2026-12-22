use std::time::Duration;

use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::service::RequestContext;
use rmcp::{tool, tool_router, RoleServer};
use schemars::JsonSchema;
use serde::Deserialize;
use tracing::debug;

use rp_vocabulary::FrameType;

use super::super::frame_writes::{AfterDownload, AnswerAt, MeasurePolicy};
use super::super::handler::McpHandler;
use super::super::inflight::Cancel;
use super::super::internals::CaptureRequest;
use super::super::progress::{ProgressEmitter, ProgressSink};
use super::super::{tool_error, tool_success};
use crate::equipment::camera::reportable_temperature;
use crate::persistence::LightSource;
use crate::train_lease::{Reach, CAMERA};

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(extend("oneOf" = [{"required": ["camera_id"]}, {"required": ["train_id"]}]))]
pub struct CaptureParams {
    /// Camera device ID; mutually exclusive with `train_id`.
    #[serde(default)]
    pub camera_id: Option<String>,
    /// Optical train whose terminal camera captures; mutually
    /// exclusive with `camera_id`.
    #[serde(default)]
    pub train_id: Option<String>,
    /// Exposure time as a humantime string (e.g. `"500ms"`, `"30s"`, `"1m30s"`).
    #[serde(with = "humantime_serde")]
    #[schemars(with = "String")]
    pub duration: Duration,
    /// Binning as `"AxB"` (e.g. `"1x1"`, `"2x2"`) — the same spelling
    /// an acquisition goal uses. Omitted means `"1x1"`: rp writes the
    /// binning and the full-frame subframe before every exposure, so
    /// nothing another client left on the camera beforehand reaches
    /// the frame. A capture through a camera rp is already capturing on
    /// waits for that capture, so two overlapping calls cannot
    /// interleave their writes; a client outside rp is not queued — see
    /// docs/services/rp.md § Capture Tool Details, Concurrency.
    #[serde(default)]
    pub binning: Option<rp_vocabulary::Binning>,
    /// The camera's `Gain` to expose at, as its driver takes it: the
    /// value, or, for a driver in ASCOM's gain-index mode, the index
    /// into its `Gains` list. Written after the binning and read back; a
    /// driver without the property, a value it refuses, or a read-back
    /// that differs fails the capture before anything is exposed.
    /// Omitted, the camera keeps what the last client left on it — see
    /// docs/services/rp.md § Capture Tool Details, "Gain and offset".
    #[serde(default)]
    pub gain: Option<i32>,
    /// The camera's `Offset` to expose at, as `gain` is written and
    /// read back.
    #[serde(default)]
    pub offset: Option<i32>,
    /// The camera's readout mode to expose in: an integer, the index
    /// into its `ReadoutModes`, or a string, one of their names exactly.
    /// Written before the binning and the gain and read back; a mode the
    /// camera does not list, a driver without `ReadoutMode`, a mode it
    /// refuses or a read-back that differs fails the capture before
    /// anything is exposed. Omitted, the camera stays in the mode it is
    /// in — see docs/services/rp.md § Capture Tool Details, "Readout
    /// mode".
    #[serde(default)]
    pub readout_mode: Option<ReadoutModeRequest>,
    /// Sky-target slug this capture belongs to. Required
    /// when `frame_type` is `Light`; optional for `Dark`/`Flat`/`Bias`
    /// (falls back to a reserved slug when omitted); ignored when
    /// `frame_type` is omitted. See docs/services/rp.md § Capture Tool
    /// Details.
    #[serde(default)]
    pub target: Option<String>,
    /// This capture's intent. Omitted (the default), the frame is named
    /// `<doc_uuid_8>.fits` — `target` is then ignored and
    /// nothing is denormalized onto the exposure document. Supplied,
    /// it and `target` are stamped on the exposure document; the
    /// directory and file are rendered from them only when
    /// `session.file_naming_pattern` is configured, and the frame
    /// keeps the flat name otherwise, which is not an error. See
    /// docs/services/rp.md § Capture Tool Details.
    #[serde(default)]
    pub frame_type: Option<rp_vocabulary::FrameType>,
    /// What lights the frame: `panel` (a light source that moves with
    /// the optics, such as a flat panel on the dew shield) or `sky` (a
    /// twilight flat). It tells a panel flat from a sky flat; accepted
    /// on a `Flat` or an untyped capture, an error on a `Light`, `Dark`
    /// or `Bias`, and recorded on the exposure document. While
    /// conditions are unsafe only a `Dark`, a `Bias` or a `panel`
    /// capture is taken, and only those run on through the unsafe
    /// transition — see docs/services/rp.md § Capture Tool Details,
    /// *Light source*.
    #[serde(default)]
    pub light_source: Option<LightSource>,
    /// When the call answers: `persisted` (the default) once the frame's
    /// FITS file and sidecar are written, `downloaded` as soon as the
    /// frame is downloaded, with the same `image_path` and
    /// `document_id`, the frame written after. A lookup of the frame
    /// waits for its write, and the progress scan counts it from the
    /// answer — see docs/services/rp.md § Capture Tool Details,
    /// Answering at download.
    #[serde(default)]
    pub answer_at: AnswerAt,
    /// Measure the frame once it is written, as `measure_basic` does,
    /// under this policy (`min_area` and `max_area` required,
    /// `threshold_sigma` default 5): the result is recorded as the
    /// document's `image_analysis` section and arrives on
    /// `frame_measured`. The measurement runs after the call has
    /// answered; a frame written while the camera's previous frame is
    /// still being measured is not measured — see docs/services/rp.md
    /// § Capture Tool Details, Measuring the frame.
    #[serde(default)]
    pub measure: Option<MeasurePolicy>,
    /// Plate-solve the frame once it is written, as `plate_solve` does
    /// on its `document_id`: the result, with `offset_arcsec` from the
    /// frame's target, is noted in the document's `frame_solve` section
    /// and arrives on `frame_solved`. The solve runs after the call has
    /// answered, in a lane of its own that no write and no answer waits
    /// for; a frame written while the camera's previous frame is still
    /// being solved is not solved. Accepted on a `Light` frame only, and
    /// only with a plate solver configured — see docs/services/rp.md
    /// § Capture Tool Details, Solving the frame.
    #[serde(default)]
    pub solve: bool,
    /// A held train lease to capture under (docs/services/rp.md § Train
    /// Lease): the capture runs under the lease's slot for the camera,
    /// and is refused when the lease is not held or the camera is not
    /// one of its cameras. Omitted, a capture through a camera a lease
    /// holds or drains is refused at once, naming the lease.
    #[serde(default)]
    pub lease_id: Option<String>,
}

/// A capture's `readout_mode`: the index into the camera's
/// `ReadoutModes`, or the name of one of its entries (rp.md § Capture
/// Tool Details, *Readout mode*).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ReadoutModeRequest {
    Index(u32),
    Name(String),
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CameraIdParams {
    pub camera_id: String,
}

/// What an omitted `binning` parameter means, everywhere one is
/// offered: `rp` sets the geometry on every exposure it starts, and
/// unbinned full-frame is the frame a caller who said nothing wants
/// (rp.md § Capture Tool Details, "Binning").
pub(crate) const DEFAULT_BINNING: rp_vocabulary::Binning = rp_vocabulary::Binning { x: 1, y: 1 };

/// The test exposure `check_camera` takes when the call names none.
const DEFAULT_CHECK_DURATION: Duration = Duration::from_secs(1);

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CheckCameraParams {
    /// The camera's roster id.
    pub camera_id: String,
    /// The dark test exposure, as a humantime duration (default `1s`).
    #[serde(default)]
    pub duration: Option<String>,
    /// The train lease the check runs under, when the camera is one a
    /// held lease holds or drains (rp.md § Train Lease).
    #[serde(default)]
    pub lease_id: Option<String>,
}

/// The error for a `light_source` on a frame no light source can
/// describe: a `Light` is lit by the sky and a `Dark` or `Bias` by
/// nothing (rp.md § Capture Tool Details, *Light source*).
fn misplaced_light_source(
    frame_type: Option<FrameType>,
    light_source: Option<LightSource>,
) -> Option<String> {
    match (frame_type, light_source) {
        (Some(frame_type @ (FrameType::Light | FrameType::Dark | FrameType::Bias)), Some(_)) => {
            Some(format!(
                "capture: light_source applies to a Flat or an untyped capture, not to a {frame_type} frame"
            ))
        }
        _ => None,
    }
}

/// The error for a `solve` no solve can serve: one on a frame other
/// than a `Light`, whose target the offset is measured from, or one on a
/// rig with no plate solver (rp.md § Capture Tool Details, Solving the
/// frame).
fn unservable_solve(frame_type: Option<FrameType>, has_plate_solver: bool) -> Option<String> {
    match frame_type {
        Some(FrameType::Light) if has_plate_solver => None,
        Some(FrameType::Light) => {
            Some("capture: solve needs a plate solver, and none is configured".to_string())
        }
        Some(frame_type) => Some(format!(
            "capture: solve applies to a Light frame, not to a {frame_type} frame"
        )),
        None => {
            Some("capture: solve applies to a Light frame, not to an untyped capture".to_string())
        }
    }
}

#[tool_router(router = tool_router_camera, vis = "pub")]
impl McpHandler {
    #[tool(
        description = "Test a camera for a wedge: take one dark exposure (duration, default 1s) through the camera's capture slot, keep nothing (no FITS file, no exposure document, no exposure events), and say whether the camera is wedged. Returns camera_id, verdict (ok | wedged | unavailable), elapsed_s (from the camera accepting the exposure to the frame ready; null when it never started) and, for unavailable, error. wedged: the frame was ready later than duration + the camera's readout_time_estimate + 30 s, was not ready by duration + 120 s (the exposure is then aborted), or reads all zero"
    )]
    pub(crate) async fn check_camera(
        &self,
        Parameters(params): Parameters<CheckCameraParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let cancel = Cancel::from_context(&ctx);
        self.check_camera_inner(params, &cancel).await
    }

    /// Body of the `check_camera` MCP tool, split out so unit tests can
    /// call it without an rmcp request context.
    pub(crate) async fn check_camera_inner(
        &self,
        params: CheckCameraParams,
        cancel: &Cancel,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let duration = match params.duration.as_deref() {
            None => DEFAULT_CHECK_DURATION,
            Some(text) => match humantime::parse_duration(text) {
                Ok(duration) => duration,
                Err(e) => return Ok(tool_error!("duration {:?} is not a duration: {}", text, e)),
            },
        };
        if self.equipment.find_camera(&params.camera_id).is_none() {
            return Ok(tool_error!("camera not found: {}", params.camera_id));
        }
        // A lease's refusal is the caller's error, not a verdict on the
        // camera: a wedge the night answers with a power cycle must not
        // be read into it.
        let reach = Reach::Device {
            kind: CAMERA,
            id: &params.camera_id,
        };
        let _call = match self
            .leases
            .admit(params.lease_id.as_deref(), reach, &self.trains)
        {
            Ok(admission) => admission,
            Err(e) => return Ok(tool_error!("check_camera: {}", e)),
        };
        let check = self
            .do_check_camera(
                &params.camera_id,
                params.lease_id.as_deref(),
                duration,
                cancel,
            )
            .await;
        let mut result = serde_json::Map::new();
        result.insert("camera_id".into(), serde_json::json!(params.camera_id));
        result.insert("verdict".into(), serde_json::json!(check.verdict.as_str()));
        result.insert(
            "elapsed_s".into(),
            serde_json::json!(check.elapsed.map(|elapsed| elapsed.as_secs_f64())),
        );
        if let Some(error) = check.error {
            result.insert("error".into(), serde_json::json!(error));
        }
        Ok(tool_success!(result))
    }

    #[tool(
        description = "Capture an image, download image_array, save FITS file. Optional \
                        binning (\"AxB\", default \"1x1\") is written to the camera along with \
                        a full-frame subframe before every exposure, so a binning or crop \
                        another client left on it beforehand never reaches the frame. \
                        Optional gain and offset (integers, as the driver takes them) are \
                        written after it and read back; omitted, the camera keeps what the \
                        last client left on it. Optional readout_mode (an index into the \
                        camera's ReadoutModes, or one of their names) is written before the \
                        binning and read back; omitted, the camera stays in its mode. A \
                        capture through a camera rp is already capturing on waits for that \
                        capture to finish instead of failing; a camera another client \
                        (outside rp) is exposing on is not queued. Optional \
                        target (slug) + frame_type (Light/Dark/Flat/Bias) link the frame to \
                        the target store and render session.directory_pattern/ \
                        file_naming_pattern into the final path — omit both and the frame \
                        is named <doc_uuid_8>.fits. Optional light_source \
                        (panel/sky, with a Flat or an untyped capture) says what lights the \
                        frame. While conditions are unsafe only a Dark, a Bias or a \
                        light_source panel capture is taken; any other is refused with the \
                        SafetyUnsafe error, and is cancelled (\"cancelled: safety\") when \
                        conditions turn unsafe while it exposes. Optional answer_at \
                        (persisted, the default, or downloaded) says when the call \
                        answers: downloaded answers once the frame is downloaded and \
                        writes it after, so the next exposure can start meanwhile. \
                        Optional measure ({min_area, max_area, threshold_sigma}) has \
                        the written frame measured as measure_basic does, the result \
                        arriving on the frame_measured event. Optional solve (with a \
                        Light frame and a configured plate solver) has the written frame \
                        plate-solved, the result, with offset_arcsec from the target, \
                        arriving on the frame_solved event"
    )]
    #[expect(
        clippy::significant_drop_tightening,
        reason = "clippy counts a held rmcp Peer as a lock guard: its channel's messages can carry a tokio OwnedSemaphorePermit; holding a Peer holds no lock"
    )]
    pub(crate) async fn capture(
        &self,
        Parameters(params): Parameters<CaptureParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        // ProgressSink is `None` when the client did not supply a
        // `progressToken` in `_meta` — `do_capture` then treats the
        // emission as a no-op (see `mcp::progress`).
        let sink = ProgressSink::from_request_context(&ctx);
        let emitter = sink.as_ref().map(ProgressSink::as_emitter);
        let cancel = Cancel::from_context(&ctx);
        self.capture_inner(params, emitter, &cancel).await
    }

    /// Body of the `capture` MCP tool, split out so unit tests can
    /// pass `None` for the progress emitter without constructing a
    /// real rmcp `Peer`.
    pub(crate) async fn capture_inner(
        &self,
        params: CaptureParams,
        progress: Option<&dyn ProgressEmitter>,
        cancel: &Cancel,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        // A frame that needs the sky never gets here while unsafe: the
        // dispatch classes the call from these same arguments and
        // refuses it (`gate::call_class`).
        if let Some(error) = misplaced_light_source(params.frame_type, params.light_source) {
            return Ok(tool_error!("{}", error));
        }
        if params.solve {
            if let Some(error) = unservable_solve(params.frame_type, self.plate_solver.is_some()) {
                return Ok(tool_error!("{}", error));
            }
        }
        let camera_id = match self.resolve_camera_addressing(
            "capture",
            params.camera_id.as_deref(),
            params.train_id.as_deref(),
        ) {
            Ok(id) => id,
            Err(e) => return Ok(*e),
        };
        match self
            .do_capture_then(
                CaptureRequest {
                    camera_id: &camera_id,
                    duration: params.duration,
                    binning: params.binning.unwrap_or(DEFAULT_BINNING),
                    gain: params.gain,
                    offset: params.offset,
                    readout_mode: params.readout_mode,
                    target: params.target.as_deref(),
                    frame_type: params.frame_type,
                    light_source: params.light_source,
                    lease_id: params.lease_id.as_deref(),
                },
                AfterDownload {
                    answer_at: params.answer_at,
                    measure: params.measure,
                    solve: params.solve,
                },
                progress,
                cancel,
            )
            .await
        {
            Ok((image_path, document_id)) => Ok(tool_success!({
                "image_path": image_path,
                "document_id": document_id,
            })),
            Err(e) => Ok(tool_error!("{}", e)),
        }
    }

    #[tool(
        description = "Read camera capabilities and current settings: max_adu, exposure limits, sensor dimensions, current binning, the binning envelope (max_bin_x/max_bin_y/can_asymmetric_bin — what a capture may ask for; null when the connect-time read failed), gain and offset, readout_mode (the ReadoutMode index; null when the driver does not implement it) with its readout_mode_name and the camera's readout_modes list, and the cooler's cooler_on, cooler_power_pct and ccd_temperature_c (each null only when the driver does not implement the property; any other read failure is an error, a CCDTemperature no sensor can have — not a number, below absolute zero or above 100 °C — included), with cooler_running: true when CoolerOn is true or CoolerPower is above 0, false when neither, null when the driver implements neither"
    )]
    pub(crate) async fn get_camera_info(
        &self,
        Parameters(params): Parameters<CameraIdParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let Some(cam_entry) = self.equipment.find_camera(&params.camera_id) else {
            return Ok(tool_error!("camera not found: {}", params.camera_id));
        };
        // The sensor dimensions are invariant physical-sensor properties
        // cached on `CameraEntry` at connect time — no live Alpaca
        // round-trip per call. `None` here means the connect-time read
        // failed; surface as a tool_error so consumers can't mistake an
        // absent value for a successful zero. `max_adu`, `bin` and
        // `exposure_range` stay live: a driver may tie `MaxADU` to the
        // readout mode, binning is operator-mutable and exposure range can
        // shift on driver reconfig, so none belongs in the connect-time
        // cache. The handle comes out of the session slot paired with the
        // cache, so the live reads below cannot describe a session the
        // cached values never belonged to.
        let Some((cam, invariants)) = cam_entry.snapshot() else {
            return Ok(tool_error!("camera not connected: {}", params.camera_id));
        };
        let max_adu = match cam.max_adu().await {
            Ok(max_adu) => max_adu,
            Err(e) => return Ok(tool_error!("failed to read max_adu: {}", e)),
        };

        let (Some(sensor_x), Some(sensor_y)) =
            (invariants.sensor_width_px, invariants.sensor_height_px)
        else {
            return Ok(tool_error!(
                "sensor size unavailable for this camera (connect-time read failed)"
            ));
        };

        let (bin_x, bin_y) = match cam.bin().await {
            Ok(bin) => (u32::from(bin[0]), u32::from(bin[1])),
            Err(e) => {
                debug!(error = %e, "failed to read binning, using defaults");
                (1u32, 1u32)
            }
        };

        let (exposure_min, exposure_max) = match cam.exposure_range().await {
            Ok(range) => (*range.start(), *range.end()),
            Err(e) => {
                debug!(error = %e, "failed to read exposure range, using defaults");
                (Duration::from_millis(1), Duration::from_hours(1))
            }
        };

        // Gain and offset are read from the driver on every call, never
        // cached here — they are operator-mutable, and a record of flat
        // timing is only valid at the gain it was trained at.
        // `null` means exactly one thing: the driver has no such
        // property (ASCOM `NotImplemented`, the common case for CCDs).
        // Any other read failure is a tool error, so a transport blip
        // can never be persisted as "this camera has no gain".
        let gain = match cam.gain().await {
            Ok(gain) => Some(gain),
            Err(e) if e.code == ascom_alpaca::ASCOMErrorCode::NOT_IMPLEMENTED => {
                debug!(camera_id = %params.camera_id, "gain not implemented by the driver; reporting null");
                None
            }
            Err(e) => return Ok(tool_error!("failed to read gain: {}", e)),
        };
        let offset = match cam.offset().await {
            Ok(offset) => Some(offset),
            Err(e) if e.code == ascom_alpaca::ASCOMErrorCode::NOT_IMPLEMENTED => {
                debug!(camera_id = %params.camera_id, "offset not implemented by the driver; reporting null");
                None
            }
            Err(e) => return Ok(tool_error!("failed to read offset: {}", e)),
        };
        // The readout mode, read on every call like gain, since any client
        // can switch it; a flat-timing record is only valid in the mode it
        // was trained in. Its name comes from the list read at connect.
        let readout_mode = match cam.readout_mode().await {
            Ok(mode) => Some(mode),
            Err(e) if e.code == ascom_alpaca::ASCOMErrorCode::NOT_IMPLEMENTED => {
                debug!(camera_id = %params.camera_id, "readout mode not implemented by the driver; reporting null");
                None
            }
            Err(e) => return Ok(tool_error!("failed to read ReadoutMode: {}", e)),
        };
        let readout_mode_name =
            readout_mode.and_then(|mode| invariants.readout_modes.as_ref()?.get(mode).cloned());
        // The cooler's state, read on every call like gain: `null` only
        // for a driver without the property, any other failure an error,
        // so the night schedule never takes a cooler it could not read
        // for a stopped one. A temperature no sensor can have is a failed
        // read, as it is for capture and the cooling controller.
        let cooler_on = match cam.cooler_on().await {
            Ok(on) => Some(on),
            Err(e) if e.code == ascom_alpaca::ASCOMErrorCode::NOT_IMPLEMENTED => None,
            Err(e) => return Ok(tool_error!("failed to read CoolerOn: {}", e)),
        };
        let cooler_power_pct = match cam.cooler_power().await {
            Ok(power) => Some(power),
            Err(e) if e.code == ascom_alpaca::ASCOMErrorCode::NOT_IMPLEMENTED => None,
            Err(e) => return Ok(tool_error!("failed to read CoolerPower: {}", e)),
        };
        let ccd_temperature_c = match reportable_temperature(cam.ccd_temperature().await) {
            Ok(temperature) => Some(temperature),
            Err(e) if e.is_not_implemented() => None,
            Err(e) => return Ok(tool_error!("failed to read CCDTemperature: {}", e)),
        };

        Ok(tool_success!({
            "camera_id": params.camera_id,
            "max_adu": max_adu,
            "sensor_x": sensor_x,
            "sensor_y": sensor_y,
            "bin_x": bin_x,
            "bin_y": bin_y,
            "max_bin_x": invariants.max_bin_x,
            "max_bin_y": invariants.max_bin_y,
            "can_asymmetric_bin": invariants.can_asymmetric_bin,
            "gain": gain,
            "offset": offset,
            "readout_mode": readout_mode,
            "readout_mode_name": readout_mode_name,
            "readout_modes": invariants.readout_modes,
            "cooler_on": cooler_on,
            "cooler_power_pct": cooler_power_pct,
            "ccd_temperature_c": ccd_temperature_c,
            "cooler_running": crate::cooling::cooler_running(cooler_on, cooler_power_pct),
            "exposure_min": humantime::format_duration(exposure_min).to_string(),
            "exposure_max": humantime::format_duration(exposure_max).to_string(),
        }))
    }
}

impl McpHandler {
    /// Resolve the `camera_id` / `train_id` addressing shared by
    /// `capture` and `center_on_target`: exactly one must be present,
    /// and `train_id` resolves the train's terminal camera. Returns
    /// the resolved roster id, or the ready-to-return error
    /// `CallToolResult` (boxed — `clippy::result_large_err`).
    pub(crate) fn resolve_camera_addressing(
        &self,
        tool: &str,
        camera_id: Option<&str>,
        train_id: Option<&str>,
    ) -> Result<String, Box<CallToolResult>> {
        match (camera_id, train_id) {
            (Some(_), Some(_)) => Err(Box::new(tool_error!(
                "{}: train_id is mutually exclusive with camera_id",
                tool
            ))),
            (None, None) => Err(Box::new(tool_error!(
                "{}: pass exactly one of camera_id or train_id",
                tool
            ))),
            (Some(id), None) => Ok(id.to_string()),
            (None, Some(train_id)) => {
                let Some(train) = self.trains.train(train_id) else {
                    return Err(Box::new(tool_error!("train not found: {}", train_id)));
                };
                train.camera_id().map_or_else(
                    || Err(Box::new(tool_error!("train '{}' has no camera", train_id))),
                    |id| Ok(id.to_string()),
                )
            }
        }
    }

    /// The readout mode, gain and offset `camera_id` holds now, read as
    /// `get_camera_info` reads them: each `None` for a property the
    /// driver does not implement, the readout mode by its name in the
    /// list read at connect (rp.md § Tonight's Settings, Settings a goal
    /// leaves unset). The error says why they could not be read: the
    /// camera is not connected, a read failed, or the camera reports a
    /// readout mode while its list of modes is unknown.
    pub(crate) async fn camera_settings_now(
        &self,
        camera_id: &str,
    ) -> Result<crate::planner::night_settings::CameraSettings, String> {
        let entry = self
            .equipment
            .find_camera(camera_id)
            .ok_or_else(|| format!("camera not found: {camera_id}"))?;
        let (cam, invariants) = entry
            .snapshot()
            .ok_or_else(|| format!("camera not connected: {camera_id}"))?;
        let implemented =
            |e: &ascom_alpaca::ASCOMError| e.code != ascom_alpaca::ASCOMErrorCode::NOT_IMPLEMENTED;
        let gain = match cam.gain().await {
            Ok(gain) => Some(gain),
            Err(e) if implemented(&e) => return Err(format!("failed to read gain: {e}")),
            Err(_) => None,
        };
        let offset = match cam.offset().await {
            Ok(offset) => Some(offset),
            Err(e) if implemented(&e) => return Err(format!("failed to read offset: {e}")),
            Err(_) => None,
        };
        let readout_mode = match cam.readout_mode().await {
            Ok(mode) => {
                let name = invariants
                    .readout_modes
                    .as_ref()
                    .ok_or_else(|| {
                        format!(
                            "camera {camera_id} reports readout mode {mode} while its list of readout modes is unknown"
                        )
                    })?
                    .get(mode)
                    .cloned()
                    .ok_or_else(|| {
                        format!("camera {camera_id} reports readout mode {mode}, which its list of readout modes does not hold")
                    })?;
                Some(name)
            }
            Err(e) if implemented(&e) => return Err(format!("failed to read ReadoutMode: {e}")),
            Err(_) => None,
        };
        debug!(
            camera_id,
            ?readout_mode,
            ?gain,
            ?offset,
            "read the camera's settings"
        );
        Ok(crate::planner::night_settings::CameraSettings {
            readout_mode,
            gain,
            offset,
        })
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn solve_is_served_for_a_light_frame_with_a_plate_solver() {
        assert_eq!(unservable_solve(Some(FrameType::Light), true), None);
    }

    #[test]
    fn solve_without_a_plate_solver_is_refused() {
        assert_eq!(
            unservable_solve(Some(FrameType::Light), false).unwrap(),
            "capture: solve needs a plate solver, and none is configured"
        );
    }

    #[test]
    fn solve_on_any_frame_but_a_light_is_refused() {
        for frame_type in [FrameType::Dark, FrameType::Flat, FrameType::Bias] {
            assert_eq!(
                unservable_solve(Some(frame_type), true).unwrap(),
                format!("capture: solve applies to a Light frame, not to a {frame_type} frame")
            );
        }
        assert_eq!(
            unservable_solve(None, true).unwrap(),
            "capture: solve applies to a Light frame, not to an untyped capture"
        );
    }
}
