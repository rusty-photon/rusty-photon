//! MCP client for calling rp's built-in tools, built on the standard
//! `rp-mcp-client` crate: CA-pinned TLS and the observatory credential
//! over verified HTTPS only.
//!
//! Unit traps this wrapper normalizes for its callers: rp's `slew`
//! takes RA in decimal hours while `plate_solve` returns and hints in
//! decimal degrees. Everything crossing this module's public surface
//! is degrees; the hours conversion happens here.
//!
//! A run's client carries its train lease
//! (docs/services/polar-align.md § The train lease) on every call that
//! acts on the train or the mount: `unpark`, `set_tracking`, `slew` and
//! `capture`. A call `rp` refuses because the lease ended at the unsafe
//! transition, idle or with a restart of `rp` is sent again under a
//! fresh lease; a release, or a re-acquire `rp` refuses, is the call's
//! answer, and ends the run. The cleanup's `abort_slew`, a securing
//! call, goes whether or not the lease is held.

use std::convert::Infallible;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use rp_mcp_client::lease::{Call, Carry, Met, RunLease, RENEW_EVERY};
use rp_mcp_client::{ClientAuthConfig, RpMcpClient};
use serde::Deserialize;
use serde_json::Value;
use tracing::{debug, warn};

use crate::error::{PolarAlignError, Result};
use crate::math::WcsMatrix;

/// How often one call meets the end of the run's lease before it is
/// answered as a failure.
const MAX_TAKES: usize = 3;

/// What a call of `tool` does, for the run's lease: `None` for a read,
/// which carries no lease.
fn call_kind(tool: &str) -> Option<Call> {
    match tool {
        "unpark" | "set_tracking" | "slew" | "capture" => Some(Call::Acting),
        "abort_slew" => Some(Call::Securing),
        _ => None,
    }
}

/// MCP client for one run's connection to `rp`, carrying the run's
/// train lease when it has one.
pub struct McpClient {
    inner: RpMcpClient,
    lease: Option<Arc<RunLease>>,
}

/// Result from the `get_train_info` tool, as far as the run reads it.
#[derive(Debug, Clone, Deserialize)]
pub struct TrainInfo {
    #[serde(default)]
    pub camera_id: Option<String>,
}

/// Result from the `capture` tool.
#[derive(Debug, Clone, Deserialize)]
pub struct CaptureResult {
    pub image_path: String,
    pub document_id: String,
}

/// Result from the `get_camera_info` tool — the sensor bounds the
/// adjustment overlay's `in_frame` flag is computed against.
#[derive(Debug, Clone, Deserialize)]
pub struct CameraInfo {
    pub sensor_x: u32,
    pub sensor_y: u32,
}

/// The `wcs_matrix` block of a solve result (plate-solver contract:
/// all-or-nothing, absent when the sidecar lacked a complete
/// CRPIX + CD set).
#[derive(Debug, Clone, Copy, Deserialize)]
pub struct SolvedWcsMatrix {
    pub crpix1: f64,
    pub crpix2: f64,
    pub cd1_1: f64,
    pub cd1_2: f64,
    pub cd2_1: f64,
    pub cd2_2: f64,
}

impl From<SolvedWcsMatrix> for WcsMatrix {
    fn from(m: SolvedWcsMatrix) -> Self {
        Self {
            crpix1: m.crpix1,
            crpix2: m.crpix2,
            cd1_1: m.cd1_1,
            cd1_2: m.cd1_2,
            cd2_1: m.cd2_1,
            cd2_2: m.cd2_2,
        }
    }
}

/// Result from the `plate_solve` tool. RA/dec in decimal degrees.
#[derive(Debug, Clone, Deserialize)]
pub struct SolveResult {
    pub ra_center: f64,
    pub dec_center: f64,
    pub pixel_scale_arcsec: f64,
    pub rotation_deg: f64,
    #[serde(default)]
    pub wcs_matrix: Option<SolvedWcsMatrix>,
}

/// Result from the `get_tracking` tool.
#[derive(Debug, Clone, Deserialize)]
pub struct TrackingState {
    pub tracking: bool,
    pub can_set_tracking: bool,
}

