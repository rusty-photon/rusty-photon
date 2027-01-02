//! The MCP server half: the tools `rp` aggregates.
//!
//! docs/services/exposure-model.md § Tools for the contracts. Progress is
//! relayed as `notifications/progress` and cancellation honoured through
//! the request token (§ Cleanup and cancellation).
//!
//! Each tool body runs on its own task: rmcp cancels the request token on
//! `notifications/cancelled`, the run's active client turns that into a
//! cancelled `rp` call, and the cleanup that follows runs to completion
//! whether or not the transport is still waiting for the answer. The
//! service's stop cancels a run the same way and waits for its cleanup
//! ([`crate::runs`]).

use std::sync::Arc;

use async_trait::async_trait;
use jiff::civil::Date;
use jiff::Timestamp;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{
    CallToolResult, ContentBlock, ErrorData, Implementation, InitializeResult,
    ProgressNotificationParam, ProgressToken, ServerCapabilities,
};
use rmcp::service::{Peer, RequestContext};
use rmcp::{tool, tool_handler, tool_router, RoleServer};
use rp_exposure_model::ModeKey;
use rp_targets::TargetSlug;
use rp_vocabulary::Binning;
use schemars::JsonSchema;
use serde::Deserialize;
use tokio_util::sync::CancellationToken;
use tracing::debug;

use rp_mcp_client::lease::RunLease;

use crate::advice::{self, AdviceParams, Part};
use crate::config::Config;
use crate::error::{ExposureModelError, Result as ProviderResult};
use crate::grading::{self, GradeParams};
use crate::highlights::{self, HighlightRecord};
use crate::mcp_client::McpClient;
use crate::record::{self, RecordParams};
use crate::runs::Runs;
use crate::score::{self, ScoreParams};
use crate::sky::{self, FitParams, PredictParams, SkyFitRecord};
use crate::store::{CameraModeRecord, ExposureModelStore};
use crate::workflow::{self, CameraSettings, CharacterizeParams, NoProgress, Progress, Rig};

/// The rmcp handler: the config, the store and the tool router. rmcp
/// clones it per connection, so the first two sit behind an `Arc`, and
/// the clones share the runs in progress.
#[derive(Clone)]
pub struct ExposureModelHandler {
    config: Arc<Config>,
    store: Arc<ExposureModelStore>,
    runs: Runs,
    tool_router: ToolRouter<Self>,
}

impl ExposureModelHandler {
    #[must_use]
    pub fn new(config: Arc<Config>, store: Arc<ExposureModelStore>) -> Self {
        Self {
            config,
            store,
            runs: Runs::default(),
            tool_router: Self::tool_router(),
        }
    }

    /// The runs in progress, for the service's stop.
    #[must_use]
    pub fn runs(&self) -> Runs {
        self.runs.clone()
    }

