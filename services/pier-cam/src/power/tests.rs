use std::collections::BTreeMap;

use axum::extract::{Path as UrlPath, State};
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use jiff::Timestamp;
use serde_json::{json, Value};

use super::*;
use crate::config::Config;
use crate::test_camera::{Call, ScriptedCamera};
use crate::time::test_clock::TokioClock;

// --- The keeper, against a scripted output, service and camera ---

/// What was done, in order, across the output, the service and the camera.
type Journal = Arc<Mutex<Vec<String>>>;

/// A scripted output.
#[derive(Debug, Clone)]
struct ScriptedOutput {
    on: Arc<Mutex<bool>>,
    /// The failure every call answers, when set.
    fails: Arc<Mutex<Option<OutputError>>>,
    journal: Journal,
}

impl PowerOutput for ScriptedOutput {
    async fn read(&self) -> std::result::Result<bool, OutputError> {
        match self.fails.lock().unwrap().clone() {
            Some(error) => Err(error),
            None => Ok(*self.on.lock().unwrap()),
        }
    }

    async fn switch(&self, on: bool) -> std::result::Result<(), OutputError> {
        if let Some(error) = self.fails.lock().unwrap().clone() {
            return Err(error);
        }
        *self.on.lock().unwrap() = on;
        self.journal
            .lock()
            .unwrap()
            .push(format!("output {}", if on { "on" } else { "off" }));
        Ok(())
    }
}

/// A scripted driver service, whose restart lets the camera connect again.
#[derive(Debug, Clone)]
struct ScriptedService {
    outcome: Arc<Mutex<RestartOutcome>>,
    asked: Arc<Mutex<Vec<Instant>>>,
    camera: Arc<ScriptedCamera>,
    /// Whether the new process serves the camera.
    mends: Arc<Mutex<bool>>,
    journal: Journal,
}

impl DriverService for ScriptedService {
    async fn restart(&self) -> RestartOutcome {
        self.asked.lock().unwrap().push(Instant::now());
        self.journal.lock().unwrap().push("restart".to_owned());
        let outcome = self.outcome.lock().unwrap().clone();
        if outcome == RestartOutcome::Restarted {
            let mends = *self.mends.lock().unwrap();
            self.camera.with(|script| {
                script.connected = Some(false);
                script.connects = mends;
            });
        }
        outcome
    }
}

fn utc(text: &str) -> Timestamp {
    text.parse().unwrap()
}

/// Dusk at 18:00 and dawn at 06:00, UTC.
fn tonight() -> NightWindow {
    NightWindow {
        night: "2026-12-15".parse().unwrap(),
        dusk: utc("2026-12-15T18:00:00Z"),
        dawn: utc("2026-12-16T06:00:00Z"),
    }
}

const MIDNIGHT: &str = "2026-12-16T00:00:00Z";
const NOON: &str = "2026-12-15T12:00:00Z";

struct Rig {
    camera: Arc<ScriptedCamera>,
    output: ScriptedOutput,
    service: ScriptedService,
    board: Board,
    recording: watch::Sender<bool>,
    window: watch::Sender<Option<NightWindow>>,
    journal: Journal,
    stop: CancellationToken,
    t0: Instant,
    task: tokio::task::JoinHandle<()>,
}

/// How a rig starts.
struct Start {
    now: &'static str,
    window: Option<NightWindow>,
    output_on: bool,
    camera_connected: bool,
    powered: bool,
}

impl Default for Start {
    fn default() -> Self {
        Self {
            now: MIDNIGHT,
            window: Some(tonight()),
            output_on: false,
            camera_connected: false,
            powered: true,
        }
    }
}

