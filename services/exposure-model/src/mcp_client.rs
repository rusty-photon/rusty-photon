//! The provider's client of `rp`: its built-in tools, cancellable, and
//! its image API.
//!
//! Built on the standard `rp-mcp-client` crate, with CA-pinned TLS and
//! the observatory credential over verified HTTPS only. Every tool call is
//! cancellable by the tool request's token: a cancelled call sends
//! `notifications/cancelled` to `rp` for the in-flight request, so an
//! exposure in progress is aborted rather than finished into the void.
//! Cleanup after a cancellation runs through [`McpClient::uncancellable`],
//! the same connection under a token nothing fires. A frame's pixels are
//! read from the server the MCP endpoint is on, under the same credential
//! policy.
//!
//! A run's client carries its train lease
//! (docs/services/exposure-model.md § The train lease) on every call that
//! acts on the train. A call `rp` refuses because the lease is no longer
//! held is sent again under a fresh lease of the run's own; under its
//! caller's lease, or after an operator's release, the refusal ends the
//! run ([`ExposureModelError::LeaseEnded`]). The calls that put the train
//! back are sent again without the lease once it has ended. After an
//! operator's release the run puts nothing back, and only its securing
//! calls, the cover closed and the panel off, still go.

use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use ndarray::Array2;
use reqwest::header::{HeaderValue, AUTHORIZATION};
use rmcp::model::CallToolRequestParams;
use rp_exposure_model::ExposureModel;
use rp_mcp_client::lease::{Call, Carry, Met, RunLease, RENEW_EVERY};
use rp_mcp_client::{ProxyCallError, RpMcpClient, SAFETY_UNSAFE_CODE};
use serde::Deserialize;
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use crate::config::Config;
use crate::error::{ExposureModelError, Result};
use crate::statistics::central_square;
use crate::workflow::{CameraInfo, CameraRig, Frame, FrameKind, TrainInfo};

/// The reason sent to `rp` with `notifications/cancelled`, and carried
/// by [`ExposureModelError::Cancelled`].
pub const CANCEL_REASON: &str = "the caller cancelled the characterization";

/// The deadline of a read of a frame's pixels. A full frame of 61 million
/// pixels is 122 MB, so a read that takes longer than this has stalled.
const READ_TIMEOUT: Duration = Duration::from_mins(2);

/// How often one call meets the end of the run's own lease before it is
/// answered as a failure.
const MAX_TAKES: usize = 3;

/// A connection to `rp` bound to one cancellation token, carrying the
/// run's train lease when it has one.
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

/// Result from the `calibrator_on` tool.
#[derive(Debug, Clone, Deserialize)]
struct CalibratorOnResult {
    brightness: u32,
}

/// Result from the `capture` tool.
#[derive(Debug, Clone, Deserialize)]
struct CaptureResult {
    document_id: String,
}

