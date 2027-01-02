//! HTTP routes: `GET /health` and the MCP endpoint `/mcp`.
//!
//! There is no run surface (docs/services/exposure-model.md § Overview):
//! MCP is the only way in, and `/health` stays for systemd, sentinel and
//! `doctor`. Both sit in one router so the `server.auth` layer `lib.rs`
//! wraps around it guards them alike.

use std::sync::Arc;

use axum::routing::get;
use axum::Router;
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};

use crate::tools::ExposureModelHandler;

/// Build the router. `mcp_extra_allowed_hosts` extends rmcp's loopback
/// `Host` allowlist (see [`crate::additional_allowed_hosts`]).
pub fn build_router(handler: ExposureModelHandler, mcp_extra_allowed_hosts: Vec<String>) -> Router {
    // Session-less, like rp's own transport: every request is served
    // statelessly, which is what rp's client speaks.
    let mut mcp_config = StreamableHttpServerConfig::default();
    mcp_config.legacy_session_mode = false;
    // A `tools/call` answers as plain JSON unless the body emits a
    // notification first (progress), in which case rmcp upgrades to SSE.
    mcp_config.json_response = true;
    // rmcp's DNS-rebinding protection answers 403 to any `Host` outside
    // this list, whose defaults cover loopback only. Extend it, never
    // replace it: an empty list switches the protection off entirely.
    mcp_config.allowed_hosts.extend(mcp_extra_allowed_hosts);
    let mcp_service = StreamableHttpService::new(
        move || Ok(handler.clone()),
        Arc::new(NeverSessionManager::default()),
        mcp_config,
    );

    Router::new()
        .route("/health", get(health))
        .nest_service("/mcp", mcp_service)
}

async fn health() -> &'static str {
    "exposure-model healthy"
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::net::SocketAddr;

    use super::*;
    use crate::store::ExposureModelStore;

    async fn serve() -> SocketAddr {
        serve_against("http://127.0.0.1:1/mcp").await.0
    }

    /// A provider of the rp at `rp_url`, with the runs it has in progress.
    async fn serve_against(rp_url: &str) -> (SocketAddr, crate::runs::Runs) {
        let config = crate::config::parse_config(
            &serde_json::json!({ "mcp_server_url": rp_url }).to_string(),
            "test",
        )
        .unwrap();
        let store = ExposureModelStore::in_memory();
        let handler = ExposureModelHandler::new(Arc::new(config), Arc::new(store));
        let runs = handler.runs();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, build_router(handler, Vec::new()))
                .await
                .unwrap();
        });
        (addr, runs)
    }

    #[tokio::test]
    async fn health_answers_without_rp() {
        let addr = serve().await;
        let body = reqwest::get(format!("http://{addr}/health"))
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(body, "exposure-model healthy");
    }

    /// The provider answers `tools/list` with no rp in sight: rp dials it
    /// at startup and there is no cycle.
    #[tokio::test]
    async fn tools_list_answers_without_rp() {
        let addr = serve().await;
        let client = rp_mcp_client::RpMcpClient::connect(&format!("http://{addr}/mcp"), None, None)
            .await
            .unwrap();
        let mut names: Vec<String> = client
            .list_tools()
            .await
            .unwrap()
            .into_iter()
            .map(|t| t.name)
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "characterize_mode",
                "collect_highlights",
                "fit_sky_model",
                "get_camera_modes",
                "get_highlights",
                "get_model_record",
                "get_sky_fits",
                "grade_frames",
                "predict_sky",
                "recommend_exposures",
                "score_frames"
            ]
        );
    }

    /// `get_camera_modes` reads the store alone: with no rp to reach, its
    /// answer is the store's.
    #[tokio::test]
    async fn the_records_read_without_rp() {
        let addr = serve().await;
        let client = rp_mcp_client::RpMcpClient::connect(&format!("http://{addr}/mcp"), None, None)
            .await
            .unwrap();
        let answer = client
            .call_tool("get_camera_modes", serde_json::Map::new())
            .await
            .unwrap();
        assert_eq!(answer, serde_json::json!({ "camera_modes": [] }));
    }

    /// Each tool that works through rp is one of the runs a stop ends. The
    /// rp here is any MCP server that answers a connection: a call that
    /// reached it would name its missing tool.
    #[tokio::test]
    async fn a_stop_ends_every_tool_that_works_through_rp() {
        let rp = serve().await;
        let (addr, runs) = serve_against(&format!("http://{rp}/mcp")).await;
        let client = rp_mcp_client::RpMcpClient::connect(&format!("http://{addr}/mcp"), None, None)
            .await
            .unwrap();
        runs.stop();
        for tool in [
            "characterize_mode",
            "collect_highlights",
            "fit_sky_model",
            "grade_frames",
            "predict_sky",
            "recommend_exposures",
            "score_frames",
        ] {
            let args = serde_json::json!({
                "train_id": "main", "target": "m31", "total": "1h",
                "ratio": [{ "filter": "L", "parts": 1 }]
            });
            let err = client
                .call_tool(tool, args.as_object().unwrap().clone())
                .await
                .unwrap_err();
            let rp_mcp_client::McpCallError::Tool(message) = err else {
                panic!("expected a tool error, got {err:?}");
            };
            assert!(message.starts_with("cancelled: "), "{tool}: {message}");
        }
    }

    /// A tool call with no rp to reach is a tool error naming the URL —
    /// after the argument parse, so a malformed call is still a JSON-RPC
    /// error from rmcp.
    #[tokio::test]
    async fn a_tool_call_without_rp_is_a_tool_error_naming_the_url() {
        let addr = serve().await;
        let client = rp_mcp_client::RpMcpClient::connect(&format!("http://{addr}/mcp"), None, None)
            .await
            .unwrap();
        let mut args = serde_json::Map::new();
        args.insert("train_id".into(), serde_json::json!("main"));
        let err = client
            .call_tool("characterize_mode", args)
            .await
            .unwrap_err();
        let rp_mcp_client::McpCallError::Tool(message) = err else {
            panic!("expected a tool error, got {err:?}");
        };
        assert!(
            message.starts_with("rp at http://127.0.0.1:1/mcp is unreachable"),
            "{message}"
        );
    }
}
