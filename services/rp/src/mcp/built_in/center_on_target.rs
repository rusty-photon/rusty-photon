use std::time::Duration;

use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::service::RequestContext;
use rmcp::{tool, tool_router, RoleServer};
use schemars::JsonSchema;
use serde::Deserialize;

use super::super::handler::McpHandler;
use super::super::inflight::Cancel;
use super::super::internals::{CaptureRequest, DoPlateSolveInput};
use super::super::progress::{ProgressEmitter, ProgressSink};
use super::super::{resolve_device, tool_error, tool_success};
use super::camera::{ReadoutModeRequest, DEFAULT_BINNING};
use super::filter_wheel::WheelSlot;
use crate::config::optical_train::TrainCentering;
use crate::equipment::trains::TrainDeviceKind;
use crate::imaging;
use crate::train_lease::{LeaseCall, LeaseEnd, Reach, CAMERA};
use jiff::Timestamp;
use tracing::{debug, warn};

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(extend("oneOf" = [{"required": ["camera_id"]}, {"required": ["train_id"]}]))]
pub struct CenterOnTargetToolParams {
    /// Camera that captures each iteration's frame; mutually
    /// exclusive with `train_id`.
    #[serde(default)]
    pub camera_id: Option<String>,
    /// Optical train whose terminal camera captures each iteration's
    /// frame; mutually exclusive with `camera_id`.
    #[serde(default)]
    pub train_id: Option<String>,
    /// Target right ascension, decimal hours, [0, 24).
    #[serde(default)]
    pub ra: Option<f64>,
    /// Target declination, decimal degrees, [-90, 90].
    #[serde(default)]
    pub dec: Option<f64>,
    /// Per-iteration exposure (humantime string).
    #[serde(default, with = "humantime_serde::option")]
    #[schemars(with = "Option<String>")]
    pub duration: Option<Duration>,
    /// Convergence threshold on the great-circle residual between the
    /// solved center and (ra, dec), in arcseconds.
    #[serde(default)]
    pub tolerance_arcsec: Option<f64>,
    /// Hard cap on the number of iterations. Capped at `MAX_ATTEMPTS`
    /// (50) before any motion.
    #[serde(default)]
    pub max_attempts: Option<usize>,
    /// Binning for every iteration's frame, `"AxB"`. Default `"1x1"`.
    /// A binned frame suits centering's solves: it costs angular
    /// resolution the solver has to spare and saves readout on every
    /// iteration.
    #[serde(default)]
    pub binning: Option<rp_vocabulary::Binning>,
    /// The train lease the centering runs under (docs/services/rp.md
    /// § Train Lease): its captures and slews run under it. Without it,
    /// through a camera a lease holds or drains, or while a lease
    /// claims the mount, the call is refused at once, before it
    /// captures anything.
    #[serde(default)]
    pub lease_id: Option<String>,
}

