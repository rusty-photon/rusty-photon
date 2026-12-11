//! BDD step definitions for the `Light` a capture starts its exposure
//! with (`capture_shutter.feature`, rp.md § Capture Tool Details,
//! "Shutter"). The camera is `guide-simulator-alpaca`'s, which records
//! the `Light` of every exposure it starts.

use cucumber::{given, then};

use crate::steps::capture_gain_offset_steps::{add_the_simulated_camera, sim_devices};
use crate::steps::tool_steps::start_rp;
use crate::world::RpWorld;

// ---------------------------------------------------------------------------
// Given
// ---------------------------------------------------------------------------

/// No file naming pattern, so a typed frame keeps the flat `<uuid8>.fits`
/// name and needs none of the tokens (`{night_date}`, `{sensor_temp}`)
/// the simulated camera's roster gives no value for.
#[given("rp is running with the simulated camera and no naming templates configured")]
async fn rp_with_the_simulated_camera_and_no_templates(world: &mut RpWorld) {
    add_the_simulated_camera(world).await;
    world.clear_file_naming_pattern = true;
    start_rp(world).await;
}

// ---------------------------------------------------------------------------
// Then
// ---------------------------------------------------------------------------

#[then(expr = "the simulated camera's last exposure should have been started with Light {word}")]
fn last_exposure_started_with_light(world: &mut RpWorld, light: String) {
    let light: bool = light
        .parse()
        .unwrap_or_else(|e| panic!("Light {light:?} is neither true nor false: {e}"));
    let exposures = sim_devices(world).exposures();
    let last = exposures
        .last()
        .expect("the simulated camera started no exposure");
    assert_eq!(
        last.light, light,
        "the simulated camera's last exposure was started with Light {}",
        last.light
    );
}
