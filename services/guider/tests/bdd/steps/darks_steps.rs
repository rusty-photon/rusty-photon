//! Steps of `darks.feature`: masters made from frames of the simulated
//! camera covered, sent to `PUT /api/v1/darks/{exposure}`, and the
//! library's reads.

use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use cucumber::{given, then, when};
use ndarray::{Array2, Axis};
use serde_json::{json, Value};

use crate::steps::config_steps::json_value;
use crate::steps::loop_steps::latest;
use crate::world::{set_pointer, GuiderWorld, WAIT_BUDGET};

/// The boundary of the multipart bodies the suite sends.
const BOUNDARY: &str = "rusty-photon-guider-bdd-dark";

/// The configuration's state directory's `darks/`.
fn darks_dir(world: &GuiderWorld) -> PathBuf {
    PathBuf::from(
        world.config["state_dir"]
            .as_str()
            .expect("the configuration names a state directory"),
    )
    .join("darks")
}

/// `GET path` on the guider, answered 200.
async fn read(world: &GuiderWorld, path: &str) -> Value {
    let (status, body) = world.get(path).await.unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(status, 200, "GET {path} answered {status}: {body}");
    body
}

/// One frame of the simulated camera, exposed for `exposure` by a client
/// of the suite's own, indexed `[[y, x]]`.
async fn frame(world: &GuiderWorld, exposure: Duration) -> Array2<i32> {
    let camera = world.sim_camera().await;
    camera
        .start_exposure(exposure, true)
        .await
        .expect("StartExposure");
    let start = Instant::now();
    while !camera.image_ready().await.expect("ImageReady") {
        assert!(
            start.elapsed() < WAIT_BUDGET,
            "the simulated frame never came"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let image = camera.image_array().await.expect("ImageArray");
    image.index_axis(Axis(2), 0).reversed_axes().to_owned()
}

/// The master of `frames` frames of the covered camera at `exposure`, as
/// the guide-darks provider makes it: the mean of each pixel rounded to a
/// whole ADU, and the noise of one dark from frame to frame, the median
/// over consecutive pairs of their difference's spread over √2. The
/// camera is set to `gain` and `offset` first when they are named.
async fn make_master(
    world: &mut GuiderWorld,
    exposure_ms: u64,
    frames: usize,
    settings: Option<(i32, i32)>,
) {
    let exposure = Duration::from_millis(exposure_ms);
    let camera = world.sim_camera().await;
    if let Some((gain, offset)) = settings {
        camera.set_gain(gain).await.expect("set Gain");
        camera.set_offset(offset).await.expect("set Offset");
    }
    world.sim().set_covered(true);
    let mut darks = Vec::with_capacity(frames);
    for _ in 0..frames {
        darks.push(frame(world, exposure).await);
    }
    world.sim().set_covered(false);
    let sum = darks
        .iter()
        .fold(Array2::<i64>::zeros(darks[0].dim()), |sum, dark| {
            sum + dark.mapv(i64::from)
        });
    let count = i64::try_from(frames).expect("a count of frames");
    let master = sum.mapv(|total| {
        i32::try_from((total * 2 + count).div_euclid(2 * count)).expect("a mean of 16-bit pixels")
    });
    let mut noises: Vec<f64> = darks
        .windows(2)
        .map(|pair| {
            let difference = &pair[0] - &pair[1];
            rp_guiding::sampled_background(&difference.view())
                .expect("a difference of frames")
                .stddev
                / std::f64::consts::SQRT_2
        })
        .collect();
    noises.sort_by(f64::total_cmp);
    let noise_adu = noises[noises.len() / 2];

    let devices = read(world, "/api/v1/devices").await;
    let (width, height) = (master.dim().1, master.dim().0);
    let record = json!({
        "exposure": humantime::format_duration(exposure).to_string(),
        "made_at": humantime::format_rfc3339_seconds(SystemTime::now()).to_string(),
        "frames": frames,
        "noise_adu": noise_adu,
        "camera": {
            "unique_id": devices["camera"]["unique_id"],
            "width": width,
            "height": height,
            "sensor_type": "monochrome",
            "binning": 1,
            "gain": camera.gain().await.expect("Gain"),
            "offset": camera.offset().await.expect("Offset"),
            "readout_mode": null
        },
        "documents": []
    });
    world.dark = Some((record, master));
}

#[given(expr = "the simulated camera has {int} hot pixels")]
fn hot_pixels(world: &mut GuiderWorld, count: usize) {
    world.sim_config().sim.camera.hot_pixels = count;
}

#[given("the guider is started and has read its camera")]
async fn started_and_read(world: &mut GuiderWorld) {
    world.start_guider().await;
    assert!(
        world.guider.is_some(),
        "the guider did not start: {:?}",
        world.refusal
    );
    world
        .wait_for(
            "/api/v1/devices",
            "the camera's sensor type and UniqueID",
            |_, body| {
                !body["camera"]["sensor_type"].is_null() && !body["camera"]["unique_id"].is_null()
            },
        )
        .await;
}

#[given(expr = "a master dark of {int} ms made from {int} frames of the covered camera")]
async fn master(world: &mut GuiderWorld, exposure_ms: u64, frames: usize) {
    make_master(world, exposure_ms, frames, None).await;
}

#[given(
    expr = "a master dark of {int} ms made from {int} frames of the covered camera at gain {int} and offset {int}"
)]
async fn master_at(
    world: &mut GuiderWorld,
    exposure_ms: u64,
    frames: usize,
    gain: i32,
    offset: i32,
) {
    make_master(world, exposure_ms, frames, Some((gain, offset))).await;
}

