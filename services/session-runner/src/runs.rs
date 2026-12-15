//! Runs — the `POST /runs` lifecycle (design § Runs, § Safety Behavior).
//!
//! Three pieces: the [`RunRegistry`] the routes read and stop through;
//! the [`RunManifest`] written next to the blackboard, which a restarted
//! service resumes from (§ Self-resume on startup); and the supervisor
//! ([`supervise`]) that owns one run end to end — connect and validate,
//! execute, pause on a safety stop or an `rp` outage, wait the pause
//! out *in this process*, re-execute from the root, and record the
//! outcome where the run started. Nothing exits to await a
//! re-invocation: `rp` supervises no orchestrators, so nothing
//! re-invokes.

use std::collections::HashSet;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::blackboard::Blackboard;
use crate::config::{Config, RpConnection};
use crate::document::{
    bind_parameters, resolve_workflow_path, validate_against_catalog, Document, OnUnsafe,
    ValidationIssue,
};
use crate::engine::{
    run_with_stop, PauseReason, RunOutcome, SystemClock, ToolCallError, ToolClient,
};
use crate::events;
use crate::lease::{self, HeldLease, LeaseTerms, LeasedClient, Persist, Unheld};
use crate::mcp_client::McpClient;

/// The service state behind every route: the configuration, the run
/// registry and the night schedule's place.
pub struct AppState {
    pub config: Config,
    pub runs: RunRegistry,
    pub night: Arc<crate::night::NightStatus>,
    /// The night's train lease, with a `night` block: the schedule takes
    /// and releases it, and every run the night starts works under it
    /// (design § The night's lease).
    pub night_lease: Option<Arc<HeldLease>>,
}

impl AppState {
    #[must_use]
    pub fn new(config: Config) -> Self {
        let night = Arc::new(crate::night::NightStatus::default());
        let night_lease = config.night.is_some().then(|| {
            HeldLease::new(
                LeaseTerms {
                    train_ids: Vec::new(),
                    holder: "session-runner night".to_owned(),
                },
                None,
                crate::night::lease_persist(night.clone(), config.state_dir.clone()),
            )
        });
        Self {
            config,
            runs: RunRegistry::default(),
            night,
            night_lease,
        }
    }
}

// --- the registry -----------------------------------------------------------

/// Where a run is in its lifecycle (`GET /runs/{id}`'s `state`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RunState {
    Running,
    Paused,
    Complete,
    Failed,
    Stopped,
}

impl RunState {
    /// Running or paused: the run still owns the rig.
    #[must_use]
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Running | Self::Paused)
    }
}

/// One run as the routes report it.
#[derive(Clone, Debug, Serialize)]
pub struct RunRecord {
    pub run_id: String,
    pub session_id: String,
    pub workflow: String,
    pub state: RunState,
    /// `safety` | `rp_outage` while paused.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paused_reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paused_detail: Option<String>,
    pub started_at: Timestamp,
    pub ended_at: Option<Timestamp>,
    /// The completion payload once the run has ended.
    pub outcome: Option<Value>,
    #[serde(skip)]
    stop: CancellationToken,
}

impl RunRecord {
    /// The run's stop token.
    #[must_use]
    pub fn stop_token(&self) -> CancellationToken {
        self.stop.clone()
    }
}

/// Why a stop request was refused.
#[derive(Debug, PartialEq, Eq)]
pub enum StopError {
    NotFound,
    AlreadyEnded(RunState),
}

/// Why the run slot is taken.
#[derive(Debug, PartialEq, Eq)]
pub enum SlotTaken {
    /// This run is still active.
    Run(String),
    /// The night schedule holds the slot (design § Night Schedule).
    Night,
}

/// Every run this process knows, in start order. One run at a time
/// (design § Runs): [`RunRegistry::start`] refuses a second active run,
/// and any run while the night schedule holds the slot.
#[derive(Default)]
pub struct RunRegistry {
    runs: Mutex<Vec<RunRecord>>,
    /// The night schedule holds the slot, so that no run starts under
    /// its power steps. Guarded by `runs`' lock in every check that
    /// starts a run or takes the hold.
    night_hold: std::sync::atomic::AtomicBool,
}

impl RunRegistry {
    /// Register a new running run and hand back its stop token.
    ///
    /// # Errors
    ///
    /// What holds the slot: a run that is still active (one run at a
    /// time), or the night schedule.
    pub fn start(
        &self,
        run_id: &str,
        session_id: &str,
        workflow: &str,
        started_at: Timestamp,
    ) -> Result<CancellationToken, SlotTaken> {
        self.reserve(run_id, session_id, workflow, started_at, false)
    }

    /// Register a run the night schedule starts while it holds the slot,
    /// handing the hold to the run in the same step, so that no other run
    /// starts between the two.
    ///
    /// # Errors
    ///
    /// The run that holds the slot.
    pub fn start_from_night(
        &self,
        run_id: &str,
        session_id: &str,
        workflow: &str,
        started_at: Timestamp,
    ) -> Result<CancellationToken, SlotTaken> {
        self.reserve(run_id, session_id, workflow, started_at, true)
    }

    fn reserve(
        &self,
        run_id: &str,
        session_id: &str,
        workflow: &str,
        started_at: Timestamp,
        from_night: bool,
    ) -> Result<CancellationToken, SlotTaken> {
        let mut runs = self.lock();
        if let Some(active) = runs.iter().find(|r| r.state.is_active()) {
            let active = active.run_id.clone();
            drop(runs);
            return Err(SlotTaken::Run(active));
        }
        if from_night {
            self.night_hold
                .store(false, std::sync::atomic::Ordering::SeqCst);
        } else if self.night_hold.load(std::sync::atomic::Ordering::SeqCst) {
            drop(runs);
            return Err(SlotTaken::Night);
        }
        let stop = CancellationToken::new();
        runs.push(RunRecord {
            run_id: run_id.to_owned(),
            session_id: session_id.to_owned(),
            workflow: workflow.to_owned(),
            state: RunState::Running,
            paused_reason: None,
            paused_detail: None,
            started_at,
            ended_at: None,
            outcome: None,
            stop: stop.clone(),
        });
        drop(runs);
        Ok(stop)
    }

    /// Take the run slot for the night schedule, so that no run starts
    /// until [`RunRegistry::release_night`]. `false` while a run is
    /// active: the slot is that run's.
    pub fn hold_for_night(&self) -> bool {
        let runs = self.lock();
        if runs.iter().any(|r| r.state.is_active()) {
            return false;
        }
        self.night_hold
            .store(true, std::sync::atomic::Ordering::SeqCst);
        drop(runs);
        true
    }

    /// Let the slot go after [`RunRegistry::hold_for_night`].
    pub fn release_night(&self) {
        let runs = self.lock();
        self.night_hold
            .store(false, std::sync::atomic::Ordering::SeqCst);
        drop(runs);
    }

