//! The simulated rig: its camera, panel and safety monitor, and what a
//! scenario presets and reads of them.

use std::time::Duration;

use cucumber::gherkin::Step;
use cucumber::{given, then, when};

use crate::sim::{SimMode, SimRig};
use crate::world::ExposureModelWorld;

/// How long a step waits for the rig to reach a state.
const WAIT: Duration = Duration::from_secs(60);

/// Poll `reached` until it holds, or fail naming `what`.
async fn wait_until(what: &str, budget: Duration, mut reached: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + budget;
    while !reached() {
        assert!(
            std::time::Instant::now() < deadline,
            "{what} not within {budget:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[given("a simulated camera behind a flat panel with these modes:")]
async fn simulated_camera(world: &mut ExposureModelWorld, step: &Step) {
    let table = step.table.as_ref().expect("step requires a modes table");
    let mut rows = table.rows.iter();
    let header = rows.next().expect("the modes table must have a header");
    assert_eq!(
        header.as_slice(),
        [
            "readout_mode",
            "gain",
            "bias_adu",
            "e_per_adu",
            "read_noise_e",
            "compresses_from_adu"
        ],
        "modes table header"
    );
    let number = |cell: &String| -> f64 {
        cell.parse()
            .unwrap_or_else(|e| panic!("mode figure {cell:?}: {e}"))
    };
    let modes = rows
        .map(|row| SimMode {
            name: row[0].clone(),
            gain: row[1].parse().expect("a mode's gain"),
            bias_adu: number(&row[2]),
            e_per_adu: number(&row[3]),
            read_noise_e: number(&row[4]),
            compresses_from_adu: (row[5] != "-").then(|| number(&row[5])),
        })
        .collect();
    world.sim = Some(SimRig::start(modes).await);
}

#[given(expr = "the simulated camera bins up to {int}")]
fn camera_bins_up_to(world: &mut ExposureModelWorld, max_bin: u8) {
    world.sim().set_max_bin(max_bin);
}

#[given(expr = "the simulated camera refuses a binning of {int}")]
fn camera_refuses_bin(world: &mut ExposureModelWorld, bin: u8) {
    world.sim().refuse_bin(bin);
}

#[given(
    expr = "the simulated camera starts in readout mode {string} at gain {int} and offset {int}"
)]
fn camera_starts_at(world: &mut ExposureModelWorld, mode: String, gain: i32, offset: i32) {
    world.sim().set_settings(&mode, gain, offset);
}

#[given("the simulated camera has a colour sensor")]
fn camera_has_colour_sensor(world: &mut ExposureModelWorld) {
    world.sim().set_colour();
}

#[given("the simulated cover starts open")]
fn cover_starts_open(world: &mut ExposureModelWorld) {
    world.sim().set_cover_open(true);
}

#[given("a simulated safety monitor that reports safe")]
fn monitor_reports_safe(world: &mut ExposureModelWorld) {
    world.sim().set_safe(true);
    world.monitored = true;
}

#[when("the simulated safety monitor reports unsafe")]
fn monitor_reports_unsafe(world: &mut ExposureModelWorld) {
    world.sim().set_safe(false);
}

#[when(expr = "the simulated camera's driver version becomes {string}")]
fn driver_version_becomes(world: &mut ExposureModelWorld, version: String) {
    world.sim().set_driver_version(version);
}

#[when("the simulated panel is lit")]
async fn panel_is_lit(world: &mut ExposureModelWorld) {
    let sim = world.sim();
    wait_until("the panel was lit", WAIT, || sim.brightness() > 0).await;
}

#[when(expr = "the simulated camera is exposing a flat at a binning of {int}")]
async fn camera_exposing_flat(world: &mut ExposureModelWorld, bin: u8) {
    let sim = world.sim();
    wait_until("a flat at the binning was exposed", WAIT, || {
        sim.exposed()
            .iter()
            .any(|frame| frame.bin == bin && frame.brightness > 0)
    })
    .await;
}

#[then(expr = "the simulated cover should be {word}")]
fn cover_should_be(world: &mut ExposureModelWorld, expected: String) {
    assert_eq!(world.sim().cover_open(), expected == "open");
}

#[then(expr = "the simulated cover should be open within {int} seconds")]
async fn cover_open_within(world: &mut ExposureModelWorld, seconds: u64) {
    let sim = world.sim();
    wait_until("the cover was open", Duration::from_secs(seconds), || {
        sim.cover_open()
    })
    .await;
}

#[then("the simulated panel should still be lit")]
fn panel_lit(world: &mut ExposureModelWorld) {
    assert!(world.sim().brightness() > 0, "the panel went off");
}

#[then("the simulated panel should be off")]
fn panel_off(world: &mut ExposureModelWorld) {
    assert_eq!(world.sim().brightness(), 0, "the panel's brightness");
}

#[then(
    expr = "the simulated camera should be in readout mode {string} at gain {int} and offset {int}"
)]
fn camera_should_be_at(world: &mut ExposureModelWorld, mode: String, gain: i32, offset: i32) {
    assert_eq!(world.sim().settings(), (mode, gain, offset));
}

#[then("the simulated camera has exposed no frame")]
fn no_frame_exposed(world: &mut ExposureModelWorld) {
    let exposed = world.sim().exposed();
    assert!(exposed.is_empty(), "frames were exposed: {exposed:?}");
}

#[then("no frame was exposed while the simulated cover was open")]
fn no_frame_behind_an_open_cover(world: &mut ExposureModelWorld) {
    let exposed = world.sim().exposed();
    assert!(!exposed.is_empty(), "no frame was exposed at all");
    assert!(
        exposed.iter().all(|frame| !frame.cover_open),
        "a frame was exposed while the cover was open: {exposed:?}"
    );
}
