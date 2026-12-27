//! The capture loop against a scripted camera, on paused time.

use std::sync::Mutex;

use serde_json::json;
use tokio::task::JoinHandle;

use super::*;
use crate::saved::WhiteBalance;
use crate::test_camera::{Call, Exposure, ScriptedCamera};
use crate::time::test_clock::TokioClock;

const NOW: &str = "2026-12-16T02:00:00Z";

fn utc(text: &str) -> Timestamp {
    text.parse().unwrap()
}

/// The night that holds [`NOW`].
fn tonight() -> NightWindow {
    NightWindow {
        night: "2026-12-15".parse().unwrap(),
        dusk: utc("2026-12-15T18:00:00Z"),
        dawn: utc("2026-12-16T06:00:00Z"),
    }
}

fn capture(fields: serde_json::Value) -> CaptureConfig {
    serde_json::from_value(fields).unwrap()
}

/// A frame a sink was handed, with the averages it was handed.
type Handed = (Frame, Option<WhiteBalance>);

/// A sink that keeps every frame it is handed with the averages it was
/// handed, and says it wrote each under its name, the averages' red the
/// frames it has had.
#[derive(Debug, Clone, Default)]
struct Collect(Arc<Mutex<Vec<Handed>>>);

impl Collect {
    fn frames(&self) -> Vec<Frame> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .map(|(frame, _)| frame.clone())
            .collect()
    }

    fn balances(&self) -> Vec<Option<WhiteBalance>> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .map(|(_, balance)| *balance)
            .collect()
    }
}

impl FrameSink for Collect {
    async fn frame(&mut self, frame: Frame, balance: Option<WhiteBalance>) -> Kept {
        let mut frames = self.0.lock().unwrap();
        let file = crate::frames::file_name(frame.time);
        let night = frame.night;
        frames.push((frame, balance));
        Kept {
            file: Some(file),
            balance: Some(WhiteBalance {
                night,
                red: frames.len() as f64,
                blue: 1.0,
            }),
        }
    }
}

/// The loop and the camera's poll, running.
struct Rig {
    camera: Arc<ScriptedCamera>,
    board: Board,
    frames: Collect,
    /// The nights the loop hands over for their video.
    ended: mpsc::UnboundedReceiver<Date>,
    /// Publishes the night clock's window.
    night: watch::Sender<Option<NightWindow>>,
    stop: CancellationToken,
    dir: tempfile::TempDir,
    /// When the loop started.
    t0: Instant,
    recorder: JoinHandle<()>,
    poll: JoinHandle<()>,
}

struct Start {
    camera: ScriptedCamera,
    window: NightWindow,
    capture: CaptureConfig,
    saved: Saved,
    dir: tempfile::TempDir,
}

impl Default for Start {
    fn default() -> Self {
        Self {
            camera: ScriptedCamera::new(),
            window: tonight(),
            capture: capture(json!({})),
            saved: Saved::default(),
            dir: tempfile::tempdir().unwrap(),
        }
    }
}

fn start(start: Start) -> Rig {
    let Start {
        camera,
        window,
        capture,
        saved,
        dir,
    } = start;
    let camera = Arc::new(camera);
    let board = Board::new();
    board.update(|status| status.window = Some(window));
    let (monitor, view) = CameraMonitor::new(Arc::clone(&camera), board.clone());
    let monitor = Arc::new(monitor);
    let (publish, night) = watch::channel(Some(window));
    let (handed, ended) = mpsc::unbounded_channel();
    let frames = Collect::default();
    let stop = CancellationToken::new();
    let recorder = Recorder::new(Parts {
        camera: Arc::clone(&camera),
        monitor: Arc::clone(&monitor),
        view,
        night,
        board: board.clone(),
        sink: frames.clone(),
        clock: TokioClock::at(utc(NOW)),
        capture,
        data_dir: dir.path().to_path_buf(),
        saved,
        ended: handed,
        recording: watch::channel(false).0,
    });
    let poll_stop = stop.clone();
    let poll = tokio::spawn(async move {
        while !poll_stop.is_cancelled() {
            monitor.poll().await;
            tokio::select! {
                () = poll_stop.cancelled() => {}
                () = tokio::time::sleep(Duration::from_secs(5)) => {}
            }
        }
    });
    let recorder = tokio::spawn(recorder.run(stop.clone()));
    Rig {
        camera,
        board,
        frames,
        ended,
        night: publish,
        stop,
        dir,
        t0: Instant::now(),
        recorder,
        poll,
    }
}

