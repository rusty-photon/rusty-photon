//! The provider's client of `rp`: its built-in tools, cancellable, and
//! its image and equipment API.
//!
//! Built on the standard `rp-mcp-client` crate, with CA-pinned TLS and
//! the observatory credential over verified HTTPS only. Every tool call is
//! cancellable by the tool request's token: a cancelled call sends
//! `notifications/cancelled` to `rp` for the in-flight request, so an
//! exposure in progress is aborted rather than finished into the void.
//! Cleanup after a cancellation runs through [`McpClient::uncancellable`],
//! the same connection under a token nothing fires.
//!
//! The reads of `rp`'s HTTP API (`GET /api/equipment`,
//! `GET /api/documents/{id}`, `GET /api/images/{id}/pixels`) go to the
//! server the MCP endpoint is on, under the same credential policy.
//!
//! A build's client carries its train lease
//! (docs/services/guide-darks.md § The train lease) on every call that
//! acts on the train. A call `rp` refuses because the lease is no longer
//! held is sent again under a fresh lease of the build's own; under its
//! caller's lease the refusal ends the build
//! ([`GuideDarksError::CallersLeaseEnded`]). The closing `open_cover` is
//! sent again without the lease once it has ended. After an operator's
//! release the build puts nothing back, and only its securing calls, the
//! cover closed and the panel off, still go.

use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::header::{HeaderValue, AUTHORIZATION};
use rmcp::model::CallToolRequestParams;
use rp_mcp_client::lease::{Call, Carry, Met, RunLease, RENEW_EVERY};
use rp_mcp_client::{ProxyCallError, RpMcpClient, SAFETY_UNSAFE_CODE};
use serde::Deserialize;
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use crate::config::Config;
use crate::error::{GuideDarksError, Result};
use crate::master::{DarkFrame, Recorded};
use crate::workflow::{CameraInfo, CaptureSettings, DarksRig, TrainInfo};

/// The reason sent to `rp` with `notifications/cancelled`, and carried
/// by [`GuideDarksError::Cancelled`].
pub const CANCEL_REASON: &str = "the caller cancelled the build of the guide darks";

/// The deadline of a read of `rp`'s HTTP API. A frame's pixels are a few
/// megabytes, so a read that takes longer than this has stalled.
const READ_TIMEOUT: Duration = Duration::from_secs(60);

/// What a call of `tool` does on the train, for the build's lease: `None`
/// for a tool that acts on nothing, which carries no lease.
fn call_kind(tool: &str) -> Option<Call> {
    match tool {
        "capture" => Some(Call::Acting),
        "close_cover" | "calibrator_off" => Some(Call::Securing),
        "open_cover" => Some(Call::PutBack),
        _ => None,
    }
}

/// How often one call meets the end of the build's own lease before it
/// is answered as a failure.
const MAX_TAKES: usize = 3;

/// A connection to `rp` bound to one cancellation token, carrying the
/// build's train lease when it has one.
pub struct McpClient {
    inner: Arc<RpMcpClient>,
    http: reqwest::Client,
    base_url: String,
    authorization: Option<HeaderValue>,
    cancel: CancellationToken,
    lease: Option<Arc<RunLease>>,
}

/// Result from the `get_cover_state` tool.
#[derive(Debug, Clone, Deserialize)]
struct CoverStateResult {
    cover_state: String,
}

/// Result from the `capture` tool.
#[derive(Debug, Clone, Deserialize)]
struct CaptureResult {
    document_id: String,
}

/// `GET /api/equipment`, as far as the provider reads it.
#[derive(Debug, Clone, Deserialize)]
struct Equipment {
    #[serde(default)]
    cameras: Vec<EquipmentEntry>,
}

#[derive(Debug, Clone, Deserialize)]
struct EquipmentEntry {
    id: String,
    #[serde(default)]
    unique_id: Option<String>,
}

impl McpClient {
    /// Connect to `rp` at the configured `mcp_server_url`, presenting
    /// `service_auth` only over verified HTTPS. Calls made through the
    /// returned client are cancelled when `cancel` fires.
    ///
    /// # Errors
    ///
    /// Returns [`GuideDarksError::Rp`] if the connection fails: the HTTP
    /// client cannot be built (bad CA path or PEM), the Authorization
    /// header cannot be constructed, or the MCP `server/discover`
    /// bootstrap fails.
    pub async fn connect(config: &Config, cancel: CancellationToken) -> Result<Self> {
        let url = &config.mcp_server_url;
        debug!(%url, "connecting to rp");
        let unreachable = |e: &dyn std::fmt::Display| {
            GuideDarksError::Rp(format!("rp at {url} is unreachable: {e}"))
        };
        let inner = RpMcpClient::connect(url, config.rp_auth(), config.ca())
            .await
            .map_err(|e| unreachable(&e))?;
        let http = rusty_photon_tls::client::build_reqwest_client(config.ca())
            .map_err(|e| unreachable(&e))?;
        let base_url = config.rp_base_url().to_owned();
        let authorization =
            rp_mcp_client::basic_authorization(&base_url, config.rp_auth(), config.ca())
                .map_err(|e| unreachable(&e))?;
        Ok(Self {
            inner: Arc::new(inner),
            http,
            base_url,
            authorization,
            cancel,
            lease: None,
        })
    }