/// Result from the `get_park_state` tool.
#[derive(Debug, Clone, Deserialize)]
pub struct ParkState {
    pub at_park: bool,
    pub can_unpark: bool,
}

/// The mount's own reported pointing, normalized to degrees (the
/// `get_mount_position` tool reports RA in decimal hours).
///
/// This is the mount-frame position — off from the sky by the pointing
/// error, which is exactly what anchoring an RA-only sweep needs.
#[derive(Debug, Clone, Copy)]
pub struct MountPosition {
    pub ra_deg: f64,
    pub dec_deg: f64,
}

/// rp's configured observer site (`get_site` tool), normalized to
/// this module's `_deg` field convention (rp reports `_degrees`).
#[derive(Debug, Clone, Copy)]
pub struct RpSite {
    pub latitude_deg: f64,
    pub longitude_deg: f64,
}

/// One star from the `detect_stars` tool. `x`/`y` are the flux-
/// weighted centroid as 0-based pixel indices (rp reports ndarray
/// indices, not FITS 1-based pixels).
#[derive(Debug, Clone, Deserialize)]
pub struct DetectedStar {
    pub x: f64,
    pub y: f64,
    pub flux: f64,
    pub saturated_pixel_count: u32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DetectedStars {
    pub stars: Vec<DetectedStar>,
}

impl McpClient {
    /// Connect to an MCP server at the given URL, presenting
    /// `service_auth` only over verified HTTPS.
    ///
    /// # Errors
    ///
    /// Returns [`PolarAlignError::ToolCall`] if the connection to
    /// `mcp_url` cannot be established.
    pub async fn new(
        mcp_url: &str,
        service_auth: Option<&ClientAuthConfig>,
        ca_cert: Option<&Path>,
    ) -> Result<Self> {
        debug!(url = %mcp_url, "connecting MCP client");
        let inner = RpMcpClient::connect(mcp_url, service_auth, ca_cert)
            .await
            .map_err(|e| PolarAlignError::ToolCall(format!("MCP connect: {e}")))?;
        Ok(Self { inner, lease: None })
    }

    /// The same client, its calls on the train and the mount made under
    /// `lease`.
    #[must_use]
    pub fn with_lease(mut self, lease: Arc<RunLease>) -> Self {
        self.lease = Some(lease);
        self
    }

    /// Take the run's lease, before anything else is called.
    ///
    /// # Errors
    ///
    /// `rp`'s refusal, which names the lease that holds the train or
    /// claims the mount, or a failure to reach `rp`.
    pub async fn acquire_lease(&self) -> Result<()> {
        let Some(lease) = self.lease.as_deref().filter(|lease| lease.is_own()) else {
            return Ok(());
        };
        let granted: Result<Value> = self.send("acquire_train_lease", lease.acquire_args()).await;
        if granted.is_err() {
            lease.end();
        }
        granted.map(|_| ())
    }

    /// Start the idle window of the run's lease again, while one is held.
    /// A renewal `rp` refuses is left to the next call.
    pub async fn renew_lease(&self) {
        let Some(args) = self.lease.as_deref().and_then(RunLease::renew_args) else {
            return;
        };
        if let Err(e) = self.send::<Value>("renew_train_lease", args).await {
            debug!(error = %e, "a renewal of the train lease failed");
        }
    }

    /// Renew the lease every [`RENEW_EVERY`], for as long as the future
    /// is polled: it never ends.
    pub async fn keep_lease_renewed(&self) -> Infallible {
        loop {
            tokio::time::sleep(RENEW_EVERY).await;
            self.renew_lease().await;
        }
    }

    /// Release the run's lease, the id last sent, whether or not `rp`
    /// holds it. A release that fails is logged: the lease ends one idle
    /// window after the run's last call.
    pub async fn release_lease(&self) {
        let Some(args) = self.lease.as_deref().and_then(RunLease::release_args) else {
            return;
        };
        if let Err(e) = self.send::<Value>("release_train_lease", args).await {
            warn!(error = %e, "could not release the train lease; it ends one idle window after the run's last call");
        }
    }

    /// Whether the run holds its lease now, or works under none. A run
    /// that lost it leaves the train and the mount to whoever holds them.
    #[must_use]
    pub fn holds_lease(&self) -> bool {
        self.lease
            .as_deref()
            .is_none_or(|lease| matches!(lease.carry(Call::Securing), Carry::Under(_)))
    }

