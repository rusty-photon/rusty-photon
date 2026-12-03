//! BDD test entry point for the guide-darks service.
//!
//! These tests serve `guide-simulator-alpaca`'s camera and mount in the
//! test process, and spawn `OmniSim`, the guider, guide-darks and rp with
//! the provider registered; they call the darks tools end-to-end through
//! rp's MCP proxy.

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

#[path = "bdd/world.rs"]
mod world;

#[path = "bdd/steps/mod.rs"]
mod steps;

bdd_infra::bdd_main! {
    use cucumber::World as _;
    use world::GuideDarksWorld;

    GuideDarksWorld::cucumber()
        // A step that matches no definition is `Skipped`, and a skipped
        // step passes: the scenario reports green having asserted nothing.
        // Fail the run on it instead (docs/skills/testing.md section 2.9).
        .fail_on_skipped()
        .before(|_feature, _rule, _scenario, _world| {
            Box::pin(async move {
                // The scenarios of this process share one OmniSim, so each
                // starts with every device class restarted to its defaults.
                // Until a step has started that OmniSim, the call sends
                // nothing and returns Ok. See docs/skills/testing.md § 5.5.
                if let Err(errors) =
                    bdd_infra::rp_harness::OmniSimHandle::reset_all_devices().await
                {
                    panic!("OmniSim device reset failed: {}", errors.join("; "));
                }
            })
        })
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
                    // rp is the provider's MCP client, so it goes first;
                    // the provider then has no inbound connection left
                    // to wait for. The guider and the simulated devices
                    // it is a client of go last.
                    if let Some(rp) = world.rp.as_mut() {
                        rp.stop().await;
                    }
                    if let Some(provider) = world.provider.as_mut() {
                        provider.stop().await;
                    }
                    if let Some(guider) = world.guider.as_mut() {
                        guider.stop().await;
                    }
                    if let Some(sim) = world.sim.take() {
                        sim.stop().await;
                    }
                }
            })
        })
        .run_and_exit("tests/features")
        .await;
}