    /// Whether the night schedule holds the slot.
    #[must_use]
    pub fn held_for_night(&self) -> bool {
        self.night_hold.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The id of the run that is running or paused, if any.
    #[must_use]
    pub fn active(&self) -> Option<String> {
        self.lock()
            .iter()
            .find(|r| r.state.is_active())
            .map(|r| r.run_id.clone())
    }

    #[must_use]
    pub fn get(&self, run_id: &str) -> Option<RunRecord> {
        self.lock().iter().find(|r| r.run_id == run_id).cloned()
    }

    /// Every run, newest first.
    #[must_use]
    pub fn list(&self) -> Vec<RunRecord> {
        self.lock().iter().rev().cloned().collect()
    }

    pub fn mark_running(&self, run_id: &str) {
        self.update(run_id, |r| {
            r.state = RunState::Running;
            r.paused_reason = None;
            r.paused_detail = None;
        });
    }

    pub fn mark_paused(&self, run_id: &str, reason: &'static str, detail: &str) {
        self.update(run_id, |r| {
            r.state = RunState::Paused;
            r.paused_reason = Some(reason);
            r.paused_detail = Some(detail.to_owned());
        });
    }

    pub fn mark_ended(&self, run_id: &str, state: RunState, outcome: Value, at: Timestamp) {
        self.update(run_id, |r| {
            r.state = state;
            r.paused_reason = None;
            r.paused_detail = None;
            r.ended_at = Some(at);
            r.outcome = Some(outcome);
        });
    }

    /// Fire a run's stop token.
    ///
    /// # Errors
    ///
    /// [`StopError::NotFound`] for an unknown id,
    /// [`StopError::AlreadyEnded`] for a run that is neither running nor
    /// paused.
    pub fn stop(&self, run_id: &str) -> Result<RunRecord, StopError> {
        // The state check and the cancellation happen under the lock, so
        // a run that ends concurrently is reported as ended rather than
        // accepted as stopped.
        let runs = self.lock();
        let record = runs
            .iter()
            .find(|r| r.run_id == run_id)
            .ok_or(StopError::NotFound)?;
        if !record.state.is_active() {
            let state = record.state;
            drop(runs);
            return Err(StopError::AlreadyEnded(state));
        }
        record.stop.cancel();
        let record = record.clone();
        drop(runs);
        Ok(record)
    }

    fn update(&self, run_id: &str, apply: impl FnOnce(&mut RunRecord)) {
        let mut runs = self.lock();
        if let Some(record) = runs.iter_mut().find(|r| r.run_id == run_id) {
            apply(record);
        } else {
            // Internal invariant: every supervisor was registered first.
            warn!(run_id, "run record missing; state change dropped");
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<RunRecord>> {
        // A poisoned lock means a panic mid-update; the records are
        // plain data, still consistent enough to read.
        self.runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

// --- the manifest -----------------------------------------------------------

/// What a run needs to resume after a `session-runner` restart: written
/// next to the blackboard before the first instruction, deleted with it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunManifest {
    pub run_id: String,
    pub session_id: String,
    pub workflow: String,
    /// The raw `params` object of the request — re-bound (and
    /// re-validated) on every resume.
    pub params: Value,
    pub started_at: Timestamp,
    /// The id of the run's own train lease, written before its acquire
    /// is sent (design § The run's lease). A run of the night's has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_id: Option<String>,
    /// The night started the run, which works under the night's lease.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub night: bool,
}

const MANIFEST_SUFFIX: &str = ".run.json";

impl RunManifest {
    /// `<state_dir>/<session_id>.run.json`.
    #[must_use]
    pub fn path(state_dir: &Path, session_id: &str) -> PathBuf {
        state_dir.join(format!("{session_id}{MANIFEST_SUFFIX}"))
    }

    /// The blackboard the run persists to.
    #[must_use]
    pub fn blackboard_path(&self, state_dir: &Path) -> PathBuf {
        state_dir.join(format!("{}.json", self.session_id))
    }

    /// Write the manifest with the workspace atomic-write pattern the
    /// blackboard uses (sibling temp file, fsync, rename, fsync the
    /// parent) — a crash or power loss must never leave a partial
    /// manifest, which self-resume would skip, silently losing the
    /// operator's run.
    ///
    /// # Errors
    ///
    /// The serialization or I/O error, with the path, when the file
    /// cannot be written.
    pub async fn write(&self, state_dir: &Path) -> Result<(), String> {
        let path = Self::path(state_dir, &self.session_id);
        let bytes = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        let target = path.clone();
        tokio::task::spawn_blocking(move || crate::blackboard::write_atomic(&target, &bytes))
            .await
            .map_err(|e| {
                format!(
                    "cannot write {}: write task join error: {e}",
                    path.display()
                )
            })?
            .map_err(|e| e.to_string())
    }

    /// Every manifest in `state_dir`, unreadable ones logged and skipped.
    pub async fn scan(state_dir: &Path) -> Vec<Self> {
        let mut found = Vec::new();
        let mut entries = match tokio::fs::read_dir(state_dir).await {
            Ok(entries) => entries,
            Err(e) => {
                warn!(dir = %state_dir.display(), error = %e, "cannot scan for run manifests");
                return found;
            }
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            let is_manifest = path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(MANIFEST_SUFFIX));
            if !is_manifest {
                continue;
            }
            match tokio::fs::read(&path).await {
                Ok(bytes) => match serde_json::from_slice::<Self>(&bytes) {
                    Ok(manifest) => found.push(manifest),
                    Err(e) => {
                        warn!(path = %path.display(), error = %e, "unreadable run manifest; skipped");
                    }
                },
                Err(e) => {
                    warn!(path = %path.display(), error = %e, "cannot read run manifest; skipped");
                }
            }
        }
        found.sort_by_key(|m| m.started_at);
        found
    }
}

/// Delete a file that may already be gone; anything else is logged.
async fn remove_quietly(path: &Path, what: &str) {
    if let Err(e) = tokio::fs::remove_file(path).await {
        if e.kind() != std::io::ErrorKind::NotFound {
            warn!(path = %path.display(), error = %e, "could not delete the ended run's {what}");
        }
    }
}

// --- ids and payloads -------------------------------------------------------

/// A fresh run id.
#[must_use]
pub fn mint_run_id() -> String {
    format!("run-{}", uuid::Uuid::new_v4().simple())
}

/// A fresh session id: the UTC start time plus a short suffix, so two
/// runs started in the same second cannot share a blackboard.
#[must_use]
pub fn mint_session_id(now: Timestamp) -> String {
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    format!(
        "session-{}-{}",
        now.strftime("%Y%m%d-%H%M%S"),
        suffix.get(..4).unwrap_or("0000")
    )
}

/// The session id names the blackboard file — it must not traverse.
#[must_use]
pub fn valid_session_id(session_id: &str) -> bool {
    !(session_id.is_empty()
        || session_id.contains(['/', '\\'])
        || session_id == "."
        || session_id == "..")
}

/// `rp`'s HTTP origin, derived from its MCP endpoint.
///
/// The base for the default SSE stream URL. Tolerates a trailing slash
/// on the endpoint (`…/mcp/`), which would otherwise survive the suffix
/// strip and double the slash in derived URLs.
#[must_use]
pub fn rp_base_url(mcp_server_url: &str) -> &str {
    let trimmed = mcp_server_url.trim_end_matches('/');
    trimmed.strip_suffix("/mcp").unwrap_or(trimmed)
}

/// The SSE endpoint for a run: the configured override, else derived
/// from `rp`'s MCP endpoint.
#[must_use]
pub fn events_url(config: &Config, mcp_server_url: &str) -> String {
    config
        .events_url
        .clone()
        .unwrap_or_else(|| format!("{}/api/events/subscribe", rp_base_url(mcp_server_url)))
}

/// The completion payload: `workflow` / `outcome` / `error`, plus any
/// values the document accumulated under `session.report.*` (fixed keys
/// win on a name collision).
#[must_use]
pub fn completion_result(
    workflow: &str,
    outcome: &str,
    error: Option<&str>,
    report: Option<&Value>,
) -> Value {
    let mut result = Map::new();
    result.insert("workflow".to_owned(), json!(workflow));
    result.insert("outcome".to_owned(), json!(outcome));
    if let Some(error) = error {
        result.insert("error".to_owned(), json!(error));
    }
    if let Some(Value::Object(report)) = report {
        for (key, value) in report {
            if !result.contains_key(key) {
                result.insert(key.clone(), value.clone());
            }
        }
    }
    Value::Object(result)
}

// --- starting a run ---------------------------------------------------------

/// A run to start: what a `POST /runs` body names, its session id
/// settled.
pub struct StartRequest {
    pub workflow: String,
    /// The document's parameters, a JSON object.
    pub params: Value,
    pub session_id: String,
}

/// Why a run did not start.
#[derive(Debug)]
pub enum StartRefused {
    /// The document cannot be read, or it, its parameters or the live
    /// catalog fail validation. `issues` is empty for a document that
    /// cannot be read.
    Invalid {
        message: String,
        issues: Vec<ValidationIssue>,
    },
    /// What holds the run slot.
    Taken(SlotTaken),
    /// `rp` cannot be reached for the catalog check or the lease.
    Unreachable(String),
    /// `rp` refused the run's own lease: another workflow holds one of
    /// its trains or the mount. Carries `rp`'s refusal.
    LeaseRefused(String),
    /// The manifest cannot be written. The run is listed as failed.
    NotRecorded { message: String, run_id: String },
}

impl std::fmt::Display for StartRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid { message, issues } if issues.is_empty() => f.write_str(message),
            Self::Invalid { message, issues } => {
                write!(f, "{message}: {}", issue_messages(issues))
            }
            Self::Taken(SlotTaken::Run(active)) => write!(f, "run `{active}` is still active"),
            Self::Taken(SlotTaken::Night) => f.write_str("the night schedule holds the run slot"),
            Self::Unreachable(message) => write!(f, "rp unreachable: {message}"),
            Self::LeaseRefused(message) => write!(f, "rp refused the run's train lease: {message}"),
            Self::NotRecorded { message, .. } => f.write_str(message),
        }
    }
}

