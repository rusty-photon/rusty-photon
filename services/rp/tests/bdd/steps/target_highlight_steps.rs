//! Step definitions for `target_highlight.feature`: the sidecar as it
//! settles once a frame's solve ends (rp.md § The target's highlight).

use std::time::Duration;

use cucumber::then;
use serde_json::Value;

use crate::steps::document_http_api_steps::fetch_document;
use crate::steps::event_steps::json_values_match;
use crate::world::RpWorld;

/// How long a value written after the last event may take to appear.
const SETTLES_WITHIN: Duration = Duration::from_secs(30);

/// A value no event announces: the document is read until it is there.
#[then(regex = r#"^the captured document at "([^"]+)" becomes the JSON (.+)$"#)]
async fn captured_document_becomes(world: &mut RpWorld, pointer: String, expected: String) {
    let expected: Value = serde_json::from_str(&expected).expect("the expected value must be JSON");
    let document_id = world
        .last_document_id
        .clone()
        .expect("no captured document_id recorded — did the capture call succeed?");
    let deadline = tokio::time::Instant::now() + SETTLES_WITHIN;
    loop {
        fetch_document(world, &document_id).await;
        let body = world.last_document_response_body.as_ref();
        if body
            .and_then(|body| body.pointer(&pointer))
            .is_some_and(|actual| json_values_match(actual, &expected))
        {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "{pointer} did not become {expected} within {SETTLES_WITHIN:?}: {body:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