impl McpClient {
    /// Connect to `rp` at the configured `mcp_server_url`, presenting
    /// `service_auth` only over verified HTTPS. Calls made through the
    /// returned client are cancelled when `cancel` fires.
    ///
    /// # Errors
    ///
    /// Returns [`ExposureModelError::Rp`] if the connection fails: the HTTP
    /// client cannot be built (bad CA path or PEM), the Authorization
    /// header cannot be constructed, or the MCP `server/discover`
    /// bootstrap fails.
    pub async fn connect(config: &Config, cancel: CancellationToken) -> Result<Self> {
        let url = &config.mcp_server_url;
        debug!(%url, "connecting to rp");
        let unreachable = |e: &dyn std::fmt::Display| {
            ExposureModelError::Rp(format!("rp at {url} is unreachable: {e}"))
        };
        let inner = RpMcpClient::connect(url, config.rp_auth(), config.rp_ca())
            .await
            .map_err(|e| unreachable(&e))?;
        let http = rusty_photon_tls::client::build_reqwest_client(config.rp_ca())
            .map_err(|e| unreachable(&e))?;
        let base_url = config.rp_base_url().to_owned();
        let authorization =
            rp_mcp_client::basic_authorization(&base_url, config.rp_auth(), config.rp_ca())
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

    /// Take the run's own lease, before anything else is called.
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

    /// Start the idle window of the lease the run works under again,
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

    /// Release the run's own lease, the id last sent, whether or not
    /// `rp` holds it. A release that fails is logged: the lease ends one
    /// idle window after the run's last call.
    pub async fn release_lease(&self) {
        let Some(args) = self.lease.as_deref().and_then(RunLease::release_args) else {
            return;
        };
        if let Err(e) = self.send::<Value>("release_train_lease", args).await {
            warn!(error = %e, "could not release the train lease; it ends one idle window after the run's last call");
        }
    }

    /// Call an `rp` tool that acts on the train, under the run's lease
    /// (see the module docs): `call` is what it does there.
    async fn call<T: serde::de::DeserializeOwned>(
        &self,
        tool: &str,
        call: Call,
        arguments: Value,
    ) -> Result<T> {
        let Some(lease) = self.lease.as_deref() else {
            return self.send(tool, arguments).await;
        };
        for _ in 0..MAX_TAKES {
            let id = match lease.carry(call) {
                Carry::Under(id) => id,
                Carry::Bare => return self.send(tool, arguments).await,
                Carry::Withheld(refusal) => {
                    return Err(ExposureModelError::Rp(format!(
                        "{tool}: not sent, the operator who released the train lease holds the devices now: {refusal}"
                    )));
                }
            };
            let mut carried = arguments.clone();
            if let Some(map) = carried.as_object_mut() {
                map.insert("lease_id".to_owned(), Value::String(id.clone()));
            }
            let answer = self.send(tool, carried).await;
            let Err(ExposureModelError::Rp(message)) = &answer else {
                return answer;
            };
            match lease.meet(message, &id, call) {
                Met::Answer => return answer,
                Met::Ended => return Err(ExposureModelError::LeaseEnded(message.clone())),
                Met::Bare => {
                    debug!(
                        tool,
                        "the train lease is no longer held; putting back without it"
                    );
                    return self.send(tool, arguments).await;
                }
                Met::TakeAgain => {
                    debug!(tool, %message, "the run's train lease ended; taking it again");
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
        Err(ExposureModelError::Rp(format!(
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
            return Err(ExposureModelError::Cancelled(CANCEL_REASON.to_owned()));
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
                return Err(ExposureModelError::Cancelled(CANCEL_REASON.to_owned()));
            }
            Err(ProxyCallError::Protocol(data)) if data.code.0 == SAFETY_UNSAFE_CODE => {
                return Err(ExposureModelError::SafetyRefused(format!(
                    "{tool}: {}",
                    data.message
                )));
            }
            Err(e) => return Err(ExposureModelError::Rp(format!("{tool}: {e}"))),
        };
        let value = rp_mcp_client::tool_result_value(&result)
            .map_err(|e| ExposureModelError::Rp(format!("{tool}: {e}")))?;
        serde_json::from_value(value)
            .map_err(|e| ExposureModelError::Rp(format!("{tool}: failed to parse result: {e}")))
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
            ExposureModelError::Rp(format!("rp at {} is unreachable: {e}", self.base_url))
        })?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let body = response.text().await.unwrap_or_default();
        Err(ExposureModelError::Rp(format!(
            "rp answered GET {path} with {status}: {body}"
        )))
    }
}

/// The `capture` arguments of `frame` through the train's camera. A
/// setting the camera does not have is left out.
///
/// A flat names its light and no frame type: `rp` takes it while
/// conditions are unsafe, and no count of the flats a night needs sees it
/// (docs/services/exposure-model.md § Architecture).
fn capture_arguments(train_id: &str, frame: &Frame) -> Value {
    let mut args = serde_json::json!({
        "train_id": train_id,
        "duration": humantime::format_duration(frame.exposure).to_string(),
        "binning": frame.binning,
    });
    if let Some(map) = args.as_object_mut() {
        match frame.kind {
            FrameKind::Bias | FrameKind::PutBack => {
                map.insert("frame_type".to_owned(), Value::from("Bias"));
            }
            FrameKind::Flat => {
                map.insert("light_source".to_owned(), Value::from("panel"));
            }
        }
        if let Some(mode) = &frame.settings.readout_mode {
            map.insert("readout_mode".to_owned(), Value::from(mode.as_str()));
        }
        if let Some(gain) = frame.settings.gain {
            map.insert("gain".to_owned(), Value::from(gain));
        }
        if let Some(offset) = frame.settings.offset {
            map.insert("offset".to_owned(), Value::from(offset));
        }
    }
    args
}

/// The arguments of a tool addressed by the train alone.
fn on_train(train_id: &str) -> Value {
    serde_json::json!({ "train_id": train_id })
}

#[async_trait]
impl CameraRig for McpClient {
    async fn get_train_info(&self, train_id: &str) -> Result<TrainInfo> {
        self.send("get_train_info", on_train(train_id)).await
    }

    async fn get_camera_info(&self, camera_id: &str) -> Result<CameraInfo> {
        self.send(
            "get_camera_info",
            serde_json::json!({ "camera_id": camera_id }),
        )
        .await
    }

    async fn get_cover_state(&self, train_id: &str) -> Result<String> {
        let result: CoverStateResult = self.send("get_cover_state", on_train(train_id)).await?;
        Ok(result.cover_state)
    }

    async fn close_cover(&self, train_id: &str) -> Result<()> {
        let _: Value = self
            .call("close_cover", Call::Securing, on_train(train_id))
            .await?;
        Ok(())
    }

    async fn open_cover(&self, train_id: &str) -> Result<()> {
        let _: Value = self
            .call("open_cover", Call::PutBack, on_train(train_id))
            .await?;
        Ok(())
    }

    async fn calibrator_on(&self, train_id: &str, brightness: Option<u32>) -> Result<u32> {
        let mut args = on_train(train_id);
        if let (Some(level), Some(map)) = (brightness, args.as_object_mut()) {
            map.insert("brightness".to_owned(), Value::from(level));
        }
        let result: CalibratorOnResult = self.call("calibrator_on", Call::Acting, args).await?;
        Ok(result.brightness)
    }

    async fn calibrator_off(&self, train_id: &str) -> Result<()> {
        let _: Value = self
            .call("calibrator_off", Call::Securing, on_train(train_id))
            .await?;
        Ok(())
    }

    async fn capture(&self, train_id: &str, frame: &Frame) -> Result<String> {
        let call = match frame.kind {
            FrameKind::Bias | FrameKind::Flat => Call::Acting,
            FrameKind::PutBack => Call::PutBack,
        };
        let result: CaptureResult = self
            .call("capture", call, capture_arguments(train_id, frame))
            .await?;
        Ok(result.document_id)
    }

    async fn read_centre(&self, document_id: &str) -> Result<Array2<i32>> {
        let path = format!("/api/images/{document_id}/pixels");
        let failed = |e: &dyn std::fmt::Display| {
            ExposureModelError::Rp(format!("rp's answer to GET {path}: {e}"))
        };
        let body = self
            .get(&path)
            .await?
            .bytes()
            .await
            .map_err(|e| failed(&e))?;
        // Decoding a full frame holds a thread for a good part of a second.
        tokio::task::spawn_blocking(move || {
            rp_guiding::imagebytes::decode(&body).map(|frame| central_square(&frame))
        })
        .await
        .map_err(|e| failed(&e))?
        .map_err(|e| failed(&e))
    }

    async fn publish(&self, model: &ExposureModel) -> Result<()> {
        let document = serde_json::to_value(model).map_err(|e| {
            ExposureModelError::Rp(format!("publish_exposure_model: cannot be encoded: {e}"))
        })?;
        let _: Value = self.send("publish_exposure_model", document).await?;
        Ok(())
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use rp_vocabulary::Binning;

    use super::*;
    use crate::workflow::CameraSettings;

    fn frame(kind: FrameKind) -> Frame {
        Frame {
            kind,
            exposure: Duration::from_millis(310),
            binning: Binning { x: 2, y: 2 },
            settings: CameraSettings {
                readout_mode: Some("High Gain Mode 16BIT".to_owned()),
                gain: Some(56),
                offset: None,
            },
        }
    }

    #[test]
    fn a_flat_names_its_light_and_no_frame_type() {
        assert_eq!(
            capture_arguments("main", &frame(FrameKind::Flat)),
            serde_json::json!({
                "train_id": "main", "duration": "310ms", "binning": "2x2",
                "light_source": "panel",
                "readout_mode": "High Gain Mode 16BIT", "gain": 56
            })
        );
    }

    #[test]
    fn a_frame_without_light_is_a_bias() {
        for kind in [FrameKind::Bias, FrameKind::PutBack] {
            let args = capture_arguments("main", &frame(kind));
            assert_eq!(args["frame_type"], "Bias");
            assert!(args.get("light_source").is_none(), "{args}");
        }
    }
}
