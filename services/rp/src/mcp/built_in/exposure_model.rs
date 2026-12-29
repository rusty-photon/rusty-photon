//! The published exposure model's tools (rp.md § Published Exposure
//! Model): `publish_exposure_model`, which the exposure-model provider
//! hands its document to, and `get_exposure_model`, which reads it.

use jiff::Timestamp;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::{tool, tool_router};
use rp_exposure_model::{CameraMode, ExposureModel};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::super::handler::McpHandler;
use super::super::{tool_error, tool_success};
use crate::exposure_model::CameraIdentity;

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct GetExposureModelParams {}

/// A camera entry and what the lookup makes of it.
#[derive(Debug, Serialize)]
struct CameraModeStanding {
    #[serde(flatten)]
    mode: CameraMode,
    /// The configured camera the entry is of; `null` for none.
    camera_id: Option<String>,
    /// Whether rp uses the entry.
    applies: bool,
    /// Why it does not; `null` when it does.
    reason: Option<String>,
}

impl CameraModeStanding {
    /// What the lookup makes of `mode` among the `cameras`, each by its
    /// roster id.
    fn of(mode: CameraMode, cameras: &[(String, CameraIdentity)]) -> Self {
        let Some((camera_id, identity)) =
            cameras.iter().find(|(_, identity)| identity.names(&mode))
        else {
            return Self {
                mode,
                camera_id: None,
                applies: false,
                reason: Some("no configured camera reports this unique_id".to_owned()),
            };
        };
        let reason = identity.other_driver_than(&mode).map(|reported| {
            format!(
                "camera '{camera_id}' reports driver version '{reported}', and this was measured with '{}'",
                mode.driver_version
            )
        });
        Self {
            mode,
            camera_id: Some(camera_id.clone()),
            applies: reason.is_none(),
            reason,
        }
    }
}

#[tool_router(router = tool_router_exposure_model, vis = "pub")]
impl McpHandler {
    #[tool(
        description = "Store the exposure model the exposure-model provider fitted, replacing the stored one whole: fitted_at (RFC 3339) and camera_modes, each a camera (unique_id, driver_version) at a readout_mode, gain, offset and binning with its bias_adu, conversion_gain_e_per_adu, read_noise_e, usable_well_e and measured_at. Refuses one fitted before the stored one, one more than 5 minutes ahead of rp's clock, and one that names a camera and settings twice. Kept in rp's data directory across restarts. Returns fitted_at and how many camera_modes were stored. Moves nothing"
    )]
    pub(crate) async fn publish_exposure_model(
        &self,
        Parameters(model): Parameters<ExposureModel>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let Some(published) = &self.exposure_model else {
            return Ok(tool_error!(
                "publish_exposure_model: rp keeps no exposure model"
            ));
        };
        let (fitted_at, camera_modes) = (model.fitted_at, model.camera_modes.len());
        match published.publish(model, Timestamp::now()).await {
            Ok(()) => Ok(tool_success!({
                "fitted_at": fitted_at.to_string(),
                "camera_modes": camera_modes,
            })),
            Err(e) => Ok(tool_error!("publish_exposure_model: {}", e)),
        }
    }

    #[tool(
        description = "Read the stored exposure model: published (false when none was stored), fitted_at, and camera_modes as they were published, each with the camera_id of the configured camera it is of (null for none), whether rp uses it (applies) and, when it does not, the reason: no configured camera reports its unique_id, or that camera now reports another driver version. Moves nothing"
    )]
    pub(crate) async fn get_exposure_model(
        &self,
        Parameters(_params): Parameters<GetExposureModelParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let model = self
            .exposure_model
            .as_ref()
            .and_then(|published| published.current());
        let cameras: Vec<(String, CameraIdentity)> = self
            .equipment
            .cameras
            .iter()
            .map(|camera| (camera.id.clone(), CameraIdentity::of(camera)))
            .collect();
        let camera_modes: Vec<CameraModeStanding> = model
            .iter()
            .flat_map(|model| model.camera_modes.iter().cloned())
            .map(|mode| CameraModeStanding::of(mode, &cameras))
            .collect();
        Ok(tool_success!({
            "published": model.is_some(),
            "fitted_at": model.as_ref().map(|model| model.fitted_at.to_string()),
            "camera_modes": camera_modes,
        }))
    }
}
