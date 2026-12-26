//! The nightly's publish job holds a failure to the platform it belongs to
//! (docs/packaging.md § Nightly channel).
//!
//! These tests read `nightly-packages.yml`'s `publish` and
//! `notify-on-failure` jobs and hold them to the shape that does so:
//! - macOS's own preparation, every step before the publish that reads
//!   `env.MACOS`, is the chain in [`MACOS_PREPARATION`]: each step runs once
//!   the one before passed and carries `continue-on-error`, and the publish
//!   takes macOS only once the last passed, so a failed render or an expired
//!   tap token drops macOS alone;
//! - every step after the publish runs whatever became of the steps before
//!   it (`!cancelled()`), so one channel's tail failing skips neither
//!   another's nor the finish that records them;
//! - the finish names Linux only once its repositories are pushed, and
//!   macOS only once the tap holds its formulas;
//! - the tracking issue reads what the publish published before how the job
//!   ended.
//!
//! They read the workflow with a YAML parser and an expression as the text
//! it is: they catch a step that drifts out of the shape, in review, not an
//! expression that says the same in other words.

use std::fs;

use saphyr::{LoadableYamlNode, YamlOwned as Yaml};

use crate::repo_root;

/// The workflow these tests read.
const WORKFLOW: &str = ".github/workflows/nightly-packages.yml";

/// The publish job's step that publishes the platforms' assets.
const PUBLISH: &str = "./.github/actions/packages/publish-nightly";

/// macOS's preparation, by step id, in order: each runs once the one before
/// passed, and the publish takes macOS once the last did.
const MACOS_PREPARATION: &[&str] = &[
    "macos-download",
    "macos-sums",
    "rust",
    "render",
    "tap-check",
];

/// The workflow, parsed.
fn workflow() -> Yaml {
    let path = repo_root().join(WORKFLOW);
    let text = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    Yaml::load_from_str(&text)
        .unwrap_or_else(|e| panic!("{WORKFLOW}: {e}"))
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("{WORKFLOW} holds no YAML document"))
}

/// `key` of the mapping `node`, which must have it.
fn get<'a>(node: &'a Yaml, key: &str) -> &'a Yaml {
    node.as_mapping_get(key)
        .unwrap_or_else(|| panic!("{WORKFLOW} has no `{key}` where the test reads one"))
}

/// The string `key` of the mapping `node` holds, or "" when it has no such
/// key.
fn text<'a>(node: &'a Yaml, key: &str) -> &'a str {
    node.as_mapping_get(key)
        .and_then(Yaml::as_str)
        .unwrap_or("")
}

/// Every string anywhere in `node`, keys left out.
fn strings(node: &Yaml) -> Vec<&str> {
    match node {
        Yaml::Sequence(items) => items.iter().flat_map(strings).collect(),
        Yaml::Mapping(map) => map.values().flat_map(strings).collect(),
        _ => node.as_str().into_iter().collect(),
    }
}

/// The steps of `job`.
fn steps<'a>(document: &'a Yaml, job: &str) -> &'a [Yaml] {
    get(get(get(document, "jobs"), job), "steps")
        .as_sequence()
        .unwrap_or_else(|| panic!("{WORKFLOW}: {job}'s steps are no list"))
}

/// The index of the publish job's publish step.
fn publish_step(steps: &[Yaml]) -> usize {
    steps
        .iter()
        .position(|step| text(step, "uses") == PUBLISH)
        .unwrap_or_else(|| panic!("{WORKFLOW}: the publish job has no step that uses {PUBLISH}"))
}

/// The step of `steps` whose id is `id`.
fn step<'a>(steps: &'a [Yaml], id: &str) -> &'a Yaml {
    steps
        .iter()
        .find(|step| text(step, "id") == id)
        .unwrap_or_else(|| panic!("{WORKFLOW}: the publish job has no step with the id {id}"))
}

/// `step`'s input `name`.
fn input<'a>(step: &'a Yaml, name: &str) -> &'a str {
    step.as_mapping_get("with")
        .map_or("", |with| text(with, name))
}

