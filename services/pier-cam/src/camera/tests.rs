use std::collections::BTreeMap;

use axum::http::HeaderMap;
use axum::routing::get;
use axum::Router;
use serde_json::{json, Value};

use super::*;
use crate::test_camera::{sensor, Call, ScriptedCamera};

// --- The Alpaca client, against a stub server ---

/// What the stub camera serves, and what it was asked for.
#[derive(Debug)]
struct StubCamera {
    /// Whether the server lists a camera.
    listed: bool,
    sensor_type: i64,
    /// Whether it answers `GainMin` and `GainMax`, or `NOT_IMPLEMENTED`.
    gain_range: bool,
    /// Every member read, and how often.
    reads: BTreeMap<String, u32>,
    /// Every member written.
    writes: Vec<String>,
}

type Stub = Arc<Mutex<StubCamera>>;

/// An Alpaca server listing one camera, answering its members from `stub`.
async fn stub_server(stub: Stub) -> String {
    async fn member(
        axum::extract::State(stub): axum::extract::State<Stub>,
        axum::extract::Path(member): axum::extract::Path<String>,
    ) -> axum::Json<Value> {
        let mut camera = stub.lock().unwrap();
        *camera.reads.entry(member.clone()).or_default() += 1;
        let not_implemented = json!({ "ErrorNumber": 1024, "ErrorMessage": "not implemented" });
        let value = match member.as_str() {
            "connected" => json!(true),
            "cameraxsize" => json!(1920),
            "cameraysize" => json!(1080),
            "maxadu" => json!(65535),
            "sensortype" => json!(camera.sensor_type),
            "exposuremin" => json!(0.000_032),
            "exposuremax" => json!(2000.0),
            "gainmin" | "gainmax" if !camera.gain_range => return axum::Json(not_implemented),
            "gainmin" => json!(0),
            "gainmax" => json!(450),
            "bayeroffsetx" => json!(1),
            "bayeroffsety" => json!(0),
            other => panic!("the stub serves no {other}"),
        };
        axum::Json(json!({ "Value": value, "ErrorNumber": 0, "ErrorMessage": "" }))
    }
    async fn write(
        axum::extract::State(stub): axum::extract::State<Stub>,
        axum::extract::Path(member): axum::extract::Path<String>,
    ) -> axum::Json<Value> {
        stub.lock().unwrap().writes.push(member);
        axum::Json(json!({ "ErrorNumber": 0, "ErrorMessage": "" }))
    }
    async fn configured_devices(
        axum::extract::State(stub): axum::extract::State<Stub>,
    ) -> axum::Json<Value> {
        let listed = if stub.lock().unwrap().listed {
            json!([
                { "DeviceName": "dome", "DeviceType": "Dome", "DeviceNumber": 0, "UniqueID": "dome-1" },
                { "DeviceName": "stub", "DeviceType": "Camera", "DeviceNumber": 0, "UniqueID": "  cam-1\n" },
            ])
        } else {
            json!([])
        };
        axum::Json(json!({ "Value": listed, "ErrorNumber": 0, "ErrorMessage": "" }))
    }
    let router = Router::new()
        .route("/management/v1/configureddevices", get(configured_devices))
        .route("/api/v1/camera/0/{member}", get(member).put(write))
        .with_state(stub);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    format!("http://{addr}")
}

fn stub(sensor_type: i64) -> Stub {
    Arc::new(Mutex::new(StubCamera {
        listed: true,
        sensor_type,
        gain_range: true,
        reads: BTreeMap::new(),
        writes: Vec::new(),
    }))
}

fn camera_config(url: &str, auth: Value) -> CameraConfig {
    serde_json::from_value(json!({ "alpaca_url": url, "device_number": 0, "auth": auth })).unwrap()
}

async fn client_of(stub: &Stub) -> AlpacaCamera {
    let url = stub_server(Arc::clone(stub)).await;
    AlpacaCamera::new(&camera_config(&url, Value::Null), None).unwrap()
}

fn reads(stub: &Stub, member: &str) -> u32 {
    stub.lock().unwrap().reads.get(member).copied().unwrap_or(0)
}

#[tokio::test]
async fn connected_is_read_of_the_camera_the_servers_list_gives() {
    let stub = stub(0);
    let camera = client_of(&stub).await;
    assert!(camera.connected().await.unwrap());
    assert_eq!(camera.identify().await.unwrap(), "cam-1", "stripped");
    assert_eq!(reads(&stub, "connected"), 1);
    camera.sensor().await.unwrap();
    assert!(
        stub.lock().unwrap().writes.is_empty(),
        "nothing is written: {:?}",
        stub.lock().unwrap().writes
    );
}

#[tokio::test]
async fn a_server_that_lists_no_camera_at_the_device_number_is_not_listed() {
    let stub = stub(0);
    stub.lock().unwrap().listed = false;
    let camera = client_of(&stub).await;
    assert!(matches!(
        camera.connected().await,
        Err(CallError::NotListed(0))
    ));
    assert!(matches!(
        camera.identify().await,
        Err(CallError::NotListed(0))
    ));
}

