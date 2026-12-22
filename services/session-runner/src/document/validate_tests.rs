//! Document-validation tests: the shared corpus battery plus targeted
//! model-shape and error-payload checks.

use serde_json::{json, Value};

use super::corpus::{self, Case, Expect};
use super::*;

/// Runs every corpus case through `Document::parse` and aggregates
/// failures so one run reports every deviation, mirroring the expression
/// module's conformance suite.
#[test]
fn test_corpus() {
    let mut failures = Vec::new();
    for Case { name, src, expect } in corpus::cases() {
        match (expect, Document::parse(&src)) {
            (Expect::Valid, Err(issues)) => {
                failures.push(format!(
                    "  {name}: expected valid, got: {}",
                    render(&issues)
                ));
            }
            (Expect::Invalid(_), Ok(_)) => {
                failures.push(format!(
                    "  {name}: expected rejection, document was accepted"
                ));
            }
            (Expect::Invalid(wants), Err(issues)) => {
                for (pointer, fragment) in wants {
                    let hit = issues
                        .iter()
                        .any(|i| i.pointer == *pointer && i.message.contains(fragment));
                    if !hit {
                        failures.push(format!(
                            "  {name}: no issue at {pointer:?} containing {fragment:?}; got: {}",
                            render(&issues)
                        ));
                    }
                }
            }
            (Expect::Valid, Ok(_)) => {}
        }
    }
    assert!(
        failures.is_empty(),
        "{} corpus failure(s):\n{}",
        failures.len(),
        failures.join("\n")
    );
}

fn render(issues: &[ValidationIssue]) -> String {
    let lines: Vec<String> = issues.iter().map(ToString::to_string).collect();
    lines.join("; ")
}

#[test]
fn test_json_syntax_error_is_a_single_whole_document_issue() {
    let issues = Document::parse("{ not json").unwrap_err();
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].pointer, "");
    assert!(
        issues[0].message.contains("not valid JSON"),
        "{}",
        issues[0].message
    );
}

#[test]
fn test_arbitrarily_deep_values_are_gated_not_recursed() {
    // `Document::from_value` is public: a programmatically built `Value`
    // never went through serde_json's 128-level parser limit, so the
    // walk gates nesting explicitly instead of recursing into it.
    let mut v = json!(1);
    for _ in 0..300 {
        v = json!({ "sequence": [v] });
    }
    let issues = Document::from_value(&v).unwrap_err();
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].pointer, "");
    assert!(
        issues[0].message.contains("nesting exceeds 128 levels"),
        "{}",
        issues[0].message
    );

    // Values arriving as text hit serde_json's own limit first.
    let deep_text = format!("{}1{}", "[".repeat(300), "]".repeat(300));
    let issues = Document::parse(&deep_text).unwrap_err();
    assert!(
        issues[0].message.contains("not valid JSON"),
        "{}",
        issues[0].message
    );
}

#[test]
fn test_nesting_gate_counts_containers_only_and_sits_at_128() {
    let deep = |containers: usize| {
        let mut v = json!(1);
        for _ in 0..containers {
            v = json!([v]);
        }
        v
    };
    // Exactly 128 containers clear the gate — the innermost primitive
    // does not add a level — and the walk then reports the actual shape
    // error. (serde_json itself stops at 127 containers, so nothing
    // parseable comes near the gate.)
    let issues = Document::from_value(&deep(128)).unwrap_err();
    assert!(
        issues[0].message.contains("must be a JSON object"),
        "{}",
        issues[0].message
    );
    let issues = Document::from_value(&deep(129)).unwrap_err();
    assert!(
        issues[0].message.contains("nesting exceeds 128 levels"),
        "{}",
        issues[0].message
    );
}

#[test]
fn test_unsupported_version_short_circuits_all_other_findings() {
    // The rest of this document is riddled with v1 errors, but a document
    // for another format version gets exactly one error and no v1 noise.
    let issues = Document::parse(&json!({ "version": 3, "root": "nope", "extra": 1 }).to_string())
        .unwrap_err();
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].pointer, "/version");
}