fn start(start: Start) -> Rig {
    let journal = Journal::default();
    let camera = Arc::new(ScriptedCamera::new());
    camera.with(|script| {
        script.connected = Some(start.camera_connected);
        // Off when its service started: a placeholder, until a restart.
        script.connects = start.output_on;
        script.journal = Some(Arc::clone(&journal));
    });
    let output = ScriptedOutput {
        on: Arc::new(Mutex::new(start.output_on)),
        fails: Arc::default(),
        journal: Arc::clone(&journal),
    };
    let service = ScriptedService {
        outcome: Arc::new(Mutex::new(RestartOutcome::Restarted)),
        asked: Arc::default(),
        camera: Arc::clone(&camera),
        mends: Arc::new(Mutex::new(true)),
        journal: Arc::clone(&journal),
    };
    let board = Board::new();
    let (monitor, _view) = CameraMonitor::new(Arc::clone(&camera), board.clone());
    let (window, night) = watch::channel(start.window);
    let (recording, in_use) = watch::channel(false);
    let stop = CancellationToken::new();
    let keeper = Keeper::new(KeeperParts {
        camera: Arc::clone(&camera),
        monitor: Arc::new(monitor),
        power: start.powered.then(|| Power {
            output: output.clone(),
            name: "Pier Camera".to_owned(),
            service: service.clone(),
            settle: Duration::from_secs(30),
        }),
        night,
        recording: in_use,
        clock: TokioClock::at(utc(start.now)),
        board: board.clone(),
        poll: Duration::from_secs(5),
    });
    let task = tokio::spawn(keeper.run(stop.clone()));
    Rig {
        camera,
        output,
        service,
        board,
        recording,
        window,
        journal,
        stop,
        t0: Instant::now(),
        task,
    }
}

impl Rig {
    fn journal(&self) -> Vec<String> {
        self.journal.lock().unwrap().clone()
    }

    /// When each restart was asked for, in seconds from the start.
    fn restarts(&self) -> Vec<u64> {
        let asked = self.service.asked.lock().unwrap();
        asked.iter().map(|at| (*at - self.t0).as_secs()).collect()
    }

    fn output_on(&self) -> bool {
        *self.output.on.lock().unwrap()
    }
}

async fn wait(seconds: u64) {
    tokio::time::sleep(Duration::from_secs(seconds)).await;
}

#[tokio::test(start_paused = true)]
async fn a_start_by_night_switches_on_settles_restarts_the_service_and_connects() {
    let rig = start(Start::default());
    wait(29).await;
    assert_eq!(rig.journal(), ["output on"], "the camera settles first");
    wait(6).await;
    assert_eq!(rig.journal(), ["output on", "restart", "connect"]);
    assert_eq!(rig.restarts(), [30]);
    let status = rig.board.snapshot();
    assert!(status.camera_connected);
    assert_eq!(status.power, Some(true));
}

#[tokio::test(start_paused = true)]
async fn an_output_that_reads_on_with_its_camera_connected_is_left_alone() {
    let rig = start(Start {
        output_on: true,
        camera_connected: true,
        ..Start::default()
    });
    wait(3600).await;
    assert_eq!(rig.journal(), Vec::<String>::new());
}

#[tokio::test(start_paused = true)]
async fn a_camera_that_reads_not_connected_by_night_is_connected_without_a_restart() {
    let rig = start(Start {
        output_on: true,
        ..Start::default()
    });
    wait(1).await;
    assert_eq!(rig.journal(), ["connect"]);
    rig.camera.with(|script| script.connected = Some(false));
    wait(5).await;
    assert_eq!(rig.journal(), ["connect", "connect"]);
}

