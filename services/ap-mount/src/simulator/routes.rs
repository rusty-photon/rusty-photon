//! The debug routes a mock binary mounts beside the Alpaca API.
//!
//! - `GET /debug/v1/mock-state`: the state, a [`StateView`].
//! - `PUT /debug/v1/mock-state`: a [`StatePatch`] applied; answers the new
//!   view. A body that does not parse as a patch is refused, nothing
//!   applied.
//! - `GET /debug/v1/mock-commands`: every frame received, in order, each a
//!   [`LoggedFrame`].
//! - `GET /debug/v1/mock-state-record`: whether the state record's file
//!   holds what the driver's memory holds, a [`RecordView`]. The driver
//!   writes the file on a thread of its own, after a request that changed
//!   the record may have answered, so a test reads the file once this says
//!   it is written.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use super::state::{LoggedFrame, StatePatch, StateView};
use super::Simulator;
use crate::state_record::StateRecord;

/// What `GET /debug/v1/mock-state-record` answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordView {
    /// Whether the file holds what memory holds.
    pub written: bool,
}

/// The routes, over `simulator`.
pub fn routes(simulator: Simulator) -> Router {
    Router::new()
        .route("/debug/v1/mock-state", get(view).put(apply))
        .route("/debug/v1/mock-commands", get(commands))
        .with_state(simulator)
}

async fn view(State(simulator): State<Simulator>) -> Json<StateView> {
    Json(simulator.view())
}

async fn apply(
    State(simulator): State<Simulator>,
    Json(patch): Json<StatePatch>,
) -> Json<StateView> {
    simulator.apply(&patch);
    Json(simulator.view())
}

async fn commands(State(simulator): State<Simulator>) -> Json<Vec<LoggedFrame>> {
    Json(simulator.commands())
}

/// The state record's route, over the `record` the driver holds.
pub fn state_record_routes(record: Arc<StateRecord>) -> Router {
    Router::new()
        .route("/debug/v1/mock-state-record", get(record_view))
        .with_state(record)
}

async fn record_view(State(record): State<Arc<StateRecord>>) -> Json<RecordView> {
    // No wait: the caller polls, so a stalled disk never holds a request.
    let written = record.written_within(Duration::ZERO).await;
    Json(RecordView { written })
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    use super::*;

    async fn call(router: Router, method: &str, uri: &str, body: &str) -> (StatusCode, Vec<u8>) {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::from(body.to_owned()))
            .unwrap();
        let response = router.oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        (status, bytes.to_vec())
    }

    #[tokio::test]
    async fn test_get_state_reads_the_view() {
        let (status, body) =
            call(routes(Simulator::new()), "GET", "/debug/v1/mock-state", "").await;
        assert_eq!(status, StatusCode::OK);
        let view: StateView = serde_json::from_slice(&body).unwrap();
        assert!(view.parked);
        assert_eq!(view.status, "P99000261P000039");
    }

    #[tokio::test]
    async fn test_put_state_applies_the_patch() {
        let sim = Simulator::new();
        let (status, body) = call(
            routes(sim.clone()),
            "PUT",
            "/debug/v1/mock-state",
            r#"{"mount": "tracking", "initialized": false}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let view: StateView = serde_json::from_slice(&body).unwrap();
        assert!(!view.parked);
        assert!(!view.initialized);
        assert!(!sim.view().initialized);
    }

    #[tokio::test]
    async fn test_put_state_refuses_an_unknown_field() {
        let sim = Simulator::new();
        let (status, _) = call(
            routes(sim.clone()),
            "PUT",
            "/debug/v1/mock-state",
            r#"{"parkd": true}"#,
        )
        .await;
        assert!(status.is_client_error());
        assert!(sim.view().parked);
    }

    #[tokio::test]
    async fn test_get_state_record_reads_written_once_the_file_holds_memory() {
        let dir = tempfile::tempdir().unwrap();
        let (record, _) = StateRecord::open(dir.path().join("r.json"));
        let record = Arc::new(record);
        record.set_verdict(crate::state_record::Verdict::Uninitialized);
        assert!(record.written_within(Duration::from_secs(5)).await);
        let (status, body) = call(
            state_record_routes(record),
            "GET",
            "/debug/v1/mock-state-record",
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let view: RecordView = serde_json::from_slice(&body).unwrap();
        assert_eq!(view, RecordView { written: true });
    }

    #[tokio::test]
    async fn test_get_state_record_reads_unwritten_while_the_disk_refuses_the_change() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("sub");
        std::fs::write(&blocker, "a file where a directory must be").unwrap();
        let (record, _) = StateRecord::open(blocker.join("r.json"));
        let record = Arc::new(record);
        record.set_verdict(crate::state_record::Verdict::Uninitialized);
        let (status, body) = call(
            state_record_routes(record),
            "GET",
            "/debug/v1/mock-state-record",
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let view: RecordView = serde_json::from_slice(&body).unwrap();
        assert_eq!(view, RecordView { written: false });
    }

    #[tokio::test]
    async fn test_get_commands_reads_the_log() {
        let sim = Simulator::new();
        let mut s = sim.connect().unwrap();
        tokio::io::AsyncWriteExt::write_all(&mut s, b":pS#")
            .await
            .unwrap();
        let mut buf = [0_u8; 5];
        tokio::io::AsyncReadExt::read_exact(&mut s, &mut buf)
            .await
            .unwrap();
        let (status, body) = call(routes(sim), "GET", "/debug/v1/mock-commands", "").await;
        assert_eq!(status, StatusCode::OK);
        let log: Vec<LoggedFrame> = serde_json::from_slice(&body).unwrap();
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].frame, ":pS#");
        assert_eq!(log[0].reply, "West#");
    }
}