#[test]
fn test_all_findings_are_reported_in_one_pass() {
    let issues = Document::parse(
        &json!({
            "version": 1, "name": "",
            "estimated_duration": "soon",
            "root": { "toool": "park" }
        })
        .to_string(),
    )
    .unwrap_err();
    let pointers: Vec<&str> = issues.iter().map(|i| i.pointer.as_str()).collect();
    assert!(pointers.contains(&"/name"), "{pointers:?}");
    assert!(pointers.contains(&"/estimated_duration"), "{pointers:?}");
    assert!(pointers.contains(&"/root"), "{pointers:?}");
}

#[test]
fn test_expression_errors_carry_the_span_within_the_expression() {
    let issues = Document::parse(
        &json!({ "version": 1, "name": "t",
                 "root": { "if": "1 ++ 2", "then": [ { "tool": "x" } ] } })
        .to_string(),
    )
    .unwrap_err();
    assert_eq!(issues[0].pointer, "/root/if");
    let span = issues[0].expr_span.unwrap();
    assert!(span.start <= span.end && span.end <= "1 ++ 2".len());
}

#[test]
fn test_validation_issue_serializes_for_the_validate_response() {
    let issues = Document::parse(
        &json!({ "version": 1, "name": "t",
                 "root": { "if": "1 +", "then": [ { "tool": "x" } ] } })
        .to_string(),
    )
    .unwrap_err();
    let v = serde_json::to_value(&issues[0]).unwrap();
    assert_eq!(v["pointer"], "/root/if");
    assert!(v["message"].is_string());
    assert!(v["expr_span"]["start"].is_u64());
    assert!(v["expr_span"]["end"].is_u64());

    // Non-expression issues omit the span field entirely.
    let issues = Document::parse(&json!({ "version": 1 }).to_string()).unwrap_err();
    let v = serde_json::to_value(&issues[0]).unwrap();
    assert!(v.get("expr_span").is_none());
}

#[test]
fn test_validation_issue_display_is_pointer_then_message() {
    let issue = ValidationIssue {
        pointer: "/root/if".to_owned(),
        message: "invalid expression: boom".to_owned(),
        expr_span: None,
    };
    assert_eq!(issue.to_string(), "/root/if: invalid expression: boom");
}

#[test]
fn test_pointer_segments_are_rfc6901_escaped() {
    // A tool-arg key containing `/` and `~` must be escaped in the
    // pointer (`~1`, `~0`) so consumers can resolve it mechanically.
    let issues = Document::parse(
        &json!({ "version": 1, "name": "t",
                 "root": { "tool": "x", "args": { "a/b~c": { "$expr": 3 } } } })
        .to_string(),
    )
    .unwrap_err();
    assert_eq!(issues[0].pointer, "/root/args/a~1b~0c/$expr");
}

// ---- typed-model shape ---------------------------------------------------

fn parse(v: Value) -> Document {
    Document::from_value(&v).unwrap()
}

#[test]
fn test_on_unsafe_defaults_to_pause_and_reads_continue() {
    let bare = parse(json!({ "version": 1, "name": "t", "root": { "sequence": [] } }));
    assert_eq!(bare.on_unsafe, crate::document::OnUnsafe::Pause);
    let darks = parse(json!({ "version": 1, "name": "t", "on_unsafe": "continue",
                              "root": { "sequence": [] } }));
    assert_eq!(darks.on_unsafe, crate::document::OnUnsafe::Continue);
}

