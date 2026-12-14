//! The provider's client half: `rp`'s built-in tools, cancellable.
//!
//! Built on the standard `rp-mcp-client` crate — CA-pinned TLS, and the
//! observatory credential over verified HTTPS only — with every call
//! cancellable by the tool request's token.
//!
//! A cancelled call does not merely stop waiting: `notifications/cancelled`
//! goes to `rp` for the in-flight request (`call_tool_forwarding`), so an
//! exposure in progress is aborted rather than finished into the void.
//! Cleanup after a cancellation runs through [`McpClient::uncancellable`],
//! the same connection under a token nothing fires.
//!
//! A run's client carries its train lease
//! (docs/services/calibrator-flats.md § The train lease) on every call
//! that acts on the train. A call `rp` refuses because the lease is no
//! longer held is sent again under a fresh lease of the run's own; under
//! its caller's lease the refusal is the call's answer. The closing
//! `open_cover` is sent again without the lease once it has ended. After
//! an operator's release the run puts nothing back, and only its securing
//! calls, the cover closed and the panel off, still go.

use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rmcp::model::{CallToolRequestParams, CallToolResult};
use rp_mcp_client::lease::{Call, Carry, Met, RunLease, RENEW_EVERY};
use rp_mcp_client::{ProxyCallError, RpMcpClient, SAFETY_UNSAFE_CODE};
use serde::Deserialize;
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use crate::config::Config;
use crate::error::{CalibratorFlatsError, Result};
use crate::store::CaptureSettings;
use crate::workflow::{CameraInfo, CaptureResult, FlatsRig, Frame, ImageStats, TrainInfo};

/// The reason sent to `rp` with `notifications/cancelled`, and carried
/// by [`CalibratorFlatsError::Cancelled`].
pub const CANCEL_REASON: &str = "the caller cancelled the flats run";

/// What a call of `tool` does on the train, for the run's lease: `None`
/// for a tool that acts on nothing, which carries no lease.
fn call_kind(tool: &str) -> Option<Call> {
    match tool {
        "set_filter" | "calibrator_on" | "capture" => Some(Call::Acting),
        "close_cover" | "calibrator_off" => Some(Call::Securing),
        "open_cover" => Some(Call::PutBack),
        _ => None,
    }
}

/// How often one call meets the end of the run's own lease before it is
/// answered as a failure.
const MAX_TAKES: usize = 3;

/// A connection to `rp` bound to one cancellation token, carrying the
/// run's train lease when it has one.
pub struct McpClient {
    inner: Arc<RpMcpClient>,
    cancel: CancellationToken,
    lease: Option<Arc<RunLease>>,
}

/// Result from the `get_cover_state` tool.
#[derive(Debug, Clone, Deserialize)]
struct CoverStateResult {
    cover_state: String,
}

/// Result from the `calibrator_on` tool.
#[derive(Debug, Clone, Deserialize)]
struct CalibratorOnResult {
    brightness: u32,
}

impl McpClient {
    /// Connect to `rp` at the configured `mcp_server_url`, presenting
    /// `service_auth` only over verified HTTPS. Calls made through the
    /// returned client are cancelled when `cancel` fires.
    ///
    /// # Errors
    ///
    /// Returns [`CalibratorFlatsError::ToolCall`] if the connection
    /// fails — the HTTP client cannot be built (bad CA path or PEM), the
    /// Authorization header cannot be constructed, or the MCP
    /// `server/discover` bootstrap fails.
    pub async fn connect(config: &Config, cancel: CancellationToken) -> Result<Self> {
        debug!(url = %config.mcp_server_url, "connecting to rp");
        let inner = RpMcpClient::connect(&config.mcp_server_url, config.rp_auth(), config.rp_ca())
            .await
            .map_err(|e| {
                CalibratorFlatsError::ToolCall(format!(
                    "rp at {} is unreachable: {e}",
                    config.mcp_server_url
                ))
            })?;
        Ok(Self {
            inner: Arc::new(inner),
            cancel,
            lease: None,
        })
    }