    /// The same connection under a token that never fires, for the
    /// cleanup a cancellation must not reach, carrying the same lease.
    #[must_use]
    pub fn uncancellable(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            http: self.http.clone(),
            base_url: self.base_url.clone(),
            authorization: self.authorization.clone(),
            cancel: CancellationToken::new(),
            lease: self.lease.clone(),
        }
    }

    /// The same client, its calls on the train made under `lease`.
    #[must_use]
    pub fn with_lease(mut self, lease: Arc<RunLease>) -> Self {
        self.lease = Some(lease);
        self
    }

    /// Take the build's own lease, before its checks.
    ///
    /// # Errors
    ///
    /// `rp`'s refusal, which names the lease that holds a device of the
    /// train, or a failure to reach `rp`.
    pub async fn acquire_lease(&self) -> Result<()> {
        let Some(lease) = self.lease.as_deref().filter(|lease| lease.is_own()) else {
            return Ok(());
        };
        let granted: Result<Value> = self.send("acquire_train_lease", lease.acquire_args()).await;
        if granted.is_err() {
            lease.end();
        }
        granted.map(|_| ())
    }

    /// Start the idle window of the lease the build works under again,
    /// while one is held. A renewal `rp` refuses is left to the next call.
    pub async fn renew_lease(&self) {
        let Some(args) = self.lease.as_deref().and_then(RunLease::renew_args) else {
            return;
        };
        if let Err(e) = self.send::<Value>("renew_train_lease", args).await {
            debug!(error = %e, "a renewal of the train lease failed");
        }
    }

    /// Renew the lease every [`RENEW_EVERY`], for as long as the future
    /// is polled: it never ends.
    pub async fn keep_lease_renewed(&self) -> Infallible {
        loop {
            tokio::time::sleep(RENEW_EVERY).await;
            self.renew_lease().await;
        }
    }

    /// Release the build's own lease, the id last sent, whether or not
    /// `rp` holds it. A release that fails is logged: the lease ends one
    /// idle window after the build's last call.
    pub async fn release_lease(&self) {
        let Some(args) = self.lease.as_deref().and_then(RunLease::release_args) else {
            return;
        };
        if let Err(e) = self.send::<Value>("release_train_lease", args).await {
            warn!(error = %e, "could not release the train lease; it ends one idle window after the build's last call");
        }
    }

    /// Call an `rp` tool under the build's lease when the tool acts on the
    /// train (see the module docs), apply the result convention,
    /// deserialize.
    async fn call<T: serde::de::DeserializeOwned>(
        &self,
        tool: &str,
        arguments: Value,
    ) -> Result<T> {
        let (Some(lease), Some(call)) = (self.lease.as_deref(), call_kind(tool)) else {
            return self.send(tool, arguments).await;
        };
        for _ in 0..MAX_TAKES {
            let id = match lease.carry(call) {
                Carry::Under(id) => id,
                Carry::Bare => return self.send(tool, arguments).await,
                Carry::Withheld(refusal) => {
                    return Err(GuideDarksError::Rp(format!(
                        "{tool}: not sent, the operator who released the train lease holds the devices now: {refusal}"
                    )));
                }
            };
            let mut carried = arguments.clone();
            if let Some(map) = carried.as_object_mut() {
                map.insert("lease_id".to_owned(), Value::String(id.clone()));
            }
            let answer = self.send(tool, carried).await;
            let Err(GuideDarksError::Rp(message)) = &answer else {
                return answer;
            };
            match lease.meet(message, &id, call) {
                Met::Answer => return answer,
                Met::Ended if lease.is_own() => return answer,
                Met::Ended => return Err(GuideDarksError::CallersLeaseEnded(message.clone())),
                Met::Bare => {
                    debug!(
                        tool,
                        "the train lease is no longer held; putting back without it"
                    );
                    return self.send(tool, arguments).await;
                }
                Met::TakeAgain => {
                    debug!(tool, %message, "the build's train lease ended; taking it again");
                    let granted: Result<Value> = self
                        .send("acquire_train_lease", lease.fresh_acquire())
                        .await;
                    if let Err(refused) = granted {
                        lease.end();
                        return Err(refused);
                    }
                }
            }
        }
        Err(GuideDarksError::Rp(format!(
            "{tool}: the train lease ended under the call {MAX_TAKES} times running"
        )))
    }

    /// Call an `rp` tool as given, apply the result convention,
    /// deserialize.
    async fn send<T: serde::de::DeserializeOwned>(
        &self,
        tool: &str,
        arguments: Value,
    ) -> Result<T> {
        debug!(tool = %tool, "calling rp tool");
        let mut params = CallToolRequestParams::new(tool.to_owned());
        let args = arguments.as_object().cloned().unwrap_or_default();
        if !args.is_empty() {
            params.arguments = Some(args);
        }
        // A call made once the caller has cancelled is not sent:
        // `call_tool_forwarding` queues the request before it races the
        // cancellation, so rp would start it before it heard of it.
        if self.cancel.is_cancelled() {
            return Err(GuideDarksError::Cancelled(CANCEL_REASON.to_owned()));
        }
        let cancel = self.cancel.clone();
        let cancelled = async move {
            cancel.cancelled().await;
            CANCEL_REASON.to_owned()
        };
        let result = match self
            .inner
            .call_tool_forwarding(params, None, cancelled)
            .await
        {
            Ok(result) => result,
            Err(ProxyCallError::Cancelled) => {
                return Err(GuideDarksError::Cancelled(CANCEL_REASON.to_owned()));
            }
            Err(ProxyCallError::Protocol(data)) if data.code.0 == SAFETY_UNSAFE_CODE => {
                return Err(GuideDarksError::SafetyRefused(format!(
                    "{tool}: {}",
                    data.message
                )));
            }
            Err(e) => return Err(GuideDarksError::Rp(format!("{tool}: {e}"))),
        };
        let value = rp_mcp_client::tool_result_value(&result)
            .map_err(|e| GuideDarksError::Rp(format!("{tool}: {e}")))?;
        serde_json::from_value(value)
            .map_err(|e| GuideDarksError::Rp(format!("{tool}: failed to parse result: {e}")))
    }

    /// `GET path` on `rp`'s server, answered with success.
    async fn get(&self, path: &str) -> Result<reqwest::Response> {
        let url = format!("{}{path}", self.base_url);
        debug!(%url, "reading rp");
        let mut request = self.http.get(&url).timeout(READ_TIMEOUT);
        if let Some(header) = &self.authorization {
            request = request.header(AUTHORIZATION, header.clone());
        }
        let response = request.send().await.map_err(|e| {
            GuideDarksError::Rp(format!("rp at {} is unreachable: {e}", self.base_url))
        })?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let body = response.text().await.unwrap_or_default();
        Err(GuideDarksError::Rp(format!(
            "rp answered GET {path} with {status}: {body}"
        )))
    }

    async fn get_json<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T> {
        self.get(path)
            .await?
            .json()
            .await
            .map_err(|e| GuideDarksError::Rp(format!("rp's answer to GET {path}: {e}")))
    }
}