#[tool_router(router = tool_router_center_on_target, vis = "pub")]
impl McpHandler {
    #[tool(
        description = "Iteratively capture, plate-solve, sync (first solved frame only), and slew until the great-circle residual between the solved field-center and (ra, dec) is at or below tolerance_arcsec. A frame the solver finds no solution for is recorded as unsolved and uses up one of max_attempts. A corrective slew that would change the mount's pier side is not made: the loop ends with a pier_side_change error; slew to the target again to image it from the other side. An error the loop ends with carries the iterations so far as structured content. Singular mount required. See `center_on_target` Contract in rp.md."
    )]
    pub(crate) async fn center_on_target(
        &self,
        Parameters(params): Parameters<CenterOnTargetToolParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let progress_sink = ProgressSink::from_request_context(&ctx);
        let cancel = Cancel::from_context(&ctx);
        self.center_on_target_inner(params, progress_sink, cancel)
            .await
    }

    /// Body of the `center_on_target` MCP tool, split out so unit
    /// tests can pass `None` for the progress sink without
    /// constructing a real rmcp `Peer`.
    pub(crate) async fn center_on_target_inner(
        &self,
        params: CenterOnTargetToolParams,
        progress_sink: Option<ProgressSink>,
        cancel: Cancel,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        // Body validation in input order so the missing-parameter
        // outline always points at the first missing field — same
        // convention as `measure_basic`.
        let camera_id = match self.resolve_camera_addressing(
            "center_on_target",
            params.camera_id.as_deref(),
            params.train_id.as_deref(),
        ) {
            Ok(id) => id,
            Err(e) => return Ok(*e),
        };
        let cot_params = match cot_params_from(&params) {
            Ok(cot_params) => cot_params,
            Err(e) => return Ok(*e),
        };

        // Resolve devices early so the device-resolution error
        // scenarios trip before any numeric-range or motion errors.
        let (cam_entry, _cam) = resolve_device!(self, find_camera, &camera_id, "camera");
        // Every other parameter error here lands before any motion;
        // the binning must too, or an impossible value would arrive as
        // a centering started/failed pair after the first capture
        // instead of as a parameter error. The same check the capture
        // path makes, against the same cached capabilities.
        let binning = params.binning.unwrap_or(DEFAULT_BINNING);
        let invariants = cam_entry.invariants();
        if let Err(e) = crate::mcp::internals::validate_binning(binning, &invariants) {
            return Ok(tool_error!("{}", e));
        }
        let (centering, readout_mode) =
            match self.train_centering(params.train_id.as_deref(), &invariants) {
                Ok(settings) => settings,
                Err(e) => return Ok(tool_error!("center_on_target: {}", e)),
            };
        // Mount resolution: same shape as `do_sync_mount` /
        // `do_slew_blocking` would surface, just hoisted here so the
        // BDD "no mount configured" / "mount not connected" scenarios
        // see the error before the loop body runs.
        if let Err(e) = self.resolve_mount() {
            return Ok(tool_error!("{}", e));
        }
        // rp's own compound tool (rp.md § Train Lease): refused at once,
        // before it captures anything, on the camera or the mount a
        // lease other than the one it carries holds. The calls keep the
        // lease alive while the loop runs; each capture inside it is a
        // call under the lease of its own.
        let lease_id = params.lease_id.as_deref();
        let camera = Reach::Device {
            kind: CAMERA,
            id: &camera_id,
        };
        let calls = match self
            .lease_call("center_on_target", lease_id, camera)
            .and_then(|camera| {
                self.lease_call("center_on_target", lease_id, Reach::Mount)
                    .map(|mount| (camera, mount))
            }) {
            Ok(calls) => calls,
            Err(e) => return Ok(tool_error!("{}", e)),
        };

        let (put_back, calls) = match self
            .set_centring_filter(
                params.train_id.as_deref(),
                &centering,
                lease_id,
                &cancel,
                calls,
            )
            .await
        {
            Ok(set) => set,
            Err(e) => return Ok(tool_error!("{}", e)),
        };

        let operation_id = uuid::Uuid::new_v4().to_string();
        let started_at = Timestamp::now();
        self.emit_centering_started(&operation_id, started_at, &camera_id, &cot_params);

        // Store the per-request sink and cancel handle on the adapter
        // so every inner `do_capture` and `do_slew_blocking` call emits
        // progress through the same `progressToken` and stops on the
        // same cancellation.
        let cancelled = cancel.clone();
        let adapter = CenterOnTargetAdapter {
            handler: self,
            camera_id: camera_id.clone(),
            binning,
            readout_mode,
            gain: centering.gain,
            offset: centering.offset,
            lease_id: params.lease_id.clone(),
            progress: progress_sink,
            cancel,
        };

        let emit_iteration = self.centering_iteration_emitter(camera_id.clone());

        let outcome = imaging::tools::center_on_target::run_center_on_target(
            &adapter,
            &adapter,
            &adapter,
            cot_params,
            emit_iteration,
        )
        .await;
        // The call's own calls under the lease end before the put-back:
        // a lease that ended under the call gives its slots back only
        // once it has no call left, and the put-back without it needs
        // the wheel's.
        drop(adapter);
        drop(calls);
        let put_back_error = self
            .settle_put_back(put_back, lease_id, cancelled.is_cancelled())
            .await;
        Ok(self.centering_answer(
            &operation_id,
            started_at,
            &camera_id,
            outcome,
            put_back_error,
        ))
    }

    /// The call's answer once the loop has ended and the wheel is put
    /// back, with the terminal `centering` event emitted to match.
    fn centering_answer(
        &self,
        operation_id: &str,
        started_at: Timestamp,
        camera_id: &str,
        outcome: Result<
            imaging::tools::center_on_target::CenterOnTargetResult,
            imaging::tools::center_on_target::CenterOnTargetError,
        >,
        put_back_error: Option<String>,
    ) -> CallToolResult {
        match (outcome, put_back_error) {
            (Ok(result), Some(put_back_error)) => {
                self.event_bus
                    .emit_operation(crate::events::EventEnvelope::failed(
                        "centering",
                        operation_id,
                        started_at,
                        &put_back_error,
                    ));
                let mut answer = tool_error!("{}", put_back_error);
                answer.structured_content = Some(serde_json::json!({
                    "iterations":
                        serde_json::to_value(&result.iterations).unwrap_or(serde_json::Value::Null),
                }));
                answer
            }
            (Ok(result), None) => {
                self.event_bus
                    .emit_operation(crate::events::EventEnvelope::complete(
                        "centering",
                        operation_id,
                        started_at,
                        serde_json::json!({
                            "camera_id": camera_id,
                            "final_error_arcsec": result.final_error_arcsec,
                            "attempts": result.attempts,
                            "final_ra": result.final_ra,
                            "final_dec": result.final_dec,
                        }),
                    ));
                let iterations =
                    serde_json::to_value(&result.iterations).unwrap_or(serde_json::Value::Null);
                tool_success!({
                    "final_error_arcsec": result.final_error_arcsec,
                    "attempts": result.attempts,
                    "final_ra": result.final_ra,
                    "final_dec": result.final_dec,
                    "iterations": iterations,
                })
            }
            (Err(e), put_back_error) => {
                // A failed put-back follows the loop's own error: the
                // failure the caller is waiting to read comes first.
                let message = put_back_error.map_or_else(
                    || e.to_string(),
                    |put_back_error| format!("{e}; {put_back_error}"),
                );
                self.event_bus
                    .emit_operation(crate::events::EventEnvelope::failed(
                        "centering",
                        operation_id,
                        started_at,
                        &message,
                    ));
                // An error the loop ended with carries the iterations
                // it recorded, so a caller sees whether it was
                // converging (rp.md § `center_on_target` Contract,
                // "Errors carry the iterations").
                let mut answer = tool_error!("{}", message);
                if let Some(iterations) = e.iterations() {
                    answer.structured_content = Some(serde_json::json!({
                        "iterations":
                            serde_json::to_value(iterations).unwrap_or(serde_json::Value::Null),
                    }));
                }
                answer
            }
        }
    }

    /// The train's centring settings (rp.md § `center_on_target`
    /// Contract), for a call addressed to the train, with its readout
    /// mode as a capture names one. A readout mode the camera does not
    /// list is refused here, before any motion, as the binning is.
    fn train_centering(
        &self,
        train_id: Option<&str>,
        invariants: &crate::equipment::CameraInvariants,
    ) -> Result<(TrainCentering, Option<ReadoutModeRequest>), String> {
        let centering = train_id
            .and_then(|train_id| self.trains.train(train_id))
            .and_then(|train| train.centering.clone())
            .unwrap_or_default();
        let readout_mode = centering.readout_mode.clone().map(ReadoutModeRequest::Name);
        if let Some(requested) = &readout_mode {
            crate::mcp::internals::resolve_readout_mode(
                requested,
                invariants.readout_modes.as_deref(),
            )?;
        }
        Ok((centering, readout_mode))
    }

    /// Set the train's centring filter before the loop (rp.md §
    /// `center_on_target` Contract, "The train's centring settings"):
    /// read the train's wheel, waiting out a move under way, and turn it
    /// to the block's filter unless it already holds it. `Ok(Some)` is
    /// the slot to put back once the loop ends; `Ok(None)` a call that
    /// moved nothing; either comes with the call's `calls` under the
    /// lease, handed back for the loop. A wheel that cannot be read
    /// refuses the call before anything moves, since its filter could
    /// not be put back. A turn that fails is put back before its error
    /// is returned, the wheel having perhaps gone part way, and `calls`
    /// end first, as they do before the loop's put-back.
    async fn set_centring_filter(
        &self,
        train_id: Option<&str>,
        centering: &TrainCentering,
        lease_id: Option<&str>,
        cancel: &Cancel,
        calls: LeaseCalls,
    ) -> Result<(Option<FilterPutBack>, LeaseCalls), String> {
        let (Some(train_id), Some(filter)) = (train_id, centering.filter.as_deref()) else {
            return Ok((None, calls));
        };
        let Some(wheel_id) = self
            .trains
            .train(train_id)
            .and_then(|train| train.sole_of_kind(TrainDeviceKind::FilterWheel))
            .map(str::to_string)
        else {
            return Err(format!(
                "center_on_target: train '{train_id}' has no one filter wheel for its centring filter {filter}"
            ));
        };
        let found = self
            .filter_wheel_at_rest(&wheel_id, cancel)
            .await
            .map_err(|e| {
                format!(
                    "center_on_target: cannot read the filter wheel to put it back after centring \
                 through {filter}: {e}"
                )
            })?;
        let target = self
            .equipment
            .find_filter_wheel(&wheel_id)
            .and_then(|entry| entry.config.filter_position(filter));
        if target == Some(found) {
            debug!(filter_wheel_id = %wheel_id, filter, "the filter wheel already holds the centring filter");
            return Ok((None, calls));
        }
        let put_back = FilterPutBack {
            wheel_id,
            slot: found,
        };
        debug!(filter_wheel_id = %put_back.wheel_id, filter, found, "setting the train's centring filter");
        if let Err(e) = self
            .turn_filter_wheel(
                &put_back.wheel_id,
                WheelSlot::Named(filter),
                lease_id,
                cancel,
            )
            .await
        {
            let message = format!("center_on_target: failed to set centring filter {filter}: {e}");
            drop(calls);
            return Err(
                match self
                    .settle_put_back(Some(put_back), lease_id, cancel.is_cancelled())
                    .await
                {
                    None => message,
                    Some(put_back_error) => format!("{message}; {put_back_error}"),
                },
            );
        }
        Ok((Some(put_back), calls))
    }

    /// Put the wheel back once the loop, or the turn to the centring
    /// filter, has ended: before the call answers, so its caller finds
    /// the filter it left; or, for a cancelled call, on a task of its
    /// own, so the call answers at once. The unsafe transition waits for
    /// the calls it cancels before it parks the mount, and a wheel move
    /// cannot touch the park, so the wheel turns back while the mount
    /// parks and the covers close. That put-back has no caller left to
    /// tell of its failure, which is logged at `warn!`. `Some` is the
    /// error of a put-back the call waited for.
    async fn settle_put_back(
        &self,
        put_back: Option<FilterPutBack>,
        lease_id: Option<&str>,
        cancelled: bool,
    ) -> Option<String> {
        let put_back = put_back?;
        if !cancelled {
            return self.put_back_filter(&put_back, lease_id).await.err();
        }
        debug!(filter_wheel_id = %put_back.wheel_id, "the centring was cancelled; putting the filter wheel back on a task of its own");
        let handler = self.clone();
        let lease_id = lease_id.map(str::to_owned);
        tokio::spawn(async move {
            if let Err(e) = handler
                .put_back_filter(&put_back, lease_id.as_deref())
                .await
            {
                warn!("{e}");
            }
        });
        None
    }

    /// Turn the wheel back to the slot a centring found it in, on a
    /// handle no cancellation reaches: a workflow that remembers its
    /// filter takes its next frame without reading the wheel, and a
    /// wheel move moves no mount. Under the call's lease, or without it
    /// once the lease has ended under the call — at the unsafe
    /// transition, say, which ends every lease before it cancels the
    /// calls — unless an operator force-released it, which asks its
    /// holder to touch nothing more. `Err` names the wheel and the
    /// filter it was to hold.
    async fn put_back_filter(
        &self,
        put_back: &FilterPutBack,
        lease_id: Option<&str>,
    ) -> Result<(), String> {
        debug!(filter_wheel_id = %put_back.wheel_id, slot = put_back.slot, "putting the filter wheel back after centring");
        let uncancellable = Cancel::never();
        let turn_back = |lease_id| {
            self.turn_filter_wheel(
                &put_back.wheel_id,
                WheelSlot::Position(put_back.slot),
                lease_id,
                &uncancellable,
            )
        };
        let turned = match turn_back(lease_id).await {
            Err(e)
                if lease_id
                    .and_then(|id| self.leases.ended(id))
                    .is_some_and(|end| end != LeaseEnd::ForceReleased) =>
            {
                debug!(error = %e, "the train lease has ended; putting the filter wheel back without it");
                turn_back(None).await
            }
            turned => turned,
        };
        turned.map(|_| ()).map_err(|e| {
            let name = self
                .equipment
                .find_filter_wheel(&put_back.wheel_id)
                .and_then(|entry| entry.config.filter_name_at(put_back.slot))
                .map_or_else(|| format!("Filter {}", put_back.slot), str::to_string);
            format!(
                "center_on_target: failed to put filter wheel '{}' back on {name} (slot {}): {e}",
                put_back.wheel_id, put_back.slot
            )
        })
    }

    /// Emit the `centering` started envelope with its advisory
    /// outer-loop deadlines: per-iteration slews/captures carry their
    /// own deadlines; this sizes the whole loop for the Sentinel
    /// watchdog. rp does not enforce it.
    fn emit_centering_started(
        &self,
        operation_id: &str,
        started_at: Timestamp,
        camera_id: &str,
        cot: &imaging::tools::center_on_target::CenterOnTargetParams,
    ) {
        let (predicted_ms, max_ms) = super::super::internals::centering_deadlines(
            cot.max_attempts,
            cot.duration,
            self.centering.solve_time_estimate,
            self.centering.slew_overhead_estimate,
        );
        self.event_bus.emit_operation(
            crate::events::EventEnvelope::started(
                "centering",
                operation_id,
                started_at,
                serde_json::json!({
                    "camera_id": camera_id,
                    "ra": cot.ra,
                    "dec": cot.dec,
                    "tolerance_arcsec": cot.tolerance_arcsec,
                    "max_attempts": cot.max_attempts,
                }),
            )
            .with_deadlines(predicted_ms, max_ms),
        );
    }

    /// The `centering_iteration` event emitter threaded into the
    /// iteration loop.
    fn centering_iteration_emitter(
        &self,
        camera_id: String,
    ) -> impl Fn(&imaging::tools::center_on_target::IterationRecord) {
        let event_bus = self.event_bus.clone();
        move |rec: &imaging::tools::center_on_target::IterationRecord| {
            // The record's own fields — those of a solved or of an
            // unsolved frame — plus the camera.
            let mut payload = serde_json::to_value(rec).unwrap_or(serde_json::Value::Null);
            if let Some(fields) = payload.as_object_mut() {
                fields.insert(
                    "camera_id".to_string(),
                    serde_json::Value::String(camera_id.clone()),
                );
            }
            event_bus.emit("centering_iteration", payload);
        }
    }
}