#[test]
fn test_golden_document_builds_the_expected_tree() {
    let doc = parse(corpus::golden_sky_flat());
    assert_eq!(doc.version, 1);
    assert_eq!(doc.name, "sky-flat");
    assert_eq!(doc.parameters.len(), 17);
    assert_eq!(doc.triggers, Vec::<crate::document::model::Trigger>::new());

    let InstructionKind::Sequence(steps) = &doc.root.kind else {
        panic!("root is {:?}", doc.root.kind);
    };
    assert_eq!(steps.len(), 15);

    // The train-info tool, the camera id's set, the camera-info tool,
    // the seven camera-settings guards, two sets, the two fail-fast
    // guards, then the try.
    assert_eq!(steps[0].id.as_deref(), Some("train-info"));
    assert_eq!(steps[2].id.as_deref(), Some("camera-info"));
    let settings_guards: Vec<Option<&str>> = steps[3..10].iter().map(|s| s.id.as_deref()).collect();
    assert_eq!(
        settings_guards,
        [
            Some("readout-modes-unread-guard"),
            Some("readout-mode-named-guard"),
            Some("readout-mode-absent-guard"),
            Some("gain-named-guard"),
            Some("gain-absent-guard"),
            Some("offset-named-guard"),
            Some("offset-absent-guard"),
        ]
    );
    assert_eq!(steps[12].id.as_deref(), Some("target-fraction-guard"));
    assert_eq!(steps[13].id.as_deref(), Some("exposure-window-guard"));
    assert_eq!(steps[14].id.as_deref(), Some("flats"));
    let InstructionKind::Try {
        body,
        catch,
        finally,
    } = &steps[14].kind
    else {
        panic!("the last step is {:?}", steps[14].kind);
    };
    assert!(catch.is_none());
    // start_warmup and the cover's close, however the run ended, a
    // failed start included.
    let finally = finally.as_ref().unwrap();
    assert_eq!(finally.len(), 2);
    assert_eq!(finally[1].id.as_deref(), Some("close-cover-at-the-end"));
    // The start (the cover's read and its open, unpark, tracking on,
    // start_cooldown), then the LST read, set, the zenith slew, tracking
    // off, the filter plan, the filter budget, the report set, the
    // outcome log, the optional park.
    assert_eq!(body.len(), 14);
    assert_eq!(body[0].id.as_deref(), Some("read-cover"));
    assert_eq!(body[1].id.as_deref(), Some("open-cover"));
    assert_eq!(body[7].id.as_deref(), Some("point-at-zenith"));

    // The filter-plan loop: a `while` mode over the array parameter with
    // a literal budget.
    let filter_plan = &body[9];
    assert_eq!(filter_plan.id.as_deref(), Some("filter-plan"));
    let InstructionKind::Repeat(outer) = &filter_plan.kind else {
        panic!("filter-plan is {:?}", filter_plan.kind);
    };
    let RepeatMode::While {
        condition,
        max_iterations,
    } = &outer.mode
    else {
        panic!("mode is {:?}", outer.mode);
    };
    assert_eq!(
        condition.source(),
        "session.window_over != true && has(params.filters[session.filter_index])"
    );
    assert_eq!(max_iterations, &Bound::Literal(64));
    assert_eq!(outer.body.len(), 5);

    // The per-filter frame loop: a `while` mode whose budget is an
    // `$expr` over the plan count and the attempt allowance.
    let frames = &outer.body[2];
    assert_eq!(frames.id.as_deref(), Some("flat-frames"));
    let InstructionKind::Repeat(repeat) = &frames.kind else {
        panic!("flat-frames is {:?}", frames.kind);
    };
    let RepeatMode::While {
        condition,
        max_iterations,
    } = &repeat.mode
    else {
        panic!("mode is {:?}", repeat.mode);
    };
    assert!(condition.source().contains("session.flat_count"));
    let Bound::Expr(e) = max_iterations else {
        panic!("bound is {max_iterations:?}");
    };
    assert_eq!(
        e.source(),
        "params.filters[session.filter_index].count + params.max_extra_attempts"
    );
    // The target and the band are computed on the run's first frame,
    // after its capture and its median, before the band check.
    assert_eq!(repeat.body.len(), 8);
    assert_eq!(
        repeat.body[3].id.as_deref(),
        Some("target-from-first-frame")
    );

    // Tool args: `$expr` wrappers and literals are told apart.
    let InstructionKind::Tool(get_info) = &steps[2].kind else {
        panic!("third step is {:?}", steps[2].kind);
    };
    assert_eq!(get_info.tool, "get_camera_info");
    assert!(matches!(get_info.args["camera_id"], ArgValue::Expr(_)));
    assert!(get_info.retry.is_none());
    let InstructionKind::Tool(tracking) = &body[3].kind else {
        panic!("the try's fourth step is {:?}", body[3].kind);
    };
    assert_eq!(tracking.tool, "set_tracking");
    assert!(matches!(tracking.args["enabled"], ArgValue::Literal(_)));
}