    /// The same connection under a token that never fires — for the
    /// cleanup a cancellation must not reach — carrying the same lease.
    #[must_use]
    pub fn uncancellable(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            cancel: CancellationToken::new(),
            lease: self.lease.clone(),
        }
    }

    /// The same client, its calls on the train made under `lease`.
    #[must_use]
    pub fn with_lease(mut self, lease: Arc<RunLease>) -> Self {
        self.lease = Some(lease);
        self
    }

    /// Take the run's own lease, before anything else is called.
    ///
    /// # Errors
    ///
    /// `rp`'s refusal, which names the lease that holds a device of the
    /// train, or a failure to reach `rp`.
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

    /// Start the idle window of the lease the run works under again, while
    /// one is held. A renewal `rp` refuses is left to the next call.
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

    /// Release the run's own lease, the id last sent, whether or not `rp`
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

    /// Call an `rp` tool under the run's lease when the tool acts on the
    /// train (see the module docs), apply the result convention,
    /// deserialize.
    async fn call<T: serde::de::DeserializeOwned>(
        &self,
        tool: &str,
        arguments: Value,
    ) -> Result<T> {
        let (Some(lease), Some(call)) = (self.lease.as_deref(), call_kind(tool)) else {
            return self.send(tool, arguments).await;
        };
        for _ in 0..MAX_TAKES {
            let id = match lease.carry(call) {
                Carry::Under(id) => id,
                Carry::Bare => return self.send(tool, arguments).await,
                Carry::Withheld(refusal) => {
                    return Err(CalibratorFlatsError::ToolCall(format!(
                        "{tool}: not sent, the operator who released the train lease holds the devices now: {refusal}"
                    )));
                }
            };
            let mut carried = arguments.clone();
            if let Some(map) = carried.as_object_mut() {
                map.insert("lease_id".to_owned(), Value::String(id.clone()));
            }
            let answer = self.send(tool, carried).await;
            let Err(CalibratorFlatsError::ToolCall(message)) = &answer else {
                return answer;
            };
            match lease.meet(message, &id, call) {
                Met::Answer | Met::Ended => return answer,
                Met::Bare => {
                    debug!(
                        tool,
                        "the train lease is no longer held; putting back without it"
                    );
                    return self.send(tool, arguments).await;
                }
                Met::TakeAgain => {
                    debug!(tool, %message, "the run's train lease ended; taking it again");
                    let granted: Result<Value> = self
                        .send("acquire_train_lease", lease.fresh_acquire())
                        .await;
                    if let Err(refused) = granted {
                        lease.end();
                        return Err(refused);
                    }
                }
            }
        }
        Err(CalibratorFlatsError::ToolCall(format!(
            "{tool}: the train lease ended under the call {MAX_TAKES} times running"
        )))
    }

    /// Call an `rp` tool as given, apply the result convention,
    /// deserialize.
    async fn send<T: serde::de::DeserializeOwned>(
        &self,
        tool: &str,
        arguments: Value,
    ) -> Result<T> {
        debug!(tool = %tool, "calling rp tool");
        let mut params = CallToolRequestParams::new(tool.to_owned());
        let args = arguments.as_object().cloned().unwrap_or_default();
        if !args.is_empty() {
            params.arguments = Some(args);
        }
        let cancel = self.cancel.clone();
        let cancelled = async move {
            cancel.cancelled().await;
            CANCEL_REASON.to_owned()
        };
        let result = match self
            .inner
            .call_tool_forwarding(params, None, cancelled)
            .await
        {
            Ok(result) => result,
            Err(ProxyCallError::Cancelled) => {
                return Err(CalibratorFlatsError::Cancelled(CANCEL_REASON.to_owned()));
            }
            Err(ProxyCallError::Protocol(data)) if data.code.0 == SAFETY_UNSAFE_CODE => {
                return Err(CalibratorFlatsError::SafetyRefused(format!(
                    "{tool}: {}",
                    data.message
                )));
            }
            Err(e) => return Err(CalibratorFlatsError::ToolCall(format!("{tool}: {e}"))),
        };
        let value = tool_value(tool, &result)?;
        serde_json::from_value(value).map_err(|e| {
            CalibratorFlatsError::ToolCall(format!("{tool}: failed to parse result: {e}"))
        })
    }
}

/// The value of `tool`'s result, or the failure it reports: a tool error
/// that relays its device's ASCOM code is [`CalibratorFlatsError::Device`],
/// any other [`CalibratorFlatsError::ToolCall`].
fn tool_value(tool: &str, result: &CallToolResult) -> Result<Value> {
    rp_mcp_client::tool_result_value(result).map_err(|e| {
        let message = format!("{tool}: {e}");
        match rp_mcp_client::ascom_error_code(result) {
            Some(code) => CalibratorFlatsError::Device { code, message },
            None => CalibratorFlatsError::ToolCall(message),
        }
    })
}

#[async_trait]
impl FlatsRig for McpClient {
    async fn get_train_info(&self, train_id: &str) -> Result<TrainInfo> {
        self.call(
            "get_train_info",
            serde_json::json!({ "train_id": train_id }),
        )
        .await
    }

    async fn get_camera_info(&self, camera_id: &str) -> Result<CameraInfo> {
        self.call(
            "get_camera_info",
            serde_json::json!({ "camera_id": camera_id }),
        )
        .await
    }

    async fn get_cover_state(&self, calibrator_id: &str) -> Result<String> {
        let result: CoverStateResult = self
            .call(
                "get_cover_state",
                serde_json::json!({ "calibrator_id": calibrator_id }),
            )
            .await?;
        Ok(result.cover_state)
    }