/// A centring's own calls under its lease, on the camera and on the
/// mount, which keep the lease alive while the loop runs.
type LeaseCalls = (Option<LeaseCall>, Option<LeaseCall>);

/// The slot a centring found the train's wheel in, which it puts back
/// once the loop ends.
struct FilterPutBack {
    wheel_id: String,
    slot: usize,
}

/// Body validation for the coordinate/exposure parameters, in input
/// order so the missing-parameter outline always points at the first
/// missing field.
fn cot_params_from(
    params: &CenterOnTargetToolParams,
) -> Result<imaging::tools::center_on_target::CenterOnTargetParams, Box<CallToolResult>> {
    let Some(ra) = params.ra else {
        return Err(Box::new(tool_error!("missing required parameter: ra")));
    };
    let Some(dec) = params.dec else {
        return Err(Box::new(tool_error!("missing required parameter: dec")));
    };
    let Some(duration) = params.duration else {
        return Err(Box::new(tool_error!(
            "missing required parameter: duration"
        )));
    };
    let Some(tolerance_arcsec) = params.tolerance_arcsec else {
        return Err(Box::new(tool_error!(
            "missing required parameter: tolerance_arcsec"
        )));
    };
    let Some(max_attempts) = params.max_attempts else {
        return Err(Box::new(tool_error!(
            "missing required parameter: max_attempts"
        )));
    };
    Ok(imaging::tools::center_on_target::CenterOnTargetParams {
        ra,
        dec,
        duration,
        tolerance_arcsec,
        max_attempts,
    })
}