/// Read a workflow document named in `workflows_dir`, or at an
/// absolute path.
///
/// # Errors
///
/// A message naming the workflow and the path that cannot be read.
pub async fn load_workflow_source(config: &Config, name: &str) -> Result<String, String> {
    let path = resolve_workflow_path(&config.workflows_dir, name)?;
    tokio::fs::read_to_string(&path)
        .await
        .map_err(|e| format!("cannot read workflow `{name}` at {}: {e}", path.display()))
}

/// Start a run as `POST /runs` starts it (design § Runs), and return its
/// id.
///
/// Validate the document (schema, parameters, then the live catalog),
/// reserve the run slot, write the manifest and spawn the supervisor.
///
/// `starter` says whose run it is (design § Night Schedule → A night,
/// steps 2 and 6).
///
/// # Errors
///
/// Why the run did not start.
pub async fn start_run(
    state: &Arc<AppState>,
    request: StartRequest,
    mcp_url: &str,
    starter: Starter,
) -> Result<String, StartRefused> {
    let from_night = starter == Starter::Night { hold: true };
    let night_run = matches!(starter, Starter::Night { .. });
    let invalid = |message: &str, issues| StartRefused::Invalid {
        message: message.to_owned(),
        issues,
    };
    let config = &state.config;
    // Layer 1: schema.
    let source = load_workflow_source(config, &request.workflow)
        .await
        .map_err(|message| invalid(&message, Vec::new()))?;
    let document =
        Document::parse(&source).map_err(|issues| invalid("document failed validation", issues))?;
    // Layer 3: parameters — bound again by the supervisor on every
    // (re)execution; checked here so the start fails loudly.
    bind_parameters(&document.parameters, Some(&request.params))
        .map_err(|issues| invalid("parameter validation failed", issues))?;
    // Layer 2: the live catalog.
    let connection = config.rp_connection();
    let mcp = McpClient::connect(mcp_url, connection.auth(), connection.ca_path())
        .await
        .map_err(|e| StartRefused::Unreachable(e.to_string()))?;
    let catalog = mcp
        .list_tools()
        .await
        .map_err(|e| StartRefused::Unreachable(e.to_string()))?;
    let issues = validate_against_catalog(&document, &catalog);
    if !issues.is_empty() {
        return Err(invalid("catalog validation failed", issues));
    }

    let now = Timestamp::now();
    let run_id = mint_run_id();
    let reserved = if from_night {
        state
            .runs
            .start_from_night(&run_id, &request.session_id, &request.workflow, now)
    } else {
        state
            .runs
            .start(&run_id, &request.session_id, &request.workflow, now)
    };
    let stop = reserved.map_err(StartRefused::Taken)?;
    let manifest = RunManifest {
        run_id: run_id.clone(),
        session_id: request.session_id,
        workflow: request.workflow,
        params: request.params,
        started_at: now,
        lease_id: None,
        night: night_run,
    };
    if let Err(message) = manifest.write(&config.state_dir).await {
        // Release the slot: the run never started. It stays listed as
        // failed, so the refusal names it.
        state.runs.mark_ended(
            &run_id,
            RunState::Failed,
            completion_result(&manifest.workflow, "failed", Some(&message), None),
            Timestamp::now(),
        );
        return Err(StartRefused::NotRecorded { message, run_id });
    }
    let takes_lease = Arc::new(lease::tools_taking_a_lease(&catalog));
    // A run of the night's works under the night's lease; any other run
    // takes its own before `POST /runs` answers (design § The run's lease).
    let held = if night_run {
        state.night_lease.clone()
    } else {
        match own_lease(state, &manifest, &document, &mcp).await {
            Ok(held) => held,
            Err(refused) => {
                let message = refused.to_string();
                remove_quietly(
                    &RunManifest::path(&config.state_dir, &manifest.session_id),
                    "manifest",
                )
                .await;
                state.runs.mark_ended(
                    &run_id,
                    RunState::Failed,
                    completion_result(&manifest.workflow, "failed", Some(&message), None),
                    Timestamp::now(),
                );
                return Err(refused);
            }
        }
    };
    info!(run_id, session_id = %manifest.session_id, workflow = %manifest.workflow, "run started");
    tokio::spawn(supervise(
        state.clone(),
        manifest,
        stop,
        Some(Launch {
            document,
            mcp,
            takes_lease,
            lease: held,
        }),
    ));
    Ok(run_id)
}

/// Whose run [`start_run`] starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Starter {
    /// An operator's `POST /runs`: the run takes a lease of its own.
    Operator,
    /// The night schedule: the run works under the night's lease, and
    /// takes over the schedule's hold of the run slot when `hold` is set.
    Night { hold: bool },
}

/// The trains a run's own lease names (design § The run's lease): the
/// imaging train its `train_id` names, and `rp`'s guiding train with it
/// when its `guide` reads `true`, or every train when the document
/// declares no `train_id`. `None` on a rig with no train, where there is
/// nothing to hold.
///
/// # Errors
///
/// `rp`'s answer to `get_target_context`, when it cannot give one.
async fn own_lease_terms<C: ToolClient + Sync>(
    rp: &C,
    document: &Document,
    params: &Value,
    session_id: &str,
) -> Result<Option<LeaseTerms>, ToolCallError> {
    let (trains, guiding) = lease::rp_trains(rp).await?;
    if trains.is_empty() {
        return Ok(None);
    }
    let bound = bind_parameters(&document.parameters, (!params.is_null()).then_some(params))
        .unwrap_or_else(|_| params.clone());
    let train_ids = if document.parameters.contains_key("train_id") {
        let mut named: Vec<String> = bound
            .get("train_id")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .into_iter()
            .collect();
        let guides = bound.get("guide").and_then(Value::as_bool) == Some(true);
        if let Some(guiding) = guiding.filter(|g| guides && !named.contains(g)) {
            named.push(guiding);
        }
        named
    } else {
        trains
    };
    if train_ids.is_empty() {
        return Ok(None);
    }
    Ok(Some(LeaseTerms {
        train_ids,
        holder: format!("session-runner run {session_id}"),
    }))
}

/// Where a run's own lease writes its id: the run's manifest.
fn manifest_persist(state_dir: PathBuf, manifest: RunManifest) -> Persist {
    Arc::new(move |id| {
        let state_dir = state_dir.clone();
        let mut manifest = manifest.clone();
        Box::pin(async move {
            manifest.lease_id = id;
            if let Err(e) = manifest.write(&state_dir).await {
                warn!(run_id = %manifest.run_id, error = %e, "cannot record the run's train lease in its manifest");
            }
        })
    })
}

