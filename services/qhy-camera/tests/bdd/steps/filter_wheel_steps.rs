//! Filter-wheel steps.

use std::time::Duration;

use cucumber::{given, then, when};

use crate::world::{ascom_code, CameraWorld};

#[given(regex = r"^filterwheel device (\d+) is connected$")]
async fn filter_wheel_connected(world: &mut CameraWorld, device: u32) {
    world.wheel(device).set_connected(true).await.unwrap();
}

#[then(regex = r"^filterwheel device (\d+) reports (\d+) filter names$")]
async fn reports_filter_count(world: &mut CameraWorld, device: u32, count: usize) {
    assert_eq!(world.wheel(device).names().await.unwrap().len(), count);
}

#[then(
    regex = r"^filterwheel device (\d+) reports the generated names Filter0 through Filter(\d+)$"
)]
async fn reports_generated_names(world: &mut CameraWorld, device: u32, last: u32) {
    let names = world.wheel(device).names().await.unwrap();
    let expected: Vec<String> = (0..=last).map(|i| format!("Filter{i}")).collect();
    assert_eq!(names, expected);
}

#[when(regex = r"^I set filterwheel device (\d+) to position (\d+)$")]
async fn set_position(world: &mut CameraWorld, device: u32, position: usize) {
    world.wheel(device).set_position(position).await.unwrap();
}

// `And the filter wheel move ... completes` follows a `When` (When-typed); also
// registered as Then for robustness.
#[when(regex = r"^the filter wheel move on device (\d+) completes$")]
#[then(regex = r"^the filter wheel move on device (\d+) completes$")]
async fn move_completes(world: &mut CameraWorld, device: u32) {
    // The simulated CFW settles over a few reads; poll until it is no longer "moving".
    let filter_wheel = world.wheel(device);
    for _ in 0..40 {
        if filter_wheel.position().await.unwrap().is_some() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("filter wheel move did not complete");
}

#[then(regex = r"^filterwheel device (\d+) reports Position as moving$")]
async fn reports_moving(world: &mut CameraWorld, device: u32) {
    assert_eq!(world.wheel(device).position().await.unwrap(), None);
}

#[then(regex = r"^filterwheel device (\d+) reports Position as (\d+)$")]
async fn reports_position(world: &mut CameraWorld, device: u32, position: usize) {
    assert_eq!(
        world.wheel(device).position().await.unwrap(),
        Some(position)
    );
}

#[then(regex = r"^reading Position from filterwheel device (\d+) is rejected with ASCOM (\w+)$")]
async fn position_rejected(world: &mut CameraWorld, device: u32, code: String) {
    let error = world
        .wheel(device)
        .position()
        .await
        .expect_err("Position answered instead of refusing");
    assert_eq!(
        error.code.raw(),
        ascom_code(&code),
        "Position refused with the wrong code: {error}"
    );
}

#[when(regex = r"^I try to set filterwheel device (\d+) to position (\d+)$")]
async fn try_set_position(world: &mut CameraWorld, device: u32, position: usize) {
    world.last_error_code = world
        .wheel(device)
        .set_position(position)
        .await
        .err()
        .map(|e| e.code.raw());
}

#[then(regex = r"^filterwheel device (\d+) reports FocusOffsets of (\d+) zeros$")]
async fn reports_focus_offsets(world: &mut CameraWorld, device: u32, count: usize) {
    assert_eq!(
        world.wheel(device).focus_offsets().await.unwrap(),
        vec![0; count]
    );
}

#[then(regex = r"^filterwheel device (\d+) reports the filter names (.+)$")]
async fn reports_filter_names(world: &mut CameraWorld, device: u32, names: String) {
    let expected: Vec<String> = names.split(", ").map(str::to_string).collect();
    assert_eq!(world.wheel(device).names().await.unwrap(), expected);
}

// --- FW9: a wheel whose 12 V is cut -------------------------------------------

#[given("the qhy-camera service running with a simulated filter wheel whose power can be cut")]
async fn service_with_a_wheel_whose_power_can_be_cut(world: &mut CameraWorld) {
    world.cfw_power_file = Some(world.scratch_dir().join("cfw-unpowered"));
    world.start().await;
}

#[when(regex = r"^the power to filterwheel device (\d+) is cut$")]
async fn wheel_power_cut(world: &mut CameraWorld, _device: u32) {
    let power = world
        .cfw_power_file
        .as_ref()
        .expect("the service was not started with a wheel power file");
    std::fs::write(power, b"off").expect("write the wheel power file");
}

/// Each restore is told apart from the last, so the simulated wheel homes
/// once for each, whether or not it was called while the power was off.
#[when(regex = r"^the power to filterwheel device (\d+) is restored$")]
async fn wheel_power_restored(world: &mut CameraWorld, _device: u32) {
    world.cfw_power_restores += 1;
    let power = world
        .cfw_power_file
        .as_ref()
        .expect("the service was not started with a wheel power file");
    std::fs::write(power, format!("on {}", world.cfw_power_restores))
        .expect("write the wheel power file");
}

#[when(regex = r"^I disconnect filterwheel device (\d+)$")]
async fn disconnect_wheel(world: &mut CameraWorld, device: u32) {
    world.wheel(device).set_connected(false).await.unwrap();
}
