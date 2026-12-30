//! BDD entry point for `ui-htmx`. Each scenario spawns the real `ui-htmx`
//! binary, and a real rp where the scenario reads one, and drives the BFF
//! over HTTP, so the `bdd_infra::bdd_main!` macro is used (child-process
//! spawning, skipped under Miri). The binaries must be pre-built with
//! `--all-features`.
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
    clippy::struct_excessive_bools
)]

#[path = "bdd/browser.rs"]
mod browser;

#[path = "bdd/dom.rs"]
mod dom;

#[path = "bdd/snapshot.rs"]
mod snapshot;

#[path = "bdd/sse_client.rs"]
mod sse_client;

#[path = "bdd/world.rs"]
mod world;

#[path = "bdd/steps/mod.rs"]
mod steps;

bdd_infra::bdd_main! {
    use cucumber::World as _;
    use world::UiWorld;

    UiWorld::cucumber()
        // A `@serial` scenario runs alone, as cucumber's own default has it;
        // so does every `@browser` scenario in a Safari run, since macOS runs
        // one Safari and one WebDriver session at a time (browser.rs). The
        // rest run concurrently.
        .which_scenario(|feature, rule, scenario| {
            let tagged = |want: &str| {
                scenario
                    .tags
                    .iter()
                    .chain(rule.iter().flat_map(|r| &r.tags))
                    .chain(&feature.tags)
                    .any(|t| t.trim_start_matches('@') == want)
            };
            if tagged("serial")
                || (tagged("browser") && browser::Engine::from_env() == browser::Engine::Safari)
            {
                cucumber::runner::ScenarioType::Serial
            } else {
                cucumber::runner::ScenarioType::Concurrent
            }
        })
        // A step that matches no definition is `Skipped`, and a skipped
        // step passes: the scenario reports green having asserted nothing.
        // Fail the run on it instead (docs/skills/testing.md section 2.9).
        .fail_on_skipped()
        .before(|_feature, _rule, _scenario, _world| {
            Box::pin(async move {
                // The flat-training page's training scenarios share one
                // OmniSim, so each starts with every device class reset to
                // its defaults. Until a step has started it, the call sends
                // nothing (docs/skills/testing.md § 5.5).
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
                    // Teardown order is load-bearing (testing.md §5.4): quit the
                    // browser FIRST so the WebDriver session closes (and the
                    // server tears its browser down) before the BFF stops — a
                    // live session holds connections to the BFF open. Drop any
                    // open SSE reader for the same reason (an open
                    // /stream/events response blocks the BFF's graceful shutdown
                    // and silently loses its subprocess coverage). Then stop the
                    // BFF (so it stops calling rp and the survey camera), then
                    // the survey camera, then rp, then calibrator-flats and
                    // exposure-model, which rp's catalog proxies to.
                    if let Some(browser) = world.browser.take() {
                        browser.quit().await;
                    }
                    world.sse = None;
                    // A cutout the survey stub still holds keeps the BFF's
                    // request for the sky open, as the SSE reader does.
                    if let Some(skyview) = world.skyview.as_ref() {
                        skyview.release();
                    }
                    if let Some(ui) = world.ui.as_mut() {
                        ui.stop().await;
                    }
                    if let Some(survey_camera) = world.survey_camera.as_mut() {
                        survey_camera.stop().await;
                    }
                    if let Some(rp) = world.rp.as_mut() {
                        rp.stop().await;
                    }
                    if let Some(calibrator_flats) = world.calibrator_flats.as_mut() {
                        calibrator_flats.stop().await;
                    }
                    if let Some(exposure_model) = world.exposure_model.as_mut() {
                        exposure_model.stop().await;
                    }
                }
            })
        })
        // Scenario filter (the `_and_exit` variant: a bare `filter_run` lets
        // failures exit 0 under `harness = false` — see testing.md §2.7):
        //   * `@wip` is never run in the default suite (test-first artifacts).
        //   * `@browser` needs a real browser and its WebDriver server (the
        //     engine `UI_TEST_BROWSER` names, browser.rs) and is advisory;
        //     opt in with `UI_BROWSER_TESTS=1`. Gating on an env var (not a
        //     cargo feature) keeps browser flake out of the `--all-features`
        //     required gate while leaving `thirtyfour` always compiled.
        //   * `@browser-process-group` reads the process group the WebDriver
        //     server leads, which Safari, started through macOS, is not in:
        //     a Safari run leaves it out.
        //   * `@touch` drives touch pointers, which WebKit's WebDriver
        //     simulates on iOS alone (WTF's PlatformEnableCocoa.h enables
        //     WEBDRIVER_TOUCH_INTERACTIONS for IOS_FAMILY; WebKitGTK's
        //     automation session simulates mouse, keyboard and wheel input
        //     only): a WebKit or Safari run leaves it out.
        .filter_run_and_exit("tests/features", |feature, _rule, scenario| {
            let tagged = |tag: &str| {
                let want = tag.trim_start_matches('@');
                let matches = |t: &String| t.trim_start_matches('@') == want;
                feature.tags.iter().any(matches) || scenario.tags.iter().any(matches)
            };
            if tagged("wip") {
                return false;
            }
            if tagged("browser") && std::env::var("UI_BROWSER_TESTS").is_err() {
                return false;
            }
            if tagged("browser-process-group")
                && browser::Engine::from_env() == browser::Engine::Safari
            {
                return false;
            }
            if tagged("touch") && browser::Engine::from_env() != browser::Engine::Firefox {
                return false;
            }
            true
        })
        .await;
}
