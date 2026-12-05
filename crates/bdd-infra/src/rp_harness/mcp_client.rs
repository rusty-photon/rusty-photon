//! Persistent MCP test client, backed by the standard `rp-mcp-client` crate.
//!
//! [`McpTestClient`] wraps one connected client. It is created once per
//! scenario (typically in an "MCP client connected to rp" Given step) and
//! reused for all tool calls within that scenario — mirroring how a real
//! MCP client (e.g. calibrator-flats) works. The transport is session-less:
//! the client bootstraps with `server/discover` and every call is
//! self-contained. [`McpTestClient::connect_authed`] is the TLS + Basic-auth
//! variant for the scenarios that prove rp's /mcp honors the server-wide
//! `server.tls` / `server.auth`.

use std::path::Path;
use std::time::Duration;

use rp_mcp_client::{ClientAuthConfig, McpCallError, RpMcpClient};
use serde_json::Value;

/// Upper bound on a single MCP request (`call_tool` / `list_tools`).
///
/// rmcp's `Peer::call_tool` has no built-in client timeout: if an rp tool
/// handler never returns — a `do_capture` loop spinning on a failed
/// `sky-survey-camera` exposure, say, or a mount read stalled behind an
/// Alpaca request with no deadline — the `await` here hangs *forever*, and
/// the BDD binary with it until the CI job's `timeout-minutes` kills it.
/// This bound is the backstop that fails such a scenario fast and legibly
/// here instead.
///
/// 360 s sits comfortably above rp's worst-case single blocking operation
/// (the 300 s its slew and park deadlines fall back to when it cannot size
/// one), so a genuinely slow-but-progressing call still completes and a
/// *server-produced* error still propagates with its real message; only a
/// true hang trips this bound.
const MCP_CALL_TIMEOUT: Duration = Duration::from_mins(6);

/// A persistent MCP client for one scenario.
pub struct McpTestClient {
    client: RpMcpClient,
}

impl McpTestClient {
    /// Connect to an MCP server over plain HTTP and run the
    /// `server/discover` bootstrap.
    ///
    /// # Errors
    ///
    /// Returns an `MCP connect:` message if the HTTP client cannot be built
    /// or the discovery fails (server unreachable, or it refuses the
    /// request).
    pub async fn connect(mcp_url: &str) -> Result<Self, String> {
        let client = RpMcpClient::connect(mcp_url, None, None)
            .await
            .map_err(|e| format!("MCP connect: {e}"))?;
        Ok(Self { client })
    }

    /// Connect over TLS trusting the scenario CA but presenting no
    /// credentials — the client for proving an auth-enabled rp refuses an
    /// unauthenticated MCP client (as opposed to a TLS trust failure).
    ///
    /// # Errors
    ///
    /// Returns an `MCP connect:` message if `ca_cert` cannot be read or
    /// parsed, or if the discovery fails — which is how an auth-enabled
    /// rp's refusal surfaces.
    pub async fn connect_tls(mcp_url: &str, ca_cert: &Path) -> Result<Self, String> {
        let client = RpMcpClient::connect(mcp_url, None, Some(ca_cert))
            .await
            .map_err(|e| format!("MCP connect: {e}"))?;
        Ok(Self { client })
    }

    /// Connect over TLS presenting HTTP Basic credentials — the
    /// authenticated path the `mcp_auth` scenarios exercise. `ca_cert` is the
    /// scenario CA (e.g. `PkiFixture::ca_path`); `rp-mcp-client` sends the
    /// credential only when a CA is given and the URL is https.
    ///
    /// # Errors
    ///
    /// Returns an `MCP connect:` message if `ca_cert` cannot be read or
    /// parsed, if the credentials cannot form an `Authorization` header, or
    /// if the discovery fails (unreachable, TLS rejection, or a wrong
    /// password surfacing as a refused discovery).
    pub async fn connect_authed(
        mcp_url: &str,
        username: &str,
        password: &str,
        ca_cert: &Path,
    ) -> Result<Self, String> {
        let auth = ClientAuthConfig {
            username: username.to_owned(),
            password: password.to_owned(),
        };
        let client = RpMcpClient::connect(mcp_url, Some(&auth), Some(ca_cert))
            .await
            .map_err(|e| format!("MCP connect: {e}"))?;
        Ok(Self { client })
    }

