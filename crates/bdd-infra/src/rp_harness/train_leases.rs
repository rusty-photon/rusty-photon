//! `rp`'s train leases as a scenario sees them (rp.md § Train Lease).
//!
//! Another workflow's lease taken through `acquire_train_lease`, the
//! leases `list_train_leases` reports, and an operator's release by a
//! lease's handle. The steps of every suite that checks a workflow's
//! lease share these.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{json, Value};

use super::McpTestClient;

static LEASE_SEQ: AtomicU64 = AtomicU64::new(0);

/// How often a wait reads `list_train_leases` again.
const POLL: Duration = Duration::from_millis(200);

/// Take a lease on `train_id` for `holder`, as another workflow would,
/// claiming no mount, and answer its id.
///
/// # Panics
///
/// When `rp` refuses the lease.
pub async fn acquire(rp: &McpTestClient, train_id: &str, holder: &str) -> String {
    let n = LEASE_SEQ.fetch_add(1, Ordering::Relaxed);
    let lease_id = format!("bdd-lease-{}-{n}", std::process::id());
    let granted = rp
        .call_tool(
            "acquire_train_lease",
            json!({ "lease_id": lease_id, "train_ids": [train_id], "holder": holder }),
        )
        .await;
    assert!(
        granted.is_ok(),
        "rp refused the lease for {holder}: {granted:?}"
    );
    lease_id
}

/// The leases `rp` holds now, as `list_train_leases` reports them.
///
/// # Panics
///
/// When `rp` does not answer the listing.
pub async fn list(rp: &McpTestClient) -> Vec<Value> {
    let listing = rp
        .call_tool("list_train_leases", json!({}))
        .await
        .unwrap_or_else(|e| panic!("rp did not answer list_train_leases: {e}"));
    listing
        .get("leases")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// Whether `lease` is held by `holder`.
fn held_by(lease: &Value, holder: &str) -> bool {
    lease.get("holder").and_then(Value::as_str) == Some(holder)
}

/// Wait until `rp` lists a lease held by `holder`, and answer it.
///
/// # Panics
///
/// When no such lease is listed within `within`.
pub async fn await_held_by(rp: &McpTestClient, holder: &str, within: Duration) -> Value {
    let mut last = Vec::new();
    let found = tokio::time::timeout(within, async {
        loop {
            let leases = list(rp).await;
            if let Some(lease) = leases.iter().find(|lease| held_by(lease, holder)) {
                return lease.clone();
            }
            last = leases;
            tokio::time::sleep(POLL).await;
        }
    })
    .await;
    found.unwrap_or_else(|_| {
        panic!("rp lists no lease held by {holder} within {within:?}: {last:?}")
    })
}

/// Wait until `rp` lists no lease held by `holder`.
///
/// # Panics
///
/// When such a lease is still listed after `within`.
pub async fn await_none_held_by(rp: &McpTestClient, holder: &str, within: Duration) {
    let mut last = Vec::new();
    let gone = tokio::time::timeout(within, async {
        loop {
            let leases = list(rp).await;
            if !leases.iter().any(|lease| held_by(lease, holder)) {
                return;
            }
            last = leases;
            tokio::time::sleep(POLL).await;
        }
    })
    .await;
    gone.unwrap_or_else(|_| {
        panic!("rp still lists a lease held by {holder} after {within:?}: {last:?}")
    });
}

/// Release the lease `holder` holds by its handle, as an operator would.
///
/// # Panics
///
/// When `rp` lists no lease held by `holder`, or does not release it.
pub async fn release_by_handle(rp: &McpTestClient, holder: &str) {
    let lease = await_held_by(rp, holder, Duration::from_secs(10)).await;
    let handle = lease
        .get("handle")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("the lease of {holder} carries no handle: {lease}"));
    let released = rp
        .call_tool("release_train_lease", json!({ "handle": handle }))
        .await
        .unwrap_or_else(|e| panic!("rp did not release the lease of {holder}: {e}"));
    assert_eq!(released.get("released"), Some(&json!(true)), "{released}");
}
