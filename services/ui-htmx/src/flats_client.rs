//! The flat-training seam onto rp's MCP endpoint: the trains rp
//! configures and `calibrator-flats`' tools, which rp serves from its
//! catalog (`docs/services/ui-htmx.md` "Flat training").
//!
//! `McpFlatsClient` drives `rp-mcp-client` with **per-request clients**,
//! as the targets inbox does: every call connects, runs its tool, and
//! drops the client. `train_flats` runs on a session of its own for as
//! long as the training takes, its progress relayed and its cancel sent
//! as `notifications/cancelled`.

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use rmcp::model::{CallToolRequestParams, ProgressNotificationParam};
use rp_mcp_client::{ClientAuthConfig, McpCallError, ProxyCallError, RpMcpClient};
use serde_json::{Map, Value};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// A flats-tool failure, split the way the page renders it.
#[derive(Debug, thiserror::Error)]
pub enum FlatsError {
    /// The client could not connect or the request itself failed — rp is
    /// down or unreachable, or rp does not know the tool because no
    /// `calibrator-flats` is registered in its `plugins` — or rp refused
    /// the call for safety, which only a registration that leaves the
    /// flats tools gated brings. The page renders one honest unavailable
    /// card carrying the detail.
    #[error("rp's flat-training tools are unavailable: {0}")]
    Unavailable(String),
    /// rp, or the provider through it, is healthy and rejected the call —
    /// a delete of a record that is gone, a train without a camera.
    #[error("{0}")]
    Tool(String),
    /// The call returned but violated the one-JSON-text-block convention,
    /// or its answer was not shaped as the tool documents it.
    #[error("malformed rp response: {0}")]
    Malformed(String),
    /// The caller cancelled the call before rp answered;
    /// `notifications/cancelled` was sent for it.
    #[error("cancelled")]
    Cancelled,
}

impl From<McpCallError> for FlatsError {
    fn from(err: McpCallError) -> Self {
        match err {
            McpCallError::Request(msg) => Self::Unavailable(msg),
            McpCallError::Tool(msg) => Self::Tool(msg),
            McpCallError::Malformed(msg) => Self::Malformed(msg),
            refusal @ McpCallError::SafetyStopped { .. } => Self::Unavailable(refusal.to_string()),
        }
    }
}

/// The mockable seam the flat-training page renders through.
#[cfg_attr(test, mockall::automock)]
#[async_trait]
pub trait FlatsClient: Send + Sync {
    /// `get_target_context` — the optical trains in configuration order
    /// (`trains`), and the `binnings` and `readout_modes` the training
    /// form's menus offer.
    async fn context(&self) -> Result<Value, FlatsError>;
    /// `get_train_info` — the page reads its `calibrator_id`.
    async fn train_info(&self, train_id: &str) -> Result<Value, FlatsError>;
    /// `get_camera_info` — the training form reads the camera's own
    /// `readout_modes` and the mode it is in (`readout_mode_name`).
    async fn camera_info(&self, camera_id: &str) -> Result<Value, FlatsError>;
    /// `get_flat_training {train_id}` — the train's records, each judged
    /// against its camera, and the camera or why it could not be read.
    async fn flat_training(&self, train_id: &str) -> Result<Value, FlatsError>;
    /// `delete_flat_training` with the given arguments — its answer,
    /// `{train_id, binning, readout_mode, gain, offset, deleted}`.
    async fn delete_flat_training(&self, args: Map<String, Value>) -> Result<Value, FlatsError>;
    /// `list_targets` — the flattened rows, whose goals the training
    /// form's picks are made from.
    async fn targets(&self) -> Result<Vec<Value>, FlatsError>;
    /// `get_power_map` — every mapped output, its state and its devices.
    async fn power_map(&self) -> Result<Value, FlatsError>;
    /// `power_up` of `outputs` (`{switch_id, output}`) under `lease_id`.
    async fn power_up(&self, outputs: Vec<Value>, lease_id: &str) -> Result<Value, FlatsError>;
    /// `power_down` of `outputs` (`{switch_id, output}`), under no lease:
    /// a lease another workflow holds on their devices refuses it.
    async fn power_down(&self, outputs: Vec<Value>) -> Result<Value, FlatsError>;
    /// `acquire_train_lease` on `train_id` under `lease_id`, as `holder`.
    async fn acquire_lease(
        &self,
        lease_id: &str,
        train_id: &str,
        holder: &str,
    ) -> Result<(), FlatsError>;
    /// `release_train_lease` of `lease_id`.
    async fn release_lease(&self, lease_id: &str) -> Result<(), FlatsError>;
    /// `train_flats` with `args`, each of its `notifications/progress`
    /// messages sent to `progress`; `cancel` cancelling it answers
    /// [`FlatsError::Cancelled`].
    async fn train_flats(
        &self,
        args: Map<String, Value>,
        progress: mpsc::UnboundedSender<String>,
        cancel: CancellationToken,
    ) -> Result<Value, FlatsError>;
}

