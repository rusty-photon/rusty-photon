//! The MCP server half: the eight focus tools `rp` aggregates.
//!
//! docs/services/focus-model.md § Tools for the contracts. Progress is
//! relayed as `notifications/progress` and cancellation honoured
//! through the request token (§ Put-back and cancellation).
//!
//! Each tool body runs on its own task: rmcp cancels the request token
//! on `notifications/cancelled`, the workflow's active client turns
//! that into a cancelled `rp` call, and the put-back that follows runs
//! to completion whether or not the transport is still waiting for the
//! answer.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{
    CallToolResult, ContentBlock, ErrorData, Implementation, InitializeResult,
    ProgressNotificationParam, ProgressToken, ServerCapabilities,
};
use rmcp::service::{Peer, RequestContext};
use rmcp::{tool, tool_handler, tool_router, RoleServer};
use schemars::JsonSchema;
use serde::Deserialize;
use tokio_util::sync::CancellationToken;
use tracing::debug;

use crate::calibration;
use crate::config::Config;
use crate::error::Result as FocusResult;
use crate::mcp_client::McpClient;
use crate::offsets::{self, OffsetsParams};
use crate::store::FocusStore;
use crate::workflow::{self, Center, FocusTrainParams, NoProgress, Progress, Rig};

/// The default number of runs `get_focus_runs` answers with.
const DEFAULT_RUN_LIMIT: usize = 20;

/// The rmcp handler: the config, the store and the tool router. rmcp
/// clones it per connection, so the shared parts sit behind `Arc`s.
#[derive(Clone)]
pub struct FocusHandler {
    config: Arc<Config>,
    store: Arc<FocusStore>,
    /// Held for the length of a `focus_train` call. The provider
    /// drives one observatory's focuser, wheel, camera and guider, so
    /// two sweeps at once would measure each other's moves and put
    /// each other's focuser back; the reads stay concurrent.
    focusing: Arc<tokio::sync::Mutex<()>>,
    tool_router: ToolRouter<Self>,
}

impl FocusHandler {
    #[must_use]
    pub fn new(config: Arc<Config>, store: Arc<FocusStore>) -> Self {
        Self {
            config,
            store,
            focusing: Arc::new(tokio::sync::Mutex::new(())),
            tool_router: Self::tool_router(),
        }
    }

