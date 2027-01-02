//! Engine semantics tests — the design doc's § Testing Strategy battery,
//! driven against a scripted [`ToolClient`] and a mock [`Clock`]:
//! sequencing, `result` scoping, `set` ordering and persistence,
//! `try`/`catch`/`finally` paths (including finally-does-not-mask),
//! `retry`, loop bounds and `result.converged`, `once` bookkeeping,
//! waits, the pause paths (safety, rp outage), and the stop token.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use jiff::Timestamp;
use serde_json::{json, Map, Value};
use tokio_util::sync::CancellationToken;

use super::{
    run, run_with_stop, Clock, EngineEvent, EventIntake, PauseReason, RunOutcome, ToolCallError,
    ToolClient,
};
use crate::blackboard::Blackboard;
use crate::document::{bind_parameters, Document};
use jiff::SignedDuration;

// --- test doubles ---------------------------------------------------------

type Responder =
    Box<dyn Fn(usize, &str, &Map<String, Value>) -> Result<Value, ToolCallError> + Send + Sync>;

/// A `ToolClient` driven by a closure; records every call in order.
///
/// `get_cooling_status` is answered and recorded apart: every run of the
/// deep-sky document asks it once before its first light frame, whatever
/// the test is about, so a camera that holds its rung is the default and
/// neither the closures nor the call sequences name it.
struct MockTools {
    responder: Responder,
    calls: Mutex<Vec<(String, Value)>>,
    cooling: Mutex<VecDeque<Result<Value, ToolCallError>>>,
    cooling_reads: Mutex<Vec<Value>>,
}

impl MockTools {
    fn new(
        responder: impl Fn(usize, &str, &Map<String, Value>) -> Result<Value, ToolCallError>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        Self {
            responder: Box::new(responder),
            calls: Mutex::new(Vec::new()),
            cooling: Mutex::new(VecDeque::new()),
            cooling_reads: Mutex::new(Vec::new()),
        }
    }

    /// `get_cooling_status` answers `reads` in turn, then a held rung.
    fn with_cooling(self, reads: Vec<Result<Value, ToolCallError>>) -> Self {
        Self {
            cooling: Mutex::new(VecDeque::from(reads)),
            ..self
        }
    }

    /// The arguments of every `get_cooling_status` call, in order.
    fn cooling_reads(&self) -> Vec<Value> {
        self.cooling_reads.lock().unwrap().clone()
    }

    /// Every call succeeds with `result`.
    fn ok(result: Value) -> Self {
        Self::new(move |_, _, _| Ok(result.clone()))
    }

    /// Responses consumed in call order; panics when exhausted.
    fn scripted(results: Vec<Result<Value, ToolCallError>>) -> Self {
        let queue = Mutex::new(VecDeque::from(results));
        Self::new(move |_, tool, _| {
            queue
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| panic!("unexpected tool call `{tool}`: script exhausted"))
        })
    }

    /// Panics on any call.
    fn none() -> Self {
        Self::new(|_, tool, _| panic!("unexpected tool call `{tool}`"))
    }

    fn calls(&self) -> Vec<(String, Value)> {
        self.calls.lock().unwrap().clone()
    }

    fn call_names(&self) -> Vec<String> {
        self.calls().into_iter().map(|(name, _)| name).collect()
    }
}

impl ToolClient for MockTools {
    async fn call(&self, tool: &str, args: Map<String, Value>) -> Result<Value, ToolCallError> {
        if tool == "get_cooling_status" {
            self.cooling_reads.lock().unwrap().push(Value::Object(args));
            let scripted = self.cooling.lock().unwrap().pop_front();
            return scripted.unwrap_or_else(|| Ok(cooler_reads("holding")));
        }
        let index = {
            let mut calls = self.calls.lock().unwrap();
            calls.push((tool.to_owned(), Value::Object(args.clone())));
            calls.len() - 1
        };
        (self.responder)(index, tool, &args)
    }
}

/// A `get_cooling_status` answer in `state`.
fn cooler_reads(state: &str) -> Value {
    let setpoint = matches!(state, "cooling" | "holding").then_some(-10.0);
    json!({ "camera_id": "main-cam", "state": state, "setpoint_c": setpoint })
}

/// A deterministic clock: `sleep` advances `now` instantly and records the
/// requested duration.
struct MockClock {
    now: Mutex<Timestamp>,
    sleeps: Mutex<Vec<Duration>>,
}

impl MockClock {
    fn new() -> Self {
        Self {
            now: Mutex::new(crate::test_time::utc(2026, 7, 1, 22, 0, 0)),
            sleeps: Mutex::new(Vec::new()),
        }
    }

    fn sleeps(&self) -> Vec<Duration> {
        self.sleeps.lock().unwrap().clone()
    }

    /// What `sleep` does, from code that cannot await.
    fn advance(&self, duration: Duration) {
        let delta = SignedDuration::try_from(duration).unwrap();
        {
            let mut now = self.now.lock().unwrap();
            *now += delta;
        }
        self.sleeps.lock().unwrap().push(duration);
    }
}

impl Clock for MockClock {
    fn now(&self) -> Timestamp {
        *self.now.lock().unwrap()
    }

    async fn sleep(&self, duration: Duration) {
        self.advance(duration);
    }

    fn monotonic(&self) -> Duration {
        // Mock time passes only while sleeping.
        self.sleeps.lock().unwrap().iter().sum()
    }
}

// --- harness --------------------------------------------------------------

fn make_doc(document: Value) -> Document {
    Document::from_value(&document)
        .unwrap_or_else(|issues| panic!("test document invalid: {issues:#?}"))
}

fn doc_with_root(root: Value) -> Document {
    make_doc(json!({ "version": 1, "name": "test", "root": root }))
}

/// Run `doc` against a blackboard file in `dir` (loaded, so repeated runs
/// share persisted state) and return the outcome plus the final session
/// value. No event stream — see [`run_with_events`] for that.
async fn run_in(
    dir: &tempfile::TempDir,
    doc: &Document,
    params: &Value,
    tools: &MockTools,
    clock: &(impl Clock + Sync),
) -> (RunOutcome, Value) {
    let mut blackboard = Blackboard::load(dir.path().join("session.json"))
        .await
        .unwrap();
    let outcome = run(
        doc,
        params,
        &mut blackboard,
        tools,
        clock,
        EventIntake::disconnected(),
    )
    .await;
    let session = blackboard.value().clone();
    (outcome, session)
}

/// One-shot run of a parameterless document with a live event intake fed
/// by the returned sender's prior sends (buffer the events, then run —
/// the intake is live from run start, so pre-buffered events model events
/// emitted while earlier instructions ran).
async fn run_with_events(
    root: Value,
    tools: &MockTools,
    clock: &(impl Clock + Sync),
    events: EventIntake,
) -> RunOutcome {
    let dir = tempfile::tempdir().unwrap();
    let doc = doc_with_root(root);
    let mut blackboard = Blackboard::load(dir.path().join("session.json"))
        .await
        .unwrap();
    run(&doc, &json!({}), &mut blackboard, tools, clock, events).await
}

/// One-shot run of a parameterless document.
async fn run_root(root: Value, tools: &MockTools) -> (RunOutcome, Value) {
    let dir = tempfile::tempdir().unwrap();
    let doc = doc_with_root(root);
    run_in(&dir, &doc, &json!({}), tools, &MockClock::new()).await
}

#[track_caller]
fn failure(outcome: RunOutcome) -> super::WorkflowError {
    match outcome {
        RunOutcome::Failed(error) => error,
        other => panic!("expected RunOutcome::Failed, got {other:?}"),
    }
}

// --- sequencing and tool calls --------------------------------------------

#[tokio::test]
async fn test_sequence_calls_tools_in_order_with_literal_and_expr_args() {
    let tools = MockTools::ok(json!({}));
    let doc = make_doc(json!({
        "version": 1, "name": "t",
        "parameters": { "cam": { "type": "string", "required": true } },
        "root": { "sequence": [
            { "tool": "a", "args": { "x": 1, "s": "literal" } },
            { "tool": "b", "args": { "camera_id": { "$expr": "params.cam" } } },
            { "tool": "c" }
        ] }
    }));
    let params = bind_parameters(&doc.parameters, Some(&json!({"cam": "main"}))).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (outcome, _) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        tools.calls(),
        vec![
            ("a".to_owned(), json!({"x": 1, "s": "literal"})),
            ("b".to_owned(), json!({"camera_id": "main"})),
            ("c".to_owned(), json!({})),
        ]
    );
}

#[tokio::test]
async fn test_result_scoping_across_instruction_kinds() {
    // `tool` produces a result; `set`, `log`, and `wait` leave it
    // unchanged; an `if` reads it without consuming it; after a container
    // the last inner result is still in scope.
    let tools = MockTools::new(|index, _, _| Ok(json!({ "v": index + 1 })));
    let root = json!({ "sequence": [
        { "tool": "a" },
        { "set": { "session.first": "result.v" } },
        { "log": { "message": "still scoped" } },
        { "wait": { "duration": "1s" } },
        { "set": { "session.after_noops": "result.v" } },
        { "tool": "b" },
        { "if": "result.v == 2",
          "then": [ { "set": { "session.in_branch": "result.v" } } ] },
        { "set": { "session.after_if": "result.v" } }
    ] });
    let (outcome, session) = run_root(root, &tools).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(session["first"], json!(1));
    assert_eq!(session["after_noops"], json!(1));
    assert_eq!(session["in_branch"], json!(2));
    assert_eq!(session["after_if"], json!(2));
}

#[tokio::test]
async fn test_result_is_null_at_session_start() {
    let tools = MockTools::none();
    let root = json!({ "set": { "session.initial": "result == null" } });
    let (outcome, session) = run_root(root, &tools).await;
    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(session["initial"], json!(true));
}

// --- set ------------------------------------------------------------------

#[tokio::test]
async fn test_set_evaluates_all_values_before_writing_any_key() {
    let tools = MockTools::none();
    let root = json!({ "sequence": [
        { "set": { "session.a": "1", "session.b": "2" } },
        // A swap only works if both reads happen before either write.
        { "set": { "session.a": "session.b", "session.b": "session.a" } }
    ] });
    let (outcome, session) = run_root(root, &tools).await;
    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(session["a"], json!(2.0));
    assert_eq!(session["b"], json!(1.0));
}

#[tokio::test]
async fn test_set_persists_before_the_next_instruction_runs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.json");
    let probe_path = path.clone();
    // The tool responder reads the blackboard file from disk: whatever the
    // preceding `set` wrote must already be persisted.
    let tools = MockTools::new(move |_, _, _| {
        let bytes = std::fs::read(&probe_path).unwrap();
        Ok(json!({ "on_disk": serde_json::from_slice::<Value>(&bytes).unwrap() }))
    });
    let doc = doc_with_root(json!({ "sequence": [
        { "set": { "session.x": "42" } },
        { "tool": "probe" },
        { "set": { "session.probed": "result.on_disk.x" } }
    ] }));
    let (outcome, session) = run_in(&dir, &doc, &json!({}), &tools, &MockClock::new()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(session["probed"], json!(42.0));
}

#[tokio::test]
async fn test_set_through_non_object_intermediate_fails_loud() {
    let tools = MockTools::none();
    let root = json!({ "sequence": [
        { "set": { "session.a": "1" } },
        { "id": "bad-write", "set": { "session.a.b": "2" } }
    ] });
    let (outcome, _) = run_root(root, &tools).await;
    let error = failure(outcome);
    assert_eq!(
        error.message,
        "cannot set `session.a.b`: `session.a` is not an object"
    );
    assert_eq!(error.instruction_id.as_deref(), Some("bad-write"));
}

#[tokio::test]
async fn test_set_value_evaluation_error_is_a_workflow_error() {
    let tools = MockTools::none();
    let root = json!({ "id": "s1", "set": { "session.x": "session.missing + 1" } });
    let (outcome, _) = run_root(root, &tools).await;
    let error = failure(outcome);
    assert!(
        error
            .message
            .starts_with("`set` value for `session.x` `session.missing + 1` failed:"),
        "{}",
        error.message
    );
    assert!(error.message.contains("(at "), "{}", error.message);
    assert_eq!(error.instruction_id.as_deref(), Some("s1"));
    assert_eq!(error.tool, None);
}

// --- try / catch / finally -------------------------------------------------

#[tokio::test]
async fn test_try_success_skips_catch_and_runs_finally() {
    let tools = MockTools::ok(json!({}));
    let root = json!({
        "try": [ { "tool": "work" } ],
        "catch": [ { "tool": "never" } ],
        "finally": [ { "tool": "cleanup" } ]
    });
    let (outcome, _) = run_root(root, &tools).await;
    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(tools.call_names(), vec!["work", "cleanup"]);
}

#[tokio::test]
async fn test_catch_sees_error_namespace_and_handles_the_error() {
    let tools = MockTools::new(|_, tool, _| match tool {
        "explode" => Err(ToolCallError::Failed("kaput".to_owned())),
        _ => Ok(json!({})),
    });
    let root = json!({
        "try": [ { "id": "boom", "tool": "explode" } ],
        "catch": [ { "set": {
            "session.msg": "error.message",
            "session.iid": "error.instruction_id",
            "session.tool": "error.tool"
        } } ],
        "finally": [ { "tool": "cleanup" } ]
    });
    let (outcome, session) = run_root(root, &tools).await;

    assert_eq!(outcome, RunOutcome::Completed, "catch handles the error");
    assert_eq!(session["msg"], json!("tool `explode` failed: kaput"));
    assert_eq!(session["iid"], json!("boom"));
    assert_eq!(session["tool"], json!("explode"));
    assert_eq!(tools.call_names(), vec!["explode", "cleanup"]);
}

#[tokio::test]
async fn test_error_namespace_for_a_fail_raised_error_has_null_tool() {
    let tools = MockTools::none();
    let root = json!({
        "try": [ { "fail": { "message": "'deliberate'" } } ],
        "catch": [ { "set": {
            "session.tool_is_null": "error.tool == null",
            "session.iid_is_null": "error.instruction_id == null"
        } } ]
    });
    let (outcome, session) = run_root(root, &tools).await;
    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(session["tool_is_null"], json!(true));
    assert_eq!(session["iid_is_null"], json!(true));
}

#[tokio::test]
async fn test_catch_reraise_via_fail_propagates_and_finally_still_runs() {
    let tools = MockTools::new(|_, tool, _| match tool {
        "explode" => Err(ToolCallError::Failed("kaput".to_owned())),
        _ => Ok(json!({})),
    });
    let root = json!({
        "try": [ { "tool": "explode" } ],
        "catch": [ { "fail": { "message": "error.message" } } ],
        "finally": [ { "tool": "cleanup" } ]
    });
    let (outcome, _) = run_root(root, &tools).await;
    let error = failure(outcome);
    assert_eq!(error.message, "tool `explode` failed: kaput");
    assert_eq!(tools.call_names(), vec!["explode", "cleanup"]);
}

#[tokio::test]
async fn test_finally_failure_on_the_success_path_is_a_workflow_error() {
    let tools = MockTools::new(|_, tool, _| match tool {
        "cleanup" => Err(ToolCallError::Failed("jammed".to_owned())),
        _ => Ok(json!({})),
    });
    let root = json!({
        "try": [ { "tool": "work" } ],
        "finally": [ { "tool": "cleanup" } ]
    });
    let (outcome, _) = run_root(root, &tools).await;
    assert_eq!(failure(outcome).message, "tool `cleanup` failed: jammed");
}

#[tokio::test]
async fn test_finally_failure_never_masks_the_original_error() {
    let tools = MockTools::new(|_, tool, _| Err(ToolCallError::Failed(format!("{tool} broke"))));
    let root = json!({
        "try": [ { "tool": "work" } ],
        "finally": [ { "tool": "cleanup" } ]
    });
    let (outcome, _) = run_root(root, &tools).await;
    assert_eq!(failure(outcome).message, "tool `work` failed: work broke");
    assert_eq!(tools.call_names(), vec!["work", "cleanup"]);
}

#[tokio::test]
async fn test_nested_try_restores_the_enclosing_error_scope() {
    let tools = MockTools::new(|_, tool, _| match tool {
        "outer_boom" => Err(ToolCallError::Failed("outer".to_owned())),
        "inner_boom" => Err(ToolCallError::Failed("inner".to_owned())),
        _ => Ok(json!({})),
    });
    let root = json!({
        "try": [ { "tool": "outer_boom" } ],
        "catch": [
            { "try": [ { "tool": "inner_boom" } ],
              "catch": [ { "set": { "session.inner": "error.message" } } ] },
            { "set": { "session.outer": "error.message" } }
        ]
    });
    let (outcome, session) = run_root(root, &tools).await;
    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(session["inner"], json!("tool `inner_boom` failed: inner"));
    assert_eq!(session["outer"], json!("tool `outer_boom` failed: outer"));
}

#[tokio::test]
async fn test_success_path_finally_keeps_the_enclosing_error_scope_visible() {
    let tools = MockTools::new(|_, tool, _| match tool {
        "explode" => Err(ToolCallError::Failed("kaput".to_owned())),
        _ => Ok(json!({})),
    });
    // The inner try succeeds, so its `finally` runs on the success path —
    // the outer catch's `error.*` (the error still being handled) stays
    // visible rather than being nulled out.
    let root = json!({
        "try": [ { "tool": "explode" } ],
        "catch": [
            { "try": [ { "log": { "message": "recovering" } } ],
              "finally": [ { "set": { "session.seen": "error.message" } } ] }
        ]
    });
    let (outcome, session) = run_root(root, &tools).await;
    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(session["seen"], json!("tool `explode` failed: kaput"));
}

#[tokio::test]
async fn test_error_namespace_is_null_in_a_top_level_success_finally() {
    let tools = MockTools::none();
    let root = json!({
        "try": [ { "set": { "session.x": "1" } } ],
        "finally": [ { "set": { "session.has_error": "has(error.message)" } } ]
    });
    let (outcome, session) = run_root(root, &tools).await;
    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(session["has_error"], json!(false));
}

// --- retry -------------------------------------------------------------------

#[tokio::test]
async fn test_retry_retries_with_backoff_until_success() {
    let tools = MockTools::scripted(vec![
        Err(ToolCallError::Failed("flake 1".to_owned())),
        Err(ToolCallError::Failed("flake 2".to_owned())),
        Ok(json!({"ok": true})),
    ]);
    let clock = MockClock::new();
    let dir = tempfile::tempdir().unwrap();
    let doc = doc_with_root(json!({ "sequence": [
        { "tool": "flaky", "retry": { "max_attempts": 3, "backoff": "10s" } },
        { "set": { "session.ok": "result.ok" } }
    ] }));
    let (outcome, session) = run_in(&dir, &doc, &json!({}), &tools, &clock).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(session["ok"], json!(true));
    assert_eq!(tools.call_names(), vec!["flaky", "flaky", "flaky"]);
    assert_eq!(
        clock.sleeps(),
        vec![Duration::from_secs(10), Duration::from_secs(10)]
    );
}

#[tokio::test]
async fn test_retry_exhaustion_raises_with_the_attempt_count() {
    let tools = MockTools::new(|_, _, _| Err(ToolCallError::Failed("nope".to_owned())));
    let root = json!({ "id": "t1",
        "tool": "flaky", "retry": { "max_attempts": 2, "backoff": "1s" } });
    let (outcome, _) = run_root(root, &tools).await;
    let error = failure(outcome);
    assert_eq!(error.message, "tool `flaky` failed after 2 attempts: nope");
    assert_eq!(error.instruction_id.as_deref(), Some("t1"));
    assert_eq!(error.tool.as_deref(), Some("flaky"));
    assert_eq!(tools.calls().len(), 2);
}

#[tokio::test]
async fn test_tool_failure_without_retry_names_no_attempt_count() {
    let tools = MockTools::new(|_, _, _| Err(ToolCallError::Failed("nope".to_owned())));
    let (outcome, _) = run_root(json!({ "tool": "x" }), &tools).await;
    assert_eq!(failure(outcome).message, "tool `x` failed: nope");
}

#[tokio::test]
async fn test_a_safety_stop_and_an_rp_outage_are_never_retried() {
    for (error, expected) in [
        (
            ToolCallError::SafetyStopped("cancelled: safety".to_owned()),
            PauseReason::Safety("cancelled: safety".to_owned()),
        ),
        (
            ToolCallError::Unavailable("connection reset".to_owned()),
            PauseReason::RpOutage("connection reset".to_owned()),
        ),
    ] {
        let failure = error.clone();
        let tools = MockTools::new(move |_, _, _| Err(failure.clone()));
        let clock = MockClock::new();
        let dir = tempfile::tempdir().unwrap();
        let doc = doc_with_root(
            json!({ "tool": "capture", "retry": { "max_attempts": 5, "backoff": "10s" } }),
        );
        let (outcome, _) = run_in(&dir, &doc, &json!({}), &tools, &clock).await;

        assert_eq!(outcome, RunOutcome::Paused(expected), "{error:?}");
        assert_eq!(tools.calls().len(), 1, "{error:?}");
        assert_eq!(clock.sleeps(), Vec::<Duration>::new(), "{error:?}");
    }
}

// --- repeat ------------------------------------------------------------------

#[tokio::test]
async fn test_repeat_until_converges_and_reports_the_loop_summary() {
    let tools = MockTools::new(|index, _, _| Ok(json!({ "n": index + 1 })));
    let root = json!({ "sequence": [
        { "repeat": { "until": "result.n >= 3", "max_iterations": 10 },
          "body": [ { "tool": "step" } ] },
        { "set": { "session.iterations": "result.iterations",
                   "session.converged": "result.converged" } }
    ] });
    let (outcome, session) = run_root(root, &tools).await;
    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(tools.calls().len(), 3);
    assert_eq!(session["iterations"], json!(3));
    assert_eq!(session["converged"], json!(true));
}

#[tokio::test]
async fn test_repeat_until_exhaustion_completes_with_converged_false() {
    let tools = MockTools::ok(json!({ "n": 0 }));
    let root = json!({ "sequence": [
        { "repeat": { "until": "result.n >= 99", "max_iterations": 2 },
          "body": [ { "tool": "step" } ] },
        { "set": { "session.iterations": "result.iterations",
                   "session.converged": "result.converged" } }
    ] });
    let (outcome, session) = run_root(root, &tools).await;
    // Exhaustion is not an error — the loop completes and the document
    // decides what `converged == false` means.
    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(tools.calls().len(), 2);
    assert_eq!(session["iterations"], json!(2));
    assert_eq!(session["converged"], json!(false));
}

#[tokio::test]
async fn test_repeat_while_runs_while_the_condition_holds() {
    // The second `work` call says stop; the body's `if` flips the gate.
    let tools = MockTools::new(|index, _, _| Ok(json!({ "stop": index == 1 })));
    let root = json!({ "sequence": [
        { "set": { "session.go": "true" } },
        { "repeat": { "while": "session.go == true", "max_iterations": 5 },
          "body": [
            { "tool": "work" },
            { "if": "result.stop == true",
              "then": [ { "set": { "session.go": "false" } } ] }
          ] },
        { "set": { "session.iterations": "result.iterations",
                   "session.converged": "result.converged" } }
    ] });
    let (outcome, session) = run_root(root, &tools).await;
    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(tools.calls().len(), 2);
    assert_eq!(session["iterations"], json!(2));
    assert_eq!(session["converged"], json!(true));
}

#[tokio::test]
async fn test_repeat_while_false_at_entry_runs_zero_passes() {
    let tools = MockTools::none();
    let root = json!({ "sequence": [
        { "repeat": { "while": "session.go == true", "max_iterations": 5 },
          "body": [ { "tool": "work" } ] },
        { "set": { "session.iterations": "result.iterations",
                   "session.converged": "result.converged" } }
    ] });
    let (outcome, session) = run_root(root, &tools).await;
    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(session["iterations"], json!(0));
    assert_eq!(session["converged"], json!(true));
}

#[tokio::test]
async fn test_repeat_while_exhaustion_with_the_condition_still_true() {
    let tools = MockTools::ok(json!({}));
    let root = json!({ "sequence": [
        { "repeat": { "while": "true", "max_iterations": 2 },
          "body": [ { "tool": "work" } ] },
        { "set": { "session.iterations": "result.iterations",
                   "session.converged": "result.converged" } }
    ] });
    let (outcome, session) = run_root(root, &tools).await;
    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(tools.calls().len(), 2);
    assert_eq!(session["iterations"], json!(2));
    assert_eq!(session["converged"], json!(false));
}

#[tokio::test]
async fn test_repeat_while_condition_turning_false_at_the_budget_still_converges() {
    // The gate flips after the second (final permitted) pass: the engine
    // evaluates the condition once more before declaring exhaustion, so
    // this loop converged.
    let tools = MockTools::new(|index, _, _| Ok(json!({ "stop": index == 1 })));
    let root = json!({ "sequence": [
        { "set": { "session.go": "true" } },
        { "repeat": { "while": "session.go == true", "max_iterations": 2 },
          "body": [
            { "tool": "work" },
            { "if": "result.stop == true",
              "then": [ { "set": { "session.go": "false" } } ] }
          ] },
        { "set": { "session.converged": "result.converged" } }
    ] });
    let (outcome, session) = run_root(root, &tools).await;
    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(session["converged"], json!(true));
}

#[tokio::test]
async fn test_repeat_count_runs_exactly_count_passes() {
    let tools = MockTools::ok(json!({}));
    let root = json!({ "sequence": [
        { "repeat": { "count": 4 }, "body": [ { "tool": "capture" } ] },
        { "set": { "session.iterations": "result.iterations",
                   "session.has_converged": "has(result.converged)" } }
    ] });
    let (outcome, session) = run_root(root, &tools).await;
    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(tools.calls().len(), 4);
    assert_eq!(session["iterations"], json!(4));
    // Count loops have no condition, so no `converged` in the summary.
    assert_eq!(session["has_converged"], json!(false));
}

#[tokio::test]
async fn test_repeat_count_zero_runs_no_passes() {
    let tools = MockTools::none();
    let root = json!({ "sequence": [
        { "repeat": { "count": 0 }, "body": [ { "tool": "capture" } ] },
        { "set": { "session.iterations": "result.iterations" } }
    ] });
    let (outcome, session) = run_root(root, &tools).await;
    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(session["iterations"], json!(0));
}

#[tokio::test]
async fn test_repeat_count_from_a_parameter_expression() {
    let tools = MockTools::ok(json!({}));
    let doc = make_doc(json!({
        "version": 1, "name": "t",
        "parameters": { "count": { "type": "integer", "required": true } },
        "root": { "repeat": { "count": { "$expr": "params.count" } },
                  "body": [ { "tool": "capture" } ] }
    }));
    let params = bind_parameters(&doc.parameters, Some(&json!({"count": 3}))).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (outcome, _) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;
    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(tools.calls().len(), 3);
}

#[tokio::test]
async fn test_repeat_count_exceeding_its_max_iterations_guard_fails_at_entry() {
    let tools = MockTools::none();
    let root = json!({ "id": "guarded",
        "repeat": { "count": { "$expr": "2 + 3" }, "max_iterations": 2 },
        "body": [ { "tool": "capture" } ] });
    let (outcome, _) = run_root(root, &tools).await;
    let error = failure(outcome);
    assert_eq!(error.message, "`count` (5) exceeds `max_iterations` (2)");
    assert_eq!(error.instruction_id.as_deref(), Some("guarded"));
    assert!(tools.calls().is_empty(), "no pass may run");
}

#[tokio::test]
async fn test_repeat_bound_expressions_must_yield_usable_integers() {
    let cases = [
        (
            json!({ "repeat": { "until": "false", "max_iterations": { "$expr": "0 - 1" } },
                    "body": [ { "log": { "message": "x" } } ] }),
            "`max_iterations` `0 - 1` must yield a non-negative integer, got -1.0",
        ),
        (
            json!({ "repeat": { "until": "false", "max_iterations": { "$expr": "2.5" } },
                    "body": [ { "log": { "message": "x" } } ] }),
            "`max_iterations` `2.5` must yield a non-negative integer, got 2.5",
        ),
        (
            json!({ "repeat": { "until": "false", "max_iterations": { "$expr": "0" } },
                    "body": [ { "log": { "message": "x" } } ] }),
            "`max_iterations` must be at least 1, got 0",
        ),
        (
            json!({ "repeat": { "count": { "$expr": "'three'" } },
                    "body": [ { "log": { "message": "x" } } ] }),
            "`count` `'three'` must yield a non-negative integer, got \"three\"",
        ),
    ];
    for (root, expected) in cases {
        let tools = MockTools::none();
        let (outcome, _) = run_root(root, &tools).await;
        assert_eq!(failure(outcome).message, expected);
    }
}

#[tokio::test]
async fn test_repeat_body_error_propagates_out_of_the_loop() {
    let tools = MockTools::new(|index, _, _| {
        if index == 1 {
            Err(ToolCallError::Failed("pass 2 broke".to_owned()))
        } else {
            Ok(json!({}))
        }
    });
    let root = json!({ "repeat": { "count": 5 }, "body": [ { "tool": "step" } ] });
    let (outcome, _) = run_root(root, &tools).await;
    assert_eq!(failure(outcome).message, "tool `step` failed: pass 2 broke");
    assert_eq!(tools.calls().len(), 2);
}

// --- once markers ------------------------------------------------------------

#[tokio::test]
async fn test_once_skips_on_reexecution_and_leaves_result_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let doc = doc_with_root(json!({ "sequence": [
        { "tool": "arm", "once": "armed" },
        { "set": { "session.result_v": "result.v" } }
    ] }));
    let tools = MockTools::ok(json!({ "v": 1 }));

    let (outcome, session) = run_in(&dir, &doc, &json!({}), &tools, &MockClock::new()).await;
    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(session["result_v"], json!(1));
    assert_eq!(session["_once"], json!({ "armed": true }));
    assert_eq!(tools.calls().len(), 1);

    // Re-execution (the resume model): the marked instruction is skipped
    // and, having produced nothing, leaves `result` at its session-start
    // null — so the following `set` writes null.
    let (outcome, session) = run_in(&dir, &doc, &json!({}), &tools, &MockClock::new()).await;
    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(session["result_v"], Value::Null);
    assert_eq!(tools.calls().len(), 1, "the armed tool must not run again");
}

#[tokio::test]
async fn test_once_marker_is_not_recorded_when_the_instruction_fails() {
    let dir = tempfile::tempdir().unwrap();
    let doc = doc_with_root(json!({ "tool": "arm", "once": "armed" }));

    let failing = MockTools::new(|_, _, _| Err(ToolCallError::Failed("no".to_owned())));
    let (outcome, session) = run_in(&dir, &doc, &json!({}), &failing, &MockClock::new()).await;
    failure(outcome);
    assert_eq!(session.get("_once"), None);

    // The instruction re-runs on the next invocation and completes.
    let working = MockTools::ok(json!({}));
    let (outcome, session) = run_in(&dir, &doc, &json!({}), &working, &MockClock::new()).await;
    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(session["_once"], json!({ "armed": true }));
    assert_eq!(working.calls().len(), 1);
}

// --- wait --------------------------------------------------------------------

#[tokio::test]
async fn test_wait_duration_sleeps_once() {
    let tools = MockTools::none();
    let clock = MockClock::new();
    let dir = tempfile::tempdir().unwrap();
    let doc = doc_with_root(json!({ "wait": { "duration": "30s" } }));
    let (outcome, _) = run_in(&dir, &doc, &json!({}), &tools, &clock).await;
    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(clock.sleeps(), vec![Duration::from_secs(30)]);
}

#[tokio::test]
async fn test_wait_duration_computed_from_a_duration_parameter_sleeps_its_length() {
    let tools = MockTools::none();
    let clock = MockClock::new();
    let dir = tempfile::tempdir().unwrap();
    let doc = make_doc(json!({
        "version": 1, "name": "test",
        "parameters": { "pause": { "type": "duration", "default": "5m" } },
        "root": { "wait": { "duration": { "$expr": "params.pause" } } }
    }));
    let params = bind_parameters(&doc.parameters, Some(&json!({ "pause": "45s" }))).unwrap();
    let (outcome, _) = run_in(&dir, &doc, &params, &tools, &clock).await;
    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(clock.sleeps(), vec![Duration::from_secs(45)]);
}

#[tokio::test]
async fn test_wait_duration_is_computed_as_the_wait_begins() {
    let tools = MockTools::none();
    let clock = MockClock::new();
    let dir = tempfile::tempdir().unwrap();
    let doc = doc_with_root(json!({ "sequence": [
        { "set": { "session.pause": "'1m'" } },
        { "wait": { "duration": { "$expr": "session.pause" } } },
        { "set": { "session.pause": "'2m'" } },
        { "wait": { "duration": { "$expr": "session.pause" } } }
    ] }));
    let (outcome, _) = run_in(&dir, &doc, &json!({}), &tools, &clock).await;
    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        clock.sleeps(),
        vec![Duration::from_mins(1), Duration::from_mins(2)]
    );
}

/// The failure of a one-wait document whose duration computes as
/// `value` (an expression), raised at the wait before any sleep.
async fn computed_wait_failure(value: &str) -> super::WorkflowError {
    let tools = MockTools::none();
    let clock = MockClock::new();
    let dir = tempfile::tempdir().unwrap();
    let doc = doc_with_root(json!({ "sequence": [
        { "set": { "session.pause": value } },
        { "id": "pause", "wait": { "duration": { "$expr": "session.pause" } } }
    ] }));
    let (outcome, _) = run_in(&dir, &doc, &json!({}), &tools, &clock).await;
    assert_eq!(clock.sleeps(), Vec::<Duration>::new(), "nothing is slept");
    let error = failure(outcome);
    assert_eq!(error.instruction_id.as_deref(), Some("pause"));
    error
}

#[tokio::test]
async fn test_a_computed_wait_duration_that_is_not_a_string_fails_at_the_wait() {
    let error = computed_wait_failure("30").await;
    assert!(
        error
            .message
            .contains("`wait` `duration` `session.pause` must yield a duration string, got 30"),
        "{}",
        error.message
    );
}

#[tokio::test]
async fn test_a_computed_wait_duration_that_is_no_duration_fails_at_the_wait() {
    let error = computed_wait_failure("'soon'").await;
    assert!(
        error.message.contains("`soon` is not a valid duration"),
        "{}",
        error.message
    );
}

#[tokio::test]
async fn test_a_computed_wait_duration_longer_than_a_night_fails_at_the_wait() {
    let error = computed_wait_failure("'25h'").await;
    assert!(
        error
            .message
            .contains("exceeds the maximum document duration"),
        "{}",
        error.message
    );
}

#[tokio::test]
async fn test_a_computed_wait_duration_that_fails_to_evaluate_fails_at_the_wait() {
    let error = computed_wait_failure("null").await;
    assert!(
        error
            .message
            .contains("must yield a duration string, got null"),
        "{}",
        error.message
    );
}

#[tokio::test]
async fn test_wait_until_polls_until_the_condition_turns_true() {
    // The mock clock starts at 2026-07-01T22:00:00Z; the condition turns
    // true one minute later. Six 10 s polls get there.
    let tools = MockTools::none();
    let clock = MockClock::new();
    let dir = tempfile::tempdir().unwrap();
    let doc = doc_with_root(json!({ "wait": {
        "until": "seconds_until('2026-07-01T22:01:00Z') <= 0",
        "poll_interval": "10s",
        "timeout": "5m"
    } }));
    let (outcome, _) = run_in(&dir, &doc, &json!({}), &tools, &clock).await;
    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(clock.sleeps(), vec![Duration::from_secs(10); 6]);
}

#[tokio::test]
async fn test_wait_until_timeout_raises_after_a_final_check() {
    let tools = MockTools::none();
    let clock = MockClock::new();
    let dir = tempfile::tempdir().unwrap();
    let doc = doc_with_root(json!({ "id": "w1", "wait": {
        "until": "false",
        "poll_interval": "40s",
        "timeout": "1m 30s"
    } }));
    let (outcome, _) = run_in(&dir, &doc, &json!({}), &tools, &clock).await;
    let error = failure(outcome);
    assert_eq!(
        error.message,
        "`wait` `until` condition `false` did not become true within 1m 30s"
    );
    assert_eq!(error.instruction_id.as_deref(), Some("w1"));
    // The last sleep is clamped to the remaining budget, so the condition
    // gets a final evaluation exactly at the timeout.
    assert_eq!(
        clock.sleeps(),
        vec![
            Duration::from_secs(40),
            Duration::from_secs(40),
            Duration::from_secs(10)
        ]
    );
}

/// A clock whose wall time leaps an hour forward across every sleep — the
/// NTP-step scenario a wall-clock-based timeout would misread.
struct SteppingClock {
    now: Mutex<Timestamp>,
    sleeps: Mutex<Vec<Duration>>,
}

impl SteppingClock {
    fn new() -> Self {
        Self {
            now: Mutex::new(crate::test_time::utc(2026, 7, 1, 22, 0, 0)),
            sleeps: Mutex::new(Vec::new()),
        }
    }
}

impl Clock for SteppingClock {
    fn now(&self) -> Timestamp {
        *self.now.lock().unwrap()
    }

    async fn sleep(&self, duration: Duration) {
        let step = SignedDuration::try_from(duration).unwrap() + SignedDuration::from_hours(1);
        {
            let mut now = self.now.lock().unwrap();
            *now += step;
        }
        self.sleeps.lock().unwrap().push(duration);
    }

    fn monotonic(&self) -> Duration {
        // The wall clock steps; the monotonic reading, by contract,
        // advances only by the time actually slept.
        self.sleeps.lock().unwrap().iter().sum()
    }
}

#[tokio::test]
async fn test_wait_until_timeout_is_immune_to_wall_clock_steps() {
    // The timeout budget is accumulated sleep time, not wall-clock
    // differences — an NTP step (here +1 h per sleep) must neither fire
    // the timeout early nor extend the wait.
    let tools = MockTools::none();
    let clock = SteppingClock::new();
    let dir = tempfile::tempdir().unwrap();
    let doc = doc_with_root(json!({ "wait": {
        "until": "false",
        "poll_interval": "10s",
        "timeout": "30s"
    } }));
    let (outcome, _) = run_in(&dir, &doc, &json!({}), &tools, &clock).await;

    assert_eq!(
        failure(outcome).message,
        "`wait` `until` condition `false` did not become true within 30s"
    );
    // The full poll schedule ran despite `now()` racing three hours ahead.
    assert_eq!(
        clock.sleeps.lock().unwrap().clone(),
        vec![Duration::from_secs(10); 3]
    );
}

// --- wait: until_event ------------------------------------------------------

/// An intake pre-loaded with `events` (name, payload) — models events that
/// arrived (and were buffered) while earlier instructions ran.
fn buffered_events(events: &[(&str, Value)]) -> EventIntake {
    let (tx, rx) = tokio::sync::mpsc::channel(events.len().max(1));
    for (event, payload) in events {
        tx.try_send(EngineEvent {
            event: (*event).to_owned(),
            payload: payload.clone(),
        })
        .unwrap();
    }
    // The sender drops here: the stream ends after the buffered events,
    // exactly like an rp that emitted these and then went quiet.
    EventIntake::new(rx)
}

#[tokio::test]
async fn test_wait_until_event_is_satisfied_by_a_buffered_event() {
    // The intake runs from before the first instruction, so an event that
    // arrived during an earlier instruction still satisfies the wait — no
    // sleeping needed.
    let tools = MockTools::none();
    let clock = MockClock::new();
    let root = json!({ "wait": { "until_event": "guide_settled", "timeout": "5m" } });
    let events = buffered_events(&[("guide_settled", json!({ "rms": 0.4 }))]);
    let outcome = run_with_events(root, &tools, &clock, events).await;
    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(clock.sleeps(), Vec::<Duration>::new());
}

#[tokio::test]
async fn test_wait_until_event_drains_past_non_matching_events() {
    let tools = MockTools::none();
    let clock = MockClock::new();
    let root = json!({ "wait": { "until_event": "guide_settled", "timeout": "5m" } });
    let events = buffered_events(&[
        ("exposure_complete", json!({ "document_id": "doc-1" })),
        ("filter_switch", json!({ "filter_name": "Ha" })),
        ("guide_settled", Value::Null),
    ]);
    let outcome = run_with_events(root, &tools, &clock, events).await;
    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(clock.sleeps(), Vec::<Duration>::new());
}

#[tokio::test]
async fn test_wait_until_event_times_out_when_the_event_never_arrives() {
    // A closed, empty intake: the select's event arm pends forever, so
    // the full remaining budget is slept away and expiry raises.
    let tools = MockTools::none();
    let clock = MockClock::new();
    let root = json!({ "id": "settle",
                       "wait": { "until_event": "guide_settled", "timeout": "5m" } });
    let outcome = run_with_events(root, &tools, &clock, EventIntake::disconnected()).await;
    let error = failure(outcome);
    assert_eq!(
        error.message,
        "`wait` `until_event` `guide_settled` did not arrive within 5m"
    );
    assert_eq!(error.instruction_id.as_deref(), Some("settle"));
    assert_eq!(clock.sleeps(), vec![Duration::from_mins(5)]);
}

#[tokio::test]
async fn test_wait_until_event_times_out_past_non_matching_events() {
    // Non-matching buffered events are consumed but must not satisfy —
    // or extend — the wait.
    let tools = MockTools::none();
    let clock = MockClock::new();
    let root = json!({ "wait": { "until_event": "guide_settled", "timeout": "1m" } });
    let events = buffered_events(&[("exposure_complete", Value::Null)]);
    let outcome = run_with_events(root, &tools, &clock, events).await;
    assert_eq!(
        failure(outcome).message,
        "`wait` `until_event` `guide_settled` did not arrive within 1m"
    );
    assert_eq!(clock.sleeps(), vec![Duration::from_mins(1)]);
}

// --- fail, if, log -------------------------------------------------------------

#[tokio::test]
async fn test_fail_raises_with_the_evaluated_message() {
    let tools = MockTools::none();
    let root = json!({ "id": "give-up", "fail": { "message": "'exposure never converged'" } });
    let (outcome, _) = run_root(root, &tools).await;
    let error = failure(outcome);
    assert_eq!(error.message, "exposure never converged");
    assert_eq!(error.instruction_id.as_deref(), Some("give-up"));
    assert_eq!(error.tool, None);
}

#[tokio::test]
async fn test_fail_renders_a_non_string_message_as_json() {
    let tools = MockTools::none();
    let root = json!({ "fail": { "message": "1 + 1" } });
    let (outcome, _) = run_root(root, &tools).await;
    assert_eq!(failure(outcome).message, "2.0");
}

#[tokio::test]
async fn test_if_takes_the_else_branch_and_tolerates_a_missing_else() {
    let tools = MockTools::none();
    let root = json!({ "sequence": [
        { "if": "1 > 2",
          "then": [ { "set": { "session.then": "true" } } ],
          "else": [ { "set": { "session.else": "true" } } ] },
        { "if": "1 > 2",
          "then": [ { "set": { "session.skipped": "true" } } ] }
    ] });
    let (outcome, session) = run_root(root, &tools).await;
    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(session.get("then"), None);
    assert_eq!(session["else"], json!(true));
    assert_eq!(session.get("skipped"), None);
}

#[tokio::test]
async fn test_if_condition_must_be_a_boolean() {
    let tools = MockTools::none();
    let root = json!({ "if": "1 + 1", "then": [ { "log": { "message": "x" } } ] });
    let (outcome, _) = run_root(root, &tools).await;
    assert_eq!(
        failure(outcome).message,
        "`if` condition `1 + 1` must yield a boolean, got 2.0"
    );
}

#[tokio::test]
async fn test_log_value_evaluation_errors_are_workflow_errors() {
    let tools = MockTools::none();
    let root = json!({ "log": { "message": "m", "values": { "v": "session.x + 1" } } });
    let (outcome, _) = run_root(root, &tools).await;
    let error = failure(outcome);
    assert!(
        error
            .message
            .starts_with("`log` value `v` `session.x + 1` failed:"),
        "{}",
        error.message
    );
}

#[tokio::test]
async fn test_log_renders_values_and_continues() {
    let tools = MockTools::none();
    let root = json!({ "sequence": [
        { "log": { "level": "info", "message": "hello", "values": { "n": "1 + 1" } } },
        { "set": { "session.after": "true" } }
    ] });
    let (outcome, session) = run_root(root, &tools).await;
    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(session["after"], json!(true));
}

// --- the pause paths (safety, rp outage) ---------------------------------------

/// A pause skips `catch` *and* `finally`: the run is not over, and a
/// `finally` that warmed the camera on every cloud would thermal-cycle
/// the sensor (design § Safety Behavior).
#[tokio::test]
async fn test_a_safety_pause_skips_catch_and_finally_and_unwinds() {
    let tools = MockTools::new(|_, tool, _| match tool {
        "a" => Ok(json!({})),
        "b" => Err(ToolCallError::SafetyStopped("cancelled: safety".to_owned())),
        other => panic!("`{other}` must not be called after the pause"),
    });
    let root = json!({ "sequence": [
        { "try": [ { "tool": "a" }, { "tool": "b" }, { "tool": "never_reached" } ],
          "catch": [ { "tool": "catch_never_runs" } ],
          "finally": [ { "tool": "finally_never_runs" } ] },
        { "tool": "after_try_never_runs" }
    ] });
    let (outcome, _) = run_root(root, &tools).await;

    assert_eq!(
        outcome,
        RunOutcome::Paused(PauseReason::Safety("cancelled: safety".to_owned()))
    );
    assert_eq!(tools.call_names(), vec!["a", "b"]);
}

/// A pause inside `catch` skips `finally` as one in the body does: the
/// run is paused, not over, and its `finally` must not warm the camera.
#[tokio::test]
async fn test_a_pause_inside_catch_skips_finally() {
    let tools = MockTools::new(|_, tool, _| match tool {
        "b" => Err(ToolCallError::Failed("lens cap on".to_owned())),
        "recover" => Err(ToolCallError::SafetyStopped("cancelled: safety".to_owned())),
        other => panic!("`{other}` must not be called after the pause"),
    });
    let root = json!({ "try": [ { "tool": "b" } ],
                       "catch": [ { "tool": "recover" } ],
                       "finally": [ { "tool": "start_warmup" } ] });
    let (outcome, _) = run_root(root, &tools).await;

    assert_eq!(
        outcome,
        RunOutcome::Paused(PauseReason::Safety("cancelled: safety".to_owned()))
    );
    assert_eq!(tools.call_names(), vec!["b", "recover"]);
}

/// An rp outage in a poll trigger's tool call pauses the run too — a
/// flaky poll is skipped, an absent rp is not.
#[tokio::test]
async fn test_an_rp_outage_during_a_poll_pauses_the_run() {
    let tools = MockTools::new(|_, tool, _| match tool {
        "probe" => Err(ToolCallError::Unavailable("connection refused".to_owned())),
        _ => Ok(json!({})),
    });
    let clock = MockClock::new();
    let dir = tempfile::tempdir().unwrap();
    let doc = make_doc(json!({
        "version": 1, "name": "poll",
        "root": { "sequence": [
            { "tool": "a" }, { "wait": { "duration": "2s" } }, { "tool": "never" }
        ] },
        "triggers": [ { "id": "p", "on": { "poll": { "tool": "probe", "interval": "1s" } },
                        "do": [ { "tool": "never" } ] } ]
    }));
    let (outcome, _) = run_in(&dir, &doc, &json!({}), &tools, &clock).await;
    assert_eq!(
        outcome,
        RunOutcome::Paused(PauseReason::RpOutage("connection refused".to_owned()))
    );
    assert_eq!(tools.call_names(), vec!["a", "probe"]);
}

/// A pause inside an error-path `finally` supersedes the workflow error:
/// the run is paused, and the body re-runs on resume.
#[tokio::test]
async fn test_a_pause_inside_an_error_finally_supersedes_the_error() {
    let tools = MockTools::new(|_, tool, _| match tool {
        "b" => Err(ToolCallError::Failed("lens cap on".to_owned())),
        "cleanup" => Err(ToolCallError::Unavailable("connection reset".to_owned())),
        _ => Ok(json!({})),
    });
    let root = json!({ "try": [ { "tool": "b" } ],
                       "finally": [ { "tool": "cleanup" } ] });
    let (outcome, _) = run_root(root, &tools).await;
    assert_eq!(
        outcome,
        RunOutcome::Paused(PauseReason::RpOutage("connection reset".to_owned()))
    );
    assert_eq!(tools.call_names(), vec!["b", "cleanup"]);
}

#[tokio::test]
async fn test_blackboard_reflects_every_completed_set_at_a_pause() {
    let dir = tempfile::tempdir().unwrap();
    let tools = MockTools::new(|_, tool, _| match tool {
        "boom" => Err(ToolCallError::SafetyStopped("unsafe".to_owned())),
        _ => Ok(json!({})),
    });
    let doc = doc_with_root(json!({ "sequence": [
        { "set": { "session.progress": "7" } },
        { "tool": "boom" }
    ] }));
    let (outcome, _) = run_in(&dir, &doc, &json!({}), &tools, &MockClock::new()).await;
    assert_eq!(
        outcome,
        RunOutcome::Paused(PauseReason::Safety("unsafe".to_owned()))
    );

    let on_disk: Value =
        serde_json::from_slice(&std::fs::read(dir.path().join("session.json")).unwrap()).unwrap();
    assert_eq!(on_disk["progress"], json!(7.0));
}

// --- rp's notice of its unsafe transition (on_unsafe) ----------------------------

/// A clock whose sleeps never end: a `wait` ends only when something
/// cuts it short.
struct FrozenClock;

impl Clock for FrozenClock {
    fn now(&self) -> Timestamp {
        crate::test_time::utc(2026, 7, 1, 22, 0, 0)
    }

    async fn sleep(&self, _duration: Duration) {
        std::future::pending::<()>().await;
    }

    fn monotonic(&self) -> Duration {
        Duration::ZERO
    }
}

/// Tools whose count of unsafe transitions starts at `seen` and grows
/// when `on` is called, or when [`LeaseNotice::tell`] is: the run's
/// lease refused as ended at the transition.
struct LeaseNotice<'a> {
    tools: &'a MockTools,
    on: &'static str,
    seen: std::sync::Arc<tokio::sync::watch::Sender<u64>>,
}

impl<'a> LeaseNotice<'a> {
    fn new(tools: &'a MockTools, on: &'static str, seen: u64) -> Self {
        Self {
            tools,
            on,
            seen: std::sync::Arc::new(tokio::sync::watch::Sender::new(seen)),
        }
    }

    /// Tell of one more transition, from wherever the lease met it.
    fn tell(seen: &tokio::sync::watch::Sender<u64>) {
        seen.send_modify(|n| *n += 1);
    }
}

impl ToolClient for LeaseNotice<'_> {
    fn unsafe_transitions(&self) -> Option<tokio::sync::watch::Receiver<u64>> {
        Some(self.seen.subscribe())
    }

    async fn call(&self, tool: &str, args: Map<String, Value>) -> Result<Value, ToolCallError> {
        if tool == self.on {
            Self::tell(&self.seen);
        }
        self.tools.call(tool, args).await
    }
}

/// A [`FrozenClock`] whose sleep tells of one more transition as the run
/// enters it: the lease's refusal meets the run while it waits, never
/// before the run subscribed to its notice.
struct NoticeInTheWait(std::sync::Arc<tokio::sync::watch::Sender<u64>>);

impl Clock for NoticeInTheWait {
    fn now(&self) -> Timestamp {
        FrozenClock.now()
    }

    async fn sleep(&self, duration: Duration) {
        LeaseNotice::tell(&self.0);
        FrozenClock.sleep(duration).await;
    }

    fn monotonic(&self) -> Duration {
        FrozenClock.monotonic()
    }
}

/// Run `doc` with the given tools, clock, intake and stop token against a
/// fresh blackboard, bounded so a run that should have been cut short
/// fails instead of hanging.
async fn run_bounded<T: ToolClient + Sync>(
    doc: &Document,
    tools: &T,
    clock: &(impl Clock + Sync),
    events: EventIntake,
    stop: &CancellationToken,
) -> RunOutcome {
    let dir = tempfile::tempdir().unwrap();
    let mut blackboard = Blackboard::load(dir.path().join("session.json"))
        .await
        .unwrap();
    tokio::time::timeout(
        Duration::from_secs(5),
        run_with_stop(doc, &json!({}), &mut blackboard, tools, clock, events, stop),
    )
    .await
    .expect("the run was not cut short")
}

fn unsafe_reading() -> EngineEvent {
    ev(
        "safety_changed",
        json!({ "monitor": "weather", "new_state": "unsafe" }),
    )
}

/// A run whose frames need the sky (`on_unsafe` left at `pause`) and that
/// makes no call during a spell is still told of it: `rp`'s
/// `safety_changed` event cuts its `wait` short and pauses it.
#[tokio::test]
async fn test_a_pause_run_in_a_wait_pauses_at_rps_notice_of_its_unsafe_transition() {
    let (tx, events) = live_events();
    let tools = MockTools::new(move |_, tool, _| {
        if tool == "a" {
            // rp turns unsafe once the run is in its wait.
            let tx = tx.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(20)).await;
                tx.send(unsafe_reading()).await.unwrap();
            });
        }
        Ok(json!({}))
    });
    let doc = doc_with_root(json!({ "sequence": [
        { "tool": "a" }, { "wait": { "duration": "1h" } }, { "tool": "never" }
    ] }));

    let outcome = run_bounded(
        &doc,
        &tools,
        &FrozenClock,
        events,
        &CancellationToken::new(),
    )
    .await;

    assert_eq!(
        outcome,
        RunOutcome::Paused(PauseReason::Safety(
            "rp's unsafe transition (weather reads unsafe)".to_owned()
        ))
    );
    assert_eq!(tools.call_names(), vec!["a"]);
}

/// The pass's events are subscribed before its read of safe conditions,
/// so `rp`'s notice of a transition after the read can arrive before the
/// first instruction: a run that opens with a `wait` pauses at the
/// wait's start, rather than waiting the spell out.
#[tokio::test]
async fn test_rps_notice_before_the_first_instruction_pauses_a_pause_run() {
    let (tx, events) = live_events();
    tx.try_send(unsafe_reading()).unwrap();
    let tools = MockTools::ok(json!({}));
    let doc = doc_with_root(json!({ "sequence": [
        { "wait": { "duration": "1h" } }, { "tool": "never" }
    ] }));

    let outcome = run_bounded(
        &doc,
        &tools,
        &FrozenClock,
        events,
        &CancellationToken::new(),
    )
    .await;

    assert_eq!(
        outcome,
        RunOutcome::Paused(PauseReason::Safety(
            "rp's unsafe transition (weather reads unsafe)".to_owned()
        ))
    );
    assert_eq!(tools.call_names(), Vec::<String>::new());
}

/// A run of darks, bias and panel flats (`on_unsafe: continue`) carries
/// on through the spell `rp` tells it of.
#[tokio::test]
async fn test_a_continue_run_carries_on_through_the_unsafe_transition() {
    let (tx, events) = live_events();
    tx.try_send(unsafe_reading()).unwrap();
    let tools = MockTools::ok(json!({}));
    let doc = make_doc(json!({
        "version": 1, "name": "darks", "on_unsafe": "continue",
        "root": { "sequence": [
            { "tool": "a" }, { "wait": { "duration": "1m" } }, { "tool": "after" }
        ] }
    }));

    let outcome = run_bounded(
        &doc,
        &tools,
        &MockClock::new(),
        events,
        &CancellationToken::new(),
    )
    .await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(tools.call_names(), vec!["a", "after"]);
}

/// Only a reading of `unsafe` is the transition: `safety_changed` to
/// `safe` pauses nothing.
#[tokio::test]
async fn test_a_safe_reading_pauses_nothing() {
    let (tx, events) = live_events();
    tx.try_send(ev(
        "safety_changed",
        json!({ "monitor": "weather", "new_state": "safe" }),
    ))
    .unwrap();
    let tools = MockTools::ok(json!({}));
    let doc = doc_with_root(json!({ "sequence": [ { "tool": "a" }, { "tool": "b" } ] }));

    let outcome = run_bounded(
        &doc,
        &tools,
        &MockClock::new(),
        events,
        &CancellationToken::new(),
    )
    .await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(tools.call_names(), vec!["a", "b"]);
}

/// A run that missed the event still learns of the transition from its
/// lease, refused as ended at it, and pauses at its next safe point.
#[tokio::test]
async fn test_the_runs_lease_ended_at_the_unsafe_transition_pauses_a_pause_run() {
    let mock = MockTools::ok(json!({}));
    let tools = LeaseNotice::new(&mock, "a", 0);
    let doc = doc_with_root(json!({ "sequence": [ { "tool": "a" }, { "tool": "never" } ] }));

    let outcome = run_bounded(
        &doc,
        &tools,
        &MockClock::new(),
        EventIntake::disconnected(),
        &CancellationToken::new(),
    )
    .await;

    assert_eq!(
        outcome,
        RunOutcome::Paused(PauseReason::Safety(
            "rp's unsafe transition (the run's train lease ended at it)".to_owned()
        ))
    );
    assert_eq!(mock.call_names(), vec!["a"]);
}

/// The lease's notice cuts a `wait` short too: the night's renewal, or
/// the run's own, meets the refusal while the run waits.
#[tokio::test]
async fn test_the_leases_notice_cuts_a_pause_runs_wait_short() {
    let mock = MockTools::ok(json!({}));
    let tools = LeaseNotice::new(&mock, "never_called", 0);
    let clock = NoticeInTheWait(std::sync::Arc::clone(&tools.seen));
    let doc = doc_with_root(json!({ "sequence": [
        { "tool": "a" }, { "wait": { "duration": "1h" } }, { "tool": "never" }
    ] }));

    let outcome = run_bounded(
        &doc,
        &tools,
        &clock,
        EventIntake::disconnected(),
        &CancellationToken::new(),
    )
    .await;

    assert_eq!(
        outcome,
        RunOutcome::Paused(PauseReason::Safety(
            "rp's unsafe transition (the run's train lease ended at it)".to_owned()
        ))
    );
    assert_eq!(mock.call_names(), vec!["a"]);
}

/// The lease's notice leaves a `continue` run running.
#[tokio::test]
async fn test_the_runs_lease_ended_at_the_unsafe_transition_leaves_a_continue_run_running() {
    let mock = MockTools::ok(json!({}));
    let tools = LeaseNotice::new(&mock, "a", 0);
    let doc = make_doc(json!({
        "version": 1, "name": "darks", "on_unsafe": "continue",
        "root": { "sequence": [ { "tool": "a" }, { "tool": "b" } ] }
    }));

    let outcome = run_bounded(
        &doc,
        &tools,
        &MockClock::new(),
        EventIntake::disconnected(),
        &CancellationToken::new(),
    )
    .await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(mock.call_names(), vec!["a", "b"]);
}

/// Transitions told of before the pass began are not a notice: the
/// resume that follows one starts with the count it left.
#[tokio::test]
async fn test_unsafe_transitions_told_of_before_the_pass_pause_nothing() {
    let mock = MockTools::ok(json!({}));
    let tools = LeaseNotice::new(&mock, "never_called", 3);
    let doc = doc_with_root(json!({ "sequence": [ { "tool": "a" }, { "tool": "b" } ] }));

    let outcome = run_bounded(
        &doc,
        &tools,
        &MockClock::new(),
        EventIntake::disconnected(),
        &CancellationToken::new(),
    )
    .await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(mock.call_names(), vec!["a", "b"]);
}

/// A stopped run's `finally` blocks run to their end: `rp`'s notice of a
/// transition does not cut them short.
#[tokio::test]
async fn test_a_notice_does_not_cut_a_stopped_runs_finally_short() {
    let (tx, events) = live_events();
    tx.try_send(unsafe_reading()).unwrap();
    let tools = MockTools::ok(json!({}));
    let doc = doc_with_root(json!({ "try": [ { "tool": "a" } ],
                                    "finally": [ { "tool": "warm" }, { "tool": "park" } ] }));
    let stop = CancellationToken::new();
    stop.cancel();

    let outcome = run_bounded(&doc, &tools, &MockClock::new(), events, &stop).await;

    assert_eq!(outcome, RunOutcome::Stopped);
    assert_eq!(tools.call_names(), vec!["a", "warm", "park"]);
}

// --- the stop token ---------------------------------------------------------------

async fn run_stoppable(root: Value, tools: &MockTools, stop: &CancellationToken) -> RunOutcome {
    let dir = tempfile::tempdir().unwrap();
    let doc = doc_with_root(root);
    let mut blackboard = Blackboard::load(dir.path().join("session.json"))
        .await
        .unwrap();
    run_with_stop(
        &doc,
        &json!({}),
        &mut blackboard,
        tools,
        &MockClock::new(),
        EventIntake::disconnected(),
        stop,
    )
    .await
}

/// A stop lands at the next safe point: the in-flight call completes,
/// `catch` is skipped, `finally` runs to its end — the stop it is
/// unwinding for does not cut the block short — and the run ends
/// `Stopped`.
#[tokio::test]
async fn test_a_stop_lands_at_the_next_safe_point_and_runs_finally_to_the_end() {
    let stop = CancellationToken::new();
    let stop_from_tool = stop.clone();
    let tools = MockTools::new(move |_, tool, _| {
        if tool == "b" {
            // Requested mid-call: the call itself still completes.
            stop_from_tool.cancel();
        }
        Ok(json!({}))
    });
    let root = json!({ "sequence": [
        { "try": [ { "tool": "a" }, { "tool": "b" }, { "tool": "never_reached" } ],
          "catch": [ { "tool": "catch_never_runs" } ],
          "finally": [ { "tool": "cleanup_1" }, { "tool": "cleanup_2" } ] },
        { "tool": "after_try_never_runs" }
    ] });
    let outcome = run_stoppable(root, &tools, &stop).await;
    assert_eq!(outcome, RunOutcome::Stopped);
    assert_eq!(tools.call_names(), vec!["a", "b", "cleanup_1", "cleanup_2"]);
}

/// A stop requested before the run starts ends it at the first safe
/// point — after the first instruction, never before it.
#[tokio::test]
async fn test_a_stop_already_requested_ends_the_run_after_one_instruction() {
    let stop = CancellationToken::new();
    stop.cancel();
    let tools = MockTools::ok(json!({}));
    let root = json!({ "sequence": [ { "tool": "a" }, { "tool": "b" } ] });
    let outcome = run_stoppable(root, &tools, &stop).await;
    assert_eq!(outcome, RunOutcome::Stopped);
    assert_eq!(tools.call_names(), vec!["a"]);
}

/// A pause inside a stopped run's `finally` ends the block, not the
/// stop: a stopped run must never resume.
#[tokio::test]
async fn test_a_pause_inside_a_stopped_runs_finally_does_not_turn_it_into_a_pause() {
    let stop = CancellationToken::new();
    let stop_from_tool = stop.clone();
    let tools = MockTools::new(move |_, tool, _| match tool {
        "b" => {
            stop_from_tool.cancel();
            Ok(json!({}))
        }
        "cleanup_1" => Err(ToolCallError::SafetyStopped("cancelled: safety".to_owned())),
        _ => Ok(json!({})),
    });
    let root = json!({ "try": [ { "tool": "b" } ],
                       "finally": [ { "tool": "cleanup_1" }, { "tool": "cleanup_2" } ] });
    let outcome = run_stoppable(root, &tools, &stop).await;
    assert_eq!(outcome, RunOutcome::Stopped);
    assert_eq!(tools.call_names(), vec!["b", "cleanup_1"]);
}

/// A stop ends a `wait` early — the segment select wakes on the token
/// and the next safe point ends the run.
#[tokio::test]
async fn test_a_stop_ends_a_wait_early() {
    let stop = CancellationToken::new();
    let stop_from_tool = stop.clone();
    let tools = MockTools::new(move |_, tool, _| {
        if tool == "a" {
            stop_from_tool.cancel();
        }
        Ok(json!({}))
    });
    // The mock clock's sleeps are instant, so what this pins is the
    // ordering: nothing after the wait runs.
    let root = json!({ "sequence": [
        { "tool": "a" }, { "wait": { "duration": "1h" } }, { "tool": "after_wait_never_runs" }
    ] });
    let outcome = run_stoppable(root, &tools, &stop).await;
    assert_eq!(outcome, RunOutcome::Stopped);
    assert_eq!(tools.call_names(), vec!["a"]);
}

// --- triggers: the safe-point pump ------------------------------------------

/// A live event channel: the sender side is handed to tool responders so a
/// tool call can emit an event mid-run (modelling `rp` emitting on the SSE
/// stream while an instruction is in flight).
fn live_events() -> (tokio::sync::mpsc::Sender<EngineEvent>, EventIntake) {
    let (tx, rx) = tokio::sync::mpsc::channel(16);
    (tx, EventIntake::new(rx))
}

fn ev(event: &str, payload: Value) -> EngineEvent {
    EngineEvent {
        event: event.to_owned(),
        payload,
    }
}

/// Run a full document (triggers included) against a fresh blackboard and
/// the given intake; returns the outcome and the final session value.
async fn run_doc_with_events(
    doc: &Document,
    tools: &MockTools,
    clock: &(impl Clock + Sync),
    events: EventIntake,
) -> (RunOutcome, Value) {
    let dir = tempfile::tempdir().unwrap();
    let mut blackboard = Blackboard::load(dir.path().join("session.json"))
        .await
        .unwrap();
    let outcome = run(doc, &json!({}), &mut blackboard, tools, clock, events).await;
    let session = blackboard.value().clone();
    (outcome, session)
}

#[tokio::test]
async fn test_event_trigger_action_runs_at_the_next_safe_point_not_mid_instruction() {
    let (tx, events) = live_events();
    // The event is emitted while `a` is in flight; the trigger action must
    // run after `a` completes and before `b` starts.
    let tools = MockTools::new(move |_, tool, _| {
        if tool == "a" {
            tx.try_send(ev("hfr_degraded", json!({}))).unwrap();
        }
        Ok(json!({}))
    });
    let doc = make_doc(json!({
        "version": 1, "name": "t",
        "triggers": [ { "id": "correct", "on": { "event": "hfr_degraded" },
                        "do": [ { "tool": "refocus" } ] } ],
        "root": { "sequence": [ { "tool": "a" }, { "tool": "b" } ] }
    }));
    let (outcome, _) = run_doc_with_events(&doc, &tools, &MockClock::new(), events).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(tools.call_names(), vec!["a", "refocus", "b"]);
}

#[tokio::test]
async fn test_queued_trigger_actions_run_in_document_order() {
    let (tx, events) = live_events();
    let tools = MockTools::new(move |_, tool, _| {
        if tool == "a" {
            tx.try_send(ev("e", json!({}))).unwrap();
        }
        Ok(json!({}))
    });
    let doc = make_doc(json!({
        "version": 1, "name": "t",
        "triggers": [
            { "id": "t1", "on": { "event": "e" }, "do": [ { "tool": "first" } ] },
            { "id": "t2", "on": { "event": "e" }, "do": [ { "tool": "second" } ] }
        ],
        "root": { "sequence": [ { "tool": "a" }, { "tool": "b" } ] }
    }));
    let (outcome, _) = run_doc_with_events(&doc, &tools, &MockClock::new(), events).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(tools.call_names(), vec!["a", "first", "second", "b"]);
}

#[tokio::test]
async fn test_a_queued_trigger_does_not_queue_again() {
    let (tx, events) = live_events();
    // Two occurrences drain in the same batch; the trigger queues once.
    let tools = MockTools::new(move |_, tool, _| {
        if tool == "a" {
            tx.try_send(ev("e", json!({}))).unwrap();
            tx.try_send(ev("e", json!({}))).unwrap();
        }
        Ok(json!({}))
    });
    let doc = make_doc(json!({
        "version": 1, "name": "t",
        "triggers": [ { "id": "t", "on": { "event": "e" }, "do": [ { "tool": "act" } ] } ],
        "root": { "sequence": [ { "tool": "a" }, { "tool": "b" } ] }
    }));
    let (outcome, _) = run_doc_with_events(&doc, &tools, &MockClock::new(), events).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(tools.call_names(), vec!["a", "act", "b"]);
}

#[tokio::test]
async fn test_when_gate_filters_on_the_event_payload() {
    let (tx, events) = live_events();
    let tools = MockTools::new(move |_, tool, _| {
        match tool {
            "a" => tx
                .try_send(ev("exposure_complete", json!({ "hfr": 2.0 })))
                .unwrap(),
            "b" => tx
                .try_send(ev("exposure_complete", json!({ "hfr": 4.0 })))
                .unwrap(),
            _ => {}
        }
        Ok(json!({}))
    });
    let doc = make_doc(json!({
        "version": 1, "name": "t",
        "triggers": [ { "id": "refocus-on-degradation",
                        "on": { "event": "exposure_complete" },
                        "when": "event.hfr > 3.0",
                        "do": [ { "tool": "refocus" } ] } ],
        "root": { "sequence": [ { "tool": "a" }, { "tool": "b" }, { "tool": "c" } ] }
    }));
    let (outcome, _) = run_doc_with_events(&doc, &tools, &MockClock::new(), events).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(tools.call_names(), vec!["a", "b", "refocus", "c"]);
}

#[tokio::test]
async fn test_while_gate_is_evaluated_at_fire_time() {
    let (tx, events) = live_events();
    let tools = MockTools::new(move |_, tool, _| {
        if tool == "a" {
            tx.try_send(ev("e", json!({}))).unwrap();
        }
        Ok(json!({}))
    });
    // Both triggers queue from the same event; t1's action flips the flag
    // t2's `while` reads, so t2's queued firing is dropped at fire time.
    let doc = make_doc(json!({
        "version": 1, "name": "t",
        "triggers": [
            { "id": "t1", "on": { "event": "e" },
              "do": [ { "set": { "session.stop": "true" } } ] },
            { "id": "t2", "on": { "event": "e" }, "while": "session.stop != true",
              "do": [ { "tool": "never" } ] }
        ],
        "root": { "sequence": [ { "tool": "a" }, { "tool": "b" } ] }
    }));
    let (outcome, session) = run_doc_with_events(&doc, &tools, &MockClock::new(), events).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(tools.call_names(), vec!["a", "b"]);
    assert_eq!(session["stop"], json!(true));
    // t1 fired (bookkeeping recorded); t2's dropped firing did not.
    assert!(session["_triggers"]["t1"]["last_fired"].is_string());
    assert_eq!(session["_triggers"].get("t2"), None);
}

#[tokio::test]
async fn test_once_trigger_fires_at_most_once_per_session_including_resume() {
    let doc = make_doc(json!({
        "version": 1, "name": "t",
        "triggers": [ { "id": "t", "on": { "event": "e" }, "once": true,
                        "do": [ { "tool": "act" } ] } ],
        "root": { "sequence": [ { "tool": "a" }, { "tool": "b" } ] }
    }));
    let dir = tempfile::tempdir().unwrap();

    // First run: fires once; the second occurrence (after `b`) is gated.
    let (tx, events) = live_events();
    let tools = MockTools::new(move |_, tool, _| {
        if tool == "a" || tool == "b" {
            tx.try_send(ev("e", json!({}))).unwrap();
        }
        Ok(json!({}))
    });
    let mut blackboard = Blackboard::load(dir.path().join("session.json"))
        .await
        .unwrap();
    let outcome = run(
        &doc,
        &json!({}),
        &mut blackboard,
        &tools,
        &MockClock::new(),
        events,
    )
    .await;
    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(tools.call_names(), vec!["a", "act", "b"]);
    assert_eq!(
        blackboard.value()["_triggers"]["t"]["fired_once"],
        json!(true)
    );

    // Resume (same blackboard file): `once` is per session, so a fresh
    // occurrence must not fire it again.
    let (tx2, events2) = live_events();
    let tools2 = MockTools::new(move |_, tool, _| {
        if tool == "a" {
            tx2.try_send(ev("e", json!({}))).unwrap();
        }
        Ok(json!({}))
    });
    let mut reloaded = Blackboard::load(dir.path().join("session.json"))
        .await
        .unwrap();
    let outcome = run(
        &doc,
        &json!({}),
        &mut reloaded,
        &tools2,
        &MockClock::new(),
        events2,
    )
    .await;
    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(tools2.call_names(), vec!["a", "b"]);
}

#[tokio::test]
async fn test_cooldown_gates_by_wall_clock_and_reopens() {
    let (tx, events) = live_events();
    let tools = MockTools::new(move |_, tool, _| {
        if matches!(tool, "a" | "b" | "c") {
            tx.try_send(ev("e", json!({}))).unwrap();
        }
        Ok(json!({}))
    });
    // `a` fires the trigger; `b`'s occurrence lands inside the 10m
    // cooldown (no time has passed); the 15m wait reopens it for `c`'s.
    let doc = make_doc(json!({
        "version": 1, "name": "t",
        "triggers": [ { "id": "t", "on": { "event": "e" }, "cooldown": "10m",
                        "do": [ { "tool": "act" } ] } ],
        "root": { "sequence": [
            { "tool": "a" },
            { "tool": "b" },
            { "wait": { "duration": "15m" } },
            { "tool": "c" },
            { "tool": "d" }
        ] }
    }));
    let (outcome, _) = run_doc_with_events(&doc, &tools, &MockClock::new(), events).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(tools.call_names(), vec!["a", "act", "b", "c", "act", "d"]);
}

#[tokio::test]
async fn test_uncaught_trigger_action_error_fails_the_session_naming_the_trigger() {
    let (tx, events) = live_events();
    let tools = MockTools::new(move |_, tool, _| {
        if tool == "a" {
            tx.try_send(ev("e", json!({}))).unwrap();
        }
        if tool == "boom" {
            return Err(ToolCallError::Failed("dew heater offline".to_owned()));
        }
        Ok(json!({}))
    });
    let doc = make_doc(json!({
        "version": 1, "name": "t",
        "triggers": [ { "id": "t", "on": { "event": "e" }, "do": [ { "tool": "boom" } ] } ],
        "root": { "sequence": [ { "tool": "a" }, { "tool": "never" } ] }
    }));
    let (outcome, _) = run_doc_with_events(&doc, &tools, &MockClock::new(), events).await;

    let error = failure(outcome);
    assert_eq!(
        error.message,
        "trigger `t`: tool `boom` failed: dew heater offline"
    );
    assert_eq!(tools.call_names(), vec!["a", "boom"]);
}

#[tokio::test]
async fn test_a_trigger_that_fails_inside_a_try_skips_every_catch_and_runs_the_finallys() {
    let (tx, events) = live_events();
    let tools = MockTools::new(move |_, tool, _| {
        if tool == "a" {
            tx.try_send(ev("e", json!({}))).unwrap();
        }
        if tool == "boom" {
            return Err(ToolCallError::Failed("dew heater offline".to_owned()));
        }
        Ok(json!({}))
    });
    let doc = make_doc(json!({
        "version": 1, "name": "t",
        "triggers": [ { "id": "t", "on": { "event": "e" }, "do": [ { "tool": "boom" } ] } ],
        "root": { "sequence": [
            { "try": [
                { "try": [ { "tool": "a" }, { "tool": "never" } ],
                  "catch": [ { "tool": "inner-catch" } ],
                  "finally": [ { "tool": "inner-finally" } ] } ],
              "catch": [ { "tool": "outer-catch" } ],
              "finally": [ { "tool": "outer-finally" } ] },
            { "tool": "never" }
        ] }
    }));
    let (outcome, _) = run_doc_with_events(&doc, &tools, &MockClock::new(), events).await;

    assert_eq!(
        failure(outcome).message,
        "trigger `t`: tool `boom` failed: dew heater offline"
    );
    assert_eq!(
        tools.call_names(),
        ["a", "boom", "inner-finally", "outer-finally"]
    );
}

#[tokio::test]
async fn test_a_trigger_gate_that_errors_inside_a_try_skips_its_catch() {
    for gate in ["when", "while"] {
        let (tx, events) = live_events();
        let tools = MockTools::new(move |_, tool, _| {
            if tool == "a" {
                tx.try_send(ev("e", json!({}))).unwrap();
            }
            Ok(json!({}))
        });
        let mut trigger = json!({ "id": "t", "on": { "event": "e" }, "do": [ { "tool": "act" } ] });
        trigger[gate] = json!("event.missing");
        let doc = make_doc(json!({
            "version": 1, "name": "t",
            "triggers": [ trigger ],
            "root": { "try": [ { "tool": "a" }, { "tool": "never" } ],
                      "catch": [ { "tool": "catch" } ] }
        }));
        let (outcome, _) = run_doc_with_events(&doc, &tools, &MockClock::new(), events).await;

        let message = failure(outcome).message;
        assert!(
            message.starts_with(&format!("trigger `t`: `{gate}` gate")),
            "{message}"
        );
        assert_eq!(tools.call_names(), ["a"], "{gate}");
    }
}

#[tokio::test]
async fn test_a_trigger_that_fails_in_an_error_path_finally_is_not_hidden_by_an_outer_catch() {
    let (tx, events) = live_events();
    let tools = MockTools::new(move |_, tool, _| {
        if tool == "inner-finally" {
            tx.try_send(ev("e", json!({}))).unwrap();
        }
        if tool == "a" || tool == "boom" {
            return Err(ToolCallError::Failed("offline".to_owned()));
        }
        Ok(json!({}))
    });
    let doc = make_doc(json!({
        "version": 1, "name": "t",
        "triggers": [ { "id": "t", "on": { "event": "e" }, "do": [ { "tool": "boom" } ] } ],
        "root": { "try": [
            { "try": [ { "tool": "a" } ], "finally": [ { "tool": "inner-finally" } ] } ],
          "catch": [ { "tool": "outer-catch" } ] }
    }));
    let (outcome, _) = run_doc_with_events(&doc, &tools, &MockClock::new(), events).await;

    assert_eq!(
        failure(outcome).message,
        "trigger `t`: tool `boom` failed: offline"
    );
    assert_eq!(tools.call_names(), ["a", "inner-finally", "boom"]);
}

#[tokio::test]
async fn test_a_try_inside_the_do_block_makes_a_trigger_resilient() {
    let (tx, events) = live_events();
    let tools = MockTools::new(move |_, tool, _| {
        if tool == "a" {
            tx.try_send(ev("e", json!({}))).unwrap();
        }
        if tool == "boom" {
            return Err(ToolCallError::Failed("still offline".to_owned()));
        }
        Ok(json!({}))
    });
    let doc = make_doc(json!({
        "version": 1, "name": "t",
        "triggers": [ { "id": "t", "on": { "event": "e" },
                        "do": [ { "try": [ { "tool": "boom" } ],
                                  "catch": [ { "tool": "cleanup" } ] } ] } ],
        "root": { "sequence": [ { "tool": "a" }, { "tool": "b" } ] }
    }));
    let (outcome, session) = run_doc_with_events(&doc, &tools, &MockClock::new(), events).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(tools.call_names(), vec!["a", "boom", "cleanup", "b"]);
    // The caught firing still counts as fired.
    assert!(session["_triggers"]["t"]["last_fired"].is_string());
}

#[tokio::test]
async fn test_trigger_action_scoping_result_error_and_event() {
    let (tx, events) = live_events();
    let tools = MockTools::new(move |_, tool, _| {
        if tool == "a" {
            tx.try_send(ev("e", json!({ "reason": "drift" }))).unwrap();
            return Ok(json!({ "v": "root" }));
        }
        Ok(json!({ "v": "trigger" }))
    });
    // The `do` block starts with `result` null and sees `event.*`; the
    // tree's `result` is restored after the action (the trigger's own
    // tool result must not leak into the `set` that follows `a`).
    let doc = make_doc(json!({
        "version": 1, "name": "t",
        "triggers": [ { "id": "t", "on": { "event": "e" },
                        "do": [
                            { "set": { "session.result_was_null": "result == null",
                                       "session.reason": "event.reason" } },
                            { "tool": "inner" }
                        ] } ],
        "root": { "sequence": [
            { "tool": "a" },
            { "set": { "session.root_result": "result.v" } }
        ] }
    }));
    let (outcome, session) = run_doc_with_events(&doc, &tools, &MockClock::new(), events).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(session["result_was_null"], json!(true));
    assert_eq!(session["reason"], json!("drift"));
    assert_eq!(session["root_result"], json!("root"));
}

#[tokio::test]
async fn test_when_gate_yielding_a_non_boolean_is_a_workflow_error() {
    let events = buffered_events(&[("e", json!({ "x": 5 }))]);
    let doc = make_doc(json!({
        "version": 1, "name": "t",
        "triggers": [ { "id": "t", "on": { "event": "e" }, "when": "event.x",
                        "do": [ { "tool": "never" } ] } ],
        "root": { "wait": { "duration": "1s" } }
    }));
    let (outcome, _) =
        run_doc_with_events(&doc, &MockTools::none(), &MockClock::new(), events).await;

    let error = failure(outcome);
    assert_eq!(
        error.message,
        "trigger `t`: `when` gate `event.x` must yield a boolean, got 5"
    );
}

// --- triggers: waits as long safe points -------------------------------------

#[tokio::test]
async fn test_trigger_fires_during_a_duration_wait_without_consuming_its_budget() {
    // The action's own 3s wait must not count against the outer 30s wait:
    // the sleep ledger shows both in full.
    let events = buffered_events(&[("e", json!({}))]);
    let clock = MockClock::new();
    let doc = make_doc(json!({
        "version": 1, "name": "t",
        "triggers": [ { "id": "t", "on": { "event": "e" },
                        "do": [ { "wait": { "duration": "3s" } } ] } ],
        "root": { "wait": { "duration": "30s" } }
    }));
    let (outcome, session) = run_doc_with_events(&doc, &MockTools::none(), &clock, events).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        clock.sleeps(),
        vec![Duration::from_secs(3), Duration::from_secs(30)]
    );
    assert!(session["_triggers"]["t"]["last_fired"].is_string());
}

#[tokio::test]
async fn test_until_event_timeout_budget_excludes_trigger_action_time() {
    let events = buffered_events(&[("progress", json!({}))]);
    let clock = MockClock::new();
    let doc = make_doc(json!({
        "version": 1, "name": "t",
        "triggers": [ { "id": "t", "on": { "event": "progress" },
                        "do": [ { "wait": { "duration": "3s" } } ] } ],
        "root": { "id": "settle",
                  "wait": { "until_event": "never_comes", "timeout": "10s" } }
    }));
    let (outcome, _) = run_doc_with_events(&doc, &MockTools::none(), &clock, events).await;

    let error = failure(outcome);
    assert_eq!(
        error.message,
        "`wait` `until_event` `never_comes` did not arrive within 10s"
    );
    // 3s of action time, then the full 10s budget — not 7s.
    assert_eq!(
        clock.sleeps(),
        vec![Duration::from_secs(3), Duration::from_secs(10)]
    );
}

#[tokio::test]
async fn test_the_awaited_event_also_feeds_trigger_evaluation() {
    let (tx, events) = live_events();
    let tools = MockTools::new(move |_, tool, _| {
        if tool == "a" {
            tx.try_send(ev("done", json!({}))).unwrap();
        }
        Ok(json!({}))
    });
    let clock = MockClock::new();
    let doc = make_doc(json!({
        "version": 1, "name": "t",
        "triggers": [ { "id": "t", "on": { "event": "done" }, "do": [ { "tool": "act" } ] } ],
        "root": { "sequence": [
            { "tool": "a" },
            { "wait": { "until_event": "done", "timeout": "5m" } },
            { "tool": "b" }
        ] }
    }));
    let (outcome, _) = run_doc_with_events(&doc, &tools, &clock, events).await;

    assert_eq!(outcome, RunOutcome::Completed);
    // One `done`: the trigger fires at the safe point after `a`, and the
    // wait is satisfied by the same occurrence — with no sleeping.
    assert_eq!(tools.call_names(), vec!["a", "act", "b"]);
    assert_eq!(clock.sleeps(), Vec::<Duration>::new());
}

// --- triggers: poll sources ---------------------------------------------------

#[tokio::test]
async fn test_poll_trigger_polls_on_schedule_and_fires_through_its_when_gate() {
    let clock = MockClock::new();
    // First cycle gated by `when`, second passes.
    let responses = Mutex::new(VecDeque::from([
        json!({ "ok": false }),
        json!({ "ok": true }),
    ]));
    let tools = MockTools::new(move |_, tool, _| {
        Ok(match tool {
            "check" => responses.lock().unwrap().pop_front().unwrap(),
            _ => json!({}),
        })
    });
    let doc = make_doc(json!({
        "version": 1, "name": "t",
        "triggers": [ { "id": "t",
                        "on": { "poll": { "tool": "check", "interval": "10s" } },
                        "when": "event.ok == true",
                        "do": [ { "tool": "act" } ] } ],
        "root": { "wait": { "duration": "25s" } }
    }));
    let (outcome, _) = run_doc_with_events(&doc, &tools, &clock, EventIntake::disconnected()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    // First due one interval after run start; sleep segments clamp to the
    // schedule: 10s, 10s, then the remaining 5s.
    assert_eq!(tools.call_names(), vec!["check", "check", "act"]);
    assert_eq!(
        clock.sleeps(),
        vec![
            Duration::from_secs(10),
            Duration::from_secs(10),
            Duration::from_secs(5)
        ]
    );
}

#[tokio::test]
async fn test_poll_failure_skips_the_cycle_without_failing_the_session() {
    let clock = MockClock::new();
    let responses = Mutex::new(VecDeque::from([
        Err(ToolCallError::Failed("flaky".to_owned())),
        Ok(json!({})),
    ]));
    let tools = MockTools::new(move |_, tool, _| match tool {
        "check" => responses.lock().unwrap().pop_front().unwrap(),
        _ => Ok(json!({})),
    });
    let doc = make_doc(json!({
        "version": 1, "name": "t",
        "triggers": [ { "id": "t",
                        "on": { "poll": { "tool": "check", "interval": "10s" } },
                        "do": [ { "tool": "act" } ] } ],
        "root": { "wait": { "duration": "25s" } }
    }));
    let (outcome, _) = run_doc_with_events(&doc, &tools, &clock, EventIntake::disconnected()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(tools.call_names(), vec!["check", "check", "act"]);
}

#[tokio::test]
async fn test_a_due_poll_whose_trigger_cannot_fire_skips_the_tool_call() {
    let clock = MockClock::new();
    let tools = MockTools::ok(json!({}));
    let doc = make_doc(json!({
        "version": 1, "name": "t",
        "triggers": [ { "id": "t", "once": true,
                        "on": { "poll": { "tool": "check", "interval": "10s" } },
                        "do": [ { "tool": "act" } ] } ],
        "root": { "wait": { "duration": "35s" } }
    }));
    let (outcome, _) = run_doc_with_events(&doc, &tools, &clock, EventIntake::disconnected()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    // Fires at 10s; the dues at 20s and 30s skip the call (`once` spent).
    assert_eq!(tools.call_names(), vec!["check", "act"]);
}

#[tokio::test]
async fn test_a_poll_argument_that_fails_to_evaluate_skips_the_cycle() {
    let clock = MockClock::new();
    let tools = MockTools::none();
    let doc = make_doc(json!({
        "version": 1, "name": "t",
        "triggers": [ { "id": "t",
                        "on": { "poll": { "tool": "check", "interval": "10s",
                                          "args": { "pos": { "$expr": "1 / 0" } } } },
                        "do": [ { "tool": "act" } ] } ],
        "root": { "wait": { "duration": "15s" } }
    }));
    let (outcome, _) = run_doc_with_events(&doc, &tools, &clock, EventIntake::disconnected()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(tools.calls(), Vec::<(String, serde_json::Value)>::new());
}

// --- triggers: synthetic corrections ------------------------------------------

#[tokio::test]
async fn test_an_aborted_tool_result_synthesizes_an_immediate_correction() {
    let tools = MockTools::new(|_, tool, _| {
        Ok(match tool {
            "capture" => json!({
                "status": "aborted",
                "correction": { "action": "focus", "reason": "HFR 4.8", "source": "analyzer" }
            }),
            _ => json!({}),
        })
    });
    let doc = make_doc(json!({
        "version": 1, "name": "t",
        "triggers": [ { "id": "on-correction", "on": { "event": "correction_requested" },
                        "do": [ { "set": {
                            "session.action": "event.action",
                            "session.delivery": "event.delivery",
                            "session.source": "event.source" } } ] } ],
        "root": { "sequence": [ { "tool": "capture" }, { "tool": "b" } ] }
    }));
    let (outcome, session) =
        run_doc_with_events(&doc, &tools, &MockClock::new(), EventIntake::disconnected()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(session["action"], json!("focus"));
    assert_eq!(session["delivery"], json!("immediate"));
    assert_eq!(session["source"], json!("analyzer"));
}

#[tokio::test]
async fn test_a_pending_correction_synthesizes_an_after_current_correction() {
    let tools = MockTools::new(|_, tool, _| {
        Ok(match tool {
            "capture" => json!({
                "image_path": "/data/f.fits",
                "pending_correction": { "action": "focus", "reason": "trending" }
            }),
            _ => json!({}),
        })
    });
    let doc = make_doc(json!({
        "version": 1, "name": "t",
        "triggers": [ { "id": "on-correction", "on": { "event": "correction_requested" },
                        "do": [ { "set": { "session.delivery": "event.delivery" } } ] } ],
        "root": { "sequence": [
            { "tool": "capture" },
            // The carrying result stays in scope for the tree.
            { "set": { "session.path": "result.image_path" } }
        ] }
    }));
    let (outcome, session) =
        run_doc_with_events(&doc, &tools, &MockClock::new(), EventIntake::disconnected()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(session["delivery"], json!("after_current"));
    assert_eq!(session["path"], json!("/data/f.fits"));
}

#[tokio::test]
async fn test_a_blocked_by_correction_result_synthesizes_an_immediate_correction() {
    let tools = MockTools::new(|_, tool, _| {
        Ok(match tool {
            "slew" => json!({
                "status": "blocked_by_correction",
                "correction": { "action": "focus", "reason": "frame bad", "source": "analyzer" }
            }),
            _ => json!({}),
        })
    });
    let doc = make_doc(json!({
        "version": 1, "name": "t",
        "triggers": [ { "id": "on-correction", "on": { "event": "correction_requested" },
                        "do": [ { "set": { "session.delivery": "event.delivery" } } ] } ],
        "root": { "tool": "slew" }
    }));
    let (outcome, session) =
        run_doc_with_events(&doc, &tools, &MockClock::new(), EventIntake::disconnected()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(session["delivery"], json!("immediate"));
}

// --- tool argument normalization ------------------------------------------------

/// An `$expr` tool argument that evaluates to a whole number reaches the
/// tool as a JSON integer: expression arithmetic is f64, but integer-typed
/// tool parameters (a panel brightness, a camera gain) reject `127.0`
/// where `127` succeeds. The blackboard keeps the expression's f64; only
/// tool arguments get the integral normalization, and a fractional value
/// is passed through untouched.
#[tokio::test]
async fn test_integral_expression_tool_arguments_are_sent_as_json_integers() {
    let tools = MockTools::new(|_, _, _| Ok(json!({ "status": "ok" })));
    let doc = make_doc(json!({
        "version": 1, "name": "t",
        "root": { "sequence": [
            { "set": { "session.brightness": "floor(255 / 2)" } },
            { "tool": "calibrator_on",
              "args": { "brightness": { "$expr": "session.brightness" },
                        "ratio": { "$expr": "session.brightness / 2" } } }
        ] }
    }));
    let dir = tempfile::tempdir().unwrap();
    let (outcome, session) = run_in(&dir, &doc, &json!({}), &tools, &MockClock::new()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    let (_, args) = tools
        .calls()
        .into_iter()
        .find(|(name, _)| name == "calibrator_on")
        .expect("calibrator_on was called");
    assert_eq!(args["brightness"], json!(127));
    assert!(args["brightness"].is_i64(), "{:?}", args["brightness"]);
    assert_eq!(args["ratio"], json!(63.5));
    assert_eq!(session["brightness"], json!(127.0));
}

/// An object argument's `$expr` members are evaluated, integral ones sent
/// as integers, beside its literal members.
#[tokio::test]
async fn test_an_object_arguments_expr_members_are_evaluated_beside_its_literals() {
    let tools = MockTools::ok(json!({}));
    let (outcome, _) = run_root(
        json!({ "sequence": [
            { "set": { "session.ra": "5.5", "session.attempts": "3.0" } },
            { "tool": "focus_train",
              "args": { "train_id": "guide",
                        "center": { "train_id": "main",
                                    "ra": { "$expr": "session.ra" },
                                    "max_attempts": { "$expr": "session.attempts" },
                                    "window": { "w": 100 } } } }
        ] }),
        &tools,
    )
    .await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        tools.calls(),
        vec![(
            "focus_train".to_owned(),
            json!({ "train_id": "guide",
                    "center": { "train_id": "main", "ra": 5.5, "max_attempts": 3,
                                "window": { "w": 100 } } })
        )]
    );
}

/// A member that fails to evaluate fails the call as a direct argument
/// does, naming the member.
#[tokio::test]
async fn test_an_object_argument_member_that_fails_to_evaluate_is_a_workflow_error() {
    let (outcome, _) = run_root(
        json!({ "tool": "focus_train",
                "args": { "center": { "ra": { "$expr": "1 / 0" } } } }),
        &MockTools::none(),
    )
    .await;

    let error = failure(outcome);
    assert!(
        error.message.contains("tool argument `center.ra`"),
        "{}",
        error.message
    );
}

/// A poll's object argument is evaluated as a call's is, and a member
/// that fails to evaluate skips the cycle.
#[tokio::test]
async fn test_a_poll_object_argument_is_evaluated_and_a_failing_member_skips_the_cycle() {
    let clock = MockClock::new();
    let tools = MockTools::ok(json!({}));
    let doc = make_doc(json!({
        "version": 1, "name": "t",
        "triggers": [
            { "id": "good",
              "on": { "poll": { "tool": "check", "interval": "10s",
                                "args": { "at": { "pos": { "$expr": "2.0" }, "unit": "s" } } } },
              "do": [ { "log": { "message": "polled" } } ] },
            { "id": "bad",
              "on": { "poll": { "tool": "never", "interval": "10s",
                                "args": { "at": { "pos": { "$expr": "1 / 0" } } } } },
              "do": [ { "log": { "message": "polled" } } ] }
        ],
        "root": { "wait": { "duration": "15s" } }
    }));
    let (outcome, _) = run_doc_with_events(&doc, &tools, &clock, EventIntake::disconnected()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        tools.calls(),
        vec![(
            "check".to_owned(),
            json!({ "at": { "pos": 2, "unit": "s" } })
        )]
    );
}

// --- the golden documents end-to-end ---------------------------------------------

/// `rp`-faithful mock tool surface for the sky-flat document: scripted
/// per-frame medians, an LST reading, and status objects for the mount
/// and wheel tools.
fn sky_flat_tools(medians: Vec<u32>) -> MockTools {
    sky_flat_tools_with_max_adu(65535, medians)
}

/// [`sky_flat_tools`] for a camera whose `max_adu` is `max_adu`.
fn sky_flat_tools_with_max_adu(max_adu: u32, medians: Vec<u32>) -> MockTools {
    sky_flat_tools_with_camera(json!({ "max_adu": max_adu }), medians)
}

/// [`sky_flat_tools`] for a camera whose `get_camera_info` reports
/// `camera`'s fields over a 65535 `max_adu` and its exposure limits — a
/// camera with no `readout_modes`, `gain` or `offset` unless `camera`
/// names them.
fn sky_flat_tools_with_camera(camera: Value, medians: Vec<u32>) -> MockTools {
    let mut camera_info = json!({
        "camera_id": "cam",
        "max_adu": 65535,
        "exposure_min": "1ms",
        "exposure_max": "60s"
    });
    for (key, value) in camera.as_object().expect("camera fields are an object") {
        camera_info[key] = value.clone();
    }
    let medians = Mutex::new(VecDeque::from(medians));
    MockTools::new(move |_, tool, _| match tool {
        "get_train_info" => Ok(json!({ "train_id": "main", "camera_id": "cam" })),
        "get_camera_info" => Ok(camera_info.clone()),
        "get_local_sidereal_time" => Ok(json!({ "lst_hours": 23.75 })),
        "capture" => Ok(json!({ "image_path": "/tmp/flat.fits", "document_id": "doc-1" })),
        "compute_image_stats" => Ok(json!({
            "median_adu": medians
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected compute_image_stats call")
        })),
        _ => Ok(json!({ "status": "ok" })),
    })
}

fn sky_flat_params(doc: &Document, overrides: Value) -> Value {
    let mut supplied = json!({
        "train_id": "main",
        "filters": [{ "name": "L", "count": 2 }, { "name": "R", "count": 1 }],
        "site_latitude_degrees": 47.5,
        "ra_offset_hours": 0.5,
        "binning": "1x1",
        "readout_mode": null,
        "gain": null,
        "offset": null
    });
    if let (Some(base), Some(extra)) = (supplied.as_object_mut(), overrides.as_object()) {
        for (key, value) in extra {
            base.insert(key.clone(), value.clone());
        }
    }
    bind_parameters(&doc.parameters, Some(&supplied)).unwrap()
}

#[track_caller]
fn capture_durations(tools: &MockTools) -> Vec<Value> {
    tools
        .calls()
        .into_iter()
        .filter(|(name, _)| name == "capture")
        .map(|(_, args)| args["duration"].clone())
        .collect()
}

#[tokio::test]
async fn test_golden_sky_flat_points_at_the_zenith_and_rescales_every_frame() {
    let doc = make_doc(crate::document::corpus::golden_sky_flat());
    let params = sky_flat_params(&doc, json!({}));
    // target_adu = 32767.5, tolerance 0.1 → band [29490.75, 36044.25].
    // All three medians are in-band, so every frame counts — and unlike
    // the panel flats, EVERY frame rescales (the sky keeps changing).
    let tools = sky_flat_tools(vec![32000, 33000, 32767]);
    let dir = tempfile::tempdir().unwrap();
    let (outcome, session) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        tools.call_names(),
        vec![
            "get_train_info",
            "get_camera_info",
            "get_train_info", // the cover's read: this train names no cover calibrator
            "unpark",
            "set_tracking", // on — slew requires it
            "start_cooldown",
            "get_local_sidereal_time",
            "slew",         // to (LST + offset, site latitude)
            "set_tracking", // off — flats trail deliberately
            "set_filter",   // L
            "capture",      // L flat 1
            "compute_image_stats",
            "get_camera_info", // the max_adu in the run's settings
            "capture",         // L flat 2
            "compute_image_stats",
            "set_filter", // R
            "capture",    // R flat 1
            "compute_image_stats",
            "park",
            "start_warmup", // the finally's last act
        ]
    );

    // Zenith pointing: RA = (23.75 + 0.5) mod 24, dec = the latitude.
    let slew_args = &tools.calls()[7].1;
    assert_eq!(
        tools.calls()[1].1,
        json!({ "camera_id": "cam" }),
        "the train's camera"
    );
    assert_eq!(*slew_args, json!({ "ra": 0.25, "dec": 47.5 }));
    let tracking: Vec<Value> = tools
        .calls()
        .into_iter()
        .filter(|(name, _)| name == "set_tracking")
        .map(|(_, args)| args["enabled"].clone())
        .collect();
    assert_eq!(tracking, vec![json!(true), json!(false)]);

    // Rescale-always: the second frame's duration differs from the
    // first's, and R inherits L's last rescaled duration rather than
    // resetting to initial_duration — the sky at hand, not a constant,
    // is the best predictor.
    let durations = capture_durations(&tools);
    assert_eq!(durations[0], json!("1s"));
    assert_ne!(durations[1], durations[0], "frame 2 must be rescaled");
    assert_ne!(durations[2], json!("1s"), "R must inherit L's duration");

    // Every frame says the sky lights it: rp refuses it while
    // conditions are unsafe and records the light source.
    let light_sources: Vec<Value> = tools
        .calls()
        .into_iter()
        .filter(|(name, _)| name == "capture")
        .map(|(_, args)| args["light_source"].clone())
        .collect();
    assert_eq!(light_sources, vec![json!("sky"); 3]);

    assert_eq!(session["report"]["total_frames"], json!(3.0));
    assert_eq!(session["report"]["window_over"], json!(false));
    assert_eq!(session["filter_index"], json!(2.0));
}

#[tokio::test]
async fn test_golden_sky_flat_run_by_a_night_leaves_the_camera_cooling() {
    let doc = make_doc(crate::document::corpus::golden_sky_flat());
    let params = sky_flat_params(&doc, json!({ "night": "2026-12-20" }));
    let tools = sky_flat_tools(vec![32000, 33000, 32767]);
    let dir = tempfile::tempdir().unwrap();
    let (outcome, _) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    let names = tools.call_names();
    assert_eq!(names.last().map(String::as_str), Some("park"));
    assert!(
        !names.iter().any(|n| n == "start_warmup"),
        "no start_warmup in a night's run: {names:?}"
    );
}

#[tokio::test]
async fn test_golden_sky_flat_discards_an_out_of_band_frame_and_recaptures() {
    let doc = make_doc(crate::document::corpus::golden_sky_flat());
    let params = sky_flat_params(&doc, json!({ "filters": [{ "name": "L", "count": 1 }] }));
    // 16000 is far below the band → discarded, but still drives the
    // rescale that brings the retry in-band.
    let tools = sky_flat_tools(vec![16000, 32767]);
    let dir = tempfile::tempdir().unwrap();
    let (outcome, session) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    let durations = capture_durations(&tools);
    assert_eq!(durations.len(), 2, "one discard, one counted frame");
    assert_ne!(durations[1], durations[0]);
    assert_eq!(session["report"]["total_frames"], json!(1.0));
    assert_eq!(session["report"]["window_over"], json!(false));
}

#[tokio::test]
async fn test_golden_sky_flat_dusk_ends_the_run_when_a_ceiling_frame_is_still_dark() {
    let doc = make_doc(crate::document::corpus::golden_sky_flat());
    let params = sky_flat_params(&doc, json!({ "max_exposure_duration": "2s" }));
    // A very dark 1 s frame is NOT enough to close the window — the
    // 2 s operator ceiling has only been pointed at by the rescale's
    // clamp, not tested. The retry at the ceiling reads dark too: now
    // the window is over — the run completes with a partial report and
    // the remaining filters are skipped (the sky only gets darker).
    let tools = sky_flat_tools(vec![1000, 1000]);
    let dir = tempfile::tempdir().unwrap();
    let (outcome, session) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    let names = tools.call_names();
    assert_eq!(
        names.iter().filter(|n| *n == "capture").count(),
        2,
        "one frame to reach the ceiling, one to test it — then no more"
    );
    let durations = capture_durations(&tools);
    assert_eq!(durations[1], json!("2s"), "the ceiling itself was tested");
    assert_eq!(
        names.iter().filter(|n| *n == "set_filter").count(),
        1,
        "the R filter is never mounted"
    );
    assert!(names.contains(&"park".to_owned()), "shutdown still parks");
    assert_eq!(session["report"]["total_frames"], json!(0.0));
    assert_eq!(session["report"]["window_over"], json!(true));
}

#[tokio::test]
async fn test_golden_sky_flat_dusk_waits_for_a_bright_sky_to_dim_at_the_floor() {
    let doc = make_doc(crate::document::corpus::golden_sky_flat());
    let params = sky_flat_params(
        &doc,
        json!({
            "filters": [{ "name": "L", "count": 1 }],
            "min_exposure_duration": "500ms",
            "initial_duration": "500ms"
        }),
    );
    // A saturated frame captured AT the 500 ms floor: at dusk the sky
    // is still dimming toward the window, so the document waits 30 s
    // and re-tests.
    let tools = sky_flat_tools(vec![65535, 32767]);
    let clock = MockClock::new();
    let dir = tempfile::tempdir().unwrap();
    let (outcome, session) = run_in(&dir, &doc, &params, &tools, &clock).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert!(
        clock.sleeps().contains(&Duration::from_secs(30)),
        "the bright-sky wait never slept: {:?}",
        clock.sleeps()
    );
    let durations = capture_durations(&tools);
    assert_eq!(durations.len(), 2);
    assert_eq!(durations[1], json!("500ms"), "retry at the clamped floor");
    assert_eq!(session["report"]["total_frames"], json!(1.0));
}

#[tokio::test]
async fn test_golden_sky_flat_dawn_ends_the_run_when_a_floor_frame_is_still_bright() {
    let doc = make_doc(crate::document::corpus::golden_sky_flat());
    let params = sky_flat_params(
        &doc,
        json!({
            "filters": [{ "name": "L", "count": 1 }],
            "dawn": true,
            "min_exposure_duration": "500ms",
            "initial_duration": "500ms"
        }),
    );
    // The same saturated-at-the-floor frame that dusk waits out means
    // the window is OVER at dawn — the sky only gets brighter.
    let tools = sky_flat_tools(vec![65535]);
    let clock = MockClock::new();
    let dir = tempfile::tempdir().unwrap();
    let (outcome, session) = run_in(&dir, &doc, &params, &tools, &clock).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert!(
        !clock.sleeps().contains(&Duration::from_secs(30)),
        "dawn must not wait for a brightening sky"
    );
    assert_eq!(capture_durations(&tools).len(), 1);
    assert_eq!(session["report"]["total_frames"], json!(0.0));
    assert_eq!(session["report"]["window_over"], json!(true));
}

/// A median exactly on the band's edge is in the band. With `max_adu`
/// 65535, fraction 0.48 and tolerance 0.25 the edge is 39321 ADU; the
/// bare ratio |39321 − 31456.8| / 31456.8 computes just over 0.25.
#[tokio::test]
async fn test_golden_sky_flat_keeps_a_frame_exactly_on_the_band_edge() {
    let doc = make_doc(crate::document::corpus::golden_sky_flat());
    let params = sky_flat_params(
        &doc,
        json!({
            "filters": [{ "name": "L", "count": 1 }],
            "target_adu_fraction": 0.48,
            "tolerance": 0.25
        }),
    );
    let tools = sky_flat_tools(vec![39321]);
    let clock = MockClock::new();
    let dir = tempfile::tempdir().unwrap();
    let (outcome, session) = run_in(&dir, &doc, &params, &tools, &clock).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        capture_durations(&tools).len(),
        1,
        "the edge frame must not be recaptured"
    );
    assert_eq!(session["report"]["total_frames"], json!(1.0));
}

/// A frame on the band's bright edge at the exposure floor is kept, and
/// is not also judged too bright: dawn's window stays open. With `max_adu`
/// 50000, fraction 0.1 and tolerance 0.13 the edge is 5650 ADU; the bare
/// product 5000 × 1.13 computes as 5649.999999999999.
#[tokio::test]
async fn test_golden_sky_flat_dawn_keeps_a_floor_frame_on_the_bright_edge_without_closing_the_window(
) {
    let doc = make_doc(crate::document::corpus::golden_sky_flat());
    let params = sky_flat_params(
        &doc,
        json!({
            "filters": [{ "name": "L", "count": 1 }],
            "dawn": true,
            "target_adu_fraction": 0.1,
            "tolerance": 0.13,
            "min_exposure_duration": "500ms",
            "initial_duration": "500ms"
        }),
    );
    let tools = sky_flat_tools_with_max_adu(50000, vec![5650]);
    let clock = MockClock::new();
    let dir = tempfile::tempdir().unwrap();
    let (outcome, session) = run_in(&dir, &doc, &params, &tools, &clock).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(session["report"]["total_frames"], json!(1.0));
    assert_eq!(
        session["report"]["window_over"],
        json!(false),
        "a frame in the band must not also end the twilight window as too bright"
    );
}

#[tokio::test]
async fn test_golden_sky_flat_dawn_waits_for_a_dark_sky_to_brighten_at_the_ceiling() {
    let doc = make_doc(crate::document::corpus::golden_sky_flat());
    let params = sky_flat_params(
        &doc,
        json!({
            "filters": [{ "name": "L", "count": 1 }],
            "dawn": true,
            "max_exposure_duration": "2s",
            "initial_duration": "2s"
        }),
    );
    // A dark frame captured AT the 2 s ceiling: at dawn the sky is
    // still brightening toward the window, so the document waits 30 s
    // and re-tests — the mirror of the dusk floor wait.
    let tools = sky_flat_tools(vec![1000, 32767]);
    let clock = MockClock::new();
    let dir = tempfile::tempdir().unwrap();
    let (outcome, session) = run_in(&dir, &doc, &params, &tools, &clock).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert!(
        clock.sleeps().contains(&Duration::from_secs(30)),
        "the dark-sky wait never slept: {:?}",
        clock.sleeps()
    );
    assert_eq!(capture_durations(&tools).len(), 2);
    assert_eq!(session["report"]["total_frames"], json!(1.0));
    assert_eq!(session["report"]["window_over"], json!(false));
}

#[tokio::test]
async fn test_golden_sky_flat_treats_an_exhausted_attempt_budget_as_a_closed_window() {
    let doc = make_doc(crate::document::corpus::golden_sky_flat());
    let params = sky_flat_params(
        &doc,
        json!({ "filters": [{ "name": "L", "count": 1 }], "max_extra_attempts": 1 }),
    );
    // Two out-of-band frames away from either rail exhaust the
    // 1 + 1 attempt budget without a counted flat: the run ends with a
    // partial report instead of failing — partial flats are usable.
    let tools = sky_flat_tools(vec![20000, 20000]);
    let dir = tempfile::tempdir().unwrap();
    let (outcome, session) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(capture_durations(&tools).len(), 2);
    assert_eq!(session["report"]["total_frames"], json!(0.0));
    assert_eq!(session["report"]["window_over"], json!(true));
}

#[tokio::test]
async fn test_golden_sky_flat_resumes_the_current_filter_without_recapturing() {
    let doc = make_doc(crate::document::corpus::golden_sky_flat());
    let params = sky_flat_params(&doc, json!({ "filters": [{ "name": "L", "count": 2 }] }));
    let dir = tempfile::tempdir().unwrap();

    // First life: one counted frame, then the next capture dies with
    // the run (an rp-outage-shaped failure). The blackboard keeps
    // flat_count = 1 under the L index marker.
    let first = MockTools::scripted(vec![
        Ok(json!({ "train_id": "main", "camera_id": "cam" })), // get_train_info
        Ok(json!({ "max_adu": 65535, "exposure_min": "1ms", "exposure_max": "60s" })),
        Ok(json!({ "train_id": "main", "camera_id": "cam" })), // get_train_info (the cover)
        Ok(json!({ "status": "ok" })),                         // unpark
        Ok(json!({ "status": "ok" })),                         // set_tracking on
        Ok(json!({ "cameras": ["cam"] })),                     // start_cooldown
        Ok(json!({ "lst_hours": 23.75 })),                     // get_local_sidereal_time
        Ok(json!({ "status": "ok" })),                         // slew
        Ok(json!({ "status": "ok" })),                         // set_tracking off
        Ok(json!({ "status": "ok" })),                         // set_filter L
        Ok(json!({ "document_id": "doc-1" })),                 // capture 1
        Ok(json!({ "median_adu": 32767 })),                    // compute_image_stats
        Ok(json!({ "max_adu": 65535 })),                       // get_camera_info: in-band → counted
        Err(ToolCallError::Failed("rp went away".to_owned())), // capture 2
        Ok(json!({ "cameras": ["cam"] })),                     // start_warmup (finally)
    ]);
    let (outcome, session) = run_in(&dir, &doc, &params, &first, &MockClock::new()).await;
    assert!(matches!(outcome, RunOutcome::Failed(_)));
    assert_eq!(session["flat_count"], json!(1.0));

    // Second life, same blackboard: the pointing re-runs idempotently,
    // and the index marker keeps the count — exactly one more frame is
    // captured, not two.
    let second = sky_flat_tools(vec![32767]);
    let (outcome, session) = run_in(&dir, &doc, &params, &second, &MockClock::new()).await;
    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        capture_durations(&second).len(),
        1,
        "the resumed run must not repeat the counted frame"
    );
    assert_eq!(
        calls_to(&second, "get_camera_info").len(),
        1,
        "the resumed run keeps the target its first frame computed"
    );
    assert_eq!(session["report"]["total_frames"], json!(2.0));
}

/// The `binning`, `readout_mode`, `gain` and `offset` of every `capture`.
fn capture_settings(tools: &MockTools) -> Vec<Value> {
    calls_to(tools, "capture")
        .into_iter()
        .map(|args| {
            json!({
                "binning": args["binning"],
                "readout_mode": args["readout_mode"],
                "gain": args["gain"],
                "offset": args["offset"]
            })
        })
        .collect()
}

#[tokio::test]
async fn test_golden_sky_flat_captures_every_flat_at_the_runs_binning_and_camera_settings() {
    // A flat calibrates only a light taken at its binning, readout mode,
    // gain and offset, so every frame of every filter names them.
    let doc = make_doc(crate::document::corpus::golden_sky_flat());
    let settings = json!({
        "binning": "2x2",
        "readout_mode": "High Gain Mode 16BIT",
        "gain": 30,
        "offset": 10
    });
    let params = sky_flat_params(&doc, settings.clone());
    let tools = sky_flat_tools_with_camera(
        json!({
            "readout_modes": ["Standard Mode", "High Gain Mode 16BIT"],
            "gain": 0,
            "offset": 0
        }),
        vec![32767, 32767, 32767],
    );
    let dir = tempfile::tempdir().unwrap();
    let (outcome, _) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(capture_settings(&tools), vec![settings; 3]);
}

#[tokio::test]
async fn test_golden_sky_flat_passes_a_camera_setting_the_run_names_null_as_null() {
    // `null` says the camera has no such property: the capture carries
    // it as null, which rp takes for "leave the camera's own". The camera
    // is the simulator's: one readout mode, no Gain and no Offset.
    let doc = make_doc(crate::document::corpus::golden_sky_flat());
    let params = sky_flat_params(
        &doc,
        json!({
            "filters": [{ "name": "L", "count": 1 }],
            "binning": "1x1",
            "readout_mode": "Default",
            "gain": null,
            "offset": null
        }),
    );
    let tools = sky_flat_tools_with_camera(
        json!({ "readout_modes": ["Default"], "gain": null, "offset": null }),
        vec![32767],
    );
    let dir = tempfile::tempdir().unwrap();
    let (outcome, _) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        capture_settings(&tools),
        vec![json!({ "binning": "1x1", "readout_mode": "Default", "gain": null, "offset": null })]
    );
}

/// Run the shipped sky-flat document for one L flat at `settings` (over
/// [`sky_flat_params`]' `1x1` and three nulls) against a camera whose
/// `get_camera_info` reports `camera`'s fields.
async fn run_sky_flat_against_camera(camera: Value, settings: Value) -> (RunOutcome, MockTools) {
    let doc = make_doc(crate::document::corpus::golden_sky_flat());
    let mut overrides = json!({ "filters": [{ "name": "L", "count": 1 }] });
    for (key, value) in settings.as_object().expect("settings are an object") {
        overrides[key] = value.clone();
    }
    let params = sky_flat_params(&doc, overrides);
    let tools = sky_flat_tools_with_camera(camera, vec![32767]);
    let dir = tempfile::tempdir().unwrap();
    let (outcome, _) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;
    (outcome, tools)
}

#[tokio::test]
async fn test_golden_sky_flat_fails_before_anything_moves_on_a_null_gain_for_a_camera_with_a_gain()
{
    // A null gain on a camera that has one would take the flats at
    // whatever gain the camera was left at.
    let (outcome, tools) =
        run_sky_flat_against_camera(json!({ "gain": 0 }), json!({ "gain": null })).await;

    let error = failure(outcome);
    assert!(
        error
            .message
            .contains("the camera has a Gain — name the gain its flats are taken at"),
        "{}",
        error.message
    );
    assert_eq!(
        tools.call_names(),
        vec!["get_train_info", "get_camera_info"],
        "no cover, unpark or slew"
    );
}

#[tokio::test]
async fn test_golden_sky_flat_fails_before_anything_moves_on_a_readout_mode_named_for_a_camera_without_readout_modes(
) {
    let (outcome, tools) = run_sky_flat_against_camera(
        json!({ "readout_modes": null }),
        json!({ "readout_mode": "Default" }),
    )
    .await;

    let error = failure(outcome);
    assert!(
        error
            .message
            .contains("the camera has no readout modes — pass readout_mode null"),
        "{}",
        error.message
    );
    assert_eq!(
        tools.call_names(),
        vec!["get_train_info", "get_camera_info"],
        "no cover, unpark or slew"
    );
}

#[tokio::test]
async fn test_golden_sky_flat_fails_before_anything_moves_on_a_camera_whose_readout_modes_rp_could_not_read(
) {
    let (outcome, tools) = run_sky_flat_against_camera(
        json!({ "readout_mode": 1, "readout_modes": null }),
        json!({ "readout_mode": null }),
    )
    .await;

    let error = failure(outcome);
    assert!(
        error
            .message
            .contains("rp could not read its readout modes when it connected"),
        "{}",
        error.message
    );
    assert_eq!(
        tools.call_names(),
        vec!["get_train_info", "get_camera_info"],
        "no cover, unpark or slew"
    );
}

#[tokio::test]
async fn test_golden_sky_flat_null_settings_pass_for_a_camera_without_the_properties() {
    let (outcome, tools) = run_sky_flat_against_camera(
        json!({ "readout_modes": null, "gain": null, "offset": null }),
        json!({ "readout_mode": null, "gain": null, "offset": null }),
    )
    .await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        capture_settings(&tools),
        vec![json!({ "binning": "1x1", "readout_mode": null, "gain": null, "offset": null })]
    );
}

#[tokio::test]
async fn test_golden_sky_flat_judges_the_first_frame_against_the_max_adu_read_after_it() {
    // The camera reads 65535 before the run's first frame and 4095 once
    // that frame has put it in the run's readout mode. The target is
    // 0.5 × 4095 = 2047.5, the band [1842.75, 2252.25] ADU: the first
    // frame's 2048 is kept, where against the 65535 read it would be
    // far below the band.
    let doc = make_doc(crate::document::corpus::golden_sky_flat());
    let params = sky_flat_params(
        &doc,
        json!({ "filters": [{ "name": "L", "count": 1 }], "readout_mode": "12BIT" }),
    );
    let camera_reads = Mutex::new(VecDeque::from([65535, 4095]));
    let tools = MockTools::new(move |_, tool, _| match tool {
        "get_train_info" => Ok(json!({ "train_id": "main", "camera_id": "cam" })),
        "get_camera_info" => Ok(json!({
            "camera_id": "cam",
            "max_adu": camera_reads
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected get_camera_info call"),
            "readout_modes": ["16BIT", "12BIT"],
            "exposure_min": "1ms",
            "exposure_max": "60s"
        })),
        "get_local_sidereal_time" => Ok(json!({ "lst_hours": 23.75 })),
        "capture" => Ok(json!({ "image_path": "/tmp/flat.fits", "document_id": "doc-1" })),
        "compute_image_stats" => Ok(json!({ "median_adu": 2048 })),
        _ => Ok(json!({ "status": "ok" })),
    });
    let dir = tempfile::tempdir().unwrap();
    let (outcome, session) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    let names = tools.call_names();
    let first_capture = names.iter().position(|n| n == "capture").unwrap();
    let last_camera_read = names.iter().rposition(|n| n == "get_camera_info").unwrap();
    assert!(
        last_camera_read > first_capture,
        "the target's max_adu is read after the first frame: {names:?}"
    );
    assert_eq!(
        calls_to(&tools, "get_camera_info")[1],
        json!({ "camera_id": "cam" }),
        "the train's camera"
    );
    assert_eq!(session["target_adu"], json!(2047.5));
    assert_eq!(session["band_low_milli_adu"], json!(1_842_750.0));
    assert_eq!(session["band_high_milli_adu"], json!(2_252_250.0));
    assert_eq!(
        capture_durations(&tools).len(),
        1,
        "the first frame is kept"
    );
    assert_eq!(session["report"]["total_frames"], json!(1.0));
}

#[tokio::test]
async fn test_golden_sky_flat_fails_before_anything_moves_on_a_target_fraction_that_is_not_positive(
) {
    let doc = make_doc(crate::document::corpus::golden_sky_flat());
    let params = sky_flat_params(&doc, json!({ "target_adu_fraction": 0 }));
    let tools = sky_flat_tools(vec![]);
    let dir = tempfile::tempdir().unwrap();
    let (outcome, _) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

    assert!(
        failure(outcome)
            .message
            .contains("target_adu_fraction is not positive"),
        "the guard's message"
    );
    assert_eq!(
        tools.call_names(),
        vec!["get_train_info", "get_camera_info"]
    );
}

#[tokio::test]
async fn test_golden_sky_flat_fails_on_a_max_adu_that_is_not_positive_after_the_first_frame() {
    let doc = make_doc(crate::document::corpus::golden_sky_flat());
    let params = sky_flat_params(&doc, json!({ "filters": [{ "name": "L", "count": 1 }] }));
    let tools = sky_flat_tools_with_max_adu(0, vec![0]);
    let dir = tempfile::tempdir().unwrap();
    let (outcome, _) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

    assert!(
        failure(outcome)
            .message
            .contains("max_adu is not positive in the settings the run names"),
        "the guard's message"
    );
    assert_eq!(
        capture_durations(&tools).len(),
        1,
        "no frame after the first"
    );
    assert_eq!(
        tools.call_names().last().map(String::as_str),
        Some("start_warmup"),
        "the finally warms the camera"
    );
}

#[test]
fn test_golden_sky_flat_a_run_that_leaves_out_gain_fails_validation() {
    let doc = make_doc(crate::document::corpus::golden_sky_flat());
    let supplied = json!({
        "train_id": "main",
        "filters": [{ "name": "L", "count": 1 }],
        "site_latitude_degrees": 47.5,
        "binning": "1x1",
        "readout_mode": "Default",
        "offset": null
    });
    let issues = bind_parameters(&doc.parameters, Some(&supplied)).unwrap_err();
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert!(
        issues[0]
            .message
            .contains("missing required parameter `gain`"),
        "{}",
        issues[0].message
    );
}

#[test]
fn test_golden_sky_flat_a_run_with_a_null_gain_binds() {
    let doc = make_doc(crate::document::corpus::golden_sky_flat());
    let supplied = json!({
        "train_id": "main",
        "filters": [{ "name": "L", "count": 1 }],
        "site_latitude_degrees": 47.5,
        "binning": "1x1",
        "readout_mode": "Default",
        "gain": null,
        "offset": null
    });
    let bound = bind_parameters(&doc.parameters, Some(&supplied)).unwrap();
    assert_eq!(bound["gain"], Value::Null);
}

// --- night_flats.json -------------------------------------------------------

/// Two groups of settings, as `get_flats_needed` answers them: L and R
/// at 1x1 in one readout mode with the rotator at 92.5°, B at 2x2 on a
/// camera without a gain, of a train without a rotator's angle.
fn flats_needed_answer() -> Value {
    json!({
        "train_id": "main",
        "night": "2026-12-20",
        "settings": [
            { "binning": "1x1", "readout_mode": "DSO", "gain": 30, "offset": 10,
              "rotator_angle_degrees": 92.5, "filters": ["L", "R"], "lights": 40 },
            { "binning": "2x2", "readout_mode": "HGM", "gain": null, "offset": 30,
              "rotator_angle_degrees": null, "filters": ["B"], "lights": 12 }
        ],
        "skipped": []
    })
}

/// `rp`-faithful tools for the night-flats document: `get_flats_needed`
/// answers `settings`, and `take_flats` answers `take_flats(index)`, its
/// `index`-th call counting from 0.
fn night_flats_tools(
    settings: Value,
    take_flats: impl Fn(usize) -> Result<Value, ToolCallError> + Send + Sync + 'static,
) -> MockTools {
    let taken = Mutex::new(0_usize);
    MockTools::new(move |_, tool, _| match tool {
        "get_flats_needed" => Ok(settings.clone()),
        "move_rotator" => Ok(json!({ "rotator_id": "main-rotator" })),
        "take_flats" => {
            let mut taken = taken.lock().unwrap();
            let index = *taken;
            *taken += 1;
            take_flats(index)
        }
        other => panic!("unexpected tool call `{other}`"),
    })
}

fn night_flats_params(doc: &Document, overrides: Value) -> Value {
    let mut supplied = json!({ "train_id": "main" });
    if let (Some(base), Some(extra)) = (supplied.as_object_mut(), overrides.as_object()) {
        for (key, value) in extra {
            base.insert(key.clone(), value.clone());
        }
    }
    bind_parameters(&doc.parameters, Some(&supplied)).unwrap()
}

fn flats_taken() -> Value {
    json!({ "train_id": "main", "total_frames": 50, "filters": [], "warnings": [] })
}

#[tokio::test]
async fn test_golden_night_flats_takes_each_group_with_one_take_flats_at_its_settings() {
    let doc = make_doc(crate::document::corpus::golden_night_flats());
    let params = night_flats_params(&doc, json!({ "count": 20 }));
    let tools = night_flats_tools(flats_needed_answer(), |_| Ok(flats_taken()));
    let dir = tempfile::tempdir().unwrap();
    let (outcome, session) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        tools.calls(),
        vec![
            (
                "get_flats_needed".to_owned(),
                json!({ "train_id": "main", "count": 20, "night": null })
            ),
            (
                "move_rotator".to_owned(),
                json!({ "train_id": "main", "angle": 92.5 })
            ),
            (
                "take_flats".to_owned(),
                json!({
                    "train_id": "main", "count": 20, "binning": "1x1",
                    "readout_mode": "DSO", "gain": 30, "offset": 10, "filters": ["L", "R"]
                })
            ),
            (
                "take_flats".to_owned(),
                json!({
                    "train_id": "main", "count": 20, "binning": "2x2",
                    "readout_mode": "HGM", "gain": null, "offset": 30, "filters": ["B"]
                })
            ),
        ]
    );
    assert_eq!(session["settings_index"], json!(2.0));
}

#[tokio::test]
async fn test_golden_night_flats_reads_the_night_the_schedule_names() {
    let doc = make_doc(crate::document::corpus::golden_night_flats());
    let params = night_flats_params(&doc, json!({ "night": "2026-12-20" }));
    let tools = night_flats_tools(flats_needed_answer(), |_| Ok(flats_taken()));
    let dir = tempfile::tempdir().unwrap();
    run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

    assert_eq!(tools.calls()[0].1["night"], json!("2026-12-20"));
}

#[tokio::test]
async fn test_golden_night_flats_a_failed_group_is_logged_and_the_next_taken() {
    let doc = make_doc(crate::document::corpus::golden_night_flats());
    let params = night_flats_params(&doc, json!({}));
    let tools = night_flats_tools(flats_needed_answer(), |index| {
        if index == 0 {
            Err(ToolCallError::Failed(
                "untrained at 1x1 DSO gain 30 offset 10: R".to_owned(),
            ))
        } else {
            Ok(flats_taken())
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let (outcome, session) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        tools.call_names(),
        vec![
            "get_flats_needed",
            "move_rotator",
            "take_flats",
            "take_flats"
        ]
    );
    assert_eq!(tools.calls()[3].1["binning"], json!("2x2"));
    assert_eq!(session["settings_index"], json!(2.0));
}

#[tokio::test]
async fn test_golden_night_flats_with_no_group_takes_no_flats() {
    let doc = make_doc(crate::document::corpus::golden_night_flats());
    let params = night_flats_params(&doc, json!({}));
    let answer = json!({
        "train_id": "main", "night": "2026-12-20", "settings": [], "skipped": []
    });
    let tools = night_flats_tools(answer, |_| panic!("no group, no take_flats"));
    let dir = tempfile::tempdir().unwrap();
    let (outcome, _) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(tools.call_names(), vec!["get_flats_needed"]);
}

#[tokio::test]
async fn test_golden_night_flats_takes_the_groups_whatever_lights_are_skipped() {
    let doc = make_doc(crate::document::corpus::golden_night_flats());
    let params = night_flats_params(&doc, json!({}));
    let mut answer = flats_needed_answer();
    answer["skipped"] = json!([
        { "binning": "1x1", "readout_mode": "DSO", "gain": 30, "offset": 10,
          "filter": "Filter 6", "lights": 3,
          "reason": "filter \"Filter 6\" is not in the train's filter wheel (L, R, B)" },
        { "binning": "1x1", "readout_mode": null, "gain": 30, "offset": 10,
          "filter": "L", "lights": 2,
          "reason": "the frame records readout mode 1 without its name" }
    ]);
    let tools = night_flats_tools(answer, |_| Ok(flats_taken()));
    let dir = tempfile::tempdir().unwrap();
    let (outcome, session) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        tools.call_names(),
        vec![
            "get_flats_needed",
            "move_rotator",
            "take_flats",
            "take_flats"
        ]
    );
    assert_eq!(session["skipped_index"], json!(2.0));
}

/// The first run takes the first group, then `rp` drops in the middle of
/// the second's `take_flats`: the run pauses. Resumed against the same
/// blackboard, it asks `rp` nothing again and takes up the second group
/// from its start.
#[tokio::test]
async fn test_golden_night_flats_a_resumed_run_takes_up_the_group_it_was_taking() {
    let doc = make_doc(crate::document::corpus::golden_night_flats());
    let params = night_flats_params(&doc, json!({}));
    let dir = tempfile::tempdir().unwrap();
    let first = night_flats_tools(flats_needed_answer(), |index| {
        if index == 0 {
            Ok(flats_taken())
        } else {
            Err(ToolCallError::Unavailable("connection reset".to_owned()))
        }
    });
    let (outcome, _) = run_in(&dir, &doc, &params, &first, &MockClock::new()).await;
    assert!(
        matches!(outcome, RunOutcome::Paused(_)),
        "rp unreachable pauses the run: {outcome:?}"
    );

    let resumed = night_flats_tools(json!("no second read"), |_| Ok(flats_taken()));
    let (outcome, session) = run_in(&dir, &doc, &params, &resumed, &MockClock::new()).await;
    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(resumed.call_names(), vec!["take_flats"]);
    assert_eq!(resumed.calls()[0].1["binning"], json!("2x2"));
    assert_eq!(session["settings_index"], json!(2.0));
}

#[tokio::test]
async fn test_golden_night_flats_fails_before_anything_moves_on_a_count_under_one() {
    let doc = make_doc(crate::document::corpus::golden_night_flats());
    let params = night_flats_params(&doc, json!({ "count": 0 }));
    let tools = MockTools::none();
    let dir = tempfile::tempdir().unwrap();
    let (outcome, _) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

    assert!(
        failure(outcome)
            .to_string()
            .contains("count must be at least 1"),
        "the count guard fails the run"
    );
    assert_eq!(tools.call_names(), Vec::<String>::new());
}

// --- exposure_model.json ----------------------------------------------------

/// The provider's tools; those in `failing` answer an error.
fn exposure_model_tools(failing: &'static [&'static str]) -> MockTools {
    MockTools::new(move |_, tool, _| {
        if failing.contains(&tool) {
            return Err(ToolCallError::Failed(
                "only 2 clear frames with the Moon down".to_owned(),
            ));
        }
        match tool {
            "grade_frames" => Ok(json!({
                "frames": { "read": 1100, "held": 1006, "graded": 94, "failed": [] },
                "verdicts": { "good": 80, "rejected": 14 },
                "fits_headers": { "written": 93, "behind": 1, "unreserved": 0, "unconfirmed": 0 }
            })),
            "score_frames" => Ok(json!({
                "frames": { "read": 1100, "kept": 94, "new": 94, "held": 1004 },
                "sky": { "scored": 88 }, "highlights": { "scored": 60 }
            })),
            "fit_sky_model" | "collect_highlights" => {
                Ok(json!({ "frames": { "read": 1100, "used": 900 }, "published": true }))
            }
            other => panic!("unexpected tool call `{other}`"),
        }
    })
}

fn exposure_model_params(doc: &Document, supplied: Value) -> Value {
    bind_parameters(&doc.parameters, Some(&supplied)).unwrap()
}

/// The grades come before what reads them, and the scores after the fit, so
/// that the first run scores the backlog.
#[tokio::test]
async fn test_golden_exposure_model_grades_refits_then_scores_what_is_new() {
    let doc = make_doc(crate::document::corpus::golden_exposure_model());
    for (first_night, asked) in [("2026-11-27", json!("2026-11-27")), ("", Value::Null)] {
        let params = json!({ "train_id": "main", "first_night": first_night });
        let params = exposure_model_params(&doc, params);
        let tools = exposure_model_tools(&[]);
        let dir = tempfile::tempdir().unwrap();
        let (outcome, _) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

        assert_eq!(outcome, RunOutcome::Completed);
        let since = json!({ "train_id": "main", "first_night": asked });
        let mut new = since.clone();
        new["only_new"] = json!(true);
        assert_eq!(
            tools.calls(),
            vec![
                // Of every night, whatever the fit begins with.
                (
                    "grade_frames".to_owned(),
                    json!({ "train_id": "main", "only_new": true })
                ),
                ("fit_sky_model".to_owned(), since.clone()),
                ("collect_highlights".to_owned(), since),
                ("score_frames".to_owned(), new),
            ]
        );
    }
}

#[tokio::test]
async fn test_golden_exposure_model_a_step_that_fails_leaves_the_others() {
    let doc = make_doc(crate::document::corpus::golden_exposure_model());
    let params = exposure_model_params(&doc, json!({ "train_id": "main" }));
    let all = [
        "grade_frames",
        "fit_sky_model",
        "collect_highlights",
        "score_frames",
    ];
    for failing in [
        &["score_frames"][..],
        &["grade_frames"],
        &["fit_sky_model"],
        &[
            "grade_frames",
            "score_frames",
            "fit_sky_model",
            "collect_highlights",
        ],
    ] {
        let tools = exposure_model_tools(failing);
        let dir = tempfile::tempdir().unwrap();
        let (outcome, _) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;
        assert_eq!(outcome, RunOutcome::Completed, "{failing:?}");
        assert_eq!(tools.call_names(), all, "{failing:?}");
    }
}

fn deep_sky_params(doc: &Document, overrides: Value) -> Value {
    let mut supplied = json!({ "train_id": "main" });
    if let (Some(base), Some(extra)) = (supplied.as_object_mut(), overrides.as_object()) {
        for (k, v) in extra {
            base.insert(k.clone(), v.clone());
        }
    }
    bind_parameters(&doc.parameters, Some(&supplied)).unwrap()
}

/// `get_next_target` result carrying an exposure plan, in rp's
/// wire shape: the target's coordinate nests as `coord`, the plan
/// entry to shoot next is a nested `exposure` object (`{filter,
/// duration_secs, binning}`, here a `1x1` goal that names no camera
/// setting), or `null` when the target defines no plan, and
/// `position_angle_degrees` is the effective framing angle (rp.md §
/// Target Store → Position angle). A null `duration_secs` argument is
/// the "no plan entry" signal — it yields a null `exposure`, matching
/// the workflow's `result.exposure != null` fallback guard.
fn planned_recommendation(filter: Value, duration_secs: Value) -> Value {
    let exposure = if duration_secs.is_null() {
        Value::Null
    } else {
        json!({ "filter": filter, "duration_secs": duration_secs, "binning": "1x1" })
    };
    json!({
        "target": {
            "slug": "M31",
            "display_name": "Andromeda Galaxy",
            "coord": { "ra_hours": 0.7, "dec_degrees": 41.0 },
            "min_altitude_degrees": null
        },
        "reason": "best_transiting_candidate",
        "exposure": exposure,
        "position_angle_degrees": 121.25
    })
}

/// `recommendation` with `settings` merged into its `exposure` object:
/// the goal's binning and the camera settings it names
/// (`readout_mode`, `gain`, `offset`), which rp's planner omits for a
/// goal that leaves them unset (rp.md § Goal camera settings).
fn with_goal_settings(mut recommendation: Value, settings: Value) -> Value {
    let exposure = recommendation["exposure"]
        .as_object_mut()
        .expect("a recommendation with a plan");
    exposure.extend(settings.as_object().expect("an object of settings").clone());
    recommendation
}

/// The binning and camera settings the light frame's `capture` carries
/// in a one-frame run of the golden document whose planner answers
/// `recommendation`. Every one of them must be among the arguments, a
/// setting the pass leaves unset as `null`.
async fn light_frame_capture_settings(recommendation: Value) -> Value {
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let params = deep_sky_params(
        &doc,
        json!({
            "focus": false,
            "centering": false,
            "max_frames": 1,
            "park_on_finish": false
        }),
    );
    let tools = MockTools::new(move |_, tool, _| match tool {
        "unpark" | "set_tracking" | "start_cooldown" | "start_warmup" | "slew" | "set_filter"
        | "record_exposure" => Ok(json!({})),
        "get_next_target" => Ok(recommendation.clone()),
        "capture" => Ok(json!({ "image_path": "/tmp/light.fits", "document_id": "doc-1" })),
        "get_train_info" => Ok(main_train_info()),
        other => panic!("unexpected tool call `{other}`"),
    });
    let dir = tempfile::tempdir().unwrap();
    let (outcome, _) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    let captures = calls_to(&tools, "capture");
    let [capture] = captures.as_slice() else {
        panic!("exactly one capture: {captures:?}");
    };
    let args = capture.as_object().expect("capture's arguments");
    let setting = |key: &str| {
        args.get(key)
            .cloned()
            .unwrap_or_else(|| panic!("the light frame's capture must carry `{key}`: {args:?}"))
    };
    json!({
        "binning": setting("binning"),
        "readout_mode": setting("readout_mode"),
        "gain": setting("gain"),
        "offset": setting("offset")
    })
}

#[tokio::test]
async fn test_golden_deep_sky_captures_at_the_planner_duration_and_filter() {
    // The planner recommends Red at 120 s; the `exposure_duration` parameter
    // stays at its 300s default and `filter` at "". The acquisition
    // must set the plan's filter and the capture must run at the
    // plan's duration (120 s → "2m" through the humantime() builtin).
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let params = deep_sky_params(
        &doc,
        json!({
            "focus": false,
            "centering": false,
            "max_frames": 1,
            "park_on_finish": false
        }),
    );
    let tools = MockTools::new(|_, tool, _| match tool {
        "unpark" | "set_tracking" | "start_cooldown" | "start_warmup" | "slew" | "set_filter"
        | "record_exposure" => Ok(json!({})),
        "get_next_target" => Ok(planned_recommendation(json!("Red"), json!(120))),
        "capture" => Ok(json!({ "image_path": "/tmp/light.fits", "document_id": "doc-1" })),
        "get_train_info" => Ok(main_train_info()),
        other => panic!("unexpected tool call `{other}`"),
    });
    let dir = tempfile::tempdir().unwrap();
    let (outcome, _) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    let calls = tools.calls();
    let set_filter = calls
        .iter()
        .find(|(name, _)| name == "set_filter")
        .expect("set_filter must be called for a plan that names a filter");
    assert_eq!(
        set_filter.1["train_id"], "main",
        "the filter change must be train-addressed"
    );
    assert_eq!(set_filter.1["filter_name"], "Red");
    let capture = calls
        .iter()
        .find(|(name, _)| name == "capture")
        .expect("capture must be called");
    assert_eq!(
        capture.1["duration"], "2m",
        "the capture must run at the plan's 120 s, not params.exposure_duration"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_rotates_to_the_planner_angle_when_enabled() {
    // With rotate: true the acquisition issues a train-addressed
    // move_rotator to the recommendation's effective position angle,
    // after the slew and before the capture; get_next_target itself is
    // train-addressed so rp can resolve the per-train default layer
    // (rp.md § Target Store → Position angle).
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let params = deep_sky_params(
        &doc,
        json!({
            "rotate": true,
            "focus": false,
            "centering": false,
            "max_frames": 1,
            "park_on_finish": false
        }),
    );
    let tools = MockTools::new(|_, tool, _| match tool {
        "unpark" | "set_tracking" | "start_cooldown" | "start_warmup" | "slew" | "set_filter"
        | "move_rotator" | "record_exposure" => Ok(json!({})),
        "get_next_target" => Ok(planned_recommendation(json!("Red"), json!(120))),
        "capture" => Ok(json!({ "image_path": "/tmp/light.fits", "document_id": "doc-1" })),
        "get_train_info" => Ok(main_train_info()),
        other => panic!("unexpected tool call `{other}`"),
    });
    let dir = tempfile::tempdir().unwrap();
    let (outcome, _) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    let calls = tools.calls();
    let next_target = calls
        .iter()
        .find(|(name, _)| name == "get_next_target")
        .expect("get_next_target must be called");
    assert_eq!(
        next_target.1["train_id"], "main",
        "get_next_target must be train-addressed for the per-train angle layer"
    );
    let rotate_idx = calls
        .iter()
        .position(|(name, _)| name == "move_rotator")
        .expect("move_rotator must be called when rotate is enabled");
    assert_eq!(calls[rotate_idx].1["train_id"], "main");
    assert_eq!(calls[rotate_idx].1["angle"], 121.25);
    let slew_idx = calls
        .iter()
        .position(|(name, _)| name == "slew")
        .expect("slew must be called");
    let capture_idx = calls
        .iter()
        .position(|(name, _)| name == "capture")
        .expect("capture must be called");
    assert!(
        slew_idx < rotate_idx && rotate_idx < capture_idx,
        "the rotator must move after the slew and before the capture; got slew {slew_idx}, \
         move_rotator {rotate_idx}, capture {capture_idx}"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_does_not_rotate_by_default() {
    // rotate defaults to false (rotator-less rigs): the train default
    // angle is config-documented reality and nothing moves. The mock
    // panics on any unexpected tool, so a stray move_rotator would
    // fail the run outright; the explicit assertion documents intent.
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let params = deep_sky_params(
        &doc,
        json!({
            "focus": false,
            "centering": false,
            "max_frames": 1,
            "park_on_finish": false
        }),
    );
    let tools = MockTools::new(|_, tool, _| match tool {
        "unpark" | "set_tracking" | "start_cooldown" | "start_warmup" | "slew" | "set_filter"
        | "record_exposure" => Ok(json!({})),
        "get_next_target" => Ok(planned_recommendation(json!("Red"), json!(120))),
        "capture" => Ok(json!({ "image_path": "/tmp/light.fits", "document_id": "doc-1" })),
        "get_train_info" => Ok(main_train_info()),
        other => panic!("unexpected tool call `{other}`"),
    });
    let dir = tempfile::tempdir().unwrap();
    let (outcome, _) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert!(
        !tools.calls().iter().any(|(name, _)| name == "move_rotator"),
        "rotate defaults to off — no rotator motion"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_continues_when_the_rotator_move_fails() {
    // A failed rotator move degrades framing, not the night: the
    // try/catch logs and the capture still happens (tenet: robustness).
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let params = deep_sky_params(
        &doc,
        json!({
            "rotate": true,
            "focus": false,
            "centering": false,
            "max_frames": 1,
            "park_on_finish": false
        }),
    );
    let tools = MockTools::new(|_, tool, _| match tool {
        "unpark" | "set_tracking" | "start_cooldown" | "start_warmup" | "slew" | "set_filter"
        | "record_exposure" => Ok(json!({})),
        "move_rotator" => Err(ToolCallError::Failed("rotator jammed".to_owned())),
        "get_next_target" => Ok(planned_recommendation(json!("Red"), json!(120))),
        "capture" => Ok(json!({ "image_path": "/tmp/light.fits", "document_id": "doc-1" })),
        "get_train_info" => Ok(main_train_info()),
        other => panic!("unexpected tool call `{other}`"),
    });
    let dir = tempfile::tempdir().unwrap();
    let (outcome, _) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    let calls = tools.calls();
    assert!(calls.iter().any(|(name, _)| name == "move_rotator"));
    assert!(
        calls.iter().any(|(name, _)| name == "capture"),
        "the capture must still happen after a failed rotator move"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_falls_back_to_the_exposure_duration_parameter_without_a_plan() {
    // A target without `exposures[]` recommends with a null plan; the
    // capture falls back to `params.exposure_duration` (default 300s) and no
    // filter change happens.
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let params = deep_sky_params(
        &doc,
        json!({
            "focus": false,
            "centering": false,
            "max_frames": 1,
            "park_on_finish": false
        }),
    );
    let tools = MockTools::new(|_, tool, _| match tool {
        "unpark" | "set_tracking" | "start_cooldown" | "start_warmup" | "slew"
        | "record_exposure" => Ok(json!({})),
        "get_next_target" => Ok(planned_recommendation(Value::Null, Value::Null)),
        "capture" => Ok(json!({ "image_path": "/tmp/light.fits", "document_id": "doc-1" })),
        "get_train_info" => Ok(main_train_info()),
        other => panic!("unexpected tool call `{other}`"),
    });
    let dir = tempfile::tempdir().unwrap();
    let (outcome, _) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    let calls = tools.calls();
    assert!(
        !calls.iter().any(|(name, _)| name == "set_filter"),
        "no plan filter and no filter parameter ⇒ no set_filter call"
    );
    let capture = calls
        .iter()
        .find(|(name, _)| name == "capture")
        .expect("capture must be called");
    assert_eq!(capture.1["duration"], "300s");
}

#[tokio::test]
async fn test_golden_deep_sky_respects_an_unfiltered_plan_over_the_filter_parameter() {
    // A plan whose first entry is explicitly unfiltered (filter null,
    // duration_secs set) must image unfiltered — the `filter`
    // parameter is a fallback for a *missing* plan, not a default the
    // plan merges with. Falling back here would force a filter change
    // the plan deliberately avoided.
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let params = deep_sky_params(
        &doc,
        json!({
            "focus": false,
            "centering": false,
            "filter": "Red",
            "max_frames": 1,
            "park_on_finish": false
        }),
    );
    let tools = MockTools::new(|_, tool, _| match tool {
        "unpark" | "set_tracking" | "start_cooldown" | "start_warmup" | "slew"
        | "record_exposure" => Ok(json!({})),
        "get_next_target" => Ok(planned_recommendation(Value::Null, json!(60))),
        "capture" => Ok(json!({ "image_path": "/tmp/light.fits", "document_id": "doc-1" })),
        "get_train_info" => Ok(main_train_info()),
        other => panic!("unexpected tool call `{other}`"),
    });
    let dir = tempfile::tempdir().unwrap();
    let (outcome, _) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    let calls = tools.calls();
    assert!(
        !calls.iter().any(|(name, _)| name == "set_filter"),
        "an explicitly unfiltered plan must not fall back to params.filter"
    );
    let capture = calls
        .iter()
        .find(|(name, _)| name == "capture")
        .expect("capture must be called");
    assert_eq!(capture.1["duration"], "1m");
}

#[tokio::test]
async fn test_golden_deep_sky_captures_at_the_goals_binning_and_camera_settings() {
    // A goal counts only the frames taken at its binning and in its
    // readout mode, gain and offset, so the light frame is captured at
    // the ones the planner's exposure object names.
    let recommendation = with_goal_settings(
        planned_recommendation(json!("Red"), json!(120)),
        json!({
            "binning": "2x2",
            "readout_mode": "High Gain Mode 16BIT",
            "gain": 30,
            "offset": 10
        }),
    );

    assert_eq!(
        light_frame_capture_settings(recommendation).await,
        json!({
            "binning": "2x2",
            "readout_mode": "High Gain Mode 16BIT",
            "gain": 30,
            "offset": 10
        })
    );
}

#[tokio::test]
async fn test_golden_deep_sky_passes_a_camera_setting_the_goal_leaves_unset_as_null() {
    // rp's planner omits a setting the goal leaves unset; the capture
    // carries it as null, which leaves the camera at what it is.
    let recommendation = with_goal_settings(
        planned_recommendation(json!("Red"), json!(120)),
        json!({ "binning": "2x2" }),
    );

    assert_eq!(
        light_frame_capture_settings(recommendation).await,
        json!({ "binning": "2x2", "readout_mode": null, "gain": null, "offset": null })
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_pass_with_no_plan_passes_no_binning_or_camera_setting() {
    // No plan, no goal to take the frame for: capture takes its 1x1
    // default and leaves the camera's settings alone.
    assert_eq!(
        light_frame_capture_settings(planned_recommendation(Value::Null, Value::Null)).await,
        json!({ "binning": null, "readout_mode": null, "gain": null, "offset": null })
    );
}

#[tokio::test]
async fn test_golden_deep_sky_fails_before_the_slew_when_the_train_has_no_filter_wheel() {
    // A filter arriving in the planner's exposure plan for a wheelless
    // train must fail the session loudly instead of silently imaging
    // unfiltered: rp's train-addressed set_filter errors on each of its
    // three attempts, the call is not try-wrapped, and the filter change
    // precedes acquisition.
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let params = deep_sky_params(
        &doc,
        json!({
            "focus": false,
            "centering": false,
            "max_frames": 1,
            "park_on_finish": false
        }),
    );
    let tools = MockTools::new(|_, tool, _| match tool {
        "unpark" | "set_tracking" | "start_cooldown" | "start_warmup" => Ok(json!({})),
        "get_next_target" => Ok(planned_recommendation(json!("Red"), json!(120))),
        "set_filter" => Err(ToolCallError::Failed(
            "train 'main' has no filter wheel".to_owned(),
        )),
        // The retries' back-off moves the mock clock past the meridian
        // poll's interval, so the poll comes due.
        "get_meridian_status" => Ok(json!({ "time_to_flip_seconds": null })),
        "get_train_info" => Ok(main_train_info()),
        other => panic!("unexpected tool call `{other}` after the failed filter change"),
    });
    let dir = tempfile::tempdir().unwrap();
    let (outcome, _) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

    let error = failure(outcome);
    assert!(
        error.message.contains("train 'main' has no filter wheel"),
        "{}",
        error.message
    );
    let names: Vec<String> = tools
        .call_names()
        .into_iter()
        .filter(|name| name != "get_meridian_status")
        .collect();
    assert_eq!(
        names,
        vec![
            "get_train_info", // the cover's read: this train names no cover calibrator
            "start_cooldown",
            "get_next_target",
            "set_filter",
            "set_filter",
            "set_filter",
            "start_warmup"
        ],
        "the failure must land before the slew — a target the rig \
         cannot filter for must not move the mount; the finally still \
         warms the camera"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_ends_the_session_when_the_planner_says_end_of_session() {
    // The planner owns dawn: an `end_of_session` reason ends
    // the session on the spot — no frames-captured heuristic, no slew,
    // no capture, no 5-minute wait.
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let params = deep_sky_params(
        &doc,
        json!({
            "focus": false,
            "centering": false,
            "max_frames": 1,
            "park_on_finish": false
        }),
    );
    let tools = MockTools::new(|_, tool, _| match tool {
        "unpark" | "set_tracking" | "start_cooldown" | "start_warmup" => Ok(json!({})),
        "get_next_target" => Ok(json!({
            "target": null,
            "reason": "end_of_session",
            "exposure": null
        })),
        "get_train_info" => Ok(main_train_info()),
        other => panic!("unexpected tool call `{other}` after end_of_session"),
    });
    let dir = tempfile::tempdir().unwrap();
    let (outcome, _) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        tools.call_names(),
        vec![
            "get_train_info", // the cover's read: this train names no cover calibrator
            "start_cooldown",
            "get_next_target",
            "start_warmup"
        ],
        "end_of_session must terminate the dispatch loop immediately"
    );
}

/// The golden document run on a rig with no wheel, guider or cover whose
/// `get_cooling_status` answers `cooling` in turn, then a held rung. The
/// planner names M31 until it has been asked `passes` times, then ends
/// the session.
struct CoolerRun {
    tools: MockTools,
    outcome: RunOutcome,
    session: Value,
    sleeps: Vec<Duration>,
}

async fn run_with_cooling(
    dir: &tempfile::TempDir,
    cooling: Vec<Result<Value, ToolCallError>>,
    passes: usize,
    overrides: Value,
) -> CoolerRun {
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let mut params = json!({ "focus": false, "centering": false, "park_on_finish": false });
    params
        .as_object_mut()
        .unwrap()
        .extend(overrides.as_object().unwrap().clone());
    // The engine adds `_recovery` itself, past the parameters' binding.
    let recovery = params.as_object_mut().unwrap().remove("_recovery");
    let mut params = deep_sky_params(&doc, params);
    if let Some(recovery) = recovery {
        params["_recovery"] = recovery;
    }
    let asked = Mutex::new(0);
    let tools = MockTools::new(move |_, tool, _| match tool {
        "unpark" | "set_tracking" | "start_cooldown" | "start_warmup" | "slew"
        | "record_exposure" => Ok(json!({})),
        "get_next_target" => {
            let mut asked = asked.lock().unwrap();
            *asked += 1;
            if *asked > passes {
                return Ok(json!({ "target": null, "reason": "end_of_session", "exposure": null }));
            }
            Ok(planned_recommendation(Value::Null, json!(60)))
        }
        "capture" => Ok(json!({ "image_path": "/tmp/light.fits", "document_id": "doc-1" })),
        "focus_train" => Ok(focus_result(json!(5.0))),
        "get_train_info" => Ok(main_train_info()),
        "get_meridian_status" => Ok(json!({ "side_of_pier": "east", "flip_state": null })),
        other => panic!("unexpected tool call `{other}`"),
    })
    .with_cooling(cooling);
    let clock = MockClock::new();
    let (outcome, session) = run_in(dir, &doc, &params, &tools, &clock).await;
    CoolerRun {
        tools,
        outcome,
        session,
        sleeps: clock.sleeps(),
    }
}

/// The first target is acquired, focus included, while the sensor cools;
/// only the light frame waits, and a pass that takes no frame counts
/// none toward the next refocus.
#[tokio::test]
async fn test_golden_deep_sky_holds_the_light_frame_while_the_cooldown_runs() {
    let dir = tempfile::tempdir().unwrap();
    let run = run_with_cooling(
        &dir,
        vec![
            Ok(cooler_reads("cooling")),
            Ok(cooler_reads("cooling")),
            Ok(cooler_reads("holding")),
        ],
        10,
        json!({ "max_frames": 1, "focus": true, "refocus_every": 1 }),
    )
    .await;

    assert_eq!(run.outcome, RunOutcome::Completed);
    let names: Vec<String> = run
        .tools
        .call_names()
        .into_iter()
        .filter(|name| name != "get_meridian_status" && name != "get_train_info")
        .collect();
    assert_eq!(
        names,
        [
            "start_cooldown",
            "get_next_target",
            "unpark",
            "set_tracking",
            "slew",
            "focus_train",
            "get_next_target",
            "get_next_target",
            "capture",
            "record_exposure",
            "start_warmup"
        ]
    );
    assert_eq!(run.sleeps, vec![Duration::from_secs(10); 2]);
    assert_eq!(
        run.tools.cooling_reads(),
        vec![json!({ "train_id": "main" }); 3]
    );
    assert_eq!(run.session["frames_since_focus"].as_f64(), Some(1.0));
}

#[tokio::test]
async fn test_golden_deep_sky_asks_about_the_cooler_no_more_once_it_holds() {
    let dir = tempfile::tempdir().unwrap();
    let run = run_with_cooling(&dir, Vec::new(), 10, json!({ "max_frames": 3 })).await;

    assert_eq!(run.outcome, RunOutcome::Completed);
    assert_eq!(calls_to(&run.tools, "capture").len(), 3);
    assert_eq!(run.tools.cooling_reads().len(), 1);
    assert_eq!(run.sleeps, Vec::<Duration>::new());
}

/// A camera rp is not cooling will not get colder for waiting, and a
/// status that cannot be read says nothing of when it would.
#[tokio::test]
async fn test_golden_deep_sky_waits_for_no_cooler_that_is_not_cooling_down() {
    for read in [
        Ok(cooler_reads("off")),
        Ok(cooler_reads("warming")),
        Ok(cooler_reads("unmanaged")),
        Err(ToolCallError::Failed("no such camera".to_owned())),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let run = run_with_cooling(&dir, vec![read.clone()], 10, json!({ "max_frames": 2 })).await;

        assert_eq!(run.outcome, RunOutcome::Completed, "{read:?}");
        assert_eq!(calls_to(&run.tools, "capture").len(), 2, "{read:?}");
        assert_eq!(run.tools.cooling_reads().len(), 1, "{read:?}");
        assert_eq!(run.sleeps, Vec::<Duration>::new(), "{read:?}");
    }
}

#[tokio::test]
async fn test_golden_deep_sky_the_planner_ends_a_session_whose_frames_are_held() {
    let dir = tempfile::tempdir().unwrap();
    let run = run_with_cooling(
        &dir,
        vec![Ok(cooler_reads("cooling")); 10],
        2,
        json!({ "max_frames": 1 }),
    )
    .await;

    assert_eq!(run.outcome, RunOutcome::Completed);
    assert_eq!(calls_to(&run.tools, "capture"), Vec::<Value>::new());
    assert_eq!(run.sleeps.len(), 2);
}

/// The camera may have warmed up while the run was down, so what an
/// earlier start learned of the cooler does not carry over.
#[tokio::test]
async fn test_golden_deep_sky_a_resume_waits_for_the_cooler_again() {
    let dir = tempfile::tempdir().unwrap();
    {
        let mut blackboard = Blackboard::load(dir.path().join("session.json"))
            .await
            .unwrap();
        blackboard
            .set_path(&["cooler_ready".to_owned()], json!(true))
            .unwrap();
        blackboard.persist().await.unwrap();
    }
    let run = run_with_cooling(
        &dir,
        vec![Ok(cooler_reads("cooling")), Ok(cooler_reads("holding"))],
        10,
        json!({ "max_frames": 1, "_recovery": { "reason": "safety_interruption" } }),
    )
    .await;

    assert_eq!(run.outcome, RunOutcome::Completed);
    assert_eq!(run.tools.cooling_reads().len(), 2);
    assert_eq!(run.sleeps, [Duration::from_secs(10)]);
}

/// A run the night starts names its night: the night's end warms the
/// camera after its end runs, so the run's `finally` leaves it cooling.
#[tokio::test]
async fn test_golden_deep_sky_run_by_a_night_leaves_the_camera_cooling() {
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let params = deep_sky_params(
        &doc,
        json!({
            "focus": false,
            "centering": false,
            "max_frames": 1,
            "park_on_finish": false,
            "night": "2026-12-20"
        }),
    );
    let tools = MockTools::new(|_, tool, _| match tool {
        "unpark" | "set_tracking" | "start_cooldown" => Ok(json!({})),
        "get_next_target" => Ok(json!({
            "target": null,
            "reason": "end_of_session",
            "exposure": null
        })),
        "get_train_info" => Ok(main_train_info()),
        other => panic!("unexpected tool call `{other}` in a night's run"),
    });
    let dir = tempfile::tempdir().unwrap();
    let (outcome, _) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        tools.call_names(),
        vec!["get_train_info", "start_cooldown", "get_next_target"],
        "no start_warmup in a night's run"
    );
}

/// The imaging train's cover as `rp` reports it: `get_train_info` names
/// the train's cover calibrator, `get_cover_state` answers `cover_state`,
/// each `open_cover` takes the next of `opens`, and `close_cover`
/// succeeds. The planner names a plan-less target, so with
/// [`cover_params`]' budget of one frame the run makes the start's steps,
/// one acquisition, whose unpark follows them, one frame and the end's
/// close.
fn cover_tools(
    cover_state: Result<Value, ToolCallError>,
    opens: Vec<Result<Value, ToolCallError>>,
) -> MockTools {
    let opens = Mutex::new(VecDeque::from(opens));
    MockTools::new(move |_, tool, _| match tool {
        "unpark" | "set_tracking" | "start_cooldown" | "start_warmup" | "slew"
        | "record_exposure" => Ok(json!({})),
        "get_next_target" => Ok(planned_recommendation(Value::Null, Value::Null)),
        "capture" => Ok(json!({ "image_path": "/tmp/light.fits", "document_id": "doc-1" })),
        "get_train_info" => Ok(json!({
            "train_id": "main",
            "camera_id": "main-cam",
            "calibrator_id": "flat-panel"
        })),
        "get_cover_state" => cover_state.clone(),
        // The meridian poll trigger's call, made on its interval whatever
        // its gates say: a mount east of the meridian.
        "get_meridian_status" => Ok(json!({ "side_of_pier": "east", "flip_state": null })),
        "open_cover" => opens
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected open_cover call"),
        "close_cover" => Ok(cover_closed()),
        other => panic!("unexpected tool call `{other}`"),
    })
}

fn cover_state(state: &str) -> Value {
    json!({ "calibrator_id": "flat-panel", "trains": ["main"], "cover_state": state })
}

fn cover_opened() -> Value {
    json!({ "calibrator_id": "flat-panel", "trains": ["main"], "status": "open" })
}

fn cover_closed() -> Value {
    json!({ "calibrator_id": "flat-panel", "trains": ["main"], "status": "closed" })
}

fn cover_params(doc: &Document) -> Value {
    deep_sky_params(
        doc,
        json!({
            "focus": false,
            "centering": false,
            "max_frames": 1,
            "park_on_finish": false
        }),
    )
}

#[tokio::test]
async fn test_golden_deep_sky_opens_a_closed_cover_before_it_unparks() {
    // rp's unsafe transition closes every cover and opens none again,
    // so the start, a resume's included, opens the imaging train's.
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let tools = cover_tools(Ok(cover_state("Closed")), vec![Ok(cover_opened())]);
    let dir = tempfile::tempdir().unwrap();
    let (outcome, _) = run_in(&dir, &doc, &cover_params(&doc), &tools, &MockClock::new()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        tools.call_names(),
        vec![
            "get_train_info",
            "get_cover_state",
            "open_cover",
            "start_cooldown",
            "get_next_target",
            "unpark",
            "set_tracking",
            "slew",
            "capture",
            "record_exposure",
            "start_warmup",
            // The run's end closes the cover it opened.
            "close_cover"
        ]
    );
    let train = json!({ "train_id": "main" });
    assert_eq!(calls_to(&tools, "get_cover_state"), vec![train.clone()]);
    assert_eq!(
        calls_to(&tools, "open_cover"),
        vec![train.clone()],
        "the cover is opened by its train"
    );
    assert_eq!(
        calls_to(&tools, "close_cover"),
        vec![train],
        "and closed by it"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_leaves_an_open_or_absent_cover_alone() {
    // An open cover needs nothing, and a panel with no cover cannot be
    // opened: rp's open_cover sends OpenCover whatever the state.
    for state in ["Open", "NotPresent"] {
        let doc = make_doc(crate::document::corpus::golden_deep_sky());
        let tools = cover_tools(Ok(cover_state(state)), vec![]);
        let dir = tempfile::tempdir().unwrap();
        let (outcome, _) = run_in(&dir, &doc, &cover_params(&doc), &tools, &MockClock::new()).await;

        assert_eq!(outcome, RunOutcome::Completed, "cover {state}");
        assert_eq!(
            &tools.call_names()[..3],
            ["get_train_info", "get_cover_state", "start_cooldown"],
            "a cover reading {state} is not opened"
        );
        // The run's end closes an open cover, and a panel with no cover
        // has nothing to close.
        let closes = usize::from(state == "Open");
        assert_eq!(
            calls_to(&tools, "close_cover").len(),
            closes,
            "cover {state}: {:?}",
            tools.call_names()
        );
    }
}

#[tokio::test]
async fn test_golden_deep_sky_opens_a_cover_it_cannot_read_once_and_goes_on() {
    // A calibrator rp holds no session with was skipped by the unsafe
    // transition too, so its open is tried once and its failure ends
    // nothing; a cover whose read alone fails is reopened by it.
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let not_connected = || {
        Err(ToolCallError::Failed(
            "calibrator 'flat-panel' is not connected".to_owned(),
        ))
    };
    let tools = cover_tools(not_connected(), vec![not_connected()]);
    let clock = MockClock::new();
    let dir = tempfile::tempdir().unwrap();
    let (outcome, _) = run_in(&dir, &doc, &cover_params(&doc), &tools, &clock).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        &tools.call_names()[..4],
        [
            "get_train_info",
            "get_cover_state",
            "open_cover",
            "start_cooldown"
        ],
        "one open, no retry, and the run goes on"
    );
    assert_eq!(clock.sleeps(), Vec::<Duration>::new(), "no retry backoff");
}

#[tokio::test]
async fn test_golden_deep_sky_fails_before_the_unpark_when_a_closed_cover_will_not_open() {
    // Every frame through a closed cover would be dark: three attempts
    // 30 s apart, then the run fails with the mount still parked, and the
    // try's finally warms the camera, which a resume's earlier start may
    // have cooled.
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let stuck = || Err(ToolCallError::Failed("cover did not open".to_owned()));
    let tools = cover_tools(Ok(cover_state("Closed")), vec![stuck(), stuck(), stuck()]);
    let clock = MockClock::new();
    let dir = tempfile::tempdir().unwrap();
    let (outcome, _) = run_in(&dir, &doc, &cover_params(&doc), &tools, &clock).await;

    let error = failure(outcome);
    assert_eq!(error.instruction_id.as_deref(), Some("open-cover-call"));
    assert_eq!(error.tool.as_deref(), Some("open_cover"));
    assert!(error.message.contains("cover did not open"), "{error:?}");
    // The meridian poll trigger reads on its interval, which the
    // backoffs pass; a read moves nothing.
    let names: Vec<String> = tools
        .call_names()
        .into_iter()
        .filter(|name| name != "get_meridian_status")
        .collect();
    assert_eq!(
        names,
        vec![
            "get_train_info",
            "get_cover_state",
            "open_cover",
            "open_cover",
            "open_cover",
            "start_warmup",
            // A failed run's end closes the cover too, whatever the
            // failed opens left it at.
            "close_cover"
        ],
        "the camera warms, and nothing moves after a cover that will not open"
    );
    assert_eq!(
        clock.sleeps(),
        vec![Duration::from_secs(30), Duration::from_secs(30)]
    );
}

#[tokio::test]
async fn test_golden_sky_flat_opens_a_closed_cover_before_it_unparks() {
    let doc = make_doc(crate::document::corpus::golden_sky_flat());
    let params = sky_flat_params(&doc, json!({ "filters": [{ "name": "L", "count": 1 }] }));
    let tools = MockTools::new(|_, tool, _| match tool {
        "get_train_info" => Ok(json!({
            "train_id": "main",
            "camera_id": "cam",
            "calibrator_id": "flat-panel"
        })),
        "get_camera_info" => Ok(json!({
            "camera_id": "cam",
            "max_adu": 65535,
            "exposure_min": "1ms",
            "exposure_max": "60s"
        })),
        "get_cover_state" => Ok(cover_state("Closed")),
        "open_cover" => Ok(cover_opened()),
        "get_local_sidereal_time" => Ok(json!({ "lst_hours": 23.75 })),
        "capture" => Ok(json!({ "image_path": "/tmp/flat.fits", "document_id": "doc-1" })),
        "compute_image_stats" => Ok(json!({ "median_adu": 32767 })),
        _ => Ok(json!({ "status": "ok" })),
    });
    let dir = tempfile::tempdir().unwrap();
    let (outcome, _) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        &tools.call_names()[..6],
        [
            "get_train_info",
            "get_camera_info",
            "get_train_info",
            "get_cover_state",
            "open_cover",
            "unpark"
        ],
        "the cover opens before the pointing steps"
    );
    assert_eq!(
        calls_to(&tools, "open_cover"),
        vec![json!({ "train_id": "main" })]
    );
}

/// The sky-flat document's tools for an imaging train whose cover
/// calibrator `get_train_info` names: `get_cover_state` reads `state`,
/// `open_cover` succeeds, `close_cover` answers `close`, `start_cooldown`
/// answers `cooldown`, and every frame lands in the band.
fn sky_flat_covered_tools(
    state: &'static str,
    close: Result<Value, ToolCallError>,
    cooldown: Result<Value, ToolCallError>,
) -> MockTools {
    MockTools::new(move |_, tool, _| match tool {
        "get_train_info" => Ok(json!({
            "train_id": "main",
            "camera_id": "cam",
            "calibrator_id": "flat-panel"
        })),
        "get_camera_info" => Ok(json!({
            "camera_id": "cam",
            "max_adu": 65535,
            "exposure_min": "1ms",
            "exposure_max": "60s"
        })),
        "get_cover_state" => Ok(cover_state(state)),
        "open_cover" => Ok(cover_opened()),
        "close_cover" => close.clone(),
        "start_cooldown" => cooldown.clone(),
        "get_local_sidereal_time" => Ok(json!({ "lst_hours": 23.75 })),
        "capture" => Ok(json!({ "image_path": "/tmp/flat.fits", "document_id": "doc-1" })),
        "compute_image_stats" => Ok(json!({ "median_adu": 32767 })),
        "unpark" | "set_tracking" | "slew" | "park" | "set_filter" | "start_warmup" => {
            Ok(json!({ "status": "ok" }))
        }
        other => panic!("unexpected tool call `{other}`"),
    })
}

/// The tail of a run's calls from its `park` on.
fn calls_from_the_park(tools: &MockTools) -> Vec<String> {
    let names = tools.call_names();
    let park = names
        .iter()
        .rposition(|name| name == "park")
        .unwrap_or_else(|| panic!("no park among {names:?}"));
    names[park..].to_vec()
}

#[tokio::test]
async fn test_golden_sky_flat_closes_the_cover_after_the_park_and_the_warm_up() {
    let doc = make_doc(crate::document::corpus::golden_sky_flat());
    let params = sky_flat_params(&doc, json!({ "filters": [{ "name": "L", "count": 1 }] }));
    let tools = sky_flat_covered_tools("Closed", Ok(cover_closed()), Ok(json!({})));
    let dir = tempfile::tempdir().unwrap();
    let (outcome, _) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        calls_from_the_park(&tools),
        ["park", "start_warmup", "close_cover"]
    );
    assert_eq!(
        calls_to(&tools, "close_cover"),
        vec![json!({ "train_id": "main" })],
        "the cover is closed by its train"
    );
}

#[tokio::test]
async fn test_golden_sky_flat_run_by_a_night_closes_the_cover_after_the_park() {
    let doc = make_doc(crate::document::corpus::golden_sky_flat());
    let params = sky_flat_params(
        &doc,
        json!({ "filters": [{ "name": "L", "count": 1 }], "night": "2026-12-22" }),
    );
    let tools = sky_flat_covered_tools("Open", Ok(cover_closed()), Ok(json!({})));
    let dir = tempfile::tempdir().unwrap();
    let (outcome, _) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        calls_from_the_park(&tools),
        ["park", "close_cover"],
        "no warm-up in a night's run, and the cover closed all the same"
    );
}

#[tokio::test]
async fn test_golden_sky_flat_a_failed_run_closes_the_cover() {
    let doc = make_doc(crate::document::corpus::golden_sky_flat());
    let params = sky_flat_params(&doc, json!({}));
    let tools = sky_flat_covered_tools(
        "Closed",
        Ok(cover_closed()),
        Err(ToolCallError::Failed("the cooler refused".to_owned())),
    );
    let dir = tempfile::tempdir().unwrap();
    let (outcome, _) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

    assert_eq!(failure(outcome).tool.as_deref(), Some("start_cooldown"));
    let names = tools.call_names();
    assert_eq!(
        &names[names.len() - 2..],
        ["start_warmup", "close_cover"],
        "{names:?}"
    );
}

#[tokio::test]
async fn test_golden_sky_flat_a_panel_with_no_cover_is_not_closed() {
    let doc = make_doc(crate::document::corpus::golden_sky_flat());
    let params = sky_flat_params(&doc, json!({ "filters": [{ "name": "L", "count": 1 }] }));
    let tools = sky_flat_covered_tools("NotPresent", Ok(cover_closed()), Ok(json!({})));
    let dir = tempfile::tempdir().unwrap();
    let (outcome, _) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(calls_from_the_park(&tools), ["park", "start_warmup"]);
}

#[tokio::test]
async fn test_golden_sky_flat_a_failed_close_at_the_runs_end_fails_nothing() {
    let doc = make_doc(crate::document::corpus::golden_sky_flat());
    let params = sky_flat_params(&doc, json!({ "filters": [{ "name": "L", "count": 1 }] }));
    let tools = sky_flat_covered_tools(
        "Open",
        Err(ToolCallError::Failed(
            "the cover did not close within 60 s".to_owned(),
        )),
        Ok(json!({})),
    );
    let dir = tempfile::tempdir().unwrap();
    let (outcome, _) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        calls_from_the_park(&tools),
        ["park", "start_warmup", "close_cover"]
    );
}

#[tokio::test]
async fn test_golden_deep_sky_two_acquisitions_in_a_row_whose_unpark_fails_warm_the_camera() {
    // The start has begun the cooldown: the acquisition's unpark sits in
    // the try whose finally warms the camera, so a run that fails there,
    // at its second acquisition, warms it too. A failed unpark leaves
    // the mount still, so nothing is aborted.
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let tools = MockTools::new(|_, tool, _| match tool {
        "get_train_info" => Ok(main_train_info()),
        "start_cooldown" | "start_warmup" => Ok(json!({})),
        "get_next_target" => Ok(planned_recommendation(Value::Null, Value::Null)),
        "unpark" => Err(ToolCallError::Failed("the mount refused".to_owned())),
        "get_meridian_status" => Ok(json!({ "side_of_pier": "east", "flip_state": null })),
        other => panic!("unexpected tool call `{other}`"),
    });
    let dir = tempfile::tempdir().unwrap();
    let (outcome, _) = run_in(&dir, &doc, &cover_params(&doc), &tools, &MockClock::new()).await;

    assert_eq!(
        failure(outcome).message,
        "tool `unpark` failed: the mount refused"
    );
    assert_eq!(
        tools.call_names(),
        vec![
            "get_train_info",
            "start_cooldown",
            "get_next_target",
            "unpark",
            "get_next_target",
            "unpark",
            "start_warmup"
        ],
        "the second failed acquisition warms the camera"
    );
}

#[tokio::test]
async fn test_golden_sky_flat_a_start_whose_cooldown_fails_warms_the_camera() {
    let doc = make_doc(crate::document::corpus::golden_sky_flat());
    let params = sky_flat_params(&doc, json!({}));
    let tools = MockTools::new(|_, tool, _| match tool {
        "get_train_info" => Ok(json!({ "train_id": "main", "camera_id": "cam" })),
        "get_camera_info" => Ok(json!({
            "camera_id": "cam",
            "max_adu": 65535,
            "exposure_min": "1ms",
            "exposure_max": "60s"
        })),
        "start_cooldown" => Err(ToolCallError::Failed("the cooler refused".to_owned())),
        "unpark" | "set_tracking" | "start_warmup" => Ok(json!({ "status": "ok" })),
        other => panic!("unexpected tool call `{other}`"),
    });
    let dir = tempfile::tempdir().unwrap();
    let (outcome, _) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

    assert_eq!(failure(outcome).tool.as_deref(), Some("start_cooldown"));
    assert_eq!(
        tools.call_names().last().map(String::as_str),
        Some("start_warmup"),
        "the failed start warms the camera"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_follows_plan_rotation_and_records_each_frame() {
    // The planner rotates within a target's plan as recorded
    // goals complete. Pass 1 recommends Red@120s, pass 2 Blue@60s on
    // the SAME target, pass 3 end_of_session. The document must
    // re-derive filter/duration on every pass — the filter changes
    // mid-target with no re-slew — and record each light frame with
    // the filter it was actually taken through.
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let params = deep_sky_params(
        &doc,
        json!({
            "focus": false,
            "centering": false,
            "max_frames": 0,
            "park_on_finish": false
        }),
    );
    let planner_calls = std::sync::Arc::new(Mutex::new(0u32));
    let counter = planner_calls.clone();
    let tools = MockTools::new(move |_, tool, _| match tool {
        "unpark" | "set_tracking" | "start_cooldown" | "start_warmup" | "slew" | "set_filter"
        | "record_exposure" => Ok(json!({})),
        "capture" => Ok(json!({ "image_path": "/tmp/light.fits", "document_id": "doc-1" })),
        "get_next_target" => {
            let mut n = counter.lock().unwrap();
            *n += 1;
            match *n {
                1 => Ok(planned_recommendation(json!("Red"), json!(120))),
                2 => Ok(planned_recommendation(json!("Blue"), json!(60))),
                _ => Ok(json!({
                    "target": null,
                    "reason": "end_of_session",
                    "exposure": null
                })),
            }
        }
        "get_train_info" => Ok(main_train_info()),
        other => panic!("unexpected tool call `{other}`"),
    });
    let dir = tempfile::tempdir().unwrap();
    let (outcome, _) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        tools.call_names(),
        vec![
            "get_train_info", // the cover's read: this train names no cover calibrator
            "start_cooldown",
            // Pass 1: new filter + new target.
            "get_next_target",
            "set_filter",
            "unpark",
            "set_tracking",
            "slew",
            "capture",
            "record_exposure",
            // Pass 2: the plan rotated — filter change only, no slew.
            "get_next_target",
            "set_filter",
            "capture",
            "record_exposure",
            // Pass 3: every goal met.
            "get_next_target",
            // The finally warms the camera however the run ended.
            "start_warmup",
        ],
        "plan rotation must change the filter without re-acquiring the target"
    );
    let calls = tools.calls();
    let set_filters: Vec<&Value> = calls
        .iter()
        .filter(|(name, _)| name == "set_filter")
        .map(|(_, args)| &args["filter_name"])
        .collect();
    assert_eq!(set_filters, [&json!("Red"), &json!("Blue")]);
    let recorded: Vec<(&Value, &Value)> = calls
        .iter()
        .filter(|(name, _)| name == "record_exposure")
        .map(|(_, args)| (&args["target"], &args["filter"]))
        .collect();
    assert_eq!(
        recorded,
        [
            (&json!("M31"), &json!("Red")),
            (&json!("M31"), &json!("Blue"))
        ],
        "each frame must be recorded with the filter it was taken through"
    );
}

/// What a plan-turn test scripts.
struct PlanTurnScript {
    /// `get_next_target`'s answers in call order; past the last, the
    /// planner ends the session.
    planner: Vec<Value>,
    /// `focus_train`'s answers in call order; past the last, [`main_walk`].
    focus: Vec<Result<Value, ToolCallError>>,
    /// Events pushed while the n-th call (from 1) of a tool is in flight:
    /// `(tool, n, event, payload)`.
    events_during: Vec<(&'static str, usize, &'static str, Value)>,
}

impl PlanTurnScript {
    /// A target whose plan turns within the target: Red@120s, then
    /// Blue@60s on the same target, then the end of the session.
    fn red_then_blue(focus: Vec<Result<Value, ToolCallError>>) -> Self {
        Self {
            planner: vec![
                planned_recommendation(json!("Red"), json!(120)),
                planned_recommendation(json!("Blue"), json!(60)),
            ],
            focus,
            events_during: Vec::new(),
        }
    }
}

fn plan_turn_tools(script: PlanTurnScript) -> (MockTools, EventIntake) {
    let (tx, rx) = tokio::sync::mpsc::channel(64);
    let planner = Mutex::new(VecDeque::from(script.planner));
    let focus = Mutex::new(VecDeque::from(script.focus));
    let calls_per_tool = Mutex::new(std::collections::HashMap::<String, usize>::new());
    let tools = MockTools::new(move |_, tool, _| {
        let n = {
            let mut calls = calls_per_tool.lock().unwrap();
            let count = calls.entry(tool.to_owned()).or_insert(0);
            *count += 1;
            *count
        };
        for (during, at, event, payload) in &script.events_during {
            if *during == tool && *at == n {
                tx.try_send(EngineEvent {
                    event: (*event).to_owned(),
                    payload: payload.clone(),
                })
                .expect("the intake must accept the event");
            }
        }
        match tool {
            "unpark" | "set_tracking" | "start_cooldown" | "start_warmup" | "slew"
            | "set_filter" | "center_on_target" | "record_exposure" | "park" => Ok(json!({})),
            "get_train_info" => Ok(main_train_info()),
            "get_meridian_status" => Ok(json!({ "time_to_flip_seconds": null })),
            "capture" => Ok(json!({ "image_path": "/tmp/light.fits", "document_id": "doc-1" })),
            "focus_train" => focus
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Ok(main_walk())),
            "get_next_target" => Ok(planner.lock().unwrap().pop_front().unwrap_or_else(|| {
                json!({
                    "target": null,
                    "reason": "end_of_session",
                    "exposure": null
                })
            })),
            other => panic!("unexpected tool call `{other}`"),
        }
    });
    (tools, EventIntake::new(rx))
}

/// Run the golden document against [`plan_turn_tools`] with focus on,
/// centering off and no frame budget, `overrides` on top.
async fn run_plan_turn(script: PlanTurnScript, overrides: Value) -> (MockTools, RunOutcome, Value) {
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let mut supplied = json!({
        "focus": true,
        "centering": false,
        "max_frames": 0,
        "park_on_finish": false
    });
    if let (Some(base), Some(extra)) = (supplied.as_object_mut(), overrides.as_object()) {
        for (k, v) in extra {
            base.insert(k.clone(), v.clone());
        }
    }
    let params = deep_sky_params(&doc, supplied);
    let (tools, events) = plan_turn_tools(script);
    let (outcome, session) = run_params_with_events(&doc, &params, &tools, events).await;
    (tools, outcome, session)
}

#[tokio::test]
async fn test_golden_deep_sky_names_the_target_it_is_imaging_to_the_planner() {
    // rp's planner holds the current target while it stays in the
    // transit tie band (rp.md § Decision Logic), and learns it from
    // the call: nothing before the first acquisition, then the target
    // the run acquired.
    let (tools, outcome, _) = run_plan_turn(
        PlanTurnScript::red_then_blue(vec![Ok(main_walk()), Ok(second_main_walk())]),
        json!({}),
    )
    .await;

    assert_eq!(outcome, RunOutcome::Completed);
    let current: Vec<Value> = calls_to(&tools, "get_next_target")
        .iter()
        .map(|args| args["current_target"].clone())
        .collect();
    assert_eq!(current, vec![Value::Null, json!("M31"), json!("M31")]);
}

#[tokio::test]
async fn test_golden_deep_sky_names_its_own_exposure_to_the_planner_as_the_fallback() {
    // rp judges a target with no goals by the exposure the run takes for
    // it, its `filter` and `exposure_duration` parameters (rp.md § Moon
    // Avoidance → Which rule a goal takes), so every call names them.
    let (tools, outcome, _) = run_plan_turn(
        PlanTurnScript::red_then_blue(vec![Ok(main_walk()), Ok(second_main_walk())]),
        json!({ "filter": "Ha", "exposure_duration": "600s" }),
    )
    .await;

    assert_eq!(outcome, RunOutcome::Completed);
    let fallbacks: Vec<Value> = calls_to(&tools, "get_next_target")
        .iter()
        .map(|args| args["fallback_exposure"].clone())
        .collect();
    assert_eq!(fallbacks.len(), 3, "{fallbacks:?}");
    for fallback in fallbacks {
        assert_eq!(fallback, json!({ "filter": "Ha", "duration": "600s" }));
    }
}

#[tokio::test]
async fn test_golden_deep_sky_refocuses_after_a_filter_change_that_keeps_the_target() {
    let (tools, outcome, _) = run_plan_turn(
        PlanTurnScript::red_then_blue(vec![Ok(main_walk()), Ok(second_main_walk())]),
        json!({}),
    )
    .await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        tools.call_names(),
        vec![
            "get_train_info", // the focuser's
            "get_train_info", // the cover's read: this train names no cover calibrator
            "start_cooldown",
            // Pass 1: a filter change on a target change — the
            // acquisition's focus is the only one.
            "get_next_target",
            "set_filter",
            "unpark",
            "set_tracking",
            "slew",
            "focus_train",
            "capture",
            "record_exposure",
            // Pass 2: the plan turned — the new filter is focused before
            // its first frame, with no re-slew.
            "get_next_target",
            "set_filter",
            "focus_train",
            "capture",
            "record_exposure",
            // Pass 3: every goal met.
            "get_next_target",
            "start_warmup",
        ],
    );
    let focus = calls_to(&tools, "focus_train");
    assert_eq!(focus[1]["train_id"], "main");
    assert!(
        focus[1].get("center").is_none(),
        "centering is off, so the call carries no center: {:?}",
        focus[1]
    );
}

#[tokio::test]
async fn test_golden_deep_sky_the_focus_after_a_filter_change_passes_center_when_centering_is_on() {
    let (tools, outcome, _) = run_plan_turn(
        PlanTurnScript::red_then_blue(vec![Ok(main_walk()), Ok(second_main_walk())]),
        json!({ "centering": true }),
    )
    .await;

    assert_eq!(outcome, RunOutcome::Completed);
    let focus = calls_to(&tools, "focus_train");
    assert_eq!(focus.len(), 2, "{focus:?}");
    assert_eq!(
        focus[1]["center"],
        json!({
            "train_id": "main",
            "ra": 0.7,
            "dec": 41,
            "duration": "5s",
            "tolerance_arcsec": 60,
            "max_attempts": 5
        }),
        "the committed target and the centering parameters"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_the_focus_after_a_filter_change_records_its_focus() {
    let (_, outcome, session) = run_plan_turn(
        PlanTurnScript::red_then_blue(vec![Ok(main_walk()), Ok(second_main_walk())]),
        json!({}),
    )
    .await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(session["last_focus_hfr"], json!(1.4));
    assert_eq!(session["last_focus_temperature"], json!(9.5));
    assert_eq!(
        session["frames_since_focus"],
        json!(1.0),
        "the new filter's focus restarts the count before the Blue frame"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_failed_focus_after_a_filter_change_still_takes_the_frame() {
    let (tools, outcome, session) = run_plan_turn(
        PlanTurnScript::red_then_blue(vec![
            Ok(main_walk()),
            Err(ToolCallError::Failed("not_enough_stars".to_owned())),
        ]),
        json!({}),
    )
    .await;

    assert_eq!(outcome, RunOutcome::Completed);
    let names = tools.call_names();
    assert_eq!(
        names[names.len() - 6..],
        [
            "set_filter",
            "focus_train",
            "capture",
            "record_exposure",
            "get_next_target",
            "start_warmup"
        ],
        "the Blue frame follows the failed focus: {names:?}"
    );
    assert_eq!(
        session["last_focus_hfr"],
        json!(1.0),
        "a failed focus records nothing: the acquisition's focus stands"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_the_sweep_after_a_filter_change_wakes_no_imaging_loop_rule() {
    // A probe reading taken during the in-plan sweep, judged against
    // Red's focus, would wake the temperature rule: it is 5 °C from Red's
    // focus. The Blue frame after the sweep is recorded as Blue's HFR
    // baseline, by the rules awake again.
    let script = PlanTurnScript {
        events_during: vec![
            (
                "focus_train",
                2,
                "temperature_changed",
                json!({ "sensor": "main-focuser", "value": 15.0 }),
            ),
            (
                "capture",
                2,
                "frame_measured",
                measured_frame(
                    "blue-1",
                    "main",
                    json!("Light"),
                    json!(5.0),
                    taken_as("Blue", "1m", 29770),
                ),
            ),
        ],
        ..PlanTurnScript::red_then_blue(vec![Ok(main_walk()), Ok(second_main_walk())])
    };
    let (tools, outcome, session) = run_plan_turn(script, json!({})).await;

    assert_eq!(outcome, RunOutcome::Completed);
    let names = tools.call_names();
    assert_eq!(session["baseline_hfr"], json!(5.0), "{session}");
    assert_eq!(
        session["baseline_frame"]["filter"],
        json!("Blue"),
        "{session}"
    );
    assert_eq!(
        calls_to(&tools, "focus_train").len(),
        2,
        "the acquisition's focus and the in-plan one: {names:?}"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_filter_change_with_the_count_due_makes_one_sweep() {
    // refocus_every 1: the count is due after the Red frame, and the
    // pass after it turns to Blue. The focus after the change resets the
    // count, so it stands for the frame-count refocus too.
    let script = PlanTurnScript::red_then_blue(Vec::new());
    let (tools, outcome, _) = run_plan_turn(
        script,
        json!({ "refocus_every": 1, "refocus_hfr_factor": 0 }),
    )
    .await;

    assert_eq!(outcome, RunOutcome::Completed);
    let names = tools.call_names();
    assert_eq!(
        calls_to(&tools, "focus_train").len(),
        2,
        "the acquisition's focus and the in-plan one: {names:?}"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_the_frame_count_sweep_wakes_no_imaging_loop_rule() {
    // A probe reading taken during the frame-count sweep before the
    // third frame, judged against the acquisition's focus, would wake
    // the temperature rule: it is 5 °C from it.
    let script = PlanTurnScript {
        planner: vec![planned_recommendation(json!("Red"), json!(120)); 3],
        focus: Vec::new(),
        events_during: vec![(
            "focus_train",
            2,
            "temperature_changed",
            json!({ "sensor": "main-focuser", "value": 15.0 }),
        )],
    };
    let (tools, outcome, _) = run_plan_turn(
        script,
        json!({ "refocus_every": 2, "refocus_hfr_factor": 0 }),
    )
    .await;

    assert_eq!(outcome, RunOutcome::Completed);
    let names = tools.call_names();
    assert_eq!(
        calls_to(&tools, "focus_train").len(),
        2,
        "the acquisition's focus and the frame-count refocus: {names:?}"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_target_back_after_a_target_less_wait_is_acquired_again_with_its_imaging_loop_rules(
) {
    // M31, a pass with no target above its floor, then M31 again: the
    // wait parked the mount, so the target is acquired again in full,
    // and a probe reading 5 °C from the new acquisition's focus,
    // drained with the frame after it, wakes the temperature rule.
    let script = PlanTurnScript {
        planner: vec![
            planned_recommendation(json!("Red"), json!(120)),
            json!({ "target": null, "reason": "all_below_min_altitude", "exposure": null }),
            planned_recommendation(json!("Red"), json!(120)),
        ],
        focus: Vec::new(),
        events_during: vec![(
            "capture",
            2,
            "temperature_changed",
            json!({ "sensor": "main-focuser", "value": 15.0 }),
        )],
    };
    let (tools, outcome, _) = run_plan_turn(script, json!({ "refocus_hfr_factor": 0 })).await;

    assert_eq!(outcome, RunOutcome::Completed);
    let names: Vec<String> = tools
        .call_names()
        .into_iter()
        .filter(|name| name != "get_meridian_status")
        .collect();
    assert_eq!(
        names,
        vec![
            "get_train_info", // the focuser's
            "get_train_info", // the cover's read: this train names no cover calibrator
            "start_cooldown",
            "get_next_target",
            "set_filter",
            "unpark",
            "set_tracking",
            "slew",
            "focus_train",
            "capture",
            "record_exposure",
            // No target: the mount parks for the wait.
            "get_next_target",
            "park",
            // The target is back, and the mount has left it.
            "get_next_target",
            "unpark",
            "set_tracking",
            "slew",
            "focus_train",
            "capture",
            // The temperature rule, on the probe reading drained with
            // the frame after the acquisition.
            "focus_train",
            "record_exposure",
            "get_next_target",
            "start_warmup",
        ],
    );
}

#[tokio::test]
async fn test_golden_deep_sky_names_no_current_target_to_the_planner_after_a_target_less_wait() {
    // The wait parked the mount off M31, so the pass after it names no
    // current target, and the planner chooses afresh.
    let script = PlanTurnScript {
        planner: vec![
            planned_recommendation(json!("Red"), json!(120)),
            json!({ "target": null, "reason": "all_below_min_altitude", "exposure": null }),
            planned_recommendation(json!("Red"), json!(120)),
        ],
        focus: Vec::new(),
        events_during: Vec::new(),
    };
    let (tools, outcome, _) = run_plan_turn(script, json!({})).await;

    assert_eq!(outcome, RunOutcome::Completed);
    let current: Vec<Value> = calls_to(&tools, "get_next_target")
        .iter()
        .map(|args| args["current_target"].clone())
        .collect();
    assert_eq!(
        current,
        vec![Value::Null, json!("M31"), Value::Null, json!("M31")]
    );
}

/// What a target-less-wait test scripts.
#[derive(Default)]
struct WaitScript {
    /// `get_next_target`'s answers in call order; past the last, the
    /// planner ends the session.
    planner: Vec<Value>,
    /// `park`'s answers in call order; past the last, success.
    parks: Vec<Result<Value, ToolCallError>>,
    /// `stop_guiding`'s answers in call order; past the last, success.
    stops: Vec<Result<Value, ToolCallError>>,
    /// `slew`'s answers in call order; past the last, success.
    slews: Vec<Result<Value, ToolCallError>>,
    /// `abort_slew`'s answers in call order; past the last, success.
    aborts: Vec<Result<Value, ToolCallError>>,
    /// `unpark`'s answers in call order; past the last, success.
    unparks: Vec<Result<Value, ToolCallError>>,
    /// `center_on_target`'s answers in call order; past the last,
    /// success.
    centers: Vec<Result<Value, ToolCallError>>,
    /// `start_guiding`'s answers in call order; past the last, success.
    starts: Vec<Result<Value, ToolCallError>>,
    /// The imaging train's cover: `None` for a train with no cover
    /// calibrator; otherwise `get_train_info` names one, and
    /// `get_cover_state` gives these answers in call order, past the last
    /// a cover reading `Open`.
    cover_states: Option<Vec<Result<Value, ToolCallError>>>,
    /// `close_cover`'s answers in call order; past the last, success.
    closes: Vec<Result<Value, ToolCallError>>,
    /// `open_cover`'s answers in call order; past the last, success.
    opens: Vec<Result<Value, ToolCallError>>,
    /// Events pushed while the n-th call (from 1) of a tool is in
    /// flight: `(tool, n, event, payload)`.
    events_during: Vec<(&'static str, usize, &'static str, Value)>,
}

/// The planner's answer with no target, for `reason`.
fn no_target(reason: &str) -> Value {
    json!({ "target": null, "reason": reason, "exposure": null })
}

/// A plan-less recommendation of the target `name`.
fn plan_less(name: &str) -> Value {
    let mut recommendation = planned_recommendation(Value::Null, Value::Null);
    recommendation["target"]["slug"] = json!(name);
    recommendation["target"]["display_name"] = json!(format!("{name} (display)"));
    recommendation
}

fn wait_tools(script: WaitScript) -> (MockTools, EventIntake) {
    let (tx, rx) = tokio::sync::mpsc::channel(64);
    let planner = Mutex::new(VecDeque::from(script.planner));
    let parks = Mutex::new(VecDeque::from(script.parks));
    let stops = Mutex::new(VecDeque::from(script.stops));
    let slews = Mutex::new(VecDeque::from(script.slews));
    let aborts = Mutex::new(VecDeque::from(script.aborts));
    let unparks = Mutex::new(VecDeque::from(script.unparks));
    let centers = Mutex::new(VecDeque::from(script.centers));
    let starts = Mutex::new(VecDeque::from(script.starts));
    let has_cover = script.cover_states.is_some();
    let cover_states = Mutex::new(VecDeque::from(script.cover_states.unwrap_or_default()));
    let closes = Mutex::new(VecDeque::from(script.closes));
    let opens = Mutex::new(VecDeque::from(script.opens));
    let next = |queue: &Mutex<VecDeque<Result<Value, ToolCallError>>>| {
        queue
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Ok(json!({})))
    };
    let calls_per_tool = Mutex::new(std::collections::HashMap::<String, usize>::new());
    let tools = MockTools::new(move |_, tool, _| {
        let n = {
            let mut calls = calls_per_tool.lock().unwrap();
            let count = calls.entry(tool.to_owned()).or_insert(0);
            *count += 1;
            *count
        };
        for (during, at, event, payload) in &script.events_during {
            if *during == tool && *at == n {
                tx.try_send(EngineEvent {
                    event: (*event).to_owned(),
                    payload: payload.clone(),
                })
                .expect("the intake must accept the event");
            }
        }
        match tool {
            "set_tracking" | "start_cooldown" | "start_warmup" | "record_exposure"
            | "set_filter" | "dither" => Ok(json!({})),
            // rp has no flip waiting any more, so the rule does nothing
            // further.
            "acknowledge_meridian_flip" => Ok(json!({ "acknowledged": false })),
            "unpark" => next(&unparks),
            "center_on_target" => next(&centers),
            "start_guiding" => next(&starts),
            "slew" => next(&slews),
            "abort_slew" => next(&aborts),
            "get_train_info" if has_cover => {
                let mut info = main_train_info();
                info["calibrator_id"] = json!("flat-panel");
                Ok(info)
            }
            "get_train_info" => Ok(main_train_info()),
            "get_cover_state" if has_cover => cover_states
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Ok(cover_state("Open"))),
            "close_cover" => next(&closes),
            "open_cover" => next(&opens),
            // A guider that has lost its stars, for the guide-run rules' read.
            "get_guiding_stats" => Ok(json!({ "state": "star_lost", "guiding": false })),
            // A walk of the guiding train, for the guide-focus rule.
            "focus_train" => Ok(walk_through_the_guide_camera()),
            // The meridian poll trigger's reads, on its interval through the
            // wait: a mount east of the meridian.
            "get_meridian_status" => Ok(json!({ "side_of_pier": "east", "flip_state": null })),
            "capture" => Ok(json!({ "image_path": "/tmp/light.fits", "document_id": "doc-1" })),
            "park" => next(&parks),
            "stop_guiding" => next(&stops),
            "get_next_target" => Ok(planner
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| no_target("end_of_session"))),
            other => panic!("unexpected tool call `{other}`"),
        }
    });
    (tools, EventIntake::new(rx))
}

/// What a run against [`wait_tools`] did: its calls with the meridian
/// poll's reads left out, the `current_target` each `get_next_target`
/// named, its time asleep, its outcome and its session.
struct WaitRun {
    names: Vec<String>,
    current_targets: Vec<Value>,
    slept: Duration,
    outcome: RunOutcome,
    session: Value,
}

/// Run the golden document against [`wait_tools`] in `dir`, with focus
/// and centering off, no frame budget, a `no_target_wait` of 2 minutes
/// and no park at the finish, `overrides` on top. An `_recovery` among
/// them is injected as the engine injects it on a resume.
async fn run_wait_in(dir: &tempfile::TempDir, script: WaitScript, overrides: Value) -> WaitRun {
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let mut supplied = json!({
        "focus": false,
        "centering": false,
        "max_frames": 0,
        "no_target_wait": "2m",
        "park_on_finish": false
    });
    if let (Some(base), Some(extra)) = (supplied.as_object_mut(), overrides.as_object()) {
        for (k, v) in extra {
            if k != "_recovery" {
                base.insert(k.clone(), v.clone());
            }
        }
    }
    let mut params = deep_sky_params(&doc, supplied);
    if let Some(recovery) = overrides.get("_recovery") {
        params["_recovery"] = recovery.clone();
    }
    let (tools, events) = wait_tools(script);
    let clock = MockClock::new();
    let mut blackboard = Blackboard::load(dir.path().join("session.json"))
        .await
        .unwrap();
    let outcome = run(&doc, &params, &mut blackboard, &tools, &clock, events).await;
    let session = blackboard.value().clone();
    WaitRun {
        names: tools
            .call_names()
            .into_iter()
            .filter(|name| name != "get_meridian_status")
            .collect(),
        current_targets: calls_to(&tools, "get_next_target")
            .iter()
            .map(|args| args["current_target"].clone())
            .collect(),
        slept: clock.sleeps().iter().sum(),
        outcome,
        session,
    }
}

async fn run_wait(script: WaitScript, overrides: Value) -> WaitRun {
    let dir = tempfile::tempdir().unwrap();
    run_wait_in(&dir, script, overrides).await
}

#[tokio::test]
async fn test_golden_deep_sky_a_target_less_pass_stops_guiding_and_parks_and_the_next_target_is_acquired_from_an_unpark(
) {
    let run = run_wait(
        WaitScript {
            planner: vec![
                plan_less("M31"),
                no_target("all_below_min_altitude"),
                plan_less("M31"),
            ],
            ..WaitScript::default()
        },
        json!({ "guide": true }),
    )
    .await;

    assert_eq!(run.outcome, RunOutcome::Completed);
    assert_eq!(
        run.names,
        vec![
            "get_train_info", // the cover's read: this train names no cover calibrator
            "start_cooldown",
            "get_next_target",
            "unpark",
            "set_tracking",
            "slew",
            "start_guiding",
            "capture",
            "record_exposure",
            // No target: guiding stops, then the mount parks.
            "get_next_target",
            "stop_guiding",
            "park",
            // The target is back: unpark, tracking, and the whole
            // acquisition.
            "get_next_target",
            "unpark",
            "set_tracking",
            "slew",
            "start_guiding",
            "capture",
            "record_exposure",
            "get_next_target",
            // Shutdown stops guiding; park_on_finish is off.
            "stop_guiding",
            "start_warmup",
        ],
    );
    assert_eq!(
        run.slept,
        Duration::from_mins(2),
        "the pass waits no_target_wait"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_waits_out_a_meridian_crossing_where_the_mount_is() {
    let run = run_wait(
        WaitScript {
            planner: vec![
                plan_less("M31"),
                no_target("meridian_crossing"),
                no_target("meridian_crossing"),
                plan_less("M42"),
            ],
            cover_states: Some(cover_reads(&["Open"])),
            ..WaitScript::default()
        },
        json!({ "guide": true }),
    )
    .await;

    assert_eq!(run.outcome, RunOutcome::Completed);
    assert_eq!(
        &run.names[3..],
        [
            "get_next_target",
            "unpark",
            "set_tracking",
            "slew",
            "start_guiding",
            "capture",
            "record_exposure",
            // Two passes with every target crossing: nothing parks and
            // the cover stays open.
            "get_next_target",
            "get_next_target",
            // The next target is acquired from where the mount is.
            "get_next_target",
            "stop_guiding",
            "slew",
            "start_guiding",
            "capture",
            "record_exposure",
            "get_next_target",
            "stop_guiding",
            "start_warmup",
            "close_cover",
        ],
        "{:?}",
        run.names
    );
    assert_eq!(
        run.slept,
        Duration::from_mins(2),
        "a minute a pass, whatever no_target_wait"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_no_target_wait_under_a_minute_is_a_crossings_wait_too() {
    let run = run_wait(
        WaitScript {
            planner: vec![no_target("meridian_crossing")],
            ..WaitScript::default()
        },
        json!({ "no_target_wait": "10s" }),
    )
    .await;

    assert_eq!(run.outcome, RunOutcome::Completed);
    assert_eq!(run.slept, Duration::from_secs(10));
}

#[tokio::test]
async fn test_golden_deep_sky_the_target_before_a_crossing_is_acquired_again_after_it() {
    // The guide rules stand down for the wait, so a guider that stops
    // during it goes unnoticed: M31 is acquired again even though the
    // mount never left it, and is named to the planner no more.
    let run = run_wait(
        WaitScript {
            planner: vec![
                plan_less("M31"),
                no_target("meridian_crossing"),
                plan_less("M31"),
            ],
            ..WaitScript::default()
        },
        json!({}),
    )
    .await;

    assert_eq!(run.outcome, RunOutcome::Completed);
    assert_eq!(
        run.names.iter().filter(|name| *name == "slew").count(),
        2,
        "{:?}",
        run.names
    );
    assert_eq!(
        run.current_targets,
        vec![Value::Null, json!("M31"), Value::Null, json!("M31")]
    );
}

#[tokio::test]
async fn test_golden_deep_sky_tells_the_planner_when_it_acquires_the_current_target_again() {
    // The guider stops by itself during M31's first frame. The planner
    // has M31 wait for the meridian, and the run goes on naming it.
    let dir = tempfile::tempdir().unwrap();
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let params = deep_sky_params(
        &doc,
        json!({ "focus": false, "centering": false, "guide": true, "park_on_finish": false }),
    );
    let (tools, events) = wait_tools(WaitScript {
        planner: vec![
            plan_less("M31"),
            no_target("meridian_crossing"),
            plan_less("M31"),
        ],
        events_during: vec![(
            "capture",
            1,
            "guide_stopped",
            stopped_by_the_guider("star_lost"),
        )],
        ..WaitScript::default()
    });
    let clock = MockClock::new();
    let mut blackboard = Blackboard::load(dir.path().join("session.json"))
        .await
        .unwrap();
    let outcome = run(&doc, &params, &mut blackboard, &tools, &clock, events).await;

    assert_eq!(outcome, RunOutcome::Completed);
    let named: Vec<(Value, Value)> = calls_to(&tools, "get_next_target")
        .iter()
        .map(|args| (args["current_target"].clone(), args["reacquire"].clone()))
        .collect();
    assert_eq!(
        named,
        vec![
            (Value::Null, json!(false)),
            (json!("M31"), json!(true)),
            (json!("M31"), json!(true)),
            (json!("M31"), json!(false)),
        ]
    );
    assert_eq!(calls_to(&tools, "slew").len(), 2, "acquired once more");
}

#[tokio::test]
async fn test_golden_deep_sky_a_no_target_wait_under_ten_seconds_fails_the_start() {
    for wait in ["0s", "9s", "9.5s"] {
        let run = run_wait(WaitScript::default(), json!({ "no_target_wait": wait })).await;

        let error = failure(run.outcome);
        assert!(
            error
                .message
                .contains("no_target_wait must be at least 10s"),
            "{wait}: {error:?}"
        );
        assert!(
            run.names.is_empty(),
            "{wait}: nothing moves: {:?}",
            run.names
        );
    }
    let run = run_wait(
        WaitScript {
            planner: vec![no_target("all_below_min_altitude")],
            ..WaitScript::default()
        },
        json!({ "no_target_wait": "10s" }),
    )
    .await;
    assert_eq!(run.outcome, RunOutcome::Completed, "10s is the least wait");
    assert_eq!(run.slept, Duration::from_secs(10));
}

#[tokio::test]
async fn test_golden_deep_sky_a_wait_over_several_target_less_passes_parks_once() {
    let run = run_wait(
        WaitScript {
            planner: vec![
                plan_less("M31"),
                no_target("all_below_min_altitude"),
                no_target("all_below_min_altitude"),
                no_target("all_below_min_altitude"),
            ],
            ..WaitScript::default()
        },
        json!({}),
    )
    .await;

    assert_eq!(run.outcome, RunOutcome::Completed);
    assert_eq!(
        &run.names[3..],
        [
            "unpark",
            "set_tracking",
            "slew",
            "capture",
            "record_exposure",
            "get_next_target",
            "park",
            "get_next_target",
            "get_next_target",
            "get_next_target",
            "start_warmup",
        ],
        "{:?}",
        run.names
    );
    assert_eq!(
        run.slept,
        Duration::from_mins(6),
        "three waits of 2 minutes"
    );
    assert_eq!(run.session["parked"], json!(true));
}

#[tokio::test]
async fn test_golden_deep_sky_a_run_that_starts_target_less_parks_without_unparking() {
    // A run the night starts at civil dusk: twilight first, then the
    // target. The start does not unpark, so the mount never tracks
    // while it waits.
    let run = run_wait(
        WaitScript {
            planner: vec![no_target("wait_for_twilight"), plan_less("M31")],
            ..WaitScript::default()
        },
        json!({}),
    )
    .await;

    assert_eq!(run.outcome, RunOutcome::Completed);
    assert_eq!(
        run.names,
        vec![
            "get_train_info", // the cover's read: this train names no cover calibrator
            "start_cooldown",
            "get_next_target",
            "park",
            "get_next_target",
            "unpark",
            "set_tracking",
            "slew",
            "capture",
            "record_exposure",
            "get_next_target",
            "start_warmup",
        ],
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_target_change_unparks_nothing_after_the_first_acquisition() {
    let run = run_wait(
        WaitScript {
            planner: vec![plan_less("M31"), plan_less("M42")],
            ..WaitScript::default()
        },
        json!({}),
    )
    .await;

    assert_eq!(run.outcome, RunOutcome::Completed);
    assert_eq!(
        &run.names[2..],
        [
            "get_next_target",
            "unpark",
            "set_tracking",
            "slew",
            "capture",
            "record_exposure",
            // The mount is known unparked: the switch only slews.
            "get_next_target",
            "slew",
            "capture",
            "record_exposure",
            "get_next_target",
            "start_warmup",
        ],
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_failed_park_is_made_again_at_the_next_target_less_pass() {
    let run = run_wait(
        WaitScript {
            planner: vec![
                plan_less("M31"),
                no_target("all_below_min_altitude"),
                no_target("all_below_min_altitude"),
                no_target("all_below_min_altitude"),
            ],
            parks: vec![Err(ToolCallError::Failed("the park timed out".to_owned()))],
            ..WaitScript::default()
        },
        json!({}),
    )
    .await;

    assert_eq!(
        run.outcome,
        RunOutcome::Completed,
        "a failed park ends nothing"
    );
    assert_eq!(
        &run.names[8..],
        [
            "get_next_target",
            "park",
            "get_next_target",
            "park",
            "get_next_target",
            // The planner ends the session.
            "get_next_target",
            "start_warmup",
        ],
        "the second pass parks again, and the third finds the mount parked: {:?}",
        run.names
    );
    assert_eq!(run.slept, Duration::from_mins(6), "each pass waits");
}

#[tokio::test]
async fn test_golden_deep_sky_an_acquisition_after_a_failed_park_unparks() {
    let run = run_wait(
        WaitScript {
            planner: vec![
                plan_less("M31"),
                no_target("all_below_min_altitude"),
                plan_less("M31"),
            ],
            parks: vec![Err(ToolCallError::Failed("the park timed out".to_owned()))],
            ..WaitScript::default()
        },
        json!({}),
    )
    .await;

    assert_eq!(run.outcome, RunOutcome::Completed);
    assert_eq!(
        &run.names[8..],
        [
            "get_next_target",
            "park",
            "get_next_target",
            "unpark",
            "set_tracking",
            "slew",
            "capture",
            "record_exposure",
            "get_next_target",
            "start_warmup",
        ],
        "a failed park leaves the mount's state unknown: {:?}",
        run.names
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_failed_stop_before_the_wait_parks_and_the_next_acquisition_stops_again(
) {
    let run = run_wait(
        WaitScript {
            planner: vec![
                plan_less("M31"),
                no_target("all_below_min_altitude"),
                plan_less("M31"),
            ],
            stops: vec![Err(ToolCallError::Failed(
                "the guider did not answer".to_owned(),
            ))],
            ..WaitScript::default()
        },
        json!({ "guide": true }),
    )
    .await;

    assert_eq!(run.outcome, RunOutcome::Completed);
    assert_eq!(
        &run.names[9..],
        [
            "get_next_target",
            "stop_guiding",
            "park",
            "get_next_target",
            // session.guiding is still set, so the acquisition stops
            // guiding again before it moves the mount.
            "stop_guiding",
            "unpark",
            "set_tracking",
            "slew",
            "start_guiding",
            "capture",
            "record_exposure",
            "get_next_target",
            "stop_guiding",
            "start_warmup",
        ],
        "{:?}",
        run.names
    );
}

#[tokio::test]
async fn test_golden_deep_sky_the_guide_rules_stand_down_while_the_run_waits_for_a_target() {
    // The wait's stop_guiding fails, so the guider runs on against the
    // parked mount: it loses its stars, its focus watch degrades and it
    // stops its run by itself. The events land at the safe point after
    // the park, before the park is recorded, and during the wait.
    let run = run_wait(
        WaitScript {
            planner: vec![
                plan_less("M31"),
                no_target("all_below_min_altitude"),
                plan_less("M31"),
            ],
            stops: vec![Err(ToolCallError::Failed(
                "the guider did not answer".to_owned(),
            ))],
            events_during: vec![
                ("park", 1, "guide_star_lost", star_lost()),
                ("park", 1, "guide_focus_degraded", degraded("guide")),
                (
                    "park",
                    1,
                    "guide_stopped",
                    stopped_by_the_guider("mount_parked"),
                ),
                ("get_meridian_status", 1, "guide_star_lost", star_lost()),
            ],
            ..WaitScript::default()
        },
        json!({ "guide": true }),
    )
    .await;

    assert_eq!(run.outcome, RunOutcome::Completed);
    assert_eq!(
        &run.names[9..],
        [
            "get_next_target",
            "stop_guiding",
            "park",
            // Nothing through the wait: no new guide stars, no walk.
            "get_next_target",
            "stop_guiding",
            "unpark",
            "set_tracking",
            "slew",
            "start_guiding",
            // The degraded guide focus is walked after the acquisition's
            // start of guiding, at the target it acquired.
            "focus_train",
            "capture",
            "record_exposure",
            "get_next_target",
            "stop_guiding",
            "start_warmup",
        ],
        "{:?}",
        run.names
    );
    assert_eq!(run.session["guide_refocus_due"], Value::Null);
}

#[tokio::test]
async fn test_golden_deep_sky_a_guider_stop_during_the_wait_asks_for_no_reacquisition() {
    // The planner ends the session after the wait, so nothing after it
    // clears what the stop would have set.
    let run = run_wait(
        WaitScript {
            planner: vec![plan_less("M31"), no_target("all_below_min_altitude")],
            stops: vec![Err(ToolCallError::Failed(
                "the guider did not answer".to_owned(),
            ))],
            events_during: vec![(
                "park",
                1,
                "guide_stopped",
                stopped_by_the_guider("mount_parked"),
            )],
            ..WaitScript::default()
        },
        json!({ "guide": true }),
    )
    .await;

    assert_eq!(run.outcome, RunOutcome::Completed);
    assert_eq!(run.session["reacquire"], json!(false));
}

#[tokio::test]
async fn test_golden_deep_sky_the_guide_rules_answer_again_once_a_pass_names_a_target() {
    let run = run_wait(
        WaitScript {
            planner: vec![
                plan_less("M31"),
                no_target("all_below_min_altitude"),
                plan_less("M31"),
            ],
            events_during: vec![("capture", 2, "guide_star_lost", star_lost())],
            ..WaitScript::default()
        },
        json!({ "guide": true }),
    )
    .await;

    assert_eq!(run.outcome, RunOutcome::Completed);
    assert_eq!(
        &run.names[12..],
        [
            "get_next_target",
            "unpark",
            "set_tracking",
            "slew",
            "start_guiding",
            "capture",
            // The star lost during the frame after the wait gets a new
            // selection where the mount points.
            "get_guiding_stats",
            "start_guiding",
            "record_exposure",
            "get_next_target",
            "stop_guiding",
            "start_warmup",
        ],
        "{:?}",
        run.names
    );
}

#[tokio::test]
async fn test_golden_deep_sky_the_guide_rules_stand_down_for_shutdown() {
    // Shutdown's stop_guiding fails, so the guider runs on as shutdown
    // parks the mount: it loses its stars, its focus watch degrades and
    // it stops its run by itself, all at the park's safe point.
    let run = run_wait(
        WaitScript {
            planner: vec![plan_less("M31")],
            stops: vec![Err(ToolCallError::Failed(
                "the guider did not answer".to_owned(),
            ))],
            events_during: vec![
                ("park", 1, "guide_star_lost", star_lost()),
                ("park", 1, "guide_focus_degraded", degraded("guide")),
                (
                    "park",
                    1,
                    "guide_stopped",
                    stopped_by_the_guider("mount_parked"),
                ),
            ],
            ..WaitScript::default()
        },
        json!({ "guide": true, "park_on_finish": true }),
    )
    .await;

    assert_eq!(run.outcome, RunOutcome::Completed);
    assert_eq!(
        &run.names[9..],
        [
            // The planner ends the session.
            "get_next_target",
            "stop_guiding",
            "park",
            // Nothing answers the guider: no new stars, no walk.
            "start_warmup",
        ],
        "{:?}",
        run.names
    );
    assert_eq!(run.session["reacquire"], json!(false));
}

#[tokio::test]
async fn test_golden_deep_sky_a_start_clears_shutting_down() {
    // A run resumed after its shutdown had begun, by a loop that ended
    // without the session being over: its guide rules answer again.
    let dir = tempfile::tempdir().unwrap();
    {
        let mut blackboard = Blackboard::load(dir.path().join("session.json"))
            .await
            .unwrap();
        blackboard
            .set_path(&["shutting_down".to_owned()], json!(true))
            .unwrap();
        blackboard.persist().await.unwrap();
    }
    let run = run_wait_in(
        &dir,
        WaitScript {
            planner: vec![plan_less("M31")],
            events_during: vec![("capture", 1, "guide_star_lost", star_lost())],
            ..WaitScript::default()
        },
        json!({ "guide": true, "_recovery": { "reason": "rp_outage" } }),
    )
    .await;

    assert_eq!(run.outcome, RunOutcome::Completed);
    assert_eq!(
        &run.names[7..10],
        ["capture", "get_guiding_stats", "start_guiding"],
        "{:?}",
        run.names
    );
}

#[tokio::test]
async fn test_golden_deep_sky_shutdown_parks_no_mount_the_wait_has_parked() {
    let run = run_wait(
        WaitScript {
            planner: vec![plan_less("M31"), no_target("all_below_min_altitude")],
            ..WaitScript::default()
        },
        json!({ "park_on_finish": true }),
    )
    .await;

    assert_eq!(run.outcome, RunOutcome::Completed);
    assert_eq!(
        &run.names[8..],
        ["get_next_target", "park", "get_next_target", "start_warmup"],
        "{:?}",
        run.names
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_resume_unparks_at_its_first_acquisition() {
    // The run knew the mount unparked before the interruption, and rp's
    // unsafe transition has parked it since: every start forgets what
    // the run knew of the mount.
    let dir = tempfile::tempdir().unwrap();
    {
        let mut blackboard = Blackboard::load(dir.path().join("session.json"))
            .await
            .unwrap();
        blackboard
            .set_path(&["parked".to_owned()], json!(false))
            .unwrap();
        blackboard
            .set_path(&["target_name".to_owned()], json!("M31"))
            .unwrap();
        blackboard.persist().await.unwrap();
    }
    let run = run_wait_in(
        &dir,
        WaitScript {
            planner: vec![plan_less("M31")],
            ..WaitScript::default()
        },
        json!({ "_recovery": { "reason": "safety_interruption" } }),
    )
    .await;

    assert_eq!(run.outcome, RunOutcome::Completed);
    assert_eq!(
        &run.names[2..6],
        ["get_next_target", "unpark", "set_tracking", "slew"],
        "{:?}",
        run.names
    );
}

/// A train whose cover reads each of `states` in turn, for
/// [`WaitScript::cover_states`].
fn cover_reads(states: &[&str]) -> Vec<Result<Value, ToolCallError>> {
    states.iter().map(|state| Ok(cover_state(state))).collect()
}

/// The calls of a run whose start finds the cover open and whose first
/// pass acquires and images a plan-less target.
const COVERED_START: [&str; 9] = [
    "get_train_info",
    "get_cover_state",
    "start_cooldown",
    "get_next_target",
    "unpark",
    "set_tracking",
    "slew",
    "capture",
    "record_exposure",
];

#[tokio::test]
async fn test_golden_deep_sky_every_target_less_reason_closes_the_cover_once_after_the_park() {
    for reason in [
        "wait_for_twilight",
        "all_below_min_altitude",
        "moon_avoidance",
        "haze_hold",
        "no_targets_configured",
    ] {
        let run = run_wait(
            WaitScript {
                planner: vec![plan_less("M31"), no_target(reason), no_target(reason)],
                cover_states: Some(cover_reads(&["Open"])),
                ..WaitScript::default()
            },
            json!({}),
        )
        .await;

        assert_eq!(run.outcome, RunOutcome::Completed, "{reason}");
        assert_eq!(&run.names[..9], COVERED_START, "{reason}");
        assert_eq!(
            &run.names[9..],
            [
                "get_next_target",
                "park",
                "close_cover",
                // The wait's second pass finds the cover closed.
                "get_next_target",
                // The planner ends the session; the run's end finds the
                // cover closed too.
                "get_next_target",
                "start_warmup",
            ],
            "{reason}: {:?}",
            run.names
        );
        assert_eq!(run.session["cover_closed"], json!(true), "{reason}");
    }
}

#[tokio::test]
async fn test_golden_deep_sky_the_next_target_opens_the_cover_the_wait_closed_before_its_filter_change_and_unpark(
) {
    let run = run_wait(
        WaitScript {
            planner: vec![
                plan_less("M31"),
                no_target("moon_avoidance"),
                planned_recommendation(json!("Red"), json!(60.0)),
            ],
            // The start's read, then the read after the wait's close.
            cover_states: Some(cover_reads(&["Open", "Closed"])),
            ..WaitScript::default()
        },
        json!({}),
    )
    .await;

    assert_eq!(run.outcome, RunOutcome::Completed);
    assert_eq!(&run.names[..9], COVERED_START);
    assert_eq!(
        &run.names[9..],
        [
            "get_next_target",
            "park",
            "close_cover",
            // The target is back: the start's cover step, before
            // anything else the pass does.
            "get_next_target",
            "get_train_info",
            "get_cover_state",
            "open_cover",
            "set_filter",
            "unpark",
            "set_tracking",
            "slew",
            "capture",
            "record_exposure",
            "get_next_target",
            "start_warmup",
            // The run's end closes the cover the pass opened.
            "close_cover",
        ],
        "{:?}",
        run.names
    );
    assert_eq!(run.session["cover_closed"], json!(false));
}

#[tokio::test]
async fn test_golden_deep_sky_a_failed_close_is_made_again_at_the_next_target_less_pass() {
    let run = run_wait(
        WaitScript {
            planner: vec![
                plan_less("M31"),
                no_target("all_below_min_altitude"),
                no_target("all_below_min_altitude"),
                no_target("all_below_min_altitude"),
            ],
            cover_states: Some(cover_reads(&["Open"])),
            closes: vec![Err(ToolCallError::Failed(
                "the cover did not close within 60 s".to_owned(),
            ))],
            ..WaitScript::default()
        },
        json!({}),
    )
    .await;

    assert_eq!(
        run.outcome,
        RunOutcome::Completed,
        "a failed close ends nothing"
    );
    assert_eq!(
        &run.names[9..],
        [
            "get_next_target",
            "park",
            "close_cover",
            // The mount is parked; the cover is closed again.
            "get_next_target",
            "close_cover",
            "get_next_target",
            "get_next_target",
            "start_warmup",
        ],
        "{:?}",
        run.names
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_failed_park_closes_the_cover_and_the_park_made_again_closes_nothing(
) {
    let run = run_wait(
        WaitScript {
            planner: vec![
                plan_less("M31"),
                no_target("all_below_min_altitude"),
                no_target("all_below_min_altitude"),
            ],
            parks: vec![Err(ToolCallError::Failed("the park timed out".to_owned()))],
            cover_states: Some(cover_reads(&["Open"])),
            ..WaitScript::default()
        },
        json!({}),
    )
    .await;

    assert_eq!(run.outcome, RunOutcome::Completed);
    assert_eq!(
        &run.names[9..],
        [
            "get_next_target",
            "park",
            "close_cover",
            "get_next_target",
            "park",
            "get_next_target",
            "start_warmup",
        ],
        "{:?}",
        run.names
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_cover_whose_close_failed_is_read_again_at_the_next_target() {
    // A close that fails may have moved the cover part of the way: the
    // next target reads it, and opens nothing that reads open.
    let run = run_wait(
        WaitScript {
            planner: vec![
                plan_less("M31"),
                no_target("all_below_min_altitude"),
                plan_less("M31"),
            ],
            cover_states: Some(cover_reads(&["Open", "Open"])),
            closes: vec![Err(ToolCallError::Failed(
                "the cover did not close within 60 s".to_owned(),
            ))],
            ..WaitScript::default()
        },
        json!({}),
    )
    .await;

    assert_eq!(run.outcome, RunOutcome::Completed);
    assert_eq!(
        &run.names[9..],
        [
            "get_next_target",
            "park",
            "close_cover",
            "get_next_target",
            "get_train_info",
            "get_cover_state",
            "unpark",
            "set_tracking",
            "slew",
            "capture",
            "record_exposure",
            "get_next_target",
            "start_warmup",
            "close_cover",
        ],
        "{:?}",
        run.names
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_panel_with_no_cover_is_neither_closed_nor_opened_again() {
    let run = run_wait(
        WaitScript {
            planner: vec![
                plan_less("M31"),
                no_target("all_below_min_altitude"),
                plan_less("M31"),
            ],
            cover_states: Some(cover_reads(&["NotPresent"])),
            ..WaitScript::default()
        },
        json!({}),
    )
    .await;

    assert_eq!(run.outcome, RunOutcome::Completed);
    assert_eq!(
        &run.names[9..],
        [
            "get_next_target",
            "park",
            "get_next_target",
            "unpark",
            "set_tracking",
            "slew",
            "capture",
            "record_exposure",
            "get_next_target",
            "start_warmup",
        ],
        "{:?}",
        run.names
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_cover_that_will_not_open_again_fails_the_run_before_the_unpark() {
    let stuck = || Err(ToolCallError::Failed("cover did not open".to_owned()));
    let run = run_wait(
        WaitScript {
            planner: vec![
                plan_less("M31"),
                no_target("all_below_min_altitude"),
                plan_less("M31"),
            ],
            cover_states: Some(cover_reads(&["Open", "Closed"])),
            opens: vec![stuck(), stuck(), stuck()],
            ..WaitScript::default()
        },
        json!({}),
    )
    .await;

    let error = failure(run.outcome);
    assert_eq!(error.instruction_id.as_deref(), Some("reopen-cover-call"));
    assert_eq!(error.tool.as_deref(), Some("open_cover"));
    assert_eq!(
        &run.names[9..],
        [
            "get_next_target",
            "park",
            "close_cover",
            "get_next_target",
            "get_train_info",
            "get_cover_state",
            "open_cover",
            "open_cover",
            "open_cover",
            // Nothing moves after it; the end warms the camera and closes
            // the cover, whatever the failed opens left it at.
            "start_warmup",
            "close_cover",
        ],
        "{:?}",
        run.names
    );
    assert_eq!(
        run.slept,
        Duration::from_mins(2) + Duration::from_secs(60),
        "the wait, then two backoffs of 30 s"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_cover_the_next_target_cannot_read_is_opened_once_and_the_pass_goes_on(
) {
    let not_connected = || {
        Err(ToolCallError::Failed(
            "calibrator 'flat-panel' is not connected".to_owned(),
        ))
    };
    let run = run_wait(
        WaitScript {
            planner: vec![
                plan_less("M31"),
                no_target("all_below_min_altitude"),
                plan_less("M31"),
            ],
            cover_states: Some(vec![Ok(cover_state("Open")), not_connected()]),
            opens: vec![not_connected()],
            ..WaitScript::default()
        },
        json!({}),
    )
    .await;

    assert_eq!(run.outcome, RunOutcome::Completed);
    assert_eq!(
        &run.names[9..],
        [
            "get_next_target",
            "park",
            "close_cover",
            "get_next_target",
            "get_train_info",
            "get_cover_state",
            "open_cover",
            "unpark",
            "set_tracking",
            "slew",
            "capture",
            "record_exposure",
            "get_next_target",
            "start_warmup",
            "close_cover",
        ],
        "{:?}",
        run.names
    );
    assert_eq!(run.slept, Duration::from_mins(2), "no retry backoff");
}

#[tokio::test]
async fn test_golden_deep_sky_a_nights_run_closes_the_cover_after_the_shutdowns_park() {
    let run = run_wait(
        WaitScript {
            planner: vec![plan_less("M31")],
            cover_states: Some(cover_reads(&["Open"])),
            ..WaitScript::default()
        },
        json!({ "night": "2026-12-22", "park_on_finish": true }),
    )
    .await;

    assert_eq!(run.outcome, RunOutcome::Completed);
    assert_eq!(
        &run.names[9..],
        ["get_next_target", "park", "close_cover"],
        "no warm-up in a night's run, and the cover closed after the park: {:?}",
        run.names
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_failed_close_at_the_runs_end_fails_nothing() {
    let run = run_wait(
        WaitScript {
            planner: vec![plan_less("M31")],
            cover_states: Some(cover_reads(&["Open"])),
            closes: vec![Err(ToolCallError::Failed(
                "the cover did not close within 60 s".to_owned(),
            ))],
            ..WaitScript::default()
        },
        json!({}),
    )
    .await;

    assert_eq!(run.outcome, RunOutcome::Completed);
    assert_eq!(
        &run.names[9..],
        ["get_next_target", "start_warmup", "close_cover"],
        "{:?}",
        run.names
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_resume_opens_the_cover_the_wait_closed_at_its_start() {
    // The run had closed the cover for a wait before the interruption:
    // the resume's start opens it whatever the run knew, and the first
    // pass, which names a target, finds it open.
    let dir = tempfile::tempdir().unwrap();
    {
        let mut blackboard = Blackboard::load(dir.path().join("session.json"))
            .await
            .unwrap();
        blackboard
            .set_path(&["cover_closed".to_owned()], json!(true))
            .unwrap();
        blackboard
            .set_path(&["cover_state".to_owned()], json!("Open"))
            .unwrap();
        blackboard.persist().await.unwrap();
    }
    let run = run_wait_in(
        &dir,
        WaitScript {
            planner: vec![plan_less("M31")],
            cover_states: Some(cover_reads(&["Closed"])),
            ..WaitScript::default()
        },
        json!({ "_recovery": { "reason": "safety_interruption" } }),
    )
    .await;

    assert_eq!(run.outcome, RunOutcome::Completed);
    assert_eq!(
        run.names,
        vec![
            "get_train_info",
            "get_cover_state",
            "open_cover",
            "start_cooldown",
            "get_next_target",
            "unpark",
            "set_tracking",
            "slew",
            "capture",
            "record_exposure",
            "get_next_target",
            "start_warmup",
            "close_cover",
        ],
    );
}

/// `rp`'s `slew` failing as it does when the mount does not arrive
/// within its deadline (rp.md § Built-in Tools, `slew`).
fn slew_timed_out() -> Result<Value, ToolCallError> {
    Err(ToolCallError::Failed(
        "timeout waiting for mount to settle".to_owned(),
    ))
}

#[tokio::test]
async fn test_golden_deep_sky_a_failed_slew_stops_the_mount_and_the_next_pass_acquires_again() {
    let run = run_wait(
        WaitScript {
            planner: vec![plan_less("M31"), plan_less("M31")],
            slews: vec![slew_timed_out()],
            ..WaitScript::default()
        },
        json!({ "guide": true }),
    )
    .await;

    assert_eq!(
        run.outcome,
        RunOutcome::Completed,
        "one failed slew ends nothing"
    );
    assert_eq!(
        &run.names[2..],
        [
            "get_next_target",
            "unpark",
            "set_tracking",
            "slew",
            // The mount is stopped, and the rest of the acquisition and
            // the frame are skipped.
            "abort_slew",
            // The next pass asks again and acquires again in full: the
            // mount may have parked itself or stopped tracking.
            "get_next_target",
            "unpark",
            "set_tracking",
            "slew",
            "start_guiding",
            "capture",
            "record_exposure",
            "get_next_target",
            "stop_guiding",
            "start_warmup",
        ],
        "{:?}",
        run.names
    );
    assert_eq!(run.session["total_frames"], json!(1.0));
    assert_eq!(
        run.session["failed_acquisitions"],
        json!(0.0),
        "the slew that succeeded puts the count back"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_the_pass_after_a_failed_slew_names_no_current_target() {
    let run = run_wait(
        WaitScript {
            planner: vec![plan_less("M31"), plan_less("M42"), plan_less("M42")],
            slews: vec![Ok(json!({})), slew_timed_out()],
            ..WaitScript::default()
        },
        json!({}),
    )
    .await;

    assert_eq!(run.outcome, RunOutcome::Completed);
    assert_eq!(
        run.current_targets,
        vec![Value::Null, json!("M31"), Value::Null, json!("M42")],
        "the failed switch to M42 leaves the run imaging no target, so the planner chooses afresh"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_failed_slew_of_a_re_acquisition_acquires_the_target_again() {
    // The run is imaging M31 when the guider stops by itself: the next
    // pass acquires M31 again, and its slew fails. The pass after it is
    // recommended M31 again, and acquires it rather than imaging where
    // the mount stopped.
    let dir = tempfile::tempdir().unwrap();
    {
        let mut blackboard = Blackboard::load(dir.path().join("session.json"))
            .await
            .unwrap();
        blackboard
            .set_path(&["target_name".to_owned()], json!("M31"))
            .unwrap();
        blackboard
            .set_path(&["reacquire".to_owned()], json!(true))
            .unwrap();
        blackboard.persist().await.unwrap();
    }
    let run = run_wait_in(
        &dir,
        WaitScript {
            planner: vec![plan_less("M31"), plan_less("M31")],
            slews: vec![slew_timed_out()],
            ..WaitScript::default()
        },
        json!({}),
    )
    .await;

    assert_eq!(run.outcome, RunOutcome::Completed);
    assert_eq!(
        &run.names[2..],
        [
            "get_next_target",
            "unpark",
            "set_tracking",
            "slew",
            "abort_slew",
            "get_next_target",
            "unpark",
            "set_tracking",
            "slew",
            "capture",
            "record_exposure",
            "get_next_target",
            "start_warmup",
        ],
        "{:?}",
        run.names
    );
}

#[tokio::test]
async fn test_golden_deep_sky_an_abort_slew_that_fails_after_a_failed_slew_is_passed_over() {
    // rp's slew aborts on its own deadline, so the mount has stopped,
    // and an abort of a mount that is not slewing fails.
    let run = run_wait(
        WaitScript {
            planner: vec![plan_less("M31"), plan_less("M31")],
            slews: vec![slew_timed_out()],
            aborts: vec![Err(ToolCallError::Failed(
                "the mount is not slewing".to_owned(),
            ))],
            ..WaitScript::default()
        },
        json!({}),
    )
    .await;

    assert_eq!(run.outcome, RunOutcome::Completed);
    assert_eq!(
        &run.names[5..12],
        [
            "slew",
            "abort_slew",
            "get_next_target",
            "unpark",
            "set_tracking",
            "slew",
            "capture"
        ],
        "{:?}",
        run.names
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_second_failed_acquisition_in_a_row_fails_the_run_and_warms_the_camera(
) {
    // The same target again, or another: twice in a row is the mount.
    for second in ["M31", "M42"] {
        let run = run_wait(
            WaitScript {
                planner: vec![plan_less("M31"), plan_less(second)],
                slews: vec![
                    slew_timed_out(),
                    Err(ToolCallError::Failed(
                        "the mount refused the slew".to_owned(),
                    )),
                ],
                // The second stop fails, and the run still fails with the
                // slew's error.
                aborts: vec![
                    Ok(json!({})),
                    Err(ToolCallError::Failed("the mount is not slewing".to_owned())),
                ],
                ..WaitScript::default()
            },
            json!({}),
        )
        .await;

        assert_eq!(
            failure(run.outcome).message,
            "tool `slew` failed: the mount refused the slew",
            "{second}"
        );
        assert_eq!(
            &run.names[2..],
            [
                "get_next_target",
                "unpark",
                "set_tracking",
                "slew",
                "abort_slew",
                "get_next_target",
                "unpark",
                "set_tracking",
                "slew",
                "abort_slew",
                "start_warmup",
            ],
            "{second}: {:?}",
            run.names
        );
    }
}

#[tokio::test]
async fn test_golden_deep_sky_a_slew_that_succeeds_between_two_failed_ones_keeps_the_run() {
    let run = run_wait(
        WaitScript {
            planner: vec![
                plan_less("M31"),
                plan_less("M31"),
                plan_less("M42"),
                plan_less("M42"),
            ],
            slews: vec![slew_timed_out(), Ok(json!({})), slew_timed_out()],
            ..WaitScript::default()
        },
        json!({}),
    )
    .await;

    assert_eq!(
        run.outcome,
        RunOutcome::Completed,
        "the two failures are not in a row"
    );
    assert_eq!(
        &run.names[2..],
        [
            "get_next_target",
            "unpark",
            "set_tracking",
            "slew",
            "abort_slew",
            "get_next_target",
            "unpark",
            "set_tracking",
            "slew",
            "capture",
            "record_exposure",
            "get_next_target",
            "slew",
            "abort_slew",
            "get_next_target",
            "unpark",
            "set_tracking",
            "slew",
            "capture",
            "record_exposure",
            "get_next_target",
            "start_warmup",
        ],
        "{:?}",
        run.names
    );
    assert_eq!(run.session["total_frames"], json!(2.0));
}

#[tokio::test]
async fn test_golden_deep_sky_a_target_less_pass_between_two_failed_slews_starts_the_count_again() {
    let run = run_wait(
        WaitScript {
            planner: vec![
                plan_less("M31"),
                no_target("all_below_min_altitude"),
                plan_less("M42"),
                plan_less("M42"),
            ],
            slews: vec![slew_timed_out(), slew_timed_out()],
            ..WaitScript::default()
        },
        json!({}),
    )
    .await;

    assert_eq!(
        run.outcome,
        RunOutcome::Completed,
        "the wait puts the count back"
    );
    assert_eq!(
        &run.names[2..],
        [
            "get_next_target",
            "unpark",
            "set_tracking",
            "slew",
            "abort_slew",
            // No target: the run parks and waits.
            "get_next_target",
            "park",
            // The first acquisition after the wait fails, and the pass
            // after it acquires again.
            "get_next_target",
            "unpark",
            "set_tracking",
            "slew",
            "abort_slew",
            "get_next_target",
            "unpark",
            "set_tracking",
            "slew",
            "capture",
            "record_exposure",
            "get_next_target",
            "start_warmup",
        ],
        "{:?}",
        run.names
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_resume_after_a_failed_acquisition_starts_the_count_again() {
    // The run's slew failed before a safety pause: the acquisition
    // after the resume is made under another sky.
    let dir = tempfile::tempdir().unwrap();
    {
        let mut blackboard = Blackboard::load(dir.path().join("session.json"))
            .await
            .unwrap();
        blackboard
            .set_path(&["failed_acquisitions".to_owned()], json!(1.0))
            .unwrap();
        blackboard.persist().await.unwrap();
    }
    let run = run_wait_in(
        &dir,
        WaitScript {
            planner: vec![plan_less("M31"), plan_less("M31")],
            slews: vec![slew_timed_out()],
            ..WaitScript::default()
        },
        json!({ "_recovery": { "reason": "safety_interruption" } }),
    )
    .await;

    assert_eq!(run.outcome, RunOutcome::Completed);
    assert_eq!(
        &run.names[2..],
        [
            "get_next_target",
            "unpark",
            "set_tracking",
            "slew",
            "abort_slew",
            "get_next_target",
            "unpark",
            "set_tracking",
            "slew",
            "capture",
            "record_exposure",
            "get_next_target",
            "start_warmup",
        ],
        "{:?}",
        run.names
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_slew_rp_stops_for_safety_pauses_the_run_and_counts_no_failed_acquisition(
) {
    let run = run_wait(
        WaitScript {
            planner: vec![plan_less("M31")],
            slews: vec![Err(ToolCallError::SafetyStopped("unsafe".to_owned()))],
            ..WaitScript::default()
        },
        json!({}),
    )
    .await;

    assert_eq!(
        run.outcome,
        RunOutcome::Paused(PauseReason::Safety("unsafe".to_owned()))
    );
    assert_eq!(
        run.names.last().map(String::as_str),
        Some("slew"),
        "rp has secured the rig: nothing stops the mount, and a pause runs no finally: {:?}",
        run.names
    );
    assert_eq!(run.session["failed_acquisitions"], json!(0.0));
}

#[tokio::test]
async fn test_golden_deep_sky_a_failed_centring_stops_the_mount_and_the_next_pass_acquires_again() {
    let run = run_wait(
        WaitScript {
            planner: vec![plan_less("M31"), plan_less("M31")],
            centers: vec![Err(ToolCallError::Failed(
                "plate solve found no stars".to_owned(),
            ))],
            ..WaitScript::default()
        },
        json!({ "centering": true }),
    )
    .await;

    assert_eq!(run.outcome, RunOutcome::Completed);
    assert_eq!(
        &run.names[2..],
        [
            "get_next_target",
            "unpark",
            "set_tracking",
            "slew",
            "center_on_target",
            // The centring's own slews may still be moving the mount.
            "abort_slew",
            "get_next_target",
            "unpark",
            "set_tracking",
            "slew",
            "center_on_target",
            "capture",
            "record_exposure",
            "get_next_target",
            "start_warmup",
        ],
        "{:?}",
        run.names
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_failed_unpark_is_made_again_at_the_next_pass() {
    let run = run_wait(
        WaitScript {
            planner: vec![plan_less("M31"), plan_less("M31")],
            unparks: vec![Err(ToolCallError::Failed(
                "the mount is parking".to_owned(),
            ))],
            ..WaitScript::default()
        },
        json!({}),
    )
    .await;

    assert_eq!(run.outcome, RunOutcome::Completed);
    assert_eq!(
        &run.names[2..],
        [
            "get_next_target",
            // Nothing moved, so nothing is aborted.
            "unpark",
            "get_next_target",
            "unpark",
            "set_tracking",
            "slew",
            "capture",
            "record_exposure",
            "get_next_target",
            "start_warmup",
        ],
        "{:?}",
        run.names
    );
}

#[tokio::test]
async fn test_golden_deep_sky_an_acquisition_that_cannot_guide_takes_no_frame_and_the_next_pass_acquires_again(
) {
    let guider_down = || {
        Err(ToolCallError::Failed(
            "the guider could not be reached".to_owned(),
        ))
    };
    let run = run_wait(
        WaitScript {
            planner: vec![plan_less("M31"), plan_less("M31")],
            starts: vec![guider_down(), guider_down(), guider_down()],
            ..WaitScript::default()
        },
        json!({ "guide": true }),
    )
    .await;

    assert_eq!(run.outcome, RunOutcome::Completed);
    assert_eq!(
        &run.names[2..],
        [
            "get_next_target",
            "unpark",
            "set_tracking",
            "slew",
            // Three attempts, 30 s apart; the mount is not slewing, so
            // nothing is aborted.
            "start_guiding",
            "start_guiding",
            "start_guiding",
            "get_next_target",
            // The guider may still be running: the acquisition stops it.
            "stop_guiding",
            "unpark",
            "set_tracking",
            "slew",
            "start_guiding",
            "capture",
            "record_exposure",
            "get_next_target",
            "stop_guiding",
            "start_warmup",
        ],
        "{:?}",
        run.names
    );
}

/// `run_in` with a pre-fed event intake, for the golden document's
/// trigger-wiring tests (the parameterless `run_doc_with_events`
/// cannot carry the required `train_id`).
async fn run_params_with_events(
    doc: &Document,
    params: &Value,
    tools: &MockTools,
    events: EventIntake,
) -> (RunOutcome, Value) {
    let dir = tempfile::tempdir().unwrap();
    let mut blackboard = Blackboard::load(dir.path().join("session.json"))
        .await
        .unwrap();
    let outcome = run(
        doc,
        params,
        &mut blackboard,
        tools,
        &MockClock::new(),
        events,
    )
    .await;
    let session = blackboard.value().clone();
    (outcome, session)
}

#[tokio::test]
async fn test_golden_deep_sky_guided_session_runs_the_guide_lifecycle() {
    // guide: true — guiding starts after acquisition (post-slew) and
    // before the first frame; dither_every: 2 dithers exactly once,
    // ahead of the third frame; shutdown stops guiding BEFORE
    // the park.
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let params = deep_sky_params(
        &doc,
        json!({
            "focus": false,
            "centering": false,
            "guide": true,
            "dither_every": 2,
            "max_frames": 3,
            "park_on_finish": true
        }),
    );
    let tools = MockTools::new(|_, tool, _| match tool {
        "unpark" | "set_tracking" | "start_cooldown" | "start_warmup" | "slew"
        | "record_exposure" | "start_guiding" | "stop_guiding" | "dither" | "park" => Ok(json!({})),
        "get_next_target" => Ok(planned_recommendation(Value::Null, Value::Null)),
        "capture" => Ok(json!({ "image_path": "/tmp/light.fits", "document_id": "doc-1" })),
        "get_train_info" => Ok(main_train_info()),
        other => panic!("unexpected tool call `{other}`"),
    });
    let dir = tempfile::tempdir().unwrap();
    let (outcome, _) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        tools.call_names(),
        vec![
            "get_train_info", // the cover's read: this train names no cover calibrator
            "start_cooldown",
            // Pass 1: acquisition ends with the guide loop starting.
            "get_next_target",
            "unpark",
            "set_tracking",
            "slew",
            "start_guiding",
            "capture",
            "record_exposure",
            // Pass 2: one frame since the acquisition, so no dither.
            "get_next_target",
            "capture",
            "record_exposure",
            // Pass 3: the planner keeps the target, so the dither runs,
            // ahead of the frame. The frame budget is reached.
            "get_next_target",
            "dither",
            "capture",
            "record_exposure",
            // Shutdown: guiding stops before the mount parks.
            "stop_guiding",
            "park",
            "start_warmup",
        ],
        "the guided cadence must be start-after-acquisition, \
         dither-every-2, stop-before-park"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_guider_that_cannot_start_in_two_acquisitions_fails_the_session() {
    // A guided session that cannot guide must fail loudly instead of
    // silently capturing trailed frames all night: each acquisition
    // makes 3 attempts, and the second acquisition in a row that cannot
    // guide fails the run without a frame.
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let params = deep_sky_params(
        &doc,
        json!({
            "focus": false,
            "centering": false,
            "guide": true,
            "max_frames": 1,
            "park_on_finish": false
        }),
    );
    let tools = MockTools::new(|_, tool, _| match tool {
        "unpark" | "set_tracking" | "start_cooldown" | "start_warmup" | "slew" | "stop_guiding" => {
            Ok(json!({}))
        }
        "get_next_target" => Ok(planned_recommendation(Value::Null, Value::Null)),
        "start_guiding" => Err(ToolCallError::Failed(
            "the guider could not be reached".to_owned(),
        )),
        // The retry back-off advances the mock clock past the
        // meridian poll's interval; the poll lands at the finally's
        // safe point (the warm-up) and must be answered.
        "get_meridian_status" => Ok(json!({ "time_to_flip_seconds": null })),
        "get_train_info" => Ok(main_train_info()),
        other => panic!("unexpected tool call `{other}` after guiding failed to start"),
    });
    let dir = tempfile::tempdir().unwrap();
    let (outcome, _) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

    let error = failure(outcome);
    assert_eq!(
        error.message,
        "tool `start_guiding` failed after 3 attempts: the guider could not be reached"
    );
    assert_eq!(
        tools
            .call_names()
            .into_iter()
            .filter(|name| name != "get_meridian_status")
            .collect::<Vec<_>>(),
        vec![
            "get_train_info",
            "start_cooldown",
            "get_next_target",
            "unpark",
            "set_tracking",
            "slew",
            "start_guiding",
            "start_guiding",
            "start_guiding",
            // No frame, and nothing aborted: the mount is not slewing.
            "get_next_target",
            "stop_guiding",
            "unpark",
            "set_tracking",
            "slew",
            "start_guiding",
            "start_guiding",
            "start_guiding",
            "start_warmup",
        ],
    );
}

#[tokio::test]
async fn test_golden_deep_sky_shutdown_stop_failure_keeps_the_flag_and_still_parks() {
    // A failed stop_guiding is logged, not fatal — but it must NOT
    // clear session.guiding: the blackboard would otherwise claim a
    // stopped loop the guider still runs, and later stop attempts
    // would be skipped. The park still happens.
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let params = deep_sky_params(
        &doc,
        json!({
            "focus": false,
            "centering": false,
            "guide": true,
            "max_frames": 1,
            "park_on_finish": true
        }),
    );
    let tools = MockTools::new(|_, tool, _| match tool {
        "unpark" | "set_tracking" | "start_cooldown" | "start_warmup" | "slew"
        | "record_exposure" | "start_guiding" | "park" => Ok(json!({})),
        "get_next_target" => Ok(planned_recommendation(Value::Null, Value::Null)),
        "capture" => Ok(json!({ "image_path": "/tmp/light.fits", "document_id": "doc-1" })),
        "stop_guiding" => Err(ToolCallError::Failed(
            "the guider did not answer".to_owned(),
        )),
        "get_train_info" => Ok(main_train_info()),
        other => panic!("unexpected tool call `{other}`"),
    });
    let dir = tempfile::tempdir().unwrap();
    let (outcome, session) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        session["guiding"],
        json!(true),
        "a failed stop must not pretend the loop stopped"
    );
    assert_eq!(
        tools.call_names().iter().rev().nth(1).map(String::as_str),
        Some("park"),
        "the park still happens after the logged stop failure (before \
         the finally's warm-up)"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_recovery_clears_the_flip_restart_flag() {
    // A crash between the flip trigger's stop-guiding and its restart
    // leaves session.flip_restart_guiding persisted as true; the
    // recovery branch must clear it, or a later flip on the resumed
    // run would restart guiding the invocation never asked for.
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let mut params = deep_sky_params(
        &doc,
        json!({
            "focus": false,
            "centering": false,
            "max_frames": 1,
            "park_on_finish": false
        }),
    );
    // The engine injects `_recovery` on a recovery invocation
    // (routes.rs); the exec harness emulates that injection.
    params["_recovery"] = json!({ "reason": "safety_interruption" });
    let tools = MockTools::new(|_, tool, _| match tool {
        "unpark" | "set_tracking" | "start_cooldown" | "start_warmup" | "slew"
        | "record_exposure" => Ok(json!({})),
        "get_next_target" => Ok(planned_recommendation(Value::Null, Value::Null)),
        "capture" => Ok(json!({ "image_path": "/tmp/light.fits", "document_id": "doc-1" })),
        "get_train_info" => Ok(main_train_info()),
        other => panic!("unexpected tool call `{other}`"),
    });
    let dir = tempfile::tempdir().unwrap();
    {
        let mut blackboard = Blackboard::load(dir.path().join("session.json"))
            .await
            .unwrap();
        blackboard
            .set_path(&["flip_restart_guiding".to_owned()], json!(true))
            .unwrap();
        blackboard.persist().await.unwrap();
    }
    let (outcome, session) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;
    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        session["flip_restart_guiding"],
        json!(false),
        "recovery must clear the crashed flip's restart flag"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_resumed_run_names_no_current_target_at_its_first_pass() {
    // A resume acquires its target again, so the target the crashed run
    // was imaging is no longer the current one: the planner chooses
    // afresh rather than holding a target the mount may have left.
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let mut params = deep_sky_params(
        &doc,
        json!({
            "focus": false,
            "centering": false,
            "max_frames": 1,
            "park_on_finish": false
        }),
    );
    params["_recovery"] = json!({ "reason": "safety_interruption" });
    let tools = MockTools::new(|_, tool, _| match tool {
        "unpark" | "set_tracking" | "start_cooldown" | "start_warmup" | "slew"
        | "record_exposure" => Ok(json!({})),
        "get_next_target" => Ok(planned_recommendation(Value::Null, Value::Null)),
        "capture" => Ok(json!({ "image_path": "/tmp/light.fits", "document_id": "doc-1" })),
        "get_train_info" => Ok(main_train_info()),
        other => panic!("unexpected tool call `{other}`"),
    });
    let dir = tempfile::tempdir().unwrap();
    {
        let mut blackboard = Blackboard::load(dir.path().join("session.json"))
            .await
            .unwrap();
        blackboard
            .set_path(&["target_name".to_owned()], json!("M31"))
            .unwrap();
        blackboard.persist().await.unwrap();
    }
    let (outcome, _) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;
    assert_eq!(outcome, RunOutcome::Completed);
    let next_target = calls_to(&tools, "get_next_target");
    assert_eq!(next_target[0]["current_target"], Value::Null);
}

#[tokio::test]
async fn test_golden_deep_sky_a_resumed_run_sets_its_pass_filter_though_it_set_that_filter_before()
{
    // Anything may turn the wheel while the run is down — an operator's
    // focus run through another filter — so the filter the interrupted
    // run set says nothing of the wheel: the resumed run sets its pass's
    // filter before its first frame, the same filter included.
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let mut params = deep_sky_params(
        &doc,
        json!({
            "focus": false,
            "centering": false,
            "max_frames": 1,
            "park_on_finish": false
        }),
    );
    params["_recovery"] = json!({ "reason": "engine_restart" });
    let tools = MockTools::new(|_, tool, _| match tool {
        "unpark" | "set_tracking" | "start_cooldown" | "start_warmup" | "slew" | "set_filter"
        | "record_exposure" => Ok(json!({})),
        "get_next_target" => Ok(planned_recommendation(json!("Ha"), json!(300))),
        "capture" => Ok(json!({ "image_path": "/tmp/light.fits", "document_id": "doc-1" })),
        "get_train_info" => Ok(main_train_info()),
        other => panic!("unexpected tool call `{other}`"),
    });
    let dir = tempfile::tempdir().unwrap();
    {
        let mut blackboard = Blackboard::load(dir.path().join("session.json"))
            .await
            .unwrap();
        blackboard
            .set_path(&["current_filter".to_owned()], json!("Ha"))
            .unwrap();
        blackboard.persist().await.unwrap();
    }
    let (outcome, _) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    let names = tools.call_names();
    let set_filter = names
        .iter()
        .position(|name| name == "set_filter")
        .expect("the resumed run must set its pass's filter");
    let capture = names
        .iter()
        .position(|name| name == "capture")
        .expect("the resumed run must capture its frame");
    assert!(
        set_filter < capture,
        "the filter must be set before the frame: {names:?}"
    );
    assert_eq!(calls_to(&tools, "set_filter")[0]["filter_name"], "Ha");
}

/// A one-frame Red pass, focus and centring off, whose `set_filter`
/// answers with a wheel fault on the attempts `failing` names (1-based).
async fn run_with_set_filter_failing(
    failing: &'static [usize],
) -> (MockTools, RunOutcome, MockClock) {
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let params = deep_sky_params(
        &doc,
        json!({
            "focus": false,
            "centering": false,
            "max_frames": 1,
            "park_on_finish": false
        }),
    );
    let sets = std::sync::atomic::AtomicUsize::new(0);
    let tools = MockTools::new(move |_, tool, _| match tool {
        "unpark" | "set_tracking" | "start_cooldown" | "start_warmup" | "slew"
        | "record_exposure" | "park" => Ok(json!({})),
        "get_next_target" => Ok(planned_recommendation(json!("Red"), json!(120))),
        // A retry's back-off moves the mock clock past the meridian
        // poll's interval, so the poll comes due.
        "get_meridian_status" => Ok(json!({ "time_to_flip_seconds": null })),
        "set_filter" => {
            let n = sets.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            if failing.contains(&n) {
                Err(ToolCallError::Failed(
                    "set_filter: the wheel did not reach its slot in time".to_owned(),
                ))
            } else {
                Ok(json!({}))
            }
        }
        "capture" => Ok(json!({ "image_path": "/tmp/light.fits", "document_id": "doc-1" })),
        "get_train_info" => Ok(main_train_info()),
        other => panic!("unexpected tool call `{other}`"),
    });
    let clock = MockClock::new();
    let dir = tempfile::tempdir().unwrap();
    let (outcome, _) = run_in(&dir, &doc, &params, &tools, &clock).await;
    (tools, outcome, clock)
}

#[tokio::test]
async fn test_golden_deep_sky_a_filter_change_the_wheel_fails_once_is_set_again_and_the_frame_taken(
) {
    let (tools, outcome, clock) = run_with_set_filter_failing(&[1]).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(count_calls(&tools, "set_filter"), 2);
    assert_eq!(count_calls(&tools, "capture"), 1);
    assert!(
        clock.sleeps().contains(&Duration::from_secs(30)),
        "the second attempt waits out the 30 s back-off: {:?}",
        clock.sleeps()
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_filter_the_wheel_refuses_three_times_fails_the_run_before_any_frame(
) {
    let (tools, outcome, _) = run_with_set_filter_failing(&[1, 2, 3]).await;

    let error = failure(outcome);
    assert!(
        error
            .to_string()
            .contains("the wheel did not reach its slot"),
        "the run fails with the wheel's error: {error}"
    );
    assert_eq!(count_calls(&tools, "set_filter"), 3);
    assert_eq!(count_calls(&tools, "capture"), 0);
}

#[tokio::test]
async fn test_golden_deep_sky_watch_triggers_stay_silent_for_a_null_train_id() {
    // The watch legally emits train_id: null when rp has no guiding
    // train configured; the triggers must stay silent rather than
    // spam a doomed null-addressed sweep into the catch-log once per
    // event.
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let params = deep_sky_params(
        &doc,
        json!({
            "focus": false,
            "centering": false,
            "guide": true,
            "max_frames": 1,
            "park_on_finish": false
        }),
    );
    let tools = MockTools::new(|_, tool, _| match tool {
        "unpark" | "set_tracking" | "start_cooldown" | "start_warmup" | "slew"
        | "record_exposure" | "start_guiding" | "stop_guiding" => Ok(json!({})),
        "get_next_target" => Ok(planned_recommendation(Value::Null, Value::Null)),
        "capture" => Ok(json!({ "image_path": "/tmp/light.fits", "document_id": "doc-1" })),
        "get_train_info" => Ok(main_train_info()),
        other => panic!("unexpected tool call `{other}` — a null train_id must not fire a sweep"),
    });
    let events = buffered_events(&[(
        "guide_focus_degraded",
        json!({ "train_id": null, "baseline_hfd": 2.0, "current_hfd": 3.0, "window": 10 }),
    )]);
    let (outcome, _) = run_params_with_events(&doc, &params, &tools, events).await;
    assert_eq!(outcome, RunOutcome::Completed);
}

#[tokio::test]
async fn test_golden_deep_sky_watch_triggers_stay_silent_without_guide() {
    // guide defaults to false: the watch events must not fire the
    // triggers — an unguided document did not start the loop the
    // events describe, so reacting to them is out of its scope.
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let params = deep_sky_params(
        &doc,
        json!({
            "focus": false,
            "centering": false,
            "max_frames": 1,
            "park_on_finish": false
        }),
    );
    let tools = MockTools::new(|_, tool, _| match tool {
        "unpark" | "set_tracking" | "start_cooldown" | "start_warmup" | "slew"
        | "record_exposure" => Ok(json!({})),
        "get_next_target" => Ok(planned_recommendation(Value::Null, Value::Null)),
        "capture" => Ok(json!({ "image_path": "/tmp/light.fits", "document_id": "doc-1" })),
        "get_train_info" => Ok(main_train_info()),
        other => panic!("unexpected tool call `{other}` — the watch triggers must stay silent"),
    });
    let events = buffered_events(&[(
        "guide_focus_degraded",
        json!({ "train_id": "guide", "baseline_hfd": 2.0, "current_hfd": 3.0, "window": 10 }),
    )]);
    let (outcome, _) = run_params_with_events(&doc, &params, &tools, events).await;
    assert_eq!(outcome, RunOutcome::Completed);
}

// --- deep_sky.json: guide-af-on-degraded -------------------------------------

/// A `MockClock` a tool responder can move too: the guide-refocus tests
/// bring the meridian poll due from inside a `capture`.
struct SharedClock(std::sync::Arc<MockClock>);

impl Clock for SharedClock {
    fn now(&self) -> Timestamp {
        self.0.now()
    }

    async fn sleep(&self, duration: Duration) {
        self.0.sleep(duration).await;
    }

    fn monotonic(&self) -> Duration {
        self.0.monotonic()
    }
}

/// What a guide-refocus test scripts.
struct GuideFocusScript {
    /// What every `get_meridian_status` answers as `time_to_flip_seconds`.
    time_to_flip: Value,
    /// What a `focus_train` on the guiding train answers.
    guide_focus: Result<Value, ToolCallError>,
    /// What the n-th `focus_train` on the imaging train (from 1) answers;
    /// [`main_walk`] past the end.
    main_focus: Vec<Result<Value, ToolCallError>>,
    /// Events pushed while the n-th `focus_train` on the imaging train
    /// (from 1) is in flight.
    during_main_focus: Vec<(usize, &'static str, Value)>,
    /// What every `get_guiding_stats` answers.
    stats: Result<Value, ToolCallError>,
    /// Events pushed while the n-th `capture` (from 1) is in flight.
    during_capture: Vec<(usize, &'static str, Value)>,
    /// What `acknowledge_meridian_flip` answers as `acknowledged`.
    acknowledged: bool,
    /// The outcome `get_meridian_status` reports as the acknowledged
    /// flip's `last_flip`, `None` for a flip that never ends.
    flip_outcome: Option<&'static str>,
    /// What `get_meridian_status` reports as `flip_state`, `None` with
    /// rp's meridian flip watch off.
    flip_state: Option<&'static str>,
    /// What `get_meridian_status` reports as `side_of_pier`.
    side_of_pier: &'static str,
    /// What `get_meridian_status` reports as `crossing`.
    crossing: bool,
    /// The `capture` (from 1) during which the clock moves a minute, so
    /// a poll comes due at the safe point after it.
    poll_due_after_capture: Option<usize>,
}

impl GuideFocusScript {
    /// A degraded guide focus during the first frame, the flip far off.
    fn degraded_during_the_first_frame(guide_focus: Result<Value, ToolCallError>) -> Self {
        Self {
            time_to_flip: Value::Null,
            guide_focus,
            main_focus: Vec::new(),
            during_main_focus: Vec::new(),
            stats: Ok(json!({ "state": "guiding" })),
            during_capture: vec![(1, "guide_focus_degraded", degraded("guide"))],
            acknowledged: true,
            flip_outcome: Some("complete"),
            flip_state: Some("idle"),
            side_of_pier: "west",
            crossing: false,
            poll_due_after_capture: None,
        }
    }
}

/// rp's `meridian_flip_due` payload (rp.md § Meridian Flip Watch).
fn flip_due() -> Value {
    json!({ "side_of_pier": "west", "flip_to": "east", "ack_by": "2026-07-01T22:15:00Z" })
}

fn degraded(train_id: &str) -> Value {
    json!({ "train_id": train_id, "baseline_hfd": 2.0, "current_hfd": 3.0, "window": 10 })
}

/// A walk of the imaging train's own focuser.
fn main_walk() -> Value {
    json!({
        "position": 29766, "hfr": 1.0, "best_position": 29766, "best_hfr": 1.0,
        "confirmed": true, "temperature_c": 10.0,
        "steps": [{ "focuser_id": "main-focuser", "run_train_id": "main" }],
    })
}

/// A later walk of the imaging train's own focuser, at another HFR and
/// temperature than [`main_walk`].
fn second_main_walk() -> Value {
    json!({
        "position": 29770, "hfr": 1.4, "best_position": 29768, "best_hfr": 1.3,
        "confirmed": true, "temperature_c": 9.5,
        "steps": [{ "focuser_id": "main-focuser", "run_train_id": "main" }],
    })
}

/// rp's `exposure_complete` for a light frame through the imaging train
/// (rp.md § Events).
fn light_frame(document_id: &str) -> Value {
    json!({ "document_id": document_id, "train_id": "main", "frame_type": "Light" })
}

/// rp's `frame_measured` for `document_id` through `train_id`: the frame
/// measured at `hfr`, taken as `frame` (rp.md § Events).
fn measured_frame(
    document_id: &str,
    train_id: &str,
    frame_type: Value,
    hfr: Value,
    frame: Value,
) -> Value {
    json!({
        "document_id": document_id,
        "file_path": format!("/tmp/{document_id}.fits"),
        "train_id": train_id,
        "frame_type": frame_type,
        "frame": frame,
        "hfr": hfr,
        "error": null,
    })
}

/// What a light frame of M31 was taken as: through `filter`, for
/// `duration`, the imaging train's focuser at `focuser_position`.
fn taken_as(filter: &str, duration: &str, focuser_position: i64) -> Value {
    json!({
        "target": "m31",
        "filter": filter,
        "binning": "1x1",
        "duration": duration,
        "focuser_position": focuser_position,
    })
}

/// rp's `exposure_complete` for an untyped frame through `train_id`: a
/// focus sweep's, a centring solve's, the guide camera's.
fn untyped_frame(document_id: &str, train_id: &str) -> Value {
    json!({ "document_id": document_id, "train_id": train_id, "frame_type": null })
}

/// A guiding train's walk of its own focuser alone, through the guide
/// camera.
fn walk_through_the_guide_camera() -> Value {
    json!({
        "position": 1200, "hfr": 2.5, "best_position": 1200, "best_hfr": 2.5,
        "confirmed": true, "temperature_c": 8.0,
        "steps": [{ "focuser_id": "guide-focuser", "run_train_id": "guide" }],
    })
}

fn guide_focus_tools(
    script: GuideFocusScript,
    clock: std::sync::Arc<MockClock>,
) -> (MockTools, EventIntake) {
    let (tx, rx) = tokio::sync::mpsc::channel(64);
    let captures = std::sync::atomic::AtomicUsize::new(0);
    let main_focuses = std::sync::atomic::AtomicUsize::new(0);
    let push = move |n: usize, events: &[(usize, &'static str, Value)]| {
        for (at, event, payload) in events {
            if *at == n {
                tx.try_send(EngineEvent {
                    event: (*event).to_owned(),
                    payload: payload.clone(),
                })
                .expect("the intake must accept the event");
            }
        }
    };
    let tools = MockTools::new(move |_, tool, args| match tool {
        "unpark" | "set_tracking" | "start_cooldown" | "start_warmup" | "slew"
        | "center_on_target" | "record_exposure" | "stop_guiding" | "start_guiding" | "park"
        | "move_rotator" | "set_filter" => Ok(json!({})),
        "get_next_target" => Ok(planned_recommendation(Value::Null, Value::Null)),
        "get_train_info" => Ok(main_train_info()),
        "get_meridian_status" => Ok(json!({
            "time_to_flip_seconds": script.time_to_flip,
            "side_of_pier": script.side_of_pier,
            "crossing": script.crossing,
            "flip_state": script.flip_state,
            "last_flip": script
                .flip_outcome
                .map(|outcome| json!({ "operation_id": "flip-1", "outcome": outcome })),
        })),
        "acknowledge_meridian_flip" => Ok(if script.acknowledged {
            json!({ "acknowledged": true, "operation_id": "flip-1" })
        } else {
            json!({ "acknowledged": false, "state": "idle" })
        }),
        "get_guiding_stats" => script.stats.clone(),
        "focus_train" if args["train_id"] == "main" => {
            let n = main_focuses.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            push(n, &script.during_main_focus);
            script
                .main_focus
                .get(n - 1)
                .cloned()
                .unwrap_or_else(|| Ok(main_walk()))
        }
        "focus_train" => script.guide_focus.clone(),
        "capture" => {
            let n = captures.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            push(n, &script.during_capture);
            if script.poll_due_after_capture == Some(n) {
                clock.advance(Duration::from_secs(60));
            }
            Ok(json!({ "image_path": "/tmp/light.fits", "document_id": "doc-1" }))
        }
        other => panic!("unexpected tool call `{other}`"),
    });
    (tools, EventIntake::new(rx))
}

/// Run the deep-sky document guided and unparked for `max_frames` frames,
/// `overrides` on top.
async fn run_guide_focus(
    script: GuideFocusScript,
    max_frames: u32,
    overrides: Value,
) -> (MockTools, RunOutcome, Value) {
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let mut supplied = json!({
        "focus": false,
        "centering": false,
        "guide": true,
        "max_frames": max_frames,
        "park_on_finish": false
    });
    if let (Some(base), Some(extra)) = (supplied.as_object_mut(), overrides.as_object()) {
        for (k, v) in extra {
            base.insert(k.clone(), v.clone());
        }
    }
    let params = deep_sky_params(&doc, supplied);
    let clock = std::sync::Arc::new(MockClock::new());
    let (tools, events) = guide_focus_tools(script, clock.clone());
    let dir = tempfile::tempdir().unwrap();
    let mut blackboard = Blackboard::load(dir.path().join("session.json"))
        .await
        .unwrap();
    let outcome = run(
        &doc,
        &params,
        &mut blackboard,
        &tools,
        &SharedClock(clock),
        events,
    )
    .await;
    let session = blackboard.value().clone();
    (tools, outcome, session)
}

#[tokio::test]
async fn test_golden_deep_sky_a_degraded_guide_focus_walks_the_events_guiding_train() {
    let script =
        GuideFocusScript::degraded_during_the_first_frame(Ok(walk_through_the_guide_camera()));
    let (tools, outcome, _) = run_guide_focus(script, 1, json!({})).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        calls_to(&tools, "focus_train"),
        vec![json!({ "train_id": "guide" })],
        "the walk addresses the event's guiding train, with no center while centering is off"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_guide_refocus_passes_center_when_centering_is_on() {
    let script =
        GuideFocusScript::degraded_during_the_first_frame(Ok(walk_through_the_guide_camera()));
    let (tools, outcome, _) = run_guide_focus(script, 1, json!({ "centering": true })).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        calls_to(&tools, "focus_train"),
        vec![json!({
            "train_id": "guide",
            "center": {
                "train_id": "main",
                "ra": 0.7,
                "dec": 41,
                "duration": "5s",
                "tolerance_arcsec": 60,
                "max_attempts": 5
            }
        })],
        "center carries the committed target and the centering parameters"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_every_imaging_focus_passes_center_when_centering_is_on() {
    // The acquisition's focus; the HFR rule's on light-2, held against
    // light-1; the temperature rule's on the probe reading drained with
    // light-3; the frame-count refocus before light-6, light-4 and
    // light-5 taken since the temperature rule's.
    let script = HfrScript {
        during_capture: vec![(
            3,
            "temperature_changed",
            json!({ "sensor": "main-focuser", "value": 20.0 }),
        )],
        ..HfrScript::frames(vec![
            json!(1.0),
            json!(2.0),
            json!(1.0),
            json!(1.0),
            json!(1.0),
            json!(1.0),
        ])
    };
    let (tools, outcome, _) =
        run_hfr(script, json!({ "centering": true, "refocus_every": 2 })).await;

    assert_eq!(outcome, RunOutcome::Completed);
    let focus = calls_to(&tools, "focus_train");
    assert_eq!(
        focus.len(),
        4,
        "the acquisition's focus and the three refocus rules': {focus:?}"
    );
    for call in focus {
        assert_eq!(call["train_id"], "main");
        assert_eq!(call["center"]["train_id"], "main");
        assert_eq!(call["center"]["ra"], json!(0.7));
        assert_eq!(call["center"]["dec"], json!(41));
    }
}

#[tokio::test]
async fn test_golden_deep_sky_a_guide_refocus_records_nothing() {
    // The walk moves the guiding train's own focuser alone (rp.md §
    // get_refocus_plan Contract), so the imaging train's focus stands.
    let script = GuideFocusScript {
        during_capture: vec![(2, "guide_focus_degraded", degraded("guide"))],
        ..GuideFocusScript::degraded_during_the_first_frame(Ok(walk_through_the_guide_camera()))
    };
    let (tools, outcome, session) = run_guide_focus(script, 2, json!({ "focus": true })).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(calls_to(&tools, "focus_train").len(), 2);
    assert_eq!(
        session["last_focus_hfr"],
        json!(1.0),
        "the acquisition's baseline stands: {session}"
    );
    assert_eq!(session["last_focus_temperature"], json!(10.0));
    assert_eq!(
        session["frames_since_focus"],
        json!(2.0),
        "the walk moves no imaging focuser, so both frames count"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_failed_guide_refocus_that_left_the_guider_idle_reacquires() {
    for state in ["idle", "paused"] {
        let script = GuideFocusScript {
            stats: Ok(json!({ "state": state })),
            ..GuideFocusScript::degraded_during_the_first_frame(Err(ToolCallError::Failed(
                "center_on_target failed: no solution".to_owned(),
            )))
        };
        let (tools, outcome, _) = run_guide_focus(script, 2, json!({})).await;

        assert_eq!(outcome, RunOutcome::Completed, "{state}");
        assert_eq!(
            count_calls(&tools, "slew"),
            2,
            "a guider left {state} sends the next pass back through the acquisition"
        );
        assert_eq!(count_calls(&tools, "start_guiding"), 2, "{state}");
    }
}

#[tokio::test]
async fn test_golden_deep_sky_a_failed_guide_refocus_sets_the_remembered_filter_again() {
    // The walk re-centres after a sweep through the guide camera, and a
    // re-centre whose filter put-back failed fails the walk.
    let script = GuideFocusScript::degraded_during_the_first_frame(Err(ToolCallError::Failed(
        "center_on_target: failed to put filter wheel 'main-fw' back on Ha (slot 4)".to_owned(),
    )));
    let (tools, outcome, _) = run_guide_focus(script, 2, json!({ "filter": "Ha" })).await;

    assert_eq!(outcome, RunOutcome::Completed);
    let names = tools.call_names();
    let walk = names.iter().position(|name| name == "focus_train").unwrap();
    assert_eq!(
        names[walk..walk + 3],
        ["focus_train", "set_filter", "get_guiding_stats"],
        "{names:?}"
    );
    assert_eq!(
        calls_to(&tools, "set_filter")[1],
        json!({ "train_id": "main", "filter_name": "Ha" })
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_failed_guide_refocus_that_left_guiding_running_reacquires_nothing()
{
    let script = GuideFocusScript::degraded_during_the_first_frame(Err(ToolCallError::Failed(
        "the sweep found no stars".to_owned(),
    )));
    let (tools, outcome, session) = run_guide_focus(script, 2, json!({})).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(count_calls(&tools, "get_guiding_stats"), 1);
    assert_eq!(count_calls(&tools, "slew"), 1);
    assert_eq!(session["reacquire"], json!(false));
}

#[tokio::test]
async fn test_golden_deep_sky_a_guider_that_cannot_answer_after_a_failed_guide_refocus_costs_nothing(
) {
    let script = GuideFocusScript {
        stats: Err(ToolCallError::Failed(
            "the guider did not answer".to_owned(),
        )),
        ..GuideFocusScript::degraded_during_the_first_frame(Err(ToolCallError::Failed(
            "the sweep found no stars".to_owned(),
        )))
    };
    let (tools, outcome, _) = run_guide_focus(script, 2, json!({})).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(count_calls(&tools, "slew"), 1);
}

#[tokio::test]
async fn test_golden_deep_sky_a_meridian_read_that_fails_skips_the_guide_refocus() {
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let params = deep_sky_params(
        &doc,
        json!({ "focus": false, "centering": false, "guide": true, "max_frames": 1,
                "park_on_finish": false }),
    );
    let tools = MockTools::new(|_, tool, _| match tool {
        "unpark" | "set_tracking" | "start_cooldown" | "start_warmup" | "slew"
        | "record_exposure" | "start_guiding" | "stop_guiding" => Ok(json!({})),
        "get_next_target" => Ok(planned_recommendation(Value::Null, Value::Null)),
        "capture" => Ok(json!({ "image_path": "/tmp/light.fits", "document_id": "doc-1" })),
        "get_meridian_status" => Err(ToolCallError::Failed("the mount did not answer".to_owned())),
        "get_train_info" => Ok(main_train_info()),
        other => panic!("unexpected tool call `{other}`"),
    });
    let events = buffered_events(&[("guide_focus_degraded", degraded("guide"))]);
    let (outcome, session) = run_params_with_events(&doc, &params, &tools, events).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(session["guide_refocus_due"], Value::Null);
}

#[tokio::test]
async fn test_golden_deep_sky_a_guide_refocus_near_the_flip_is_put_off_to_the_acquisitions_start() {
    // The flip is 1000 s away, inside focus_flip_clearance (1800) but not
    // yet due, so the rule walks nothing. The guider stopping by itself
    // during the same frame sends the next pass back through the
    // acquisition, whose start of guiding runs the walk.
    let script = GuideFocusScript {
        time_to_flip: json!(1000),
        during_capture: vec![
            (1, "guide_focus_degraded", degraded("guide")),
            (
                1,
                "guide_stopped",
                json!({ "reason": "guider", "stop_reason": "star_lost" }),
            ),
        ],
        ..GuideFocusScript::degraded_during_the_first_frame(Ok(walk_through_the_guide_camera()))
    };
    let (tools, outcome, session) = run_guide_focus(script, 2, json!({})).await;

    assert_eq!(outcome, RunOutcome::Completed);
    let names = tools.call_names();
    let second_start = names
        .iter()
        .enumerate()
        .filter(|(_, name)| *name == "start_guiding")
        .nth(1)
        .map(|(i, _)| i)
        .expect("the reacquisition starts guiding again");
    assert_eq!(
        names.iter().position(|name| name == "focus_train"),
        Some(second_start + 1),
        "the put-off walk runs right after the acquisition's start of guiding: {names:?}"
    );
    assert_eq!(
        calls_to(&tools, "focus_train"),
        vec![json!({ "train_id": "guide" })]
    );
    assert_eq!(
        session["guide_refocus_due"],
        Value::Null,
        "the run clears the flag"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_guide_refocus_put_off_for_the_flip_runs_after_its_restart() {
    // The flip is 200 s away: the rule puts the walk off during frame 1.
    // rp reports the flip due during frame 2 and reports it complete at
    // the rule's first read, so the rule starts guiding again and runs the
    // walk after it.
    let script = GuideFocusScript {
        time_to_flip: json!(200),
        during_capture: vec![
            (1, "guide_focus_degraded", degraded("guide")),
            (2, "meridian_flip_due", flip_due()),
        ],
        ..GuideFocusScript::degraded_during_the_first_frame(Ok(walk_through_the_guide_camera()))
    };
    let (tools, outcome, session) = run_guide_focus(script, 2, json!({})).await;

    assert_eq!(outcome, RunOutcome::Completed);
    let names = tools.call_names();
    let focus = names
        .iter()
        .position(|name| name == "focus_train")
        .expect("the put-off walk runs");
    assert_eq!(
        &names[focus - 3..=focus],
        [
            "acknowledge_meridian_flip",
            "get_meridian_status",
            "start_guiding",
            "focus_train"
        ],
        "the walk follows the flip's restart of guiding: {names:?}"
    );
    assert_eq!(count_calls(&tools, "focus_train"), 1);
    assert_eq!(session["guide_refocus_due"], Value::Null);
}

#[tokio::test]
async fn test_golden_deep_sky_a_resume_runs_a_guide_refocus_put_off_before_the_interruption() {
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let mut params = deep_sky_params(
        &doc,
        json!({ "focus": false, "centering": false, "guide": true, "max_frames": 1,
                "park_on_finish": false }),
    );
    params["_recovery"] = json!({ "reason": "safety_interruption" });
    let tools = MockTools::new(|_, tool, _| match tool {
        "unpark" | "set_tracking" | "start_cooldown" | "start_warmup" | "slew"
        | "record_exposure" | "start_guiding" | "stop_guiding" => Ok(json!({})),
        "get_next_target" => Ok(planned_recommendation(Value::Null, Value::Null)),
        "capture" => Ok(json!({ "image_path": "/tmp/light.fits", "document_id": "doc-1" })),
        "focus_train" => Ok(walk_through_the_guide_camera()),
        "get_train_info" => Ok(main_train_info()),
        other => panic!("unexpected tool call `{other}`"),
    });
    let dir = tempfile::tempdir().unwrap();
    {
        let mut blackboard = Blackboard::load(dir.path().join("session.json"))
            .await
            .unwrap();
        blackboard
            .set_path(&["guide_refocus_due".to_owned()], json!("guide"))
            .unwrap();
        blackboard.persist().await.unwrap();
    }
    let (outcome, session) = run_in(&dir, &doc, &params, &tools, &MockClock::new()).await;

    assert_eq!(outcome, RunOutcome::Completed);
    let names = tools.call_names();
    assert_eq!(
        &names[2..8],
        [
            "get_next_target",
            "unpark",
            "set_tracking",
            "slew",
            "start_guiding",
            "focus_train"
        ],
        "the resumed acquisition's start of guiding runs the put-off walk: {names:?}"
    );
    assert_eq!(
        calls_to(&tools, "focus_train"),
        vec![json!({ "train_id": "guide" })]
    );
    assert_eq!(session["guide_refocus_due"], Value::Null);
}

#[tokio::test]
async fn test_golden_deep_sky_a_guide_refocus_clear_of_the_flip_walks_at_once() {
    let script = GuideFocusScript {
        time_to_flip: json!(2101),
        ..GuideFocusScript::degraded_during_the_first_frame(Ok(walk_through_the_guide_camera()))
    };
    let (tools, outcome, session) = run_guide_focus(script, 1, json!({})).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(count_calls(&tools, "focus_train"), 1);
    assert_eq!(session["guide_refocus_due"], Value::Null);
}

// --- deep_sky.json: the flip rule --------------------------------------------

/// A guided run whose first frame sees rp report the flip due; rp answers
/// the acknowledgement as `acknowledged` and reports the flip's outcome
/// as `flip_outcome`.
fn flip_during_the_first_frame(
    acknowledged: bool,
    flip_outcome: Option<&'static str>,
) -> GuideFocusScript {
    GuideFocusScript {
        time_to_flip: json!(0),
        guide_focus: Ok(walk_through_the_guide_camera()),
        main_focus: Vec::new(),
        during_main_focus: Vec::new(),
        stats: Ok(json!({ "state": "guiding" })),
        during_capture: vec![(1, "meridian_flip_due", flip_due())],
        acknowledged,
        flip_outcome,
        flip_state: Some("due"),
        side_of_pier: "west",
        crossing: false,
        poll_due_after_capture: None,
    }
}

#[tokio::test]
async fn test_golden_deep_sky_an_acquisition_focuses_before_it_centres() {
    // A guided run with nothing happening during the frame and the flip far off.
    let script = GuideFocusScript {
        during_capture: Vec::new(),
        ..GuideFocusScript::degraded_during_the_first_frame(Ok(walk_through_the_guide_camera()))
    };
    let (tools, outcome, _) = run_guide_focus(
        script,
        1,
        json!({ "focus": true, "centering": true, "rotate": true }),
    )
    .await;

    assert_eq!(outcome, RunOutcome::Completed);
    let acquisition: Vec<String> = tools
        .call_names()
        .into_iter()
        .filter(|name| {
            matches!(
                name.as_str(),
                "slew" | "move_rotator" | "focus_train" | "center_on_target" | "start_guiding"
            )
        })
        .collect();
    assert_eq!(
        acquisition,
        [
            "slew",
            "move_rotator",
            "focus_train",
            "center_on_target",
            "start_guiding"
        ],
        "the acquisition rotates, then focuses, so its centring solves sharp stars, then guides"
    );
}

/// The calls from the rule's acknowledgement on, `n` of them.
fn from_the_acknowledgement(tools: &MockTools, n: usize) -> Vec<String> {
    let names = tools.call_names();
    let ack = names
        .iter()
        .position(|name| name == "acknowledge_meridian_flip")
        .expect("the rule acknowledges the flip");
    names[ack..ack + n].to_vec()
}

#[tokio::test]
async fn test_golden_deep_sky_a_due_flip_is_acknowledged_then_recentred_and_guided_after_rps_flip()
{
    let (tools, outcome, session) = run_guide_focus(
        flip_during_the_first_frame(true, Some("complete")),
        2,
        json!({ "centering": true }),
    )
    .await;

    assert_eq!(outcome, RunOutcome::Completed);
    let names = tools.call_names();
    assert_eq!(
        from_the_acknowledgement(&tools, 4),
        [
            "acknowledge_meridian_flip",
            "get_meridian_status",
            "center_on_target",
            "start_guiding"
        ],
        "rp flips and stops guiding itself; once rp reports the flip complete the rule \
         re-centres and guides again, focusing nothing while focus is off: {names:?}"
    );
    assert_eq!(
        count_calls(&tools, "slew"),
        1,
        "the acquisition's slew is the only one the document makes: {names:?}"
    );
    assert_eq!(
        count_calls(&tools, "stop_guiding"),
        1,
        "the shutdown's stop is the only one the document makes: {names:?}"
    );
    assert_eq!(session["flip_restart_guiding"], json!(false));
    assert_eq!(session["flip_outcome"], json!("complete"));
}

#[tokio::test]
async fn test_golden_deep_sky_a_completed_flip_focuses_the_imaging_train_before_guiding_starts_again(
) {
    let (tools, outcome, _) = run_guide_focus(
        flip_during_the_first_frame(true, Some("complete")),
        2,
        json!({ "focus": true, "centering": true, "rotate": true }),
    )
    .await;

    assert_eq!(outcome, RunOutcome::Completed);
    let names = tools.call_names();
    assert_eq!(
        from_the_acknowledgement(&tools, 6),
        [
            "acknowledge_meridian_flip",
            "get_meridian_status",
            "center_on_target",
            "move_rotator",
            "focus_train",
            "start_guiding"
        ],
        "after rp's flip: re-centre, restore the angle, focus, then guide: {names:?}"
    );
    let focus = calls_to(&tools, "focus_train");
    assert_eq!(
        focus.len(),
        2,
        "the acquisition's focus and the flip's: {names:?}"
    );
    assert_eq!(
        focus[1],
        json!({
            "train_id": "main",
            "center": {
                "train_id": "main",
                "ra": 0.7,
                "dec": 41,
                "duration": "5s",
                "tolerance_arcsec": 60,
                "max_attempts": 5
            }
        }),
        "the imaging train, with the committed target and the centering parameters"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_the_focus_after_a_flip_passes_no_center_when_centering_is_off() {
    let (tools, outcome, _) = run_guide_focus(
        flip_during_the_first_frame(true, Some("complete")),
        2,
        json!({ "focus": true }),
    )
    .await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        calls_to(&tools, "focus_train"),
        vec![json!({ "train_id": "main" }), json!({ "train_id": "main" })],
        "{:?}",
        tools.call_names()
    );
}

#[tokio::test]
async fn test_golden_deep_sky_the_focus_after_a_flip_records_its_focus() {
    // Two frames after the acquisition's focus, rp reports the flip due
    // during the second; the third frame follows the flip's focus.
    let (_, outcome, session) = run_guide_focus(
        GuideFocusScript {
            during_capture: vec![(2, "meridian_flip_due", flip_due())],
            main_focus: vec![Ok(main_walk()), Ok(second_main_walk())],
            ..flip_during_the_first_frame(true, Some("complete"))
        },
        3,
        json!({ "focus": true }),
    )
    .await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(session["last_focus_hfr"], json!(1.4));
    assert_eq!(session["last_focus_temperature"], json!(9.5));
    assert_eq!(
        session["frames_since_focus"],
        json!(1.0),
        "the flip's focus restarts the count: the frame after it alone, since the frame in \
         flight at the flip was taken before it"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_failed_focus_after_a_flip_still_guides_and_takes_the_frame() {
    let (tools, outcome, session) = run_guide_focus(
        GuideFocusScript {
            main_focus: vec![
                Ok(main_walk()),
                Err(ToolCallError::Failed("not_enough_stars".to_owned())),
            ],
            ..flip_during_the_first_frame(true, Some("complete"))
        },
        2,
        json!({ "focus": true }),
    )
    .await;

    assert_eq!(outcome, RunOutcome::Completed);
    let names = tools.call_names();
    assert_eq!(
        from_the_acknowledgement(&tools, 4),
        [
            "acknowledge_meridian_flip",
            "get_meridian_status",
            "focus_train",
            "start_guiding"
        ],
        "the failed focus is logged and guiding starts again: {names:?}"
    );
    assert_eq!(count_calls(&tools, "capture"), 2, "{names:?}");
    assert_eq!(
        session["last_focus_hfr"],
        json!(1.0),
        "a failed focus records nothing: the acquisition's focus stands"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_the_sweep_after_a_flip_wakes_no_refocus_rule() {
    // What the flip's sweep provokes reaches the rules once the flip
    // rule has ended, the flip's focus recorded. Its frame is untyped,
    // which the frame rules pass over, and a probe reading taken during
    // it, 9.0 °C, is judged against the flip's focus (9.5 °C), not the
    // acquisition's (10.0 °C), from which it is a full delta away. The
    // frame after the flip is recorded as the flip's HFR baseline.
    let (tools, outcome, session) = run_guide_focus(
        GuideFocusScript {
            during_capture: vec![
                (1, "meridian_flip_due", flip_due()),
                (2, "exposure_complete", light_frame("light-2")),
                (
                    2,
                    "frame_measured",
                    measured_frame(
                        "light-2",
                        "main",
                        json!("Light"),
                        json!(5.0),
                        taken_as("Ha", "5m", 29770),
                    ),
                ),
            ],
            main_focus: vec![Ok(main_walk()), Ok(second_main_walk())],
            during_main_focus: vec![
                (2, "exposure_complete", untyped_frame("sweep-1", "main")),
                (
                    2,
                    "temperature_changed",
                    json!({ "sensor": "main-focuser", "value": 9.0 }),
                ),
            ],
            ..flip_during_the_first_frame(true, Some("complete"))
        },
        2,
        json!({ "focus": true }),
    )
    .await;

    assert_eq!(outcome, RunOutcome::Completed);
    let names = tools.call_names();
    assert_eq!(session["baseline_hfr"], json!(5.0), "{session}");
    assert_eq!(
        count_calls(&tools, "focus_train"),
        2,
        "the acquisition's focus and the flip's: {names:?}"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_refocus_rules_sweep_does_not_wake_the_hfr_rule() {
    // The temperature rule refocuses during frame 1. Its sweep's frame,
    // drained once the rule has ended, finds the HFR rules awake and the
    // baseline cleared; it is untyped, so they pass it over rather than
    // recording a frame taken far from focus as the new baseline.
    let (tools, outcome, session) = run_guide_focus(
        GuideFocusScript {
            during_capture: vec![(
                1,
                "temperature_changed",
                json!({ "sensor": "main-focuser", "value": 20.0 }),
            )],
            during_main_focus: vec![
                (2, "exposure_complete", untyped_frame("sweep-1", "main")),
                (
                    2,
                    "frame_measured",
                    measured_frame(
                        "sweep-1",
                        "main",
                        Value::Null,
                        json!(9.0),
                        taken_as("Ha", "5m", 29766),
                    ),
                ),
            ],
            ..GuideFocusScript::degraded_during_the_first_frame(Ok(walk_through_the_guide_camera()))
        },
        2,
        json!({ "focus": true }),
    )
    .await;

    assert_eq!(outcome, RunOutcome::Completed);
    let names = tools.call_names();
    assert!(
        session.get("baseline_hfr").is_none_or(Value::is_null),
        "the sweep's frame is no baseline: {session}"
    );
    assert_eq!(
        calls_to(&tools, "focus_train")
            .iter()
            .filter(|args| args["train_id"] == "main")
            .count(),
        2,
        "the acquisition's focus and the temperature rule's: {names:?}"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_the_hfr_rules_read_only_the_imaging_trains_light_frames() {
    // Frame 1's measurement lands after a centring solve's, a guide
    // camera frame's, a Dark's through the imaging camera and another
    // train's light frame's, all taken as the same frame: only the
    // imaging train's own light frame is recorded as the baseline.
    let frame = |document_id: &str, train_id: &str, frame_type: Value, hfr: f64| {
        measured_frame(
            document_id,
            train_id,
            frame_type,
            json!(hfr),
            taken_as("Ha", "5m", 29766),
        )
    };
    let (tools, outcome, session) = run_guide_focus(
        GuideFocusScript {
            during_capture: vec![
                (
                    1,
                    "frame_measured",
                    frame("solve-1", "main", Value::Null, 0.5),
                ),
                (
                    1,
                    "frame_measured",
                    frame("guide-1", "guide", Value::Null, 0.6),
                ),
                (
                    1,
                    "frame_measured",
                    frame("dark-1", "main", json!("Dark"), 0.7),
                ),
                (
                    1,
                    "frame_measured",
                    frame("wide-1", "wide", json!("Light"), 0.8),
                ),
                (
                    1,
                    "frame_measured",
                    frame("light-1", "main", json!("Light"), 1.0),
                ),
            ],
            ..GuideFocusScript::degraded_during_the_first_frame(Ok(walk_through_the_guide_camera()))
        },
        1,
        json!({ "focus": true }),
    )
    .await;

    assert_eq!(outcome, RunOutcome::Completed, "{:?}", tools.call_names());
    assert_eq!(session["baseline_hfr"], json!(1.0), "{session}");
}

#[tokio::test]
async fn test_golden_deep_sky_the_focus_after_a_flip_precedes_the_put_off_guide_refocus() {
    // The flip is 200 s away: the rule puts the walk off during frame 1.
    // rp reports the flip due during frame 2 and complete at the rule's
    // first read.
    let script = GuideFocusScript {
        time_to_flip: json!(200),
        during_capture: vec![
            (1, "guide_focus_degraded", degraded("guide")),
            (2, "meridian_flip_due", flip_due()),
        ],
        ..GuideFocusScript::degraded_during_the_first_frame(Ok(walk_through_the_guide_camera()))
    };
    let (tools, outcome, _) = run_guide_focus(script, 2, json!({ "focus": true })).await;

    assert_eq!(outcome, RunOutcome::Completed);
    let names = tools.call_names();
    assert_eq!(
        from_the_acknowledgement(&tools, 5),
        [
            "acknowledge_meridian_flip",
            "get_meridian_status",
            "focus_train",
            "start_guiding",
            "focus_train"
        ],
        "{names:?}"
    );
    let focus = calls_to(&tools, "focus_train");
    assert_eq!(
        [&focus[1]["train_id"], &focus[2]["train_id"]],
        [&json!("main"), &json!("guide")],
        "the imaging train's focus, then the put-off walk of the guiding train: {names:?}"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_flip_that_did_not_complete_is_focused_by_the_acquisition_alone() {
    let (tools, outcome, _) = run_guide_focus(
        flip_during_the_first_frame(true, Some("failed")),
        2,
        json!({ "focus": true }),
    )
    .await;

    assert_eq!(outcome, RunOutcome::Completed);
    let names = tools.call_names();
    assert_eq!(
        from_the_acknowledgement(&tools, 6),
        [
            "acknowledge_meridian_flip",
            "get_meridian_status",
            "record_exposure",
            "get_next_target",
            "unpark",
            "set_tracking"
        ],
        "the rule moves nothing: the acquisition unparks: {names:?}"
    );
    assert_eq!(
        count_calls(&tools, "focus_train"),
        2,
        "the first acquisition's focus and the second's, after its slew: {names:?}"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_flip_rp_does_not_acknowledge_changes_nothing() {
    let (tools, outcome, session) = run_guide_focus(
        flip_during_the_first_frame(false, Some("complete")),
        2,
        json!({ "centering": true }),
    )
    .await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(count_calls(&tools, "acknowledge_meridian_flip"), 1);
    assert_eq!(
        count_calls(&tools, "get_meridian_status"),
        0,
        "nothing to wait for"
    );
    assert_eq!(
        count_calls(&tools, "center_on_target"),
        1,
        "the acquisition's centring is the only one"
    );
    assert_eq!(count_calls(&tools, "start_guiding"), 1);
    assert_eq!(session["flip_restart_guiding"], Value::Null);
}

#[tokio::test]
async fn test_golden_deep_sky_a_failed_flip_is_acquired_again_from_an_unpark() {
    let (tools, outcome, session) = run_guide_focus(
        flip_during_the_first_frame(true, Some("failed")),
        2,
        json!({}),
    )
    .await;

    assert_eq!(outcome, RunOutcome::Completed);
    let names = tools.call_names();
    assert_eq!(
        from_the_acknowledgement(&tools, 6),
        [
            "acknowledge_meridian_flip",
            "get_meridian_status",
            "record_exposure",
            "get_next_target",
            "unpark",
            "set_tracking"
        ],
        "rp parks for a failed flip, so the next pass acquires the target from an unpark: {names:?}"
    );
    assert_eq!(
        count_calls(&tools, "slew"),
        2,
        "the next pass acquires the target again from the slew: {names:?}"
    );
    assert_eq!(count_calls(&tools, "start_guiding"), 2, "{names:?}");
    assert_eq!(session["flip_restart_guiding"], json!(false));
    assert_eq!(session["reacquire"], json!(false));
    assert_eq!(session["parked"], json!(false), "the acquisition unparked");
}

#[tokio::test]
async fn test_golden_deep_sky_a_flip_rp_forgot_is_given_up_at_the_first_read() {
    // rp restarted mid-flip: no outcome under the flip's operation_id,
    // and the watch, found the flip due again, runs no flip.
    let (tools, outcome, session) =
        run_guide_focus(flip_during_the_first_frame(true, None), 2, json!({})).await;

    assert_eq!(outcome, RunOutcome::Completed);
    let names = tools.call_names();
    assert_eq!(
        from_the_acknowledgement(&tools, 6),
        [
            "acknowledge_meridian_flip",
            "get_meridian_status",
            "record_exposure",
            "get_next_target",
            "unpark",
            "set_tracking"
        ],
        "one read tells the flip is gone: {names:?}"
    );
    assert_eq!(session["flip_outcome"], json!("lost"));
    assert_eq!(count_calls(&tools, "slew"), 2, "{names:?}");
}

#[tokio::test]
async fn test_golden_deep_sky_a_flip_that_reports_no_outcome_gives_up_after_its_reads() {
    let (tools, outcome, _) = run_guide_focus(
        GuideFocusScript {
            flip_state: Some("flipping"),
            ..flip_during_the_first_frame(true, None)
        },
        2,
        json!({}),
    )
    .await;

    assert_eq!(outcome, RunOutcome::Completed);
    let names = tools.call_names();
    let ack = names
        .iter()
        .position(|name| name == "acknowledge_meridian_flip")
        .expect("the rule acknowledges the flip");
    let given_up = ack
        + 1
        + names[ack + 1..]
            .iter()
            .position(|name| name != "get_meridian_status")
            .expect("the rule gives up");
    // The meridian poll comes due during the rule's 30 minutes of waits
    // and reads once at the safe point after the rule, where polls run.
    assert_eq!(
        given_up - ack - 1,
        360 + 1,
        "the rule reads rp's status for at most 30 minutes, then the poll reads once"
    );
    assert_eq!(
        &names[given_up..given_up + 4],
        [
            "record_exposure",
            "get_next_target",
            "unpark",
            "set_tracking"
        ],
        "the next pass acquires the target from an unpark: {names:?}"
    );
    assert_eq!(count_calls(&tools, "slew"), 2, "{names:?}");
}

/// A guided run whose meridian poll comes due after its first frame, rp
/// reporting the mount on `side_of_pier` past the meridian with
/// `flip_state` as given.
fn past_the_meridian_with(
    flip_state: Option<&'static str>,
    side_of_pier: &'static str,
) -> GuideFocusScript {
    GuideFocusScript {
        time_to_flip: json!(0),
        guide_focus: Ok(walk_through_the_guide_camera()),
        main_focus: Vec::new(),
        during_main_focus: Vec::new(),
        stats: Ok(json!({ "state": "guiding" })),
        during_capture: Vec::new(),
        acknowledged: true,
        flip_outcome: None,
        flip_state,
        side_of_pier,
        crossing: false,
        poll_due_after_capture: Some(1),
    }
}

#[tokio::test]
async fn test_golden_deep_sky_with_rps_watch_off_a_mount_past_the_meridian_on_pier_west_is_acquired_again(
) {
    let (tools, outcome, _) =
        run_guide_focus(past_the_meridian_with(None, "west"), 2, json!({})).await;

    assert_eq!(outcome, RunOutcome::Completed);
    let names = tools.call_names();
    assert_eq!(
        count_calls(&tools, "slew"),
        2,
        "the next pass acquires the target again, and its slew flips a mount that splits by \
         hour angle: {names:?}"
    );
    assert_eq!(count_calls(&tools, "acknowledge_meridian_flip"), 0);
}

#[tokio::test]
async fn test_golden_deep_sky_with_rps_watch_off_a_target_still_crossing_is_imaged_on() {
    // rp would not have the target acquired yet, so the run does not ask
    // for it: it takes its next frame on pier West.
    let script = GuideFocusScript {
        crossing: true,
        ..past_the_meridian_with(None, "west")
    };
    let (tools, outcome, _) = run_guide_focus(script, 2, json!({})).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(count_calls(&tools, "slew"), 1, "{:?}", tools.call_names());
    assert!(
        calls_to(&tools, "get_next_target")
            .iter()
            .all(|args| args["reacquire"] == json!(false)),
        "{:?}",
        calls_to(&tools, "get_next_target")
    );
}

#[tokio::test]
async fn test_golden_deep_sky_with_rps_watch_on_the_poll_leaves_the_flip_to_rp() {
    let (tools, outcome, _) =
        run_guide_focus(past_the_meridian_with(Some("due"), "west"), 2, json!({})).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(count_calls(&tools, "slew"), 1, "{:?}", tools.call_names());
}

#[tokio::test]
async fn test_golden_deep_sky_with_rps_watch_off_a_mount_on_pier_east_is_left_alone() {
    let (tools, outcome, _) =
        run_guide_focus(past_the_meridian_with(None, "east"), 2, json!({})).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(count_calls(&tools, "slew"), 1, "{:?}", tools.call_names());
}

// --- deep_sky.json: the guide-run rules -------------------------------------

/// rp's `guide_stopped` payload for a run the guider ended by itself
/// (rp.md § Guide Run Watch).
fn stopped_by_the_guider(stop_reason: &str) -> Value {
    json!({ "reason": "guider", "stop_reason": stop_reason })
}

/// rp's `guide_stopped` payload for a stop rp was asked for.
fn stopped_on_request() -> Value {
    json!({ "reason": "requested", "stop_reason": null })
}

/// rp's `guide_star_lost` payload.
fn star_lost() -> Value {
    json!({ "lost_for_ms": 60000 })
}

/// What the guide-run-rule tests script.
struct GuideRunScript {
    /// Events pushed into the intake while the n-th `capture` (from 1)
    /// is in flight: the trigger they fire runs at the safe point after
    /// that capture.
    during_capture: Vec<(usize, &'static str, Value)>,
    /// Events pushed while the n-th `start_guiding` (from 1) is in
    /// flight.
    during_start: Vec<(usize, &'static str, Value)>,
    /// Events pushed while the n-th `get_next_target` (from 1) is in
    /// flight, so between two passes.
    during_plan: Vec<(usize, &'static str, Value)>,
    /// How many passes read a cooldown still running.
    held_passes: usize,
    /// The `state` every `get_guiding_stats` answers.
    stats_state: &'static str,
    /// The `start_guiding` calls (from 1) that fail, as a start on a
    /// frame with no star does.
    failing_starts: Vec<usize>,
}

impl GuideRunScript {
    fn new(stats_state: &'static str) -> Self {
        Self {
            during_capture: Vec::new(),
            during_start: Vec::new(),
            during_plan: Vec::new(),
            held_passes: 0,
            stats_state,
            failing_starts: Vec::new(),
        }
    }
}

/// The tools of a guided session on one target, scripted by `script`.
fn guide_run_tools(script: GuideRunScript) -> (MockTools, EventIntake) {
    let (tx, rx) = tokio::sync::mpsc::channel(64);
    let captures = std::sync::atomic::AtomicUsize::new(0);
    let starts = std::sync::atomic::AtomicUsize::new(0);
    let plans = std::sync::atomic::AtomicUsize::new(0);
    let cooling = vec![Ok(cooler_reads("cooling")); script.held_passes];
    let push = move |n: usize, events: &[(usize, &'static str, Value)]| {
        for (at, event, payload) in events {
            if *at == n {
                tx.try_send(EngineEvent {
                    event: (*event).to_owned(),
                    payload: payload.clone(),
                })
                .expect("the intake must accept the event");
            }
        }
    };
    let tools = MockTools::new(move |_, tool, _| match tool {
        "unpark" | "set_tracking" | "start_cooldown" | "start_warmup" | "slew"
        | "center_on_target" | "record_exposure" | "stop_guiding" | "park" => Ok(json!({})),
        "get_next_target" => {
            let n = plans.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            push(n, &script.during_plan);
            Ok(planned_recommendation(Value::Null, Value::Null))
        }
        // A retry's back-off moves the mock clock past the meridian
        // poll's interval, so the poll comes due.
        "get_meridian_status" => Ok(json!({ "time_to_flip_seconds": null })),
        "get_guiding_stats" => Ok(json!({
            "state": script.stats_state,
            "guiding": script.stats_state == "guiding",
        })),
        "capture" => {
            let n = captures.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            push(n, &script.during_capture);
            Ok(json!({ "image_path": "/tmp/light.fits", "document_id": "doc-1" }))
        }
        "start_guiding" => {
            let n = starts.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            push(n, &script.during_start);
            if script.failing_starts.contains(&n) {
                Err(ToolCallError::Failed(
                    "no star in the frame passed the selection".to_owned(),
                ))
            } else {
                Ok(json!({ "state": "guiding" }))
            }
        }
        "get_train_info" => Ok(main_train_info()),
        other => panic!("unexpected tool call `{other}`"),
    })
    .with_cooling(cooling);
    (tools, EventIntake::new(rx))
}

/// Run the deep-sky document guided, unfocused and unparked, for
/// `max_frames` frames, with or without centring.
async fn run_guide_run_rules(
    script: GuideRunScript,
    max_frames: u32,
    centering: bool,
) -> (MockTools, RunOutcome, Value) {
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let params = deep_sky_params(
        &doc,
        json!({
            "focus": false,
            "centering": centering,
            "guide": true,
            "max_frames": max_frames,
            "park_on_finish": false
        }),
    );
    let (tools, events) = guide_run_tools(script);
    let (outcome, session) = run_params_with_events(&doc, &params, &tools, events).await;
    (tools, outcome, session)
}

fn count_calls(tools: &MockTools, name: &str) -> usize {
    tools
        .call_names()
        .iter()
        .filter(|call| *call == name)
        .count()
}

#[tokio::test]
async fn test_golden_deep_sky_a_lost_star_starts_guiding_again_where_the_mount_points() {
    let mut script = GuideRunScript::new("star_lost");
    script.during_capture = vec![(2, "guide_star_lost", star_lost())];
    let (tools, outcome, _) = run_guide_run_rules(script, 3, true).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        tools.call_names(),
        vec![
            "get_train_info", // the cover's read: this train names no cover calibrator
            "start_cooldown",
            "get_next_target",
            "unpark",
            "set_tracking",
            "slew",
            "center_on_target",
            "start_guiding",
            "capture",
            "record_exposure",
            "get_next_target",
            "capture",
            // The rule reads the state and, the star still lost, asks
            // for a new selection: no stop, no slew, no centring.
            "get_guiding_stats",
            "start_guiding",
            "record_exposure",
            "get_next_target",
            "capture",
            "record_exposure",
            "stop_guiding",
            "start_warmup",
        ],
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_star_lost_event_drained_after_the_run_recovered_or_stopped_starts_nothing(
) {
    for state in ["guiding", "idle"] {
        let mut script = GuideRunScript::new(state);
        script.during_capture = vec![(1, "guide_star_lost", star_lost())];
        let (tools, outcome, _) = run_guide_run_rules(script, 2, false).await;

        assert_eq!(outcome, RunOutcome::Completed, "state {state}");
        assert_eq!(
            count_calls(&tools, "get_guiding_stats"),
            1,
            "the rule reads the state (state {state})"
        );
        assert_eq!(
            count_calls(&tools, "start_guiding"),
            1,
            "a guider found {state} is sent no start: the acquisition's is the only one"
        );
    }
}

#[tokio::test]
async fn test_golden_deep_sky_a_failed_selection_is_logged_and_asked_for_again_at_the_next_event() {
    let mut script = GuideRunScript::new("star_lost");
    script.during_capture = vec![
        (1, "guide_star_lost", star_lost()),
        (2, "guide_star_lost", star_lost()),
    ];
    script.failing_starts = vec![2, 3];
    let (tools, outcome, session) = run_guide_run_rules(script, 4, false).await;

    assert_eq!(
        outcome,
        RunOutcome::Completed,
        "a lost star never fails the session"
    );
    assert_eq!(
        count_calls(&tools, "start_guiding"),
        3,
        "the acquisition's start, then one start for each event, none retried"
    );
    assert_eq!(count_calls(&tools, "capture"), 4, "the frames go on");
    assert_eq!(count_calls(&tools, "slew"), 1);
    assert_eq!(session["total_frames"], json!(4.0));
}

#[tokio::test]
async fn test_golden_deep_sky_a_run_the_guider_stopped_is_acquired_again_from_the_slew_on() {
    let mut script = GuideRunScript::new("idle");
    script.during_capture = vec![(1, "guide_stopped", stopped_by_the_guider("mount_slewing"))];
    let (tools, outcome, session) = run_guide_run_rules(script, 3, true).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        tools.call_names(),
        vec![
            "get_train_info", // the cover's read: this train names no cover calibrator
            "start_cooldown",
            "get_next_target",
            "unpark",
            "set_tracking",
            "slew",
            "center_on_target",
            "start_guiding",
            // The exposure in flight is not aborted, and its frame is
            // recorded.
            "capture",
            "record_exposure",
            // The next pass acquires the same target again.
            "get_next_target",
            "stop_guiding",
            "slew",
            "center_on_target",
            "start_guiding",
            "capture",
            "record_exposure",
            "get_next_target",
            "capture",
            "record_exposure",
            "stop_guiding",
            "start_warmup",
        ],
    );
    assert_eq!(session["reacquire"], json!(false));
    assert_eq!(
        session["reacquisitions"],
        json!(0.0),
        "a frame recorded after the re-acquisition puts the count back to zero"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_requested_stop_starts_no_reacquisition() {
    let mut script = GuideRunScript::new("idle");
    script.during_capture = vec![(1, "guide_stopped", stopped_on_request())];
    let (tools, outcome, session) = run_guide_run_rules(script, 3, false).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(count_calls(&tools, "slew"), 1);
    assert_eq!(count_calls(&tools, "start_guiding"), 1);
    assert_eq!(session["reacquire"], json!(false));
}

#[tokio::test]
async fn test_golden_deep_sky_three_reacquisitions_with_no_frame_between_fail_the_session() {
    // The guider stops every run as it settles: each stop lands before
    // the pass's frame, so no frame is recorded with the flag unset.
    let mut script = GuideRunScript::new("idle");
    script.during_start = (1..=10)
        .map(|n| (n, "guide_stopped", stopped_by_the_guider("mount_parked")))
        .collect();
    let (tools, outcome, session) = run_guide_run_rules(script, 20, false).await;

    let error = failure(outcome);
    assert_eq!(
        error.message,
        "trigger `reacquire-on-guider-stop`: the guider stopped three re-acquired guide runs \
         in a row before a light frame was recorded under any of them"
    );
    assert_eq!(
        count_calls(&tools, "start_guiding"),
        4,
        "the first acquisition and three re-acquisitions; the fourth stop fails the session"
    );
    assert_eq!(count_calls(&tools, "slew"), 4);
    assert_eq!(session["reacquisitions"], json!(3.0));
    assert_eq!(
        tools.call_names().last().map(String::as_str),
        Some("start_warmup"),
        "the finally warms the camera however the run ends"
    );
}

/// The same guider while the camera cools down: the hold is no reason to
/// slew, focus and centre for as long as the cooldown takes.
#[tokio::test]
async fn test_golden_deep_sky_three_reacquisitions_in_a_row_fail_a_held_session_too() {
    let mut script = GuideRunScript::new("idle");
    script.held_passes = 20;
    script.during_start = (1..=10)
        .map(|n| (n, "guide_stopped", stopped_by_the_guider("mount_parked")))
        .collect();
    let (tools, outcome, session) = run_guide_run_rules(script, 20, false).await;

    failure(outcome);
    assert_eq!(count_calls(&tools, "start_guiding"), 4);
    assert_eq!(session["reacquisitions"], json!(3.0));
}

/// No frame can be recorded during a hold, so a run that guides through a
/// held pass puts the count back in its stead.
#[tokio::test]
async fn test_golden_deep_sky_guider_stops_during_a_hold_do_not_add_up() {
    let mut script = GuideRunScript::new("idle");
    script.held_passes = 7;
    script.during_plan = (2..=6)
        .map(|n| (n, "guide_stopped", stopped_by_the_guider("tracking_off")))
        .collect();
    let (tools, outcome, session) = run_guide_run_rules(script, 1, false).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(count_calls(&tools, "slew"), 6);
    assert_eq!(count_calls(&tools, "capture"), 1);
    assert_eq!(session["reacquisitions"], json!(0.0));
}

#[tokio::test]
async fn test_golden_deep_sky_reacquisitions_with_frames_between_never_fail_the_session() {
    // The guider stops a run now and then, with a frame recorded under
    // each re-acquired run: five stops, and none counted past one.
    let mut script = GuideRunScript::new("idle");
    script.during_capture = [1, 3, 5, 7, 9]
        .into_iter()
        .map(|n| (n, "guide_stopped", stopped_by_the_guider("tracking_off")))
        .collect();
    let (tools, outcome, session) = run_guide_run_rules(script, 10, false).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(count_calls(&tools, "slew"), 6);
    assert_eq!(count_calls(&tools, "start_guiding"), 6);
    assert_eq!(count_calls(&tools, "capture"), 10);
    assert_eq!(session["reacquisitions"], json!(0.0));
}

#[tokio::test]
async fn test_golden_deep_sky_a_reacquisition_whose_start_fails_three_times_is_acquired_again() {
    let mut script = GuideRunScript::new("idle");
    script.during_capture = vec![(
        1,
        "guide_stopped",
        stopped_by_the_guider("pier_side_changed"),
    )];
    script.failing_starts = vec![2, 3, 4];
    let (tools, outcome, session) = run_guide_run_rules(script, 2, false).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        count_calls(&tools, "start_guiding"),
        5,
        "the first acquisition's start, the re-acquisition's three, and the next acquisition's"
    );
    assert_eq!(
        count_calls(&tools, "slew"),
        3,
        "the first acquisition, the re-acquisition and the next acquisition"
    );
    assert_eq!(count_calls(&tools, "capture"), 2);
    assert_eq!(session["failed_acquisitions"], json!(0.0));
}

#[tokio::test]
async fn test_golden_deep_sky_a_reacquisition_whose_starts_fail_and_the_acquisition_after_it_fail_the_session(
) {
    let mut script = GuideRunScript::new("idle");
    script.during_capture = vec![(
        1,
        "guide_stopped",
        stopped_by_the_guider("pier_side_changed"),
    )];
    script.failing_starts = (2..=7).collect();
    let (tools, outcome, _) = run_guide_run_rules(script, 5, false).await;

    let error = failure(outcome);
    assert_eq!(
        error.message,
        "tool `start_guiding` failed after 3 attempts: no star in the frame passed the selection"
    );
    assert_eq!(
        count_calls(&tools, "start_guiding"),
        7,
        "the first acquisition's start, then three for each of the two acquisitions that fail"
    );
    assert_eq!(count_calls(&tools, "capture"), 1);
}

#[tokio::test]
async fn test_golden_deep_sky_guide_run_rules_stay_silent_without_guide() {
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let params = deep_sky_params(
        &doc,
        json!({
            "focus": false,
            "centering": false,
            "max_frames": 2,
            "park_on_finish": false
        }),
    );
    let mut script = GuideRunScript::new("star_lost");
    script.during_capture = vec![
        (1, "guide_star_lost", star_lost()),
        (1, "guide_stopped", stopped_by_the_guider("mount_slewing")),
    ];
    let (tools, events) = guide_run_tools(script);
    let (outcome, session) = run_params_with_events(&doc, &params, &tools, events).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(count_calls(&tools, "get_guiding_stats"), 0);
    assert_eq!(count_calls(&tools, "start_guiding"), 0);
    assert_eq!(count_calls(&tools, "slew"), 1);
    assert_eq!(session["reacquire"], json!(false));
}

// --- deep_sky.json: refocus-on-temperature ----------------------------------

/// What the temperature-rule tests script: the imaging train's
/// `get_train_info` answer, the `focus_train` results in call order (the
/// last one repeats), and an event pushed into the intake during every
/// `capture` — the moment a probe drift arrives mid-frame.
struct TemperatureScript {
    train_info: Result<Value, ToolCallError>,
    focus_results: Vec<Value>,
    event_on_capture: Option<(&'static str, Value)>,
    /// What every `get_meridian_status` answers as `time_to_flip_seconds`.
    time_to_flip: Value,
}

fn temperature_tools(script: TemperatureScript) -> (MockTools, EventIntake) {
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    let focus_results = Mutex::new(VecDeque::from(script.focus_results));
    let tools = MockTools::new(move |_, tool, _| match tool {
        "unpark" | "set_tracking" | "start_cooldown" | "start_warmup" | "slew"
        | "record_exposure" => Ok(json!({})),
        "get_next_target" => Ok(planned_recommendation(Value::Null, Value::Null)),
        "get_train_info" => script.train_info.clone(),
        "get_meridian_status" => Ok(json!({
            "time_to_flip_seconds": script.time_to_flip,
            "flip_state": "idle",
        })),
        // Reached only when the cover's read failed: rp's answer for a
        // train with no cover calibrator.
        "open_cover" | "close_cover" => Err(ToolCallError::Failed(
            "train 'main' has no cover calibrator".to_owned(),
        )),
        "focus_train" => {
            let mut queue = focus_results.lock().unwrap();
            let result = queue
                .front()
                .cloned()
                .expect("the script must supply at least one focus_train result");
            if queue.len() > 1 {
                queue.pop_front();
            }
            Ok(result)
        }
        "capture" => {
            if let Some((event, payload)) = &script.event_on_capture {
                tx.try_send(EngineEvent {
                    event: (*event).to_owned(),
                    payload: payload.clone(),
                })
                .expect("the intake must accept the scripted event");
            }
            Ok(json!({ "image_path": "/tmp/light.fits", "document_id": "doc-1" }))
        }
        other => panic!("unexpected tool call `{other}`"),
    });
    (tools, EventIntake::new(rx))
}

fn main_train_info() -> Value {
    json!({
        "train_id": "main",
        "purpose": "imaging",
        "camera_id": "main-cam",
        "focusers": ["main-focuser"],
        "terminal_focuser_id": "main-focuser",
    })
}

fn focus_result(temperature_c: Value) -> Value {
    json!({
        "position": 29766,
        "hfr": 1.0,
        "best_position": 29766,
        "best_hfr": 1.0,
        "confirmed": true,
        "temperature_c": temperature_c,
    })
}

fn temperature_params(doc: &Document, extra: Value) -> Value {
    let mut overrides = json!({
        "focus": true,
        "centering": false,
        "max_frames": 1,
        "park_on_finish": false
    });
    if let (Some(base), Some(more)) = (overrides.as_object_mut(), extra.as_object()) {
        for (k, v) in more {
            base.insert(k.clone(), v.clone());
        }
    }
    deep_sky_params(doc, overrides)
}

fn calls_to(tools: &MockTools, name: &str) -> Vec<Value> {
    tools
        .calls()
        .into_iter()
        .filter(|(called, _)| called == name)
        .map(|(_, args)| args)
        .collect()
}

#[tokio::test]
async fn test_golden_deep_sky_refocuses_when_the_imaging_focuser_drifts_past_the_delta() {
    // The acquisition sweep records 10.0 °C; a temperature_changed for
    // the imaging train's terminal focuser at 11.2 °C (1.2 past the
    // default 1.0 delta) refocuses the imaging train and records the
    // new sweep's temperature as the next baseline.
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let params = temperature_params(&doc, json!({}));
    let (tools, events) = temperature_tools(TemperatureScript {
        time_to_flip: Value::Null,
        train_info: Ok(main_train_info()),
        focus_results: vec![focus_result(json!(10.0)), focus_result(json!(11.3))],
        event_on_capture: Some((
            "temperature_changed",
            json!({ "sensor": "main-focuser", "value": 11.2 }),
        )),
    });
    let (outcome, session) = run_params_with_events(&doc, &params, &tools, events).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        calls_to(&tools, "get_train_info"),
        vec![json!({ "train_id": "main" }), json!({ "train_id": "main" })],
        "the session learns its focuser from get_train_info once; the other read is the cover's"
    );
    assert_eq!(
        calls_to(&tools, "focus_train"),
        vec![json!({ "train_id": "main" }), json!({ "train_id": "main" })],
        "the drift must refocus the imaging train, addressed by train"
    );
    assert_eq!(session["focuser_id"], json!("main-focuser"));
    assert_eq!(session["last_focus_temperature"], json!(11.3));
}

#[tokio::test]
async fn test_golden_deep_sky_a_temperature_refocus_close_to_the_flip_is_left_to_the_flip() {
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let params = temperature_params(&doc, json!({}));
    let (tools, events) = temperature_tools(TemperatureScript {
        time_to_flip: json!(200),
        train_info: Ok(main_train_info()),
        focus_results: vec![focus_result(json!(10.0)), focus_result(json!(11.3))],
        event_on_capture: Some((
            "temperature_changed",
            json!({ "sensor": "main-focuser", "value": 11.2 }),
        )),
    });
    let (outcome, session) = run_params_with_events(&doc, &params, &tools, events).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        count_calls(&tools, "focus_train"),
        1,
        "the acquisition's alone"
    );
    assert_eq!(
        session["last_focus_temperature"],
        json!(10.0),
        "the drift stays measured against the last focus made"
    );
}

/// A drift of exactly the delta refocuses: 2.3 °C to 1.3 °C is 1.0 °C,
/// though the bare difference computes as 0.9999999999999998.
#[tokio::test]
async fn test_golden_deep_sky_refocuses_on_a_drift_of_exactly_the_delta() {
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let params = temperature_params(&doc, json!({}));
    let (tools, events) = temperature_tools(TemperatureScript {
        time_to_flip: Value::Null,
        train_info: Ok(main_train_info()),
        focus_results: vec![focus_result(json!(2.3)), focus_result(json!(1.3))],
        event_on_capture: Some((
            "temperature_changed",
            json!({ "sensor": "main-focuser", "value": 1.3 }),
        )),
    });
    let (outcome, session) = run_params_with_events(&doc, &params, &tools, events).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        calls_to(&tools, "focus_train").len(),
        2,
        "a drift of exactly the 1.0 delta must refocus"
    );
    assert_eq!(session["last_focus_temperature"], json!(1.3));
}

/// The same at a configured delta: 15.9 °C to 16.4 °C is 0.5 °C, though
/// the bare difference computes as 0.4999999999999982.
#[tokio::test]
async fn test_golden_deep_sky_refocuses_on_a_drift_of_exactly_a_configured_delta() {
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let params = temperature_params(&doc, json!({ "refocus_temperature_delta": 0.5 }));
    let (tools, events) = temperature_tools(TemperatureScript {
        time_to_flip: Value::Null,
        train_info: Ok(main_train_info()),
        focus_results: vec![focus_result(json!(15.9)), focus_result(json!(16.4))],
        event_on_capture: Some((
            "temperature_changed",
            json!({ "sensor": "main-focuser", "value": 16.4 }),
        )),
    });
    let (outcome, _) = run_params_with_events(&doc, &params, &tools, events).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        calls_to(&tools, "focus_train").len(),
        2,
        "a drift of exactly the 0.5 delta must refocus"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_temperature_rule_stays_silent_below_the_delta() {
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let params = temperature_params(&doc, json!({}));
    let (tools, events) = temperature_tools(TemperatureScript {
        time_to_flip: Value::Null,
        train_info: Ok(main_train_info()),
        focus_results: vec![focus_result(json!(10.0))],
        event_on_capture: Some((
            "temperature_changed",
            json!({ "sensor": "main-focuser", "value": 10.8 }),
        )),
    });
    let (outcome, session) = run_params_with_events(&doc, &params, &tools, events).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        calls_to(&tools, "focus_train").len(),
        1,
        "0.8 °C is under the 1.0 delta"
    );
    assert_eq!(session["last_focus_temperature"], json!(10.0));
}

#[tokio::test]
async fn test_golden_deep_sky_temperature_rule_ignores_another_focusers_probe() {
    // A guiding train's own focuser drifting must not refocus the
    // imaging train: the event's sensor has to be the terminal focuser
    // the session learned for its train.
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let params = temperature_params(&doc, json!({}));
    let (tools, events) = temperature_tools(TemperatureScript {
        time_to_flip: Value::Null,
        train_info: Ok(main_train_info()),
        focus_results: vec![focus_result(json!(10.0))],
        event_on_capture: Some((
            "temperature_changed",
            json!({ "sensor": "guide-focuser", "value": 15.0 }),
        )),
    });
    let (outcome, _) = run_params_with_events(&doc, &params, &tools, events).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(calls_to(&tools, "focus_train").len(), 1);
}

#[tokio::test]
async fn test_golden_deep_sky_temperature_rule_is_off_at_a_zero_delta() {
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let params = temperature_params(&doc, json!({ "refocus_temperature_delta": 0 }));
    let (tools, events) = temperature_tools(TemperatureScript {
        time_to_flip: Value::Null,
        train_info: Ok(main_train_info()),
        focus_results: vec![focus_result(json!(10.0))],
        event_on_capture: Some((
            "temperature_changed",
            json!({ "sensor": "main-focuser", "value": 15.0 }),
        )),
    });
    let (outcome, _) = run_params_with_events(&doc, &params, &tools, events).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(calls_to(&tools, "focus_train").len(), 1);
}

#[tokio::test]
async fn test_golden_deep_sky_temperature_rule_waits_for_a_focus_to_record_a_baseline() {
    // An event that arrives before any sweep has recorded a temperature
    // has nothing to compare against and is dropped, not deferred.
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let params = temperature_params(&doc, json!({}));
    let (tools, _quiet) = temperature_tools(TemperatureScript {
        time_to_flip: Value::Null,
        train_info: Ok(main_train_info()),
        focus_results: vec![focus_result(json!(10.0))],
        event_on_capture: None,
    });
    let events = buffered_events(&[(
        "temperature_changed",
        json!({ "sensor": "main-focuser", "value": 15.0 }),
    )]);
    let (outcome, session) = run_params_with_events(&doc, &params, &tools, events).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(calls_to(&tools, "focus_train").len(), 1);
    assert_eq!(session["last_focus_temperature"], json!(10.0));
}

#[tokio::test]
async fn test_golden_deep_sky_a_null_focus_temperature_keeps_the_previous_baseline() {
    // The refocus the drift provoked reads no temperature (a probe
    // that failed mid-sweep): the baseline stays at the last reading a
    // sweep did record, so the next drift is still measured from it.
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let params = temperature_params(&doc, json!({}));
    let (tools, events) = temperature_tools(TemperatureScript {
        time_to_flip: Value::Null,
        train_info: Ok(main_train_info()),
        focus_results: vec![focus_result(json!(10.0)), focus_result(Value::Null)],
        event_on_capture: Some((
            "temperature_changed",
            json!({ "sensor": "main-focuser", "value": 11.2 }),
        )),
    });
    let (outcome, session) = run_params_with_events(&doc, &params, &tools, events).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(calls_to(&tools, "focus_train").len(), 2);
    assert_eq!(session["last_focus_temperature"], json!(10.0));
}

#[tokio::test]
async fn test_golden_deep_sky_the_frame_count_refocus_records_its_temperature_too() {
    // Every focus site records the temperature: the frame-count sweep's
    // reading, before the second frame, replaces the acquisition sweep's.
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let params = temperature_params(
        &doc,
        json!({ "max_frames": 2, "refocus_every": 1, "refocus_hfr_factor": 0 }),
    );
    let (tools, events) = temperature_tools(TemperatureScript {
        time_to_flip: Value::Null,
        train_info: Ok(main_train_info()),
        focus_results: vec![focus_result(json!(10.0)), focus_result(json!(12.0))],
        event_on_capture: None,
    });
    let (outcome, session) = run_params_with_events(&doc, &params, &tools, events).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(calls_to(&tools, "focus_train").len(), 2);
    assert_eq!(session["last_focus_temperature"], json!(12.0));
}

#[tokio::test]
async fn test_golden_deep_sky_temperature_rule_is_off_when_the_train_cannot_be_described() {
    // A failed get_train_info leaves the session without a focuser id;
    // the night still runs, and a drift cannot fire a sweep it could
    // not address.
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let params = temperature_params(&doc, json!({}));
    let (tools, events) = temperature_tools(TemperatureScript {
        time_to_flip: Value::Null,
        train_info: Err(ToolCallError::Failed("rp went away".to_owned())),
        focus_results: vec![focus_result(json!(10.0))],
        event_on_capture: Some((
            "temperature_changed",
            json!({ "sensor": "main-focuser", "value": 15.0 }),
        )),
    });
    let (outcome, session) = run_params_with_events(&doc, &params, &tools, events).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(calls_to(&tools, "focus_train").len(), 1);
    assert!(
        session.get("focuser_id").is_none_or(Value::is_null),
        "no focuser id may be recorded from a failed get_train_info: {session}"
    );
    assert_eq!(
        calls_to(&tools, "open_cover").len(),
        1,
        "a cover that could not be read is opened once, and its failure ends nothing"
    );
}

// --- the HFR rules --------------------------------------------------------

/// A night for the golden document's HFR rules. The n-th `capture`,
/// counted from 1, takes the light frame `light-<n>` and raises its
/// `exposure_complete` while in flight. A capture that names `measure`
/// raises its `frame_measured` too, with `hfr[n - 1]`, taken as its
/// target, the wheel's filter, its duration and where the focuser
/// stands: while in flight, or, `measured_late`, while the next capture
/// is, as rp measures a frame while the next one exposes (rp.md
/// § Capture Tool Details, Measuring the frame). Each capture moves the
/// clock `minutes_per_frame`. The focuser stands at 29000 until a
/// `focus_train` that succeeds leaves it at its result's `position`.
struct HfrScript {
    /// What the n-th `get_next_target` answers; `end_of_session` past the
    /// end.
    planner: Vec<Value>,
    /// The HFR rp measures on `light-<n>`, from 1.
    hfr: Vec<Value>,
    /// What the n-th `focus_train` answers; [`main_walk`] past the end.
    focus: Vec<Result<Value, ToolCallError>>,
    /// Events raised while the n-th `capture` (from 1) is in flight,
    /// after its own frame's.
    during_capture: Vec<(usize, &'static str, Value)>,
    /// The minutes each `capture` moves the clock.
    minutes_per_frame: u64,
    /// Whether a frame's `frame_measured` comes while the next capture is
    /// in flight rather than its own.
    measured_late: bool,
    /// What every `get_meridian_status` answers as `time_to_flip_seconds`.
    time_to_flip: Value,
}

impl HfrScript {
    /// One 300-second Hα frame of M31 per HFR, each 20 minutes after the
    /// last, so the degradation rule's 15-minute cooldown has passed by
    /// every frame.
    fn frames(hfr: Vec<Value>) -> Self {
        Self {
            planner: hfr
                .iter()
                .map(|_| planned_recommendation(json!("Ha"), json!(300)))
                .collect(),
            hfr,
            focus: Vec::new(),
            during_capture: Vec::new(),
            minutes_per_frame: 20,
            measured_late: false,
            time_to_flip: Value::Null,
        }
    }
}

fn hfr_tools(script: HfrScript, clock: std::sync::Arc<MockClock>) -> (MockTools, EventIntake) {
    let (tx, rx) = tokio::sync::mpsc::channel(64);
    let planner = Mutex::new(VecDeque::from(script.planner));
    let focus = Mutex::new(VecDeque::from(script.focus));
    let captures = std::sync::atomic::AtomicUsize::new(0);
    let filter = Mutex::new(Value::Null);
    let position = Mutex::new(json!(29000));
    let measured_late = Mutex::new(None::<Value>);
    let send = move |event: &str, payload: Value| {
        tx.try_send(EngineEvent {
            event: event.to_owned(),
            payload,
        })
        .expect("the intake must accept the event");
    };
    let tools = MockTools::new(move |_, tool, args| match tool {
        "unpark" | "set_tracking" | "start_cooldown" | "start_warmup" | "slew"
        | "center_on_target" | "record_exposure" => Ok(json!({})),
        "set_filter" => {
            *filter.lock().unwrap() = args.get("filter_name").cloned().unwrap_or_default();
            Ok(json!({}))
        }
        "get_train_info" => Ok(main_train_info()),
        "get_meridian_status" => Ok(json!({
            "time_to_flip_seconds": script.time_to_flip,
            "flip_state": "idle",
        })),
        "capture" => {
            let n = captures.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            let document_id = format!("light-{n}");
            // The previous frame, measured while this one exposes.
            if let Some(previous) = measured_late.lock().unwrap().take() {
                send("frame_measured", previous);
            }
            send("exposure_complete", light_frame(&document_id));
            if args.get("measure").is_some() {
                let measured = measured_frame(
                    &document_id,
                    "main",
                    json!("Light"),
                    script.hfr[n - 1].clone(),
                    json!({
                        "target": args.get("target").cloned().unwrap_or_default(),
                        "filter": *filter.lock().unwrap(),
                        "binning": args.get("binning").cloned().unwrap_or_default(),
                        "readout_mode": args.get("readout_mode").cloned().unwrap_or_default(),
                        "duration": args.get("duration").cloned().unwrap_or_default(),
                        "focuser_position": *position.lock().unwrap(),
                    }),
                );
                if script.measured_late {
                    *measured_late.lock().unwrap() = Some(measured);
                } else {
                    send("frame_measured", measured);
                }
            }
            for (at, event, payload) in &script.during_capture {
                if *at == n {
                    send(event, payload.clone());
                }
            }
            clock.advance(Duration::from_secs(script.minutes_per_frame * 60));
            Ok(json!({ "image_path": "/tmp/light.fits", "document_id": document_id }))
        }
        "focus_train" => {
            let result = focus
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Ok(main_walk()));
            if let Ok(walk) = &result {
                *position.lock().unwrap() = walk["position"].clone();
            }
            result
        }
        "get_next_target" => Ok(planner.lock().unwrap().pop_front().unwrap_or_else(
            || json!({ "target": null, "reason": "end_of_session", "exposure": null }),
        )),
        other => panic!("unexpected tool call `{other}`"),
    });
    (tools, EventIntake::new(rx))
}

/// Run the golden document against [`hfr_tools`] with focus on, centering
/// off and no frame budget, `overrides` on top.
async fn run_hfr(script: HfrScript, overrides: Value) -> (MockTools, RunOutcome, Value) {
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let mut supplied = json!({
        "focus": true,
        "centering": false,
        "max_frames": 0,
        "park_on_finish": false
    });
    if let (Some(base), Some(extra)) = (supplied.as_object_mut(), overrides.as_object()) {
        for (k, v) in extra {
            base.insert(k.clone(), v.clone());
        }
    }
    let params = deep_sky_params(&doc, supplied);
    let clock = std::sync::Arc::new(MockClock::new());
    let (tools, events) = hfr_tools(script, clock.clone());
    let dir = tempfile::tempdir().unwrap();
    let mut blackboard = Blackboard::load(dir.path().join("session.json"))
        .await
        .unwrap();
    let outcome = run(
        &doc,
        &params,
        &mut blackboard,
        &tools,
        &SharedClock(clock),
        events,
    )
    .await;
    let session = blackboard.value().clone();
    (tools, outcome, session)
}

/// A walk of the imaging train's own focuser whose best HFR is `hfr`.
fn main_walk_at(hfr: f64) -> Value {
    let mut walk = main_walk();
    walk["hfr"] = json!(hfr);
    walk["best_hfr"] = json!(hfr);
    walk
}

/// A walk of the imaging train's own focuser that leaves it at
/// `position`.
fn main_walk_to(position: i64) -> Value {
    let mut walk = main_walk();
    walk["position"] = json!(position);
    walk
}

/// Where in the run's calls each `capture` and `focus_train` came, in
/// order, as `C` and `F`.
fn captures_and_focuses(tools: &MockTools) -> String {
    tools
        .call_names()
        .iter()
        .filter_map(|name| match name.as_str() {
            "capture" => Some('C'),
            "focus_train" => Some('F'),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn test_golden_deep_sky_light_frames_answer_at_download_and_are_measured_by_rp() {
    // Each light frame's capture answers at download, so the next
    // exposure starts while rp writes the frame, and names the HFR
    // rules' measurement policy, so rp measures it as it writes it: no
    // measure_basic runs between frames.
    let (tools, outcome, _) =
        run_hfr(HfrScript::frames(vec![json!(1.0), json!(1.0)]), json!({})).await;

    assert_eq!(outcome, RunOutcome::Completed);
    for capture in calls_to(&tools, "capture") {
        assert_eq!(capture["answer_at"], json!("downloaded"), "{capture}");
        assert_eq!(
            capture["measure"],
            json!({ "min_area": 5, "max_area": 65536 }),
            "{capture}"
        );
    }
    assert_eq!(count_calls(&tools, "measure_basic"), 0);
}

#[tokio::test]
async fn test_golden_deep_sky_light_frames_at_a_steady_hfr_do_not_refocus() {
    // rig2's 5-minute Hα frames of Andromeda: their HFR holds between
    // 1.04 and 1.24 px with no trend, while the focus run's best is
    // 0.76 px. The first frame is the baseline, and every frame after it
    // is held against it, even at the shipped factor of 1.2, tighter than
    // the 1.5 rig2 runs. Against the focus run's 0.76 px every one of
    // them would refocus.
    let mut hfr = vec![json!(1.15); 16];
    for (frame, measured) in [
        (1, 1.099),
        (2, 1.239),
        (5, 1.224),
        (8, 1.036),
        (11, 1.149),
        (14, 1.201),
    ] {
        hfr[frame - 1] = json!(measured);
    }
    let script = HfrScript {
        focus: vec![Ok(main_walk_at(0.76))],
        minutes_per_frame: 5,
        ..HfrScript::frames(hfr)
    };
    let (tools, outcome, session) = run_hfr(script, json!({})).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        count_calls(&tools, "focus_train"),
        1,
        "the acquisition's focus alone: {:?}",
        tools.call_names()
    );
    assert_eq!(session["baseline_hfr"], json!(1.099));
    assert_eq!(
        session["last_focus_hfr"],
        json!(0.76),
        "the focus run's HFR is still recorded"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_an_hfr_refocus_close_to_the_flip_is_left_to_the_flip() {
    let script = HfrScript {
        time_to_flip: json!(200),
        ..HfrScript::frames(vec![json!(1.0), json!(1.3), json!(1.25)])
    };
    let (tools, outcome, session) = run_hfr(script, json!({})).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        count_calls(&tools, "focus_train"),
        1,
        "the acquisition's alone"
    );
    assert_eq!(
        session["baseline_hfr"],
        json!(1.0),
        "the baseline stands: {session}"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_frame_count_refocus_close_to_the_flip_stays_due() {
    let script = HfrScript {
        time_to_flip: json!(200),
        ..HfrScript::frames(vec![json!(1.0), json!(1.0), json!(1.0)])
    };
    let (tools, outcome, session) = run_hfr(
        script,
        json!({ "refocus_every": 2, "refocus_hfr_factor": 0 }),
    )
    .await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(count_calls(&tools, "capture"), 3);
    assert_eq!(
        count_calls(&tools, "focus_train"),
        1,
        "the acquisition's alone"
    );
    assert_eq!(session["frames_since_focus"], json!(3.0), "{session}");
}

#[tokio::test]
async fn test_golden_deep_sky_a_light_frame_past_the_factor_refocuses_and_the_next_is_the_baseline()
{
    let script = HfrScript {
        focus: vec![Ok(main_walk()), Ok(second_main_walk())],
        ..HfrScript::frames(vec![json!(1.0), json!(1.3), json!(1.25)])
    };
    let (tools, outcome, session) = run_hfr(script, json!({})).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        captures_and_focuses(&tools),
        "FCCFC",
        "the acquisition's focus, and the HFR rule's after light-2"
    );
    assert_eq!(
        session["baseline_hfr"],
        json!(1.25),
        "the frame after the refocus is the new baseline"
    );
    assert_eq!(session["baseline_frame"]["focuser_position"], json!(29770));
}

#[tokio::test]
async fn test_golden_deep_sky_a_light_frame_at_exactly_the_factor_does_not_refocus() {
    // 0.6 × 1.5 computes as 0.8999999999999999: compared bare, a frame at
    // 0.9 px would exceed it. In milli-pixels the two are equal, and the
    // first frame past them, 0.901 px, refocuses.
    let script = HfrScript::frames(vec![json!(0.6), json!(0.9), json!(0.901)]);
    let (tools, outcome, _) = run_hfr(script, json!({ "refocus_hfr_factor": 1.5 })).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        captures_and_focuses(&tools),
        "FCCCF",
        "light-2, at exactly the factor, does not refocus; light-3, past it, does"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_light_frame_with_no_measured_star_leaves_the_baseline_to_the_next()
{
    let script = HfrScript::frames(vec![Value::Null, json!(1.0), json!(1.1)]);
    let (tools, outcome, session) = run_hfr(script, json!({})).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(session["baseline_hfr"], json!(1.0));
    assert_eq!(count_calls(&tools, "focus_train"), 1);
}

#[tokio::test]
async fn test_golden_deep_sky_a_filter_change_whose_focus_failed_records_a_new_baseline() {
    // Blue's frames measure larger than Red's at the same focus. The
    // focus after the change fails, and leaves the focuser where it was,
    // so nothing clears Red's baseline but the frame: Blue's first frame
    // is recorded as Blue's.
    let script = HfrScript {
        planner: vec![
            planned_recommendation(json!("Red"), json!(300)),
            planned_recommendation(json!("Red"), json!(300)),
            planned_recommendation(json!("Blue"), json!(300)),
            planned_recommendation(json!("Blue"), json!(300)),
        ],
        focus: vec![
            Ok(main_walk()),
            Err(ToolCallError::Failed("not_enough_stars".to_owned())),
        ],
        ..HfrScript::frames(vec![json!(1.0), json!(1.0), json!(2.0), json!(2.1)])
    };
    let (tools, outcome, session) = run_hfr(script, json!({})).await;

    assert_eq!(outcome, RunOutcome::Completed);
    let names = tools.call_names();
    assert_eq!(
        count_calls(&tools, "focus_train"),
        2,
        "the acquisition's focus and the failed one after the change, and no HFR refocus: \
         {names:?}"
    );
    assert_eq!(session["baseline_hfr"], json!(2.0), "{session}");
    assert_eq!(
        session["baseline_frame"]["filter"],
        json!("Blue"),
        "{session}"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_goal_of_another_duration_records_a_new_baseline() {
    let script = HfrScript {
        planner: vec![
            planned_recommendation(json!("Ha"), json!(60)),
            planned_recommendation(json!("Ha"), json!(60)),
            planned_recommendation(json!("Ha"), json!(300)),
            planned_recommendation(json!("Ha"), json!(300)),
        ],
        ..HfrScript::frames(vec![json!(1.0), json!(1.0), json!(1.5), json!(1.5)])
    };
    let (tools, outcome, session) = run_hfr(script, json!({})).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        count_calls(&tools, "focus_train"),
        1,
        "the 300-second frames are held against the first of them: {:?}",
        tools.call_names()
    );
    assert_eq!(session["baseline_hfr"], json!(1.5), "{session}");
    assert_eq!(
        session["baseline_frame"]["duration"], session["pass_duration"],
        "{session}"
    );
}

/// A 300-second Hα pass whose goal names `settings` (its binning and
/// the camera settings it names).
fn ha_pass_with(settings: Value) -> Value {
    with_goal_settings(planned_recommendation(json!("Ha"), json!(300)), settings)
}

#[tokio::test]
async fn test_golden_deep_sky_a_goal_of_another_binning_measures_a_new_baseline() {
    // A star's HFR in pixels is twice as large at 1x1 as at 2x2: held
    // against the 2x2 baseline, the first 1x1 frame would refocus.
    let binned = |binning: &str| ha_pass_with(json!({ "binning": binning }));
    let script = HfrScript {
        planner: vec![binned("2x2"), binned("2x2"), binned("1x1"), binned("1x1")],
        ..HfrScript::frames(vec![json!(1.0), json!(1.0), json!(2.0), json!(2.0)])
    };
    let (tools, outcome, session) = run_hfr(script, json!({})).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        count_calls(&tools, "focus_train"),
        1,
        "the 1x1 frames are held against the first of them: {:?}",
        tools.call_names()
    );
    assert_eq!(session["baseline_hfr"], json!(2.0), "{session}");
    assert_eq!(
        session["baseline_frame"]["binning"],
        json!("1x1"),
        "{session}"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_goal_in_another_readout_mode_measures_a_new_baseline() {
    // Another readout mode reads the sensor through another gain stage
    // and noise floor, and its frames measure an HFR of their own.
    let mode = |readout_mode: &str| {
        ha_pass_with(json!({ "binning": "1x1", "readout_mode": readout_mode }))
    };
    let script = HfrScript {
        planner: vec![
            mode("Photographic DSO 16BIT"),
            mode("Photographic DSO 16BIT"),
            mode("High Gain Mode 16BIT"),
            mode("High Gain Mode 16BIT"),
        ],
        ..HfrScript::frames(vec![json!(1.0), json!(1.0), json!(1.5), json!(1.5)])
    };
    let (tools, outcome, session) = run_hfr(script, json!({})).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        count_calls(&tools, "focus_train"),
        1,
        "the High Gain frames are held against the first of them: {:?}",
        tools.call_names()
    );
    assert_eq!(session["baseline_hfr"], json!(1.5), "{session}");
    assert_eq!(
        session["baseline_frame"]["readout_mode"],
        json!("High Gain Mode 16BIT"),
        "{session}"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_failed_refocus_keeps_the_baseline() {
    // focus-model puts the focuser back where a failed call found it, so
    // the degraded frames are held against the same baseline, and the
    // next one past the cooldown tries again.
    let failed = || Err(ToolCallError::Failed("not_enough_stars".to_owned()));
    let script = HfrScript {
        focus: vec![Ok(main_walk()), failed(), failed()],
        ..HfrScript::frames(vec![json!(1.0), json!(1.5), json!(1.5)])
    };
    let (tools, outcome, session) = run_hfr(script, json!({})).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        captures_and_focuses(&tools),
        "FCCFCF",
        "the acquisition's focus and one failed refocus after each degraded frame"
    );
    assert_eq!(session["baseline_hfr"], json!(1.0));
}

#[tokio::test]
async fn test_golden_deep_sky_a_degraded_frame_refocuses_once_per_cooldown() {
    // Frames 4 minutes apart: every degraded frame is compared, and the
    // rule refocuses on the first, then not again until its 15-minute
    // cooldown has passed, however many degraded frames come between.
    // Each refocus fails, so the baseline stands.
    let failed = || Err(ToolCallError::Failed("not_enough_stars".to_owned()));
    let mut hfr = vec![json!(1.5); 6];
    hfr[0] = json!(1.0);
    let script = HfrScript {
        focus: vec![Ok(main_walk()), failed(), failed()],
        minutes_per_frame: 4,
        ..HfrScript::frames(hfr)
    };
    let (tools, outcome, _) = run_hfr(script, json!({})).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        captures_and_focuses(&tools),
        "FCCFCCCCF",
        "a refocus after light-2, then the next after light-6, 16 minutes later"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_the_frame_after_a_frame_count_refocus_is_its_new_baseline() {
    // refocus_every 1: light-1 is the baseline, and the frame-count
    // refocus before light-2 clears it, leaving the focuser where it
    // was. light-2, taken as light-1 was, is recorded as the new
    // baseline rather than held against light-1, 1.5 against 1.0.
    let script = HfrScript::frames(vec![json!(1.0), json!(1.5)]);
    let (tools, outcome, session) = run_hfr(script, json!({ "refocus_every": 1 })).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        captures_and_focuses(&tools),
        "FCFC",
        "the acquisition's focus and the frame-count refocus before light-2"
    );
    assert_eq!(session["baseline_hfr"], json!(1.5), "{session}");
}

#[tokio::test]
async fn test_golden_deep_sky_the_frame_count_refocus_comes_before_the_frame_after_the_count() {
    // refocus_every 2: the refocus falls between light-2 and light-3,
    // and the count due again after light-4, the run's last frame,
    // starts no sweep.
    let script = HfrScript::frames(vec![json!(1.0); 4]);
    let (tools, outcome, _) = run_hfr(
        script,
        json!({ "refocus_every": 2, "refocus_hfr_factor": 0 }),
    )
    .await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(captures_and_focuses(&tools), "FCCFCC");
}

#[tokio::test]
async fn test_golden_deep_sky_a_frame_taken_before_a_rules_refocus_is_not_counted_since_it() {
    // refocus_every 2: the temperature rule refocuses on the probe
    // reading drained with light-2, which was taken at the old focus.
    // The count leaves light-2 out, so the frame-count refocus comes
    // after light-3 and light-4, the two taken at the rule's focus.
    let script = HfrScript {
        during_capture: vec![(
            2,
            "temperature_changed",
            json!({ "sensor": "main-focuser", "value": 20.0 }),
        )],
        ..HfrScript::frames(vec![json!(1.0); 5])
    };
    let (tools, outcome, _) = run_hfr(
        script,
        json!({ "refocus_every": 2, "refocus_hfr_factor": 0 }),
    )
    .await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(captures_and_focuses(&tools), "FCCFCCFC");
}

#[tokio::test]
async fn test_golden_deep_sky_a_rules_refocus_is_not_followed_by_a_frame_count_sweep_before_a_frame(
) {
    // refocus_every 1: the temperature rule refocuses on the probe
    // reading drained with light-1. light-2 is the first frame taken at
    // that focus, so no frame-count sweep comes before it.
    let script = HfrScript {
        during_capture: vec![(
            1,
            "temperature_changed",
            json!({ "sensor": "main-focuser", "value": 20.0 }),
        )],
        ..HfrScript::frames(vec![json!(1.0); 2])
    };
    let (tools, outcome, _) = run_hfr(
        script,
        json!({ "refocus_every": 1, "refocus_hfr_factor": 0 }),
    )
    .await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(captures_and_focuses(&tools), "FCFC");
}

#[tokio::test]
async fn test_golden_deep_sky_a_failed_frame_count_refocus_takes_the_frame_and_counts_afresh() {
    // The refocus before light-3 fails: the frame is taken at the
    // current focus, and the count starts again from it, so light-4 is
    // taken with no sweep before it.
    let script = HfrScript {
        focus: vec![
            Ok(main_walk()),
            Err(ToolCallError::Failed(
                "focus_train: no star in the sweep's frames".to_owned(),
            )),
        ],
        ..HfrScript::frames(vec![json!(1.0); 4])
    };
    let (tools, outcome, session) = run_hfr(
        script,
        json!({ "refocus_every": 2, "refocus_hfr_factor": 0 }),
    )
    .await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(captures_and_focuses(&tools), "FCCFCC");
    assert_eq!(
        session["last_focus_hfr"],
        json!(1.0),
        "a failed focus records nothing: the acquisition's focus stands"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_target_change_with_the_count_due_is_focused_by_its_acquisition_alone(
) {
    // refocus_every 2: the count is due after light-2, and the pass
    // after it turns to M33. Its acquisition focuses and resets the
    // count.
    let mut m33 = planned_recommendation(json!("Ha"), json!(300));
    m33["target"]["slug"] = json!("M33");
    m33["target"]["display_name"] = json!("Triangulum Galaxy");
    m33["target"]["coord"] = json!({ "ra_hours": 1.56, "dec_degrees": 30.66 });
    let script = HfrScript {
        planner: vec![
            planned_recommendation(json!("Ha"), json!(300)),
            planned_recommendation(json!("Ha"), json!(300)),
            m33,
        ],
        ..HfrScript::frames(vec![json!(1.0); 3])
    };
    let (tools, outcome, _) = run_hfr(
        script,
        json!({ "refocus_every": 2, "refocus_hfr_factor": 0 }),
    )
    .await;

    assert_eq!(outcome, RunOutcome::Completed);
    let names = tools.call_names();
    assert_eq!(calls_to(&tools, "slew").len(), 2, "{names:?}");
    assert_eq!(captures_and_focuses(&tools), "FCCFC", "{names:?}");
}

#[tokio::test]
async fn test_golden_deep_sky_a_reacquisition_with_the_count_due_is_focused_by_its_acquisition_alone(
) {
    // refocus_every 1: the count is due after frame 1, during which the
    // guider stopped its run, so the pass after it acquires the target
    // again. Its acquisition focuses and resets the count.
    let (tools, outcome, _) = run_guide_focus(
        GuideFocusScript {
            during_capture: vec![(1, "guide_stopped", stopped_by_the_guider("star_lost"))],
            ..GuideFocusScript::degraded_during_the_first_frame(Ok(walk_through_the_guide_camera()))
        },
        2,
        json!({ "focus": true, "refocus_every": 1, "refocus_hfr_factor": 0 }),
    )
    .await;

    assert_eq!(outcome, RunOutcome::Completed);
    let names = tools.call_names();
    assert_eq!(calls_to(&tools, "slew").len(), 2, "{names:?}");
    assert_eq!(captures_and_focuses(&tools), "FCFC", "{names:?}");
}

#[tokio::test]
async fn test_golden_deep_sky_a_frame_taken_before_a_refocus_is_not_its_baseline() {
    // The temperature rule refocuses on the probe reading drained with
    // light-1, a frame taken at the old focus. The baseline rule records
    // light-1 first and the focus clears it, so light-2 is the new
    // focus's baseline and light-3 is held against it.
    let script = HfrScript {
        during_capture: vec![(
            1,
            "temperature_changed",
            json!({ "sensor": "main-focuser", "value": 20.0 }),
        )],
        ..HfrScript::frames(vec![json!(2.0), json!(1.0), json!(1.15)])
    };
    let (tools, outcome, session) = run_hfr(script, json!({})).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        count_calls(&tools, "focus_train"),
        2,
        "the acquisition's focus and the temperature rule's: {:?}",
        tools.call_names()
    );
    assert_eq!(session["baseline_hfr"], json!(1.0), "{session}");
}

#[tokio::test]
async fn test_golden_deep_sky_a_frame_measured_late_refocuses_after_the_next_frame() {
    // rp measures a frame while the next one exposes, so light-2's
    // degradation reaches the rule after light-3 is taken, which is
    // taken at the old focus; the refocus comes before light-4.
    let script = HfrScript {
        measured_late: true,
        focus: vec![Ok(main_walk()), Ok(second_main_walk())],
        ..HfrScript::frames(vec![json!(1.0), json!(1.5), json!(1.5), json!(1.0)])
    };
    let (tools, outcome, _) = run_hfr(script, json!({})).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(captures_and_focuses(&tools), "FCCCFC");
}

#[tokio::test]
async fn test_golden_deep_sky_a_late_measurement_of_a_frame_before_a_focus_that_moved_the_focuser_is_held_against_no_later_frame(
) {
    // light-2 is degraded, and the temperature rule refocuses on the
    // probe reading drained with light-1's measurement, after light-2
    // was taken, moving the focuser to 29770. light-2's measurement
    // arrives after that focus: the baseline it cleared is recorded from
    // it, taken at 29000. light-3, taken at 29770, does not match it, so
    // it is recorded in its place, and light-4 is held against light-3.
    // No frame refocuses on the HFR rule.
    let script = HfrScript {
        measured_late: true,
        focus: vec![Ok(main_walk_to(29000)), Ok(main_walk_to(29770))],
        during_capture: vec![(
            2,
            "temperature_changed",
            json!({ "sensor": "main-focuser", "value": 20.0 }),
        )],
        ..HfrScript::frames(vec![
            json!(1.0),
            json!(1.5),
            json!(1.0),
            json!(1.1),
            json!(1.1),
        ])
    };
    let (tools, outcome, session) = run_hfr(script, json!({})).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        captures_and_focuses(&tools),
        "FCCFCCC",
        "the acquisition's focus and the temperature rule's alone"
    );
    assert_eq!(session["baseline_hfr"], json!(1.0), "{session}");
    assert_eq!(
        session["baseline_frame"]["focuser_position"],
        json!(29770),
        "{session}"
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_frame_whose_focuser_position_rp_did_not_record_is_no_baseline() {
    // A focuser that reported IsMoving, or whose read failed, leaves its
    // frames with no position: none can be held against another, so
    // none is recorded, and none refocuses.
    let mut walk = main_walk();
    walk["position"] = Value::Null;
    let script = HfrScript {
        focus: vec![Ok(walk)],
        ..HfrScript::frames(vec![json!(1.0), json!(2.0)])
    };
    let (tools, outcome, session) = run_hfr(script, json!({})).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert!(
        session.get("baseline_hfr").is_none_or(Value::is_null),
        "{session}"
    );
    assert_eq!(count_calls(&tools, "focus_train"), 1);
}

#[tokio::test]
async fn test_golden_deep_sky_the_hfr_rules_are_off_without_focus_or_a_factor() {
    for overrides in [
        json!({ "focus": false }),
        json!({ "refocus_hfr_factor": 0 }),
    ] {
        let script = HfrScript::frames(vec![json!(1.0), json!(5.0)]);
        let (tools, outcome, session) = run_hfr(script, overrides.clone()).await;

        assert_eq!(outcome, RunOutcome::Completed, "{overrides}");
        for capture in calls_to(&tools, "capture") {
            assert_eq!(capture["answer_at"], json!("downloaded"), "{overrides}");
            assert!(
                capture.get("measure").is_none(),
                "{overrides}: no measurement is asked for: {capture}"
            );
        }
        assert!(
            session.get("baseline_hfr").is_none_or(Value::is_null),
            "{overrides}: {session}"
        );
    }
}

// --- deep_sky: drift re-centres (design § deep_sky.json, Drift re-centres) ---

/// What the drift-rule tests script.
struct DriftScript {
    /// Events pushed while the n-th `capture` (from 1) is in flight.
    during_capture: Vec<(usize, &'static str, Value)>,
    /// Events pushed while the n-th `center_on_target` (from 1) is in
    /// flight.
    during_centre: Vec<(usize, &'static str, Value)>,
    /// Events pushed while the n-th `slew` (from 1) is in flight.
    during_slew: Vec<(usize, &'static str, Value)>,
    /// Events pushed while the n-th `dither` (from 1) is in flight.
    during_dither: Vec<(usize, &'static str, Value)>,
    /// The `center_on_target` calls (from 1) that fail.
    failing_centres: Vec<usize>,
    /// The `get_next_target` call (from 1) from which the planner
    /// recommends a second target; `None` keeps the first all night.
    second_target_from: Option<usize>,
    /// The `set_filter` calls (from 1) that fail.
    failing_filter_sets: Vec<usize>,
    /// What every `get_meridian_status` answers as `time_to_flip_seconds`;
    /// `None` fails the read.
    time_to_flip: Option<Value>,
    /// What every `get_meridian_status` answers as `flip_state`.
    flip_state: &'static str,
}

impl Default for DriftScript {
    /// The mount on pier East, its flip half a night away.
    fn default() -> Self {
        Self {
            during_capture: Vec::new(),
            during_centre: Vec::new(),
            during_slew: Vec::new(),
            during_dither: Vec::new(),
            failing_centres: Vec::new(),
            second_target_from: None,
            failing_filter_sets: Vec::new(),
            time_to_flip: Some(json!(43_000)),
            flip_state: "idle",
        }
    }
}

/// What rp's `frame_solved` names of a light frame through the imaging
/// train (rp.md § Events).
fn solved_frame_fields(document_id: &str) -> Value {
    json!({
        "document_id": document_id,
        "file_path": format!("/tmp/{document_id}.fits"),
        "train_id": "main",
        "frame_type": "Light",
        "frame": {
            "target": "m31",
            "filter": null,
            "binning": "1x1",
            "readout_mode": null,
            "duration": "5m",
            "focuser_position": null,
        },
    })
}

/// rp's `frame_solved` for a light frame through the imaging train that
/// solved `offset_arcsec` from its target (rp.md § Events).
fn frame_solved(document_id: &str, offset_arcsec: f64) -> Value {
    let mut payload = solved_frame_fields(document_id);
    payload.as_object_mut().unwrap().extend(
        json!({
            "ra_center": 10.5,
            "dec_center": 41.0,
            "pixel_scale_arcsec": 1.464,
            "rotation_deg": 2.5,
            "offset_arcsec": offset_arcsec,
            "error": null,
        })
        .as_object()
        .unwrap()
        .clone(),
    );
    payload
}

/// rp's `frame_solved` for a light frame through the imaging train that
/// did not solve (rp.md § Events).
fn frame_unsolved(document_id: &str) -> Value {
    let mut payload = solved_frame_fields(document_id);
    payload.as_object_mut().unwrap().extend(
        json!({
            "ra_center": null,
            "dec_center": null,
            "pixel_scale_arcsec": null,
            "rotation_deg": null,
            "offset_arcsec": null,
            "error": "plate_solve: solve_failed: no stars matched",
        })
        .as_object()
        .unwrap()
        .clone(),
    );
    payload
}

/// The tools of a guided, centred session, scripted by `script`: the
/// n-th `capture` saves `doc-<n>`, and a flip is acknowledged and
/// completes.
fn drift_tools(script: DriftScript) -> (MockTools, EventIntake) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (tx, rx) = tokio::sync::mpsc::channel(64);
    let captures = AtomicUsize::new(0);
    let centres = AtomicUsize::new(0);
    let slews = AtomicUsize::new(0);
    let dithers = AtomicUsize::new(0);
    let asks = AtomicUsize::new(0);
    let filter_sets = AtomicUsize::new(0);
    let push = move |n: usize, events: &[(usize, &'static str, Value)]| {
        for (at, event, payload) in events {
            if *at == n {
                tx.try_send(EngineEvent {
                    event: (*event).to_owned(),
                    payload: payload.clone(),
                })
                .expect("the intake must accept the event");
            }
        }
    };
    let tools = MockTools::new(move |_, tool, _| match tool {
        "unpark" | "set_tracking" | "start_cooldown" | "start_warmup" | "record_exposure"
        | "stop_guiding" | "park" | "abort_slew" => Ok(json!({})),
        "dither" => {
            let n = dithers.fetch_add(1, Ordering::SeqCst) + 1;
            push(n, &script.during_dither);
            Ok(json!({}))
        }
        "start_guiding" => Ok(json!({ "state": "guiding" })),
        "set_filter" => {
            let n = filter_sets.fetch_add(1, Ordering::SeqCst) + 1;
            if script.failing_filter_sets.contains(&n) {
                Err(ToolCallError::Failed(
                    "set_filter: the filter wheel did not reach Ha".to_owned(),
                ))
            } else {
                Ok(json!({}))
            }
        }
        "get_train_info" => Ok(main_train_info()),
        "get_next_target" => {
            let n = asks.fetch_add(1, Ordering::SeqCst) + 1;
            let mut recommendation = planned_recommendation(Value::Null, Value::Null);
            if script.second_target_from.is_some_and(|from| n >= from) {
                recommendation["target"]["slug"] = json!("M33");
                recommendation["target"]["display_name"] = json!("Triangulum Galaxy");
                recommendation["target"]["coord"] =
                    json!({ "ra_hours": 1.56, "dec_degrees": 30.66 });
            }
            Ok(recommendation)
        }
        "slew" => {
            let n = slews.fetch_add(1, Ordering::SeqCst) + 1;
            push(n, &script.during_slew);
            Ok(json!({}))
        }
        "center_on_target" => {
            let n = centres.fetch_add(1, Ordering::SeqCst) + 1;
            push(n, &script.during_centre);
            if script.failing_centres.contains(&n) {
                Err(ToolCallError::Failed(
                    "center_on_target: no frame solved in 5 attempts".to_owned(),
                ))
            } else {
                Ok(json!({ "final_error_arcsec": 4.0, "attempts": 1 }))
            }
        }
        "acknowledge_meridian_flip" => {
            Ok(json!({ "acknowledged": true, "operation_id": "flip-1" }))
        }
        "get_meridian_status" => match &script.time_to_flip {
            Some(time_to_flip) => Ok(json!({
                "time_to_flip_seconds": time_to_flip,
                "side_of_pier": "east",
                "flip_state": script.flip_state,
                "last_flip": { "operation_id": "flip-1", "outcome": "complete" },
            })),
            None => Err(ToolCallError::Failed("the mount did not answer".to_owned())),
        },
        "capture" => {
            let n = captures.fetch_add(1, Ordering::SeqCst) + 1;
            push(n, &script.during_capture);
            Ok(
                json!({ "image_path": format!("/tmp/light-{n}.fits"), "document_id": format!("doc-{n}") }),
            )
        }
        other => panic!("unexpected tool call `{other}`"),
    });
    (tools, EventIntake::new(rx))
}

/// Run the deep-sky document guided, centred, unfocused and unparked,
/// dithering between every two frames, for `max_frames` frames, `overrides` on
/// top.
async fn run_drift(
    script: DriftScript,
    max_frames: u32,
    overrides: Value,
) -> (MockTools, RunOutcome, Value) {
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let mut supplied = json!({
        "focus": false,
        "centering": true,
        "guide": true,
        "dither_every": 1,
        "max_frames": max_frames,
        "park_on_finish": false
    });
    if let (Some(base), Some(extra)) = (supplied.as_object_mut(), overrides.as_object()) {
        for (k, v) in extra {
            base.insert(k.clone(), v.clone());
        }
    }
    let params = deep_sky_params(&doc, supplied);
    let (tools, events) = drift_tools(script);
    let (outcome, session) = run_params_with_events(&doc, &params, &tools, events).await;
    (tools, outcome, session)
}

/// The tool calls from the n-th `capture` (from 1) to the next one,
/// both included; to the end of the run after the last.
fn calls_from_capture(tools: &MockTools, n: usize) -> Vec<String> {
    let names = tools.call_names();
    let captures: Vec<usize> = names
        .iter()
        .enumerate()
        .filter(|(_, name)| *name == "capture")
        .map(|(index, _)| index)
        .collect();
    let start = captures[n - 1];
    let end = captures.get(n).map_or(names.len(), |next| next + 1);
    names[start..end].to_vec()
}

#[tokio::test]
async fn test_golden_deep_sky_captures_light_frames_with_solve_while_the_drift_rule_is_on() {
    for (overrides, solve) in [
        (json!({}), true),
        (json!({ "centering": false }), false),
        (json!({ "recenter_arcsec": 0 }), false),
    ] {
        let (tools, outcome, _) = run_drift(DriftScript::default(), 1, overrides.clone()).await;

        assert_eq!(outcome, RunOutcome::Completed, "{overrides}");
        assert_eq!(
            calls_to(&tools, "capture")[0]["solve"],
            json!(solve),
            "{overrides}"
        );
    }
}

#[tokio::test]
async fn test_golden_deep_sky_a_frame_that_drifts_past_the_threshold_recentres_at_the_next_pass() {
    // The first frame's solve lands while the second exposes, as rp's
    // background solve does: the rule holds it at the safe point after
    // that capture, and the third pass skips its dither and re-centres
    // before its frame.
    let script = DriftScript {
        during_capture: vec![(2, "frame_solved", frame_solved("doc-1", 200.0))],
        ..DriftScript::default()
    };
    let (tools, outcome, session) = run_drift(script, 4, json!({})).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        calls_from_capture(&tools, 2),
        vec![
            "capture",
            "record_exposure",
            "get_next_target",
            "get_meridian_status",
            "stop_guiding",
            "center_on_target",
            "start_guiding",
            "capture",
        ],
        "the re-centre stands for the dither, with no slew"
    );
    assert_eq!(count_calls(&tools, "slew"), 1, "the acquisition's alone");
    assert_eq!(
        calls_to(&tools, "center_on_target")[1],
        json!({
            "train_id": "main",
            "ra": 0.7,
            "dec": 41,
            "duration": "5s",
            "tolerance_arcsec": 60,
            "max_attempts": 5
        }),
        "the re-centre centres the committed target"
    );
    assert_eq!(
        calls_from_capture(&tools, 3),
        [
            "capture",
            "record_exposure",
            "get_next_target",
            "dither",
            "capture"
        ],
        "the dither cadence counts from the re-centre"
    );
    assert_eq!(session["frame_offset_arcsec"], json!(200.0), "{session}");
    assert_eq!(session["frame_rotation_deg"], json!(2.5), "{session}");
    assert_eq!(session["report"]["recenters"], json!(1.0), "{session}");
    assert_eq!(session["recenter_due"], json!(false), "{session}");
}

/// A guided session of four frames whose first frame drifted, its solve
/// landing while the second exposes, with the flip `time_to_flip` seconds
/// away and rp's watch at `flip_state`.
async fn run_drift_near_a_flip(
    time_to_flip: Option<Value>,
    flip_state: &'static str,
) -> (MockTools, RunOutcome, Value) {
    let script = DriftScript {
        during_capture: vec![(2, "frame_solved", frame_solved("doc-1", 200.0))],
        time_to_flip,
        flip_state,
        ..DriftScript::default()
    };
    run_drift(script, 4, json!({})).await
}

#[tokio::test]
async fn test_golden_deep_sky_a_recentre_close_to_the_flip_stays_due_and_the_frame_is_taken() {
    let (tools, outcome, session) = run_drift_near_a_flip(Some(json!(200)), "idle").await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        calls_from_capture(&tools, 2),
        [
            "capture",
            "record_exposure",
            "get_next_target",
            "get_meridian_status",
            "capture",
        ],
        "neither a re-centre nor a dither, which a due re-centre holds off"
    );
    assert_eq!(
        count_calls(&tools, "center_on_target"),
        1,
        "the acquisition's alone"
    );
    assert_eq!(session["recenter_due"], json!(true), "{session}");
    assert_eq!(session["report"]["recenters"], json!(0.0), "{session}");
}

#[tokio::test]
async fn test_golden_deep_sky_a_recentre_is_put_off_only_while_a_flip_is_near() {
    for (time_to_flip, flip_state, recentres) in [
        (json!(300), "idle", 0),
        (json!(300.5), "idle", 1),
        // Past the meridian: `rp` flips now, or is not about to.
        (json!(0), "due", 0),
        (json!(0), "idle", 1),
        // A mount that reports no side has no flip to wait for.
        (Value::Null, "idle", 1),
    ] {
        let case = format!("{time_to_flip} s, {flip_state}");
        let (tools, outcome, _) = run_drift_near_a_flip(Some(time_to_flip), flip_state).await;

        assert_eq!(outcome, RunOutcome::Completed, "{case}");
        assert_eq!(
            count_calls(&tools, "center_on_target"),
            1 + recentres,
            "the acquisition's and the re-centre's: {case}"
        );
    }
}

#[tokio::test]
async fn test_golden_deep_sky_a_meridian_status_that_cannot_be_read_puts_no_recentre_off() {
    let (tools, outcome, session) = run_drift_near_a_flip(None, "idle").await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(count_calls(&tools, "center_on_target"), 2, "{session}");
    assert_eq!(session["recenter_due"], json!(false), "{session}");
}

#[tokio::test]
async fn test_golden_deep_sky_the_flip_makes_the_recentre_put_off_for_it() {
    // The third pass puts the re-centre off; the flip comes due while
    // its frame exposes.
    let script = DriftScript {
        during_capture: vec![
            (2, "frame_solved", frame_solved("doc-1", 200.0)),
            (3, "meridian_flip_due", flip_due()),
        ],
        time_to_flip: Some(json!(200)),
        ..DriftScript::default()
    };
    let (tools, outcome, session) = run_drift(script, 4, json!({})).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(count_calls(&tools, "acknowledge_meridian_flip"), 1);
    assert_eq!(
        count_calls(&tools, "center_on_target"),
        2,
        "the acquisition's and the flip's: {:?}",
        tools.call_names()
    );
    assert_eq!(session["recenter_due"], json!(false), "{session}");
    assert_eq!(session["report"]["recenters"], json!(0.0), "{session}");
}

#[tokio::test]
async fn test_golden_deep_sky_a_drift_that_shows_during_the_dither_is_recentred_before_the_frame() {
    // rp is still solving the first frame as the second pass dithers:
    // the solve lands during the settle, and the frame waits for the
    // re-centre.
    let script = DriftScript {
        during_dither: vec![(1, "frame_solved", frame_solved("doc-1", 200.0))],
        ..DriftScript::default()
    };
    let (tools, outcome, session) = run_drift(script, 3, json!({})).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        calls_from_capture(&tools, 1),
        [
            "capture",
            "record_exposure",
            "get_next_target",
            "dither",
            "get_meridian_status",
            "stop_guiding",
            "center_on_target",
            "start_guiding",
            "capture",
        ]
    );
    assert_eq!(session["report"]["recenters"], json!(1.0), "{session}");
    assert_eq!(session["recenter_due"], json!(false), "{session}");
}

#[tokio::test]
async fn test_golden_deep_sky_a_frame_at_or_under_the_threshold_recentres_nothing() {
    for offset in [30.0, 120.0] {
        let script = DriftScript {
            during_capture: vec![(2, "frame_solved", frame_solved("doc-1", offset))],
            ..DriftScript::default()
        };
        let (tools, outcome, session) = run_drift(script, 3, json!({})).await;

        assert_eq!(outcome, RunOutcome::Completed, "{offset}");
        assert_eq!(
            count_calls(&tools, "center_on_target"),
            1,
            "{offset}: the acquisition's centring alone"
        );
        assert_eq!(count_calls(&tools, "dither"), 2, "{offset}");
        assert_eq!(session["frame_offset_arcsec"], json!(offset), "{session}");
        assert_eq!(session["report"]["recenters"], json!(0.0), "{session}");
    }
}

#[tokio::test]
async fn test_golden_deep_sky_a_frame_that_does_not_solve_recentres_nothing() {
    let script = DriftScript {
        during_capture: vec![(2, "frame_solved", frame_unsolved("doc-1"))],
        ..DriftScript::default()
    };
    let (tools, outcome, session) = run_drift(script, 3, json!({})).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(count_calls(&tools, "center_on_target"), 1);
    assert!(session.get("frame_offset_arcsec").is_none(), "{session}");
}

#[tokio::test]
async fn test_golden_deep_sky_the_solve_of_a_frame_taken_before_a_recentre_is_passed_over() {
    // The second frame was exposed before the re-centre; its solve lands
    // during the re-centre, past the threshold, and names a frame the
    // blackboard no longer holds.
    let script = DriftScript {
        during_capture: vec![(2, "frame_solved", frame_solved("doc-1", 200.0))],
        during_centre: vec![(2, "frame_solved", frame_solved("doc-2", 200.0))],
        ..DriftScript::default()
    };
    let (tools, outcome, session) = run_drift(script, 4, json!({})).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        count_calls(&tools, "center_on_target"),
        2,
        "the acquisition and the one re-centre"
    );
    assert_eq!(session["report"]["recenters"], json!(1.0), "{session}");
}

#[tokio::test]
async fn test_golden_deep_sky_a_pass_that_changes_target_centres_in_its_acquisition_alone() {
    // A re-centre is due when the planner turns to another target: the
    // acquisition centres the new one, and the solve of the old
    // target's frame, landing during its slew, is passed over.
    let script = DriftScript {
        during_capture: vec![(2, "frame_solved", frame_solved("doc-1", 200.0))],
        during_slew: vec![(2, "frame_solved", frame_solved("doc-2", 5000.0))],
        second_target_from: Some(3),
        ..DriftScript::default()
    };
    let (tools, outcome, session) = run_drift(script, 4, json!({})).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(count_calls(&tools, "slew"), 2);
    assert_eq!(
        count_calls(&tools, "center_on_target"),
        2,
        "one centring per acquisition, and no re-centre"
    );
    assert_eq!(session["report"]["recenters"], json!(0.0), "{session}");
    assert_eq!(session["recenter_due"], json!(false), "{session}");
}

#[tokio::test]
async fn test_golden_deep_sky_an_acknowledged_flip_clears_a_due_recentre() {
    // The flip is due at the same safe point as the drifted frame's
    // solve: flip-when-due, ahead in the batch, clears the frame, and
    // the drift rule's fire-time gate drops the firing.
    let script = DriftScript {
        during_capture: vec![
            (2, "meridian_flip_due", flip_due()),
            (2, "frame_solved", frame_solved("doc-1", 200.0)),
        ],
        ..DriftScript::default()
    };
    let (tools, outcome, session) = run_drift(script, 3, json!({})).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(count_calls(&tools, "acknowledge_meridian_flip"), 1);
    assert_eq!(
        count_calls(&tools, "center_on_target"),
        2,
        "the acquisition's and the flip's, and no re-centre"
    );
    assert_eq!(session["report"]["recenters"], json!(0.0), "{session}");
    assert!(session.get("frame_offset_arcsec").is_none(), "{session}");
}

#[tokio::test]
async fn test_golden_deep_sky_a_failed_recentre_is_logged_and_guiding_starts_again() {
    let script = DriftScript {
        during_capture: vec![(2, "frame_solved", frame_solved("doc-1", 200.0))],
        failing_centres: vec![2],
        ..DriftScript::default()
    };
    let (tools, outcome, session) = run_drift(script, 3, json!({})).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        calls_from_capture(&tools, 2)[3..],
        [
            "get_meridian_status",
            "stop_guiding",
            "center_on_target",
            "start_guiding",
            "capture"
        ],
        "a failed re-centre still starts guiding again and takes the frame"
    );
    assert_eq!(count_calls(&tools, "capture"), 3);
    assert_eq!(session["report"]["recenters"], json!(1.0), "{session}");
}

/// rp puts the train's centring filter back before a centring answers,
/// and says so when it could not: the run sets the filter it remembers
/// again after a centring that failed, since it takes its frames without
/// reading the wheel (session-runner.md § `deep_sky.json`).
#[tokio::test]
async fn test_golden_deep_sky_a_failed_recentre_sets_the_remembered_filter_again() {
    let script = DriftScript {
        during_capture: vec![(2, "frame_solved", frame_solved("doc-1", 200.0))],
        failing_centres: vec![2],
        ..DriftScript::default()
    };
    let (tools, outcome, session) = run_drift(script, 3, json!({ "filter": "Ha" })).await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(
        calls_from_capture(&tools, 2)[3..],
        [
            "get_meridian_status",
            "stop_guiding",
            "center_on_target",
            "set_filter",
            "start_guiding",
            "capture"
        ],
        "the filter is set again before the frame"
    );
    assert_eq!(
        calls_to(&tools, "set_filter"),
        vec![
            json!({ "train_id": "main", "filter_name": "Ha" }),
            json!({ "train_id": "main", "filter_name": "Ha" }),
        ]
    );
    assert_eq!(session["current_filter"], json!("Ha"), "{session}");
}

#[tokio::test]
async fn test_golden_deep_sky_a_failed_acquisition_centring_sets_the_remembered_filter_again() {
    let script = DriftScript {
        failing_centres: vec![1],
        ..DriftScript::default()
    };
    let (tools, outcome, _) = run_drift(script, 1, json!({ "filter": "Ha" })).await;

    assert_eq!(outcome, RunOutcome::Completed);
    let names = tools.call_names();
    let centring = names
        .iter()
        .position(|name| name == "center_on_target")
        .unwrap();
    assert_eq!(
        names[centring..centring + 4],
        [
            "center_on_target",
            "abort_slew",
            "set_filter",
            "get_next_target"
        ],
        "{names:?}"
    );
    assert_eq!(count_calls(&tools, "set_filter"), 2, "{names:?}");
}

#[tokio::test]
async fn test_golden_deep_sky_a_filter_that_cannot_be_set_again_is_set_at_the_next_pass() {
    let script = DriftScript {
        during_capture: vec![(2, "frame_solved", frame_solved("doc-1", 200.0))],
        failing_centres: vec![2],
        failing_filter_sets: vec![2],
        ..DriftScript::default()
    };
    let (tools, outcome, session) = run_drift(script, 4, json!({ "filter": "Ha" })).await;

    assert_eq!(outcome, RunOutcome::Completed);
    let after = calls_from_capture(&tools, 3);
    let ask = after
        .iter()
        .position(|name| name == "get_next_target")
        .unwrap();
    assert_eq!(
        after[ask..ask + 2],
        ["get_next_target", "set_filter"],
        "the pass after the failed set sets the filter as a filter change: {after:?}"
    );
    assert_eq!(count_calls(&tools, "set_filter"), 3);
    assert_eq!(session["current_filter"], json!("Ha"), "{session}");
}

#[tokio::test]
async fn test_golden_deep_sky_a_threshold_at_or_under_the_centering_tolerance_fails_the_start() {
    for overrides in [
        json!({ "recenter_arcsec": 60 }),
        json!({ "recenter_arcsec": 90, "centering_tolerance_arcsec": 120 }),
    ] {
        let (tools, outcome, _) = run_drift(DriftScript::default(), 1, overrides.clone()).await;

        let error = failure(outcome);
        assert!(
            error
                .message
                .contains("recenter_arcsec must exceed centering_tolerance_arcsec"),
            "{overrides}: {error:?}"
        );
        assert!(tools.calls().is_empty(), "{overrides}: nothing moves");
    }
    // With centering off, or the rule off, the threshold binds nothing.
    for overrides in [
        json!({ "recenter_arcsec": 30, "centering": false }),
        json!({ "recenter_arcsec": 0 }),
    ] {
        let (_, outcome, _) = run_drift(DriftScript::default(), 1, overrides.clone()).await;
        assert_eq!(outcome, RunOutcome::Completed, "{overrides}");
    }
}

// --- deep_sky: dithering (design § deep_sky.json, Dithering counts frames,
// exposure, or both) ---

/// Run the deep-sky document guided, unfocused and uncentred, one pass
/// per entry of `subs`: the planned sub length in seconds, or `None` for
/// a target with no plan. The `dither` calls in `failing_dithers` (from
/// 1) fail; `overrides` go on top.
async fn run_dither_in(
    dir: &tempfile::TempDir,
    subs: &[Option<f64>],
    failing_dithers: &[usize],
    overrides: Value,
) -> MockTools {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let doc = make_doc(crate::document::corpus::golden_deep_sky());
    let mut supplied = json!({
        "focus": false,
        "centering": false,
        "guide": true,
        "max_frames": subs.len(),
        "park_on_finish": false
    });
    for (k, v) in overrides.as_object().unwrap() {
        supplied[k] = v.clone();
    }
    let mut params = deep_sky_params(&doc, supplied);
    if dir.path().join("session.json").exists() {
        params["_recovery"] = json!({ "reason": "safety_interruption" });
    }
    let planned = subs.to_vec();
    let failing = failing_dithers.to_vec();
    let asks = AtomicUsize::new(0);
    let dithers = AtomicUsize::new(0);
    let tools = MockTools::new(move |_, tool, _| match tool {
        "unpark" | "set_tracking" | "start_cooldown" | "start_warmup" | "slew"
        | "record_exposure" | "start_guiding" | "stop_guiding" => Ok(json!({})),
        "dither" => {
            let n = dithers.fetch_add(1, Ordering::SeqCst) + 1;
            if failing.contains(&n) {
                Err(ToolCallError::Failed(
                    "dither: guiding did not settle".to_owned(),
                ))
            } else {
                Ok(json!({}))
            }
        }
        "get_next_target" => {
            let sub = planned[asks.fetch_add(1, Ordering::SeqCst)];
            Ok(planned_recommendation(Value::Null, json!(sub)))
        }
        "capture" => Ok(json!({ "image_path": "/tmp/light.fits", "document_id": "doc-1" })),
        "get_train_info" => Ok(main_train_info()),
        other => panic!("unexpected tool call `{other}`"),
    });
    let (outcome, session) = run_in(dir, &doc, &params, &tools, &MockClock::new()).await;
    assert_eq!(outcome, RunOutcome::Completed, "{session}");
    assert_eq!(count_calls(&tools, "capture"), subs.len());
    tools
}

/// [`run_dither_in`] from a fresh blackboard, reduced to the frames
/// (from 1) a dither followed.
async fn dithered_frames(subs: &[f64], failing_dithers: &[usize], overrides: Value) -> Vec<usize> {
    let dir = tempfile::tempdir().unwrap();
    let subs: Vec<Option<f64>> = subs.iter().copied().map(Some).collect();
    frames_before_dithers(&run_dither_in(&dir, &subs, failing_dithers, overrides).await)
}

/// The number of the `capture` (from 1) each `dither` came after.
fn frames_before_dithers(tools: &MockTools) -> Vec<usize> {
    let mut frame = 0;
    let mut dithered = Vec::new();
    for name in tools.call_names() {
        match name.as_str() {
            "capture" => frame += 1,
            "dither" => dithered.push(frame),
            _ => {}
        }
    }
    dithered
}

#[tokio::test]
async fn test_golden_deep_sky_the_dither_interval_is_reached_by_the_frames_exposure() {
    for (subs, expected) in [
        // Subs that divide the interval dither exactly on it.
        (vec![60.0; 21], vec![10, 20]),
        // Subs that do not divide it dither on the frame that passes it,
        // and the excess is not carried over: carried, the second dither
        // would come after frame 5.
        (vec![240.0; 7], vec![3, 6]),
        // A sub as long as the interval, or longer, dithers after every
        // frame but the run's last.
        (vec![600.0; 3], vec![1, 2]),
        (vec![720.0; 3], vec![1, 2]),
        // The sub length may change from pass to pass.
        (vec![300.0, 180.0, 60.0, 60.0, 720.0, 30.0], vec![4, 5]),
    ] {
        assert_eq!(
            dithered_frames(&subs, &[], json!({ "dither_interval": "10m" })).await,
            expected,
            "{subs:?}"
        );
    }
}

#[tokio::test]
async fn test_golden_deep_sky_fractional_subs_reach_the_dither_interval_they_add_up_to() {
    // Ten times 0.1 adds up to just under 1.0 in floating point.
    assert_eq!(
        dithered_frames(&[0.1; 11], &[], json!({ "dither_interval": "1s" })).await,
        [10]
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_pass_with_no_plan_adds_the_exposure_duration_parameter() {
    let dir = tempfile::tempdir().unwrap();
    let tools = run_dither_in(
        &dir,
        &[None; 5],
        &[],
        json!({ "dither_interval": "10m", "exposure_duration": "5m" }),
    )
    .await;
    assert_eq!(frames_before_dithers(&tools), [2, 4]);
}

#[tokio::test]
async fn test_golden_deep_sky_dithers_only_when_guided_and_asked_to() {
    for overrides in [
        json!({}),
        json!({ "dither_every": 0, "dither_interval": "0s" }),
        json!({ "guide": false, "dither_every": 1, "dither_interval": "1s" }),
    ] {
        assert_eq!(
            dithered_frames(&[720.0; 3], &[], overrides.clone()).await,
            Vec::<usize>::new(),
            "{overrides}"
        );
    }
}

#[tokio::test]
async fn test_golden_deep_sky_whichever_dither_measure_comes_due_first_dithers_and_restarts_both() {
    // Frame 2 reaches the interval, and frame 5 the count from there: a
    // count the interval's dither left running would come due at frame
    // 3. Frame 6 adds 9 minutes: an interval the count's
    // dither left running would come due there.
    assert_eq!(
        dithered_frames(
            &[300.0, 300.0, 60.0, 60.0, 60.0, 540.0, 60.0, 60.0],
            &[],
            json!({ "dither_every": 3, "dither_interval": "10m" })
        )
        .await,
        [2, 5, 7]
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_failed_dither_restarts_the_interval() {
    assert_eq!(
        dithered_frames(&[300.0; 5], &[1], json!({ "dither_interval": "10m" })).await,
        [2, 4]
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_resume_starts_the_dither_measures_again() {
    // One 5-minute frame before the interruption, three after it: the
    // resume acquires the target, so the two frames that make a dither
    // due are the first two after it. Counted with the frame before the
    // interruption, the dither would come after the first.
    for overrides in [
        json!({ "dither_interval": "10m" }),
        json!({ "dither_every": 2 }),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let before = run_dither_in(&dir, &[Some(300.0)], &[], overrides.clone()).await;
        assert_eq!(count_calls(&before, "dither"), 0, "{overrides}");

        let mut resumed = overrides.clone();
        // The frame budget counts the frames before the interruption too.
        resumed["max_frames"] = json!(4);
        clear_session_over(&dir).await;
        let after = run_dither_in(&dir, &[Some(300.0); 3], &[], resumed).await;
        assert_eq!(frames_before_dithers(&after), [2], "{overrides}");
    }
}

/// Put the blackboard a finished run left in `dir` back to what an
/// interrupted one holds: the session not over.
async fn clear_session_over(dir: &tempfile::TempDir) {
    let mut blackboard = Blackboard::load(dir.path().join("session.json"))
        .await
        .unwrap();
    blackboard
        .set_path(&["session_over".to_owned()], json!(false))
        .unwrap();
    blackboard.persist().await.unwrap();
}

/// Both measures of a dither set so that two of [`run_drift`]'s 5-minute
/// frames reach them, each on its own.
fn two_frames_to_a_dither() -> [Value; 2] {
    [
        json!({ "dither_every": 0, "dither_interval": "10m" }),
        json!({ "dither_every": 2 }),
    ]
}

#[tokio::test]
async fn test_golden_deep_sky_a_new_target_starts_the_dither_measures_again() {
    // The second frame is the new target's first, so the third brings
    // the dither due. Counted with the old target's frame, the second
    // would.
    for overrides in two_frames_to_a_dither() {
        let script = DriftScript {
            second_target_from: Some(2),
            ..DriftScript::default()
        };
        let (tools, outcome, _) = run_drift(script, 4, overrides.clone()).await;
        assert_eq!(outcome, RunOutcome::Completed);
        assert_eq!(count_calls(&tools, "slew"), 2, "{overrides}");
        assert_eq!(frames_before_dithers(&tools), [3], "{overrides}");
    }
}

#[tokio::test]
async fn test_golden_deep_sky_a_target_acquired_again_starts_the_dither_measures_again() {
    // The guider stops during the second frame, which brings the dither
    // due: the acquisition stands for it, and the count starts from
    // there.
    for overrides in two_frames_to_a_dither() {
        let script = DriftScript {
            during_capture: vec![(2, "guide_stopped", stopped_by_the_guider("mount_slewed"))],
            ..DriftScript::default()
        };
        let (tools, outcome, _) = run_drift(script, 5, overrides.clone()).await;
        assert_eq!(outcome, RunOutcome::Completed);
        assert_eq!(count_calls(&tools, "slew"), 2, "{overrides}");
        assert_eq!(frames_before_dithers(&tools), [4], "{overrides}");
    }
}

#[tokio::test]
async fn test_golden_deep_sky_an_acknowledged_flip_starts_the_dither_measures_again() {
    // The flip runs at the safe point after the second frame's capture.
    // That frame was taken before the flip, so the two frames that make
    // the dither due are the third and the fourth.
    for overrides in two_frames_to_a_dither() {
        let script = DriftScript {
            during_capture: vec![(2, "meridian_flip_due", flip_due())],
            ..DriftScript::default()
        };
        let (tools, outcome, _) = run_drift(script, 5, overrides.clone()).await;
        assert_eq!(outcome, RunOutcome::Completed);
        assert_eq!(
            count_calls(&tools, "acknowledge_meridian_flip"),
            1,
            "{overrides}"
        );
        assert_eq!(frames_before_dithers(&tools), [4], "{overrides}");
    }
}

#[tokio::test]
async fn test_golden_deep_sky_a_recentre_stands_for_the_intervals_dither() {
    // Frame 2 reaches the interval with a re-centre due, so no dither
    // follows it; the re-centre before frame 3 starts the interval again,
    // which frame 4 reaches.
    let script = DriftScript {
        during_capture: vec![(2, "frame_solved", frame_solved("doc-1", 200.0))],
        ..DriftScript::default()
    };
    let (tools, outcome, session) = run_drift(
        script,
        5,
        json!({ "dither_every": 0, "dither_interval": "10m" }),
    )
    .await;

    assert_eq!(outcome, RunOutcome::Completed);
    assert_eq!(session["report"]["recenters"], json!(1.0), "{session}");
    assert_eq!(frames_before_dithers(&tools), [4]);
}

/// Run the deep-sky document guided, dithering between every two frames,
/// and answer its calls from the second `get_next_target` on: the pass
/// that would dither.
async fn calls_from_the_second_pass(script: WaitScript, overrides: Value) -> Vec<String> {
    let mut supplied = json!({ "guide": true, "dither_every": 1 });
    for (k, v) in overrides.as_object().unwrap() {
        supplied[k] = v.clone();
    }
    let run = run_wait(script, supplied).await;
    assert_eq!(run.outcome, RunOutcome::Completed, "{}", run.session);
    let second = run
        .names
        .iter()
        .enumerate()
        .filter(|(_, name)| *name == "get_next_target")
        .nth(1)
        .unwrap()
        .0;
    run.names[second..].to_vec()
}

#[tokio::test]
async fn test_golden_deep_sky_a_due_dither_is_not_made_before_another_targets_slew() {
    let script = WaitScript {
        planner: vec![plan_less("M31"), plan_less("M33"), plan_less("M33")],
        ..WaitScript::default()
    };
    assert_eq!(
        calls_from_the_second_pass(script, json!({})).await,
        [
            "get_next_target",
            "stop_guiding",
            "slew",
            "start_guiding",
            "capture",
            "record_exposure",
            // The planner keeps the new target, so its next frame gets a
            // dither.
            "get_next_target",
            "dither",
            "capture",
            "record_exposure",
            // The planner ends the session, so the dither due stays
            // unmade.
            "get_next_target",
            "stop_guiding",
            "start_warmup",
        ]
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_due_dither_is_not_made_before_a_target_less_wait() {
    let script = WaitScript {
        planner: vec![plan_less("M31"), no_target("all_below_min_altitude")],
        ..WaitScript::default()
    };
    assert_eq!(
        calls_from_the_second_pass(script, json!({})).await,
        [
            "get_next_target",
            "stop_guiding",
            "park",
            "get_next_target",
            "start_warmup",
        ]
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_dither_follows_the_focus_after_a_filter_change() {
    let script = WaitScript {
        planner: vec![
            planned_recommendation(json!("Ha"), json!(300.0)),
            planned_recommendation(json!("OIII"), json!(300.0)),
        ],
        ..WaitScript::default()
    };
    assert_eq!(
        calls_from_the_second_pass(script, json!({ "focus": true })).await[..5],
        [
            "get_next_target",
            "set_filter",
            "focus_train",
            "dither",
            "capture",
        ]
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_flip_due_during_the_dither_after_a_focus_comes_before_the_frame() {
    // The focus clears session.imaging, which gates the flip rule, and
    // the dither sets it again: the flip does not wait for a whole frame.
    let script = WaitScript {
        planner: vec![plan_less("M31"), plan_less("M31")],
        events_during: vec![("dither", 1, "meridian_flip_due", flip_due())],
        ..WaitScript::default()
    };
    assert_eq!(
        calls_from_the_second_pass(script, json!({ "focus": true, "refocus_every": 1 })).await[..5],
        [
            "get_next_target",
            "focus_train",
            "dither",
            "acknowledge_meridian_flip",
            "capture",
        ]
    );
}

#[tokio::test]
async fn test_golden_deep_sky_a_flip_whose_centring_fails_during_the_dither_fails_the_session() {
    // The dither sits in a `try` that logs and carries on; the flip's
    // failure is not the dither's, and no frame follows it unguided.
    let script = DriftScript {
        during_dither: vec![(1, "meridian_flip_due", flip_due())],
        failing_centres: vec![2],
        ..DriftScript::default()
    };
    let (tools, outcome, session) = run_drift(script, 3, json!({})).await;

    assert_eq!(
        failure(outcome).message,
        "trigger `flip-when-due`: tool `center_on_target` failed: \
         center_on_target: no frame solved in 5 attempts"
    );
    assert_eq!(count_calls(&tools, "capture"), 1, "{session}");
}

#[tokio::test]
async fn test_golden_deep_sky_a_guider_that_stops_during_the_dither_is_acquired_again_before_the_frame(
) {
    let script = WaitScript {
        planner: vec![plan_less("M31"), plan_less("M31")],
        events_during: vec![(
            "dither",
            1,
            "guide_stopped",
            stopped_by_the_guider("mount_slewed"),
        )],
        ..WaitScript::default()
    };
    assert_eq!(
        calls_from_the_second_pass(script, json!({})).await[..6],
        [
            "get_next_target",
            "dither",
            "stop_guiding",
            "slew",
            "start_guiding",
            "capture",
        ]
    );
}

// --- stack depth --------------------------------------------------------

/// A [`ToolClient`] whose call future is over 16 KiB: a stand-in for the
/// MCP client's request through the run's lease, made heavy so that a
/// frame holding it is felt.
struct HeavyTools(MockTools);

impl ToolClient for HeavyTools {
    async fn call(&self, tool: &str, args: Map<String, Value>) -> Result<Value, ToolCallError> {
        let ballast = [0_u8; 16 * 1024];
        tokio::task::yield_now().await;
        std::hint::black_box(&ballast);
        self.0.call(tool, args).await
    }
}

/// `inner`, nested `depth` levels deep in `if` blocks.
fn nested_ifs(depth: usize, inner: Value) -> Value {
    (0..depth).fold(inner, |inner, _| json!({ "if": "true", "then": [inner] }))
}

/// A document whose tree nests `tree` levels deep down to a tool call
/// that provokes an event, and whose trigger answers the event with a
/// tool call nested `action` levels deep: the action runs at the safe
/// point after the provoking call, as deep as the tree goes.
fn deep_document(tree: usize, action: usize) -> Value {
    json!({
        "version": 1, "name": "deep",
        "triggers": [ {
            "id": "deep", "on": { "event": "ping" },
            "do": [ nested_ifs(action, json!({ "tool": "answer" })) ]
        } ],
        "root": { "sequence": [ nested_ifs(tree, json!({ "tool": "provoke" })) ] }
    })
}

#[test]
fn test_the_deepest_document_validation_admits_runs_on_a_tokio_worker_stack() {
    // The deepest the tree and the action can nest under the document
    // layer's 128-level gate.
    const TREE: usize = 62;
    const ACTION: usize = 61;
    // tokio's default worker-thread stack. An overflow aborts the whole
    // test binary, which fails it as loudly.
    const WORKER_STACK: usize = 2 * 1024 * 1024;
    for (tree, action) in [(TREE + 1, ACTION), (TREE, ACTION + 1)] {
        let refused = Document::from_value(&deep_document(tree, action))
            .expect_err("one level deeper is refused");
        assert!(
            refused[0].message.contains("nesting exceeds"),
            "{refused:?}"
        );
    }
    let doc = make_doc(deep_document(TREE, ACTION));
    std::thread::Builder::new()
        .stack_size(WORKER_STACK)
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async move {
                let (tx, events) = live_events();
                let tools = HeavyTools(MockTools::new(move |_, tool, _| {
                    if tool == "provoke" {
                        tx.try_send(ev("ping", json!({}))).unwrap();
                    }
                    Ok(json!({}))
                }));
                let dir = tempfile::tempdir().unwrap();
                let mut blackboard = Blackboard::load(dir.path().join("session.json"))
                    .await
                    .unwrap();
                let outcome = run(
                    &doc,
                    &json!({}),
                    &mut blackboard,
                    &tools,
                    &MockClock::new(),
                    events,
                )
                .await;
                assert_eq!(outcome, RunOutcome::Completed);
                assert_eq!(
                    tools.0.call_names(),
                    vec!["provoke", "answer"],
                    "the action runs at the deepest safe point"
                );
            });
        })
        .unwrap()
        .join()
        .unwrap();
}
