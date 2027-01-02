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
//! caller's lease, after an operator's release, or when the run cannot
//! take its own again, the refusal ends the run
//! ([`ExposureModelError::LeaseEnded`]). `rp` admits a securing call, the
//! cover closed and the panel off, past every lease, so its answer would
//! not tell a run that another workflow has the train: before such a call
//! and before a put-back, a run of its own lease makes sure it holds it,
//! and sends nothing when it does not. Under a caller's lease that has
//! ended, the put-back is sent again without it. After an operator's
//! release the run puts nothing back, and only its securing calls still
//! go.
//!
//! A call that meets an `rp` that does not answer waits for it and is made
//! again ([`Outage`]), so a restart of `rp` does not cost a run its
//! cleanup.

use std::convert::Infallible;
use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use axum::body::Bytes;
use jiff::civil::Date;
use ndarray::Array2;
use reqwest::header::{HeaderValue, AUTHORIZATION};
use rmcp::model::CallToolRequestParams;
use rp_ephemeris::IcrsCoord;
use rp_exposure_model::ExposureModel;
use rp_frame_grading::Grade;
use rp_mcp_client::lease::{Call, Carry, Met, RunLease, RENEW_EVERY};
use rp_mcp_client::{ProxyCallError, RpMcpClient, SAFETY_UNSAFE_CODE};
use rp_targets::TargetSlug;
use serde::Deserialize;
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use crate::config::Config;
use crate::error::{ExposureModelError, Result};
use crate::sky::{FramePage, Judged, Place, SkySource, SkyTrain, TargetRow, TrainOptics};
use crate::statistics::central_square;
use crate::workflow::{CameraInfo, CameraRig, Frame, FrameKind, TrainInfo};

/// The reason sent to `rp` with `notifications/cancelled`, and carried
/// by [`ExposureModelError::Cancelled`].
pub const CANCEL_REASON: &str = "the call was cancelled by its caller or by the service's stop";

/// The deadline of a read of a frame's pixels. A full frame of 61 million
/// pixels is 122 MB, so a read that takes longer than this has stalled.
const READ_TIMEOUT: Duration = Duration::from_mins(2);

/// How often one call meets the end of the run's own lease before it is
/// answered as a failure.
const MAX_TAKES: usize = 3;

/// How long a run waits for an `rp` that stopped answering, over all its
/// calls until one is answered: longer than an update's restart takes.
const OUTAGE_LIMIT: Duration = Duration::from_mins(5);

/// How often a waiting run asks whether `rp` answers again.
const OUTAGE_POLL: Duration = Duration::from_secs(2);

/// The deadline of that question.
const HEALTH_TIMEOUT: Duration = Duration::from_secs(5);

/// How often one call is made while `rp` answers but the call itself is
/// lost each time.
const MAX_ATTEMPTS: usize = 3;

/// The time `rp` has not answered, shared by a run and its cleanup: they
/// wait for it once, not once a call.
#[derive(Debug)]
struct Outage {
    poll: Duration,
    limit: Duration,
    since: Mutex<Option<Instant>>,
}

impl Outage {
    const fn new(poll: Duration, limit: Duration) -> Self {
        Self {
            poll,
            limit,
            since: Mutex::new(None),
        }
    }

    /// Whether the run has waited as long as it waits.
    fn is_given_up(&self) -> bool {
        self.since
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert_with(Instant::now)
            .elapsed()
            >= self.limit
    }