/// Take a run's own lease at its start: `None` on a rig with no train.
///
/// # Errors
///
/// [`StartRefused::LeaseRefused`] carrying `rp`'s refusal, or
/// [`StartRefused::Unreachable`] when `rp` cannot be reached; an
/// acquire whose answer was lost is released on the way out.
async fn own_lease(
    state: &AppState,
    manifest: &RunManifest,
    document: &Document,
    mcp: &McpClient,
) -> Result<Option<Arc<HeldLease>>, StartRefused> {
    let terms = own_lease_terms(mcp, document, &manifest.params, &manifest.session_id)
        .await
        .map_err(|e| StartRefused::Unreachable(e.to_string()))?;
    let Some(terms) = terms else {
        debug!(run_id = %manifest.run_id, "rp has no optical train; the run takes no lease");
        return Ok(None);
    };
    let held = HeldLease::new(
        terms,
        None,
        manifest_persist(state.config.state_dir.clone(), manifest.clone()),
    );
    match held.acquire(mcp).await {
        Ok(()) => Ok(Some(held)),
        Err(Unheld::Refused(message)) => Err(StartRefused::LeaseRefused(message)),
        Err(Unheld::Unavailable(message)) => {
            held.release(mcp).await;
            Err(StartRefused::Unreachable(message))
        }
    }
}

// --- the supervisor ---------------------------------------------------------

/// What `POST /runs` validated before spawning: the parsed document and
/// the live client it validated against, handed to the supervisor so the
/// first pass does not connect twice.
pub struct Launch {
    pub document: Document,
    pub mcp: McpClient,
    /// The tools of the catalog the document validated against that take
    /// a `lease_id`.
    pub takes_lease: Arc<HashSet<String>>,
    /// The lease the run works under: the night's, its own, or none on a
    /// rig with no train.
    pub lease: Option<Arc<HeldLease>>,
}

/// First reconnect delay after `rp` is lost; doubles up to
/// [`MAX_BACKOFF`].
const INITIAL_BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(30);

/// How a wait ended other than by the condition clearing.
enum WaitEnd {
    Stopped,
    /// `rp` went away during the wait.
    Unavailable(String),
}

/// How the connect loop ended other than with a client.
enum ConnectEnd {
    Stopped,
    /// The run fails with this error: `rp_outage_grace` spent, or `rp`
    /// back with the document no longer passing validation.
    Failed(String),
}

/// Own one run to its end (design § Runs → Lifecycle).
///
/// `launch` is the client and document `POST /runs` already validated;
/// `None` is a resume after a service restart, which waits for `rp`
/// unbounded and re-executes with `_recovery.reason = "engine_restart"`.
pub async fn supervise(
    state: Arc<AppState>,
    manifest: RunManifest,
    stop: CancellationToken,
    launch: Option<Launch>,
) {
    let run_id = manifest.run_id.clone();
    let Some(mcp_url) = state.config.mcp_server_url.clone() else {
        // `POST /runs` refuses without it; a manifest can only hit this
        // when the config changed under a restart.
        end_failed(
            &state,
            &manifest,
            "no mcp_server_url configured; the run cannot reach rp",
            None,
        )
        .await;
        return;
    };
    let connection = state.config.rp_connection();
    let mut launch = launch;
    let mut recovery: Option<&'static str> = launch.is_none().then_some("engine_restart");
    let mut lease = RunLease::at_start(&state, &manifest, launch.as_ref());
    // The startup resume waits for rp unbounded — the boot order is not
    // the run's fault; every later reconnect is bounded by the grace.
    let mut grace_deadline: Option<Instant> = None;

    loop {
        let (document, mcp, takes_lease) = match launch.take() {
            Some(launch) => (launch.document, launch.mcp, launch.takes_lease),
            None => match connect_with_backoff(
                &state,
                &manifest,
                &mcp_url,
                &connection,
                grace_deadline,
                &stop,
            )
            .await
            {
                Ok(connected) => connected,
                Err(ConnectEnd::Stopped) => {
                    end_stopped(&state, &manifest, None).await;
                    return;
                }
                Err(ConnectEnd::Failed(error)) => {
                    end_failed(&state, &manifest, &error, None).await;
                    return;
                }
            },
        };

        let before = BeforeThePass {
            state: &state,
            manifest: &manifest,
            document: &document,
            mcp: &mcp,
            mcp_url: &mcp_url,
            connection: &connection,
            stop: &stop,
            recovery,
        };
        match ready_from(&mut lease, &before).await {
            Ok(()) => {}
            Err(Unready::Stopped) => {
                lease.release_own(&mcp).await;
                end_stopped(&state, &manifest, None).await;
                return;
            }
            Err(Unready::Paused(reason)) => {
                state
                    .runs
                    .mark_paused(&run_id, reason.name(), reason.detail());
                recovery = Some(recovery_reason(&reason));
                grace_deadline = Instant::now().checked_add(state.config.rp_outage_grace);
                continue;
            }
            Err(Unready::Ended(error)) => {
                end_failed(&state, &manifest, &error, None).await;
                return;
            }
        }

        let pass = Pass {
            state: &state,
            manifest: &manifest,
            document: &document,
            mcp: &mcp,
            mcp_url: &mcp_url,
            connection: &connection,
            recovery,
            stop: &stop,
            lease: &lease,
            takes_lease: &takes_lease,
        };
        match pass.execute().await {
            PassEnd::Ended => return,
            PassEnd::Paused(reason) => {
                state
                    .runs
                    .mark_paused(&run_id, reason.name(), reason.detail());
                recovery = Some(recovery_reason(&reason));
                grace_deadline = Instant::now().checked_add(state.config.rp_outage_grace);
                // Reconnect (rp may have restarted behind the pause) and
                // re-validate before re-executing.
            }
        }
    }
}

/// The lease a run works under, as the supervisor holds it.
enum RunLease {
    /// The night's lease, which the night takes and releases.
    Night(Arc<HeldLease>),
    /// The run's own, which it releases when it ends.
    Own(Arc<HeldLease>),
    /// None: a rig with no train, or a night with no lease.
    None,
    /// A resumed run's own, rebuilt once `rp` answers.
    Unknown,
}

impl RunLease {
    /// The lease `launch` handed over at a start; at a resume the
    /// night's, or the run's own, rebuilt once `rp` answers.
    fn at_start(state: &AppState, manifest: &RunManifest, launch: Option<&Launch>) -> Self {
        let held = match launch {
            Some(launch) => launch.lease.clone(),
            None if manifest.night => state.night_lease.clone(),
            None => return Self::Unknown,
        };
        match (held, manifest.night) {
            (Some(held), true) => Self::Night(held),
            (Some(held), false) => Self::Own(held),
            (None, _) => Self::None,
        }
    }

    fn held(&self) -> Option<&HeldLease> {
        match self {
            Self::Night(held) | Self::Own(held) => Some(held),
            Self::None | Self::Unknown => None,
        }
    }

    /// How many unsafe transitions the lease has told of: none without
    /// one.
    fn unsafe_transitions(&self) -> u64 {
        self.held().map_or(0, HeldLease::unsafe_transitions)
    }

    /// Release the run's own lease as the run ends; the night's stays
    /// the night's.
    async fn release_own(&self, mcp: &McpClient) {
        if let Self::Own(held) = self {
            held.release(mcp).await;
        }
    }
}

/// The `_recovery.reason` a resume after `reason` reports.
const fn recovery_reason(reason: &PauseReason) -> &'static str {
    match reason {
        PauseReason::Safety(_) => "safety_interruption",
        PauseReason::RpOutage(_) => "rp_outage",
    }
}

/// How getting a pass ready ended other than ready.
#[derive(Debug)]
enum Unready {
    /// The run was stopped while it waited for safe conditions.
    Stopped,
    /// The run pauses again: `rp` went away, or the unsafe transition
    /// ended the re-acquire before it was granted.
    Paused(PauseReason),
    /// The lease ended for good; the run ends `failed` with this error.
    Ended(String),
}

/// The read of safe conditions, and the hold of the lease again, that a
/// pass starts after.
trait GetReady {
    fn get_ready(&self, lease: &mut RunLease) -> impl Future<Output = Result<(), Unready>> + Send;
}

/// What `supervise` gets a pass ready with.
struct BeforeThePass<'a> {
    state: &'a AppState,
    manifest: &'a RunManifest,
    document: &'a Document,
    mcp: &'a McpClient,
    mcp_url: &'a str,
    connection: &'a RpConnection,
    stop: &'a CancellationToken,
    /// `Some` on a resume.
    recovery: Option<&'static str>,
}