    /// The camera of `train_id`, as `get_train_info` names it.
    ///
    /// # Errors
    ///
    /// Returns [`PolarAlignError::ToolCall`] if the `get_train_info` call
    /// fails or its result does not parse as a [`TrainInfo`].
    pub async fn get_train_info(&self, train_id: &str) -> Result<TrainInfo> {
        self.call_tool(
            "get_train_info",
            serde_json::json!({ "train_id": train_id }),
        )
        .await
    }

    /// Capture one frame of `duration` through `train_id`'s camera.
    ///
    /// # Errors
    ///
    /// Returns [`PolarAlignError::ToolCall`] if the `capture` call fails or
    /// its result does not parse as a [`CaptureResult`].
    pub async fn capture(&self, train_id: &str, duration: Duration) -> Result<CaptureResult> {
        self.call_tool(
            "capture",
            serde_json::json!({
                "train_id": train_id,
                "duration": humantime::format_duration(duration).to_string(),
            }),
        )
        .await
    }

    /// The sensor bounds of `camera_id`.
    ///
    /// # Errors
    ///
    /// Returns [`PolarAlignError::ToolCall`] if the `get_camera_info` call
    /// fails or its result does not parse as a [`CameraInfo`].
    pub async fn get_camera_info(&self, camera_id: &str) -> Result<CameraInfo> {
        self.call_tool(
            "get_camera_info",
            serde_json::json!({"camera_id": camera_id}),
        )
        .await
    }

    /// Solve a captured image. `hint` is the expected pointing in
    /// decimal degrees; `None` solves blind — rp then ignores the
    /// frame's recorded pointing, which on a hand-turned mount is where
    /// the axis stood before the turn, and a wrong hint is worse than
    /// none. A blind solve sends no `search_radius_deg` either: rp
    /// refuses one, as the radius bounds a search around a hint.
    ///
    /// # Errors
    ///
    /// Returns [`PolarAlignError::ToolCall`] if the `plate_solve` call
    /// fails (a solve that does not converge included) or its result does
    /// not parse as a [`SolveResult`].
    pub async fn plate_solve(
        &self,
        image_path: &str,
        document_id: &str,
        hint: Option<(f64, f64)>,
        search_radius_deg: f64,
        timeout: Duration,
    ) -> Result<SolveResult> {
        let mut args = serde_json::Map::new();
        args.insert("document_id".to_string(), document_id.into());
        args.insert("image_path".to_string(), image_path.into());
        args.insert(
            "timeout".to_string(),
            humantime::format_duration(timeout).to_string().into(),
        );
        match hint {
            Some((ra_deg, dec_deg)) => {
                args.insert(
                    "pointing_hint".to_string(),
                    serde_json::json!({ "ra_deg": ra_deg, "dec_deg": dec_deg }),
                );
                args.insert("search_radius_deg".to_string(), search_radius_deg.into());
            }
            None => {
                args.insert("blind".to_string(), true.into());
            }
        }
        self.call_tool("plate_solve", Value::Object(args)).await
    }

    /// Slew to RA/dec in decimal degrees (converted here to the
    /// tool's decimal-hours RA contract), settling afterwards.
    ///
    /// # Errors
    ///
    /// Returns [`PolarAlignError::ToolCall`] if the `slew` call fails.
    pub async fn slew(&self, ra_deg: f64, dec_deg: f64, settle: Duration) -> Result<()> {
        let _: Value = self
            .call_tool(
                "slew",
                serde_json::json!({
                    "ra": ra_deg.rem_euclid(360.0) / 15.0,
                    "dec": dec_deg,
                    "settle_after": humantime::format_duration(settle).to_string(),
                }),
            )
            .await?;
        Ok(())
    }

    /// Stop any slew in flight.
    ///
    /// # Errors
    ///
    /// Returns [`PolarAlignError::ToolCall`] if the `abort_slew` call
    /// fails — the mount's own refusal when nothing is slewing included.
    pub async fn abort_slew(&self) -> Result<()> {
        let _: Value = self.call_tool("abort_slew", serde_json::json!({})).await?;
        Ok(())
    }

