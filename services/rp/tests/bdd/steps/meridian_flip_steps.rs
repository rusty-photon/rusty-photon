//! BDD step definitions for the Meridian Flip Watch
//! (`meridian_flip.feature`, rp.md § Meridian Flip Watch).
//!
//! The scenarios place the simulated mount by hour angle against the
//! simulator's own sidereal clock: a slew to `lst − ha` lands on the pier
//! side `OmniSim`'s hour-angle split gives that point (a sync would keep
//! the side the mount is on). The event, tool-result, safety-status and park
//! assertions are the shared steps of `event_steps.rs`,
//! `power_switching_steps.rs`, `safety_steps.rs` and `guider_steps.rs`.

use std::time::Duration;

use cucumber::{given, then};

use bdd_infra::rp_harness::{MeridianFlipConfig, OmniSimHandle};

use crate::world::RpWorld;

/// `SideOfPier` as Alpaca numbers it.
const PIER_EAST: f64 = 0.0;
const PIER_WEST: f64 = 1.0;

/// A declination clear of the pole and well above the simulator site's
/// horizon at the meridian (its latitude is 51°).
const TARGET_DEC: f64 = 20.0;

#[given(
    expr = "the meridian flip watch reads every {int} ms and waits {int} seconds for an acknowledgement"
)]
async fn watch_configured(world: &mut RpWorld, poll_ms: u64, ack_secs: u64) {
    configure_watch(
        world,
        MeridianFlipConfig {
            enabled: true,
            poll_interval: Duration::from_millis(poll_ms),
            ack_timeout: Duration::from_secs(ack_secs),
        },
    )
    .await;
}

#[given("the meridian flip watch is off")]
async fn watch_off(world: &mut RpWorld) {
    configure_watch(
        world,
        MeridianFlipConfig {
            enabled: false,
            poll_interval: Duration::from_secs(30),
            ack_timeout: Duration::from_mins(15),
        },
    )
    .await;
}

/// The watch's config, a fast safety poll so an overdue flip reaches
/// the unsafe transition in test time, and the simulator's own site, so
/// `get_meridian_status` (which needs a site) answers and rp's connect
/// check of the mount's site passes.
async fn configure_watch(world: &mut RpWorld, flip: MeridianFlipConfig) {
    if world.omnisim.is_none() {
        world.omnisim = Some(OmniSimHandle::start().await);
    }
    world.mount_meridian_flip = Some(flip);
    world.safety_poll_interval = Some(Duration::from_millis(250));
    world.site = Some(
        OmniSimHandle::get_telescope_site()
            .await
            .expect("failed to read the simulated mount's site"),
    );
}

#[given(
    expr = "the simulated mount slews onto pier West, to a point {int} seconds east of the meridian"
)]
async fn tracks_on_pier_west(_world: &mut RpWorld, seconds: u32) {
    let hour_angle = -f64::from(seconds) / 3600.0;
    place_at_hour_angle(hour_angle).await;
    assert_side(
        PIER_WEST,
        "pier West, slewed to a point east of the meridian",
    )
    .await;
}

#[given(
    expr = "the simulated mount slews onto pier East, to a point {int} minutes past the meridian"
)]
async fn tracks_on_pier_east(_world: &mut RpWorld, minutes: u32) {
    let hour_angle = f64::from(minutes) / 60.0;
    place_at_hour_angle(hour_angle).await;
    assert_side(PIER_EAST, "pier East, slewed to a point past the meridian").await;
}

#[then("the simulated mount should report pier East")]
async fn reports_pier_east(_world: &mut RpWorld) {
    assert_side(PIER_EAST, "pier East").await;
}

#[then("the simulated mount should report pier West")]
async fn reports_pier_west(_world: &mut RpWorld) {
    assert_side(PIER_WEST, "pier West").await;
}

/// Track and slew to the point at `hour_angle` hours (positive west of
/// the meridian) on the simulator's own sidereal clock.
async fn place_at_hour_angle(hour_angle: f64) {
    OmniSimHandle::set_telescope_tracking(true)
        .await
        .expect("failed to enable the simulated mount's tracking");
    let lst = OmniSimHandle::get_telescope_sidereal_time()
        .await
        .expect("failed to read the simulated mount's sidereal time");
    let ra = (lst - hour_angle).rem_euclid(24.0);
    OmniSimHandle::slew_telescope_to(ra, TARGET_DEC, Duration::from_secs(60))
        .await
        .expect("failed to slew the simulated mount");
}

async fn assert_side(expected: f64, what: &str) {
    let side = OmniSimHandle::get_telescope_side_of_pier()
        .await
        .expect("failed to read the simulated mount's side of pier");
    #[expect(
        clippy::float_cmp,
        reason = "Alpaca's SideOfPier is an integer the JSON carries exactly"
    )]
    let matches = side == expected;
    assert!(
        matches,
        "expected the simulated mount on {what} (SideOfPier {expected}), it reports {side}"
    );
}

/// A config rp refuses at load: a safety monitor under the id the
/// watch's safety source has. Consumed by `rp attempts to start`.
#[given(expr = "an rp config with a safety monitor named {string}")]
fn config_with_safety_monitor_named(world: &mut RpWorld, id: String) {
    let dir = tempfile::tempdir().expect("create temp dir for rp config");
    let config = serde_json::json!({
        "session": { "data_directory": dir.path().join("data").to_string_lossy() },
        "equipment": {
            "safety_monitors": [
                { "id": id, "alpaca_url": "http://127.0.0.1:9", "device_number": 0 }
            ]
        },
        "server": { "port": 0, "bind_address": "127.0.0.1" }
    });
    let path = dir.path().join("config.json");
    std::fs::write(
        &path,
        serde_json::to_string_pretty(&config).expect("serialize rp config"),
    )
    .expect("write rp config file");
    world.config_rest_path = Some(path);
    world.config_rest_dir = Some(dir);
}
