//! The MCP server half: the two tools `rp` aggregates.
//!
//! docs/services/guide-darks.md § Tools for the contracts. Progress is
//! relayed as `notifications/progress` and cancellation honoured through
//! the request token (§ Cleanup and cancellation).
//!
//! Each tool body runs on its own task: rmcp cancels the request token on
//! `notifications/cancelled`, the build's active client turns that into a
//! cancelled `rp` call, and the cleanup that follows runs to completion
//! whether or not the transport is still waiting for the answer.

use std::sync::Arc;

use async_trait::async_trait;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{
    CallToolResult, ContentBlock, ErrorData, Implementation, InitializeResult,
    ProgressNotificationParam, ProgressToken, ServerCapabilities,
};
use rmcp::service::{Peer, RequestContext};
use rmcp::{tool, tool_handler, tool_router, RoleServer};
use schemars::JsonSchema;
use serde::Deserialize;
use tokio_util::sync::CancellationToken;
use tracing::debug;

use rp_mcp_client::lease::RunLease;

use crate::config::Config;
use crate::error::Result as DarksResult;
use crate::guider_client::GuiderClient;
use crate::mcp_client::McpClient;
use crate::workflow::{self, BuildParams, NoProgress, Progress, Rig};

/// The rmcp handler: the config and the tool router. rmcp clones it per
/// connection, so the config sits behind an `Arc`.
#[derive(Clone)]
pub struct DarksHandler {
    config: Arc<Config>,
    tool_router: ToolRouter<Self>,
}

impl DarksHandler {
    #[must_use]
    pub fn new(config: Arc<Config>) -> Self {
        Self {
            config,
            tool_router: Self::tool_router(),
        }
    }

