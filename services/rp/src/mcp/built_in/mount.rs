use std::time::Duration;

use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::service::RequestContext;
use rmcp::{tool, tool_router, RoleServer};
use schemars::JsonSchema;
use serde::Deserialize;
use tracing::debug;

use super::super::handler::McpHandler;
use super::super::inflight::Cancel;
use super::super::progress::{ProgressEmitter, ProgressSink};
use super::super::{tool_error, tool_success};
use crate::train_lease::Reach;
use jiff::Timestamp;

/// How often `unpark` reads `AtPark` while it waits for the mount to read
/// unparked.
const UNPARK_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// How long `unpark` waits for the mount to read unparked after the
/// driver has answered `Unpark` (rp.md § Built-in Tools).
pub(crate) const UNPARK_DEADLINE: Duration = Duration::from_secs(10);

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SlewParams {
    /// Right ascension in decimal hours, [0, 24).
    #[serde(default)]
    pub ra: Option<f64>,
    /// Declination in decimal degrees, [-90, 90].
    #[serde(default)]
    pub dec: Option<f64>,
    /// Optional per-call settle override. Wins over the mount config's
    /// `settle_after_slew`. Pass `"0s"` to skip the configured default.
    #[serde(default, with = "humantime_serde::option")]
    #[schemars(with = "Option<String>")]
    pub settle_after: Option<Duration>,
    /// The train lease the call runs under (docs/services/rp.md § Train
    /// Lease). Without it, while a lease claims the mount, the call is
    /// refused at once, naming the lease.
    #[serde(default)]
    pub lease_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SyncMountParams {
    /// Right ascension in decimal hours, [0, 24).
    #[serde(default)]
    pub ra: Option<f64>,
    /// Declination in decimal degrees, [-90, 90].
    #[serde(default)]
    pub dec: Option<f64>,
    /// The train lease the call runs under (docs/services/rp.md § Train
    /// Lease). Without it, while a lease claims the mount, the call is
    /// refused at once, naming the lease.
    #[serde(default)]
    pub lease_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SetTrackingParams {
    pub enabled: bool,
    /// The train lease the call runs under (docs/services/rp.md § Train
    /// Lease). Without it, while a lease claims the mount, the call is
    /// refused at once, naming the lease.
    #[serde(default)]
    pub lease_id: Option<String>,
}

/// Empty parameter struct for `get_tracking` — the tool takes no input.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetTrackingParams {}

/// Empty parameter struct for `get_mount_position` — the tool takes no input.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetMountPositionParams {}

/// Parameters of `park`, a securing call.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct ParkParams {
    /// The caller's train lease, if it holds one (docs/services/rp.md
    /// § Train Lease): a securing call passes every lease, and keeps
    /// alive the one it carries.
    #[serde(default)]
    pub lease_id: Option<String>,
}

/// Parameters of `unpark`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct UnparkParams {
    /// The train lease the call runs under (docs/services/rp.md § Train
    /// Lease). Without it, while a lease claims the mount, the call is
    /// refused at once, naming the lease.
    #[serde(default)]
    pub lease_id: Option<String>,
}

/// Empty parameter struct for `get_park_state` — the tool takes no input.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetParkStateParams {}

/// Parameters of `abort_slew`, a securing call.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct AbortSlewParams {
    /// The caller's train lease, if it holds one (docs/services/rp.md
    /// § Train Lease): a securing call passes every lease, and keeps
    /// alive the one it carries.
    #[serde(default)]
    pub lease_id: Option<String>,
}

/// Parameters of `acknowledge_meridian_flip`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct AcknowledgeMeridianFlipParams {
    /// The train lease the call runs under (docs/services/rp.md § Train
    /// Lease). Without it, while a lease claims the mount, the call is
    /// refused at once, naming the lease.
    #[serde(default)]
    pub lease_id: Option<String>,
}