    /// Claim the one focus run this provider runs at a time; `None`
    /// while another call holds it.
    fn claim_focus(&self) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        Arc::clone(&self.focusing).try_lock_owned().ok()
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
#[serde(deny_unknown_fields)]
pub struct FocusTrainArgs {
    /// An `equipment.optical_trains[]` id.
    pub train_id: String,
    /// The filter to focus through; default the one in the path. Must
    /// be absent on a train without a wheel.
    #[serde(default)]
    pub filter: Option<String>,
    /// The target to re-centre after a sweep through the guide camera,
    /// before guiding starts again: `rp`'s `center_on_target`
    /// arguments. Unused when the call stops no guide run.
    #[serde(default)]
    pub center: Option<Center>,
    /// The caller's `rp` train lease: every call of the run carries
    /// it, and the run takes and releases no lease of its own. Without
    /// one the run takes a lease of its own on every train it reaches,
    /// claiming the mount, before anything moves, and releases it when
    /// it has ended.
    #[serde(default)]
    pub lease_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DetermineFilterOffsetsArgs {
    /// An `equipment.optical_trains[]` id.
    pub train_id: String,
    /// The filters to measure; default every name on the wheel.
    #[serde(default)]
    pub filters: Option<Vec<String>>,
    /// The filter the others are measured against; default the
    /// record's reference when the list holds it, else the first of
    /// the list.
    #[serde(default)]
    pub reference: Option<String>,
    /// How many times to walk the list; default 2, at most 5.
    #[serde(default)]
    pub rounds: Option<u32>,
    /// The target to re-centre after the procedure on a guiding train,
    /// before guiding starts again: `rp`'s `center_on_target`
    /// arguments. Unused when the call stops no guide run.
    #[serde(default)]
    pub center: Option<Center>,
    /// The caller's `rp` train lease: every call of the run carries
    /// it, and the run takes and releases no lease of its own. Without
    /// one the run takes a lease of its own on every train it reaches,
    /// claiming the mount, before anything moves, and releases it when
    /// it has ended.
    #[serde(default)]
    pub lease_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TrainAndFilterArgs {
    /// An `equipment.optical_trains[]` id.
    pub train_id: String,
    /// One wheel filter name; default the one in the path.
    #[serde(default)]
    pub filter: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TrainArgs {
    /// An `equipment.optical_trains[]` id.
    pub train_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CalibrateTemperatureArgs {
    /// An `equipment.optical_trains[]` id.
    pub train_id: String,
    /// Fit only the runs recorded at or after this instant, an RFC 3339
    /// timestamp with its offset such as `2026-11-30T00:00:00Z`: the
    /// cut-off for a mechanical change to the train that moved focus at
    /// the same temperature. Default every run the record holds.
    #[serde(default)]
    pub since: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetFocusRunsArgs {
    /// An `equipment.optical_trains[]` id.
    pub train_id: String,
    /// How many runs to answer with, newest first; default 20.
    #[serde(default)]
    pub limit: Option<usize>,
    /// Restrict the history to one filter's runs.
    #[serde(default)]
    pub filter: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetFocusOffsetsArgs {
    /// An `equipment.optical_trains[]` id.
    pub train_id: String,
    /// The filter every offset is measured from; it maps to 0.
    pub reference: String,
    /// Filter name to steps relative to the reference.
    pub offsets: BTreeMap<String, i32>,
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

/// Serialize a workflow outcome into the one-JSON-text-block result, or
/// the error into a tool error carrying its message.
fn finish<T: serde::Serialize>(tool: &str, outcome: FocusResult<T>) -> CallToolResult {
    match outcome {
        Ok(value) => match serde_json::to_value(value) {
            Ok(json) => tool_success!(json),
            Err(e) => tool_error!("{tool}: failed to encode the result: {e}"),
        },
        Err(e) => {
            debug!(tool, error = %e, "tool failed");
            tool_error!("{}", e.tool_message())
        }
    }
}

/// `notifications/progress` for one request: the caller's token and the
/// peer to send through. `None` when the caller sent no `progressToken`.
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
    async fn tick(&self, progress: f64, total: Option<f64>, message: String) {
        let mut param = ProgressNotificationParam::new(self.token.clone(), progress);
        param.total = total;
        param.message = Some(message);
        if let Err(e) = self.peer.notify_progress(param).await {
            debug!(error = %e, "notifications/progress could not be sent");
        }
    }
}

/// What a tool body needs, owned, so it can run on its own task.
struct Run {
    config: Arc<Config>,
    store: Arc<FocusStore>,
    cancel: CancellationToken,
    progress: Arc<dyn Progress>,
}

impl Run {
    fn new(handler: &FocusHandler, ctx: &RequestContext<RoleServer>) -> Self {
        Self {
            config: Arc::clone(&handler.config),
            store: Arc::clone(&handler.store),
            cancel: ctx.ct.clone(),
            progress: RmcpProgress::from_context(ctx),
        }
    }

    /// Connect to `rp` for this run: the active client under the
    /// request token, and the put-back client under one nothing fires.
    async fn connect(&self) -> FocusResult<(McpClient, McpClient)> {
        let active = McpClient::connect(&self.config, self.cancel.clone()).await?;
        let cleanup = active.uncancellable();
        Ok((active, cleanup))
    }
}

/// Run `body` on its own task and hand its result back; a panic in the
/// body is a tool error rather than a dropped request. The panic's text
/// stays in this service's log — the caller, on the far side of rp's
/// proxy, gets a generic message.
async fn detached<F>(tool: &str, body: F) -> std::result::Result<CallToolResult, ErrorData>
where
    F: std::future::Future<Output = CallToolResult> + Send + 'static,
{
    match tokio::spawn(body).await {
        Ok(result) => Ok(result),
        Err(e) => {
            tracing::error!(tool, error = %e, "the run task failed");
            Ok(tool_error!(
                "{tool}: internal error in the provider; see the focus-model log"
            ))
        }
    }
}

#[tool_router]
impl FocusHandler {
    #[tool(
        description = "Focus an optical train: sizes the V-curve sweep from the train's optics and the filter's wavelength, predicts the start from the remembered focus, filter offset and temperature model, moves there, walks the sweep through rp's move_focuser / capture / measure_stars, gates sparse samples, fits, confirms the vertex with a fresh frame and retries a failed fit — the grid shifted toward focus when the samples say it lies past one end of them (a monotonic curve that lost no frames past the end its lowest sample sits nearer, or stars that ran out on one side only while the samples that kept them fall strictly toward the other), centred on the vertex the fit extrapolated past that end, at most three half widths from the centre that failed, or half a width when the fit placed none there; the same grid otherwise. Pauses guide corrections around a guide-coupled focuser and resumes after. A sweep that fails after every attempt puts the focuser back where the call found it. Every run — confirmed, fallback or failed — is recorded with its curve points and an attempts log naming why each failed attempt failed and what the sweep did next. Every call walks rp's refocus plan for the train, each step a capture sweep of its focuser through its run train's camera: an imaging train's own focuser; on a guiding train, its own focuser through the guide camera, a focuser it shares with the imaging train being left to the imaging train's runs (rp refuses the plan of a guiding train with no focuser of its own). The result is the imaging step's when the walk has one, with steps listing every sweep. Before a sweep through the guide camera it stops whatever the guider runs (a stats read that fails refuses the call before that sweep moves anything); after the walk, when it stopped a guide run, it re-centres the target with center (rp's center_on_target arguments) and starts guiding again, on a walk that focused and on one that failed, but not on a cancelled one; a re-centre that fails leaves guiding stopped. Every run runs under one rp train lease: lease_id, the caller's, which every call carries, or else a lease of its own on every train the run reaches, the guiding train when the run may pause or stop guiding, and center's train, claiming the mount, taken before anything pauses or moves and released after the re-centre and the start; another workflow's lease refuses that acquire before anything moves. Gated: the re-centre moves the mount."
    )]
    async fn focus_train(
        &self,
        Parameters(args): Parameters<FocusTrainArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        let Some(busy) = self.claim_focus() else {
            return Ok(tool_error!(
                "a focus run is already in progress; wait for it to finish or cancel it"
            ));
        };
        let run = Run::new(self, &ctx);
        let params = FocusTrainParams {
            train_id: args.train_id,
            filter: args.filter,
            center: args.center,
            lease_id: args.lease_id,
        };
        detached("focus_train", async move {
            // Dropped with the task, so the next call waits for the
            // put-back too, not only for the last frame.
            let _busy = busy;
            let (active, cleanup) = match run.connect().await {
                Ok(pair) => pair,
                Err(e) => return tool_error!("{}", e.tool_message()),
            };
            let rig = Rig {
                active: &active,
                cleanup: &cleanup,
            };
            let outcome =
                workflow::focus_train(rig, &run.store, &run.config, &params, run.progress.as_ref())
                    .await;
            finish("focus_train", outcome)
        })
        .await
    }

    #[tool(
        description = "Measure a train's per-filter focus offsets: walks the filter list in rounds, focusing the reference filter and then each other filter with the same sweep focus_train runs, and focuses the reference once more after the last round. Each filter's offset is the median of its confirmed positions minus where the reference stood when each was measured, interpolated in time between the confirmed reference sweeps either side, so focus that drifts steadily while the wheel turns does not reach the offsets; the result gives each sweep's time and each difference's drift correction. Every sweep is recorded as a run. Refuses to write an offset it never measured. A temperature coefficient fitted with offsets this run moves is dropped with them, the runs staying for a re-fit. Puts the wheel back on the filter the call found in the path and the focuser on that filter's own measured focus from this run, falling back to the position the call started at when that filter was not swept; a rig that will not go back is reported rather than raised, in the result when the call answers and beside the failure when it does not. Holds the provider's one-focus-run-at-a-time claim for the whole procedure. On a guiding train every sweep runs through the guide camera: the procedure stops whatever the guider runs before its first sweep, keeps it stopped across every sweep, and after the restore, when it stopped a guide run, re-centres the target with center (rp's center_on_target arguments) and starts guiding again, except on a cancelled call. The whole procedure runs under one rp train lease: lease_id, the caller's, or else a lease of its own on the train and center's train, claiming the mount, taken before the first sweep and released after the restore, the re-centre and the start. A guiding train whose terminal focuser an imaging train has is refused. Gated: the re-centre moves the mount."
    )]
    async fn determine_filter_offsets(
        &self,
        Parameters(args): Parameters<DetermineFilterOffsetsArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        let Some(busy) = self.claim_focus() else {
            return Ok(tool_error!(
                "a focus run is already in progress; wait for it to finish or cancel it"
            ));
        };
        let run = Run::new(self, &ctx);
        let params = OffsetsParams {
            train_id: args.train_id,
            filters: args.filters,
            reference: args.reference,
            rounds: args.rounds,
            center: args.center,
            lease_id: args.lease_id,
        };
        detached("determine_filter_offsets", async move {
            // Dropped with the task, so the next call waits for the
            // restore too, not only for the last sweep.
            let _busy = busy;
            let (active, cleanup) = match run.connect().await {
                Ok(pair) => pair,
                Err(e) => return tool_error!("{}", e.tool_message()),
            };
            let rig = Rig {
                active: &active,
                cleanup: &cleanup,
            };
            finish(
                "determine_filter_offsets",
                offsets::determine_filter_offsets(
                    rig,
                    &run.store,
                    &run.config,
                    &params,
                    run.progress.as_ref(),
                )
                .await,
            )
        })
        .await
    }

    #[tool(
        description = "Fit a train's temperature coefficient from the runs it has already recorded: the least-squares slope of focus position against temperature over every confirmed run carrying both, in focuser steps per °C, with the root-mean-square scatter of those runs about the line beside it. Sweeps and short focuses are both fitted, each kind about a line of its own with the one slope: a short focus reads a constant few steps from the sweeps around it, reported as `short_offset_steps` beside `short_runs`, and each kind's slope stands on the temperatures within it, so the span the threshold is held against is the wider of the two kinds' spans, and a kind all at one temperature is left out beside the other. Filter offsets put runs taken through different filters on one scale; runs all taken through one filter need none, a constant shifting the line without tilting it. `since` (RFC 3339 with its offset) fits only the runs recorded at or after it — the cut-off for a mechanical change to the train, such as a re-seated focuser or an added spacer, that moved focus at the same temperature and would otherwise read as temperature — counting the earlier ones in `unused` and leaving them in the record. Refuses rather than write a coefficient nothing supports: too few runs or too narrow a temperature span, each naming its threshold, and a record whose camera, focuser or filters no longer match the train. Writes the coefficient with its run count, the temperature span, the filter offsets it subtracted and its cut-off, and nothing else; a later write that moves one of those offsets drops the coefficient with them, the runs staying for a re-fit. Takes the provider's one-focus-run-at-a-time claim, since a sweep in flight is about to append the run the fit wants. Touches no device. Ungated."
    )]
    async fn calibrate_temperature(
        &self,
        Parameters(args): Parameters<CalibrateTemperatureArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        // The claim: a sweep in flight is about to append the run the
        // fit would want, and `determine_filter_offsets` is about to
        // write the offsets the fit puts the filters on one scale
        // with.
        let Some(busy) = self.claim_focus() else {
            return Ok(tool_error!(
                "a focus run is already in progress; wait for it to finish or cancel it"
            ));
        };
        let run = Run::new(self, &ctx);
        detached("calibrate_temperature", async move {
            let _busy = busy;
            let (active, _cleanup) = match run.connect().await {
                Ok(pair) => pair,
                Err(e) => return tool_error!("{}", e.tool_message()),
            };
            finish(
                "calibrate_temperature",
                calibration::calibrate_temperature(
                    &active,
                    &run.store,
                    &run.config,
                    &args.train_id,
                    args.since.as_deref(),
                )
                .await,
            )
        })
        .await
    }

