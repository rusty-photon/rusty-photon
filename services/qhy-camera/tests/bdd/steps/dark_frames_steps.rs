//! Dark-frame steps (E4): the simulated camera with a mechanical shutter, and
//! what a frame's pixels say about whether light reached the sensor.

use cucumber::{given, then};

use crate::world::CameraWorld;

#[given("the qhy-camera service running with a simulated camera that has a mechanical shutter")]
async fn service_with_a_mechanical_shutter(world: &mut CameraWorld) {
    world.mechanical_shutter = true;
    world.start().await;
}

/// The brightest pixel of the frame camera device 0 holds.
async fn brightest_pixel(world: &CameraWorld) -> i32 {
    let image = world.camera().image_array().await.unwrap();
    image
        .iter()
        .copied()
        .max()
        .expect("the ImageArray holds no pixels")
}

#[then(regex = r"^some pixel of the ImageArray from camera device (\d+) reads above (\d+) ADU$")]
async fn some_pixel_reads_above(world: &mut CameraWorld, _device: u32, level: i32) {
    let brightest = brightest_pixel(world).await;
    assert!(
        brightest > level,
        "the brightest pixel reads {brightest} ADU, none above {level}"
    );
}

#[then(regex = r"^no pixel of the ImageArray from camera device (\d+) reads above (\d+) ADU$")]
async fn no_pixel_reads_above(world: &mut CameraWorld, _device: u32, level: i32) {
    let brightest = brightest_pixel(world).await;
    assert!(
        brightest <= level,
        "a pixel reads {brightest} ADU, above {level}"
    );
}