#[given(
    expr = "a master dark of {int} ms made from {int} frames of the covered camera, every {int}th pixel of it {int} ADU up"
)]
async fn master_with_defects(
    world: &mut GuiderWorld,
    exposure_ms: u64,
    frames: usize,
    every: usize,
    up: i32,
) {
    make_master(world, exposure_ms, frames, None).await;
    let (_, pixels) = world.dark.as_mut().expect("a master");
    for (index, value) in pixels.iter_mut().enumerate() {
        if index % every == 0 {
            *value += up;
        }
    }
}

#[given(
    expr = "a master dark of {int} ms for a sensor of {int} × {int} pixels, flat but for one hot pixel"
)]
async fn large_master(world: &mut GuiderWorld, exposure_ms: u64, width: usize, height: usize) {
    let devices = read(world, "/api/v1/devices").await;
    let mut pixels = Array2::from_elem((height, width), 500);
    pixels[[height / 2, width / 2]] = 1_500;
    let record = json!({
        "exposure": humantime::format_duration(Duration::from_millis(exposure_ms)).to_string(),
        "made_at": humantime::format_rfc3339_seconds(SystemTime::now()).to_string(),
        "frames": 5,
        "noise_adu": 3.0,
        "camera": {
            "unique_id": devices["camera"]["unique_id"],
            "width": width,
            "height": height,
            "sensor_type": "monochrome",
            "binning": 1,
            "gain": 0,
            "offset": 0,
            "readout_mode": null
        },
        "documents": []
    });
    world.dark = Some((record, pixels));
}

/// Send the scenario's master, its record changed by `edit`, to the path
/// of `exposure`, or of the master's own exposure.
async fn send(world: &mut GuiderWorld, edit: impl FnOnce(&mut Value), exposure: Option<&str>) {
    let (mut record, pixels) = world
        .dark
        .clone()
        .expect("the scenario made no master dark");
    let path = format!(
        "/api/v1/darks/{}",
        exposure.unwrap_or_else(|| record["exposure"].as_str().expect("an exposure"))
    );
    edit(&mut record);
    let mut body = format!(
        "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"record\"\r\n\
         Content-Type: application/json\r\n\r\n{record}\r\n\
         --{BOUNDARY}\r\nContent-Disposition: form-data; name=\"pixels\"; filename=\"pixels\"\r\n\
         Content-Type: application/imagebytes\r\n\r\n"
    )
    .into_bytes();
    body.extend(rp_guiding::imagebytes::encode(&pixels.view()));
    body.extend(format!("\r\n--{BOUNDARY}--\r\n").into_bytes());
    world
        .put_bytes(
            &path,
            &format!("multipart/form-data; boundary={BOUNDARY}"),
            body,
        )
        .await;
    if latest(world).status == 200 {
        world.dark_stored = Some(record);
    }
}

