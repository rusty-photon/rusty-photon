#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
//! A driver service's restart, from the client's side
//! (docs/crates/rusty-photon-service-lifecycle.md § Restart on request).
//!
//! The service a device's Alpaca URL names, the request, and the wait for
//! the service's next process. The caller brings the HTTP client, with the
//! service's credential and the CA it trusts.

use std::time::Duration;

use reqwest::StatusCode;
use serde::Deserialize;

/// The path a driver service takes a restart request on.
const RESTART_PATH: &str = "/service/v1/restart";

/// The path that names the process serving a driver service.
const INSTANCE_PATH: &str = "/service/v1/instance";

/// How often [`await_restart`]'s callers ask which process answers.
pub const RESTART_POLL: Duration = Duration::from_millis(500);

/// How long [`await_restart`]'s callers wait for the service's next
/// process.
///
/// It covers the service manager's restart delay (up to 10 s), the old
/// process's close deadline (10 s), and the new process's start, a serial
/// driver's eager handshake included.
pub const RESTART_DEADLINE: Duration = Duration::from_secs(60);

/// How long the service may take to answer the restart request. It answers
/// before it stops, so one that holds the connection longer is wedged.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// How long one read of the serving process may take, so a stalled
/// connection to a process on its way out costs one poll, not the wait.
const INSTANCE_READ_TIMEOUT: Duration = Duration::from_secs(2);

/// What a driver service's restart routes answer with.
#[derive(Debug, Deserialize)]
struct Instance {
    instance: String,
}

/// How a restart ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Restarted {
    /// Another process answers.
    Restarted,
    /// No other process answered before the deadline.
    TimedOut,
}

impl Restarted {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Restarted => "restarted",
            Self::TimedOut => "timed_out",
        }
    }
}

/// Why a restart request came to nothing. Each message names the service.
#[derive(Debug, thiserror::Error)]
pub enum RestartError {
    #[error("the service at {service} did not answer the restart request: {source}")]
    NoAnswer {
        service: String,
        source: reqwest::Error,
    },
    /// The service has no restart route.
    #[error("the service at {service} takes no restart requests (it answers {status})")]
    Unsupported { service: String, status: StatusCode },
    #[error("the service at {service} refused the restart request: {status} {body}")]
    Refused {
        service: String,
        status: StatusCode,
        body: String,
    },
    #[error(
        "the service at {service} took the restart request, but its answer does not read: {source}"
    )]
    Unreadable {
        service: String,
        source: reqwest::Error,
    },
}

/// The service that serves a device: the scheme, host and port of its
/// `alpaca_url`.
///
/// # Errors
///
/// A message naming the URL when it does not parse or names no host.
pub fn service_of(alpaca_url: &str) -> Result<String, String> {
    let url = reqwest::Url::parse(alpaca_url)
        .map_err(|e| format!("alpaca_url {alpaca_url:?} does not parse: {e}"))?;
    let origin = url.origin();
    if !origin.is_tuple() {
        return Err(format!("alpaca_url {alpaca_url:?} names no host"));
    }
    Ok(origin.ascii_serialization())
}

/// Ask `service` to restart, returning the id of the process that
/// restarts.
///
/// # Errors
///
/// [`RestartError`], when the service does not answer within 10 s, takes no
/// restart requests, or refuses this one.
pub async fn request_restart(
    client: &reqwest::Client,
    service: &str,
) -> Result<String, RestartError> {
    request_within(client, service, REQUEST_TIMEOUT).await
}

/// [`request_restart`], its answer given `timeout`.
async fn request_within(
    client: &reqwest::Client,
    service: &str,
    timeout: Duration,
) -> Result<String, RestartError> {
    let response = client
        .post(format!("{service}{RESTART_PATH}"))
        .json(&serde_json::json!({}))
        .timeout(timeout)
        .send()
        .await
        .map_err(|source| RestartError::NoAnswer {
            service: service.to_owned(),
            source,
        })?;
    let status = response.status();
    if status == StatusCode::NOT_FOUND || status == StatusCode::METHOD_NOT_ALLOWED {
        return Err(RestartError::Unsupported {
            service: service.to_owned(),
            status,
        });
    }
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(RestartError::Refused {
            service: service.to_owned(),
            status,
            body,
        });
    }
    let instance =
        response
            .json::<Instance>()
            .await
            .map_err(|source| RestartError::Unreadable {
                service: service.to_owned(),
                source,
            })?;
    Ok(instance.instance)
}