    fn over(&self) {
        *self.since.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

/// A connection to `rp` bound to one cancellation token, carrying the
/// run's train lease when it has one.
pub struct McpClient {
    inner: Arc<RpMcpClient>,
    http: reqwest::Client,
    base_url: String,
    authorization: Option<HeaderValue>,
    cancel: CancellationToken,
    lease: Option<Arc<RunLease>>,
    /// How often this client took the run's own lease again.
    lease_takes: AtomicUsize,
    outage: Arc<Outage>,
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
            lease_takes: AtomicUsize::new(0),
            outage: Arc::new(Outage::new(OUTAGE_POLL, OUTAGE_LIMIT)),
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
            lease_takes: AtomicUsize::new(0),
            outage: Arc::clone(&self.outage),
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
        if let Err(e) = self.send_once::<Value>("renew_train_lease", args).await {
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

    /// Make `attempt`, and make it again once `rp` answers when it met an
    /// `rp` that did not.
    async fn through_outage<T, F>(&self, attempt: impl Fn() -> F + Send + Sync) -> Result<T>
    where
        F: Future<Output = Result<T>> + Send,
    {
        for _ in 1..MAX_ATTEMPTS {
            let answer = attempt().await;
            let Err(ExposureModelError::Unreachable(message)) = &answer else {
                self.outage.over();
                return answer;
            };
            if !self.answers_again(message).await? {
                return answer;
            }
        }
        attempt().await
    }

    /// Wait until `rp` answers; `false` when the run has waited as long as
    /// it waits.
    async fn answers_again(&self, message: &str) -> Result<bool> {
        if self.outage.is_given_up() {
            return Ok(false);
        }
        warn!(%message, limit = ?self.outage.limit, "rp does not answer; waiting for it");
        let url = format!("{}/health", self.base_url);
        while !self.outage.is_given_up() {
            tokio::select! {
                () = tokio::time::sleep(self.outage.poll) => {}
                () = self.cancel.cancelled() => {
                    return Err(ExposureModelError::Cancelled(CANCEL_REASON.to_owned()));
                }
            }
            let health = self.http.get(&url).timeout(HEALTH_TIMEOUT).send().await;
            if health.is_ok_and(|response| !response.status().is_server_error()) {
                debug!("rp answers again");
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Call an `rp` tool that acts on the train, under the run's lease
    /// (see the module docs): `call` is what it does there. After an
    /// outage the lease is made sure of again before the call goes out.
    async fn call<T: serde::de::DeserializeOwned + Send>(
        &self,
        tool: &str,
        call: Call,
        arguments: Value,
    ) -> Result<T> {
        self.through_outage(|| self.call_once(tool, call, arguments.clone()))
            .await
    }

    async fn call_once<T: serde::de::DeserializeOwned>(
        &self,
        tool: &str,
        call: Call,
        arguments: Value,
    ) -> Result<T> {
        let Some(lease) = self.lease.as_deref() else {
            return self.send_once(tool, arguments).await;
        };
        if lease.is_own() && (call != Call::Acting || lease.carry(call) == Carry::Bare) {
            self.hold(lease).await?;
        }
        for _ in 0..MAX_TAKES {
            let id = match lease.carry(call) {
                Carry::Under(id) => id,
                Carry::Bare => return self.send_once(tool, arguments).await,
                Carry::Withheld(refusal) => {
                    return Err(ExposureModelError::LeaseEnded(format!(
                        "{tool}: not sent, the operator who released the train lease holds the devices now: {refusal}"
                    )));
                }
            };
            let mut carried = arguments.clone();
            if let Some(map) = carried.as_object_mut() {
                map.insert("lease_id".to_owned(), Value::String(id.clone()));
            }
            let answer = self.send_once(tool, carried).await;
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
                    return self.send_once(tool, arguments).await;
                }
                Met::TakeAgain => {
                    debug!(tool, %message, "the run's train lease ended; taking it again");
                    self.take_again(lease).await?;
                }
            }
        }
        Err(ExposureModelError::LeaseEnded(format!(
            "{tool}: the train lease ended under the call {MAX_TAKES} times running"
        )))
    }

    /// Make sure the run holds its own lease: renew it, and take it again
    /// when it has ended. After an operator's release there is none to
    /// hold, and [`RunLease::carry`] says what still goes.
    async fn hold(&self, lease: &RunLease) -> Result<()> {
        match lease.carry(Call::Acting) {
            Carry::Withheld(_) => Ok(()),
            Carry::Bare => {
                // rp may have granted the acquire the run stopped waiting for.
                if let Some(args) = lease.release_args() {
                    self.send_once::<Value>("release_train_lease", args).await?;
                }
                self.take_again(lease).await
            }
            Carry::Under(id) => {
                let args = serde_json::json!({ "lease_id": id });
                let renewed: Result<Value> = self.send_once("renew_train_lease", args).await;
                let Err(ExposureModelError::Rp(message)) = &renewed else {
                    return renewed.map(|_| ());
                };
                match lease.meet(message, &id, Call::Securing) {
                    Met::TakeAgain => self.take_again(lease).await,
                    Met::Ended | Met::Bare => Ok(()),
                    Met::Answer => renewed.map(|_| ()),
                }
            }
        }
    }

    /// Take the run's own lease again under a fresh id. A refusal leaves
    /// the run without the train.
    async fn take_again(&self, lease: &RunLease) -> Result<()> {
        let granted: Result<Value> = self
            .send_once("acquire_train_lease", lease.fresh_acquire())
            .await;
        if granted.is_ok() {
            self.lease_takes.fetch_add(1, Ordering::Relaxed);
        }
        granted.map(|_| ()).map_err(|e| {
            lease.end();
            match e {
                e @ (ExposureModelError::Cancelled(_) | ExposureModelError::Unreachable(_)) => e,
                e => ExposureModelError::LeaseEnded(format!(
                    "the run's train lease ended and could not be taken again: {e}"
                )),
            }
        })
    }

    /// Call an `rp` tool as given, waiting for an `rp` that does not
    /// answer.
    async fn send<T: serde::de::DeserializeOwned + Send>(
        &self,
        tool: &str,
        arguments: Value,
    ) -> Result<T> {
        self.through_outage(|| self.send_once(tool, arguments.clone()))
            .await
    }

    /// Call an `rp` tool as given, apply the result convention,
    /// deserialize.
    async fn send_once<T: serde::de::DeserializeOwned>(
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
            Err(e @ ProxyCallError::Request(_)) => {
                return Err(ExposureModelError::Unreachable(format!("{tool}: {e}")));
            }
            Err(e) => return Err(ExposureModelError::Rp(format!("{tool}: {e}"))),
        };
        let value = rp_mcp_client::tool_result_value(&result)
            .map_err(|e| ExposureModelError::Rp(format!("{tool}: {e}")))?;
        serde_json::from_value(value)
            .map_err(|e| ExposureModelError::Rp(format!("{tool}: failed to parse result: {e}")))
    }

    /// Hand `rp` the published document.
    async fn send_model(&self, model: &ExposureModel) -> Result<()> {
        let document = serde_json::to_value(model).map_err(|e| {
            ExposureModelError::Rp(format!("publish_exposure_model: cannot be encoded: {e}"))
        })?;
        let _: Value = self.send("publish_exposure_model", document).await?;
        Ok(())
    }

    /// The body of `GET path` on `rp`'s server, answered with success. A
    /// read that passes its deadline is not made again: it has stalled.
    async fn get(&self, path: &str) -> Result<Bytes> {
        let url = format!("{}{path}", self.base_url);
        debug!(%url, "reading rp");
        let mut request = self.http.get(&url).timeout(READ_TIMEOUT);
        if let Some(header) = &self.authorization {
            request = request.header(AUTHORIZATION, header.clone());
        }
        let lost = |e: reqwest::Error| {
            let message = format!("GET {path} of rp at {}: {e}", self.base_url);
            if e.is_timeout() && !e.is_connect() {
                ExposureModelError::Rp(message)
            } else {
                ExposureModelError::Unreachable(message)
            }
        };
        let response = request.send().await.map_err(lost)?;
        let status = response.status();
        if status.is_success() {
            return response.bytes().await.map_err(lost);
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
        let body = self.through_outage(|| self.get(&path)).await?;
        // Decoding a full frame holds a thread for a good part of a second.
        tokio::task::spawn_blocking(move || {
            rp_guiding::imagebytes::decode(&body).map(|frame| central_square(&frame))
        })
        .await
        .map_err(|e| failed(&e))?
        .map_err(|e| failed(&e))
    }

    async fn publish(&self, model: &ExposureModel) -> Result<()> {
        self.send_model(model).await
    }

    fn lease_takes(&self) -> usize {
        self.lease_takes.load(Ordering::Relaxed)
    }
}

/// What `rp` answers for a slug its target store has no row of
/// (docs/services/rp.md § Target Store).
const NO_TARGET: &str = "no target with slug";

#[async_trait]
impl SkySource for McpClient {
    async fn train(&self, train_id: &str) -> Result<SkyTrain> {
        self.send("get_train_info", on_train(train_id)).await
    }

    async fn site(&self) -> Result<Place> {
        self.send("get_site", serde_json::json!({})).await
    }

    async fn frames(
        &self,
        train_id: &str,
        first_night: Option<Date>,
        last_night: Option<Date>,
    ) -> Result<FramePage> {
        self.send(
            "list_frames",
            serde_json::json!({
                "train_id": train_id, "first_night": first_night, "last_night": last_night
            }),
        )
        .await
    }

    async fn target(&self, slug: &str) -> Result<IcrsCoord> {
        let (row, panel) = row_and_panel(slug);
        let answer: Value = self
            .send("get_target", serde_json::json!({ "slug": row }))
            .await?;
        coordinate(&answer, panel).ok_or_else(|| {
            ExposureModelError::Rp(format!("get_target: gives no coordinate of '{slug}'"))
        })
    }

    async fn target_row(&self, slug: &str) -> Result<TargetRow> {
        let answer: Value = self
            .send("get_target", serde_json::json!({ "slug": slug }))
            .await
            .map_err(|e| match e {
                ExposureModelError::Rp(message) if message.contains(NO_TARGET) => {
                    ExposureModelError::UnknownTarget(message)
                }
                other => other,
            })?;
        target_row(answer).map_err(|e| ExposureModelError::Rp(format!("get_target: {e}")))
    }

    async fn optics(&self, train_id: &str) -> Result<TrainOptics> {
        let answer: Value = self
            .send("get_target_context", serde_json::json!({}))
            .await?;
        train_optics(&answer, train_id)
            .map_err(|e| ExposureModelError::Rp(format!("get_target_context: {e}")))
    }

    async fn record_grading(&self, document_id: &str, grade: &Grade) -> Result<Judged> {
        self.send(
            "record_grading",
            serde_json::json!({ "document_id": document_id, "grade": grade }),
        )
        .await
    }

    async fn publish(&self, model: &ExposureModel) -> Result<()> {
        self.send_model(model).await
    }
}

/// The row in a `get_target` answer, with the panels that stand beside it.
fn target_row(mut answer: Value) -> std::result::Result<TargetRow, String> {
    let panels = answer.get_mut("panels").map(Value::take);
    let row = answer
        .get_mut("target")
        .map(Value::take)
        .ok_or("gives no target")?;
    let mut row: TargetRow = serde_json::from_value(row).map_err(|e| e.to_string())?;
    if let Some(panels) = panels.filter(|panels| !panels.is_null()) {
        row.panels = serde_json::from_value(panels).map_err(|e| e.to_string())?;
    }
    Ok(row)
}

/// The train `train_id` in a `get_target_context` answer.
fn train_optics(answer: &Value, train_id: &str) -> std::result::Result<TrainOptics, String> {
    let train = answer
        .get("trains")
        .and_then(Value::as_array)
        .and_then(|trains| {
            trains
                .iter()
                .find(|train| train.get("train_id").and_then(Value::as_str) == Some(train_id))
        })
        .ok_or_else(|| format!("lists no train '{train_id}'"))?;
    TrainOptics::deserialize(train).map_err(|e| e.to_string())
}

/// The target-store row `slug` is found under, and the panel's number when
/// it is a mosaic panel's: a panel has no row of its own.
fn row_and_panel(slug: &str) -> (String, Option<u16>) {
    TargetSlug::new(slug)
        .ok()
        .and_then(|slug| slug.as_panel())
        .map_or_else(
            || (slug.to_owned(), None),
            |(row, number)| (row.to_string(), Some(number)),
        )
}

/// The coordinate in a `get_target` answer: the target's, or the panel's
/// with the number `panel`.
fn coordinate(answer: &Value, panel: Option<u16>) -> Option<IcrsCoord> {
    let holder =
        match panel {
            None => answer.get("target")?,
            Some(number) => answer.get("panels")?.as_array()?.iter().find(|panel| {
                panel.get("number").and_then(Value::as_u64) == Some(u64::from(number))
            })?,
        };
    let coord = holder.get("coord")?;
    Some(IcrsCoord {
        ra_hours: coord.get("ra_hours")?.as_f64()?,
        dec_degrees: coord.get("dec_degrees")?.as_f64()?,
    })
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use bdd_infra::restart_relay::RestartRelay;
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
    fn a_target_is_its_own_row_and_a_panel_is_found_in_its_mosaics() {
        assert_eq!(row_and_panel("m31"), ("m31".to_owned(), None));
        assert_eq!(row_and_panel("m31--p2"), ("m31".to_owned(), Some(2)));
        assert_eq!(row_and_panel("Not A Slug"), ("Not A Slug".to_owned(), None));
        let answer = serde_json::json!({
            "target": { "coord": { "ra_hours": 0.7, "dec_degrees": 41.0 } },
            "panels": [
                { "number": 1, "coord": { "ra_hours": 0.6, "dec_degrees": 41.0 } },
                { "number": 2, "coord": { "ra_hours": 0.8, "dec_degrees": 41.5 } }
            ]
        });
        let at = |panel| coordinate(&answer, panel).map(|c| (c.ra_hours, c.dec_degrees));
        assert_eq!(at(None), Some((0.7, 41.0)));
        assert_eq!(at(Some(2)), Some((0.8, 41.5)));
        assert_eq!(at(Some(3)), None);
    }

    #[test]
    fn a_target_is_read_with_the_panels_beside_it() {
        let target = serde_json::json!({
            "slug": "m31", "coord": { "ra_hours": 0.7, "dec_degrees": 41.0 },
            "object_type": "G", "magnitude": 3.4, "size_arcmin": 178.0,
            "position_angle_degrees": null, "mosaic": { "columns": 2 }
        });
        let row = target_row(serde_json::json!({
            "target": target,
            "panels": [{
                "number": 1, "slug": "m31--p1", "coord": { "ra_hours": 0.6, "dec_degrees": 41.0 }
            }]
        }))
        .unwrap();
        assert_eq!(row.object_type.as_deref(), Some("G"));
        assert!(row.mosaic.is_some());
        assert_eq!(row.panels[0].slug, "m31--p1");
        let unplaced = serde_json::json!({ "target": target, "panels": null });
        assert_eq!(target_row(unplaced).unwrap().panels.len(), 0);
        assert_eq!(
            target_row(serde_json::json!({})).unwrap_err(),
            "gives no target"
        );
    }

    #[test]
    fn the_trains_own_optics_are_taken_of_all() {
        let context = serde_json::json!({
            "dark_exposures": ["30s", "1m"],
            "trains": [
                { "train_id": "guide", "field_of_view_degrees": null, "pixel_scale_arcsec": null },
                {
                    "train_id": "main", "default_position_angle_degrees": 12.0,
                    "field_of_view_degrees": { "width": 3.9, "height": 2.6 },
                    "pixel_scale_arcsec": 1.463, "dark_exposures": ["1m"]
                }
            ]
        });
        let main = train_optics(&context, "main").unwrap();
        assert_eq!(main.field_of_view_degrees.unwrap().width, 3.9);
        assert_eq!(main.pixel_scale_arcsec.unwrap().get(), 1.463);
        assert_eq!(main.dark_exposures, ["1m"]);
        assert!(train_optics(&context, "guide")
            .unwrap()
            .pixel_scale_arcsec
            .is_none());
        assert_eq!(
            train_optics(&context, "side").unwrap_err(),
            "lists no train 'side'"
        );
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

    /// What the stub answers a call with, an `Err` as a tool error.
    type Answer = std::result::Result<Value, String>;

    type Script = dyn Fn(&str, usize) -> Answer + Send + Sync;

    /// An rp that notes each call and answers from
    /// a script, given the call's number.
    #[derive(Clone)]
    struct StubRp {
        calls: Arc<std::sync::Mutex<Vec<(String, Value)>>>,
        script: Arc<Script>,
    }

    impl rmcp::handler::server::ServerHandler for StubRp {
        fn call_tool(
            &self,
            request: CallToolRequestParams,
            _context: rmcp::service::RequestContext<rmcp::RoleServer>,
        ) -> impl std::future::Future<
            Output = std::result::Result<rmcp::model::CallToolResponse, rmcp::ErrorData>,
        > + Send
               + '_ {
            let tool = request.name.to_string();
            let args = Value::Object(request.arguments.unwrap_or_default());
            let lease = args["lease_id"].as_str().unwrap_or("none").to_owned();
            let mut calls = self.calls.lock().unwrap();
            let number = calls.iter().filter(|(called, _)| *called == tool).count();
            calls.push((tool.clone(), args));
            drop(calls);
            let answer = (self.script)(&tool, number);
            std::future::ready(Ok(match answer {
                Ok(value) => {
                    rmcp::model::CallToolResult::success(vec![rmcp::model::ContentBlock::text(
                        value.to_string(),
                    )])
                }
                Err(message) => {
                    rmcp::model::CallToolResult::error(vec![rmcp::model::ContentBlock::text(
                        message.replace("<id>", &lease),
                    )])
                }
            }
            .into()))
        }
    }

    impl StubRp {
        /// Serve a stub answering from `script`, and connect a run's
        /// client to it under a lease of the run's own.
        async fn start(
            script: impl Fn(&str, usize) -> Answer + Send + Sync + 'static,
        ) -> (Self, McpClient) {
            let (stub, port) = Self::serve(script).await;
            let client = Self::client(&format!("http://127.0.0.1:{port}/mcp")).await;
            (stub, client)
        }

        /// Serve a stub answering from `script`; returns its port.
        async fn serve(
            script: impl Fn(&str, usize) -> Answer + Send + Sync + 'static,
        ) -> (Self, u16) {
            use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
            use rmcp::transport::streamable_http_server::{
                StreamableHttpServerConfig, StreamableHttpService,
            };
            let stub = Self {
                calls: Arc::default(),
                script: Arc::new(script),
            };
            let mut mcp = StreamableHttpServerConfig::default();
            mcp.legacy_session_mode = false;
            mcp.json_response = true;
            let served = stub.clone();
            let app = axum::Router::new().nest_service(
                "/mcp",
                StreamableHttpService::new(
                    move || Ok(served.clone()),
                    Arc::new(NeverSessionManager::default()),
                    mcp,
                ),
            );
            // No connection outlives its request, so a stub taken away is
            // gone for the next one.
            let app = app.layer(axum::middleware::map_response(
                |mut response: axum::response::Response| async {
                    response.headers_mut().insert(
                        reqwest::header::CONNECTION,
                        HeaderValue::from_static("close"),
                    );
                    response
                },
            ));
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .unwrap();
            let port = listener.local_addr().unwrap().port();
            tokio::spawn(async move { axum::serve(listener, app).await });
            (stub, port)
        }

        /// A run's client of the rp at `url`.
        async fn client(url: &str) -> McpClient {
            let config = crate::config::parse_config(
                &serde_json::json!({ "mcp_server_url": url }).to_string(),
                "test",
            )
            .unwrap();
            McpClient::connect(&config, CancellationToken::new())
                .await
                .unwrap()
                .with_lease(Arc::new(RunLease::for_call(None, "main", "exposure-model")))
        }

        /// The tools called, in order.
        fn tools(&self) -> Vec<String> {
            let calls = self.calls.lock().unwrap();
            calls.iter().map(|(tool, _)| tool.clone()).collect()
        }

        fn sent(&self, tool: &str) -> usize {
            self.tools().iter().filter(|called| *called == tool).count()
        }
    }

    const NOT_HELD: &str = "lease '<id>' is not held: ended at the unsafe transition";
    const HELD_BY_ANOTHER: &str =
        "camera 'main-cam' in train 'main' is held by lease lease-1 (calibrator-flats)";

    /// The run's lease has ended, and another workflow holds the train.
    fn taken_by_another(tool: &str, _: usize) -> Answer {
        match tool {
            "capture" | "renew_train_lease" => Err(NOT_HELD.to_owned()),
            "acquire_train_lease" => Err(HELD_BY_ANOTHER.to_owned()),
            _ => Ok(serde_json::json!({})),
        }
    }

    fn lease_ended<T: std::fmt::Debug>(answer: Result<T>) -> String {
        match answer.unwrap_err() {
            ExposureModelError::LeaseEnded(message) => message,
            other => panic!("not the end of the lease: {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_lease_another_workflow_took_ends_the_run_naming_that_lease() {
        let (_stub, client) = StubRp::start(taken_by_another).await;
        let message = lease_ended(client.capture("main", &frame(FrameKind::Flat)).await);
        assert!(message.contains(HELD_BY_ANOTHER), "{message}");
    }

    #[tokio::test]
    async fn the_cleanup_sends_nothing_to_a_train_another_workflow_took() {
        let (stub, client) = StubRp::start(taken_by_another).await;
        lease_ended(client.capture("main", &frame(FrameKind::Flat)).await);
        let cleanup = client.uncancellable();
        lease_ended(cleanup.calibrator_off("main").await);
        lease_ended(cleanup.capture("main", &frame(FrameKind::PutBack)).await);
        lease_ended(cleanup.open_cover("main").await);
        assert_eq!(stub.sent("calibrator_off"), 0, "{:?}", stub.tools());
        assert_eq!(stub.sent("capture"), 1, "{:?}", stub.tools());
        assert_eq!(stub.sent("open_cover"), 0, "{:?}", stub.tools());
    }

    /// rp admits a securing call past every lease, so its answer would not
    /// tell the run that the train is another's.
    #[tokio::test]
    async fn a_panel_off_that_is_the_first_call_after_the_end_is_not_sent() {
        let (stub, client) = StubRp::start(taken_by_another).await;
        let message = lease_ended(client.calibrator_off("main").await);
        assert!(message.contains(HELD_BY_ANOTHER), "{message}");
        assert_eq!(stub.sent("calibrator_off"), 0, "{:?}", stub.tools());
    }

    #[tokio::test]
    async fn the_cleanup_takes_the_lease_again_once_the_train_is_free() {
        let (stub, client) = StubRp::start(|tool, number| match (tool, number) {
            ("acquire_train_lease", 0) => Err(HELD_BY_ANOTHER.to_owned()),
            ("capture", _) => Err(NOT_HELD.to_owned()),
            _ => Ok(serde_json::json!({})),
        })
        .await;
        lease_ended(client.capture("main", &frame(FrameKind::Flat)).await);
        client.uncancellable().calibrator_off("main").await.unwrap();
        let calls = stub.calls.lock().unwrap().clone();
        let (tool, args) = calls.last().unwrap();
        assert_eq!(tool, "calibrator_off");
        let granted = calls
            .iter()
            .rfind(|(tool, _)| tool == "acquire_train_lease")
            .unwrap();
        assert_eq!(args["lease_id"], granted.1["lease_id"]);
    }

    /// Whether the first call after the end is a frame or the panel off.
    #[tokio::test]
    async fn a_client_counts_the_times_it_took_its_lease_again() {
        let (_stub, client) = StubRp::start(|tool, number| match (tool, number) {
            ("capture" | "renew_train_lease", 0) => Err(NOT_HELD.to_owned()),
            ("capture", _) => Ok(serde_json::json!({ "document_id": "d" })),
            _ => Ok(serde_json::json!({})),
        })
        .await;
        assert_eq!(client.lease_takes(), 0);
        client
            .capture("main", &frame(FrameKind::Flat))
            .await
            .unwrap();
        assert_eq!(client.lease_takes(), 1);
        client.calibrator_off("main").await.unwrap();
        assert_eq!(client.lease_takes(), 2);
        client.calibrator_off("main").await.unwrap();
        assert_eq!(client.lease_takes(), 2);
    }

    #[tokio::test]
    async fn a_lease_that_keeps_ending_ends_the_run() {
        let (stub, client) = StubRp::start(|tool, _| match tool {
            "capture" => Err(NOT_HELD.to_owned()),
            _ => Ok(serde_json::json!({})),
        })
        .await;
        let message = lease_ended(client.capture("main", &frame(FrameKind::Flat)).await);
        assert!(message.contains("3 times running"), "{message}");
        assert_eq!(stub.sent("capture"), MAX_TAKES);
    }

    #[tokio::test]
    async fn after_an_operators_release_only_the_panel_goes_off() {
        let (stub, client) = StubRp::start(|tool, _| match tool {
            "capture" | "renew_train_lease" => {
                Err("lease '<id>' is not held: released by an operator, by its handle".to_owned())
            }
            _ => Ok(serde_json::json!({})),
        })
        .await;
        client.calibrator_off("main").await.unwrap();
        lease_ended(client.capture("main", &frame(FrameKind::Bias)).await);
        lease_ended(client.open_cover("main").await);
        assert_eq!(stub.sent("calibrator_off"), 1);
        assert_eq!(stub.sent("acquire_train_lease"), 0);
        assert_eq!(stub.sent("open_cover"), 0);
    }

    /// A run's client that dials a stub through a relay, so a test can
    /// take the stub away and bring it back.
    async fn behind_a_relay(limit: Duration) -> (StubRp, McpClient, RestartRelay, u16) {
        let (stub, port) = StubRp::serve(|_, _| Ok(serde_json::json!({}))).await;
        let relay = RestartRelay::start().await;
        relay.forward_to(port);
        let mut client = StubRp::client(&format!("{}/mcp", relay.base_url())).await;
        client.outage = Arc::new(Outage::new(Duration::from_millis(20), limit));
        (stub, client, relay, port)
    }

    #[tokio::test]
    async fn a_call_waits_for_an_rp_that_went_away() {
        let (stub, client, relay, port) = behind_a_relay(Duration::from_secs(60)).await;
        relay.refuse();
        let started = Instant::now();
        let (answer, ()) = tokio::join!(client.calibrator_off("main"), async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            relay.forward_to(port);
        });
        answer.unwrap();
        assert!(started.elapsed() >= Duration::from_millis(300));
        assert_eq!(stub.sent("calibrator_off"), 1);
    }

    #[tokio::test]
    async fn an_rp_that_stays_away_is_waited_for_once() {
        let (_stub, client, relay, _) = behind_a_relay(Duration::from_millis(400)).await;
        relay.refuse();
        let started = Instant::now();
        let err = client.get_cover_state("main").await.unwrap_err();
        assert!(matches!(err, ExposureModelError::Unreachable(_)), "{err:?}");
        assert!(err.ends_run());
        assert!(started.elapsed() >= Duration::from_millis(400));
        // The cleanup shares the wait, and tries each call once more.
        let started = Instant::now();
        client
            .uncancellable()
            .calibrator_off("main")
            .await
            .unwrap_err();
        assert!(started.elapsed() < Duration::from_millis(400));
    }

    #[tokio::test]
    async fn a_cancellation_ends_the_wait_and_leaves_it_to_the_cleanup() {
        let (stub, client, relay, port) = behind_a_relay(Duration::from_secs(60)).await;
        relay.refuse();
        let (answer, ()) = tokio::join!(client.get_cover_state("main"), async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            client.cancel.cancel();
        });
        assert!(matches!(
            answer.unwrap_err(),
            ExposureModelError::Cancelled(_)
        ));
        let cleanup = client.uncancellable();
        let (answer, ()) = tokio::join!(cleanup.calibrator_off("main"), async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            relay.forward_to(port);
        });
        answer.unwrap();
        assert_eq!(stub.sent("calibrator_off"), 1);
    }
}
