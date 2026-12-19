//! `ConformU` compliance tests for the Astro-Physics GTO mount driver.
//!
//! Runs `ConformU`'s Alpaca protocol and Telescope conformance suites, its
//! full test set, against the driver built with `mock`, which serves the
//! controller simulator in place of its configured link. The simulator
//! starts initialized, unparked and still, at a site above `ConformU`'s
//! 10° gate so its side-of-pier tests run, and its gotos travel fast enough
//! that the run's slews do not dominate it.
#![cfg(feature = "conformu")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::unreachable)]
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

use bdd_infra::{run_conformu, ConformuRun, ServiceHandle};

/// The site the configuration names and the simulator holds, so the start
/// finds them the same.
const LATITUDE: f64 = 47.6062;
const LONGITUDE: f64 = -122.3321;

/// The local sidereal time now at `longitude` (east positive), in hours,
/// to well within the second `ConformU`'s check needs: the simulator's
/// clock starts there, as a controller initialized from the host's clock
/// would.
fn local_sidereal_time(longitude: f64) -> f64 {
    const J2000_UNIX_SECONDS: f64 = 946_728_000.0;
    let unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    let days = (unix - J2000_UNIX_SECONDS) / 86_400.0;
    let gmst = 18.697_374_558 + 24.065_709_824_419_08 * days;
    (gmst + longitude / 15.0).rem_euclid(24.0)
}

#[tokio::test]
async fn conformu_compliance_tests() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let test_dir = bdd_infra::scratch::new_dir("conformu-ap-mount-")?;
    let config_path = test_dir.path().join("ap-mount.json");
    let seed_path = test_dir.path().join("simulator-state.json");

    // The TCP link is replaced by the simulator in the mock binary, so its
    // host is never resolved.
    let config = serde_json::json!({
        "transport": { "kind": "tcp", "host": "simulator.invalid", "port": 23 },
        "server": { "port": 0, "bind_address": "127.0.0.1" },
        "mount": {
            "name": "ConformU Test AstroPhysics GTO Mount",
            "unique_id": "conformu-ap-mount-001",
            "site": {
                "latitude_degrees": LATITUDE,
                "longitude_degrees": LONGITUDE,
                "elevation_metres": 56.0
            }
        }
    });
    let seed = serde_json::json!({
        "mount": "still",
        "site_latitude_degrees": LATITUDE,
        "site_longitude_degrees": LONGITUDE,
        "sidereal_time_hours": local_sidereal_time(LONGITUDE),
        "slew_degrees_per_second": 20.0
    });
    std::fs::write(&config_path, serde_json::to_string_pretty(&config)?)?;
    std::fs::write(&seed_path, serde_json::to_string(&seed)?)?;

    let mut handle = ServiceHandle::try_start_with_env(
        env!("CARGO_PKG_NAME"),
        &[
            "--config",
            config_path.to_str().expect("a UTF-8 path"),
            "--simulator-state",
            seed_path.to_str().expect("a UTF-8 path"),
        ],
        &[],
    )
    .await?;

    println!("::group::ConformU Telescope Compliance Test Results");
    println!(
        "Running ASCOM Alpaca Telescope compliance tests on port {}...",
        handle.port()
    );
    let result = run_conformu("telescope", &handle.base_url(), 0, None).await;
    handle.stop().await;
    println!("::endgroup::");

    match result? {
        ConformuRun::Skipped => println!("CONFORMU_PATH not set; skipped"),
        ConformuRun::Passed => println!("ConformU compliance tests PASSED"),
    }
    Ok(())
}