/// Wait for a process other than `old` to answer for `service`, asking
/// every `poll`, for at most `deadline`. A read that fails, as it does
/// while no process listens, counts as no answer.
pub async fn await_restart(
    client: &reqwest::Client,
    service: &str,
    old: &str,
    poll: Duration,
    deadline: Duration,
) -> Restarted {
    let url = format!("{service}{INSTANCE_PATH}");
    let wait = async {
        loop {
            tokio::time::sleep(poll).await;
            let answer = client
                .get(&url)
                .timeout(INSTANCE_READ_TIMEOUT)
                .send()
                .await
                .ok()
                .filter(|response| response.status().is_success());
            let Some(response) = answer else { continue };
            if let Ok(instance) = response.json::<Instance>().await {
                if instance.instance != old {
                    return;
                }
            }
        }
    };
    match tokio::time::timeout(deadline, wait).await {
        Ok(()) => Restarted::Restarted,
        Err(_) => Restarted::TimedOut,
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    /// Serve `app` on an ephemeral loopback port, at the address returned.
    async fn spawn_stub(app: axum::Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn a_service_that_does_not_answer_is_reported() {
        let client = reqwest::Client::new();
        let err = request_restart(&client, "http://127.0.0.1:1")
            .await
            .unwrap_err();
        assert!(matches!(err, RestartError::NoAnswer { .. }), "{err}");
        assert!(err.to_string().contains("http://127.0.0.1:1"), "{err}");
    }

    #[test]
    fn a_service_is_the_scheme_host_and_port_of_its_url() {
        assert_eq!(
            service_of("https://pier1.example:11112/").unwrap(),
            "https://pier1.example:11112"
        );
        assert_eq!(
            service_of("http://127.0.0.1:11121").unwrap(),
            service_of("http://127.0.0.1:11121/api").unwrap()
        );
        assert!(service_of("not a url").is_err());
        assert!(service_of("file:///tmp/x").is_err());
    }

    /// A stub driver service that answers a restart request with
    /// `restart_status`, and whose `GET /service/v1/instance` names `old`
    /// until `flip_after` reads have been served, then `new` (never, for
    /// `None`).
    async fn restart_stub(
        restart_status: axum::http::StatusCode,
        flip_after: Option<usize>,
    ) -> String {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        use axum::routing::{get, post};
        use axum::{Json, Router};

        let reads = Arc::new(AtomicUsize::new(0));
        let app = Router::new()
            .route(
                RESTART_PATH,
                post(move || async move {
                    (
                        restart_status,
                        Json(serde_json::json!({ "instance": "old" })),
                    )
                }),
            )
            .route(
                INSTANCE_PATH,
                get(move || {
                    let reads = Arc::clone(&reads);
                    async move {
                        let served = reads.fetch_add(1, Ordering::SeqCst);
                        let flipped = flip_after.is_some_and(|after| served >= after);
                        Json(serde_json::json!({ "instance": if flipped { "new" } else { "old" } }))
                    }
                }),
            );
        spawn_stub(app).await
    }

    /// A wedged service: it takes the connection and never answers. The
    /// outer bound ends the test when the request has none of its own.
    #[tokio::test]
    async fn a_service_that_takes_the_request_and_never_answers_is_given_up_on() {
        let app = axum::Router::new().route(
            RESTART_PATH,
            axum::routing::post(std::future::pending::<&'static str>),
        );
        let stub = spawn_stub(app).await;
        let client = reqwest::Client::new();
        let request = request_within(&client, &stub, Duration::from_millis(100));
        let err = tokio::time::timeout(Duration::from_secs(10), request)
            .await
            .expect("the request is bounded")
            .unwrap_err();
        assert!(matches!(err, RestartError::NoAnswer { .. }), "{err}");
    }

    #[tokio::test]
    async fn a_restart_request_returns_the_process_that_restarts() {
        let stub = restart_stub(axum::http::StatusCode::ACCEPTED, None).await;
        let client = reqwest::Client::new();
        assert_eq!(request_restart(&client, &stub).await.unwrap(), "old");
    }

    #[tokio::test]
    async fn a_service_without_the_restart_route_is_reported() {
        let stub = spawn_stub(axum::Router::new()).await;
        let client = reqwest::Client::new();
        let err = request_restart(&client, &stub).await.unwrap_err();
        assert!(matches!(err, RestartError::Unsupported { .. }), "{err}");
        assert!(
            err.to_string().contains("takes no restart requests"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn a_refused_restart_request_is_reported_with_its_status() {
        let stub = restart_stub(axum::http::StatusCode::UNAUTHORIZED, None).await;
        let client = reqwest::Client::new();
        let err = request_restart(&client, &stub).await.unwrap_err();
        assert!(err.to_string().contains("401"), "{err}");
    }

    #[tokio::test]
    async fn the_wait_ends_when_another_process_answers() {
        let stub = restart_stub(axum::http::StatusCode::ACCEPTED, Some(2)).await;
        let client = reqwest::Client::new();
        let restarted = await_restart(
            &client,
            &stub,
            "old",
            Duration::from_millis(10),
            Duration::from_secs(10),
        )
        .await;
        assert_eq!(restarted, Restarted::Restarted);
    }

    #[tokio::test]
    async fn the_wait_times_out_while_the_old_process_answers() {
        let stub = restart_stub(axum::http::StatusCode::ACCEPTED, None).await;
        let client = reqwest::Client::new();
        let restarted = await_restart(
            &client,
            &stub,
            "old",
            Duration::from_millis(10),
            Duration::from_millis(200),
        )
        .await;
        assert_eq!(restarted, Restarted::TimedOut);
        assert_eq!(restarted.as_str(), "timed_out");
    }
}