#[tool_router(router = tool_router_mount, vis = "pub")]
impl McpHandler {
    #[tool(
        description = "Slew the mount to equatorial coordinates (RA hours, Dec degrees). Blocks until the mount reports Slewing == false plus the configured / per-call settle. Tracking must be on before calling — propagates the Alpaca error otherwise."
    )]
    #[expect(
        clippy::significant_drop_tightening,
        reason = "clippy counts a held rmcp Peer as a lock guard: its channel's messages can carry a tokio OwnedSemaphorePermit; holding a Peer holds no lock"
    )]
    pub(crate) async fn slew(
        &self,
        Parameters(params): Parameters<SlewParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        // Build the sink once and delegate so the testable body
        // doesn't have to take a real `RequestContext` (rmcp's
        // `Peer::new` is `pub(crate)`, so unit tests can't build
        // a peer themselves).
        let sink = ProgressSink::from_request_context(&ctx);
        let emitter = sink.as_ref().map(ProgressSink::as_emitter);
        let cancel = Cancel::from_context(&ctx);
        self.slew_inner(params, emitter, &cancel).await
    }

    /// Body of the `slew` MCP tool, split out so unit tests can pass
    /// `None` for the progress emitter without constructing a real
    /// rmcp `Peer` (its constructor is `pub(crate)` in rmcp).
    pub(crate) async fn slew_inner(
        &self,
        params: SlewParams,
        progress: Option<&dyn ProgressEmitter>,
        cancel: &Cancel,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        // Presence first (ra, then dec), then range through
        // `validate_icrs` (ra, then dec), so the error message points at
        // the first missing or out-of-range field.
        let Some(ra) = params.ra else {
            return Ok(tool_error!("missing required parameter: ra"));
        };
        let Some(dec) = params.dec else {
            return Ok(tool_error!("missing required parameter: dec"));
        };
        if let Err(e) = crate::planner::primitives::validate_icrs(ra, dec) {
            return Ok(tool_error!("{}", e));
        }
        let _call = match self.lease_call("slew", params.lease_id.as_deref(), Reach::Mount) {
            Ok(call) => call,
            Err(e) => return Ok(tool_error!("{}", e)),
        };

        // Resolve `settle_after`: explicit per-call value wins; otherwise
        // pull the mount's configured default (or zero if no mount is
        // configured — `do_slew_blocking` below calls `resolve_mount`
        // and surfaces the "no mount configured" error in that case).
        let settle_after = params.settle_after.unwrap_or_else(|| {
            self.equipment
                .find_mount()
                .map_or_else(Duration::default, |entry| {
                    entry.config.settle_after_slew.unwrap_or_default()
                })
        });

        match self
            .do_slew_blocking(ra, dec, settle_after, progress, cancel)
            .await
        {
            Ok((actual_ra, actual_dec)) => Ok(tool_success!({
                "actual_ra": actual_ra,
                "actual_dec": actual_dec,
            })),
            Err(e) => Ok(tool_error!("{}", e)),
        }
    }

    #[tool(
        description = "Sync the mount's reported position to the given equatorial coordinates (RA hours, Dec degrees). Immediate; no polling."
    )]
    pub(crate) async fn sync_mount(
        &self,
        Parameters(params): Parameters<SyncMountParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let Some(ra) = params.ra else {
            return Ok(tool_error!("missing required parameter: ra"));
        };
        let Some(dec) = params.dec else {
            return Ok(tool_error!("missing required parameter: dec"));
        };
        if let Err(e) = crate::planner::primitives::validate_icrs(ra, dec) {
            return Ok(tool_error!("{}", e));
        }
        let _call = match self.lease_call("sync_mount", params.lease_id.as_deref(), Reach::Mount) {
            Ok(call) => call,
            Err(e) => return Ok(tool_error!("{}", e)),
        };

        match self.do_sync_mount(ra, dec).await {
            Ok(()) => Ok(tool_success!({})),
            Err(e) => Ok(tool_error!("{}", e)),
        }
    }

    #[tool(description = "Read the mount's current pointing as RA (hours) / Dec (degrees).")]
    pub(crate) async fn get_mount_position(
        &self,
        Parameters(_params): Parameters<GetMountPositionParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let (_entry, mount) = match self.resolve_mount() {
            Ok(p) => p,
            Err(e) => return Ok(tool_error!("{}", e)),
        };

        let ra = match mount.right_ascension().await {
            Ok(v) => v,
            Err(e) => return Ok(tool_error!("failed to read mount right_ascension: {}", e)),
        };
        let dec = match mount.declination().await {
            Ok(v) => v,
            Err(e) => return Ok(tool_error!("failed to read mount declination: {}", e)),
        };

        Ok(tool_success!({
            "ra": ra,
            "dec": dec,
        }))
    }

    #[tool(
        description = "Read the mount's tracking state and CanSetTracking capability. Fails loud if the Tracking read errors."
    )]
    pub(crate) async fn get_tracking(
        &self,
        Parameters(_params): Parameters<GetTrackingParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let (_entry, mount) = match self.resolve_mount() {
            Ok(p) => p,
            Err(e) => return Ok(tool_error!("{}", e)),
        };

        let tracking = match mount.tracking().await {
            Ok(v) => v,
            Err(e) => return Ok(tool_error!("failed to read mount tracking: {}", e)),
        };
        let can_set_tracking = match mount.can_set_tracking().await {
            Ok(v) => v,
            Err(e) => return Ok(tool_error!("failed to read mount can_set_tracking: {}", e)),
        };

        Ok(tool_success!({
            "tracking": tracking,
            "can_set_tracking": can_set_tracking,
        }))
    }

    #[tool(description = "Enable or disable the mount's sidereal tracking drive.")]
    pub(crate) async fn set_tracking(
        &self,
        Parameters(params): Parameters<SetTrackingParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let cancel = Cancel::from_context(&ctx);
        self.set_tracking_inner(params, &cancel).await
    }

    /// Body of the `set_tracking` MCP tool. Gated (rp.md § Safety →
    /// In-Flight Tool Calls): the single driver call races the cancel
    /// handle, so a handle already cancelled when the body runs never
    /// touches the drive, and a cancel landing mid-call drops the
    /// request — the transition's own park settles tracking either way.
    pub(crate) async fn set_tracking_inner(
        &self,
        params: SetTrackingParams,
        cancel: &Cancel,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let _call = match self.lease_call("set_tracking", params.lease_id.as_deref(), Reach::Mount)
        {
            Ok(call) => call,
            Err(e) => return Ok(tool_error!("{}", e)),
        };
        let (_entry, mount) = match self.resolve_mount() {
            Ok(p) => p,
            Err(e) => return Ok(tool_error!("{}", e)),
        };

        debug!(enabled = params.enabled, "setting mount tracking");
        tokio::select! {
            biased;
            () = cancel.cancelled() => Ok(tool_error!("{}", cancel.error())),
            result = mount.set_tracking(params.enabled) => match result {
                Ok(()) => Ok(tool_success!({})),
                Err(e) => Ok(tool_error!("failed to set tracking: {}", e)),
            },
        }
    }

    #[tool(
        description = "Park the mount: invoke ASCOM Park, then poll AtPark every 100 ms until it reports parked, bounded by a predicted worst-case-traverse deadline (not a flat ceiling). Per ASCOM, a successful park clears Tracking. Unlike slew, park does NOT auto-abort on timeout — call abort_slew explicitly to interrupt a stuck park."
    )]
    #[expect(
        clippy::significant_drop_tightening,
        reason = "clippy counts a held rmcp Peer as a lock guard: its channel's messages can carry a tokio OwnedSemaphorePermit; holding a Peer holds no lock"
    )]
    pub(crate) async fn park(
        &self,
        Parameters(params): Parameters<ParkParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let sink = ProgressSink::from_request_context(&ctx);
        let emitter = sink.as_ref().map(ProgressSink::as_emitter);
        let cancel = Cancel::from_context(&ctx);
        self.park_inner(params, emitter, &cancel).await
    }

    /// Body of the `park` MCP tool, split out so unit tests can pass
    /// `None` for the progress emitter without constructing a real
    /// rmcp `Peer`. A securing call: it passes every train lease, and
    /// keeps alive the one it carries.
    pub(crate) async fn park_inner(
        &self,
        params: ParkParams,
        progress: Option<&dyn ProgressEmitter>,
        cancel: &Cancel,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let _call = self.securing_call(params.lease_id.as_deref());
        match self.do_park_blocking(progress, cancel).await {
            Ok(()) => Ok(tool_success!({})),
            Err(e) => Ok(tool_error!("{}", e)),
        }
    }

    #[tool(
        description = "Unpark the mount: invoke ASCOM Unpark, then poll AtPark every 100 ms until it reads false, so the next slew does not meet a mount that still reads parked. Fails when the mount still reads parked 10 s after the Unpark. Does NOT auto-enable Tracking; call set_tracking explicitly before slewing."
    )]
    pub(crate) async fn unpark(
        &self,
        Parameters(params): Parameters<UnparkParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let cancel = Cancel::from_context(&ctx);
        self.unpark_inner(params, &cancel).await
    }

    /// Body of the `unpark` MCP tool. Gated (rp.md § Safety → In-Flight
    /// Tool Calls): the driver call and the `AtPark` wait after it race
    /// the cancel handle, so a handle already cancelled when the body
    /// runs never clears `AtPark`, a cancel landing mid-call drops the
    /// request and one landing during the wait ends it — the
    /// transition's own park re-secures the mount either way. A lease
    /// that claims the mount refuses it without that lease's id.
    pub(crate) async fn unpark_inner(
        &self,
        params: UnparkParams,
        cancel: &Cancel,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let _call = match self.lease_call("unpark", params.lease_id.as_deref(), Reach::Mount) {
            Ok(call) => call,
            Err(e) => return Ok(tool_error!("{}", e)),
        };
        let (_entry, mount) = match self.resolve_mount() {
            Ok(p) => p,
            Err(e) => return Ok(tool_error!("{}", e)),
        };

        // Mount resolved — wrap the unpark and its `AtPark` wait in the
        // operation triple, so `unpark_complete` means the mount reads
        // unparked. A resolve failure above emits nothing, matching the
        // other tools.
        let operation_id = uuid::Uuid::new_v4().to_string();
        let started_at = Timestamp::now();
        self.event_bus
            .emit_operation(crate::events::EventEnvelope::started(
                "unpark",
                &operation_id,
                started_at,
                serde_json::json!({}),
            ));

        debug!("unparking mount");
        let outcome = tokio::select! {
            biased;
            () = cancel.cancelled() => Err(cancel.error()),
            result = mount.unpark() => result.map_err(|e| format!("failed to unpark: {e}")),
        };
        let outcome = match outcome {
            Ok(()) => wait_until_unparked(&*mount, cancel).await,
            Err(e) => Err(e),
        };
        match outcome {
            Ok(()) => {
                self.event_bus
                    .emit_operation(crate::events::EventEnvelope::complete(
                        "unpark",
                        &operation_id,
                        started_at,
                        serde_json::json!({}),
                    ));
                Ok(tool_success!({}))
            }
            Err(e) => {
                self.event_bus
                    .emit_operation(crate::events::EventEnvelope::failed(
                        "unpark",
                        &operation_id,
                        started_at,
                        &e,
                    ));
                Ok(tool_error!("{}", e))
            }
        }
    }

    #[tool(
        description = "Read the mount's park state and capabilities: AtPark, CanPark, CanUnpark, and park_matches_power_up_pose: the driver's answer to its read-only ParkMatchesPowerUpPose Action when SupportedActions lists it (whether a power cut and power-up seed the mount where it parks), else (a failed SupportedActions read included) the mount entry's power_cut_keeps_pose, else null. Fails loud on the AtPark read error (the load-bearing field) and on a failed read of a listed Action."
    )]
    pub(crate) async fn get_park_state(
        &self,
        Parameters(_params): Parameters<GetParkStateParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let (entry, mount) = match self.resolve_mount() {
            Ok(p) => p,
            Err(e) => return Ok(tool_error!("{}", e)),
        };

        let at_park = match mount.at_park().await {
            Ok(v) => v,
            Err(e) => return Ok(tool_error!("failed to read mount at_park: {}", e)),
        };
        let can_park = match mount.can_park().await {
            Ok(v) => v,
            Err(e) => return Ok(tool_error!("failed to read mount can_park: {}", e)),
        };
        let can_unpark = match mount.can_unpark().await {
            Ok(v) => v,
            Err(e) => return Ok(tool_error!("failed to read mount can_unpark: {}", e)),
        };
        let park_matches_power_up_pose =
            match crate::equipment::mount::park_matches_power_up_pose(&*mount, &entry.config).await
            {
                Ok(v) => v,
                Err(e) => return Ok(tool_error!("{}", e)),
            };

        Ok(tool_success!({
            "at_park": at_park,
            "can_park": can_park,
            "can_unpark": can_unpark,
            "park_matches_power_up_pose": park_matches_power_up_pose,
        }))
    }

    #[tool(
        description = "Abort an in-progress mount slew or park. Per ASCOM, only valid while Slewing == true; the natural Alpaca error propagates otherwise."
    )]
    pub(crate) async fn abort_slew(
        &self,
        Parameters(params): Parameters<AbortSlewParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        // A securing call: it passes every train lease.
        let _call = self.securing_call(params.lease_id.as_deref());
        let (_entry, mount) = match self.resolve_mount() {
            Ok(p) => p,
            Err(e) => return Ok(tool_error!("{}", e)),
        };

        debug!("aborting mount slew");
        match mount.abort_slew().await {
            Ok(()) => Ok(tool_success!({})),
            Err(e) => Ok(tool_error!("failed to abort slew: {}", e)),
        }
    }

    #[tool(
        description = "Acknowledge the meridian flip rp reported due (meridian_flip_due): the caller is ready — no frame of its own exposing, nothing of its own moving the mount. Answers at once with acknowledged true and the flip's operation_id while the flip is due, and rp stops guiding and flips the mount in the background (meridian_flip_started / meridian_flip_complete / meridian_flip_failed); answers acknowledged false with the watch's state otherwise, changing nothing."
    )]
    pub(crate) fn acknowledge_meridian_flip(
        &self,
        Parameters(params): Parameters<AcknowledgeMeridianFlipParams>,
        RequestContext { id, .. }: RequestContext<RoleServer>,
    ) -> CallToolResult {
        self.acknowledge_meridian_flip_inner(&params, &id)
    }

    /// Body of `acknowledge_meridian_flip` (rp.md § Meridian Flip Watch,
    /// "Acknowledged"). The flip runs after the call has answered, so it
    /// registers in the in-flight registry under the call's request id as
    /// a gated entry of its own, which the unsafe transition cancels, and
    /// it runs under the lease the call carried.
    pub(crate) fn acknowledge_meridian_flip_inner(
        &self,
        params: &AcknowledgeMeridianFlipParams,
        request_id: &rmcp::model::RequestId,
    ) -> CallToolResult {
        if self.equipment.find_mount().is_none() {
            return tool_error!("no mount configured");
        }
        let Some(flip) = self.meridian_flip.clone() else {
            return tool_error!(
                "the meridian flip watch is off (equipment.mount.meridian_flip.enabled is false)"
            );
        };
        let call = match self.lease_call(
            "acknowledge_meridian_flip",
            params.lease_id.as_deref(),
            Reach::Mount,
        ) {
            Ok(call) => call,
            Err(e) => return tool_error!("{}", e),
        };
        let from = match flip.acknowledge() {
            Ok(side) => side,
            Err(state) => {
                debug!(state, "meridian flip acknowledged with none due");
                return tool_success!({ "acknowledged": false, "state": state });
            }
        };
        let operation_id = uuid::Uuid::new_v4().to_string();
        let (registration, cancel) = self.in_flight.register(
            request_id,
            "acknowledge_meridian_flip",
            super::super::gate::ToolClass::Gated,
            &tokio_util::sync::CancellationToken::new(),
        );
        // The dispatch checked the gate before this body ran. An unsafe
        // transition that swept the registry since then missed the flip's
        // entry, and it closes the gate before it sweeps: a closed gate
        // now means the flip is cancelled before it starts.
        if !self.safety.is_safe() {
            cancel.cancel(super::super::inflight::CancelReason::Safety);
        }
        let flip_ctx = self.flip_context();
        let acknowledged_at = Timestamp::now();
        let flip_operation_id = operation_id.clone();
        debug!(%operation_id, "meridian flip acknowledged; flipping the mount");
        tokio::spawn(async move {
            let _registration = registration;
            let _call = call;
            crate::meridian_flip::run_flip(
                &flip_ctx,
                &flip,
                from,
                &flip_operation_id,
                acknowledged_at,
                &cancel,
            )
            .await;
        });
        tool_success!({ "acknowledged": true, "operation_id": operation_id })
    }
}