    /// Call an MCP tool and return the parsed JSON result or error message.
    ///
    /// # Errors
    ///
    /// Returns the tool's own message if rp reports the call as failed,
    /// rp-mcp-client's rendering of a safety refusal (naming the JSON-RPC
    /// code and the monitor) if rp refused the call for safety, a
    /// `<tool>:`-prefixed message if the request fails (rp unreachable,
    /// transport loss) or the result is malformed, and a timeout message if
    /// no response arrives within `MCP_CALL_TIMEOUT`.
    pub async fn call_tool(&self, tool_name: &str, arguments: Value) -> Result<Value, String> {
        self.call_tool_with_ascom_code(tool_name, arguments).await.0
    }

    /// [`Self::call_tool`], with the ASCOM error code a failed tool relays
    /// from its device (rp.md § `CoverCalibrator` Tool Details): `None` for a
    /// success and for an error that relays none.
    pub async fn call_tool_with_ascom_code(
        &self,
        tool_name: &str,
        arguments: Value,
    ) -> (Result<Value, String>, Option<u16>) {
        match self.call_tool_result(tool_name, arguments).await {
            Err(message) => (Err(message), None),
            Ok(result) => (
                rp_mcp_client::tool_result_value(&result)
                    .map_err(|e| call_error_message(tool_name, e)),
                rp_mcp_client::ascom_error_code(&result),
            ),
        }
    }

    /// [`Self::call_tool`], with the structured content of a failed tool
    /// call: `None` for a success and for an error that carries none.
    pub async fn call_tool_with_error_content(
        &self,
        tool_name: &str,
        arguments: Value,
    ) -> (Result<Value, String>, Option<Value>) {
        match self.call_tool_result(tool_name, arguments).await {
            Err(message) => (Err(message), None),
            Ok(result) => {
                let content = if result.is_error.unwrap_or(false) {
                    result.structured_content.clone()
                } else {
                    None
                };
                (
                    rp_mcp_client::tool_result_value(&result)
                        .map_err(|e| call_error_message(tool_name, e)),
                    content,
                )
            }
        }
    }

    /// The raw result of one tool call, bounded by `MCP_CALL_TIMEOUT`.
    async fn call_tool_result(
        &self,
        tool_name: &str,
        arguments: Value,
    ) -> Result<rmcp::model::CallToolResult, String> {
        let args = arguments.as_object().cloned().unwrap_or_default();
        let call = self.client.call_tool_result(tool_name, args);
        match tokio::time::timeout(MCP_CALL_TIMEOUT, call).await {
            Err(_) => Err(format!(
                "{}: MCP call timed out after {}s with no response — the rp MCP \
                 transport was almost certainly torn down mid-request (see MCP_CALL_TIMEOUT)",
                tool_name,
                MCP_CALL_TIMEOUT.as_secs()
            )),
            Ok(Err(e)) => Err(call_error_message(tool_name, e)),
            Ok(Ok(result)) => Ok(result),
        }
    }

    /// The protocol revision negotiated with rp (`rp-mcp-client`'s
    /// pinned `PROTOCOL_VERSION` for a connected client).
    #[must_use]
    pub fn protocol_version(&self) -> Option<String> {
        self.client.protocol_version()
    }

    /// List all available MCP tools and return their names.
    ///
    /// # Errors
    ///
    /// Returns a message if the listing request fails (rp unreachable,
    /// transport loss) or no response arrives within `MCP_CALL_TIMEOUT`.
    pub async fn list_tools(&self) -> Result<Vec<String>, String> {
        let tools = tokio::time::timeout(MCP_CALL_TIMEOUT, self.client.list_tools())
            .await
            .map_err(|_| {
                format!(
                    "list_tools: MCP call timed out after {}s with no response (see \
                     MCP_CALL_TIMEOUT)",
                    MCP_CALL_TIMEOUT.as_secs()
                )
            })?
            .map_err(|e| format!("list_tools: {e}"))?;

        Ok(tools.into_iter().map(|t| t.name).collect())
    }
}

/// How [`McpTestClient::call_tool`] reports a failed call: the tool's own
/// message, rp-mcp-client's rendering of a safety refusal, and a
/// `<tool>:`-prefixed message for a failed request or a malformed result.
fn call_error_message(tool_name: &str, error: McpCallError) -> String {
    match error {
        McpCallError::Tool(message) => message,
        refusal @ McpCallError::SafetyStopped { .. } => refusal.to_string(),
        e @ (McpCallError::Request(_) | McpCallError::Malformed(_)) => {
            format!("{tool_name}: {e}")
        }
    }
}