    /// The tool names this provider offers, in catalog order.
    #[must_use]
    pub fn tool_names(&self) -> Vec<String> {
        self.tool_router
            .list_all()
            .into_iter()
            .map(|tool| tool.name.into_owned())
            .collect()
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CharacterizeModeArgs {
    /// The train whose camera is measured: an
    /// `equipment.optical_trains[]` id with a camera and a cover
    /// calibrator.
    pub train_id: String,
    /// The readout mode's name, as `get_camera_info` lists it. Required
    /// for a camera with readout modes, left out for one without.
    #[serde(default)]
    pub readout_mode: Option<String>,
    /// The gain, as the driver takes it. Required for a camera with a
    /// gain, left out for one without.
    #[serde(default)]
    pub gain: Option<i32>,
    /// The offset, as the driver takes it. Required for a camera with an
    /// offset, left out for one without.
    #[serde(default)]
    pub offset: Option<i32>,
    /// The symmetric binnings to measure, each as `"AxB"`: `["1x1"]`.
    /// Default: every one the camera offers.
    #[serde(default)]
    pub binnings: Option<Vec<String>>,
    /// The panel level each binning starts at, dimmed from there as it
    /// needs to be. Default: the panel's maximum.
    #[serde(default)]
    pub brightness: Option<u32>,
    /// The caller's train lease, which the run makes its calls on the
    /// train under. Without one the run takes a lease of its own.
    #[serde(default)]
    pub lease_id: Option<String>,
}

impl CharacterizeModeArgs {
    fn params(self) -> ProviderResult<CharacterizeParams> {
        let binnings = self
            .binnings
            .map(|named| {
                named
                    .iter()
                    .map(|text| text.parse())
                    .collect::<Result<Vec<Binning>, _>>()
            })
            .transpose()
            .map_err(|e| ExposureModelError::Workflow(format!("binnings: {e}")))?;
        Ok(CharacterizeParams {
            train_id: self.train_id,
            settings: CameraSettings {
                readout_mode: self.readout_mode,
                gain: self.gain,
                offset: self.offset,
            },
            binnings,
            brightness: self.brightness,
        })
    }
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct GetCameraModesArgs {
    /// Only the records measured through this camera of `rp`'s
    /// configuration.
    #[serde(default)]
    pub camera_id: Option<String>,
    /// `true` for every measurement kept; `false` (the default) for the
    /// newest of each camera and setting.
    #[serde(default)]
    pub history: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct FitSkyModelArgs {
    /// The train whose light frames are fitted: an
    /// `equipment.optical_trains[]` id with a camera that
    /// `characterize_mode` has measured.
    pub train_id: String,
    /// The first night whose frames count, as its `YYYY-MM-DD` night date.
    /// Default: every night. Name one once the train has another camera,
    /// telescope or filter set under the same names.
    #[serde(default)]
    pub first_night: Option<String>,
    /// The last night whose frames count, included. Default: every night.
    #[serde(default)]
    pub last_night: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GradeFramesArgs {
    /// The train whose light frames are graded: an
    /// `equipment.optical_trains[]` id with a camera.
    pub train_id: String,
    /// The first night whose frames are graded, as its `YYYY-MM-DD` night
    /// date. Default: every night.
    #[serde(default)]
    pub first_night: Option<String>,
    /// The last night whose frames are graded, included. Default: every
    /// night.
    #[serde(default)]
    pub last_night: Option<String>,
    /// Pass over the nights that are graded: what is left are those with a
    /// light frame that has no grade, those with one graded without a bias
    /// whose camera setting `characterize_mode` has measured since, and those
    /// with one whose FITS header could not be written.
    /// Each is graded whole. Default: false, which grades every night anew.
    #[serde(default)]
    pub only_new: bool,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct GetSkyFitsArgs {
    /// Only the fits of this camera of `rp`'s configuration.
    #[serde(default)]
    pub camera_id: Option<String>,
    /// `true` for every fit kept; `false` (the default) for the newest of
    /// each camera.
    #[serde(default)]
    pub history: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PredictSkyArgs {
    /// The train whose camera takes the frame.
    pub train_id: String,
    /// The target's slug, or a mosaic panel's.
    pub target: String,
    /// The filter's name. Left out for a train without a filter wheel.
    #[serde(default)]
    pub filter: Option<String>,
    /// The readout mode's name. Left out for a camera without them.
    #[serde(default)]
    pub readout_mode: Option<String>,
    /// The gain. Left out for a camera without one.
    #[serde(default)]
    pub gain: Option<i32>,
    /// The offset. Left out for a camera without one.
    #[serde(default)]
    pub offset: Option<i32>,
    /// The binning as `"AxB"`. Default: `1x1`.
    #[serde(default)]
    pub binning: Option<String>,
    /// The instant, RFC 3339: the middle of an exposure, with the sky
    /// dark. Default: now.
    #[serde(default)]
    pub time: Option<String>,
}

impl PredictSkyArgs {
    fn params(self) -> ProviderResult<PredictParams> {
        let binning = binning(self.binning)?;
        let time = match self.time {
            None => Timestamp::now(),
            Some(text) => text.parse().map_err(|e| {
                ExposureModelError::Workflow(format!("time '{text}' is not an RFC 3339 time: {e}"))
            })?,
        };
        Ok(PredictParams {
            train_id: self.train_id,
            target: target_slug(&self.target)?,
            filter: self.filter,
            mode: ModeKey {
                readout_mode: self.readout_mode,
                gain: self.gain,
                offset: self.offset,
                binning,
            },
            time,
        })
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CollectHighlightsArgs {
    /// The train whose light frames are read: an
    /// `equipment.optical_trains[]` id with a camera that
    /// `characterize_mode` has measured.
    pub train_id: String,
    /// The first night whose frames count, as its `YYYY-MM-DD` night date.
    /// Default: every night. Name one once the train has another camera,
    /// telescope or filter set under the same names.
    #[serde(default)]
    pub first_night: Option<String>,
    /// The last night whose frames count, included. Default: every night.
    #[serde(default)]
    pub last_night: Option<String>,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct GetHighlightsArgs {
    /// Only the highlights of this target's or mosaic panel's slug.
    #[serde(default)]
    pub target: Option<String>,
    /// `true` for every highlight kept; `false` (the default) for the
    /// current one of each target, filter and camera mode.
    #[serde(default)]
    pub history: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ScoreFramesArgs {
    /// The train whose light frames are scored: an
    /// `equipment.optical_trains[]` id with a camera that
    /// `characterize_mode` has measured.
    pub train_id: String,
    /// The first night whose frames are scored, as its `YYYY-MM-DD` night
    /// date. Default: every night.
    #[serde(default)]
    pub first_night: Option<String>,
    /// The last night whose frames are scored, included. Default: every
    /// night.
    #[serde(default)]
    pub last_night: Option<String>,
    /// Pass over the frames whose sky has been scored, unless frames taken
    /// since, or its grade, show that one was under cloud: what is left are
    /// those, the new ones, and the ones no sky could be predicted for.
    /// Default: false, which scores every frame with a grade anew.
    #[serde(default)]
    pub only_new: bool,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct GetModelRecordArgs {
    /// Only the record of this camera of `rp`'s configuration.
    #[serde(default)]
    pub camera_id: Option<String>,
    /// Only the scores of this target's slug; a mosaic's own covers its
    /// panels.
    #[serde(default)]
    pub target: Option<String>,
    /// Only the scores in this filter.
    #[serde(default)]
    pub filter: Option<String>,
    /// The first night the record covers, as its `YYYY-MM-DD` night date.
    /// Default: every night.
    #[serde(default)]
    pub first_night: Option<String>,
    /// The last night the record covers, included. Default: every night.
    #[serde(default)]
    pub last_night: Option<String>,
    /// `true` adds each frame's scores. Default: `false`.
    #[serde(default)]
    pub frames: bool,
    /// `true` adds the recommendations kept. Default: `false`.
    #[serde(default)]
    pub recommendations: bool,
}

impl GetModelRecordArgs {
    fn params(self) -> ProviderResult<RecordParams> {
        Ok(RecordParams {
            camera_id: self.camera_id,
            target: self.target.as_deref().map(target_slug).transpose()?,
            filter: self.filter,
            first_night: night_date("first_night", self.first_night)?,
            last_night: night_date("last_night", self.last_night)?,
            frames: self.frames,
            recommendations: self.recommendations,
        })
    }
}

/// One filter of `recommend_exposures`' ratio.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct PartArgs {
    /// The filter's name.
    pub filter: String,
    /// Its parts of the total.
    pub parts: u32,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RecommendExposuresArgs {
    /// The train the target is imaged through.
    pub train_id: String,
    /// The target's slug; a mosaic's own, not a panel's.
    pub target: String,
    /// The integration over all filters, a humantime string such as
    /// `"10h"`. For a mosaic, each panel's.
    pub total: String,
    /// The filters and their parts of the total, in the order the goals are
    /// to be in.
    pub ratio: Vec<PartArgs>,
    /// The binning as `"AxB"`. Default: `1x1`.
    #[serde(default)]
    pub binning: Option<String>,
    /// The first night whose frames of the target count, as its
    /// `YYYY-MM-DD` night date. Default: every night. The sky is the
    /// current fit's, which `fit_sky_model` bounds by its own.
    #[serde(default)]
    pub first_night: Option<String>,
}

impl RecommendExposuresArgs {
    fn params(self) -> ProviderResult<AdviceParams> {
        let total = humantime::parse_duration(&self.total).map_err(|e| {
            ExposureModelError::Workflow(format!("total '{}' is not a duration: {e}", self.total))
        })?;
        Ok(AdviceParams {
            train_id: self.train_id,
            target: target_slug(&self.target)?,
            total,
            ratio: self
                .ratio
                .into_iter()
                .map(|part| Part {
                    filter: part.filter,
                    parts: part.parts,
                })
                .collect(),
            binning: binning(self.binning)?,
            first_night: night_date("first_night", self.first_night)?,
        })
    }
}

/// A `binning` parameter; `1x1` when it is left out.
fn binning(text: Option<String>) -> ProviderResult<Binning> {
    text.map_or(Ok(Binning { x: 1, y: 1 }), |text| {
        text.parse()
            .map_err(|e| ExposureModelError::Workflow(format!("binning: {e}")))
    })
}

/// The slug `target` names, as `rp` and the store spell it.
fn target_slug(target: &str) -> ProviderResult<TargetSlug> {
    TargetSlug::new(target).map_err(|e| ExposureModelError::Workflow(format!("target: {e}")))
}

/// The night a parameter `name` names by its date.
fn night_date(name: &str, text: Option<String>) -> ProviderResult<Option<Date>> {
    text.map(|text| {
        text.parse().map_err(|e| {
            ExposureModelError::Workflow(format!(
                "{name} '{text}' is not a YYYY-MM-DD night date: {e}"
            ))
        })
    })
    .transpose()
}

/// The `get_sky_fits` result.
#[derive(Debug, serde::Serialize)]
struct SkyFits {
    sky_fits: Vec<SkyFitRecord>,
}

/// The `get_highlights` result.
#[derive(Debug, serde::Serialize)]
struct Highlights {
    highlights: Vec<HighlightRecord>,
}

/// The `get_camera_modes` result.
#[derive(Debug, serde::Serialize)]
struct CameraModes {
    camera_modes: Vec<CameraModeRecord>,
}

macro_rules! tool_success {
    ($value:expr) => {
        CallToolResult::success(vec![ContentBlock::text($value.to_string())])
    };
}

macro_rules! tool_error {
    ($($arg:tt)+) => {
        CallToolResult::error(vec![ContentBlock::text(format!($($arg)+))])
    };
}

/// Serialize an outcome into the one-JSON-text-block result, or the
/// error into a tool error carrying its message.
fn finish<T: serde::Serialize>(tool: &str, outcome: ProviderResult<T>) -> CallToolResult {
    match outcome {
        Ok(value) => match serde_json::to_value(value) {
            Ok(json) => tool_success!(json),
            Err(e) => tool_error!("{tool}: failed to encode the result: {e}"),
        },
        Err(e) => {
            debug!(tool, error = %e, "tool failed");
            tool_error!("{e}")
        }
    }
}

/// `notifications/progress` for one request: the caller's token and the
/// peer to send through.
struct RmcpProgress {
    peer: Peer<RoleServer>,
    token: ProgressToken,
}

impl RmcpProgress {
    fn from_context(ctx: &RequestContext<RoleServer>) -> Arc<dyn Progress> {
        match ctx.meta.get_progress_token() {
            Some(token) => Arc::new(Self {
                peer: ctx.peer.clone(),
                token,
            }),
            None => Arc::new(NoProgress),
        }
    }
}

#[async_trait]
impl Progress for RmcpProgress {
    async fn tick(&self, progress: f64, message: String) {
        let mut param = ProgressNotificationParam::new(self.token.clone(), progress);
        param.message = Some(message);
        if let Err(e) = self.peer.notify_progress(param).await {
            debug!(error = %e, "notifications/progress could not be sent");
        }
    }
}

/// Run `body` on its own task and hand its result back; a panic in the
/// body is a tool error rather than a dropped request. The panic's text
/// stays in this service's log: the caller, on the far side of rp's
/// proxy, gets a generic message.
async fn detached<F>(tool: &str, body: F) -> std::result::Result<CallToolResult, ErrorData>
where
    F: std::future::Future<Output = CallToolResult> + Send + 'static,
{
    match tokio::spawn(body).await {
        Ok(result) => Ok(result),
        Err(e) => {
            tracing::error!(tool, error = %e, "the tool's task failed");
            Ok(tool_error!(
                "{tool}: internal error in the provider; see the exposure-model log"
            ))
        }
    }
}

/// The holder a run's own lease carries in `rp`'s refusals and listing.
const LEASE_HOLDER: &str = "exposure-model";

/// Characterize: connect to `rp`, as the active client under the run's
/// token and the cleanup client under one nothing fires, both carrying the
/// run's train lease (docs/services/exposure-model.md § The train lease).
/// A lease of the run's own is taken before anything else, renewed while
/// the run works, and released after its cleanup, on every exit.
#[expect(
    clippy::significant_drop_tightening,
    reason = "clippy counts a held rmcp Peer as a lock guard: its channel's messages can carry a tokio OwnedSemaphorePermit; holding a Peer holds no lock"
)]
async fn characterize(
    config: Arc<Config>,
    store: Arc<ExposureModelStore>,
    cancel: CancellationToken,
    progress: Arc<dyn Progress>,
    params: CharacterizeParams,
    lease_id: Option<String>,
) -> CallToolResult {
    let lease = Arc::new(RunLease::for_call(lease_id, &params.train_id, LEASE_HOLDER));
    let clients = McpClient::connect(&config, cancel)
        .await
        .map(|active| active.with_lease(lease));
    let (active, cleanup) = match clients {
        Ok(active) => {
            let cleanup = active.uncancellable();
            (active, cleanup)
        }
        Err(e) => return finish::<()>("characterize_mode", Err(e)),
    };
    let outcome = async {
        active.acquire_lease().await?;
        let rig = Rig {
            active: &active,
            cleanup: &cleanup,
        };
        let body = workflow::characterize_mode(
            rig,
            &store,
            &config.characterize,
            &params,
            progress.as_ref(),
        );
        tokio::select! {
            outcome = body => outcome,
            never = cleanup.keep_lease_renewed() => match never {},
        }
    }
    .await;
    cleanup.release_lease().await;
    finish("characterize_mode", outcome)
}

#[tool_router]
impl ExposureModelHandler {
    #[tool(
        description = "Measure what a train's camera collects at one readout mode, gain and offset, at every symmetric binning it offers or only at the binnings named ([\"1x1\"]): the bias level, the conversion gain (photon transfer), the read noise (fixed pattern included) and the usable well (the level where the response leaves its line), each per output pixel. For daylight, with the flat panel: checks the train, the camera's identity, the binnings and which settings the camera has before anything moves (rp answers no range for gain, offset or brightness: one outside the device's range fails each binning, with the cover closed); closes the train's cover; takes pairs of bias frames with the panel off and pairs of flats by its light up to past saturation, finding the exposures and dimming the panel itself; keeps each binning's record as it is measured and publishes the camera table to rp. The filter wheel stays where it is: set a broad filter first. Puts the panel off, the camera back to the settings it was at and an open cover open again, however it ends, unless another workflow holds the train by then. Reports `measured`, `failed` (a normal result: a binning fails alone), `published`, `cover_restored` and `warnings`. Runs under a train lease: the caller's lease_id, or one of its own (holder exposure-model, no mount claim), which another workflow's lease on the train refuses before anything moves. Ungated: it needs no sky."
    )]
    async fn characterize_mode(
        &self,
        Parameters(args): Parameters<CharacterizeModeArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        let lease_id = args.lease_id.clone();
        let params = match args.params() {
            Ok(params) => params,
            Err(e) => return Ok(finish::<()>("characterize_mode", Err(e))),
        };
        let config = Arc::clone(&self.config);
        let store = Arc::clone(&self.store);
        let progress = RmcpProgress::from_context(&ctx);
        detached(
            "characterize_mode",
            self.runs.track(ctx.ct.clone(), |cancel| {
                characterize(config, store, cancel, progress, params, lease_id)
            }),
        )
        .await
    }

    #[tool(
        description = "The measured camera modes: the newest record of each camera, readout mode, gain, offset and binning, or with history every measurement kept, the newest first. camera_id narrows them to one camera of rp's configuration. Reads the provider's store alone: moves nothing and calls nothing of rp's. Ungated."
    )]
    async fn get_camera_modes(
        &self,
        Parameters(args): Parameters<GetCameraModesArgs>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        let store = Arc::clone(&self.store);
        detached("get_camera_modes", async move {
            let outcome = async {
                let mut camera_modes = if args.history {
                    store.history().await?
                } else {
                    store.current().await?
                };
                if let Some(camera_id) = args.camera_id {
                    camera_modes.retain(|record| record.camera_id == camera_id);
                }
                Ok(CameraModes { camera_modes })
            }
            .await;
            finish("get_camera_modes", outcome)
        })
        .await
    }

    #[tool(
        description = "Fit the sky model to the light frames rp has recorded of a train: how bright the dark sky is per target, filter and camera mode (e-/s per output pixel at airmass 1), how fast it brightens toward the horizon, and how much moonlight adds per filter (Krisciunas & Schaefer's moonlit sky, fitted). Reads rp's list_frames; needs the camera's modes measured by characterize_mode, frames whose background rp measured, and 3 clear frames of a target with the Moon down for its dark level. Leaves out a frame taken through cloud, by the sky temperature, by the background of the frames around it, or by its grade (grade_frames) where it has one. first_night and last_night (YYYY-MM-DD) bound the frames. Keeps the fit and publishes it to rp. Returns what it found, frames (read, used, moonlit, and left_out with the reasons), residuals, `published` and `warnings`. Arithmetic on records: moves nothing, takes no train lease and runs beside an imaging run. Runs only when it is called. Ungated."
    )]
    async fn fit_sky_model(
        &self,
        Parameters(args): Parameters<FitSkyModelArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        let config = Arc::clone(&self.config);
        let store = Arc::clone(&self.store);
        detached(
            "fit_sky_model",
            self.runs.track(ctx.ct.clone(), |cancel| async move {
                let outcome = async {
                    let params = FitParams {
                        train_id: args.train_id,
                        first_night: night_date("first_night", args.first_night)?,
                        last_night: night_date("last_night", args.last_night)?,
                    };
                    let rp = McpClient::connect(&config, cancel).await?;
                    sky::fit_sky_model(&rp, &store, (&config.sky, &config.grading), params).await
                }
                .await;
                finish("fit_sky_model", outcome)
            }),
        )
        .await
    }

    #[tool(
        description = "Grade a train's light frames: what each measures against the frames taken with it, recorded in the frame's document through rp's record_grading, which judges it at its target's thresholds and counts a rejected frame no longer toward its goal, and written into the frame's FITS header. A grade holds the transparency by the guide stars' flux, the background's rise over the darker frames around it, the HFR against the frames around it, the star count against the best night of its kind, and the frame's worth in a stack. Reads every frame rp lists of the train; first_night and last_night (YYYY-MM-DD) bound the nights that are graded, each whole, and only_new passes over the nights graded already. Needs no measured camera mode, but without one of a frame's settings the frame has no background rise and no worth, and only_new takes its night again once there is one, as it does a night with a frame whose FITS header could not be written. Returns nights, frames (read, held, graded, left_out and failed with the reasons), verdicts (good, rejected), fits_headers (the frames whose FITS header took the grade: written, behind, unreserved, unconfirmed), failing (per metric), without (how many lack each figure) and background_against_transparency, the frames rejected on the background whose transparency passes. Records one frame after the other, with progress; a cancelled call leaves the grades it has recorded. Arithmetic on records: moves nothing, takes no train lease and runs beside an imaging run. Runs only when it is called. Ungated."
    )]
    async fn grade_frames(
        &self,
        Parameters(args): Parameters<GradeFramesArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        let config = Arc::clone(&self.config);
        let store = Arc::clone(&self.store);
        let progress = RmcpProgress::from_context(&ctx);
        detached(
            "grade_frames",
            self.runs.track(ctx.ct.clone(), |cancel| async move {
                // Moved whole: a field of it that is `Copy` would be borrowed.
                let args = args;
                let outcome = async {
                    let params = GradeParams {
                        train_id: args.train_id,
                        first_night: night_date("first_night", args.first_night)?,
                        last_night: night_date("last_night", args.last_night)?,
                        only_new: args.only_new,
                    };
                    let rp = McpClient::connect(&config, cancel).await?;
                    let blocks = &config.grading;
                    grading::grade_frames(&rp, &store, blocks, params, progress.as_ref()).await
                }
                .await;
                finish("grade_frames", outcome)
            }),
        )
        .await
    }

    #[tool(
        description = "The sky fits kept: the newest of each camera, which is the one published to rp, or with history every one, the newest first, each as fit_sky_model answered it. camera_id narrows them to one camera of rp's configuration. Reads the provider's store alone: moves nothing and calls nothing of rp's. Ungated."
    )]
    async fn get_sky_fits(
        &self,
        Parameters(args): Parameters<GetSkyFitsArgs>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        let store = Arc::clone(&self.store);
        detached("get_sky_fits", async move {
            let outcome = async {
                let mut sky_fits = if args.history {
                    store.sky_fits().await?
                } else {
                    store.current_sky_fits().await?
                };
                if let Some(camera_id) = args.camera_id {
                    sky_fits.retain(|fit| fit.camera_id == camera_id);
                }
                Ok(SkyFits { sky_fits })
            }
            .await;
            finish("get_sky_fits", outcome)
        })
        .await
    }

