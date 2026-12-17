//! BDD test entry point for pier-cam.
//!
//! The scenarios start the `pier-cam` binary; those of the night spawn
//! `OmniSim`, whose camera stands in for the pier camera, and rp at a site
//! the harness computes to be in the night or in the day
//! (docs/services/pier-cam.md § Testing Strategy).
//!
//! A scenario tagged `@wip` lands before the code that makes it pass, the
//! convention of `docs/skills/testing.md` §2.7, and is filtered out. The
//! filter accepts the tag with or without a leading `@`.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::indexing_slicing
)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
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
    use world::PierCamWorld;

    PierCamWorld::cucumber()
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
                    // pier-cam is rp's MCP client, so it goes first; rp
                    // then has no inbound connection left to wait for.
                    world.stop_pier_cam().await;
                    if let Some(handle) = world.tls_service.as_mut() {
                        handle.stop().await;
                    }
                    if let Some(rp) = world.rp.as_mut() {
                        rp.stop().await;
                    }
                }
            })
        })
        .filter_run_and_exit("tests/features", |feat, _rule, sc| {
            let tagged = |tag: &str| {
                feat.tags.iter().chain(sc.tags.iter()).any(|t| {
                    t.strip_prefix('@').unwrap_or(t) == tag
                })
            };
            !tagged("wip")
        })
        .await;
}
