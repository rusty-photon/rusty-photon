//! The MCP server half: the four flats tools `rp` aggregates.
//!
//! docs/services/calibrator-flats.md § Tools for the contracts. Progress
//! is relayed as `notifications/progress` and cancellation honoured
//! through the request token (§ Cleanup and cancellation).
//!
//! Each tool body runs on its own task: rmcp cancels the request token
//! on `notifications/cancelled`, the workflow's active client turns that
//! into a cancelled `rp` call, and the cleanup that follows runs to
//! completion whether or not the transport is still waiting for the
//! answer.

use std::borrow::Cow;
use std::marker::PhantomData;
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

use rp_mcp_client::lease::RunLease;
use rp_vocabulary::Binning;

use crate::config::Config;
use crate::error::Result as FlatsResult;
use crate::mcp_client::McpClient;
use crate::store::{CaptureSettings, FlatStore};
use crate::workflow::{
    self, DeleteFlatTrainingParams, NoProgress, Progress, Rig, TakeFlatsParams, TrainFlatsParams,
};

/// The rmcp handler: the config, the store and the tool router. rmcp
/// clones it per connection, so the shared parts sit behind `Arc`s.
#[derive(Clone)]
pub struct FlatsHandler {
    config: Arc<Config>,
    store: Arc<FlatStore>,
    tool_router: ToolRouter<Self>,
}