/// Adapter satisfying the three [`center_on_target`] traits
/// (`CaptureOps`, `PlateSolveOps`, `MountOps`) by delegating to the
/// existing [`McpHandler`] helpers.
///
/// `PlateSolveOps` calls back into the in-process `plate_solve`
/// handler with only the frame's `document_id`, so its recorded
/// pointing is the hint and the hours→degrees conversion lives in
/// exactly one place (the `plate_solve` Contract).
/// `MountOps::sync_to` calls `do_sync_mount` after dividing the
/// solved degrees by 15 to match Alpaca's RA-in-hours convention.
/// `MountOps::slew_to` calls `do_slew_keeping_pier_side` with the
/// operator-configured `settle_after_slew` so iteration cadence honours
/// rig-specific mechanical settle.
pub(crate) struct CenterOnTargetAdapter<'a> {
    pub(crate) handler: &'a McpHandler,
    pub(crate) camera_id: String,
    /// The binning every iteration's frame is captured at, resolved
    /// once for the loop.
    pub(crate) binning: rp_vocabulary::Binning,
    /// The readout mode, gain and offset every iteration's capture
    /// writes: the train's centring settings, `None` leaving the
    /// camera's.
    pub(crate) readout_mode: Option<ReadoutModeRequest>,
    pub(crate) gain: Option<i32>,
    pub(crate) offset: Option<i32>,
    /// The train lease every iteration's capture runs under.
    pub(crate) lease_id: Option<String>,
    /// Per-request progress sink (or `None` when the client did not
    /// supply a `progressToken`). Threaded into every `do_capture` /
    /// `do_slew_blocking` call below so the inner poll loops emit
    /// `notifications/progress` against the compound tool's own
    /// session.
    pub(crate) progress: Option<ProgressSink>,
    /// The compound call's cancel handle, threaded into every inner
    /// helper so a cancelled centering stops at its current step.
    pub(crate) cancel: Cancel,
}