#[tokio::test]
async fn a_server_that_does_not_answer_fails_the_read() {
    let camera =
        AlpacaCamera::new(&camera_config("http://127.0.0.1:1", Value::Null), None).unwrap();
    assert!(matches!(
        camera.connected().await,
        Err(CallError::Failed(_))
    ));
}

#[tokio::test]
async fn the_bayer_offsets_are_not_read_for_a_monochrome_sensor() {
    let stub = stub(0);
    let camera = client_of(&stub).await;
    camera.identify().await.unwrap();
    let sensor = camera.sensor().await.unwrap();
    assert_eq!(sensor.sensor_type, SensorType::Monochrome);
    assert_eq!(sensor.bayer_offset, None);
    assert_eq!(reads(&stub, "bayeroffsetx"), 0);
    assert_eq!(reads(&stub, "bayeroffsety"), 0);
}

#[tokio::test]
async fn the_bayer_offsets_are_read_for_an_rggb_sensor() {
    let stub = stub(2);
    let camera = client_of(&stub).await;
    camera.identify().await.unwrap();
    let sensor = camera.sensor().await.unwrap();
    assert_eq!(
        sensor,
        Sensor {
            width: 1920,
            height: 1080,
            max_adu: 65535,
            sensor_type: SensorType::RGGB,
            bayer_offset: Some((1, 0)),
            exposure_range: (Duration::from_micros(32), Duration::from_secs(2000)),
            gain_range: Some((0, 450)),
        }
    );
}

#[tokio::test]
async fn a_camera_that_implements_no_gain_range_has_none() {
    let stub = stub(0);
    stub.lock().unwrap().gain_range = false;
    let camera = client_of(&stub).await;
    camera.identify().await.unwrap();
    assert_eq!(camera.sensor().await.unwrap().gain_range, None);
}