    /// The mount's tracking state.
    ///
    /// # Errors
    ///
    /// Returns [`PolarAlignError::ToolCall`] if the `get_tracking` call
    /// fails or its result does not parse as a [`TrackingState`].
    pub async fn get_tracking(&self) -> Result<TrackingState> {
        self.call_tool("get_tracking", serde_json::json!({})).await
    }

    /// Turn sidereal tracking on or off.
    ///
    /// # Errors
    ///
    /// Returns [`PolarAlignError::ToolCall`] if the `set_tracking` call
    /// fails.
    pub async fn set_tracking(&self, enabled: bool) -> Result<()> {
        let _: Value = self
            .call_tool("set_tracking", serde_json::json!({"enabled": enabled}))
            .await?;
        Ok(())
    }

    /// The mount's park state.
    ///
    /// # Errors
    ///
    /// Returns [`PolarAlignError::ToolCall`] if the `get_park_state` call
    /// fails or its result does not parse as a [`ParkState`].
    pub async fn get_park_state(&self) -> Result<ParkState> {
        self.call_tool("get_park_state", serde_json::json!({}))
            .await
    }

    /// The mount's own reported pointing, RA converted to degrees.
    ///
    /// # Errors
    ///
    /// Returns [`PolarAlignError::ToolCall`] if the `get_mount_position`
    /// call fails or its result does not carry numeric `ra`/`dec` fields.
    pub async fn get_mount_position(&self) -> Result<MountPosition> {
        #[derive(Deserialize)]
        struct Payload {
            ra: f64,
            dec: f64,
        }
        let payload: Payload = self
            .call_tool("get_mount_position", serde_json::json!({}))
            .await?;
        Ok(MountPosition {
            ra_deg: payload.ra * 15.0,
            dec_deg: payload.dec,
        })
    }

    /// Unpark the mount.
    ///
    /// # Errors
    ///
    /// Returns [`PolarAlignError::ToolCall`] if the `unpark` call fails.
    pub async fn unpark(&self) -> Result<()> {
        let _: Value = self.call_tool("unpark", serde_json::json!({})).await?;
        Ok(())
    }

    /// rp's configured observer site. rp's own "site not configured"
    /// error message passes through untouched — it names the fix on
    /// the rp side.
    ///
    /// # Errors
    ///
    /// Returns [`PolarAlignError::ToolCall`] if the `get_site` call fails
    /// (no site configured on rp included) or its result does not carry
    /// numeric `latitude_degrees`/`longitude_degrees` fields.
    pub async fn get_site(&self) -> Result<RpSite> {
        #[derive(Deserialize)]
        struct Payload {
            latitude_degrees: f64,
            longitude_degrees: f64,
        }
        let payload: Payload = self.call_tool("get_site", serde_json::json!({})).await?;
        Ok(RpSite {
            latitude_deg: payload.latitude_degrees,
            longitude_deg: payload.longitude_degrees,
        })
    }

    /// Detect stars on a captured frame. Area bounds are fixed at
    /// values that admit ordinary stellar PSFs and reject extended
    /// blobs; `rp`'s detector rejects hot pixels itself.
    ///
    /// # Errors
    ///
    /// Returns [`PolarAlignError::ToolCall`] if the `detect_stars` call
    /// fails or its result does not parse as a [`DetectedStars`].
    pub async fn detect_stars(&self, image_path: &str, document_id: &str) -> Result<DetectedStars> {
        self.call_tool(
            "detect_stars",
            serde_json::json!({
                "document_id": document_id,
                "image_path": image_path,
                "threshold_sigma": 5.0,
                "min_area": 4,
                "max_area": 1000,
            }),
        )
        .await
    }

