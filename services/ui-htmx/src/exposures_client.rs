//! The seam onto `exposure-model`'s `recommend_exposures`, which rp serves
//! from its catalog (`docs/services/ui-htmx.md` "Suggest exposures").
//!
//! `McpExposuresClient` drives `rp-mcp-client` with **per-request
//! clients**, as the targets inbox does: every call connects, runs its
//! request, and drops the client.

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use rp_mcp_client::{ClientAuthConfig, McpCallError, RpMcpClient};
use serde_json::{Map, Value};

/// The provider's tool the framing view offers.
const RECOMMEND_EXPOSURES: &str = "recommend_exposures";

/// Why there is no suggestion, split the way the panel words it.
#[derive(Debug, thiserror::Error)]
pub enum ExposuresError {
    /// The client could not connect or the request itself failed: rp is
    /// down or unreachable, does not know the tool because no
    /// `exposure-model` is registered in its `plugins`, or could not reach
    /// the provider; or rp refused the call for safety, which only a
    /// registration that leaves the tool gated brings.
    #[error("{0}")]
    Unavailable(String),
    /// The provider answered that it cannot recommend: a camera without a
    /// measured mode, a total that is not a duration.
    #[error("{0}")]
    Tool(String),
    /// The call returned but violated the one-JSON-text-block convention.
    #[error("{0}")]
    Malformed(String),
}

impl From<McpCallError> for ExposuresError {
    fn from(err: McpCallError) -> Self {
        match err {
            McpCallError::Request(msg) => Self::Unavailable(msg),
            McpCallError::Tool(msg) => Self::Tool(msg),
            McpCallError::Malformed(msg) => Self::Malformed(msg),
            refusal @ McpCallError::SafetyStopped { .. } => Self::Unavailable(refusal.to_string()),
        }
    }
}

/// The mockable seam **Suggest exposures** renders through.
#[cfg_attr(test, mockall::automock)]
#[async_trait]
pub trait ExposuresClient: Send + Sync {
    /// Whether rp's catalog (`tools/list`) holds `recommend_exposures`.
    async fn offered(&self) -> Result<bool, ExposuresError>;
    /// `recommend_exposures` with `args` — its answer. It writes no goal,
    /// but the provider keeps and publishes the target's highlights.
    async fn recommend(&self, args: Map<String, Value>) -> Result<Value, ExposuresError>;
}

pub type SharedExposuresClient = Arc<dyn ExposuresClient>;

/// The production client: rp's `/mcp` endpoint, one connection per call.
pub struct McpExposuresClient {
    mcp_url: String,
    service_auth: Option<ClientAuthConfig>,
    ca_cert_path: Option<PathBuf>,
}

impl McpExposuresClient {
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

    async fn session(&self) -> Result<RpMcpClient, ExposuresError> {
        RpMcpClient::connect(
            &self.mcp_url,
            self.service_auth.as_ref(),
            self.ca_cert_path.as_deref(),
        )
        .await
        .map_err(|e| ExposuresError::Unavailable(e.to_string()))
    }
}

#[async_trait]
impl ExposuresClient for McpExposuresClient {
    async fn offered(&self) -> Result<bool, ExposuresError> {
        let tools = self.session().await?.list_tools().await?;
        Ok(tools.iter().any(|tool| tool.name == RECOMMEND_EXPOSURES))
    }

    async fn recommend(&self, args: Map<String, Value>) -> Result<Value, ExposuresError> {
        Ok(self
            .session()
            .await?
            .call_tool(RECOMMEND_EXPOSURES, args)
            .await?)
    }
}

/// Test-state default: every call reports the provider unwired, so a unit
/// test that never suggests exposures needs no stub; the panel's tests
/// inject a mock via `AppState::with_exposures_client`.
pub(crate) struct UnwiredExposures;

#[async_trait]
impl ExposuresClient for UnwiredExposures {
    async fn offered(&self) -> Result<bool, ExposuresError> {
        Err(ExposuresError::Unavailable("no client wired".into()))
    }

    async fn recommend(&self, _args: Map<String, Value>) -> Result<Value, ExposuresError> {
        Err(ExposuresError::Unavailable("no client wired".into()))
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn each_failure_of_a_call_is_the_panels_kind() {
        assert!(matches!(
            ExposuresError::from(McpCallError::Request("down".into())),
            ExposuresError::Unavailable(message) if message == "down"
        ));
        assert!(matches!(
            ExposuresError::from(McpCallError::Tool("no mode".into())),
            ExposuresError::Tool(message) if message == "no mode"
        ));
        assert!(matches!(
            ExposuresError::from(McpCallError::Malformed("two blocks".into())),
            ExposuresError::Malformed(message) if message == "two blocks"
        ));
    }

    #[tokio::test]
    async fn an_rp_nothing_answers_at_is_unavailable() {
        let client = McpExposuresClient::new("http://127.0.0.1:1/", None, None);
        assert_eq!(client.mcp_url, "http://127.0.0.1:1/mcp");
        assert!(matches!(
            client.offered().await.unwrap_err(),
            ExposuresError::Unavailable(_)
        ));
        assert!(matches!(
            client.recommend(Map::new()).await.unwrap_err(),
            ExposuresError::Unavailable(_)
        ));
    }
}