    #[tool(
        description = "The sweep focus_train would run for a train and filter, without running it: step_size, half_width, points, end_ratio and source (derived, configured or mixed), the optics the derivation used, the critical focus zone in steps, the focused HFR it was sized from, and the predicted and last measured wing slopes side by side, both in pixels per 100 steps. With no filter it reads the wheel for the one in the path, and a wheel that cannot be read refuses the call; a named filter is planned without reading the wheel. Writes nothing, moves nothing. Ungated."
    )]
    async fn get_sweep_plan(
        &self,
        Parameters(args): Parameters<TrainAndFilterArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        let run = Run::new(self, &ctx);
        detached("get_sweep_plan", async move {
            let (active, _cleanup) = match run.connect().await {
                Ok(pair) => pair,
                Err(e) => return tool_error!("{}", e.tool_message()),
            };
            finish(
                "get_sweep_plan",
                workflow::get_sweep_plan(
                    &active,
                    &run.store,
                    &run.config,
                    &args.train_id,
                    args.filter.as_deref(),
                )
                .await,
            )
        })
        .await
    }

    #[tool(
        description = "What the provider remembers about a train: the identity the record is valid at, whether it is fresh, stale (naming every changed field) or empty, the reference filter and per-filter offsets, the temperature coefficient with its run count and span, the last good focus per filter, how many runs are recorded and the most recent one. The history itself is get_focus_runs. Touches no device. Ungated."
    )]
    async fn get_focus_model(
        &self,
        Parameters(args): Parameters<TrainArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        let run = Run::new(self, &ctx);
        detached("get_focus_model", async move {
            let (active, _cleanup) = match run.connect().await {
                Ok(pair) => pair,
                Err(e) => return tool_error!("{}", e.tool_message()),
            };
            finish(
                "get_focus_model",
                workflow::get_focus_model(&active, &run.store, &run.config, &args.train_id).await,
            )
        })
        .await
    }

    #[tool(
        description = "A train's focus runs, newest first, each with its outcome, prediction, fit and every curve point as the sweep measured it — including the runs that failed. limit defaults to 20 and filter restricts the list to one filter's runs; total counts them all. Touches no device. Ungated."
    )]
    async fn get_focus_runs(
        &self,
        Parameters(args): Parameters<GetFocusRunsArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        let run = Run::new(self, &ctx);
        detached("get_focus_runs", async move {
            let (active, _cleanup) = match run.connect().await {
                Ok(pair) => pair,
                Err(e) => return tool_error!("{}", e.tool_message()),
            };
            finish(
                "get_focus_runs",
                workflow::get_focus_runs(
                    &active,
                    &run.store,
                    &run.config,
                    &args.train_id,
                    args.limit.unwrap_or(DEFAULT_RUN_LIMIT),
                    args.filter.as_deref(),
                )
                .await,
            )
        })
        .await
    }

    #[tool(
        description = "Write a train's reference filter and per-filter focus offsets by hand, in focuser steps relative to the reference, which maps to 0. Every name is validated against the train's filter wheel before anything is written; a record whose identity no longer matches the train is replaced. A temperature coefficient fitted with offsets these move is dropped with them, the runs it was fitted from staying, so calibrate_temperature puts it back in one call. Refused while a focus run or an offsets procedure is in flight, because both write the same fields. Returns the model. Moves no device; a train that names a stand-in temperature sensor has its probes read first, and a sensor a sweep would refuse is refused here too. Ungated."
    )]
    async fn set_focus_offsets(
        &self,
        Parameters(args): Parameters<SetFocusOffsetsArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        // The claim, because this writes the same two fields
        // `determine_filter_offsets` writes at the end of a procedure
        // that can run for half an hour. Without it a hand-entered
        // write lands mid-procedure and the procedure's own write
        // replaces it — or drops it, reading the changed reference as
        // one to invalidate.
        let Some(busy) = self.claim_focus() else {
            return Ok(tool_error!(
                "a focus run is already in progress; wait for it to finish or cancel it"
            ));
        };
        let run = Run::new(self, &ctx);
        detached("set_focus_offsets", async move {
            let _busy = busy;
            let (active, _cleanup) = match run.connect().await {
                Ok(pair) => pair,
                Err(e) => return tool_error!("{}", e.tool_message()),
            };
            finish(
                "set_focus_offsets",
                workflow::set_focus_offsets(
                    &active,
                    &run.store,
                    &run.config,
                    &args.train_id,
                    &args.reference,
                    args.offsets,
                )
                .await,
            )
        })
        .await
    }

    #[tool(
        description = "Forget what a re-homed or re-seated focuser invalidated: drops a train's run history, its last good focus per filter and its temperature coefficient, and keeps the reference filter and the offsets, which are differences between filters. Returns what was dropped, what was kept and the model. Moves no device; a train that names a stand-in temperature sensor has its probes read first, and a sensor a sweep would refuse is refused here too. Ungated."
    )]
    async fn reset_focus_model(
        &self,
        Parameters(args): Parameters<TrainArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        // The one write that throws measurements away takes the focus
        // claim too: a sweep in flight would otherwise append its run
        // to the record the reset had just emptied.
        let Some(busy) = self.claim_focus() else {
            return Ok(tool_error!(
                "a focus run is already in progress; wait for it to finish or cancel it"
            ));
        };
        let run = Run::new(self, &ctx);
        detached("reset_focus_model", async move {
            let _busy = busy;
            let (active, _cleanup) = match run.connect().await {
                Ok(pair) => pair,
                Err(e) => return tool_error!("{}", e.tool_message()),
            };
            finish(
                "reset_focus_model",
                workflow::reset_focus_model(&active, &run.store, &run.config, &args.train_id).await,
            )
        })
        .await
    }
}

