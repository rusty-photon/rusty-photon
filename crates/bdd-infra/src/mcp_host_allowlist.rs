//! The shared steps behind a tool provider's `mcp_host_allowlist.feature`.
//!
//! A provider's `/mcp` answers `403 Forbidden` to a request whose `Host`
//! header names an authority the provider is not reachable as, and serves
//! the authorities its allowlist holds — loopback, the machine's hostname,
//! its LAN addresses and the authority of `server.advertised_url`. The
//! scenarios start the provider alone, on plain HTTP on an ephemeral port
//! bound to all interfaces, and probe its loopback listener with an
//! explicit `Host` header, which is exactly what `rp` sends when it dials
//! the provider by another name. The probe is one session-less 2026-07-28
//! `tools/list`, which a provider answers with no `rp` running.
//!
//! The launch goes through the suite's
//! [`TlsAuthSmokeWorld`](crate::tls_auth::TlsAuthSmokeWorld) impl, which
//! every provider suite already has: its base config with a plain `server`
//! block in place of the TLS one, and
//! [`TlsAuthState::every_interface`](crate::tls_auth::TlsAuthState::every_interface)
//! set, since a bind to every interface is what the scenarios are about
//! (docs/skills/testing.md §5.17).

use serde_json::Value;

/// The protocol revision the probe speaks, the one `rp` and the providers
/// serve natively.
pub const PROTOCOL_2026_07_28: &str = "2026-07-28";

/// Per-scenario state; embed one (via `#[derive(Default)]`) in the suite's
/// `World`.
#[derive(Debug, Default)]
pub struct McpHostAllowlistState {
    /// The status the last probe was answered with.
    pub status: Option<u16>,
}

/// Contract the [`mcp_host_allowlist_steps!`](crate::mcp_host_allowlist_steps)
/// macro programs against, on top of the suite's
/// [`TlsAuthSmokeWorld`](crate::tls_auth::TlsAuthSmokeWorld) launch.
pub trait McpHostAllowlistWorld: crate::tls_auth::TlsAuthSmokeWorld {
    /// Mutable access to the embedded [`McpHostAllowlistState`].
    fn mcp_host_allowlist(&mut self) -> &mut McpHostAllowlistState;
}

/// A plain-HTTP `server` block bound to all interfaces on an ephemeral
/// port, advertising `advertised_url` when one is given.
#[must_use]
pub fn wildcard_server(advertised_url: Option<&str>) -> Value {
    let mut server = serde_json::Map::new();
    server.insert("port".to_owned(), Value::from(0));
    server.insert("bind_address".to_owned(), Value::from("0.0.0.0"));
    if let Some(url) = advertised_url {
        server.insert("advertised_url".to_owned(), Value::from(url));
    }
    Value::Object(server)
}

/// Wait until the provider listening at `loopback:port` answers `/health`
/// with 200, unauthenticated.
///
/// The scenarios start it on plain HTTP with no `server.auth`. `loopback`
/// is the one its bind answers on,
/// [`TlsAuthState::loopback`](crate::tls_auth::TlsAuthState::loopback):
/// `[::1]` for these scenarios' bind to every interface, where no IPv4
/// listener sharing its port can answer (docs/skills/testing.md §5.17).
///
/// # Panics
///
/// Panics as [`wait_until_ready`](crate::tls_auth::wait_until_ready) does
/// when no attempt is answered 200 in time.
pub async fn wait_until_live(loopback: &str, port: u16) {
    let health = format!("http://{loopback}:{port}/health");
    crate::tls_auth::wait_until_ready(&reqwest::Client::new(), &health, "", "").await;
}

