//! The provider's client half: `rp`'s built-in tools, cancellable.
//!
//! Built on the standard `rp-mcp-client` crate (CA-pinned TLS and the
//! observatory credential over verified HTTPS only), with every call
//! cancellable by the tool request's token.
//!
//! A cancelled call does not merely stop waiting: `notifications/cancelled`
//! goes to `rp` for the in-flight request, so an exposure or a move in
//! progress is abandoned rather than finished into the void. The
//! put-back after a cancellation runs through
//! [`McpClient::uncancellable`], the same connection under a token
//! nothing fires.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rmcp::model::CallToolRequestParams;
use rp_mcp_client::{ProxyCallError, RpMcpClient};
use serde::Deserialize;
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use tracing::debug;

use crate::config::Config;
use crate::error::{FocusModelError, Result};
use crate::sweep::ListedStar;
use crate::workflow::{
    CaptureResult, Center, FocusRig, FocuserPosition, RefocusPlan, StarMeasurement, TrainInfo,
};

/// The reason sent to `rp` with `notifications/cancelled`, and carried
/// by [`FocusModelError::Cancelled`].
pub const CANCEL_REASON: &str = "the caller cancelled the focus run";

/// A connection to `rp` bound to one cancellation token.
pub struct McpClient {
    inner: Arc<RpMcpClient>,
    cancel: CancellationToken,
}

/// Result of `get_focuser_temperature`.
#[derive(Debug, Clone, Deserialize)]
struct TemperatureResult {
    #[serde(default)]
    temperature_c: Option<f64>,
}

/// Result of `get_filter`.
#[derive(Debug, Clone, Deserialize)]
struct FilterResult {
    #[serde(default)]
    filter_name: Option<String>,
}

/// Result of `get_guiding_stats`; only the loop's state is read.
#[derive(Debug, Clone, Deserialize)]
struct GuidingStats {
    #[serde(default)]
    guiding: bool,
    #[serde(default)]
    state: Option<String>,
}

/// `rp`'s answer to a guiding tool on a rig with no guider configured.
const GUIDER_NOT_CONFIGURED: &str = "guider not configured";

/// Bound on the `rp` bootstrap, the number `rp` itself dials a
/// provider with ([`providers::DIAL_TIMEOUT`]): a peer that accepts
/// the connection and then hangs cannot wedge the caller.
///
/// [`providers::DIAL_TIMEOUT`]: https://github.com/rusty-photon/rusty-photon/blob/main/services/rp/src/mcp/providers.rs
const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

impl McpClient {
    /// Connect to `rp` at the configured `mcp_server_url`, presenting
    /// `service_auth` only over verified HTTPS. Calls made through the
    /// returned client are cancelled when `cancel` fires.
    ///
    /// The bootstrap itself watches that token and is bounded by
    /// [`CONNECT_TIMEOUT`]: a `focus_train` holds the provider's focus
    /// claim from its first line, so an `rp` that accepts the
    /// connection and then says nothing must not wedge the tool.
    ///
    /// # Errors
    ///
    /// Returns [`FocusModelError::ToolCall`] if the connection fails —
    /// the HTTP client cannot be built (bad CA path or PEM), the
    /// Authorization header cannot be constructed, the MCP bootstrap
    /// fails or it outlasts [`CONNECT_TIMEOUT`] — and
    /// [`FocusModelError::Cancelled`] when the caller gives up first.
    pub async fn connect(config: &Config, cancel: CancellationToken) -> Result<Self> {
        debug!(url = %config.mcp_server_url, "connecting to rp");
        let bootstrap =
            RpMcpClient::connect(&config.mcp_server_url, config.rp_auth(), config.rp_ca());
        let dialled = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                return Err(FocusModelError::Cancelled(
                    "the caller cancelled before rp answered".to_owned(),
                ))
            }
            dialled = tokio::time::timeout(CONNECT_TIMEOUT, bootstrap) => dialled,
        };
        let inner = dialled
            .map_err(|_| {
                FocusModelError::ToolCall(format!(
                    "rp at {} did not answer within {}s",
                    config.mcp_server_url,
                    CONNECT_TIMEOUT.as_secs()
                ))
            })?
            .map_err(|e| {
                FocusModelError::ToolCall(format!(
                    "rp at {} is unreachable: {e}",
                    config.mcp_server_url
                ))
            })?;
        Ok(Self {
            inner: Arc::new(inner),
            cancel,
        })
    }

    /// The same connection under a token that never fires — for the
    /// put-back a cancellation must not reach.
    #[must_use]
    pub fn uncancellable(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            cancel: CancellationToken::new(),
        }
    }

    /// Call an `rp` tool, apply the result convention, deserialize.
    async fn call<T: serde::de::DeserializeOwned>(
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
                return Err(FocusModelError::Cancelled(CANCEL_REASON.to_owned()));
            }
            Err(e) => return Err(FocusModelError::ToolCall(format!("{tool}: {e}"))),
        };
        let value = rp_mcp_client::tool_result_value(&result)
            .map_err(|e| FocusModelError::ToolCall(format!("{tool}: {e}")))?;
        serde_json::from_value(value)
            .map_err(|e| FocusModelError::ToolCall(format!("{tool}: failed to parse result: {e}")))
    }
}