impl GetReady for BeforeThePass<'_> {
    async fn get_ready(&self, lease: &mut RunLease) -> Result<(), Unready> {
        // A resume never re-executes into a closed gate, and a run whose
        // frames need the sky never starts into one (design § Safety
        // Behavior).
        if self.recovery.is_none() && self.document.on_unsafe != OnUnsafe::Pause {
            return Ok(());
        }
        let waited = wait_for_safe(
            self.state,
            &self.manifest.run_id,
            self.mcp,
            self.mcp_url,
            self.connection,
            self.stop,
        )
        .await
        .map_err(|end| match end {
            WaitEnd::Stopped => Unready::Stopped,
            WaitEnd::Unavailable(message) => Unready::Paused(PauseReason::RpOutage(message)),
        })?;
        // A start that waited out a spell holds its lease again as a
        // resume does: the transition ended it, or it idled out.
        if self.recovery.is_some() || waited {
            hold_on_resume(self.state, self.manifest, self.document, self.mcp, lease)
                .await
                .map_err(|held| match held {
                    Held::Paused(reason) => Unready::Paused(reason),
                    Held::Ended(error) => Unready::Ended(error),
                })?;
        }
        Ok(())
    }
}

/// Get a pass ready until the lease tells of no unsafe transition across
/// it, and start the pass from how many it had told of before: the pass
/// answers every transition beyond them (design § Safety Behavior). One
/// told of while the pass got ready may be the spell its read waited
/// out, or one that began after the read, so the pass reads again.
///
/// # Errors
///
/// How getting ready ended, when it did not.
async fn ready_from(lease: &mut RunLease, ready: &(impl GetReady + Sync)) -> Result<(), Unready> {
    loop {
        let told = lease.unsafe_transitions();
        ready.get_ready(lease).await?;
        if lease.unsafe_transitions() == told {
            if let Some(held) = lease.held() {
                held.start_pass_from(told);
            }
            return Ok(());
        }
        debug!("rp told of an unsafe transition while the pass got ready; reading again");
    }
}

/// How holding the lease again at a resume went, other than held.
enum Held {
    /// The run pauses again: `rp` cannot be reached, or the unsafe
    /// transition ended the re-acquire before it was granted.
    Paused(PauseReason),
    /// The lease ended for good; the run ends `failed` with this error.
    Ended(String),
}

/// Hold the run's lease again before the document re-executes (design
/// § Re-entrancy Contract, step 2): a resumed run's own is rebuilt
/// first, under the id its manifest keeps.
///
/// # Errors
///
/// [`Held::Paused`] for a pause, or [`Held::Ended`] for a lease that
/// ended for good.
async fn hold_on_resume(
    state: &AppState,
    manifest: &RunManifest,
    document: &Document,
    mcp: &McpClient,
    lease: &mut RunLease,
) -> Result<(), Held> {
    if matches!(lease, RunLease::Unknown) {
        *lease = own_lease_resumed(state, manifest, document, mcp)
            .await
            .map_err(|message| Held::Paused(PauseReason::RpOutage(message)))?;
    }
    let held = match lease {
        // A night that holds no lease, on a rig with no train: nothing to
        // hold again.
        RunLease::Night(held) if held.id().is_none() && held.ended().is_none() => return Ok(()),
        RunLease::Night(held) | RunLease::Own(held) => held,
        RunLease::None | RunLease::Unknown => return Ok(()),
    };
    held.hold_again(mcp).await.map_err(|e| match e {
        ToolCallError::Unavailable(message) => Held::Paused(PauseReason::RpOutage(message)),
        ToolCallError::SafetyStopped(message) => Held::Paused(PauseReason::Safety(message)),
        ToolCallError::Failed(message) | ToolCallError::LeaseEnded(message) => Held::Ended(message),
    })
}

/// A resumed run's own lease, under the id its manifest keeps: `None` on
/// a rig with no train.
///
/// # Errors
///
/// `rp`'s failure to list its trains.
async fn own_lease_resumed(
    state: &AppState,
    manifest: &RunManifest,
    document: &Document,
    mcp: &McpClient,
) -> Result<RunLease, String> {
    let terms = own_lease_terms(mcp, document, &manifest.params, &manifest.session_id)
        .await
        .map_err(|e| e.to_string())?;
    Ok(terms.map_or(RunLease::None, |terms| {
        RunLease::Own(HeldLease::new(
            terms,
            manifest.lease_id.clone(),
            manifest_persist(state.config.state_dir.clone(), manifest.clone()),
        ))
    }))
}

/// How one execution pass ended.
enum PassEnd {
    /// The run is over and recorded (complete, failed, or stopped).
    Ended,
    /// The run is paused; the supervisor waits and re-executes.
    Paused(PauseReason),
}

/// One execution of the document against a connected `rp`: bind the
/// parameters, load or replace the blackboard, subscribe to events, run.
struct Pass<'a> {
    state: &'a AppState,
    manifest: &'a RunManifest,
    document: &'a Document,
    mcp: &'a McpClient,
    mcp_url: &'a str,
    connection: &'a RpConnection,
    /// `Some` on a resume: the `_recovery.reason` the document sees.
    recovery: Option<&'static str>,
    stop: &'a CancellationToken,
    lease: &'a RunLease,
    takes_lease: &'a HashSet<String>,
}

impl Pass<'_> {
    async fn execute(self) -> PassEnd {
        let (state, manifest) = (self.state, self.manifest);
        let supplied = (!manifest.params.is_null()).then_some(&manifest.params);
        let params = match bind_parameters(&self.document.parameters, supplied) {
            Ok(mut params) => {
                if let Some(reason) = self.recovery {
                    info!(run_id = %manifest.run_id, reason, "resuming; re-executing from the root");
                    if let Value::Object(map) = &mut params {
                        map.insert("_recovery".to_owned(), json!({ "reason": reason }));
                    }
                }
                params
            }
            Err(issues) => {
                let message = format!("parameter validation failed: {}", issue_messages(&issues));
                self.lease.release_own(self.mcp).await;
                end_failed(state, manifest, &message, None).await;
                return PassEnd::Ended;
            }
        };

        // Fresh start: a leftover file under this id is deleted eagerly.
        // Resume: reload what the paused run persisted.
        let blackboard_path = manifest.blackboard_path(&state.config.state_dir);
        let blackboard = if self.recovery.is_some() {
            Blackboard::load(blackboard_path).await
        } else {
            Blackboard::replace(blackboard_path).await
        };
        let mut blackboard = match blackboard {
            Ok(blackboard) => blackboard,
            Err(e) => {
                self.lease.release_own(self.mcp).await;
                end_failed(state, manifest, &e.to_string(), None).await;
                return PassEnd::Ended;
            }
        };

        let intake =
            events::subscribe(events_url(&state.config, self.mcp_url), self.connection).await;
        state.runs.mark_running(&manifest.run_id);
        let outcome = match self.lease.held() {
            Some(held) => {
                let tools = LeasedClient::new(self.mcp, held, self.takes_lease);
                let run = run_with_stop(
                    self.document,
                    &params,
                    &mut blackboard,
                    &tools,
                    &SystemClock,
                    intake,
                    self.stop,
                );
                // Renewed while no call is in flight, as through a `wait`.
                tokio::select! {
                    outcome = run => outcome,
                    never = held.keep_renewed(self.mcp) => match never {},
                }
            }
            None => {
                run_with_stop(
                    self.document,
                    &params,
                    &mut blackboard,
                    self.mcp,
                    &SystemClock,
                    intake,
                    self.stop,
                )
                .await
            }
        };
        if !matches!(outcome, RunOutcome::Paused(_)) {
            // Released once the `finally` blocks have run, before the
            // manifest that names the lease goes.
            self.lease.release_own(self.mcp).await;
        }
        let report = blackboard.value().get("report").cloned();
        match outcome {
            RunOutcome::Completed => {
                end(
                    state,
                    manifest,
                    RunState::Complete,
                    completion_result(&manifest.workflow, "complete", None, report.as_ref()),
                )
                .await;
                PassEnd::Ended
            }
            RunOutcome::Failed(error) => {
                end_failed(state, manifest, &error.message, report.as_ref()).await;
                PassEnd::Ended
            }
            RunOutcome::Stopped => {
                end_stopped(state, manifest, report.as_ref()).await;
                PassEnd::Ended
            }
            RunOutcome::Paused(reason) => PassEnd::Paused(reason),
        }
    }
}