/// The `capture` arguments of one dark: through the train's camera, at
/// the settings, filed as a dark.
fn capture_arguments(train_id: &str, exposure: Duration, settings: CaptureSettings) -> Value {
    let mut args = serde_json::json!({
        "train_id": train_id,
        "duration": humantime::format_duration(exposure).to_string(),
        "binning": format!("{0}x{0}", settings.binning),
        "frame_type": "Dark",
    });
    if let Some(map) = args.as_object_mut() {
        if let Some(gain) = settings.gain {
            map.insert("gain".to_owned(), Value::from(gain));
        }
        if let Some(offset) = settings.offset {
            map.insert("offset".to_owned(), Value::from(offset));
        }
    }
    args
}

#[async_trait]
impl DarksRig for McpClient {
    async fn get_train_info(&self, train_id: &str) -> Result<TrainInfo> {
        self.call(
            "get_train_info",
            serde_json::json!({ "train_id": train_id }),
        )
        .await
    }

    async fn get_camera_info(&self, camera_id: &str) -> Result<CameraInfo> {
        self.call(
            "get_camera_info",
            serde_json::json!({ "camera_id": camera_id }),
        )
        .await
    }

    async fn camera_unique_id(&self, camera_id: &str) -> Result<Option<String>> {
        let equipment: Equipment = self.get_json("/api/equipment").await?;
        equipment
            .cameras
            .into_iter()
            .find(|camera| camera.id == camera_id)
            .map(|camera| camera.unique_id)
            .ok_or_else(|| {
                GuideDarksError::Rp(format!("rp's equipment lists no camera '{camera_id}'"))
            })
    }