    async fn close_cover(&self, calibrator_id: &str) -> Result<()> {
        let _: Value = self
            .call(
                "close_cover",
                serde_json::json!({ "calibrator_id": calibrator_id }),
            )
            .await?;
        Ok(())
    }

    async fn open_cover(&self, calibrator_id: &str) -> Result<()> {
        let _: Value = self
            .call(
                "open_cover",
                serde_json::json!({ "calibrator_id": calibrator_id }),
            )
            .await?;
        Ok(())
    }

    async fn calibrator_on(&self, calibrator_id: &str, brightness: Option<u32>) -> Result<u32> {
        let mut args = serde_json::json!({ "calibrator_id": calibrator_id });
        if let (Some(b), Some(map)) = (brightness, args.as_object_mut()) {
            map.insert("brightness".to_owned(), serde_json::json!(b));
        }
        let result: CalibratorOnResult = self.call("calibrator_on", args).await?;
        Ok(result.brightness)
    }

    async fn calibrator_off(&self, calibrator_id: &str) -> Result<()> {
        let _: Value = self
            .call(
                "calibrator_off",
                serde_json::json!({ "calibrator_id": calibrator_id }),
            )
            .await?;
        Ok(())
    }

    async fn set_filter(&self, filter_wheel_id: &str, filter: &str) -> Result<()> {
        let _: Value = self
            .call(
                "set_filter",
                serde_json::json!({ "filter_wheel_id": filter_wheel_id, "filter_name": filter }),
            )
            .await?;
        Ok(())
    }

    async fn capture(
        &self,
        camera_id: &str,
        duration: Duration,
        settings: &CaptureSettings,
        frame: Frame,
    ) -> Result<CaptureResult> {
        // Every frame here is lit by the panel behind the closed cover,
        // which is what lets rp take it while conditions are unsafe
        // (rp.md § Capture Tool Details, *Light source*). The binning and
        // the settings are always named, so rp sets them on the camera
        // rather than the frame inheriting what the last capture left
        // (docs/services/calibrator-flats.md § Binning and camera
        // settings); a setting the camera does not have is left out, as
        // rp leaves the camera alone for one a call does not name.
        let mut args = serde_json::json!({
            "camera_id": camera_id,
            "duration": humantime::format_duration(duration).to_string(),
            "binning": settings.binning,
            "light_source": "panel",
        });
        if let Some(map) = args.as_object_mut() {
            if let Some(mode) = &settings.readout_mode {
                map.insert("readout_mode".to_owned(), serde_json::json!(mode));
            }
            if let Some(gain) = settings.gain {
                map.insert("gain".to_owned(), serde_json::json!(gain));
            }
            if let Some(offset) = settings.offset {
                map.insert("offset".to_owned(), serde_json::json!(offset));
            }
            if frame == Frame::Flat {
                // rp files the frame under the flats directory and stamps
                // the document (rp.md § Capture Tool Details); a probe
                // exposure of the search stays a plain, unfiled capture.
                map.insert("frame_type".to_owned(), serde_json::json!("Flat"));
            }
        }
        self.call("capture", args).await
    }

    async fn compute_image_stats(&self, image_path: &str, document_id: &str) -> Result<ImageStats> {
        self.call(
            "compute_image_stats",
            serde_json::json!({ "image_path": image_path, "document_id": document_id }),
        )
        .await
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use rmcp::model::ContentBlock;

    #[test]
    fn a_tool_error_relaying_a_device_code_is_a_device_error() {
        let mut result = CallToolResult::error(vec![ContentBlock::text(
            "failed to turn calibrator on: ASCOM error INVALID_VALUE: too dim",
        )]);
        result.structured_content = Some(serde_json::json!({
            "ascom_error": { "code": 1025, "message": "too dim" }
        }));
        let err = tool_value("calibrator_on", &result).unwrap_err();
        let CalibratorFlatsError::Device { code, message } = err else {
            panic!("expected a Device error, got {err:?}");
        };
        assert_eq!(code, 1025);
        assert!(message.starts_with("calibrator_on: "), "{message}");
    }

    #[test]
    fn a_tool_error_relaying_no_code_is_a_tool_call_error() {
        let result = CallToolResult::error(vec![ContentBlock::text("calibrator not found")]);
        let err = tool_value("calibrator_on", &result).unwrap_err();
        assert!(
            matches!(&err, CalibratorFlatsError::ToolCall(m) if m == "calibrator_on: calibrator not found"),
            "got {err:?}"
        );
    }

    #[test]
    fn a_success_is_its_value() {
        let result = CallToolResult::success(vec![ContentBlock::text(r#"{"brightness": 127}"#)]);
        assert_eq!(
            tool_value("calibrator_on", &result).unwrap(),
            serde_json::json!({ "brightness": 127 })
        );
    }
}