impl CenterOnTargetAdapter<'_> {
    fn emitter(&self) -> Option<&dyn ProgressEmitter> {
        self.progress.as_ref().map(ProgressSink::as_emitter)
    }
}

#[async_trait::async_trait]
impl imaging::tools::center_on_target::CaptureOps for CenterOnTargetAdapter<'_> {
    async fn capture(&self, duration: Duration) -> std::result::Result<String, String> {
        let (_image_path, document_id) = self
            .handler
            .do_capture(
                CaptureRequest {
                    camera_id: &self.camera_id,
                    duration,
                    binning: self.binning,
                    gain: self.gain,
                    offset: self.offset,
                    readout_mode: self.readout_mode.clone(),
                    target: None,
                    frame_type: None,
                    light_source: None,
                    lease_id: self.lease_id.as_deref(),
                },
                self.emitter(),
                &self.cancel,
            )
            .await?;
        Ok(document_id)
    }
}

#[async_trait::async_trait]
impl imaging::tools::center_on_target::PlateSolveOps for CenterOnTargetAdapter<'_> {
    async fn solve(
        &self,
        document_id: &str,
    ) -> std::result::Result<
        imaging::tools::center_on_target::SolveOutcome,
        imaging::tools::center_on_target::SolveFailure,
    > {
        // Same in-process body the standalone `plate_solve` MCP
        // tool uses (configured-check, document resolution, hint
        // sourcing, request build, error mapping, `wcs`
        // persistence) — both go through `do_plate_solve` so
        // future changes to defaults / validation / persistence
        // land in one place. center_on_target passes no hints, so
        // the fresh frame's recorded pointing — what the mount
        // reported as the exposure started — is the position hint,
        // matching the `plate_solve` Contract verbatim.
        let input = DoPlateSolveInput {
            document_id: Some(document_id),
            image_path: None,
            pointing_hint: None,
            blind: false,
            fov_hint_deg: None,
            search_radius_deg: None,
            timeout: None,
        };
        // A solve moves nothing, but a cancelled centering should not
        // sit through one before it notices.
        let out = tokio::select! {
            biased;
            () = self.cancel.cancelled() => {
                return Err(imaging::tools::center_on_target::SolveFailure::Failed(
                    self.cancel.error(),
                ));
            }
            out = self.handler.do_plate_solve(input) => out?,
        };
        Ok(imaging::tools::center_on_target::SolveOutcome {
            ra_center_deg: out.ra_center,
            dec_center_deg: out.dec_center,
        })
    }
}

#[async_trait::async_trait]
impl imaging::tools::center_on_target::MountOps for CenterOnTargetAdapter<'_> {
    async fn sync_to(&self, ra_deg: f64, dec_deg: f64) -> std::result::Result<(), String> {
        // The driver works in degrees; Alpaca's RA is hours.
        let ra_hours = ra_deg / 15.0;
        self.handler.do_sync_mount(ra_hours, dec_deg).await
    }
    async fn slew_to(
        &self,
        ra_hours: f64,
        dec_deg: f64,
    ) -> std::result::Result<(), imaging::tools::center_on_target::SlewFailure> {
        let settle = self
            .handler
            .equipment
            .find_mount()
            .and_then(|m| m.config.settle_after_slew)
            .unwrap_or_default();
        self.handler
            .do_slew_keeping_pier_side(ra_hours, dec_deg, settle, self.emitter(), &self.cancel)
            .await
            .map(|_| ())
    }
}
