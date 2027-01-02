//! The `start_cooldown` / `start_warmup` / `get_cooling_status` tools
//! (rp.md § Camera Cooling).
//!
//! The workflow decides when to cool and when to warm, rp decides which
//! rung. The two commands are ungated (a cooler setpoint is indoor work;
//! a warm-up secures), return with the cameras they drive without
//! waiting for a ramp, and are idempotent; the status is where a
//! workflow reads that a pass is over. The bodies live in
//! [`crate::cooling::CoolingController`].

use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::{tool, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;
use tracing::debug;

use super::super::handler::McpHandler;
use super::super::{tool_error, tool_success};
use crate::train_lease::Reach;

/// Parameters of `start_cooldown`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct StartCooldownParams {
    /// The train lease the call runs under (docs/services/rp.md § Train
    /// Lease). Without it, while a lease holds or drains a camera with
    /// a ladder, the call is refused at once, naming the lease.
    #[serde(default)]
    pub lease_id: Option<String>,
}

/// Parameters of `start_warmup`, a securing call.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct StartWarmupParams {
    /// The caller's train lease, if it holds one (docs/services/rp.md
    /// § Train Lease): a securing call passes every lease, and keeps
    /// alive the one it carries.
    #[serde(default)]
    pub lease_id: Option<String>,
}

/// Parameters of `get_cooling_status`: exactly one address.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct GetCoolingStatusParams {
    /// The camera's roster id. Mutually exclusive with `train_id`.
    #[serde(default)]
    pub camera_id: Option<String>,
    /// An optical train, for its camera. Mutually exclusive with
    /// `camera_id`.
    #[serde(default)]
    pub train_id: Option<String>,
}

#[tool_router(router = tool_router_cooling, vis = "pub")]
impl McpHandler {
    #[tool(
        description = "Cool every camera with a cooler_targets_c ladder to a dark-library \
                       setpoint, in the background: the lowest rung that stabilizes with \
                       power headroom (snapping up past tonight's floor), or cooler off \
                       when none is reachable (cooler_unreachable). A camera with \
                       cooler_max_delta_c starts at the coldest rung the ambient (its train's \
                       focuser probe, the weather station) leaves plausibly reachable. Returns \
                       at once with the camera ids being driven; cooler_stabilized announces \
                       the rung. \
                       Idempotent: a running pass is left alone, a cooler already \
                       regulating at a ladder rung is adopted without re-selection, a \
                       running warm-up is cancelled and superseded. Refused at once while a \
                       train lease other than the one it carries (lease_id) holds a camera \
                       with a ladder, naming that lease"
    )]
    pub(crate) async fn start_cooldown(
        &self,
        Parameters(params): Parameters<StartCooldownParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let Some(cooling) = self.cooling.as_ref() else {
            return Ok(tool_error!("camera cooling is not configured"));
        };
        // It reaches every camera with a ladder (rp.md § Train Lease).
        let laddered: Vec<&str> = self
            .equipment
            .cameras
            .iter()
            .filter(|c| !c.config.cooler_targets_c.is_empty())
            .map(|c| c.id.as_str())
            .collect();
        let _call = match self.lease_call(
            "start_cooldown",
            params.lease_id.as_deref(),
            Reach::Devices(&laddered),
        ) {
            Ok(call) => call,
            Err(e) => return Ok(tool_error!("{}", e)),
        };
        let cameras = cooling.start_cooldown();
        debug!(cameras = ?cameras, "start_cooldown issued");
        Ok(tool_success!({ "cameras": cameras }))
    }

    #[tool(
        description = "What rp is doing with a camera's cooler, by camera_id or by the \
                       train_id whose camera it is: state is cooling while a cooldown pass \
                       is choosing a rung, holding once it holds one (adopted ones \
                       included), warming during a warm-up ramp, off when rp is not cooling \
                       a camera that has a cooler_targets_c ladder (never asked, no rung \
                       reachable, warmed up), unmanaged for a camera without one. \
                       setpoint_c is the setpoint rp last commanded, null when off or \
                       unmanaged. Reads cooling from start_cooldown's answer on until the \
                       pass ends, which every pass does. Reads rp's own record and no \
                       device; get_camera_info reads the sensor"
    )]
    pub(crate) async fn get_cooling_status(
        &self,
        Parameters(params): Parameters<GetCoolingStatusParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let Some(cooling) = self.cooling.as_ref() else {
            return Ok(tool_error!("camera cooling is not configured"));
        };
        let camera_id = match self.resolve_camera_addressing(
            "get_cooling_status",
            params.camera_id.as_deref(),
            params.train_id.as_deref(),
        ) {
            Ok(id) => id,
            Err(result) => return Ok(*result),
        };
        let Some(status) = cooling.status(&camera_id) else {
            return Ok(tool_error!("camera not found: {}", camera_id));
        };
        debug!(camera_id, ?status, "cooling status read");
        Ok(tool_success!({
            "camera_id": camera_id,
            "state": status.state,
            "setpoint_c": status.setpoint_c,
        }))
    }

    #[tool(
        description = "Ramp every camera rp is cooling warm (+5 °C steps) and switch its \
                       cooler off, in the background, and every camera with a \
                       cooler_targets_c ladder whose cooler reads running (CoolerOn, or \
                       CoolerPower above 0) though rp holds no record of cooling it; \
                       cooler_warmup_started / \
                       cooler_warmup_complete bracket the ramp. A cooldown pass still \
                       running is taken over: it is cancelled and the ramp starts from \
                       the setpoint it had commanded. Returns, once it has read the \
                       cooler of each laddered camera rp holds no record for, with the \
                       camera ids being warmed (empty when there are none). Idempotent: \
                       a running ramp is left alone"
    )]
    pub(crate) async fn start_warmup(
        &self,
        Parameters(params): Parameters<StartWarmupParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let Some(cooling) = self.cooling.as_ref() else {
            return Ok(tool_error!("camera cooling is not configured"));
        };
        let _call = self.securing_call(params.lease_id.as_deref());
        let cameras = cooling.start_warmup().await;
        debug!(cameras = ?cameras, "start_warmup issued");
        Ok(tool_success!({ "cameras": cameras }))
    }
}