/// The record of the master the guider last stored, as the scenario sent
/// it.
fn record_of(world: &GuiderWorld) -> Value {
    world.dark_stored.clone().unwrap_or(Value::Null)
}

#[given("a client sends the guider the master dark")]
#[when("a client sends the guider the master dark")]
async fn send_master(world: &mut GuiderWorld) {
    send(world, |_| {}, None).await;
}

#[given(
    regex = r#"^a client sends the guider the master dark with its record's "([^"]+)" set to the JSON (.+)$"#
)]
#[when(
    regex = r#"^a client sends the guider the master dark with its record's "([^"]+)" set to the JSON (.+)$"#
)]
async fn send_changed(world: &mut GuiderWorld, pointer: String, value: String) {
    let value = json_value(&value);
    send(world, |record| set_pointer(record, &pointer, value), None).await;
}

#[when(expr = "a client sends the guider the master dark at the path of the exposure {string}")]
async fn send_elsewhere(world: &mut GuiderWorld, exposure: String) {
    send(world, |_| {}, Some(&exposure)).await;
}

#[when("a client asks for the dark library")]
async fn ask_for_library(world: &mut GuiderWorld) {
    world.get_answer("/api/v1/darks").await;
}

#[when(expr = "a client asks for the guider's master dark of {string}")]
async fn ask_for_master(world: &mut GuiderWorld, exposure: String) {
    world.get_answer(&format!("/api/v1/darks/{exposure}")).await;
}

#[when("a client asks the guider to clear the dark library")]
async fn ask_to_clear(world: &mut GuiderWorld) {
    world.post("/api/v1/darks/clear", None).await;
}

#[given(expr = "the state directory's darks holds a file {word} of {string}")]
fn darks_file(world: &mut GuiderWorld, name: String, text: String) {
    let dir = darks_dir(world);
    std::fs::create_dir_all(&dir).expect("create darks/");
    std::fs::write(dir.join(name), text).expect("write the file");
}

#[then(regex = r"^the dark library's frame settings are (.+)$")]
fn frame_settings(world: &mut GuiderWorld, expected: String) {
    let answer = latest(world);
    assert_eq!(answer.status, 200, "the answer: {answer:?}");
    assert_eq!(answer.json()["frame_settings"], json_value(&expected));
}

/// The record `listed` holds, without the number of its defects.
fn without_defects(listed: &Value) -> Value {
    let mut record = listed.clone();
    if let Some(fields) = record.as_object_mut() {
        fields.remove("defects");
        fields.remove("defect_pixels");
    }
    record
}

#[then(
    regex = r#"^the request answers 200 with the state "([a-z_]+)" and the master dark as stored$"#
)]
fn answers_stored(world: &mut GuiderWorld, state: String) {
    let answer = latest(world);
    assert_eq!(answer.status, 200, "the master was refused: {answer:?}");
    let body = answer.json();
    assert_eq!(body["state"], Value::from(state), "the answer: {body}");
    assert_eq!(
        without_defects(&body["dark"]),
        record_of(world),
        "the record as stored"
    );
    assert!(
        body["dark"]["defects"]
            .as_u64()
            .is_some_and(|defects| defects > 0),
        "the master has no defects: {body}"
    );
}