impl FlatsHandler {
    #[must_use]
    pub fn new(config: Arc<Config>, store: Arc<FlatStore>) -> Self {
        Self {
            config,
            store,
            tool_router: Self::tool_router(),
        }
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

/// The schema of an argument that is required and may be `null`: `T`'s
/// schema with `null` allowed, listed under `required`. schemars leaves an
/// `Option` field out of `required`, so such a field takes this schema
/// through `#[schemars(with = ...)]`, and is read with
/// `Option::deserialize`, so that serde refuses it missing rather than
/// reading it as `None`.
struct Nullable<T>(PhantomData<T>);

impl<T: JsonSchema> JsonSchema for Nullable<T> {
    fn inline_schema() -> bool {
        true
    }

    fn schema_name() -> Cow<'static, str> {
        <Option<T>>::schema_name()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        <Option<T>>::json_schema(generator)
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TrainFlatsArgs {
    /// An `equipment.optical_trains[]` id; its cover calibrator must be
    /// the first device.
    pub train_id: String,
    /// The binning every probe is taken at and every record is keyed and
    /// stamped with, as `"AxB"`: the binning of the lights the flats
    /// calibrate.
    pub binning: Binning,
    /// The name of the camera's readout mode to train in, one of
    /// `get_camera_info`'s `readout_modes`; `null` only for a camera
    /// without readout modes.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<String>")]
    pub readout_mode: Option<String>,
    /// The camera's `Gain` to train at, as its driver takes it; `null`
    /// only for a camera without one.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<i32>")]
    pub gain: Option<i32>,
    /// The camera's `Offset` to train at; `null` only for a camera
    /// without one.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<i32>")]
    pub offset: Option<i32>,
    /// Wheel filter names to train, in this order. Default: every name
    /// the wheel reports. Must be absent on a filterless train.
    #[serde(default)]
    pub filters: Option<Vec<String>>,
    /// Every filter's starting level for the brightness ladder. Default: the device
    /// maximum.
    #[serde(default)]
    pub brightness: Option<u32>,
    /// The caller's train lease, which the run makes its calls on the
    /// train under. Without one the run takes a lease of its own.
    #[serde(default)]
    pub lease_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TakeFlatsArgs {
    /// An `equipment.optical_trains[]` id; its cover calibrator must be
    /// the first device.
    pub train_id: String,
    /// Flats per filter; at least 1.
    pub count: u32,
    /// The binning every flat is taken at, as `"AxB"`: the lights'. A
    /// filter with no record at it and the settings is refused before
    /// anything moves.
    pub binning: Binning,
    /// The name of the camera's readout mode the lights were taken in,
    /// one of `get_camera_info`'s `readout_modes`; `null` only for a
    /// camera without readout modes.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<String>")]
    pub readout_mode: Option<String>,
    /// The camera's `Gain` the lights were taken at, as its driver takes
    /// it; `null` only for a camera without one.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<i32>")]
    pub gain: Option<i32>,
    /// The camera's `Offset` the lights were taken at; `null` only for a
    /// camera without one.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<i32>")]
    pub offset: Option<i32>,
    /// Wheel filter names to take, in this order. Default: every name
    /// the wheel reports. Must be absent on a filterless train.
    #[serde(default)]
    pub filters: Option<Vec<String>>,
    /// The caller's train lease, which the run makes its calls on the
    /// train under. Without one the run takes a lease of its own.
    #[serde(default)]
    pub lease_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetFlatTrainingArgs {
    /// An `equipment.optical_trains[]` id.
    pub train_id: String,
    /// One wheel filter name; default: every record of the train.
    #[serde(default)]
    pub filter: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DeleteFlatTrainingArgs {
    /// The train the records belong to, as they carry it.
    pub train_id: String,
    /// The binning of the records to delete, as `"AxB"`.
    pub binning: Binning,
    /// The readout mode the records name; `null` matches a record that
    /// names none.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<String>")]
    pub readout_mode: Option<String>,
    /// The gain the records name; `null` matches a record that names
    /// none.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<i32>")]
    pub gain: Option<i32>,
    /// The offset the records name; `null` matches a record that names
    /// none.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<i32>")]
    pub offset: Option<i32>,
    /// The filters whose records to delete, by the names the records
    /// carry, `null` naming a filterless train's record. Default: every
    /// record of the train at the settings.
    #[serde(default)]
    pub filters: Option<Vec<Option<String>>>,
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
fn finish<T: serde::Serialize>(tool: &str, outcome: FlatsResult<T>) -> CallToolResult {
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
    store: Arc<FlatStore>,
    cancel: CancellationToken,
    progress: Arc<dyn Progress>,
}

impl Run {
    fn new(handler: &FlatsHandler, ctx: &RequestContext<RoleServer>) -> Self {
        Self {
            config: Arc::clone(&handler.config),
            store: Arc::clone(&handler.store),
            cancel: ctx.ct.clone(),
            progress: RmcpProgress::from_context(ctx),
        }
    }

    /// Connect to `rp` for this run: the active client under the
    /// request token, and the cleanup client under one nothing fires.
    async fn connect(&self) -> FlatsResult<(McpClient, McpClient)> {
        let active = McpClient::connect(&self.config, self.cancel.clone()).await?;
        let cleanup = active.uncancellable();
        Ok((active, cleanup))
    }

    /// Connect to `rp` for a run on `train_id` under its train lease
    /// (docs/services/calibrator-flats.md § The train lease): the
    /// caller's `lease_id`, or one of the run's own.
    async fn connect_leased(
        &self,
        train_id: &str,
        lease_id: Option<String>,
    ) -> FlatsResult<(McpClient, McpClient)> {
        let lease = Arc::new(RunLease::for_call(lease_id, train_id, LEASE_HOLDER));
        let active = McpClient::connect(&self.config, self.cancel.clone())
            .await?
            .with_lease(lease);
        let cleanup = active.uncancellable();
        Ok((active, cleanup))
    }
}

/// The holder a run's own lease carries in `rp`'s refusals and listing.
const LEASE_HOLDER: &str = "calibrator-flats";

/// Run `body` under the run's lease: a lease of its own taken before the
/// body's first call, the lease renewed while the body runs, and a lease
/// of its own released after the body's cleanup, on every exit.
async fn under_lease<T, Fut>(active: &McpClient, cleanup: &McpClient, body: Fut) -> FlatsResult<T>
where
    Fut: std::future::Future<Output = FlatsResult<T>>,
{
    let outcome = async {
        active.acquire_lease().await?;
        tokio::select! {
            outcome = body => outcome,
            never = cleanup.keep_lease_renewed() => match never {},
        }
    }
    .await;
    cleanup.release_lease().await;
    outcome
}

/// Run `body` on its own task and hand its result back; a panic in the
/// body is a tool error rather than a dropped request. The panic's
/// text stays in this service's log — the caller, on the far side of
/// rp's proxy, gets a generic message.
async fn detached<F>(tool: &str, body: F) -> std::result::Result<CallToolResult, ErrorData>
where
    F: std::future::Future<Output = CallToolResult> + Send + 'static,
{
    match tokio::spawn(body).await {
        Ok(result) => Ok(result),
        Err(e) => {
            tracing::error!(tool, error = %e, "the run task failed");
            Ok(tool_error!(
                "{tool}: internal error in the provider; see the calibrator-flats log"
            ))
        }
    }
}

#[tool_router]
impl FlatsHandler {
    #[tool(
        description = "Learn the flat timing for an optical train at one binning and set of camera settings, the lights': `binning`, `readout_mode` (a name from get_camera_info's readout_modes), `gain` and `offset` are required, each null only for a camera without that property, and checked against get_camera_info before anything moves. Closes the cover, lights the panel and, per filter, runs the proportional exposure search (with the brightness ladder), every probe at the call's binning and settings, until the median hits 50 % of max_adu (read once the first probe has put the camera in the call's settings), writing a record per converged filter keyed by train, filter, binning, readout mode, gain and offset, which replaces only the record at those settings. Reports `trained`, `unconverged` (a normal result, nothing written for those), `cover_restored` and `warnings`. Restores the cover only if it started open. Runs under a train lease on the train: the caller's lease_id, or one of its own (holder calibrator-flats, no mount claim), which another workflow's lease on the train refuses before anything moves. Ungated: the optics are never exposed by this tool."
    )]
    async fn train_flats(
        &self,
        Parameters(args): Parameters<TrainFlatsArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        let run = Run::new(self, &ctx);
        let params = TrainFlatsParams {
            train_id: args.train_id,
            filters: args.filters,
            brightness: args.brightness,
            settings: CaptureSettings {
                binning: args.binning,
                readout_mode: args.readout_mode,
                gain: args.gain,
                offset: args.offset,
            },
        };
        detached("train_flats", async move {
            let (active, cleanup) = match run.connect_leased(&params.train_id, args.lease_id).await
            {
                Ok(pair) => pair,
                Err(e) => return tool_error!("{}", e.tool_message()),
            };
            let rig = Rig {
                active: &active,
                cleanup: &cleanup,
            };
            let body =
                workflow::train_flats(rig, &run.store, &run.config, &params, run.progress.as_ref());
            finish("train_flats", under_lease(&active, &cleanup, body).await)
        })
        .await
    }

    #[tool(
        description = "Capture `count` flats per filter of an optical train at the timing train_flats learned, at the binning and camera settings of the lights they calibrate: `binning`, `readout_mode` (a name from get_camera_info's readout_modes), `gain` and `offset` are required, each null only for a camera without that property. Checks the settings against get_camera_info and every requested filter against the store before touching anything: a filter with no record at the call's binning and settings, or a stale one (camera_id changed, or max_adu changed while the camera is in the record's readout mode), fails the call naming the filter, the settings and the field, and nothing moves. Then closes the cover, lights the panel at the trained brightness and captures at the call's binning and settings as frame_type Flat, light_source panel; a record whose max_adu was not judged before is judged after the first flat and ends the run, after cleanup, when it differs. The result names the binning and settings. Every frame's median is verified after the fact; one outside 50 % ± flat_warn_tolerance is listed in `out_of_range` and `warnings`, never a failure. Restores the cover only if it started open. Runs under a train lease on the train: the caller's lease_id, or one of its own (holder calibrator-flats, no mount claim), which another workflow's lease on the train refuses before anything moves. Ungated."
    )]
    async fn take_flats(
        &self,
        Parameters(args): Parameters<TakeFlatsArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        let run = Run::new(self, &ctx);
        let params = TakeFlatsParams {
            train_id: args.train_id,
            count: args.count,
            filters: args.filters,
            settings: CaptureSettings {
                binning: args.binning,
                readout_mode: args.readout_mode,
                gain: args.gain,
                offset: args.offset,
            },
        };
        detached("take_flats", async move {
            let (active, cleanup) = match run.connect_leased(&params.train_id, args.lease_id).await
            {
                Ok(pair) => pair,
                Err(e) => return tool_error!("{}", e.tool_message()),
            };
            let rig = Rig {
                active: &active,
                cleanup: &cleanup,
            };
            let body =
                workflow::take_flats(rig, &run.store, &run.config, &params, run.progress.as_ref());
            finish("take_flats", under_lease(&active, &cleanup, body).await)
        })
        .await
    }

    #[tool(
        description = "The flat-timing records of an optical train (or of one filter), at every binning and set of camera settings each is trained at, each judged against the train's live camera the way take_flats judges it before anything moves: `trained`, or `stale` with every changed field named (camera_id, and max_adu while the camera is in the record's readout mode). While rp cannot read the camera (not connected, powered off), the records are still listed, each `unknown` with the failed read as its `reason`, and `camera` is null with `camera_error` naming it. Touches no device. Ungated."
    )]
    async fn get_flat_training(
        &self,
        Parameters(args): Parameters<GetFlatTrainingArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        let run = Run::new(self, &ctx);
        detached("get_flat_training", async move {
            let (active, _cleanup) = match run.connect().await {
                Ok(pair) => pair,
                Err(e) => return tool_error!("{}", e.tool_message()),
            };
            finish(
                "get_flat_training",
                workflow::get_flat_training(
                    &active,
                    &run.store,
                    &args.train_id,
                    args.filter.as_deref(),
                )
                .await,
            )
        })
        .await
    }

    #[tool(
        description = "Delete flat-timing records of an optical train: those of the named `filters` (a `null` entry names a filterless train's record) at one binning and set of camera settings, or of every filter at them when `filters` is absent. `binning`, `readout_mode`, `gain` and `offset` are required and select the records: `null` matches a record that names no such setting, and nothing is checked against the camera, so a record no call reads any more (no readout mode on a camera that has modes, a gain no goal uses) can go. The records go in one transaction, all or none: a named filter with no record at the settings fails the call naming it, and a call no record matches fails naming the train and the settings; nothing is deleted then. Returns the settings and `deleted`, each record removed. A deleted filter reads untrained at those settings until train_flats runs for it. Reads and writes the provider's store alone: calls nothing on rp and touches no device. Ungated."
    )]
    async fn delete_flat_training(
        &self,
        Parameters(args): Parameters<DeleteFlatTrainingArgs>,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        let params = DeleteFlatTrainingParams {
            train_id: args.train_id,
            filters: args.filters,
            settings: CaptureSettings {
                binning: args.binning,
                readout_mode: args.readout_mode,
                gain: args.gain,
                offset: args.offset,
            },
        };
        let store = Arc::clone(&self.store);
        detached("delete_flat_training", async move {
            finish(
                "delete_flat_training",
                workflow::delete_flat_training(&store, &params).await,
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
impl rmcp::handler::server::ServerHandler for FlatsHandler {
    // `InitializeResult`, not rmcp's deprecated `ServerInfo` alias for it —
    // docs/workspace.md § "Name rmcp's initialize types, not its aliases".
    fn get_info(&self) -> InitializeResult {
        let mut info = InitializeResult::default();
        info.capabilities = ServerCapabilities::builder().enable_tools().build();
        // The literal, not `CARGO_PKG_NAME`: rp logs providers by this
        // name, and Bazel builds the library under its crate name.
        info.server_info = Implementation::new("calibrator-flats", env!("CARGO_PKG_VERSION"));
        info.instructions = Some(
            "Flat-field tool provider for rp: train_flats learns the exposure and panel \
             brightness per optical train, filter, binning and camera settings, take_flats \
             captures at that timing, get_flat_training reads the records and \
             delete_flat_training removes them. Address every tool by rp's train_id; name \
             the binning, readout mode, gain and offset of the lights the flats calibrate."
                .to_owned(),
        );
        info
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::error::CalibratorFlatsError;

    fn handler() -> FlatsHandler {
        let config = crate::config::parse_config(
            r#"{ "mcp_server_url": "http://127.0.0.1:1/mcp" }"#,
            "test",
        )
        .unwrap();
        let store = FlatStore::in_memory();
        FlatsHandler::new(Arc::new(config), Arc::new(store))
    }

    #[tokio::test]
    async fn the_catalog_is_the_four_flats_tools() {
        let handler = handler();
        let mut names = handler.tool_names();
        names.sort();
        assert_eq!(
            names,
            [
                "delete_flat_training",
                "get_flat_training",
                "take_flats",
                "train_flats"
            ]
        );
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

    /// The four settings every call of `tool` must name.
    const SETTINGS: [&str; 4] = ["binning", "readout_mode", "gain", "offset"];

    fn schema_of(tool: &str) -> serde_json::Value {
        let handler = handler();
        let tool = handler
            .tool_router
            .list_all()
            .into_iter()
            .find(|t| t.name == tool)
            .unwrap();
        serde_json::Value::Object((*tool.input_schema).clone())
    }

    /// The tools whose calls name the binning and the three settings.
    const SETTINGS_TOOLS: [&str; 3] = ["train_flats", "take_flats", "delete_flat_training"];

    #[tokio::test]
    async fn the_settings_tools_require_the_binning_and_the_three_settings() {
        for tool in SETTINGS_TOOLS {
            let schema = schema_of(tool);
            let required = schema["required"].as_array().unwrap();
            for setting in SETTINGS {
                assert!(
                    required.iter().any(|r| r == setting),
                    "{tool}: {setting} is not required: {schema}"
                );
            }
        }
    }

    #[tokio::test]
    async fn the_three_settings_take_null_and_the_binning_does_not() {
        for tool in SETTINGS_TOOLS {
            let schema = schema_of(tool);
            for (setting, kind) in [
                ("readout_mode", "string"),
                ("gain", "integer"),
                ("offset", "integer"),
            ] {
                assert_eq!(
                    schema["properties"][setting]["type"],
                    serde_json::json!([kind, "null"]),
                    "{tool}: {schema}"
                );
            }
            assert_eq!(
                schema["properties"]["binning"]["$ref"], "#/$defs/Binning",
                "{schema}"
            );
            assert_eq!(schema["$defs"]["Binning"]["type"], "string", "{schema}");
        }
    }

    fn take_args(without: &str) -> serde_json::Value {
        let mut args = serde_json::json!({
            "train_id": "main", "count": 1, "binning": "1x1",
            "readout_mode": "High Gain Mode 16BIT", "gain": 30, "offset": 10
        });
        args.as_object_mut().unwrap().remove(without);
        args
    }

    #[test]
    fn a_call_missing_any_setting_is_refused() {
        for setting in SETTINGS {
            let err = serde_json::from_value::<TakeFlatsArgs>(take_args(setting)).unwrap_err();
            assert!(
                err.to_string()
                    .contains(&format!("missing field `{setting}`")),
                "{err}"
            );
            let mut train = take_args(setting);
            train.as_object_mut().unwrap().remove("count");
            let err = serde_json::from_value::<TrainFlatsArgs>(train).unwrap_err();
            assert!(
                err.to_string()
                    .contains(&format!("missing field `{setting}`")),
                "{err}"
            );
        }
    }

    #[test]
    fn a_null_setting_reads_as_none() {
        let mut args = take_args("");
        for setting in ["readout_mode", "gain", "offset"] {
            args[setting] = serde_json::Value::Null;
        }
        let parsed: TakeFlatsArgs = serde_json::from_value(args).unwrap();
        assert_eq!(parsed.readout_mode, None);
        assert_eq!(parsed.gain, None);
        assert_eq!(parsed.offset, None);
    }

    #[test]
    fn the_settings_read_as_named() {
        let parsed: TakeFlatsArgs = serde_json::from_value(take_args("")).unwrap();
        assert_eq!(parsed.binning, Binning { x: 1, y: 1 });
        assert_eq!(parsed.readout_mode.as_deref(), Some("High Gain Mode 16BIT"));
        assert_eq!(parsed.gain, Some(30));
        assert_eq!(parsed.offset, Some(10));
    }

    #[test]
    fn a_binning_not_spelled_axb_is_refused() {
        let mut args = take_args("");
        args["binning"] = serde_json::json!("half");
        let err = serde_json::from_value::<TakeFlatsArgs>(args).unwrap_err();
        assert!(err.to_string().contains("invalid binning"), "{err}");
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
            Err(CalibratorFlatsError::Workflow(
                "train 'x' has no camera".into(),
            )),
        );
        assert_eq!(failed.is_error, Some(true));
        assert_eq!(
            failed.content[0].as_text().unwrap().text,
            "train 'x' has no camera"
        );
    }

    #[tokio::test]
    async fn get_info_advertises_tools() {
        let handler = handler();
        let info = rmcp::handler::server::ServerHandler::get_info(&handler);
        assert!(info.capabilities.tools.is_some());
        assert_eq!(info.server_info.name, "calibrator-flats");
    }
}
