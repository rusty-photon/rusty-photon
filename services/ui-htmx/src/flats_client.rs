//! The flat-training seam onto rp's MCP endpoint: the trains rp
//! configures and `calibrator-flats`' tools, which rp serves from its
//! catalog (`docs/services/ui-htmx.md` "Flat training").
//!
//! `McpFlatsClient` drives `rp-mcp-client` with **per-request clients**,
//! as the targets inbox does: every call connects, runs its tool, and
//! drops the client.

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use rp_mcp_client::{ClientAuthConfig, McpCallError, RpMcpClient};
use serde_json::{Map, Value};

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
    /// The id of every optical train, in configuration order, from
    /// `get_target_context`'s `trains`.
    async fn trains(&self) -> Result<Vec<String>, FlatsError>;
    /// `get_train_info` — the page reads its `calibrator_id`.
    async fn train_info(&self, train_id: &str) -> Result<Value, FlatsError>;
    /// `get_flat_training {train_id}` — the train's records, each judged
    /// against its camera, and the camera or why it could not be read.
    async fn flat_training(&self, train_id: &str) -> Result<Value, FlatsError>;
    /// `delete_flat_training` with the given arguments — its answer,
    /// `{train_id, binning, readout_mode, gain, offset, deleted}`.
    async fn delete_flat_training(&self, args: Map<String, Value>) -> Result<Value, FlatsError>;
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

    async fn call(&self, tool: &str, args: Map<String, Value>) -> Result<Value, FlatsError> {
        let session = RpMcpClient::connect(
            &self.mcp_url,
            self.service_auth.as_ref(),
            self.ca_cert_path.as_deref(),
        )
        .await
        .map_err(|e| FlatsError::Unavailable(e.to_string()))?;
        Ok(session.call_tool(tool, args).await?)
    }
}

fn train_args(train_id: &str) -> Map<String, Value> {
    let mut args = Map::new();
    args.insert("train_id".to_string(), Value::String(train_id.to_string()));
    args
}

/// The train ids of `get_target_context`'s answer, in its order.
fn train_ids(context: &Value) -> Result<Vec<String>, FlatsError> {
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
    async fn trains(&self) -> Result<Vec<String>, FlatsError> {
        train_ids(&self.call("get_target_context", Map::new()).await?)
    }

    async fn train_info(&self, train_id: &str) -> Result<Value, FlatsError> {
        self.call("get_train_info", train_args(train_id)).await
    }

    async fn flat_training(&self, train_id: &str) -> Result<Value, FlatsError> {
        self.call("get_flat_training", train_args(train_id)).await
    }

    async fn delete_flat_training(&self, args: Map<String, Value>) -> Result<Value, FlatsError> {
        self.call("delete_flat_training", args).await
    }
}

/// Test-state default: every call reports the flats tools unwired, so a
/// unit test that never touches `/flats` needs no stub; flat-training page
/// tests inject a mock via `AppState::with_flats_client`.
pub(crate) struct UnwiredFlats;

#[async_trait]
impl FlatsClient for UnwiredFlats {
    async fn trains(&self) -> Result<Vec<String>, FlatsError> {
        Err(FlatsError::Unavailable("no flats client wired".into()))
    }

    async fn train_info(&self, _train_id: &str) -> Result<Value, FlatsError> {
        Err(FlatsError::Unavailable("no flats client wired".into()))
    }

    async fn flat_training(&self, _train_id: &str) -> Result<Value, FlatsError> {
        Err(FlatsError::Unavailable("no flats client wired".into()))
    }

    async fn delete_flat_training(&self, _args: Map<String, Value>) -> Result<Value, FlatsError> {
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
            unwired.trains().await,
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
    }

    #[tokio::test]
    async fn an_unreachable_rp_is_unavailable() {
        let client = McpFlatsClient::new("http://127.0.0.1:1", None, None);
        assert!(matches!(
            client.trains().await,
            Err(FlatsError::Unavailable(_))
        ));
    }
}