impl Rig {
    /// Stop the loop and the poll, and wait for both to end.
    async fn stop(&mut self) {
        self.stop.cancel();
        (&mut self.recorder).await.unwrap();
        (&mut self.poll).await.unwrap();
    }

    /// When each exposure started, from the loop's start.
    fn starts(&self) -> Vec<Duration> {
        self.camera
            .starts()
            .into_iter()
            .map(|(at, _)| at - self.t0)
            .collect()
    }

    /// The next night handed over, within a day of the loop's time.
    async fn next_handed(&mut self) -> Date {
        tokio::time::timeout(Duration::from_hours(24), self.ended.recv())
            .await
            .expect("a night is handed over within a day")
            .expect("the loop holds its sender")
    }

    /// The nights handed over so far.
    fn handed(&mut self) -> Vec<Date> {
        std::iter::from_fn(|| self.ended.try_recv().ok()).collect()
    }

    /// When each abort was sent, from the loop's start.
    fn aborts(&self) -> Vec<Duration> {
        self.camera
            .sent(|call| call == Call::Abort)
            .into_iter()
            .map(|at| at - self.t0)
            .collect()
    }
}

async fn wait(seconds: u64) {
    tokio::time::sleep(Duration::from_secs(seconds)).await;
}

#[tokio::test(start_paused = true)]
async fn frames_start_every_interval_from_the_nights_first_frame() {
    let mut rig = start(Start::default());
    wait(185).await;
    rig.stop().await;
    assert_eq!(
        rig.starts(),
        [0, 60, 120, 180].map(Duration::from_secs),
        "the first at once, then one every interval"
    );
    assert_eq!(rig.frames.frames().len(), 4);
}

