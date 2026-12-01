//! Every step of every scenario, `@wip` ones included, matches exactly one
//! step definition.
//!
//! The BDD runner skips `@wip` scenarios, so its `fail_on_skipped` never
//! sees their steps; this test holds them to the step definitions while
//! they wait on the driver, outlines expanded row by row, without starting
//! the service.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::unreachable,
    clippy::panic,
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::indexing_slicing
)]
// Curated test-scope allow list — documented in the root Cargo.toml [workspace.lints] block.
#![allow(
    clippy::needless_pass_by_ref_mut,
    clippy::needless_pass_by_value,
    clippy::unused_async,
    clippy::unused_async_trait_impl,
    clippy::used_underscore_binding,
    clippy::significant_drop_tightening,
    clippy::significant_drop_in_scrutinee,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    clippy::cast_possible_wrap,
    clippy::suboptimal_flops,
    clippy::too_many_lines,
    clippy::option_if_let_else,
    clippy::match_same_arms,
    clippy::float_cmp,
    clippy::similar_names,
    clippy::struct_excessive_bools,
    // The step modules are compiled here for their definitions alone.
    dead_code
)]

#[path = "bdd/world.rs"]
mod world;

#[path = "bdd/steps/mod.rs"]
mod steps;

use cucumber::gherkin::{Feature, GherkinEnv, Scenario, Step};
use cucumber::World as _;

/// Each row of a scenario's examples as (column, value) pairs; one empty
/// row for a plain scenario.
fn example_rows(scenario: &Scenario) -> Vec<Vec<(String, String)>> {
    if scenario.examples.is_empty() {
        return vec![Vec::new()];
    }
    scenario
        .examples
        .iter()
        .filter_map(|e| e.table.as_ref())
        .flat_map(|table| {
            let head = table.rows[0].clone();
            table.rows[1..]
                .iter()
                .map(move |row| head.iter().cloned().zip(row.iter().cloned()).collect())
        })
        .collect()
}

#[test]
fn test_every_step_matches_one_definition() {
    let collection = world::ApMountWorld::collection();
    let mut problems = Vec::new();
    let mut scenarios = 0_usize;
    // Cargo runs a test in the package's directory, Bazel in its runfiles
    // root.
    let dir = ["tests/features", "services/ap-mount/tests/features"]
        .into_iter()
        .map(std::path::PathBuf::from)
        .find(|d| d.is_dir())
        .expect("the feature files, under tests/features");
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        let feature = Feature::parse_path(&path, GherkinEnv::default())
            .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let background: Vec<Step> = feature
            .background
            .as_ref()
            .map_or_default(|b| b.steps.clone());
        for scenario in &feature.scenarios {
            for row in example_rows(scenario) {
                scenarios += 1;
                for step in background.iter().chain(&scenario.steps) {
                    let mut step = step.clone();
                    for (column, value) in &row {
                        step.value = step.value.replace(&format!("<{column}>"), value);
                    }
                    match collection.find(&step) {
                        Ok(Some(_)) => {}
                        Ok(None) => problems.push(format!(
                            "{}: {:?} {:?} matches no definition",
                            path.display(),
                            step.ty,
                            step.value
                        )),
                        Err(e) => problems.push(format!(
                            "{}: {:?} matches several: {e:?}",
                            path.display(),
                            step.value
                        )),
                    }
                }
            }
        }
    }
    problems.sort();
    problems.dedup();
    assert!(scenarios > 0, "no scenarios under {}", dir.display());
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}
