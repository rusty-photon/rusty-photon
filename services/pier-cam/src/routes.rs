//! HTTP routes: `GET /health`.
//!
//! The setup page is merged in beside it by the builder, and the
//! `server.auth` layer `lib.rs` wraps around the whole router guards every
//! route alike.

use axum::routing::get;
use axum::Router;

/// The service's own routes.
pub fn build_router() -> Router {
    Router::new().route("/health", get(health))
}

/// `200` while the server runs.
async fn health() -> &'static str {
    "pier-cam healthy"
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt as _;

    use super::*;

    #[tokio::test]
    async fn health_answers_200_while_the_server_runs() {
        let response = build_router()
            .oneshot(Request::get("/health").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        assert_eq!(&body[..], b"pier-cam healthy");
    }
}
