//! TLS + HTTP Basic Auth smoke steps. The `/health` half is expanded from
//! the shared macro (the service-specific parts — config template, launch
//! — live in the `TlsAuthSmokeWorld` impl in `world.rs`); the `/mcp` half
//! below proves the same server block guards the MCP endpoint, and that
//! `tools/list` answers with neither rp nor the guider running. The smoke
//! scenarios spawn ONLY guide-darks itself, with a temp config.

use bdd_infra::rp_harness::McpTestClient;
use bdd_infra::tls_auth::TlsAuthSmokeWorld as _;
use cucumber::then;

use crate::world::GuideDarksWorld;

bdd_infra::tls_auth_smoke_steps!(GuideDarksWorld);

/// The MCP URL of the TLS-and-auth service the smoke started.
fn mcp_url(world: &mut GuideDarksWorld) -> String {
    format!("https://127.0.0.1:{}/mcp", world.tls_auth().port())
}

#[then("the MCP endpoint rejects an unauthenticated client")]
async fn mcp_rejects_unauthenticated(world: &mut GuideDarksWorld) {
    let url = mcp_url(world);
    let health = format!("https://127.0.0.1:{}/health", world.tls_auth().port());
    let pki = world.tls_auth().pki();
    // Readiness is probed with credentials on /health first, so the
    // refused discovery below is the auth layer, not the socket: the
    // credential is the only thing the MCP client lacks.
    bdd_infra::tls_auth::wait_until_ready(
        &pki.https_client(),
        &health,
        pki.username(),
        pki.password(),
    )
    .await;

    let refused = McpTestClient::connect_tls(&url, &pki.ca_path()).await;
    assert!(
        refused.is_err(),
        "an unauthenticated MCP client must be refused, but discovery succeeded"
    );
}

#[then(expr = "the MCP endpoint lists {string} and {string} for the authenticated client")]
async fn mcp_lists_tools_for_authenticated(
    world: &mut GuideDarksWorld,
    first: String,
    second: String,
) {
    let url = mcp_url(world);
    let pki = world.tls_auth().pki();
    let client =
        McpTestClient::connect_authed(&url, pki.username(), pki.password(), &pki.ca_path())
            .await
            .unwrap_or_else(|e| panic!("the authenticated MCP client was refused: {e}"));
    let tools = client
        .list_tools()
        .await
        .unwrap_or_else(|e| panic!("tools/list failed: {e}"));
    for expected in [first, second] {
        assert!(
            tools.contains(&expected),
            "tools/list lacks {expected}: {tools:?}"
        );
    }
}