    async fn get_cover_state(&self, train_id: &str) -> Result<String> {
        let result: CoverStateResult = self
            .call(
                "get_cover_state",
                serde_json::json!({ "train_id": train_id }),
            )
            .await?;
        Ok(result.cover_state)
    }

    async fn close_cover(&self, train_id: &str) -> Result<()> {
        let _: Value = self
            .call("close_cover", serde_json::json!({ "train_id": train_id }))
            .await?;
        Ok(())
    }

    async fn calibrator_off(&self, train_id: &str) -> Result<()> {
        let _: Value = self
            .call(
                "calibrator_off",
                serde_json::json!({ "train_id": train_id }),
            )
            .await?;
        Ok(())
    }

    async fn open_cover(&self, train_id: &str) -> Result<()> {
        let _: Value = self
            .call("open_cover", serde_json::json!({ "train_id": train_id }))
            .await?;
        Ok(())
    }

    async fn capture_dark(
        &self,
        train_id: &str,
        exposure: Duration,
        settings: CaptureSettings,
    ) -> Result<String> {
        let result: CaptureResult = self
            .call("capture", capture_arguments(train_id, exposure, settings))
            .await?;
        Ok(result.document_id)
    }

    async fn read_dark(&self, document_id: &str) -> Result<DarkFrame> {
        let recorded: Recorded = self
            .get_json(&format!("/api/documents/{document_id}"))
            .await?;
        let path = format!("/api/images/{document_id}/pixels");
        let body = self
            .get(&path)
            .await?
            .bytes()
            .await
            .map_err(|e| GuideDarksError::Rp(format!("rp's answer to GET {path}: {e}")))?;
        let pixels = rp_guiding::imagebytes::decode(&body)
            .map_err(|e| GuideDarksError::Rp(format!("rp's answer to GET {path}: {e}")))?;
        Ok(DarkFrame {
            document_id: document_id.to_owned(),
            pixels,
            recorded,
        })
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// An MCP server, the provider's own, that counts the requests it is
    /// sent; and a config naming it as rp.
    async fn counting_server() -> (Config, Arc<AtomicUsize>) {
        let requests = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&requests);
        let config = crate::config::parse_config(
            r#"{ "mcp_server_url": "http://127.0.0.1:1/mcp", "guider": { "url": "http://127.0.0.1:1" } }"#,
            "test",
        )
        .unwrap();
        let router = crate::routes::build_router(
            crate::tools::DarksHandler::new(Arc::new(config)),
            Vec::new(),
        )
        .layer(axum::middleware::from_fn(
            move |request: axum::extract::Request, next: axum::middleware::Next| {
                counted.fetch_add(1, Ordering::SeqCst);
                next.run(request)
            },
        ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let config = crate::config::parse_config(
            &format!(
                r#"{{ "mcp_server_url": "http://{addr}/mcp", "guider": {{ "url": "http://127.0.0.1:1" }} }}"#
            ),
            "test",
        )
        .unwrap();
        (config, requests)
    }

    #[tokio::test]
    async fn the_cleanup_client_calls_after_the_caller_cancelled() {
        let (config, requests) = counting_server().await;
        let cancel = CancellationToken::new();
        let client = McpClient::connect(&config, cancel.clone()).await.unwrap();
        let cleanup = client.uncancellable();
        let before = requests.load(Ordering::SeqCst);
        cancel.cancel();
        // The provider serves no open_cover, so the call fails, after it
        // reached the server.
        let err = cleanup.open_cover("guide").await.unwrap_err();
        assert!(matches!(err, GuideDarksError::Rp(_)), "{err:?}");
        assert!(
            requests.load(Ordering::SeqCst) > before,
            "the cleanup call was not sent"
        );
    }

    #[test]
    fn a_dark_is_captured_at_the_binning_and_filed_as_a_dark() {
        let args = capture_arguments(
            "guide",
            Duration::from_millis(1500),
            CaptureSettings {
                binning: 2,
                gain: None,
                offset: None,
            },
        );
        assert_eq!(
            args,
            serde_json::json!({
                "train_id": "guide",
                "duration": "1s 500ms",
                "binning": "2x2",
                "frame_type": "Dark",
            })
        );
    }

    #[test]
    fn a_dark_names_the_gain_and_the_offset_the_guider_sets() {
        let args = capture_arguments(
            "guide",
            Duration::from_secs(2),
            CaptureSettings {
                binning: 1,
                gain: Some(30),
                offset: Some(10),
            },
        );
        assert_eq!(args["gain"], 30);
        assert_eq!(args["offset"], 10);
    }
}