/// The production client: rp's `/mcp` endpoint, one connection per call.
pub struct McpFlatsClient {
    mcp_url: String,
    service_auth: Option<ClientAuthConfig>,
    ca_cert_path: Option<PathBuf>,
}

impl McpFlatsClient {
    /// Build from the BFF's `rp` target block, as
    /// [`crate::targets_client::McpTargetsClient`] is: `base_url` +
    /// `/mcp`, the same credential and CA.
    #[must_use]
    pub fn new(
        base_url: &str,
        auth: Option<&crate::config::DriverAuth>,
        ca_cert_path: Option<PathBuf>,
    ) -> Self {
        Self {
            mcp_url: format!("{}/mcp", base_url.trim_end_matches('/')),
            service_auth: auth.map(|a| ClientAuthConfig {
                username: a.username.clone(),
                password: a.password.clone(),
            }),
            ca_cert_path,
        }
    }

    async fn session(&self) -> Result<RpMcpClient, FlatsError> {
        RpMcpClient::connect(
            &self.mcp_url,
            self.service_auth.as_ref(),
            self.ca_cert_path.as_deref(),
        )
        .await
        .map_err(|e| FlatsError::Unavailable(e.to_string()))
    }

    async fn call(&self, tool: &str, args: Map<String, Value>) -> Result<Value, FlatsError> {
        Ok(self.session().await?.call_tool(tool, args).await?)
    }
}

/// `outputs` and `lease_id` as `power_up`'s arguments.
fn power_args(outputs: Vec<Value>, lease_id: &str) -> Map<String, Value> {
    let mut args = Map::new();
    args.insert("outputs".to_string(), Value::Array(outputs));
    args.insert("lease_id".to_string(), Value::String(lease_id.to_string()));
    args
}

fn train_args(train_id: &str) -> Map<String, Value> {
    let mut args = Map::new();
    args.insert("train_id".to_string(), Value::String(train_id.to_string()));
    args
}