/// A device call's arguments, with the training run's train lease
/// added when it has one.
fn under_lease(mut arguments: Value, lease_id: Option<&str>) -> Value {
    if let (Some(lease_id), Some(map)) = (lease_id, arguments.as_object_mut()) {
        map.insert("lease_id".to_owned(), Value::from(lease_id));
    }
    arguments
}

#[async_trait]
impl FocusRig for McpClient {
    async fn get_train_info(&self, train_id: &str) -> Result<TrainInfo> {
        self.call(
            "get_train_info",
            serde_json::json!({ "train_id": train_id }),
        )
        .await
    }

    async fn get_refocus_plan(&self, train_id: &str) -> Result<RefocusPlan> {
        self.call(
            "get_refocus_plan",
            serde_json::json!({ "train_id": train_id }),
        )
        .await
    }

    async fn get_focuser_position(&self, focuser_id: &str) -> Result<FocuserPosition> {
        self.call(
            "get_focuser_position",
            serde_json::json!({ "focuser_id": focuser_id }),
        )
        .await
    }

    async fn get_focuser_temperature(&self, focuser_id: &str) -> Result<Option<f64>> {
        let result: TemperatureResult = self
            .call(
                "get_focuser_temperature",
                serde_json::json!({ "focuser_id": focuser_id }),
            )
            .await?;
        Ok(result.temperature_c)
    }

    async fn move_focuser(
        &self,
        focuser_id: &str,
        position: i32,
        lease_id: Option<String>,
    ) -> Result<i32> {
        #[derive(Deserialize)]
        struct MoveResult {
            actual_position: i32,
        }
        let result: MoveResult = self
            .call(
                "move_focuser",
                under_lease(
                    serde_json::json!({ "focuser_id": focuser_id, "position": position }),
                    lease_id.as_deref(),
                ),
            )
            .await?;
        Ok(result.actual_position)
    }

    async fn get_filter(&self, filter_wheel_id: &str) -> Result<Option<String>> {
        let result: FilterResult = self
            .call(
                "get_filter",
                serde_json::json!({ "filter_wheel_id": filter_wheel_id }),
            )
            .await?;
        Ok(result.filter_name)
    }

    async fn set_filter(
        &self,
        filter_wheel_id: &str,
        filter: &str,
        lease_id: Option<String>,
    ) -> Result<()> {
        let _: Value = self
            .call(
                "set_filter",
                under_lease(
                    serde_json::json!({ "filter_wheel_id": filter_wheel_id, "filter_name": filter }),
                    lease_id.as_deref(),
                ),
            )
            .await?;
        Ok(())
    }

    async fn capture(
        &self,
        train_id: &str,
        duration: Duration,
        lease_id: Option<String>,
    ) -> Result<CaptureResult> {
        self.call(
            "capture",
            under_lease(
                serde_json::json!({
                    "train_id": train_id,
                    "duration": humantime::format_duration(duration).to_string(),
                }),
                lease_id.as_deref(),
            ),
        )
        .await
    }