#[test]
fn test_count_loops_carry_an_expr_bound() {
    let doc = parse(json!({
        "version": 1, "name": "t",
        "root": { "repeat": { "count": { "$expr": "params.count" } },
                  "body": [ { "tool": "capture" } ] }
    }));
    let InstructionKind::Repeat(repeat) = &doc.root.kind else {
        panic!("root is {:?}", doc.root.kind);
    };
    assert!(matches!(
        &repeat.mode,
        RepeatMode::Count {
            count: Bound::Expr(_),
            max_iterations: None
        }
    ));
}

#[test]
fn test_parameter_declarations_capture_type_and_default() {
    let doc = parse(corpus::golden_sky_flat());
    let train = &doc.parameters["train_id"];
    assert_eq!(train.ty, ParameterType::String);
    assert!(train.default.is_none());

    let tolerance = &doc.parameters["tolerance"];
    assert_eq!(tolerance.ty, ParameterType::Number);
    assert_eq!(tolerance.default, Some(json!(0.1)));

    let attempts = &doc.parameters["max_extra_attempts"];
    assert_eq!(attempts.ty, ParameterType::Integer);
    assert_eq!(attempts.default, Some(json!(30)));

    let dawn = &doc.parameters["dawn"];
    assert_eq!(dawn.ty, ParameterType::Boolean);
    assert_eq!(dawn.default, Some(json!(false)));

    let initial = &doc.parameters["initial_duration"];
    assert_eq!(initial.ty, ParameterType::Duration);
    // Duration defaults stay strings: expressions read them via seconds().
    assert_eq!(initial.default, Some(json!("1s")));

    let filters = &doc.parameters["filters"];
    assert_eq!(filters.ty, ParameterType::Array);
    assert!(filters.default.is_none());
    assert!(!filters.nullable);

    // The camera settings are required and nullable: a run states
    // `null` for a setting its camera does not have.
    let gain = &doc.parameters["gain"];
    assert_eq!(gain.ty, ParameterType::Integer);
    assert!(gain.nullable);
    assert!(gain.default.is_none());
    let binning = &doc.parameters["binning"];
    assert_eq!(binning.ty, ParameterType::String);
    assert!(!binning.nullable);
}

#[test]
fn test_set_entries_expose_path_segments_and_document_key() {
    let doc = parse(json!({
        "version": 1, "name": "t",
        "root": { "set": { "session.report.frames": "0" } }
    }));
    let InstructionKind::Set(entries) = &doc.root.kind else {
        panic!("root is {:?}", doc.root.kind);
    };
    assert_eq!(entries[0].path, vec!["report", "frames"]);
    assert_eq!(entries[0].key(), "session.report.frames");
}

#[test]
fn test_wait_until_defaults_poll_interval_to_ten_seconds() {
    let doc = parse(json!({
        "version": 1, "name": "t",
        "root": { "wait": { "until": "session.ready == true", "timeout": "1m" } }
    }));
    let InstructionKind::Wait(Wait::Until {
        poll_interval,
        timeout,
        ..
    }) = &doc.root.kind
    else {
        panic!("root is {:?}", doc.root.kind);
    };
    assert_eq!(*poll_interval, std::time::Duration::from_secs(10));
    assert_eq!(*timeout, std::time::Duration::from_mins(1));
}