/// The train ids of `get_target_context`'s answer, in its order.
pub(crate) fn train_ids(context: &Value) -> Result<Vec<String>, FlatsError> {
    context
        .get("trains")
        .and_then(Value::as_array)
        .and_then(|trains| {
            trains
                .iter()
                .map(|train| {
                    train
                        .get("train_id")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .collect::<Option<Vec<_>>>()
        })
        .ok_or_else(|| {
            FlatsError::Malformed(format!(
                "get_target_context without a trains array of train ids: {context}"
            ))
        })
}

#[async_trait]
impl FlatsClient for McpFlatsClient {
    async fn context(&self) -> Result<Value, FlatsError> {
        self.call("get_target_context", Map::new()).await
    }

    async fn train_info(&self, train_id: &str) -> Result<Value, FlatsError> {
        self.call("get_train_info", train_args(train_id)).await
    }

    async fn camera_info(&self, camera_id: &str) -> Result<Value, FlatsError> {
        let mut args = Map::new();
        args.insert(
            "camera_id".to_string(),
            Value::String(camera_id.to_string()),
        );
        self.call("get_camera_info", args).await
    }

    async fn flat_training(&self, train_id: &str) -> Result<Value, FlatsError> {
        self.call("get_flat_training", train_args(train_id)).await
    }

    async fn delete_flat_training(&self, args: Map<String, Value>) -> Result<Value, FlatsError> {
        self.call("delete_flat_training", args).await
    }

    async fn targets(&self) -> Result<Vec<Value>, FlatsError> {
        let result = self.call("list_targets", Map::new()).await?;
        result
            .get("targets")
            .and_then(Value::as_array)
            .cloned()
            .ok_or_else(|| {
                FlatsError::Malformed(format!("list_targets without a targets array: {result}"))
            })
    }

    async fn power_map(&self) -> Result<Value, FlatsError> {
        self.call("get_power_map", Map::new()).await
    }

    async fn power_up(&self, outputs: Vec<Value>, lease_id: &str) -> Result<Value, FlatsError> {
        self.call("power_up", power_args(outputs, lease_id)).await
    }

    async fn power_down(&self, outputs: Vec<Value>) -> Result<Value, FlatsError> {
        let mut args = Map::new();
        args.insert("outputs".to_string(), Value::Array(outputs));
        self.call("power_down", args).await
    }

    async fn acquire_lease(
        &self,
        lease_id: &str,
        train_id: &str,
        holder: &str,
    ) -> Result<(), FlatsError> {
        let mut args = Map::new();
        args.insert("lease_id".to_string(), Value::String(lease_id.to_string()));
        args.insert(
            "train_ids".to_string(),
            Value::Array(vec![Value::String(train_id.to_string())]),
        );
        args.insert("holder".to_string(), Value::String(holder.to_string()));
        self.call("acquire_train_lease", args).await.map(|_| ())
    }

    async fn release_lease(&self, lease_id: &str) -> Result<(), FlatsError> {
        let mut args = Map::new();
        args.insert("lease_id".to_string(), Value::String(lease_id.to_string()));
        self.call("release_train_lease", args).await.map(|_| ())
    }

    async fn train_flats(
        &self,
        args: Map<String, Value>,
        progress: mpsc::UnboundedSender<String>,
        cancel: CancellationToken,
    ) -> Result<Value, FlatsError> {
        let (notes, mut received) = mpsc::unbounded_channel::<ProgressNotificationParam>();
        let relay = tokio::spawn(async move {
            while let Some(note) = received.recv().await {
                if let Some(message) = note.message {
                    if progress.send(message).is_err() {
                        break;
                    }
                }
            }
        });
        let mut params = CallToolRequestParams::new("train_flats".to_string());
        params.arguments = Some(args);
        let answer = self
            .session()
            .await?
            .call_tool_forwarding(params, Some(notes), async move {
                cancel.cancelled().await;
                "cancelled from the flat-training page".to_string()
            })
            .await;
        relay.abort();
        match answer {
            Ok(result) => Ok(rp_mcp_client::tool_result_value(&result)?),
            Err(ProxyCallError::Cancelled) => Err(FlatsError::Cancelled),
            Err(ProxyCallError::Request(message)) => Err(FlatsError::Unavailable(message)),
            Err(ProxyCallError::Protocol(data)) => Err(FlatsError::Unavailable(format!(
                "rp answered JSON-RPC error {}: {}",
                data.code.0, data.message
            ))),
        }
    }
}

/// Test-state default: every call reports the flats tools unwired, so a
/// unit test that never touches `/flats` needs no stub; flat-training page
/// tests inject a mock via `AppState::with_flats_client`.
pub(crate) struct UnwiredFlats;

#[async_trait]
impl FlatsClient for UnwiredFlats {
    async fn context(&self) -> Result<Value, FlatsError> {
        Err(FlatsError::Unavailable("no flats client wired".into()))
    }

    async fn train_info(&self, _train_id: &str) -> Result<Value, FlatsError> {
        Err(FlatsError::Unavailable("no flats client wired".into()))
    }

    async fn camera_info(&self, _camera_id: &str) -> Result<Value, FlatsError> {
        Err(FlatsError::Unavailable("no flats client wired".into()))
    }

    async fn flat_training(&self, _train_id: &str) -> Result<Value, FlatsError> {
        Err(FlatsError::Unavailable("no flats client wired".into()))
    }

    async fn delete_flat_training(&self, _args: Map<String, Value>) -> Result<Value, FlatsError> {
        Err(FlatsError::Unavailable("no flats client wired".into()))
    }

    async fn targets(&self) -> Result<Vec<Value>, FlatsError> {
        Err(FlatsError::Unavailable("no flats client wired".into()))
    }

    async fn power_map(&self) -> Result<Value, FlatsError> {
        Err(FlatsError::Unavailable("no flats client wired".into()))
    }

    async fn power_up(&self, _outputs: Vec<Value>, _lease_id: &str) -> Result<Value, FlatsError> {
        Err(FlatsError::Unavailable("no flats client wired".into()))
    }

    async fn power_down(&self, _outputs: Vec<Value>) -> Result<Value, FlatsError> {
        Err(FlatsError::Unavailable("no flats client wired".into()))
    }

    async fn acquire_lease(
        &self,
        _lease_id: &str,
        _train_id: &str,
        _holder: &str,
    ) -> Result<(), FlatsError> {
        Err(FlatsError::Unavailable("no flats client wired".into()))
    }

    async fn release_lease(&self, _lease_id: &str) -> Result<(), FlatsError> {
        Err(FlatsError::Unavailable("no flats client wired".into()))
    }

    async fn train_flats(
        &self,
        _args: Map<String, Value>,
        _progress: mpsc::UnboundedSender<String>,
        _cancel: CancellationToken,
    ) -> Result<Value, FlatsError> {
        Err(FlatsError::Unavailable("no flats client wired".into()))
    }
}

/// Shared by the page handlers: an `Arc`'d client, cheap to clone.
pub(crate) type SharedFlatsClient = Arc<dyn FlatsClient>;

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::config::DriverAuth;

    #[test]
    fn the_client_shapes_the_mcp_url_and_maps_the_credential() {
        let auth = DriverAuth {
            username: "svc".to_string(),
            password: "pw".to_string(),
        };
        let client = McpFlatsClient::new("https://rp.example:11115/", Some(&auth), None);
        assert_eq!(client.mcp_url, "https://rp.example:11115/mcp");
        assert_eq!(client.service_auth.unwrap().username, "svc");
    }

    #[test]
    fn the_train_ids_are_read_in_the_contexts_order() {
        let context = serde_json::json!({
            "filters": [],
            "trains": [{ "train_id": "main", "purpose": "imaging" }, { "train_id": "guide" }]
        });
        assert_eq!(train_ids(&context).unwrap(), ["main", "guide"]);
    }

    #[test]
    fn a_context_without_train_ids_is_malformed() {
        assert!(matches!(
            train_ids(&serde_json::json!({ "filters": [] })),
            Err(FlatsError::Malformed(_))
        ));
        assert!(matches!(
            train_ids(&serde_json::json!({ "trains": [{ "purpose": "imaging" }] })),
            Err(FlatsError::Malformed(_))
        ));
    }

    #[test]
    fn call_errors_map_onto_the_three_page_states() {
        assert!(matches!(
            FlatsError::from(McpCallError::Request("tool not found".to_string())),
            FlatsError::Unavailable(_)
        ));
        assert!(matches!(
            FlatsError::from(McpCallError::Tool("no flat record".to_string())),
            FlatsError::Tool(_)
        ));
        assert!(matches!(
            FlatsError::from(McpCallError::Malformed("two blocks".to_string())),
            FlatsError::Malformed(_)
        ));
        assert!(matches!(
            FlatsError::from(McpCallError::SafetyStopped {
                message: "safety: conditions are unsafe".to_string(),
                monitor: Some("weather-watcher".to_string()),
            }),
            FlatsError::Unavailable(detail) if detail.contains("weather-watcher")
        ));
    }

    #[tokio::test]
    async fn the_unwired_default_reports_every_call_unavailable() {
        let unwired = UnwiredFlats;
        assert!(matches!(
            unwired.context().await,
            Err(FlatsError::Unavailable(_))
        ));
        assert!(matches!(
            unwired.train_info("main").await,
            Err(FlatsError::Unavailable(_))
        ));
        assert!(matches!(
            unwired.flat_training("main").await,
            Err(FlatsError::Unavailable(_))
        ));
        assert!(matches!(
            unwired.delete_flat_training(Map::new()).await,
            Err(FlatsError::Unavailable(_))
        ));
        assert!(matches!(
            unwired.camera_info("main-cam").await,
            Err(FlatsError::Unavailable(_))
        ));
        assert!(matches!(
            unwired.targets().await,
            Err(FlatsError::Unavailable(_))
        ));
        assert!(matches!(
            unwired.power_map().await,
            Err(FlatsError::Unavailable(_))
        ));
        assert!(matches!(
            unwired.power_up(Vec::new(), "l").await,
            Err(FlatsError::Unavailable(_))
        ));
        assert!(matches!(
            unwired.power_down(Vec::new()).await,
            Err(FlatsError::Unavailable(_))
        ));
        assert!(matches!(
            unwired.acquire_lease("l", "main", "h").await,
            Err(FlatsError::Unavailable(_))
        ));
        assert!(matches!(
            unwired.release_lease("l").await,
            Err(FlatsError::Unavailable(_))
        ));
        let (progress, _) = mpsc::unbounded_channel();
        assert!(matches!(
            unwired
                .train_flats(Map::new(), progress, CancellationToken::new())
                .await,
            Err(FlatsError::Unavailable(_))
        ));
    }

    #[tokio::test]
    async fn an_unreachable_rp_is_unavailable() {
        let client = McpFlatsClient::new("http://127.0.0.1:1", None, None);
        assert!(matches!(
            client.context().await,
            Err(FlatsError::Unavailable(_))
        ));
        let (progress, _) = mpsc::unbounded_channel();
        assert!(matches!(
            client
                .train_flats(Map::new(), progress, CancellationToken::new())
                .await,
            Err(FlatsError::Unavailable(_))
        ));
    }

    #[test]
    fn the_power_calls_name_the_outputs_and_the_lease() {
        let outputs = vec![serde_json::json!({ "switch_id": "upbv2", "output": "QHY600" })];
        assert_eq!(
            Value::Object(power_args(outputs, "ui-htmx-flats-1")),
            serde_json::json!({
                "outputs": [{ "switch_id": "upbv2", "output": "QHY600" }],
                "lease_id": "ui-htmx-flats-1"
            })
        );
    }
}