    /// The tool names this provider offers, in catalog order.
    #[must_use]
    pub fn tool_names(&self) -> Vec<String> {
        self.tool_router
            .list_all()
            .into_iter()
            .map(|tool| tool.name.into_owned())
            .collect()
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct BuildGuideDarksArgs {
    /// The guiding train: the `equipment.optical_trains[]` id whose
    /// `purpose` is `guiding`.
    pub train_id: String,
    /// Humantime exposures to make masters for, as `["1s", "2s"]`.
    /// Default: the configured `exposures`. The exposure the guider takes
    /// its frames at is added when the list lacks it.
    #[serde(default)]
    pub exposures: Option<Vec<String>>,
    /// How many darks make a master; at least 3. Default: the configured
    /// `frames`.
    #[serde(default)]
    pub frames: Option<u32>,
    /// The caller's train lease, which the build makes its calls on the
    /// train under. Without one the build takes a lease of its own.
    #[serde(default)]
    pub lease_id: Option<String>,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct GetGuideDarksArgs {}

macro_rules! tool_success {
    ($value:expr) => {
        CallToolResult::success(vec![ContentBlock::text($value.to_string())])
    };
}

macro_rules! tool_error {
    ($($arg:tt)+) => {
        CallToolResult::error(vec![ContentBlock::text(format!($($arg)+))])
    };
}

/// Serialize an outcome into the one-JSON-text-block result, or the
/// error into a tool error carrying its message.
fn finish<T: serde::Serialize>(tool: &str, outcome: DarksResult<T>) -> CallToolResult {
    match outcome {
        Ok(value) => match serde_json::to_value(value) {
            Ok(json) => tool_success!(json),
            Err(e) => tool_error!("{tool}: failed to encode the result: {e}"),
        },
        Err(e) => {
            debug!(tool, error = %e, "tool failed");
            tool_error!("{}", e.tool_message())
        }
    }
}

/// `notifications/progress` for one request: the caller's token and the
/// peer to send through.
struct RmcpProgress {
    peer: Peer<RoleServer>,
    token: ProgressToken,
}

impl RmcpProgress {
    fn from_context(ctx: &RequestContext<RoleServer>) -> Arc<dyn Progress> {
        match ctx.meta.get_progress_token() {
            Some(token) => Arc::new(Self {
                peer: ctx.peer.clone(),
                token,
            }),
            None => Arc::new(NoProgress),
        }
    }
}

#[async_trait]
impl Progress for RmcpProgress {
    async fn tick(&self, progress: f64, total: Option<f64>, message: String) {
        let mut param = ProgressNotificationParam::new(self.token.clone(), progress);
        param.total = total;
        param.message = Some(message);
        if let Err(e) = self.peer.notify_progress(param).await {
            debug!(error = %e, "notifications/progress could not be sent");
        }
    }
}

/// Run `body` on its own task and hand its result back; a panic in the
/// body is a tool error rather than a dropped request. The panic's text
/// stays in this service's log: the caller, on the far side of rp's
/// proxy, gets a generic message.
async fn detached<F>(tool: &str, body: F) -> std::result::Result<CallToolResult, ErrorData>
where
    F: std::future::Future<Output = CallToolResult> + Send + 'static,
{
    match tokio::spawn(body).await {
        Ok(result) => Ok(result),
        Err(e) => {
            tracing::error!(tool, error = %e, "the tool's task failed");
            Ok(tool_error!(
                "{tool}: internal error in the provider; see the guide-darks log"
            ))
        }
    }
}

/// The holder a build's own lease carries in `rp`'s refusals and listing.
const LEASE_HOLDER: &str = "guide-darks";

/// Build the darks: connect to `rp`, as the active client under the
/// request token and the cleanup client under one nothing fires, both
/// carrying the build's train lease (docs/services/guide-darks.md § The
/// train lease), and to the guider. A lease of the build's own is taken
/// before the checks, renewed while the build runs, and released after
/// its cleanup, on every exit.
#[expect(
    clippy::significant_drop_tightening,
    reason = "clippy counts a held rmcp Peer as a lock guard: its channel's messages can carry a tokio OwnedSemaphorePermit; holding a Peer holds no lock"
)]
async fn build(
    config: Arc<Config>,
    cancel: CancellationToken,
    progress: Arc<dyn Progress>,
    params: BuildParams,
    lease_id: Option<String>,
) -> CallToolResult {
    let lease = Arc::new(RunLease::for_call(lease_id, &params.train_id, LEASE_HOLDER));
    let clients = McpClient::connect(&config, cancel)
        .await
        .map(|active| active.with_lease(lease));
    let (active, cleanup) = match clients {
        Ok(active) => {
            let cleanup = active.uncancellable();
            (active, cleanup)
        }
        Err(e) => return finish::<()>("build_guide_darks", Err(e)),
    };
    let outcome = async {
        active.acquire_lease().await?;
        let guider = GuiderClient::new(&config)?;
        let rig = Rig {
            active: &active,
            cleanup: &cleanup,
        };
        let body = workflow::build_guide_darks(rig, &guider, &config, &params, progress.as_ref());
        tokio::select! {
            outcome = body => outcome,
            never = cleanup.keep_lease_renewed() => match never {},
        }
    }
    .await;
    cleanup.release_lease().await;
    finish("build_guide_darks", outcome)
}

#[tool_router]
impl DarksHandler {
    #[tool(
        description = "Build the guider's dark library for the guiding train's camera: checks the train, the guider (idle, on the train's camera) and the exposures before anything moves; closes the train's cover and turns its panel off (a train without a cover calibrator moves nothing: the operator has covered the guide scope); takes `frames` darks with rp's capture at each exposure, at the guider's binning, gain and offset, shortest first; and sends the mean of each exposure's darks to the guider, which maps its defects. The exposure the guider takes its frames at is always among them. Reports `built`, `failed` (a normal result: a failed capture ends the build and names the exposures after it as not taken), `settings`, `cover` (reopened, closed or none) and `warnings`. Reopens the cover only if it started open. Runs under a train lease on the guiding train: the caller's lease_id, or one of its own (holder guide-darks, no mount claim) taken before the checks, which another workflow's lease on the train refuses before anything moves. Ungated: darks are what an unsafe hour is for."
    )]
    async fn build_guide_darks(
        &self,
        Parameters(args): Parameters<BuildGuideDarksArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        let params = BuildParams {
            train_id: args.train_id,
            exposures: args.exposures,
            frames: args.frames,
        };
        let config = Arc::clone(&self.config);
        let cancel = ctx.ct.clone();
        let progress = RmcpProgress::from_context(&ctx);
        detached(
            "build_guide_darks",
            build(config, cancel, progress, params, args.lease_id),
        )
        .await
    }

    #[tool(
        description = "The guider's dark library as its GET /api/v1/darks answers it: the frame settings a master must be taken at, the exposure of the master the guider's loop uses, and each master's record. Moves nothing and reads nothing of rp's. Ungated."
    )]
    async fn get_guide_darks(
        &self,
        Parameters(_args): Parameters<GetGuideDarksArgs>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        let config = Arc::clone(&self.config);
        detached("get_guide_darks", async move {
            let outcome = async {
                let guider = GuiderClient::new(&config)?;
                workflow::get_guide_darks(&guider).await
            }
            .await;
            finish("get_guide_darks", outcome)
        })
        .await
    }
}