/// A server that answers each request with the `Authorization` header it
/// was sent.
async fn echo_authorization() -> String {
    let router = Router::new().route(
        "/echo",
        get(|headers: HeaderMap| async move {
            headers
                .get("authorization")
                .and_then(|value| value.to_str().ok())
                .unwrap_or("none")
                .to_owned()
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    format!("http://{addr}")
}

fn credential() -> rp_auth::config::ClientAuthConfig {
    serde_json::from_value(json!({ "username": "observatory", "password": "s3cret" })).unwrap()
}

async fn sent(client: &reqwest::Client, echo: &str) -> String {
    client
        .get(format!("{echo}/echo"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap()
}

#[tokio::test]
async fn the_credential_of_an_https_camera_is_sent() {
    let echo = echo_authorization().await;
    let client = http_client(
        "camera",
        "https://camera.example:11122",
        Some(&credential()),
        None,
    )
    .unwrap();
    assert_eq!(
        sent(&client, &echo).await,
        format!("Basic {}", BASE64.encode("observatory:s3cret"))
    );
}

#[tokio::test]
async fn the_credential_of_an_http_camera_is_never_sent() {
    let echo = echo_authorization().await;
    let client = http_client("camera", &echo, Some(&credential()), None).unwrap();
    assert_eq!(sent(&client, &echo).await, "none");
}

#[test]
fn the_credential_stays_out_of_the_clients_debug() {
    let client = http_client(
        "camera",
        "https://camera.example:11122",
        Some(&credential()),
        None,
    )
    .unwrap();
    let debug = format!("{client:?}");
    assert!(
        !debug.contains(&BASE64.encode("observatory:s3cret")),
        "{debug}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_call_with_no_answer_fails_at_the_deadline() {
    let never = std::future::pending::<std::result::Result<(), String>>();
    assert!(matches!(call(never).await, Err(CallError::Deadline)));
}

// --- What pier-cam renders ---

fn with_type(sensor_type: SensorType, bayer_offset: Option<(u8, u8)>) -> Sensor {
    Sensor {
        sensor_type,
        bayer_offset,
        ..sensor()
    }
}

#[test]
fn monochrome_and_the_four_rggb_orderings_are_rendered() {
    assert_eq!(
        with_type(SensorType::Monochrome, None).rendering(),
        Ok(Rendering::Monochrome)
    );
    for (x, y) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
        assert_eq!(
            with_type(SensorType::RGGB, Some((x, y))).rendering(),
            Ok(Rendering::Rggb { x, y })
        );
    }
}

#[test]
fn other_sensors_are_not_rendered() {
    for sensor_type in [
        SensorType::Color,
        SensorType::CMYG,
        SensorType::CMYG2,
        SensorType::LRGB,
    ] {
        assert!(with_type(sensor_type, None).rendering().is_err());
    }
    assert!(with_type(SensorType::RGGB, Some((2, 0)))
        .rendering()
        .is_err());
    assert!(with_type(SensorType::RGGB, None).rendering().is_err());
}

// --- The poll, against a scripted camera ---

fn monitor() -> (
    Arc<ScriptedCamera>,
    CameraMonitor<ScriptedCamera>,
    watch::Receiver<CameraView>,
    Board,
) {
    let camera = Arc::new(ScriptedCamera::new());
    let board = Board::new();
    let (monitor, view) = CameraMonitor::new(Arc::clone(&camera), board.clone());
    (camera, monitor, view, board)
}

#[tokio::test]
async fn the_first_read_that_finds_the_camera_connected_reads_its_unique_id_and_sensor() {
    let (camera, monitor, view, board) = monitor();
    monitor.poll().await;
    let read = view.borrow().clone();
    assert!(read.connected);
    assert_eq!(read.unique_id.as_deref(), Some("cam-1"));
    assert_eq!(read.ready(), Some(sensor()));
    assert_eq!(camera.count(Call::Identify), 1);
    assert_eq!(camera.count(Call::Sensor), 1);
    let status = board.snapshot();
    assert!(status.camera_connected);
    assert_eq!(status.unique_id.as_deref(), Some("cam-1"));
}

#[tokio::test]
async fn the_static_properties_are_read_once_while_the_camera_stays_connected() {
    let (camera, monitor, _view, _board) = monitor();
    for _ in 0..3 {
        monitor.poll().await;
    }
    assert_eq!(camera.count(Call::Connected), 3);
    assert_eq!(camera.count(Call::Identify), 1);
    assert_eq!(camera.count(Call::Sensor), 1);
}

#[tokio::test]
async fn a_camera_that_comes_back_is_read_again() {
    let (camera, monitor, view, _board) = monitor();
    monitor.poll().await;
    camera.with(|script| script.connected = Some(false));
    monitor.poll().await;
    assert!(!view.borrow().connected);
    assert_eq!(view.borrow().ready(), None);

    camera.with(|script| {
        script.connected = Some(true);
        script.unique_id = "cam-2".to_owned();
    });
    monitor.poll().await;
    assert_eq!(camera.count(Call::Sensor), 2);
    assert_eq!(view.borrow().unique_id.as_deref(), Some("cam-2"));
    assert!(view.borrow().ready().is_some());
}

#[tokio::test]
async fn a_camera_that_does_not_answer_reads_not_connected_and_keeps_its_unique_id() {
    let (camera, monitor, view, _board) = monitor();
    monitor.poll().await;
    camera.with(|script| script.connected = None);
    monitor.poll().await;
    assert!(!view.borrow().connected);
    assert_eq!(view.borrow().unique_id.as_deref(), Some("cam-1"));
}

#[tokio::test]
async fn a_camera_its_server_stops_listing_loses_its_unique_id() {
    let (camera, monitor, view, _board) = monitor();
    monitor.poll().await;
    camera.with(|script| script.listed = false);
    monitor.poll().await;
    assert!(!view.borrow().connected);
    assert_eq!(view.borrow().unique_id, None);
}

#[tokio::test]
async fn a_static_read_that_fails_is_tried_again_at_the_next_poll() {
    let (camera, monitor, view, _board) = monitor();
    camera.with(|script| script.sensor_failures = 1);
    monitor.poll().await;
    assert!(view.borrow().connected);
    assert_eq!(view.borrow().ready(), None);
    monitor.poll().await;
    assert_eq!(view.borrow().ready(), Some(sensor()));
}

#[tokio::test]
async fn a_sensor_pier_cam_does_not_render_leaves_the_camera_not_ready() {
    let (camera, monitor, view, _board) = monitor();
    camera.with(|script| script.sensor.sensor_type = SensorType::CMYG);
    monitor.poll().await;
    monitor.poll().await;
    assert!(view.borrow().connected);
    assert_eq!(view.borrow().ready(), None);
    assert_eq!(camera.count(Call::Sensor), 1, "read once while it stays");
}

#[tokio::test]
async fn a_camera_the_loop_lost_is_read_afresh_when_the_poll_finds_it() {
    let (camera, monitor, view, board) = monitor();
    monitor.poll().await;
    monitor.lost();
    assert_eq!(view.borrow().ready(), None);
    assert!(!board.snapshot().camera_connected);
    monitor.poll().await;
    assert_eq!(camera.count(Call::Sensor), 2);
    assert!(view.borrow().ready().is_some());
}

#[tokio::test]
async fn the_poll_only_reads() {
    let (camera, monitor, _view, _board) = monitor();
    for _ in 0..3 {
        monitor.poll().await;
    }
    let writes: Vec<Call> = camera
        .calls()
        .into_iter()
        .map(|(_, call)| call)
        .filter(|call| {
            matches!(
                call,
                Call::SetGain(_) | Call::Start(_) | Call::Abort | Call::ImageArray
            )
        })
        .collect();
    assert!(writes.is_empty(), "{writes:?}");
}
