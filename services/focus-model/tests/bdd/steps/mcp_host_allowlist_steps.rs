//! The MCP endpoint's `Host` allowlist (`mcp_host_allowlist.feature`). The
//! steps are the shared ones in `bdd_infra::mcp_host_allowlist`; the
//! scenarios start focus-model alone, on plain HTTP with a temp config, through
//! the suite's `TlsAuthSmokeWorld` launch — no `OmniSim`, no rp.

use crate::world::FocusModelWorld;

bdd_infra::mcp_host_allowlist_steps!(FocusModelWorld);
