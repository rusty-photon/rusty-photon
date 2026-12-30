//! BDD test entry point for the exposure-model service.
//!
//! These tests spawn two processes, exposure-model and rp with the
//! provider registered, against a camera, a flat panel and a safety
//! monitor this process simulates (`bdd/sim.rs`), and call the provider's
//! tools end-to-end through rp's MCP proxy.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::indexing_slicing
)]
#![allow(clippy::expect_used, clippy::panic)]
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
    clippy::struct_excessive_bools
)]

#[path = "bdd/sim.rs"]
mod sim;

#[path = "bdd/sky.rs"]
mod sky;

#[path = "bdd/world.rs"]
mod world;

#[path = "bdd/steps/mod.rs"]
mod steps;

bdd_infra::bdd_main! {
    use cucumber::World as _;
    use world::ExposureModelWorld;

    ExposureModelWorld::cucumber()
        // A step that matches no definition is `Skipped`, and a skipped
        // step passes: the scenario reports green having asserted nothing.
        // Fail the run on it instead (docs/skills/testing.md section 2.9).
        .fail_on_skipped()
        .after(|_feature, _rule, _scenario, _finished, maybe_world| {
            Box::pin(async move {
                if let Some(world) = maybe_world {
                    // Drop the streaming clients FIRST so rp's graceful
                    // shutdown can complete (testing.md §5.4): the
                    // scenario's client and any background caller.
                    world.mcp_client = None;
                    for (_, handle) in world.background_calls.drain(..) {
                        handle.abort();
                    }
                    if let Some(runner) = world.session_runner.as_mut() {
                        runner.stop().await;
                    }
                    // rp is the provider's MCP client, so it goes first;
                    // the provider then has no inbound connection left
                    // to wait for.
                    if let Some(rp) = world.rp.as_mut() {
                        rp.stop().await;
                    }
                    if let Some(provider) = world.exposure_model.as_mut() {
                        provider.stop().await;
                    }
                }
            })
        })
        .filter_run_and_exit("tests/features", |feat, _rule, sc| {
            // Scenarios whose implementation is to come
            // (docs/skills/testing.md § 2.7).
            !feat.tags.iter().chain(&sc.tags).any(|tag| tag == "wip" || tag == "@wip")
        })
        .await;
}