#[test]
fn macos_preparation_cannot_stop_the_other_platforms_publish() {
    let document = workflow();
    let steps = steps(&document, "publish");
    let publish = publish_step(steps);
    let before = &steps[..publish];
    // Each step of the chain comes before the publish, carries
    // continue-on-error, and runs once the one before passed.
    for (n, id) in MACOS_PREPARATION.iter().enumerate() {
        let found = before
            .iter()
            .find(|step| text(step, "id") == *id)
            .unwrap_or_else(|| panic!("macOS's preparation has no step {id} before the publish"));
        assert_eq!(
            found.as_mapping_get("continue-on-error").and_then(Yaml::as_bool),
            Some(true),
            "{id} must carry continue-on-error: true, or its failure stops the other platforms' publish"
        );
        let condition = text(found, "if");
        let runs_after = match n {
            0 => "env.MACOS != ''".to_owned(),
            _ => format!("steps.{}.outcome == 'success'", MACOS_PREPARATION[n - 1]),
        };
        assert!(
            condition.contains(&runs_after),
            "{id} runs on `{condition}`, not once `{runs_after}`"
        );
    }
    // No other step before the publish reads macOS.
    for found in before {
        let id = text(found, "id");
        if strings(found)
            .iter()
            .any(|s| s.contains("MACOS") || s.contains("macos"))
        {
            assert!(
                MACOS_PREPARATION.contains(&id),
                "a step before the publish reads macOS outside its preparation: {:?}",
                text(found, "name")
            );
        }
    }
    // The publish takes macOS only once the last step passed.
    let last = MACOS_PREPARATION[MACOS_PREPARATION.len() - 1];
    let platforms = input(&steps[publish], "platforms");
    assert!(
        platforms.contains(&format!("steps.{last}.outcome == 'success' && env.MACOS")),
        "the publish takes macOS on `{platforms}`, not once {last} passed"
    );
    assert_eq!(
        platforms.matches("MACOS").count(),
        1,
        "the publish names macOS more than once: `{platforms}`"
    );
}

#[test]
fn every_step_after_the_publish_runs_whatever_became_of_the_one_before() {
    let document = workflow();
    let steps = steps(&document, "publish");
    for found in &steps[publish_step(steps) + 1..] {
        let condition = text(found, "if");
        assert!(
            condition.trim_start().starts_with("${{ !cancelled() &&"),
            "{:?} runs on `{condition}`: a failed channel before it would skip it",
            text(found, "name")
        );
    }
}

#[test]
fn the_finish_names_a_platform_only_once_its_whole_channel_is_through() {
    let document = workflow();
    let steps = steps(&document, "publish");
    let finish = steps
        .iter()
        .find(|step| text(step, "uses") == "./.github/actions/packages/finish-nightly")
        .expect("the publish job records the platforms whose channel is through");
    let platforms = input(finish, "platforms");
    for (tail, platform) in [("r2", "linux"), ("tap", "macos")] {
        assert!(
            platforms.contains(&format!(
                "steps.{tail}.outcome == 'success' && '{platform}'"
            )),
            "the finish names {platform} on `{platforms}`, not once the step {tail} passed"
        );
        step(steps, tail);
    }
}

#[test]
fn the_issue_reads_what_published_before_how_the_publish_ended() {
    let document = workflow();
    let body = steps(&document, "notify-on-failure")
        .iter()
        .find(|step| text(step, "uses") == "./.github/actions/tracking-issue")
        .map(|step| input(step, "body"))
        .expect("notify-on-failure opens the tracking issue");
    let lines: Vec<&str> = body.lines().filter(|line| line.contains("${{")).collect();
    assert_eq!(lines.len(), 3, "a line per platform:\n{body}");
    for line in lines {
        let at = |what: &str| {
            line.find(what)
                .unwrap_or_else(|| panic!("the issue's line reads no `{what}`: {line}"))
        };
        let finished = at("needs.publish.outputs.finished");
        let published = at("needs.publish.outputs.published");
        let ended = at("needs.publish.result != 'success'");
        assert!(
            finished < published && published < ended,
            "the issue's line reads how the publish ended before what it published: {line}"
        );
    }
}