#[tool_handler]
#[expect(
    clippy::unused_async_trait_impl,
    reason = "the tool_handler expansion writes async trait methods whose bodies have no awaits"
)]
impl rmcp::handler::server::ServerHandler for FocusHandler {
    // `InitializeResult`, not rmcp's deprecated `ServerInfo` alias for it —
    // docs/workspace.md § "Name rmcp's initialize types, not its aliases".
    fn get_info(&self) -> InitializeResult {
        let mut info = InitializeResult::default();
        info.capabilities = ServerCapabilities::builder().enable_tools().build();
        // The literal, not `CARGO_PKG_NAME`: rp logs providers by this
        // name, and Bazel builds the library under its crate name.
        info.server_info = Implementation::new("focus-model", env!("CARGO_PKG_VERSION"));
        info.instructions = Some(
            "Focus tool provider for rp: focus_train sizes a V-curve sweep from an optical \
             train's optics, predicts its start from the remembered focus and runs it through \
             rp's primitives; determine_filter_offsets measures the per-filter offsets that \
             prediction uses, by focusing every filter against a reference in rounds; \
             calibrate_temperature fits the temperature term of that prediction over the \
             runs already recorded; \
             get_sweep_plan shows the sweep without running it; \
             get_focus_model and get_focus_runs read what the provider remembers; \
             set_focus_offsets and reset_focus_model write it. Address every tool by rp's \
             train_id."
                .to_owned(),
        );
        info
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::error::FocusModelError;

    fn handler() -> FocusHandler {
        let config = crate::config::parse_config(
            r#"{ "mcp_server_url": "http://127.0.0.1:1/mcp" }"#,
            "test",
        )
        .unwrap();
        let store = FocusStore::in_memory();
        FocusHandler::new(Arc::new(config), Arc::new(store))
    }

    #[tokio::test]
    async fn the_catalog_is_the_eight_focus_tools() {
        let handler = handler();
        let mut names = handler.tool_names();
        names.sort();
        assert_eq!(
            names,
            [
                "calibrate_temperature",
                "determine_filter_offsets",
                "focus_train",
                "get_focus_model",
                "get_focus_runs",
                "get_sweep_plan",
                "reset_focus_model",
                "set_focus_offsets",
            ]
        );
    }

    /// The provider describes itself to every client that connects,
    /// and a tool missing from that description is one a client has
    /// to find in the catalog alone. The catalog is the list this
    /// checks against, so a tool added later cannot drift out of it.
    #[tokio::test]
    async fn the_instructions_name_every_tool_the_provider_serves() {
        use rmcp::handler::server::ServerHandler as _;

        let handler = handler();
        let instructions = handler
            .get_info()
            .instructions
            .expect("the provider describes itself");

        for tool in handler.tool_names() {
            assert!(
                instructions.contains(&tool),
                "{tool} is missing from the provider's instructions: {instructions}"
            );
        }
    }

    /// Two sweeps at once would measure each other's moves, so the
    /// second call is refused while the first holds the claim.
    #[tokio::test]
    async fn only_one_focus_run_is_claimed_at_a_time() {
        let handler = handler();
        let first = handler.claim_focus().expect("the first claim");
        assert!(handler.claim_focus().is_none(), "a second run is refused");
        drop(first);
        assert!(handler.claim_focus().is_some(), "the claim is released");
    }

    /// A misspelled argument is a different call, not a default one:
    /// `"filtr": "Ha"` would focus through the filter in the path where
    /// the caller asked for Ha, so the call is refused instead. So is
    /// `shared`, an argument the tool does not take.
    #[test]
    fn a_misspelled_or_unknown_argument_is_refused_rather_than_ignored() {
        for (name, value) in [
            ("filtr", serde_json::json!("Ha")),
            ("shared", serde_json::json!(true)),
        ] {
            let call = serde_json::json!({ "train_id": "main", name: value });
            let err = serde_json::from_value::<FocusTrainArgs>(call).unwrap_err();
            assert!(err.to_string().contains(name), "{err}");
        }
    }

    #[test]
    fn center_carries_center_on_targets_arguments_and_refuses_a_stray_one() {
        let call = serde_json::json!({
            "train_id": "guide",
            "center": { "train_id": "main", "ra": 5.5, "dec": -5.4, "duration": "5s",
                        "tolerance_arcsec": 30.0, "max_attempts": 3 }
        });
        let args = serde_json::from_value::<FocusTrainArgs>(call).unwrap();
        let center = args.center.unwrap();
        assert_eq!(center.train_id, "main");
        assert_eq!(center.max_attempts, 3);

        let stray = serde_json::json!({
            "train_id": "guide",
            "center": { "train_id": "main", "ra": 5.5, "dec": -5.4, "duration": "5s",
                        "tolerance_arcsec": 30.0, "max_attempts": 3, "binning": 2 }
        });
        let err = serde_json::from_value::<FocusTrainArgs>(stray).unwrap_err();
        assert!(err.to_string().contains("binning"), "{err}");

        let offsets = serde_json::json!({
            "train_id": "guide",
            "center": { "train_id": "main", "ra": 1.0, "dec": 2.0, "duration": "5s",
                        "tolerance_arcsec": 30.0, "max_attempts": 3 }
        });
        let args = serde_json::from_value::<DetermineFilterOffsetsArgs>(offsets).unwrap();
        assert_eq!(args.center.unwrap().ra, 1.0);
    }

    #[test]
    fn center_without_center_on_targets_required_arguments_is_refused() {
        for missing in ["duration", "tolerance_arcsec", "max_attempts"] {
            let mut center = serde_json::json!({ "train_id": "main", "ra": 5.5, "dec": -5.4,
                "duration": "5s", "tolerance_arcsec": 30.0, "max_attempts": 3 });
            center.as_object_mut().unwrap().remove(missing);
            let call = serde_json::json!({ "train_id": "guide", "center": center });
            let err = serde_json::from_value::<FocusTrainArgs>(call.clone()).unwrap_err();
            assert!(err.to_string().contains(missing), "{err}");
            let err = serde_json::from_value::<DetermineFilterOffsetsArgs>(call).unwrap_err();
            assert!(err.to_string().contains(missing), "{err}");
        }
    }

    #[tokio::test]
    async fn every_tool_schema_requires_train_id() {
        let handler = handler();
        for tool in handler.tool_router.list_all() {
            let required = tool.input_schema["required"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            assert!(
                required.iter().any(|r| r == "train_id"),
                "{}: {required:?}",
                tool.name
            );
        }
    }

    #[tokio::test]
    async fn set_focus_offsets_requires_the_reference_and_the_offsets() {
        let handler = handler();
        let tool = handler
            .tool_router
            .list_all()
            .into_iter()
            .find(|tool| tool.name == "set_focus_offsets")
            .unwrap();
        let required: Vec<String> = tool.input_schema["required"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .filter_map(|value| value.as_str().map(str::to_owned))
            .collect();
        assert!(required.contains(&"reference".to_owned()), "{required:?}");
        assert!(required.contains(&"offsets".to_owned()), "{required:?}");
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
            Err(FocusModelError::Workflow(
                "train 'x' has no terminal focuser".into(),
            )),
        );
        assert_eq!(failed.is_error, Some(true));
        assert_eq!(
            failed.content[0].as_text().unwrap().text,
            "train 'x' has no terminal focuser"
        );
    }

    #[tokio::test]
    async fn get_info_advertises_tools() {
        let handler = handler();
        let info = rmcp::handler::server::ServerHandler::get_info(&handler);
        assert!(info.capabilities.tools.is_some());
        assert_eq!(info.server_info.name, "focus-model");
    }
}