    /// Call a tool under the run's lease when it acts on the train or the
    /// mount (see the module docs), check for errors, deserialize.
    async fn call_tool<T: serde::de::DeserializeOwned>(
        &self,
        tool_name: &str,
        arguments: Value,
    ) -> Result<T> {
        let (Some(lease), Some(call)) = (self.lease.as_deref(), call_kind(tool_name)) else {
            return self.send(tool_name, arguments).await;
        };
        for _ in 0..MAX_TAKES {
            let id = match lease.carry(call) {
                Carry::Under(id) => id,
                Carry::Bare => return self.send(tool_name, arguments).await,
                Carry::Withheld(refusal) => {
                    return Err(PolarAlignError::LeaseEnded(format!(
                        "{tool_name}: not sent, the operator who released the train lease holds the devices now: {refusal}"
                    )));
                }
            };
            let mut carried = arguments.clone();
            if let Some(map) = carried.as_object_mut() {
                map.insert("lease_id".to_owned(), Value::String(id.clone()));
            }
            let answer = self.send(tool_name, carried).await;
            let Err(PolarAlignError::ToolCall(message)) = &answer else {
                return answer;
            };
            match lease.meet(message, &id, call) {
                Met::Answer | Met::Bare => return answer,
                Met::Ended => return Err(PolarAlignError::LeaseEnded(message.clone())),
                Met::TakeAgain => {
                    debug!(tool = tool_name, %message, "the run's train lease ended; taking it again");
                    let granted: Result<Value> = self
                        .send("acquire_train_lease", lease.fresh_acquire())
                        .await;
                    if let Err(refused) = granted {
                        lease.end();
                        return Err(PolarAlignError::LeaseEnded(refused.to_string()));
                    }
                }
            }
        }
        Err(PolarAlignError::ToolCall(format!(
            "{tool_name}: the train lease ended under the call {MAX_TAKES} times running"
        )))
    }

    /// Call a tool as given, check for errors, deserialize.
    async fn send<T: serde::de::DeserializeOwned>(
        &self,
        tool_name: &str,
        arguments: Value,
    ) -> Result<T> {
        debug!(tool = %tool_name, "calling MCP tool");

        let args = arguments.as_object().cloned().unwrap_or_default();
        let value = self
            .inner
            .call_tool(tool_name, args)
            .await
            .map_err(|e| PolarAlignError::ToolCall(format!("{tool_name}: {e}")))?;

        serde_json::from_value(value).map_err(|e| {
            PolarAlignError::ToolCall(format!("{tool_name}: failed to parse result: {e}"))
        })
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn test_solve_result_parses_with_wcs_matrix() {
        let json = r#"{
            "ra_center": 52.1, "dec_center": 85.2,
            "pixel_scale_arcsec": 1.05, "rotation_deg": 12.0,
            "solver": "astap",
            "wcs_matrix": {
                "crpix1": 512.0, "crpix2": 384.0,
                "cd1_1": -2.9e-4, "cd1_2": 0.0, "cd2_1": 0.0, "cd2_2": 2.9e-4
            }
        }"#;
        let result: SolveResult = serde_json::from_str(json).unwrap();
        let matrix = result.wcs_matrix.unwrap();
        assert_eq!(matrix.crpix1, 512.0);
        assert_eq!(matrix.cd1_1, -2.9e-4);
    }

    #[test]
    fn test_solve_result_parses_without_wcs_matrix() {
        let json = r#"{
            "ra_center": 52.1, "dec_center": 85.2,
            "pixel_scale_arcsec": 1.05, "rotation_deg": 12.0
        }"#;
        let result: SolveResult = serde_json::from_str(json).unwrap();
        assert!(result.wcs_matrix.is_none());
    }

    #[test]
    fn test_solve_result_parses_null_wcs_matrix() {
        let json = r#"{
            "ra_center": 52.1, "dec_center": 85.2,
            "pixel_scale_arcsec": 1.05, "rotation_deg": 12.0,
            "wcs_matrix": null
        }"#;
        let result: SolveResult = serde_json::from_str(json).unwrap();
        assert!(result.wcs_matrix.is_none());
    }

    #[test]
    fn test_detected_stars_parse_the_rp_payload_shape() {
        let json = r#"{
            "stars": [
                {"x": 10.5, "y": 20.5, "flux": 5000.0, "peak": 900,
                 "saturated_pixel_count": 0}
            ],
            "star_count": 1,
            "saturated_star_count": 0,
            "background_mean": 100.0,
            "background_stddev": 5.0
        }"#;
        let stars: DetectedStars = serde_json::from_str(json).unwrap();
        assert_eq!(stars.stars.len(), 1);
        assert_eq!(stars.stars[0].flux, 5000.0);
    }
}