/// Poll `AtPark` every [`UNPARK_POLL_INTERVAL`] until it reads `false`,
/// bounded by [`UNPARK_DEADLINE`]. A driver can answer `Unpark` while it
/// still reads parked, and refuses a slew in that moment as illegal while
/// parked, so `unpark` answers only once the mount reads unparked. The
/// first read comes at once: a mount that reads unparked then answers
/// without a pause.
///
/// A failed read counts as still parked and the wait goes on: a read that
/// fails once must not fail an unpark the driver has made. The error at
/// the deadline names the last read's failure when it failed. A read in
/// flight at the deadline is dropped, so a hung read cannot hold the call
/// past it. `cancel` ends the wait; the driver has unparked by then, and
/// the transition's own park re-secures the mount.
async fn wait_until_unparked(
    mount: &dyn ascom_alpaca::api::Telescope,
    cancel: &Cancel,
) -> std::result::Result<(), String> {
    let deadline = tokio::time::sleep(UNPARK_DEADLINE);
    tokio::pin!(deadline);
    let mut last_error = None;
    loop {
        tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(cancel.error()),
            read = mount.at_park() => match read {
                Ok(false) => return Ok(()),
                Ok(true) => {
                    debug!("mount still reads parked after unpark; reading AtPark again");
                    last_error = None;
                }
                Err(e) => {
                    debug!(error = %e, "AtPark read failed while waiting for the mount to read unparked");
                    last_error = Some(e);
                }
            },
            () = &mut deadline => return Err(unpark_deadline_error(last_error)),
        }
        tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(cancel.error()),
            () = &mut deadline => return Err(unpark_deadline_error(last_error)),
            () = tokio::time::sleep(UNPARK_POLL_INTERVAL) => {}
        }
    }
}

/// The error of an unpark whose mount did not read unparked by
/// [`UNPARK_DEADLINE`]: it names the last read's failure when that read
/// failed.
fn unpark_deadline_error(last_error: Option<ascom_alpaca::ASCOMError>) -> String {
    last_error.map_or_else(
        || format!("the mount still reads parked {UNPARK_DEADLINE:?} after unpark"),
        |e| format!(
            "the mount did not read unparked within {UNPARK_DEADLINE:?} of unpark; its last AtPark read failed: {e}"
        ),
    )
}