/// POST one session-less 2026-07-28 `tools/list` to the provider listening
/// at `loopback:port`, as [`wait_until_live`] dials it, with `host` as the
/// `Host` header, and return the status it was answered with.
///
/// # Panics
///
/// Panics if the request cannot be sent.
pub async fn post_tools_list_with_host(loopback: &str, port: u16, host: &str) -> u16 {
    let response = reqwest::Client::new()
        .post(format!("http://{loopback}:{port}/mcp"))
        .header("accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", PROTOCOL_2026_07_28)
        .header("Mcp-Method", "tools/list")
        .header(reqwest::header::HOST, host)
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/list",
            "params": {
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": PROTOCOL_2026_07_28,
                    "io.modelcontextprotocol/clientCapabilities": {},
                    "io.modelcontextprotocol/clientInfo": {
                        "name": "provider-bdd-probe", "version": "0"
                    },
                }
            },
        }))
        .send()
        .await
        .expect("POST /mcp request failed");
    response.status().as_u16()
}

/// Expand the Given/When/Then steps of a provider's
/// `mcp_host_allowlist.feature` for `$world`, which implements
/// [`McpHostAllowlistWorld`]:
///
/// ```gherkin
/// Given the provider is started on plain HTTP bound to all interfaces
/// Given the provider is started on plain HTTP bound to all interfaces advertising "<url>"
/// When an MCP request is sent to the provider with the Host header "<host>"
/// Then the provider's MCP response status is <status>
/// ```
///
/// The start steps wait until `/health` answers 200 before the scenario
/// goes on, so the status a probe records comes from a live listener.
#[macro_export]
macro_rules! mcp_host_allowlist_steps {
    ($world:ident) => {
        #[::cucumber::given("the provider is started on plain HTTP bound to all interfaces")]
        async fn mcp_host_allowlist_start(world: &mut $world) {
            use $crate::tls_auth::TlsAuthSmokeWorld as _;
            let mut config = world.base_test_config();
            config["server"] = $crate::mcp_host_allowlist::wildcard_server(None);
            world.tls_auth().every_interface = true;
            world.start_with_tls_auth(config).await;
            let (loopback, port) = (world.tls_auth().loopback(), world.tls_auth().port());
            $crate::mcp_host_allowlist::wait_until_live(loopback, port).await;
        }

        #[::cucumber::given(
            expr = "the provider is started on plain HTTP bound to all interfaces advertising {string}"
        )]
        async fn mcp_host_allowlist_start_advertising(world: &mut $world, url: String) {
            use $crate::tls_auth::TlsAuthSmokeWorld as _;
            let mut config = world.base_test_config();
            config["server"] = $crate::mcp_host_allowlist::wildcard_server(Some(&url));
            world.tls_auth().every_interface = true;
            world.start_with_tls_auth(config).await;
            let (loopback, port) = (world.tls_auth().loopback(), world.tls_auth().port());
            $crate::mcp_host_allowlist::wait_until_live(loopback, port).await;
        }

        #[::cucumber::when(expr = "an MCP request is sent to the provider with the Host header {string}")]
        async fn mcp_host_allowlist_probe(world: &mut $world, host: String) {
            use $crate::mcp_host_allowlist::McpHostAllowlistWorld as _;
            use $crate::tls_auth::TlsAuthSmokeWorld as _;
            let (loopback, port) = (world.tls_auth().loopback(), world.tls_auth().port());
            let status =
                $crate::mcp_host_allowlist::post_tools_list_with_host(loopback, port, &host).await;
            world.mcp_host_allowlist().status = Some(status);
        }

        #[::cucumber::then(expr = "the provider's MCP response status is {int}")]
        fn mcp_host_allowlist_status(world: &mut $world, expected: u16) {
            use $crate::mcp_host_allowlist::McpHostAllowlistWorld as _;
            assert_eq!(
                world.mcp_host_allowlist().status,
                Some(expected),
                "the provider answered the probe with an unexpected status"
            );
        }
    };
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_wildcard_server_without_an_advertised_url_carries_none() {
        let server = wildcard_server(None);
        assert_eq!(server["port"], 0);
        assert_eq!(server["bind_address"], "0.0.0.0");
        assert!(server.get("advertised_url").is_none(), "{server}");
    }

    #[test]
    fn a_wildcard_server_carries_the_advertised_url_it_is_given() {
        let server = wildcard_server(Some("https://provider.rig.example.org:11170"));
        assert_eq!(
            server["advertised_url"],
            "https://provider.rig.example.org:11170"
        );
    }
}