    #[tool(
        description = "What the newest sky fit of a train's camera says a frame's sky is, in e-/s per output pixel: sky_e_per_s, and in it dark_e_per_s and moonlight_e_per_s, for a target (a target's slug or a mosaic panel's) in a filter at a readout_mode, gain, offset and binning, at a time (RFC 3339, now by default). Says where the Moon stands and what the answer rests on: the target's own dark level (basis target, with its frames) or the typical one of the filter and mode (basis typical, with its targets), and the fit's time and frames. An error, not a guess, without a fit, without a dark level in the filter and mode, with the target below the horizon, with the Sun above predict.max_sun_altitude_degrees of the provider's config (-17 by default: the model knows only the night sky, so by day name a time of the night, which get_night answers), and with the Moon up in a filter without a moonlight scale. Moves nothing. Ungated."
    )]
    async fn predict_sky(
        &self,
        Parameters(args): Parameters<PredictSkyArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        let config = Arc::clone(&self.config);
        let store = Arc::clone(&self.store);
        detached(
            "predict_sky",
            self.runs.track(ctx.ct.clone(), |cancel| async move {
                let outcome = async {
                    let params = args.params()?;
                    let rp = McpClient::connect(&config, cancel).await?;
                    sky::predict_sky(&rp, &store, &config.predict, params).await
                }
                .await;
                finish("predict_sky", outcome)
            }),
        )
        .await
    }

    #[tool(
        description = "Take how bright each target's brightest region is, its highlight, from the light frames rp has recorded of a train: e-/s per output pixel over the sky, per target, filter and camera mode, a mosaic's the largest of its panels'. Reads the target_highlight rp measured on each frame, through list_frames; needs the camera's modes measured by characterize_mode. The figure is the 90th percentile of the frames; at_least says that the good ones clipped, so the target may be brighter. A frame whose peak is no clearer than its noise does not count. first_night and last_night (YYYY-MM-DD) bound the frames. Keeps what is new and publishes it to rp, whose planner keeps a sub from clipping the target with it. Returns highlights, frames (read, used, and left_out with the reasons), `published` and `warnings`. Arithmetic on records: moves nothing, takes no train lease and runs beside an imaging run. Runs only when it is called. Ungated."
    )]
    async fn collect_highlights(
        &self,
        Parameters(args): Parameters<CollectHighlightsArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        let config = Arc::clone(&self.config);
        let store = Arc::clone(&self.store);
        detached(
            "collect_highlights",
            self.runs.track(ctx.ct.clone(), |cancel| async move {
                let outcome = async {
                    let params = FitParams {
                        train_id: args.train_id,
                        first_night: night_date("first_night", args.first_night)?,
                        last_night: night_date("last_night", args.last_night)?,
                    };
                    let rp = McpClient::connect(&config, cancel).await?;
                    highlights::collect_highlights(&rp, &store, params).await
                }
                .await;
                finish("collect_highlights", outcome)
            }),
        )
        .await
    }

    #[tool(
        description = "The targets' highlights kept: the current one of each target, filter and camera mode, which is the one published to rp, or with history every one, the newest first. A measured one (basis measured) carries the document_ids of the frames it rests on, an estimated one (basis catalogue) the catalogue figures and the flux scale it was worked out from. target narrows them to one target's or mosaic panel's slug. Reads the provider's store alone: moves nothing and calls nothing of rp's. Ungated."
    )]
    async fn get_highlights(
        &self,
        Parameters(args): Parameters<GetHighlightsArgs>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        let store = Arc::clone(&self.store);
        detached("get_highlights", async move {
            let outcome = async {
                let mut highlights = if args.history {
                    store.highlights().await?
                } else {
                    store.current_highlights().await?
                };
                if let Some(target) = args.target {
                    let target = target_slug(&target)?;
                    highlights.retain(|record| record.target == target.as_str());
                }
                Ok(Highlights { highlights })
            }
            .await;
            finish("get_highlights", outcome)
        })
        .await
    }

    #[tool(
        description = "Recommend a target's goals for a total integration (humantime) and a ratio across filters, [{filter, parts}]: writes no goal; pass the ones you accept to rp's set_goals, which takes them as they are and replaces the target's. Per filter: its share as a time goal, in the camera mode with the lowest read noise that keeps the target unclipped, with a fallback_sub, the shortest of the camera's dark_exposures whose sky swamps the read noise, for the sky the filter is typically imaged under; and a goal of short frames for the stars that sub clips. Says what each rests on: sky (basis target or typical), swamp_factor and read_noise_adds, highlight (basis measured on the target's frames, or a cautious catalogue estimate, which only a galaxy or a globular cluster has; null when nothing says how bright it is) with well_fill and clips_after, stars, overhead, and reasons, one line each. A filter without a sky in the fit gets its share and no goals. Needs characterize_mode, fit_sky_model and the camera's dark_exposures. Keeps the target's highlights and publishes them to rp. Moves nothing. Ungated."
    )]
    async fn recommend_exposures(
        &self,
        Parameters(args): Parameters<RecommendExposuresArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        let config = Arc::clone(&self.config);
        let store = Arc::clone(&self.store);
        detached(
            "recommend_exposures",
            self.runs.track(ctx.ct.clone(), |cancel| async move {
                let outcome = async {
                    let params = args.params()?;
                    let rp = McpClient::connect(&config, cancel).await?;
                    advice::recommend_exposures(&rp, &store, &config.recommend, params).await
                }
                .await;
                finish("recommend_exposures", outcome)
            }),
        )
        .await
    }

    #[tool(
        description = "Score the provider's predictions against the light frames rp has recorded of a train: each frame's sky, its target's brightest region and its clipped stars, against the sky fit, the highlight, the catalogue estimate and the recommendation that stood when the frame was taken. A frame older than the first fit is held against that one, marked in_sample. Also holds what was known of each target against its first frames: whether they clipped it at the subs taken, how far its catalogue estimate was from what they measured, and the camera mode and sub each would have chosen. Scores a frame once it has a grade (grade_frames) and counts the others as ungraded; one its grade reads cloud in has no score of its sky or stars. first_night and last_night (YYYY-MM-DD) bound the frames; scoring a night again replaces its scores, and only_new passes over the frames whose sky has been scored, unless frames taken since, or its grade, show that one was under cloud. Returns frames (read, kept, new, held, ungraded), and for sky, highlights and stars how many were scored and left_out with the reasons. Read them with get_model_record. Arithmetic on records: moves nothing, publishes nothing, takes no train lease and runs beside an imaging run. Runs only when it is called. Ungated."
    )]
    async fn score_frames(
        &self,
        Parameters(args): Parameters<ScoreFramesArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        let config = Arc::clone(&self.config);
        let store = Arc::clone(&self.store);
        detached(
            "score_frames",
            self.runs.track(ctx.ct.clone(), |cancel| async move {
                // Moved whole: a field of it that is `Copy` would be borrowed.
                let args = args;
                let outcome = async {
                    let params = ScoreParams {
                        frames: FitParams {
                            train_id: args.train_id,
                            first_night: night_date("first_night", args.first_night)?,
                            last_night: night_date("last_night", args.last_night)?,
                        },
                        only_new: args.only_new,
                    };
                    let rp = McpClient::connect(&config, cancel).await?;
                    let blocks = (&config.sky, &config.grading, &config.recommend);
                    score::score_frames(&rp, &store, blocks, params).await
                }
                .await;
                finish("score_frames", outcome)
            }),
        )
        .await
    }

    #[tool(
        description = "How far the provider's predictions were from the frames that followed, from the scores score_frames keeps, one record per camera. Every ratio is measured over predicted. sky (out_of_sample, and in_sample for frames older than the first fit), recommended_sky, highlights (measured: against the target's earlier frames; catalogue: against the estimate) and stars each give all, by_filter, by_target, by_kind and by_night, with frames, median_ratio, scatter_ln and the worst frame; by_night shows a drift. highlights also counts the frames left_out by reason, and names the targets never_measured. first_frames holds each target's first night, those with a catalogue estimate apart from those without, by kind of target and by filter: how many clipped at the subs taken (clipped of seen), median_ratio against the estimate, and how many would have been imaged at another rung had their brightness been known (rung_differs), would_clip or would_miss_swamp. camera_id, target, filter, first_night and last_night narrow it; frames adds each frame's scores, recommendations the ones kept. Reads the provider's store alone: moves nothing and calls nothing of rp's. Ungated."
    )]
    async fn get_model_record(
        &self,
        Parameters(args): Parameters<GetModelRecordArgs>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        let store = Arc::clone(&self.store);
        detached("get_model_record", async move {
            let outcome = async { record::get_model_record(&store, &args.params()?).await }.await;
            finish("get_model_record", outcome)
        })
        .await
    }
}