#[tokio::test(start_paused = true)]
async fn an_overrun_is_followed_at_once_and_never_by_a_burst() {
    let camera = ScriptedCamera::new();
    camera.with(|script| {
        script.exposures = [
            Exposure::ReadyAfter(Duration::from_secs(100)),
            Exposure::Ready,
        ]
        .into();
    });
    let mut rig = start(Start {
        camera,
        ..Start::default()
    });
    wait(230).await;
    rig.stop().await;
    let starts = rig.starts();
    assert_eq!(starts.len(), 4, "{starts:?}");
    assert!(
        starts[1] >= Duration::from_secs(100) && starts[1] < Duration::from_secs(101),
        "the next at once after the overrun: {starts:?}"
    );
    assert_eq!(
        starts[2].checked_sub(starts[1]),
        Some(Duration::from_secs(60)),
        "{starts:?}"
    );
    assert_eq!(
        starts[3].checked_sub(starts[2]),
        Some(Duration::from_secs(60)),
        "{starts:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_frame_never_ready_is_aborted_at_its_exposure_plus_120s() {
    let camera = ScriptedCamera::new();
    camera.with(|script| script.exposures = [Exposure::Never, Exposure::Ready].into());
    let mut rig = start(Start {
        camera,
        ..Start::default()
    });
    wait(125).await;
    rig.stop().await;
    let backstop = Duration::from_millis(1) + READOUT_BACKSTOP;
    assert_eq!(
        rig.aborts(),
        [backstop],
        "aborted at its exposure plus 120 s"
    );
    let starts = rig.starts();
    assert_eq!(starts.len(), 2, "{starts:?}");
    assert_eq!(
        starts[1], backstop,
        "the next frame follows the overrun at once"
    );
    assert_eq!(rig.frames.frames().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_frame_whose_camera_state_reads_error_is_aborted_at_once() {
    let camera = ScriptedCamera::new();
    camera.with(|script| script.exposures = [Exposure::Error, Exposure::Ready].into());
    let mut rig = start(Start {
        camera,
        ..Start::default()
    });
    wait(65).await;
    rig.stop().await;
    assert_eq!(rig.aborts(), [Duration::ZERO]);
    assert_eq!(
        rig.starts(),
        [0, 60].map(Duration::from_secs),
        "the next frame at the next interval"
    );
    assert_eq!(rig.frames.frames().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_frame_whose_start_answers_an_error_is_aborted_and_costs_only_itself() {
    let camera = ScriptedCamera::new();
    camera.with(|script| script.exposures = [Exposure::StartFails, Exposure::Ready].into());
    let mut rig = start(Start {
        camera,
        ..Start::default()
    });
    wait(65).await;
    rig.stop().await;
    assert_eq!(rig.aborts(), [Duration::ZERO]);
    assert_eq!(rig.starts(), [0, 60].map(Duration::from_secs));
    assert_eq!(rig.frames.frames().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn dawn_aborts_the_exposure_in_flight_and_takes_no_more() {
    let camera = ScriptedCamera::new();
    camera.with(|script| script.exposures = [Exposure::Never].into());
    let mut window = tonight();
    window.dawn = utc("2026-12-16T02:00:30Z");
    let mut rig = start(Start {
        camera,
        window,
        ..Start::default()
    });
    wait(200).await;
    assert_eq!(rig.board.snapshot().state, State::NoWindow);
    rig.stop().await;
    assert_eq!(rig.aborts(), [Duration::from_secs(30)]);
    assert_eq!(rig.starts(), [Duration::ZERO]);
}

#[tokio::test(start_paused = true)]
async fn dawn_hands_the_night_over_once_its_exposure_in_flight_is_aborted() {
    let camera = ScriptedCamera::new();
    camera.with(|script| script.exposures = [Exposure::Never].into());
    let mut window = tonight();
    window.dawn = utc("2026-12-16T02:00:30Z");
    let mut rig = start(Start {
        camera,
        window,
        ..Start::default()
    });
    wait(29).await;
    assert_eq!(rig.handed(), [], "not before dawn");
    let night = rig.next_handed().await;
    assert_eq!(night, window.night);
    assert_eq!(
        rig.aborts(),
        [Duration::from_secs(30)],
        "the exposure in flight is aborted before the night is handed over"
    );
    wait(600).await;
    rig.stop().await;
    assert_eq!(rig.handed(), [], "a night is handed over once");
}

#[tokio::test(start_paused = true)]
async fn the_last_frame_is_kept_before_its_night_is_handed_over() {
    let mut window = tonight();
    window.dawn = utc("2026-12-16T02:02:30Z");
    let mut rig = start(Start {
        window,
        ..Start::default()
    });
    let night = rig.next_handed().await;
    assert_eq!(night, window.night);
    assert_eq!(
        rig.frames.frames().len(),
        3,
        "the frames at 0, 60 and 120 s"
    );
    rig.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_dawn_that_passes_while_the_loop_waits_for_the_camera_hands_the_night_over() {
    let mut window = tonight();
    window.dawn = utc("2026-12-16T02:05:00Z");
    let mut rig = start(Start {
        window,
        ..Start::default()
    });
    wait(61).await;
    rig.camera.with(|script| script.connected = Some(false));
    wait(120).await;
    assert_eq!(rig.board.snapshot().state, State::WaitingForCamera);
    assert_eq!(rig.handed(), [], "not before dawn");
    wait(120).await;
    rig.stop().await;
    assert_eq!(rig.handed(), [window.night]);
}

/// The night after [`tonight`].
fn tomorrow() -> NightWindow {
    NightWindow {
        night: "2026-12-16".parse().unwrap(),
        dusk: utc("2026-12-16T18:00:00Z"),
        dawn: utc("2026-12-17T06:00:00Z"),
    }
}

#[tokio::test(start_paused = true)]
async fn a_night_is_handed_over_when_the_clock_publishes_the_next_at_its_dawn() {
    let camera = ScriptedCamera::new();
    camera.with(|script| script.connected = Some(false));
    let mut window = tonight();
    window.dawn = utc("2026-12-16T02:05:00Z");
    let mut rig = start(Start {
        camera,
        window,
        ..Start::default()
    });
    wait(300).await;
    rig.night.send(Some(tomorrow())).unwrap();
    wait(60).await;
    assert_eq!(rig.board.snapshot().state, State::Day);
    rig.stop().await;
    assert_eq!(rig.handed(), [window.night]);
}

#[tokio::test(start_paused = true)]
async fn a_night_whose_dawn_passes_while_no_window_is_published_is_handed_over_once_one_is() {
    let mut window = tonight();
    window.dawn = utc("2026-12-16T02:05:00Z");
    let mut rig = start(Start {
        window,
        ..Start::default()
    });
    wait(90).await;
    rig.night.send(None).unwrap();
    wait(600).await;
    rig.night.send(Some(tomorrow())).unwrap();
    wait(60).await;
    rig.stop().await;
    assert_eq!(rig.handed(), [window.night]);
}

#[tokio::test(start_paused = true)]
async fn a_night_whose_dawn_the_clock_moves_later_is_handed_over_at_the_later_dawn() {
    let camera = ScriptedCamera::new();
    camera.with(|script| script.connected = Some(false));
    let mut window = tonight();
    window.dawn = utc("2026-12-16T02:05:00Z");
    let mut rig = start(Start {
        camera,
        window,
        ..Start::default()
    });
    wait(60).await;
    let mut later = window;
    later.dawn = utc("2026-12-16T02:10:00Z");
    rig.night.send(Some(later)).unwrap();
    wait(7 * 60).await;
    assert_eq!(rig.handed(), [], "not at the dawn the clock moved");
    wait(3 * 60).await;
    rig.stop().await;
    assert_eq!(rig.handed(), [window.night]);
}

#[tokio::test(start_paused = true)]
async fn a_night_is_handed_over_at_its_dawn_though_the_clock_publishes_another_first() {
    let mut window = tonight();
    window.dawn = utc("2026-12-16T02:05:00Z");
    let mut rig = start(Start {
        window,
        ..Start::default()
    });
    wait(90).await;
    rig.night.send(Some(tomorrow())).unwrap();
    wait(5 * 60).await;
    rig.stop().await;
    assert_eq!(rig.handed(), [window.night]);
}

#[tokio::test(start_paused = true)]
async fn no_night_is_handed_over_before_its_dawn() {
    let mut window = tonight();
    window.night = "2026-12-16".parse().unwrap();
    window.dusk = utc("2026-12-16T02:10:00Z");
    window.dawn = utc("2026-12-16T14:00:00Z");
    let mut rig = start(Start {
        window,
        ..Start::default()
    });
    wait(30 * 60).await;
    rig.stop().await;
    assert_eq!(rig.handed(), []);
}

#[tokio::test(start_paused = true)]
async fn shutdown_aborts_the_exposure_in_flight() {
    let camera = ScriptedCamera::new();
    camera.with(|script| script.exposures = [Exposure::Never].into());
    let mut rig = start(Start {
        camera,
        ..Start::default()
    });
    wait(10).await;
    rig.stop().await;
    assert_eq!(rig.aborts(), [Duration::from_secs(10)]);
}

#[tokio::test(start_paused = true)]
async fn no_exposure_is_taken_by_day() {
    let mut window = tonight();
    window.night = "2026-12-16".parse().unwrap();
    window.dusk = utc("2026-12-16T02:10:00Z");
    window.dawn = utc("2026-12-16T14:00:00Z");
    let mut rig = start(Start {
        window,
        ..Start::default()
    });
    wait(9 * 60).await;
    assert!(rig.starts().is_empty(), "{:?}", rig.starts());
    assert_eq!(rig.board.snapshot().state, State::Day);

    wait(2 * 60).await;
    rig.stop().await;
    assert_eq!(
        rig.starts().first().copied(),
        Some(Duration::from_mins(10)),
        "the first frame at dusk"
    );
}

#[tokio::test(start_paused = true)]
async fn a_camera_that_reads_not_connected_is_never_exposed() {
    let camera = ScriptedCamera::new();
    camera.with(|script| script.connected = Some(false));
    let mut rig = start(Start {
        camera,
        ..Start::default()
    });
    wait(30).await;
    let status = rig.board.snapshot();
    rig.stop().await;
    assert_eq!(status.state, State::WaitingForCamera);
    assert!(!status.camera_connected);
    assert_eq!(rig.starts(), Vec::<Duration>::new());
    assert_eq!(rig.camera.count(Call::Sensor), 0);
}

#[tokio::test(start_paused = true)]
async fn a_camera_that_does_not_answer_leaves_the_loop_waiting() {
    let camera = ScriptedCamera::new();
    camera.with(|script| script.connected = None);
    let mut rig = start(Start {
        camera,
        ..Start::default()
    });
    wait(30).await;
    assert_eq!(rig.board.snapshot().state, State::WaitingForCamera);
    rig.stop().await;
    assert_eq!(rig.starts(), Vec::<Duration>::new());
}

#[tokio::test(start_paused = true)]
async fn a_camera_that_drops_pauses_the_loop_and_its_return_resumes_it_at_the_next_frame_at_most() {
    let mut rig = start(Start::default());
    wait(61).await;
    rig.camera.with(|script| script.connected = Some(false));
    wait(61).await;
    assert_eq!(rig.board.snapshot().state, State::WaitingForCamera);
    rig.camera.with(|script| script.connected = Some(true));
    wait(4).await;
    assert_eq!(rig.board.snapshot().state, State::Recording);
    rig.stop().await;
    assert_eq!(
        rig.starts(),
        [0, 60, 125].map(Duration::from_secs),
        "no exposure while it reads not connected; one at once when the poll finds it"
    );
    assert_eq!(
        rig.camera.count(Call::Sensor),
        2,
        "the static properties are read again when it comes back"
    );
}

#[tokio::test(start_paused = true)]
async fn gain_is_written_only_when_it_differs() {
    let mut rig = start(Start::default());
    wait(1).await;
    assert_eq!(rig.camera.count(Call::Gain), 1);
    assert_eq!(
        rig.camera.count(Call::SetGain(0)),
        0,
        "the camera's gain is the loop's"
    );

    rig.camera.with(|script| script.gain = 99);
    wait(120).await;
    rig.stop().await;
    assert_eq!(rig.camera.count(Call::SetGain(0)), 1, "written back once");
    assert_eq!(rig.camera.count(Call::Gain), 3);
}

#[tokio::test(start_paused = true)]
async fn a_camera_with_no_gain_range_is_never_sent_gain() {
    let camera = ScriptedCamera::new();
    camera.with(|script| script.sensor.gain_range = None);
    let mut rig = start(Start {
        camera,
        ..Start::default()
    });
    wait(65).await;
    rig.stop().await;
    assert_eq!(rig.starts().len(), 2);
    assert_eq!(rig.camera.count(Call::Gain), 0);
    assert_eq!(rig.board.snapshot().setting.unwrap().gain, None);
}

#[tokio::test(start_paused = true)]
async fn each_frame_is_handed_on_with_its_night_time_setting_and_mean() {
    let mut rig = start(Start::default());
    wait(65).await;
    rig.stop().await;
    let frames = rig.frames.frames();
    assert_eq!(frames.len(), 2);
    let first = &frames[0];
    assert_eq!(first.night, tonight().night);
    assert_eq!(first.time, utc(NOW));
    assert_eq!(
        first.setting,
        Setting {
            exposure: Duration::from_millis(1),
            gain: Some(0)
        }
    );
    assert!((first.mean - 0.5).abs() < 1e-12);
    assert_eq!(frames[1].time, utc("2026-12-16T02:01:00Z"));
    let last = rig.board.snapshot().last_frame.unwrap();
    assert_eq!(last.time, utc("2026-12-16T02:01:00Z"));
    assert_eq!(
        last.file.as_deref(),
        Some("20261216T020100Z.jpg"),
        "the file the sink kept"
    );
}

#[tokio::test(start_paused = true)]
async fn the_white_balance_the_sink_keeps_is_handed_to_the_next_frame_and_kept() {
    let mut rig = start(Start::default());
    wait(65).await;
    rig.stop().await;
    let balances = rig.frames.balances();
    assert_eq!(balances.len(), 2);
    assert_eq!(balances[0], None, "no averages before the first frame");
    assert_eq!(
        balances[1].map(|balance| balance.red),
        Some(1.0),
        "the first frame's averages"
    );
    let saved = Saved::load(rig.dir.path()).await;
    assert_eq!(
        saved.white_balance,
        Some(WhiteBalance {
            night: tonight().night,
            red: 2.0,
            blue: 1.0,
        }),
        "state.json keeps the last frame's"
    );
}

#[tokio::test(start_paused = true)]
async fn a_restart_hands_the_first_frame_the_averages_state_json_kept() {
    let kept = WhiteBalance {
        night: tonight().night,
        red: 1.7,
        blue: 1.3,
    };
    let mut rig = start(Start {
        saved: Saved {
            white_balance: Some(kept),
            ..Saved::default()
        },
        ..Start::default()
    });
    wait(1).await;
    rig.stop().await;
    assert_eq!(rig.frames.balances(), [Some(kept)]);
}

#[tokio::test(start_paused = true)]
async fn the_last_frames_setting_is_kept_and_a_restart_starts_from_it() {
    let camera = ScriptedCamera::new();
    // A tenth of full scale: each frame asks for twice the exposure.
    camera.with(|script| script.pixel = 100);
    let mut rig = start(Start {
        camera,
        ..Start::default()
    });
    wait(125).await;
    rig.stop().await;
    let taken: Vec<Duration> = rig.camera.starts().into_iter().map(|(_, e)| e).collect();
    assert_eq!(taken, [1, 2, 4].map(Duration::from_millis));
    let saved = Saved::load(rig.dir.path()).await;
    assert_eq!(
        saved.exposure,
        Some(Duration::from_millis(4)),
        "the last frame's"
    );
    assert_eq!(saved.gain, Some(0));
    assert_eq!(saved.night, Some(tonight().night));
    assert_eq!(
        rig.board.snapshot().setting.unwrap().exposure,
        Duration::from_millis(8),
        "the status reports the next frame's"
    );

    let dir = std::mem::replace(&mut rig.dir, tempfile::tempdir().unwrap());
    let mut restarted = start(Start {
        saved,
        dir,
        ..Start::default()
    });
    wait(1).await;
    restarted.stop().await;
    assert_eq!(
        restarted.camera.starts().first().map(|(_, e)| *e),
        Some(Duration::from_millis(4))
    );
}

/// A sky whose mean is 0.05 at the longest exposure, 10 ms, and gain 0,
/// and gains 1.5 times with each step of 30.
fn sky(exposure: Duration, gain: i32) -> u16 {
    let mean = 0.05 * exposure.as_secs_f64() / 0.01 * 1.5_f64.powf(f64::from(gain) / 30.0);
    (mean * 1000.0).round() as u16
}

#[tokio::test(start_paused = true)]
async fn the_measured_gain_step_is_kept_with_its_gain_step_and_camera() {
    let camera = ScriptedCamera::new();
    camera.with(|script| script.sky = Some(sky));
    let mut rig = start(Start {
        camera,
        capture: capture(json!({ "interval": "2s", "exposure_max": "10ms" })),
        ..Start::default()
    });
    wait(20).await;
    rig.stop().await;
    let saved = Saved::load(rig.dir.path()).await;
    let measured = saved.gain_factor.unwrap();
    assert_eq!(measured.gain_step, 30);
    assert_eq!(measured.unique_id, "cam-1");
    assert!((measured.f - 1.5).abs() < 0.01, "{measured:?}");
}

#[tokio::test(start_paused = true)]
async fn a_gain_step_measured_on_another_camera_is_not_used() {
    let saved = Saved {
        gain_factor: Some(MeasuredFactor {
            f: 3.9,
            gain_step: 30,
            unique_id: "another".to_owned(),
        }),
        ..Saved::default()
    };
    let camera = ScriptedCamera::new();
    camera.with(|script| script.sky = Some(sky));
    let mut rig = start(Start {
        camera,
        saved,
        capture: capture(json!({ "interval": "2s", "exposure_max": "10ms" })),
        ..Start::default()
    });
    wait(7).await;
    rig.stop().await;
    // At 10 ms and gain 0 the mean is 0.05: r = 4 is two steps at the
    // default f = 2, one at f = 3.9.
    let gains: Vec<i32> = rig
        .camera
        .calls()
        .into_iter()
        .filter_map(|(_, call)| match call {
            Call::SetGain(gain) => Some(gain),
            _ => None,
        })
        .collect();
    assert_eq!(gains.first(), Some(&60), "{gains:?}");
}

#[test]
fn the_mean_is_every_raw_pixel_over_max_adu() {
    let image = ImageArray::from(ndarray::Array3::<u16>::from_shape_fn(
        (2, 2, 1),
        |(x, y, _)| {
            if x == y {
                0
            } else {
                1000
            }
        },
    ));
    assert_eq!(mean(&image, 1000), Some(0.5));
    let empty = ImageArray::from(ndarray::Array3::<u16>::zeros((0, 0, 1)));
    assert_eq!(mean(&empty, 1000), None);
}

/// The last frame of the night before, at its dawn, is far too bright a
/// setting for the sky at sunset.
#[tokio::test(start_paused = true)]
async fn a_nights_first_frame_starts_at_the_shortest_exposure_and_the_lowest_gain() {
    let mut rig = start(Start {
        saved: Saved {
            night: tonight().night.yesterday().ok(),
            exposure: Some(Duration::from_secs(55)),
            gain: Some(210),
            ..Saved::default()
        },
        ..Start::default()
    });
    wait(1).await;
    rig.stop().await;
    assert_eq!(
        rig.camera.starts().first().map(|(_, e)| *e),
        Some(Duration::from_millis(1))
    );
    assert_eq!(rig.camera.count(Call::SetGain(210)), 0);
}