#[tokio::test(start_paused = true)]
async fn a_connect_that_fails_with_the_output_on_restarts_the_service_every_10_minutes_at_most() {
    let rig = start(Start {
        output_on: true,
        ..Start::default()
    });
    rig.camera.with(|script| script.connects = false);
    *rig.service.mends.lock().unwrap() = false;
    wait(1300).await;
    let restarts = rig.restarts();
    assert_eq!(restarts.len(), 3, "{restarts:?}");
    assert_eq!(restarts[0], 0);
    for pair in restarts.windows(2) {
        assert!((600..=606).contains(&(pair[1] - pair[0])), "{restarts:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn the_restart_after_a_switch_on_counts_toward_the_10_minutes() {
    let rig = start(Start::default());
    *rig.service.mends.lock().unwrap() = false;
    wait(600).await;
    assert_eq!(rig.restarts(), [30]);
}

#[tokio::test(start_paused = true)]
async fn a_service_that_does_not_answer_is_asked_again_at_the_next_failed_connect() {
    let rig = start(Start {
        output_on: true,
        ..Start::default()
    });
    rig.camera.with(|script| script.connects = false);
    *rig.service.outcome.lock().unwrap() = RestartOutcome::NoAnswer("refused".to_owned());
    wait(6).await;
    assert_eq!(rig.restarts(), [0, 5]);
}

#[tokio::test(start_paused = true)]
async fn a_service_that_takes_no_restart_has_its_camera_connected_as_it_is() {
    let rig = start(Start::default());
    rig.camera.with(|script| script.connects = true);
    *rig.service.outcome.lock().unwrap() = RestartOutcome::Unsupported;
    wait(31).await;
    assert_eq!(rig.journal(), ["output on", "restart", "connect"]);
    assert!(rig.board.snapshot().camera_connected);
}

#[tokio::test(start_paused = true)]
async fn an_output_found_off_in_the_night_is_switched_on_again() {
    let rig = start(Start {
        output_on: true,
        camera_connected: true,
        ..Start::default()
    });
    wait(1).await;
    // The driver still answers for the session it held.
    *rig.output.on.lock().unwrap() = false;
    wait(40).await;
    assert_eq!(rig.journal(), ["output on", "restart", "connect"]);
}

#[tokio::test(start_paused = true)]
async fn a_start_by_day_disconnects_the_camera_and_switches_its_output_off() {
    let rig = start(Start {
        now: NOON,
        output_on: true,
        camera_connected: true,
        ..Start::default()
    });
    wait(1).await;
    assert_eq!(rig.journal(), ["disconnect", "output off"]);
    let status = rig.board.snapshot();
    assert_eq!(status.power, Some(false));
    assert!(!status.camera_connected);
}

#[tokio::test(start_paused = true)]
async fn an_output_switched_on_by_day_is_reported_and_left_on() {
    let rig = start(Start {
        now: NOON,
        ..Start::default()
    });
    wait(1).await;
    *rig.output.on.lock().unwrap() = true;
    wait(3600).await;
    assert!(rig.output_on());
    assert_eq!(rig.journal(), Vec::<String>::new());
    assert_eq!(rig.board.snapshot().power, Some(true));
}

#[tokio::test(start_paused = true)]
async fn dusk_brings_the_camera_up_and_dawn_takes_it_down() {
    let rig = start(Start {
        now: NOON,
        ..Start::default()
    });
    wait(6 * 3600 - 1).await;
    assert_eq!(rig.journal(), Vec::<String>::new(), "a second before dusk");
    wait(41).await;
    assert_eq!(rig.journal(), ["output on", "restart", "connect"]);
    wait(12 * 3600).await;
    assert_eq!(
        rig.journal(),
        [
            "output on",
            "restart",
            "connect",
            "disconnect",
            "output off"
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn at_dawn_the_camera_is_taken_down_only_once_the_capture_loop_is_done_with_it() {
    let rig = start(Start {
        now: "2026-12-16T05:59:00Z",
        output_on: true,
        camera_connected: true,
        ..Start::default()
    });
    rig.recording.send_replace(true);
    wait(70).await;
    assert_eq!(rig.journal(), Vec::<String>::new());
    rig.recording.send_replace(false);
    wait(1).await;
    assert_eq!(rig.journal(), ["disconnect", "output off"]);
}

#[tokio::test(start_paused = true)]
async fn a_close_that_hangs_does_not_hold_the_output_up() {
    let rig = start(Start {
        now: NOON,
        output_on: true,
        camera_connected: true,
        ..Start::default()
    });
    rig.camera.with(|script| script.hangs = true);
    wait(11).await;
    assert!(!rig.output_on());
}

#[tokio::test(start_paused = true)]
async fn by_day_an_output_that_does_not_read_is_tried_until_it_is_off_and_the_camera_disconnected_once(
) {
    let rig = start(Start {
        now: NOON,
        output_on: true,
        camera_connected: true,
        ..Start::default()
    });
    *rig.output.fails.lock().unwrap() = Some(OutputError::Twice);
    wait(60).await;
    assert!(rig.output_on());
    assert_eq!(rig.board.snapshot().power, None);
    *rig.output.fails.lock().unwrap() = None;
    wait(6).await;
    assert_eq!(rig.journal(), ["disconnect", "output off"]);
}

#[tokio::test(start_paused = true)]
async fn an_output_that_does_not_read_does_not_keep_the_camera_from_connecting() {
    let rig = start(Start {
        output_on: true,
        ..Start::default()
    });
    *rig.output.fails.lock().unwrap() = Some(OutputError::ReadOnly);
    wait(1).await;
    assert_eq!(rig.journal(), ["connect"]);
    assert!(rig.board.snapshot().camera_connected);
}

#[tokio::test(start_paused = true)]
async fn with_no_night_in_reach_the_camera_is_kept_down_as_by_day() {
    let rig = start(Start {
        window: None,
        output_on: true,
        camera_connected: true,
        ..Start::default()
    });
    wait(1).await;
    assert_eq!(rig.journal(), ["disconnect", "output off"]);
    assert!(rig.window.borrow().is_none());
}

#[tokio::test(start_paused = true)]
async fn without_a_power_block_the_camera_is_only_connected_and_disconnected() {
    let rig = start(Start {
        now: "2026-12-16T05:59:00Z",
        powered: false,
        ..Start::default()
    });
    // A camera that does not connect has no service restarted for it.
    wait(20).await;
    assert_eq!(rig.restarts(), Vec::<u64>::new());
    rig.camera.with(|script| script.connects = true);
    wait(60).await;
    let journal = rig.journal();
    assert_eq!(journal.last().unwrap(), "disconnect", "{journal:?}");
    assert!(
        journal.iter().all(|step| step.ends_with("connect")),
        "{journal:?}"
    );
    assert_eq!(rig.board.snapshot().power, None);
}

#[tokio::test(start_paused = true)]
async fn a_stop_by_night_leaves_the_output_and_the_connection_as_they_are() {
    let rig = start(Start {
        output_on: true,
        camera_connected: true,
        ..Start::default()
    });
    wait(1).await;
    rig.stop.cancel();
    rig.task.await.unwrap();
    assert_eq!(rig.journal.lock().unwrap().len(), 0);
    assert!(*rig.output.on.lock().unwrap());
    assert_eq!(rig.camera.count(Call::SetConnected(false)), 0);
}

#[test]
fn a_failure_is_logged_once_for_each_run_of_its_kind() {
    let camera = Arc::new(ScriptedCamera::new());
    let (monitor, _view) = CameraMonitor::new(Arc::clone(&camera), Board::new());
    let (_window, night) = watch::channel(None);
    let (_recording, in_use) = watch::channel(false);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let _guard = runtime.enter();
    let mut keeper: Keeper<_, ScriptedOutput, ScriptedService, _> = Keeper::new(KeeperParts {
        camera,
        monitor: Arc::new(monitor),
        power: None,
        night,
        recording: in_use,
        clock: TokioClock::at(utc(NOON)),
        board: Board::new(),
        poll: Duration::from_secs(5),
    });
    keeper.output_failed(&OutputError::Twice);
    let logged = keeper.logged;
    assert_eq!(logged, Some(std::mem::discriminant(&OutputError::Twice)));
    keeper.output_failed(&OutputError::ReadOnly);
    assert_ne!(keeper.logged, logged, "another kind is logged afresh");
}

// --- The Alpaca client, against a stub power box ---

/// A stub power box: its switches' names, states and what was written.
#[derive(Debug, Default)]
struct StubBox {
    connected: bool,
    names: Vec<String>,
    on: BTreeMap<usize, bool>,
    read_only: bool,
    writes: Vec<(String, BTreeMap<String, String>)>,
    name_reads: u32,
}

type Stub = Arc<Mutex<StubBox>>;

async fn stub_box(names: &[&str]) -> (Stub, AlpacaOutput) {
    async fn read(
        State(stub): State<Stub>,
        UrlPath(member): UrlPath<String>,
        axum::extract::Query(query): axum::extract::Query<BTreeMap<String, String>>,
    ) -> Json<Value> {
        let mut stub = stub.lock().unwrap();
        let id = query
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case("id"))
            .and_then(|(_, id)| id.parse::<usize>().ok());
        let value = match member.as_str() {
            "connected" => json!(stub.connected),
            "maxswitch" => json!(stub.names.len()),
            "getswitchname" => {
                stub.name_reads += 1;
                json!(stub.names[id.unwrap()])
            }
            "canwrite" => json!(!stub.read_only),
            "getswitch" => json!(stub.on.get(&id.unwrap()).copied().unwrap_or(false)),
            other => panic!("the stub serves no {other}"),
        };
        Json(json!({ "Value": value, "ErrorNumber": 0, "ErrorMessage": "" }))
    }
    async fn write(
        State(stub): State<Stub>,
        UrlPath(member): UrlPath<String>,
        Form(form): Form<BTreeMap<String, String>>,
    ) -> Json<Value> {
        let mut stub = stub.lock().unwrap();
        match member.as_str() {
            "connected" => stub.connected = form["Connected"].eq_ignore_ascii_case("true"),
            "setswitch" => {
                let on = form["State"].eq_ignore_ascii_case("true");
                stub.on.insert(form["Id"].parse().unwrap(), on);
            }
            other => panic!("the stub takes no {other}"),
        }
        stub.writes.push((member, form));
        Json(json!({ "ErrorNumber": 0, "ErrorMessage": "" }))
    }
    let stub = Stub::default();
    stub.lock().unwrap().names = names.iter().map(|name| (*name).to_owned()).collect();
    let devices = json!({ "Value": [
        { "DeviceName": "box", "DeviceType": "Switch", "DeviceNumber": 0, "UniqueID": "box-1" },
    ], "ErrorNumber": 0, "ErrorMessage": "" });
    let router = Router::new()
        .route(
            "/management/v1/configureddevices",
            get(move || async move { Json(devices) }),
        )
        .route("/api/v1/switch/0/{member}", get(read).put(write))
        .with_state(Arc::clone(&stub));
    let config = config_of(&serve(router).await, 0);
    let output = AlpacaOutput::new(config.power.output().unwrap(), None).unwrap();
    (stub, output)
}

async fn serve(router: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    format!("http://{addr}")
}

fn config_of(url: &str, device_number: u32) -> Config {
    serde_json::from_value(json!({
        "site": { "latitude_degrees": 0.0, "longitude_degrees": 0.0 },
        "camera": { "alpaca_url": url },
        "power": { "alpaca_url": url, "device_number": device_number, "output": "Pier Camera" },
    }))
    .unwrap()
}

#[tokio::test]
async fn the_output_is_found_by_its_name_and_no_other_is_written() {
    let (stub, output) = stub_box(&["Mount", "Pier Camera", "USB Hub"]).await;
    assert!(!output.read().await.unwrap());
    output.switch(true).await.unwrap();
    assert!(output.read().await.unwrap());
    let stub = stub.lock().unwrap();
    assert_eq!(stub.on, BTreeMap::from([(1, true)]));
    let written: Vec<&str> = stub
        .writes
        .iter()
        .map(|(member, _)| member.as_str())
        .collect();
    assert_eq!(written, ["connected", "setswitch"], "connected once");
}

#[tokio::test]
async fn an_output_whose_name_moves_is_found_again_and_its_old_index_is_not_written() {
    let (stub, output) = stub_box(&["Pier Camera", "Mount"]).await;
    output.read().await.unwrap();
    stub.lock().unwrap().names = vec!["Mount".to_owned(), "Pier Camera".to_owned()];
    output.switch(true).await.unwrap();
    assert_eq!(stub.lock().unwrap().on, BTreeMap::from([(1, true)]));
}

#[tokio::test]
async fn an_output_once_found_has_only_its_own_name_read_again() {
    let (stub, output) = stub_box(&["a", "b", "c", "Pier Camera"]).await;
    output.read().await.unwrap();
    output.read().await.unwrap();
    assert_eq!(stub.lock().unwrap().name_reads, 5);
}

#[tokio::test]
async fn an_output_the_box_does_not_report_is_missing_and_its_names_are_listed() {
    let (stub, output) = stub_box(&["Mount", "pier camera"]).await;
    let error = output.switch(true).await.unwrap_err();
    assert!(matches!(error, OutputError::Missing(_)), "{error}");
    assert!(error.to_string().contains("Mount, pier camera"), "{error}");
    assert!(stub.lock().unwrap().on.is_empty());
}

#[tokio::test]
async fn an_output_name_reported_twice_is_never_switched() {
    let (stub, output) = stub_box(&["Pier Camera", "Pier Camera"]).await;
    let error = output.switch(false).await.unwrap_err();
    assert!(matches!(error, OutputError::Twice), "{error}");
    assert!(stub.lock().unwrap().on.is_empty());
}

#[tokio::test]
async fn a_read_only_output_is_refused() {
    let (stub, output) = stub_box(&["Pier Camera"]).await;
    stub.lock().unwrap().read_only = true;
    let error = output.read().await.unwrap_err();
    assert!(matches!(error, OutputError::ReadOnly), "{error}");
}

#[tokio::test]
async fn a_box_that_does_not_answer_or_lists_no_switch_fails_the_read() {
    let config = config_of("http://127.0.0.1:1", 0);
    let output = AlpacaOutput::new(config.power.output().unwrap(), None).unwrap();
    let error = output.read().await.unwrap_err();
    assert!(
        matches!(error, OutputError::Call(CallError::Failed(_))),
        "{error}"
    );
    let router = Router::new().route(
        "/management/v1/configureddevices",
        get(|| async { Json(json!({ "Value": [], "ErrorNumber": 0, "ErrorMessage": "" })) }),
    );
    let config = config_of(&serve(router).await, 0);
    let output = AlpacaOutput::new(config.power.output().unwrap(), None).unwrap();
    let error = output.read().await.unwrap_err();
    assert!(
        matches!(error, OutputError::Call(CallError::NotListed(0))),
        "{error}"
    );
}

// --- The driver service's restart ---

#[tokio::test]
async fn a_service_restarts_at_the_cameras_address_and_its_new_process_is_waited_for() {
    let asked = Arc::new(Mutex::new(false));
    let restarted = Arc::clone(&asked);
    let router = Router::new()
        .route(
            "/service/v1/restart",
            post(move || async move {
                *restarted.lock().unwrap() = true;
                Json(json!({ "instance": "old" }))
            }),
        )
        .route(
            "/service/v1/instance",
            get(move || async move {
                let new = *asked.lock().unwrap();
                Json(json!({ "instance": if new { "new" } else { "old" } }))
            }),
        );
    let url = serve(router).await;
    let service = HttpService::new(&url, reqwest::Client::new()).unwrap();
    assert_eq!(service.restart().await, RestartOutcome::Restarted);
}

#[tokio::test]
async fn a_service_without_the_route_one_that_refuses_and_one_that_is_gone_are_told_apart() {
    let outcome = |url: String| async move {
        HttpService::new(&url, reqwest::Client::new())
            .unwrap()
            .restart()
            .await
    };
    assert_eq!(
        outcome(serve(Router::new()).await).await,
        RestartOutcome::Unsupported
    );
    let refusing = Router::new().route(
        "/service/v1/restart",
        post(|| async { axum::http::StatusCode::UNAUTHORIZED }),
    );
    assert!(matches!(
        outcome(serve(refusing).await).await,
        RestartOutcome::Refused(_)
    ));
    assert!(matches!(
        outcome("http://127.0.0.1:1".to_owned()).await,
        RestartOutcome::NoAnswer(_)
    ));
}
