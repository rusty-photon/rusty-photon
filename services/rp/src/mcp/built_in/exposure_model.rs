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

/// An entry and what the lookups make of it.
#[derive(Debug, Serialize)]
struct Standing<T> {
    #[serde(flatten)]
    entry: T,
    /// The configured camera the entry is of; `null` for none.
    camera_id: Option<String>,
    /// Whether rp uses the entry.
    applies: bool,
    /// Why it does not; `null` when it does.
    reason: Option<String>,
}

/// The configured cameras, each by its roster id.
struct Roster(Vec<(String, CameraIdentity)>);

impl Roster {
    /// What the lookups make of `entry`, of the camera `unique_id`.
    /// `refused` says why they pass over an entry of a camera they know.
    fn standing<T: Clone>(
        &self,
        entry: &T,
        unique_id: &str,
        refused: impl FnOnce(&str, &CameraIdentity) -> Option<String>,
    ) -> Standing<T> {
        let camera = self
            .0
            .iter()
            .find(|(_, identity)| identity.names(unique_id));
        let reason = camera.map_or_else(
            || Some("no configured camera reports this unique_id".to_owned()),
            |(camera_id, identity)| refused(camera_id, identity),
        );
        Standing {
            entry: entry.clone(),
            camera_id: camera.map(|(camera_id, _)| camera_id.clone()),
            applies: reason.is_none(),
            reason,
        }
    }

    fn camera_mode(&self, mode: &CameraMode) -> Standing<CameraMode> {
        self.standing(mode, &mode.unique_id, |camera_id, identity| {
            identity.other_driver_than(mode).map(|reported| {
                format!(
                    "camera '{camera_id}' reports driver version '{reported}', and this was measured with '{}'",
                    mode.driver_version
                )
            })
        })
    }

    /// The standing of an entry of the sky, whose figures the driver
    /// version does not change.
    fn sky<T: Clone>(&self, entry: &T, unique_id: &str) -> Standing<T> {
        self.standing(entry, unique_id, |_, _| None)
    }
}

#[tool_router(router = tool_router_exposure_model, vis = "pub")]
impl McpHandler {
    #[tool(
        description = "Store the exposure model the exposure-model provider fitted, replacing the stored one whole: fitted_at (RFC 3339) and camera_modes, each a camera (unique_id, driver_version) at a readout_mode, gain, offset and binning with its bias_adu, conversion_gain_e_per_adu, read_noise_e, usable_well_e and measured_at; and the sky: sky_filters (per camera and filter, scale_e_per_s_per_nl, extinction_mag_per_airmass, airmass_term), typical_dark_levels (per camera, filter and settings, rate_e_per_s) and target_dark_levels (the same per target); and target_highlights (per camera, target, filter and settings, peak_e_per_s, the brightest region of the target over its sky, with basis measured, frames and at_least, or basis catalogue). Refuses one fitted before the stored one, one more than 5 minutes ahead of rp's clock, one that says a thing twice or leaves a name blank, and a dark level in a filter without a sky_filters entry. Kept in rp's data directory across restarts. Returns fitted_at and how many entries of each section were stored. Moves nothing"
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
        let stored = serde_json::json!({
            "fitted_at": model.fitted_at.to_string(),
            "camera_modes": model.camera_modes.len(),
            "sky_filters": model.sky_filters.len(),
            "typical_dark_levels": model.typical_dark_levels.len(),
            "target_dark_levels": model.target_dark_levels.len(),
            "target_highlights": model.target_highlights.len(),
        });
        match published.publish(model, Timestamp::now()).await {
            Ok(()) => Ok(tool_success!(stored)),
            Err(e) => Ok(tool_error!("publish_exposure_model: {}", e)),
        }
    }

    #[tool(
        description = "Read the stored exposure model: published (false when none was stored), fitted_at, and camera_modes, sky_filters, typical_dark_levels, target_dark_levels and target_highlights as they were published, each entry with the camera_id of the configured camera it is of (null for none), whether rp uses it (applies) and, when it does not, the reason: no configured camera reports its unique_id, or, for a camera mode, that camera now reports another driver version. Moves nothing"
    )]
    pub(crate) async fn get_exposure_model(
        &self,
        Parameters(_params): Parameters<GetExposureModelParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let model = self
            .exposure_model
            .as_ref()
            .and_then(|published| published.current());
        let cameras = Roster(
            self.equipment
                .cameras
                .iter()
                .map(|camera| (camera.id.clone(), CameraIdentity::of(camera)))
                .collect(),
        );
        let Some(model) = model else {
            return Ok(tool_success!({
                "published": false,
                "fitted_at": null,
                "camera_modes": [],
                "sky_filters": [],
                "typical_dark_levels": [],
                "target_dark_levels": [],
                "target_highlights": [],
            }));
        };
        let camera_modes: Vec<_> = model
            .camera_modes
            .iter()
            .map(|mode| cameras.camera_mode(mode))
            .collect();
        let sky_filters: Vec<_> = model
            .sky_filters
            .iter()
            .map(|sky| cameras.sky(sky, &sky.unique_id))
            .collect();
        let typical_dark_levels: Vec<_> = model
            .typical_dark_levels
            .iter()
            .map(|level| cameras.sky(level, &level.unique_id))
            .collect();
        let target_dark_levels: Vec<_> = model
            .target_dark_levels
            .iter()
            .map(|level| cameras.sky(level, &level.unique_id))
            .collect();
        let target_highlights: Vec<_> = model
            .target_highlights
            .iter()
            .map(|highlight| cameras.sky(highlight, &highlight.unique_id))
            .collect();
        Ok(tool_success!({
            "published": true,
            "fitted_at": model.fitted_at.to_string(),
            "camera_modes": camera_modes,
            "sky_filters": sky_filters,
            "typical_dark_levels": typical_dark_levels,
            "target_dark_levels": target_dark_levels,
            "target_highlights": target_highlights,
        }))
    }
}