/// Connect to `rp`, fetch the catalog, and (re)validate the document
/// against it — retrying with backoff while `rp` is unreachable, until
/// `deadline` (`None`: unbounded) or the stop token.
async fn connect_with_backoff(
    state: &AppState,
    manifest: &RunManifest,
    mcp_url: &str,
    connection: &RpConnection,
    deadline: Option<Instant>,
    stop: &CancellationToken,
) -> Result<Connected, ConnectEnd> {
    let mut delay = INITIAL_BACKOFF;
    loop {
        // Three outcomes: connected and valid; connected but invalid
        // (the run fails); not connected (retry).
        let message = match connect_and_validate(state, manifest, mcp_url, connection).await {
            Ok(connected) => return Ok(connected),
            Err(Attempt::Invalid(message)) => return Err(ConnectEnd::Failed(message)),
            Err(Attempt::Unreachable(message)) => message,
        };
        debug!(run_id = %manifest.run_id, error = %message, "rp unreachable; will retry");
        state
            .runs
            .mark_paused(&manifest.run_id, "rp_outage", &message);
        let now = Instant::now();
        if deadline.is_some_and(|d| now >= d) {
            return Err(ConnectEnd::Failed(format!(
                "rp unreachable for {}: {message}",
                humantime::format_duration(state.config.rp_outage_grace)
            )));
        }
        let sleep_for = deadline.map_or(delay, |d| delay.min(d.saturating_duration_since(now)));
        tokio::select! {
            () = stop.cancelled() => return Err(ConnectEnd::Stopped),
            () = tokio::time::sleep(sleep_for) => {}
        }
        delay = delay.saturating_mul(2).min(MAX_BACKOFF);
    }
}

/// A connected `rp`: the document validated against its catalog, the
/// client, and the catalog's tools that take a `lease_id`.
type Connected = (Document, McpClient, Arc<HashSet<String>>);

/// One connect attempt's failure.
enum Attempt {
    /// `rp` did not answer: retry.
    Unreachable(String),
    /// `rp` answered and the document does not pass: the run fails.
    Invalid(String),
}

/// Connect, fetch the catalog, and run the document through all three
/// validation layers against it — `rp` answered, so the document must
/// pass now or the run fails loudly rather than mid-night.
async fn connect_and_validate(
    state: &AppState,
    manifest: &RunManifest,
    mcp_url: &str,
    connection: &RpConnection,
) -> Result<Connected, Attempt> {
    let mcp = McpClient::connect(mcp_url, connection.auth(), connection.ca_path())
        .await
        .map_err(|e| Attempt::Unreachable(e.to_string()))?;
    let catalog = mcp
        .list_tools()
        .await
        .map_err(|e| Attempt::Unreachable(e.to_string()))?;
    let path = resolve_workflow_path(&state.config.workflows_dir, &manifest.workflow)
        .map_err(Attempt::Invalid)?;
    let source = tokio::fs::read_to_string(&path).await.map_err(|e| {
        Attempt::Invalid(format!(
            "cannot read workflow `{}` at {}: {e}",
            manifest.workflow,
            path.display()
        ))
    })?;
    let document = Document::parse(&source).map_err(|issues| {
        Attempt::Invalid(format!(
            "document failed validation: {}",
            issue_messages(&issues)
        ))
    })?;
    let issues = validate_against_catalog(&document, &catalog);
    if !issues.is_empty() {
        return Err(Attempt::Invalid(format!(
            "catalog validation failed: {}",
            issue_messages(&issues)
        )));
    }
    let takes_lease = Arc::new(lease::tools_taking_a_lease(&catalog));
    Ok((document, mcp, takes_lease))
}