#[test]
fn test_wait_duration_parses_a_literal_to_its_length() {
    let doc = parse(json!({
        "version": 1, "name": "t", "root": { "wait": { "duration": "1m30s" } }
    }));
    let InstructionKind::Wait(Wait::Duration(WaitDuration::Literal(duration))) = &doc.root.kind
    else {
        panic!("root is {:?}", doc.root.kind);
    };
    assert_eq!(*duration, std::time::Duration::from_secs(90));
}

#[test]
fn test_wait_duration_keeps_an_expr_wrapper_for_the_engine() {
    let doc = parse(json!({
        "version": 1, "name": "t",
        "root": { "wait": { "duration": { "$expr": "params.pause" } } }
    }));
    let InstructionKind::Wait(Wait::Duration(WaitDuration::Expr(expr))) = &doc.root.kind else {
        panic!("root is {:?}", doc.root.kind);
    };
    assert_eq!(expr.source(), "params.pause");
}

#[test]
fn test_log_level_defaults_to_debug() {
    let doc = parse(json!({
        "version": 1, "name": "t", "root": { "log": { "message": "x" } }
    }));
    let InstructionKind::Log(log) = &doc.root.kind else {
        panic!("root is {:?}", doc.root.kind);
    };
    assert_eq!(log.level, LogLevel::Debug);
    assert!(log.values.is_empty());
}

#[test]
fn test_log_level_names_each_level() {
    for (name, level) in [
        ("debug", LogLevel::Debug),
        ("info", LogLevel::Info),
        ("warn", LogLevel::Warn),
    ] {
        let doc = parse(json!({
            "version": 1, "name": "t", "root": { "log": { "level": name, "message": "x" } }
        }));
        let InstructionKind::Log(log) = &doc.root.kind else {
            panic!("root is {:?}", doc.root.kind);
        };
        assert_eq!(log.level, level, "{name}");
    }
}

#[test]
fn test_trigger_model_captures_gates_and_bookkeeping_fields() {
    let doc = parse(json!({
        "version": 1, "name": "t", "root": { "sequence": [] },
        "triggers": [ {
            "id": "refocus",
            "on": { "event": "exposure_complete" },
            "when": "event.document_id != null",
            "while": "session.imaging == true",
            "cooldown": "15m",
            "once": true,
            "do": [ { "log": { "message": "x" } } ]
        } ]
    }));
    let t = &doc.triggers[0];
    assert_eq!(t.id, "refocus");
    assert_eq!(t.on, TriggerSource::Event("exposure_complete".to_owned()));
    assert!(t.when.is_some() && t.while_gate.is_some());
    assert_eq!(t.cooldown, Some(std::time::Duration::from_mins(15)));
    assert!(t.once);
    assert_eq!(t.actions.len(), 1);
}

#[test]
fn test_trigger_once_defaults_to_false() {
    let doc = parse(json!({
        "version": 1, "name": "t", "root": { "sequence": [] },
        "triggers": [ { "id": "a", "on": { "event": "x" },
                        "do": [ { "log": { "message": "x" } } ] } ]
    }));
    assert!(!doc.triggers[0].once);
}

#[test]
fn test_estimated_and_max_duration_parse_to_durations() {
    let doc = parse(json!({
        "version": 1, "name": "t", "estimated_duration": "1h30m",
        "max_duration": "12h", "root": { "sequence": [] }
    }));
    assert_eq!(
        doc.estimated_duration,
        Some(std::time::Duration::from_mins(90))
    );
    assert_eq!(doc.max_duration, Some(std::time::Duration::from_hours(12)));
    let bare = parse(json!({ "version": 1, "name": "t", "root": { "sequence": [] } }));
    assert!(bare.estimated_duration.is_none() && bare.max_duration.is_none());
}