    async fn measure_stars(
        &self,
        document_id: &str,
        min_area: usize,
        max_area: usize,
        threshold_sigma: Option<f64>,
        stars: Option<Vec<ListedStar>>,
    ) -> Result<StarMeasurement> {
        let mut args = serde_json::json!({
            "document_id": document_id,
            "min_area": min_area,
            "max_area": max_area,
        });
        if let Some(map) = args.as_object_mut() {
            if let Some(sigma) = threshold_sigma {
                map.insert("threshold_sigma".to_owned(), serde_json::json!(sigma));
            }
            if let Some(stars) = stars {
                map.insert("stars".to_owned(), serde_json::json!(stars));
            }
        }
        self.call("measure_stars", args).await
    }

    async fn guiding_active(&self) -> Result<bool> {
        let stats: GuidingStats = self.call("get_guiding_stats", Value::Null).await?;
        Ok(stats.guiding)
    }

    async fn pause_guiding(&self, lease_id: Option<String>) -> Result<()> {
        let _: Value = self
            .call(
                "pause_guiding",
                under_lease(serde_json::json!({ "full": false }), lease_id.as_deref()),
            )
            .await?;
        Ok(())
    }

    async fn resume_guiding(&self, lease_id: Option<String>) -> Result<()> {
        let _: Value = self
            .call(
                "resume_guiding",
                under_lease(serde_json::json!({}), lease_id.as_deref()),
            )
            .await?;
        Ok(())
    }

    async fn guider_state(&self) -> Result<Option<String>> {
        match self
            .call::<GuidingStats>("get_guiding_stats", Value::Null)
            .await
        {
            Ok(stats) => Ok(Some(stats.state.unwrap_or_else(|| {
                if stats.guiding { "guiding" } else { "idle" }.to_owned()
            }))),
            Err(FocusModelError::ToolCall(message)) if message.contains(GUIDER_NOT_CONFIGURED) => {
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    async fn stop_guiding(&self, lease_id: Option<String>) -> Result<()> {
        let _: Value = self
            .call(
                "stop_guiding",
                under_lease(serde_json::json!({}), lease_id.as_deref()),
            )
            .await?;
        Ok(())
    }

    async fn start_guiding(&self, lease_id: Option<String>) -> Result<()> {
        let _: Value = self
            .call(
                "start_guiding",
                under_lease(serde_json::json!({}), lease_id.as_deref()),
            )
            .await?;
        Ok(())
    }

    async fn center_on_target(&self, center: &Center, lease_id: Option<String>) -> Result<Value> {
        let args = serde_json::to_value(center)
            .map_err(|e| FocusModelError::ToolCall(format!("center_on_target: {e}")))?;
        self.call("center_on_target", under_lease(args, lease_id.as_deref()))
            .await
    }

    async fn acquire_train_lease(&self, lease_id: &str, train_ids: Vec<String>) -> Result<()> {
        let _: Value = self
            .call(
                "acquire_train_lease",
                serde_json::json!({
                    "lease_id": lease_id,
                    "train_ids": train_ids,
                    "claim_mount": true,
                    "holder": crate::lease::HOLDER,
                }),
            )
            .await?;
        Ok(())
    }

    async fn release_train_lease(&self, lease_id: &str) -> Result<bool> {
        #[derive(Deserialize)]
        struct Released {
            released: bool,
        }
        let result: Released = self
            .call(
                "release_train_lease",
                serde_json::json!({ "lease_id": lease_id }),
            )
            .await?;
        Ok(result.released)
    }

    fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    /// The bootstrap watches the request token: a caller who gave up
    /// while `rp` was silent releases the provider's focus claim
    /// instead of holding it for the whole bound.
    #[tokio::test]
    async fn a_cancelled_caller_does_not_wait_for_the_bootstrap() {
        let config = crate::config::parse_config(
            r#"{ "mcp_server_url": "http://192.0.2.1:1/mcp" }"#,
            "test",
        )
        .unwrap();
        let cancel = CancellationToken::new();
        cancel.cancel();
        let Err(err) = McpClient::connect(&config, cancel).await else {
            panic!("a cancelled caller must not get a client");
        };
        assert!(err.is_cancelled(), "{err}");
    }

    #[test]
    fn a_device_call_names_the_lease_only_under_one() {
        let call = serde_json::json!({ "focuser_id": "foc", "position": 1 });
        assert_eq!(
            under_lease(call.clone(), Some("focus-model-a")),
            serde_json::json!({ "focuser_id": "foc", "position": 1, "lease_id": "focus-model-a" })
        );
        assert_eq!(under_lease(call.clone(), None), call);
    }
}