#[then(
    expr = "the guider's master dark of {string} holds each hot pixel of the simulated camera among its defects"
)]
async fn holds_hot_pixels(world: &mut GuiderWorld, exposure: String) {
    let master = read(world, &format!("/api/v1/darks/{exposure}")).await;
    let defects: Vec<Value> = master["defect_pixels"]
        .as_array()
        .expect("defect_pixels")
        .clone();
    assert_eq!(
        master["defects"].as_u64(),
        u64::try_from(defects.len()).ok(),
        "the count of defects: {master}"
    );
    let hot = world.sim().hot_pixels();
    assert!(!hot.is_empty(), "the simulated camera has no hot pixel");
    for (row, col) in hot {
        assert!(
            defects.contains(&json!([col, row])),
            "the hot pixel at x {col}, y {row} is no defect of {defects:?}"
        );
    }
}

#[then(expr = "the dark library lists the master dark of {string} alone")]
async fn lists_alone(world: &mut GuiderWorld, exposure: String) {
    let library = read(world, "/api/v1/darks").await;
    let darks = library["darks"].as_array().expect("darks");
    assert_eq!(darks.len(), 1, "the library: {library}");
    assert_eq!(darks[0]["exposure"], Value::from(exposure));
    assert_eq!(
        without_defects(&darks[0]),
        record_of(world),
        "the library: {library}"
    );
}

#[then("the dark library lists no master dark")]
async fn lists_none(world: &mut GuiderWorld) {
    let library = read(world, "/api/v1/darks").await;
    assert_eq!(library["darks"], json!([]), "the library: {library}");
}

#[then(expr = "the refusal's message names {string}")]
fn refusal_names(world: &mut GuiderWorld, named: String) {
    let body = latest(world).json();
    let message = body["message"].as_str().expect("a message");
    assert!(
        message.contains(&named),
        "the message {message:?} does not name {named:?}"
    );
}

#[then(expr = "the state directory's darks holds a file set aside from {word}")]
fn set_aside(world: &mut GuiderWorld, name: String) {
    let prefix = format!("{name}.unreadable-");
    let found = std::fs::read_dir(darks_dir(world))
        .expect("read darks/")
        .filter_map(Result::ok)
        .any(|entry| entry.file_name().to_string_lossy().starts_with(&prefix));
    assert!(found, "no file in darks/ starts with {prefix}");
    assert!(
        !darks_dir(world).join(name).exists(),
        "the file is still there"
    );
}

#[then("the state directory's darks holds no master dark")]
fn holds_no_master(world: &mut GuiderWorld) {
    let masters: Vec<PathBuf> = std::fs::read_dir(darks_dir(world)).map_or_else(
        |_| Vec::new(),
        |listing| {
            listing
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "dark"))
                .collect()
        },
    );
    assert!(masters.is_empty(), "darks/ holds {masters:?}");
}

#[then(expr = "the guider's stats report the master dark of {string} in use")]
async fn stats_in_use(world: &mut GuiderWorld, exposure: String) {
    let stored = record_of(world);
    let master = read(world, &format!("/api/v1/darks/{exposure}")).await;
    let expected = json!({
        "exposure": exposure,
        "made_at": stored["made_at"],
        "defects": master["defects"],
    });
    world
        .wait_for(
            "/api/v1/guiding/stats",
            "the master dark in use",
            |_, stats| stats["dark"] == expected,
        )
        .await;
}

#[then("the guider's stats report no master dark in use")]
async fn stats_none_in_use(world: &mut GuiderWorld) {
    let stats = read(world, "/api/v1/guiding/stats").await;
    assert_eq!(
        (&stats["state"], &stats["dark"]),
        (&Value::from("looping"), &Value::Null),
        "the stats: {stats}"
    );
}

#[then(expr = "the dark library reports the master dark of {string} in use")]
async fn library_in_use(world: &mut GuiderWorld, exposure: String) {
    let library = read(world, "/api/v1/darks").await;
    assert_eq!(
        library["in_use"],
        Value::from(exposure),
        "the library: {library}"
    );
}

#[then("the dark library reports no master dark in use")]
async fn library_none_in_use(world: &mut GuiderWorld) {
    let library = read(world, "/api/v1/darks").await;
    assert_eq!(library["in_use"], Value::Null, "the library: {library}");
}