#[tool_handler]
#[expect(
    clippy::unused_async_trait_impl,
    reason = "the tool_handler expansion writes async trait methods whose bodies have no awaits"
)]
impl rmcp::handler::server::ServerHandler for ExposureModelHandler {
    // `InitializeResult`, not rmcp's deprecated `ServerInfo` alias for it:
    // docs/workspace.md § "Name rmcp's initialize types, not its aliases".
    fn get_info(&self) -> InitializeResult {
        let mut info = InitializeResult::default();
        info.capabilities = ServerCapabilities::builder().enable_tools().build();
        // The literal, not `CARGO_PKG_NAME`: rp logs providers by this
        // name, and Bazel builds the library under its crate name.
        info.server_info = Implementation::new("exposure-model", env!("CARGO_PKG_VERSION"));
        info.instructions = Some(
            "Exposure model provider for rp: characterize_mode measures what a train's camera \
             collects at one readout mode, gain and offset, in daylight behind the closed cover \
             and the lit panel; grade_frames measures each light frame against the others and \
             records its grade in rp; fit_sky_model fits the sky's brightness, moonlight included, to \
             the light frames rp has recorded, and predict_sky answers from the fit; \
             collect_highlights takes how bright the targets are from those frames. The modes, the \
             fit and the highlights are published to rp; get_camera_modes, get_sky_fits and get_highlights read them. \
             recommend_exposures proposes a target's goals from them; score_frames holds the \
             frames against what was predicted of them, and get_model_record reads the scores."
                .to_owned(),
        );
        info
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::store::tests::record;

    fn handler() -> ExposureModelHandler {
        let config = crate::config::parse_config(
            r#"{ "mcp_server_url": "http://127.0.0.1:1/mcp" }"#,
            "test",
        )
        .unwrap();
        ExposureModelHandler::new(Arc::new(config), Arc::new(ExposureModelStore::in_memory()))
    }

    #[tokio::test]
    async fn the_catalog_is_the_eleven_tools() {
        let mut names = handler().tool_names();
        names.sort();
        assert_eq!(
            names,
            [
                "characterize_mode",
                "collect_highlights",
                "fit_sky_model",
                "get_camera_modes",
                "get_highlights",
                "get_model_record",
                "get_sky_fits",
                "grade_frames",
                "predict_sky",
                "recommend_exposures",
                "score_frames"
            ]
        );
    }

    fn predict_args() -> PredictSkyArgs {
        serde_json::from_value(serde_json::json!({ "train_id": "main", "target": "m31" })).unwrap()
    }

    #[test]
    fn a_prediction_is_of_now_at_one_by_one_unless_told() {
        let before = Timestamp::now();
        let params = predict_args().params().unwrap();
        assert_eq!(params.mode.binning, Binning { x: 1, y: 1 });
        assert!(params.time >= before);
        let params = PredictSkyArgs {
            binning: Some("2x2".to_owned()),
            time: Some("2026-01-18T06:00:00Z".to_owned()),
            ..predict_args()
        }
        .params()
        .unwrap();
        assert_eq!(params.mode.to_string(), "2x2");
        assert_eq!(params.time.to_string(), "2026-01-18T06:00:00Z");
    }

    #[test]
    fn a_binning_time_or_night_that_does_not_parse_is_refused_naming_it() {
        let refusal = |args: PredictSkyArgs| args.params().unwrap_err().to_string();
        let message = refusal(PredictSkyArgs {
            binning: Some("two".to_owned()),
            ..predict_args()
        });
        assert!(message.starts_with("binning: "), "{message}");
        let message = refusal(PredictSkyArgs {
            time: Some("tonight".to_owned()),
            ..predict_args()
        });
        assert!(
            message.starts_with("time 'tonight' is not an RFC 3339 time"),
            "{message}"
        );
        let message = night_date("first_night", Some("last night".to_owned()))
            .unwrap_err()
            .to_string();
        assert!(
            message.starts_with("first_night 'last night' is not a YYYY-MM-DD night date"),
            "{message}"
        );
        assert_eq!(night_date("first_night", None).unwrap(), None);
    }

    fn recommend_args(total: &str) -> RecommendExposuresArgs {
        serde_json::from_value(serde_json::json!({
            "train_id": "main", "target": "m31", "total": total,
            "ratio": [{ "filter": "L", "parts": 4 }]
        }))
        .unwrap()
    }

    #[test]
    fn a_recommendation_is_of_a_total_at_one_by_one_unless_told() {
        let params = recommend_args("7h 30m").params().unwrap();
        assert_eq!(params.total.as_secs(), 27_000);
        assert_eq!(params.binning, Binning { x: 1, y: 1 });
        assert_eq!(params.first_night, None);
        assert_eq!(params.ratio[0].parts, 4);
        let err = recommend_args("4 parsecs").params().unwrap_err();
        assert!(
            err.to_string()
                .starts_with("total '4 parsecs' is not a duration"),
            "{err}"
        );
    }

    /// `rp` finds a row by its slug in any case, and names it in lower case.
    #[tokio::test]
    async fn a_slug_is_taken_as_rp_and_the_store_spell_it() {
        let args = PredictSkyArgs {
            target: "M31".to_owned(),
            ..predict_args()
        };
        assert_eq!(args.params().unwrap().target.as_str(), "m31");
        let mut args = recommend_args("4h");
        args.target = "M31--P2".to_owned();
        assert_eq!(args.params().unwrap().target.as_str(), "m31--p2");
        let mut args = recommend_args("4h");
        args.target = "M 31".to_owned();
        let message = args.params().unwrap_err().to_string();
        assert!(message.starts_with("target: "), "{message}");

        let handler = handler();
        let kept = serde_json::from_value(serde_json::json!({
            "camera_id": "main-cam", "unique_id": "cam-1", "target": "m31", "filter": "L",
            "binning": "1x1", "peak_e_per_s": 129.0, "basis": "measured", "frames": 1,
            "at_least": false, "documents": [], "made_at": "2026-12-28T08:00:00Z"
        }))
        .unwrap();
        handler.store.put_highlights(vec![kept]).await.unwrap();
        let asked = GetHighlightsArgs {
            target: Some("M31".to_owned()),
            history: false,
        };
        let result = handler.get_highlights(Parameters(asked)).await.unwrap();
        assert!(result.content[0].as_text().unwrap().text.contains("129"));
    }

    #[tokio::test]
    async fn get_model_record_answers_an_empty_store_with_none_and_names_a_bad_argument() {
        let args = |value| Parameters(serde_json::from_value(value).unwrap());
        let handler = handler();
        let text = |result: CallToolResult| result.content[0].as_text().unwrap().text.clone();
        let result = handler
            .get_model_record(args(serde_json::json!({ "target": "M31" })))
            .await
            .unwrap();
        assert_eq!(text(result), r#"{"records":[]}"#);
        for (bad, begins) in [
            (serde_json::json!({ "target": "M 31" }), "target: "),
            (
                serde_json::json!({ "last_night": "today" }),
                "last_night 'today' is not a YYYY-MM-DD night date",
            ),
        ] {
            let message = text(handler.get_model_record(args(bad)).await.unwrap());
            assert!(message.contains(begins), "{message}");
        }
    }

    #[tokio::test]
    async fn get_highlights_answers_an_empty_store_with_none() {
        let result = handler()
            .get_highlights(Parameters(GetHighlightsArgs::default()))
            .await
            .unwrap();
        assert_eq!(
            result.content[0].as_text().unwrap().text,
            r#"{"highlights":[]}"#
        );
    }

    #[tokio::test]
    async fn characterize_mode_requires_train_id_alone() {
        let handler = handler();
        let tool = handler
            .tool_router
            .list_all()
            .into_iter()
            .find(|tool| tool.name == "characterize_mode")
            .unwrap();
        assert_eq!(
            tool.input_schema["required"],
            serde_json::json!(["train_id"])
        );
    }

    fn characterize_args(binnings: serde_json::Value) -> CharacterizeModeArgs {
        serde_json::from_value(serde_json::json!({ "train_id": "main", "binnings": binnings }))
            .unwrap()
    }

    #[test]
    fn characterize_mode_takes_its_binnings_as_its_result_spells_them() {
        let params = characterize_args(serde_json::json!(["1x1", "2x2"]))
            .params()
            .unwrap();
        assert_eq!(
            params.binnings,
            Some(vec![Binning { x: 1, y: 1 }, Binning { x: 2, y: 2 }])
        );
        let params = characterize_args(serde_json::Value::Null).params().unwrap();
        assert_eq!(params.binnings, None);
    }

    #[test]
    fn binnings_that_do_not_parse_are_refused_naming_the_parameter() {
        let err = characterize_args(serde_json::json!(["1x1", "two"]))
            .params()
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            r#"binnings: invalid binning "two": expected "AxB", e.g. "1x1""#
        );
    }

    /// The gains `get_camera_modes` answers for `args`.
    async fn gains(handler: &ExposureModelHandler, args: GetCameraModesArgs) -> Vec<i64> {
        let result = handler.get_camera_modes(Parameters(args)).await.unwrap();
        let value: serde_json::Value =
            serde_json::from_str(&result.content[0].as_text().unwrap().text).unwrap();
        value["camera_modes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|mode| mode["gain"].as_i64().unwrap())
            .collect()
    }

    #[tokio::test]
    async fn get_camera_modes_reads_the_newest_or_all_of_one_camera_or_all() {
        let handler = handler();
        for measurement in [
            record(56, "2026-12-28T08:00:00Z"),
            record(56, "2026-12-28T12:00:00Z"),
            record(0, "2026-12-28T12:00:00Z"),
        ] {
            handler.store.put(measurement).await.unwrap();
        }
        let args = |camera_id: Option<&str>, history| GetCameraModesArgs {
            camera_id: camera_id.map(str::to_owned),
            history,
        };
        assert_eq!(gains(&handler, args(None, false)).await, [0, 56]);
        assert_eq!(
            gains(&handler, args(Some("main-cam"), true)).await,
            [0, 56, 56]
        );
        assert_eq!(
            gains(&handler, args(Some("guide-cam"), true)).await,
            Vec::<i64>::new()
        );
    }

    #[tokio::test]
    async fn get_sky_fits_answers_an_empty_store_with_no_fits() {
        let result = handler()
            .get_sky_fits(Parameters(GetSkyFitsArgs::default()))
            .await
            .unwrap();
        assert_ne!(result.is_error, Some(true));
        assert_eq!(
            result.content[0].as_text().unwrap().text,
            r#"{"sky_fits":[]}"#
        );
    }

    #[test]
    fn finish_encodes_an_outcome_as_one_json_block_and_an_error_as_its_message() {
        let ok = finish("t", Ok(serde_json::json!({ "n": 1 })));
        assert_ne!(ok.is_error, Some(true));
        let text = ok.content[0].as_text().unwrap().text.clone();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&text).unwrap()["n"],
            1
        );

        let failed = finish::<()>(
            "t",
            Err(ExposureModelError::Workflow("no such train".into())),
        );
        assert_eq!(failed.is_error, Some(true));
        assert_eq!(failed.content[0].as_text().unwrap().text, "no such train");
    }

    #[tokio::test]
    async fn get_info_advertises_tools() {
        let info = rmcp::handler::server::ServerHandler::get_info(&handler());
        assert!(info.capabilities.tools.is_some());
        assert_eq!(info.server_info.name, "exposure-model");
    }
}