#[tool_handler]
#[expect(
    clippy::unused_async_trait_impl,
    reason = "the tool_handler expansion writes async trait methods whose bodies have no awaits"
)]
impl rmcp::handler::server::ServerHandler for DarksHandler {
    // `InitializeResult`, not rmcp's deprecated `ServerInfo` alias for it:
    // docs/workspace.md § "Name rmcp's initialize types, not its aliases".
    fn get_info(&self) -> InitializeResult {
        let mut info = InitializeResult::default();
        info.capabilities = ServerCapabilities::builder().enable_tools().build();
        // The literal, not `CARGO_PKG_NAME`: rp logs providers by this
        // name, and Bazel builds the library under its crate name.
        info.server_info = Implementation::new("guide-darks", env!("CARGO_PKG_VERSION"));
        info.instructions = Some(
            "Guide-camera dark library provider for rp: build_guide_darks takes darks of the \
             guiding train's camera behind its closed cover and sends each exposure's master to \
             the guider; get_guide_darks reads the guider's library."
                .to_owned(),
        );
        info
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::error::GuideDarksError;

    fn handler() -> DarksHandler {
        let config = crate::config::parse_config(
            r#"{ "mcp_server_url": "http://127.0.0.1:1/mcp", "guider": { "url": "http://127.0.0.1:1" } }"#,
            "test",
        )
        .unwrap();
        DarksHandler::new(Arc::new(config))
    }

    #[tokio::test]
    async fn the_catalog_is_the_two_darks_tools() {
        let mut names = handler().tool_names();
        names.sort();
        assert_eq!(names, ["build_guide_darks", "get_guide_darks"]);
    }

    #[tokio::test]
    async fn build_guide_darks_requires_train_id_alone() {
        let handler = handler();
        let tool = handler
            .tool_router
            .list_all()
            .into_iter()
            .find(|tool| tool.name == "build_guide_darks")
            .unwrap();
        assert_eq!(
            tool.input_schema["required"],
            serde_json::json!(["train_id"])
        );
    }

    #[test]
    fn finish_encodes_an_outcome_as_one_json_block_and_an_error_as_its_message() {
        let ok = finish("t", Ok(serde_json::json!({ "n": 1 })));
        assert_ne!(ok.is_error, Some(true));
        let text = ok.content[0].as_text().unwrap().text.clone();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&text).unwrap()["n"],
            1
        );

        let failed = finish::<()>(
            "t",
            Err(GuideDarksError::Workflow(
                "train 'main' is not a guiding train".into(),
            )),
        );
        assert_eq!(failed.is_error, Some(true));
        assert_eq!(
            failed.content[0].as_text().unwrap().text,
            "train 'main' is not a guiding train"
        );
    }

    #[tokio::test]
    async fn get_info_advertises_tools() {
        let info = rmcp::handler::server::ServerHandler::get_info(&handler());
        assert!(info.capabilities.tools.is_some());
        assert_eq!(info.server_info.name, "guide-darks");
    }
}