pub(crate) fn issue_messages(issues: &[crate::document::ValidationIssue]) -> String {
    issues
        .iter()
        .map(|i| {
            if i.pointer.is_empty() {
                i.message.clone()
            } else {
                format!("{}: {}", i.pointer, i.message)
            }
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// Wait until `rp` reports safe conditions: `get_safety_status` every
/// `safety_poll_interval`, woken early by a `safety_changed` event with
/// `new_state: "safe"`. Marks the run paused for safety while it waits,
/// and answers whether it did: `false` when the first read was safe.
async fn wait_for_safe(
    state: &AppState,
    run_id: &str,
    mcp: &McpClient,
    mcp_url: &str,
    connection: &RpConnection,
    stop: &CancellationToken,
) -> Result<bool, WaitEnd> {
    let mut intake: Option<crate::engine::EventIntake> = None;
    loop {
        match mcp.call("get_safety_status", Map::new()).await {
            Ok(status) => {
                if status.get("overall").and_then(Value::as_str) == Some("safe") {
                    debug!(run_id, "rp reports safe conditions");
                    return Ok(intake.is_some());
                }
                let detail = unsafe_detail(&status);
                debug!(run_id, %detail, "rp reports unsafe conditions; waiting");
                state.runs.mark_paused(run_id, "safety", &detail);
            }
            Err(ToolCallError::Unavailable(message)) => return Err(WaitEnd::Unavailable(message)),
            Err(e) => {
                // A healthy rp that cannot answer its own safety status:
                // keep waiting on the poll cadence.
                debug!(run_id, error = %e, "get_safety_status failed; waiting");
            }
        }
        // Subscribed lazily: the first status read decides whether a
        // wait is needed at all.
        let events = match intake.as_mut() {
            Some(events) => events,
            None => intake
                .insert(events::subscribe(events_url(&state.config, mcp_url), connection).await),
        };
        let poll = tokio::time::sleep(state.config.safety_poll_interval);
        tokio::pin!(poll);
        loop {
            tokio::select! {
                () = stop.cancelled() => return Err(WaitEnd::Stopped),
                event = events.next() => {
                    if event.event == "safety_changed"
                        && event.payload.get("new_state").and_then(Value::as_str) == Some("safe")
                    {
                        debug!(run_id, "safety_changed: safe; re-reading the status");
                        break;
                    }
                }
                () = &mut poll => break,
            }
        }
    }
}

/// A one-line description of an unsafe `get_safety_status` result.
fn unsafe_detail(status: &Value) -> String {
    let overall = status
        .get("overall")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let monitors = status
        .get("monitors")
        .and_then(Value::as_array)
        .map_or_default(|monitors| {
            monitors
                .iter()
                .filter_map(|m| {
                    let id = m.get("id").and_then(Value::as_str)?;
                    let state = m.get("state").and_then(Value::as_str)?;
                    Some(format!("{id}={state}"))
                })
                .collect::<Vec<_>>()
                .join(", ")
        });
    if monitors.is_empty() {
        format!("rp reports {overall}")
    } else {
        format!("rp reports {overall} (monitors: {monitors})")
    }
}

/// The `session.report.*` object a run accumulated: the in-memory
/// blackboard's when a pass just ended, else the persisted one — a stop
/// or a failure that lands during a pause wait still reports what the
/// document summarised before pausing.
async fn report_for(
    state: &AppState,
    manifest: &RunManifest,
    in_memory: Option<&Value>,
) -> Option<Value> {
    if let Some(report) = in_memory {
        return Some(report.clone());
    }
    let path = manifest.blackboard_path(&state.config.state_dir);
    match Blackboard::load(path).await {
        Ok(blackboard) => blackboard.value().get("report").cloned(),
        Err(e) => {
            debug!(run_id = %manifest.run_id, error = %e, "no persisted report to carry into the outcome");
            None
        }
    }
}

async fn end_failed(state: &AppState, manifest: &RunManifest, error: &str, report: Option<&Value>) {
    warn!(run_id = %manifest.run_id, error, "run failed");
    let report = report_for(state, manifest, report).await;
    end(
        state,
        manifest,
        RunState::Failed,
        completion_result(&manifest.workflow, "failed", Some(error), report.as_ref()),
    )
    .await;
}

async fn end_stopped(state: &AppState, manifest: &RunManifest, report: Option<&Value>) {
    let report = report_for(state, manifest, report).await;
    end(
        state,
        manifest,
        RunState::Stopped,
        completion_result(&manifest.workflow, "stopped", None, report.as_ref()),
    )
    .await;
}

/// Record the outcome and delete the run's files — the manifest
/// **first**: it is the one marker self-resume acts on, so a crash
/// between the two unlinks leaves an orphan blackboard (replaced
/// eagerly by the next run under that session id), never an ended run
/// that a restart would execute again.
async fn end(state: &AppState, manifest: &RunManifest, run_state: RunState, outcome: Value) {
    info!(run_id = %manifest.run_id, state = ?run_state, "run ended");
    remove_quietly(
        &RunManifest::path(&state.config.state_dir, &manifest.session_id),
        "manifest",
    )
    .await;
    remove_quietly(
        &manifest.blackboard_path(&state.config.state_dir),
        "blackboard",
    )
    .await;
    state
        .runs
        .mark_ended(&manifest.run_id, run_state, outcome, Timestamp::now());
}

/// Self-resume on startup (design § Runs): every manifest in `state_dir`
/// is resumed under its original ids, waiting for `rp` unbounded.
pub async fn resume_on_start(state: Arc<AppState>) {
    let manifests = RunManifest::scan(&state.config.state_dir).await;
    if manifests.is_empty() {
        debug!("no run manifests to resume");
        return;
    }
    for manifest in manifests {
        match state.runs.start(
            &manifest.run_id,
            &manifest.session_id,
            &manifest.workflow,
            manifest.started_at,
        ) {
            Ok(stop) => {
                info!(
                    run_id = %manifest.run_id,
                    workflow = %manifest.workflow,
                    "resuming the run left by the previous process"
                );
                tokio::spawn(supervise(state.clone(), manifest, stop, None));
            }
            Err(taken) => warn!(
                run_id = %manifest.run_id,
                ?taken,
                "the run slot is taken; manifest left in place"
            ),
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering::SeqCst;

    use jiff::SignedDuration;

    use super::*;

    #[test]
    fn the_registry_admits_one_active_run_at_a_time() {
        let registry = RunRegistry::default();
        let now = Timestamp::now();
        registry.start("run-1", "s-1", "flats", now).unwrap();
        assert_eq!(
            registry.start("run-2", "s-2", "flats", now).unwrap_err(),
            SlotTaken::Run("run-1".into())
        );
        registry.mark_paused("run-1", "safety", "clouds");
        assert_eq!(
            registry.start("run-2", "s-2", "flats", now).unwrap_err(),
            SlotTaken::Run("run-1".into()),
            "a paused run still owns the rig"
        );
        registry.mark_ended("run-1", RunState::Complete, json!({}), now);
        registry.start("run-2", "s-2", "flats", now).unwrap();
        assert_eq!(registry.active().as_deref(), Some("run-2"));
        let listed: Vec<_> = registry.list().into_iter().map(|r| r.run_id).collect();
        assert_eq!(listed, vec!["run-2", "run-1"], "newest first");
    }

    #[test]
    fn the_night_holds_the_slot_only_while_no_run_is_active() {
        let registry = RunRegistry::default();
        let now = Timestamp::now();
        assert!(registry.hold_for_night());
        assert!(registry.held_for_night());
        assert_eq!(
            registry.start("run-1", "s-1", "flats", now).unwrap_err(),
            SlotTaken::Night
        );
        registry.release_night();
        assert!(!registry.held_for_night());
        registry.start("run-1", "s-1", "flats", now).unwrap();
        assert!(!registry.hold_for_night(), "the active run keeps the slot");
        assert!(!registry.held_for_night());
    }

    #[test]
    fn the_night_hands_its_hold_to_the_run_it_starts() {
        let registry = RunRegistry::default();
        let now = Timestamp::now();
        assert!(registry.hold_for_night());
        assert_eq!(
            registry.start("run-1", "s-1", "flats", now).unwrap_err(),
            SlotTaken::Night
        );

        registry
            .start_from_night("run-2", "night-2026-11-23-0", "flats", now)
            .unwrap();
        assert!(!registry.held_for_night(), "the hold went to the run");
        assert_eq!(registry.active().as_deref(), Some("run-2"));
        assert_eq!(
            registry
                .start_from_night("run-3", "night-2026-11-23-1", "flats", now)
                .unwrap_err(),
            SlotTaken::Run("run-2".into()),
            "one run at a time, the night's included"
        );
    }

    #[test]
    fn a_pause_and_a_resume_are_reported_on_the_record() {
        let registry = RunRegistry::default();
        registry
            .start("run-1", "s-1", "deep-sky", Timestamp::now())
            .unwrap();
        registry.mark_paused("run-1", "rp_outage", "connection refused");
        let record = registry.get("run-1").unwrap();
        assert_eq!(record.state, RunState::Paused);
        assert_eq!(record.paused_reason, Some("rp_outage"));
        assert_eq!(record.paused_detail.as_deref(), Some("connection refused"));
        registry.mark_running("run-1");
        let record = registry.get("run-1").unwrap();
        assert_eq!(record.state, RunState::Running);
        assert_eq!(record.paused_reason, None);
        let json = serde_json::to_value(&record).unwrap();
        assert_eq!(json["state"], json!("running"));
        assert!(json.get("paused_reason").is_none(), "{json}");
        assert!(json.get("stop").is_none(), "the token is not serialized");
    }

    #[test]
    fn stopping_fires_the_token_once_and_refuses_ended_runs() {
        let registry = RunRegistry::default();
        let token = registry
            .start("run-1", "s-1", "flats", Timestamp::now())
            .unwrap();
        assert_eq!(registry.stop("run-9").unwrap_err(), StopError::NotFound);
        registry.stop("run-1").unwrap();
        assert!(token.is_cancelled());
        registry.mark_ended("run-1", RunState::Stopped, json!({}), Timestamp::now());
        assert_eq!(
            registry.stop("run-1").unwrap_err(),
            StopError::AlreadyEnded(RunState::Stopped)
        );
    }

    #[tokio::test]
    async fn the_manifest_round_trips_and_scans_in_start_order() {
        let dir = tempfile::tempdir().unwrap();
        let older = RunManifest {
            run_id: "run-a".into(),
            session_id: "s-a".into(),
            workflow: "flats".into(),
            params: json!({ "camera_id": "main-cam" }),
            started_at: Timestamp::now() - SignedDuration::from_mins(5),
            lease_id: None,
            night: false,
        };
        let newer = RunManifest {
            run_id: "run-b".into(),
            session_id: "s-b".into(),
            workflow: "deep_sky".into(),
            params: json!({}),
            started_at: Timestamp::now(),
            lease_id: None,
            night: false,
        };
        newer.write(dir.path()).await.unwrap();
        older.write(dir.path()).await.unwrap();
        // A stray blackboard and garbage are not manifests.
        std::fs::write(dir.path().join("s-a.json"), b"{}").unwrap();
        std::fs::write(dir.path().join("bad.run.json"), b"not json").unwrap();

        let found = RunManifest::scan(dir.path()).await;
        assert_eq!(found, vec![older.clone(), newer]);
        assert_eq!(
            RunManifest::path(dir.path(), "s-a"),
            dir.path().join("s-a.run.json")
        );
        assert_eq!(
            older.blackboard_path(dir.path()),
            dir.path().join("s-a.json")
        );
    }

    /// A rig's manifest carries its start to the microsecond, as its
    /// writer had it, and resumes at the instant it names.
    #[test]
    fn a_manifest_with_a_fractional_start_reads_as_written() {
        let manifest: RunManifest = serde_json::from_str(
            r#"{
  "run_id": "run-1",
  "session_id": "sess-1",
  "workflow": "deep_sky",
  "params": {
    "target": "M31"
  },
  "started_at": "2026-11-24T00:30:15.500001Z",
  "night": true
}"#,
        )
        .unwrap();
        assert_eq!(
            manifest.started_at,
            crate::test_time::utc(2026, 11, 24, 0, 30, 15) + SignedDuration::from_micros(500_001)
        );
        assert!(manifest.night);
        assert_eq!(
            serde_json::to_value(&manifest).unwrap()["started_at"],
            "2026-11-24T00:30:15.500001Z"
        );
    }

    #[test]
    fn minted_ids_are_distinct_and_path_safe() {
        let now = Timestamp::now();
        let a = mint_session_id(now);
        let b = mint_session_id(now);
        assert_ne!(a, b);
        assert!(a.starts_with("session-"), "{a}");
        // The UTC start, to the second, names the blackboard file.
        let at = "2026-11-24T00:30:15.9-06:00".parse().unwrap();
        let named = mint_session_id(at);
        assert!(named.starts_with("session-20261124-063015-"), "{named}");
        assert_eq!(named.len(), "session-20261124-063015-0000".len(), "{named}");
        assert!(valid_session_id(&a));
        assert!(mint_run_id().starts_with("run-"));
        assert_ne!(mint_run_id(), mint_run_id());
        for bad in ["", ".", "..", "a/b", "a\\b"] {
            assert!(!valid_session_id(bad), "{bad:?}");
        }
    }

    /// A stop that lands outside an execution pass (during a pause wait)
    /// still carries the report the document persisted before pausing.
    #[tokio::test]
    async fn a_stop_during_a_pause_keeps_the_persisted_report_in_the_outcome() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new(Config {
            server: crate::config::ServerConfig::new(0),
            workflows_dir: dir.path().join("workflows"),
            state_dir: dir.path().to_path_buf(),
            mcp_server_url: None,
            events_url: None,
            service_auth: None,
            ca_cert: None,
            rp_outage_grace: Duration::from_secs(1),
            safety_poll_interval: Duration::from_millis(50),
            resume_on_start: false,
            night: None,
        });
        let manifest = RunManifest {
            run_id: "run-1".into(),
            session_id: "s-1".into(),
            workflow: "flats".into(),
            params: json!({}),
            started_at: Timestamp::now(),
            lease_id: None,
            night: false,
        };
        manifest.write(dir.path()).await.unwrap();
        std::fs::write(
            dir.path().join("s-1.json"),
            br#"{ "report": { "frames": 12 } }"#,
        )
        .unwrap();
        state
            .runs
            .start("run-1", "s-1", "flats", Timestamp::now())
            .unwrap();

        end_stopped(&state, &manifest, None).await;

        let record = state.runs.get("run-1").unwrap();
        assert_eq!(record.state, RunState::Stopped);
        assert_eq!(
            record.outcome,
            Some(json!({ "workflow": "flats", "outcome": "stopped", "frames": 12 }))
        );
        assert!(
            !dir.path().join("s-1.json").exists(),
            "the blackboard is deleted"
        );
        assert!(
            !dir.path().join("s-1.run.json").exists(),
            "the manifest is deleted"
        );
    }

    #[test]
    fn the_completion_payload_merges_the_report_under_the_fixed_keys() {
        let report = json!({ "frames": 30, "outcome": "shadowed" });
        let payload = completion_result("flats", "complete", None, Some(&report));
        assert_eq!(
            payload,
            json!({ "workflow": "flats", "outcome": "complete", "frames": 30 })
        );
        let payload = completion_result("flats", "failed", Some("lens cap on"), None);
        assert_eq!(payload["error"], json!("lens cap on"));
    }

    #[test]
    fn unsafe_detail_names_the_monitors() {
        let status = json!({
            "overall": "unsafe",
            "monitors": [ { "id": "weather", "state": "unsafe" }, { "id": "roof", "state": "safe" } ]
        });
        assert_eq!(
            unsafe_detail(&status),
            "rp reports unsafe (monitors: weather=unsafe, roof=safe)"
        );
        assert_eq!(unsafe_detail(&json!({})), "rp reports unknown");
    }

    #[test]
    fn rp_base_url_strips_the_mcp_suffix_with_or_without_a_trailing_slash() {
        for url in ["http://host:11115/mcp", "http://host:11115/mcp/"] {
            assert_eq!(rp_base_url(url), "http://host:11115", "{url}");
        }
        assert_eq!(rp_base_url("http://host:11115/"), "http://host:11115");
    }

    // --- the unsafe transitions a pass starts from ---------------------------

    /// An `rp` that refuses the next `refusals` renewals of the lease as
    /// ended at the unsafe transition, and grants every other call.
    struct EndsAtTheTransition {
        refusals: AtomicUsize,
    }

    impl ToolClient for EndsAtTheTransition {
        async fn call(&self, tool: &str, args: Map<String, Value>) -> Result<Value, ToolCallError> {
            if tool == "renew_train_lease" && self.refusals.load(SeqCst) > 0 {
                self.refusals.fetch_sub(1, SeqCst);
                let id = args
                    .get("lease_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                return Err(ToolCallError::Failed(format!(
                    "renew_train_lease: lease '{id}' is not held: ended at the unsafe transition"
                )));
            }
            Ok(json!({}))
        }
    }

    /// Gets a pass ready by holding the lease again, as a resume does.
    struct HoldsAgain<'a> {
        rp: &'a EndsAtTheTransition,
        readied: AtomicUsize,
    }

    impl GetReady for HoldsAgain<'_> {
        async fn get_ready(&self, lease: &mut RunLease) -> Result<(), Unready> {
            self.readied.fetch_add(1, SeqCst);
            let held = lease.held().expect("the run holds a lease");
            held.hold_again(self.rp)
                .await
                .map_err(|e| Unready::Ended(e.to_string()))
        }
    }

    fn own_lease(id: &str) -> RunLease {
        let persist: Persist = Arc::new(|_| Box::pin(async {}));
        let terms = LeaseTerms {
            train_ids: vec!["main".to_owned()],
            holder: "session-runner run s".to_owned(),
        };
        RunLease::Own(HeldLease::new(terms, Some(id.to_owned()), persist))
    }

    /// The unsafe transitions the run's pass under `lease` is told of, and
    /// the count it starts from, as the engine reads them.
    fn pass_transitions(lease: &RunLease, rp: &EndsAtTheTransition) -> (u64, u64) {
        let takes = HashSet::new();
        let client = LeasedClient::new(rp, lease.held().unwrap(), &takes);
        let transitions = client.unsafe_transitions().unwrap();
        let told = *transitions.told.borrow();
        (told, transitions.before_the_pass)
    }

    #[tokio::test]
    async fn a_pass_answers_the_transitions_told_of_after_it_got_ready_and_not_before() {
        // The spell an earlier pass paused for, told of before this one.
        let rp = EndsAtTheTransition {
            refusals: AtomicUsize::new(1),
        };
        let mut lease = own_lease("a");
        lease.held().unwrap().hold_again(&rp).await.unwrap();
        let ready = HoldsAgain {
            rp: &rp,
            readied: AtomicUsize::new(0),
        };

        ready_from(&mut lease, &ready).await.unwrap();
        // The night's renewal meets the next transition's refusal before
        // the engine asks.
        rp.refusals.store(1, SeqCst);
        lease.held().unwrap().renew(&rp).await;

        assert_eq!(
            (pass_transitions(&lease, &rp), ready.readied.into_inner()),
            ((2, 1), 1)
        );
    }

    #[tokio::test]
    async fn a_transition_told_of_while_the_pass_got_ready_sends_it_back_to_read_again() {
        // The hold meets the lease's refusal at a transition: the spell
        // the read waited out, or one that began after the read.
        let rp = EndsAtTheTransition {
            refusals: AtomicUsize::new(1),
        };
        let mut lease = own_lease("a");
        let ready = HoldsAgain {
            rp: &rp,
            readied: AtomicUsize::new(0),
        };

        ready_from(&mut lease, &ready).await.unwrap();

        assert_eq!(
            (pass_transitions(&lease, &rp), ready.readied.into_inner()),
            ((1, 1), 2)
        );
    }
}
