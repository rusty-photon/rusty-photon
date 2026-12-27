//! The capture loop (docs/services/pier-cam.md § The camera and its
//! connection and § Exposure control).
//!
//! While it is night and the camera reads connected, the loop takes a frame
//! every `capture.interval` from the night's first frame, measures its
//! mean, chooses the next frame's exposure and gain, hands the frame to the
//! frame pipeline, and keeps the exposure, the gain and the white balance's
//! averages in `state.json`. It exposes only by night with the camera
//! reading connected, never writes `Connected`, and aborts its own exposure
//! at dawn, at shutdown and for a frame that has failed. Once a night's dawn
//! has passed, recording or not, the loop hands the night over for its video
//! (docs/services/pier-cam.md § Video), after its last frame is written.

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ascom_alpaca::api::camera::{CameraState, ImageArray};
use jiff::civil::Date;
use jiff::Timestamp;
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::camera::{CameraDevice, CameraMonitor, CameraView, Sensor};
use crate::config::CaptureConfig;
use crate::exposure::{Controller, Limits, Setting};
use crate::frames;
use crate::night::NightWindow;
use crate::saved::{MeasuredFactor, Saved, WhiteBalance};
use crate::status::{Board, State};
use crate::time::{until, Clock, RECHECK};

/// How long after its exposure ends a frame may take to be ready before it
/// has failed: the readout backstop `rp`'s capture holds.
pub const READOUT_BACKSTOP: Duration = Duration::from_secs(120);

/// How often `ImageReady` and `CameraState` are read while the frame
/// exposes, and once its exposure has ended.
const EXPOSING_POLL: Duration = Duration::from_secs(1);
const READY_POLL: Duration = Duration::from_millis(100);

/// One raw frame and what it was taken at: what the frame pipeline is
/// handed.
#[derive(Debug, Clone)]
pub struct Frame {
    /// The night it belongs to.
    pub night: Date,
    /// When its exposure started.
    pub time: Timestamp,
    pub setting: Setting,
    /// The mean raw pixel, as a fraction of `MaxADU`.
    pub mean: f64,
    pub sensor: Sensor,
    /// The raw pixels, as the camera gave them.
    pub image: ImageArray,
}

/// What a frame left behind.
#[derive(Debug, Clone, PartialEq)]
pub struct Kept {
    /// The frame's file in its night's `frames/`, when it was written.
    pub file: Option<String>,
    /// The white balance's moving averages after the frame, which
    /// `state.json` keeps.
    pub balance: Option<WhiteBalance>,
}

/// Where each frame goes once it is measured: the frame pipeline and the
/// frames' writer.
pub trait FrameSink: Send + Sync + 'static {
    /// Keep `frame`, balanced from `balance`, the white balance's moving
    /// averages before it: what it left behind.
    fn frame(
        &mut self,
        frame: Frame,
        balance: Option<WhiteBalance>,
    ) -> impl Future<Output = Kept> + Send;
}

/// The arithmetic mean of every raw pixel of `image`, as a fraction of
/// `max_adu`; `None` for a frame with no pixels.
#[must_use]
pub fn mean(image: &ImageArray, max_adu: u32) -> Option<f64> {
    let (sum, count) = image
        .iter()
        .fold((0.0_f64, 0.0_f64), |(sum, count), value| {
            (sum + f64::from(*value), count + 1.0)
        });
    (count > 0.0).then(|| sum / count / f64::from(max_adu.max(1)))
}

/// Why a stretch of recording ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ended {
    Dawn,
    Stopped,
    /// The camera reads not connected, does not answer, or has no sensor
    /// to record with.
    CameraLost,
    /// The clock published another window.
    NightChanged,
}

/// Wait for a changed value of `receiver`; forever once its sender is gone.
async fn changed<T: Send + Sync>(receiver: &mut watch::Receiver<T>) {
    if receiver.changed().await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// The seams and the configuration the loop runs with.
pub struct Parts<C, S, K> {
    pub camera: Arc<C>,
    pub monitor: Arc<CameraMonitor<C>>,
    pub view: watch::Receiver<CameraView>,
    pub night: watch::Receiver<Option<NightWindow>>,
    pub board: Board,
    pub sink: S,
    pub clock: K,
    pub capture: CaptureConfig,
    pub data_dir: PathBuf,
    pub saved: Saved,
    /// Where each night goes once its dawn has passed: its video's maker.
    pub ended: mpsc::UnboundedSender<Date>,
    /// Whether the loop may be using the camera: the keeper takes the camera
    /// down only once it reads false.
    pub recording: watch::Sender<bool>,
}

/// The capture loop.
pub struct Recorder<C, S, K> {
    camera: Arc<C>,
    monitor: Arc<CameraMonitor<C>>,
    view: watch::Receiver<CameraView>,
    night: watch::Receiver<Option<NightWindow>>,
    board: Board,
    sink: S,
    clock: K,
    capture: CaptureConfig,
    data_dir: PathBuf,
    saved: Saved,
    ended: mpsc::UnboundedSender<Date>,
    recording: watch::Sender<bool>,
    /// The night the loop is in, or waits for, until its dawn hands it over.
    held: Option<NightWindow>,
    /// The night of the latest frame, and when it started.
    last_start: Option<(Date, Instant)>,
    /// The frames that have failed in a row.
    failures: u32,
    /// Whether an exposure of the loop's own may be running.
    exposing: bool,
    /// Whether the last write of `state.json` failed, so a run of failures
    /// is logged once.
    state_unwritten: bool,
}

impl<C: CameraDevice, S: FrameSink, K: Clock> Recorder<C, S, K> {
    #[must_use]
    pub fn new(parts: Parts<C, S, K>) -> Self {
        let Parts {
            camera,
            monitor,
            view,
            night,
            board,
            sink,
            clock,
            capture,
            data_dir,
            saved,
            ended,
            recording,
        } = parts;
        Self {
            camera,
            monitor,
            view,
            night,
            board,
            sink,
            clock,
            capture,
            data_dir,
            saved,
            ended,
            recording,
            held: None,
            last_start: None,
            failures: 0,
            exposing: false,
            state_unwritten: false,
        }
    }

    /// Run the loop until `stop`, aborting an exposure in flight then.
    pub async fn run(mut self, stop: CancellationToken) {
        loop {
            let now = self.clock.now();
            let window = *self.night.borrow_and_update();
            self.pass(window, now);
            let Some(window) = window.filter(|window| now < window.dawn) else {
                self.set_state(State::NoWindow);
                self.board.update(|status| status.setting = None);
                tokio::select! {
                    () = stop.cancelled() => break,
                    () = changed(&mut self.night) => continue,
                }
            };
            if now < window.dusk {
                self.set_state(State::Day);
                self.board.update(|status| status.setting = None);
                tokio::select! {
                    () = stop.cancelled() => break,
                    () = changed(&mut self.night) => {}
                    () = tokio::time::sleep(until(now, window.dusk).min(RECHECK)) => {}
                }
                continue;
            }
            let setting = self.saved.setting_for(window.night);
            self.board.update(|status| status.setting = setting);
            let view = self.view.borrow_and_update().clone();
            let Some(sensor) = view.ready() else {
                self.set_state(State::WaitingForCamera);
                tokio::select! {
                    () = stop.cancelled() => break,
                    () = changed(&mut self.night) => {}
                    () = changed(&mut self.view) => {}
                    () = tokio::time::sleep(until(now, window.dawn).min(RECHECK)) => {}
                }
                continue;
            };
            self.recording.send_replace(true);
            let ended = self.record(window, sensor, view.unique_id, &stop).await;
            self.recording.send_replace(false);
            match ended {
                Ended::Stopped => break,
                Ended::Dawn => {
                    let kept = frames::kept(&self.data_dir, window.night).await;
                    info!(night = %window.night, frames = kept, "dawn ends the night's recording");
                }
                Ended::CameraLost | Ended::NightChanged => {}
            }
        }
        debug!("capture loop stopped");
    }

    /// Hand the night the loop holds over for its video once its dawn has
    /// passed at `now`, and hold `window` while its dawn is ahead: at once
    /// when it is the night held, its window moved, and once the night held
    /// is handed over when it is another. The loop comes here between
    /// stretches of recording, so a night is handed over after its last
    /// frame is written.
    fn pass(&mut self, window: Option<NightWindow>, now: Timestamp) {
        if let Some(held) = self.held.take_if(|held| now >= held.dawn) {
            if self.ended.send(held.night).is_err() {
                debug!(night = %held.night, "no video is made: its maker has stopped");
            } else {
                debug!(night = %held.night, "the night is handed over for its video");
            }
        }
        if let Some(window) = window.filter(|window| now < window.dawn) {
            if self.held.is_none_or(|held| held.night == window.night) {
                self.held = Some(window);
            }
        }
    }

    fn set_state(&self, state: State) {
        self.board.update(|status| {
            if status.state != state {
                debug!(from = ?status.state, to = ?state, "state changed");
                status.state = state;
            }
        });
    }

    /// Record `window`'s night with `sensor` until dawn, the stop, the
    /// camera's loss, or another window.
    async fn record(
        &mut self,
        window: NightWindow,
        sensor: Sensor,
        unique_id: Option<String>,
        stop: &CancellationToken,
    ) -> Ended {
        let (limits, notes) =
            Limits::for_camera(&self.capture, sensor.exposure_range, sensor.gain_range);
        for note in notes {
            warn!("{note}");
        }
        let gain_step = self.capture.gain_step.get();
        let mut controller = Controller::new(
            self.capture.target_mean.get(),
            limits,
            self.saved.factor_for(gain_step, unique_id.as_deref()),
        );
        let mut setting = controller.start(self.saved.setting_for(window.night));
        self.board.update(|status| status.setting = Some(setting));
        self.set_state(State::Recording);
        info!(night = %window.night, exposure = %humantime::format_duration(setting.exposure), gain = ?setting.gain, "recording");
        loop {
            if let Some(ended) = self.wait_for_frame(window, stop).await {
                return ended;
            }
            // Connected, read before every exposure: the loop exposes only
            // a camera that reads connected.
            match self.camera.connected().await {
                Ok(true) => {}
                Ok(false) => {
                    debug!("the camera reads not connected before the exposure");
                    return self.camera_lost();
                }
                Err(error) => {
                    debug!(%error, "the camera's Connected does not read before the exposure");
                    return self.camera_lost();
                }
            }
            let time = self.clock.now();
            self.last_start = Some((window.night, Instant::now()));
            let dawn = self.dawn_instant(window);
            let taken = tokio::select! {
                biased;
                () = stop.cancelled() => Err(Ended::Stopped),
                () = tokio::time::sleep_until(dawn) => Err(Ended::Dawn),
                taken = self.take(setting) => Ok(taken),
            };
            let image = match taken {
                Err(ended) => {
                    if self.exposing {
                        self.abort().await;
                    }
                    return ended;
                }
                Ok(Err(reason)) => {
                    self.failed(&reason).await;
                    continue;
                }
                Ok(Ok(image)) => image,
            };
            let Some(mean) = mean(&image, sensor.max_adu) else {
                self.failed("the frame has no pixels").await;
                continue;
            };
            self.succeeded();
            let next = controller.next(setting, mean);
            debug!(
                mean,
                exposure = %humantime::format_duration(setting.exposure),
                gain = ?setting.gain,
                next_exposure = %humantime::format_duration(next.exposure),
                next_gain = ?next.gain,
                f = controller.factor().value,
                "frame taken"
            );
            // The frame is rendered and written before the next starts: its
            // processing is part of its interval.
            let kept = self
                .sink
                .frame(
                    Frame {
                        night: window.night,
                        time,
                        setting,
                        mean,
                        sensor,
                        image,
                    },
                    self.saved.white_balance,
                )
                .await;
            self.saved.white_balance = kept.balance;
            self.keep(
                window.night,
                setting,
                &controller,
                gain_step,
                unique_id.as_deref(),
            )
            .await;
            self.board.frame_taken(time, setting, mean, kept.file);
            self.board.update(|status| status.setting = Some(next));
            setting = next;
        }
    }

    /// Wait for the next frame's start: `None` once it is due, or why the
    /// recording ends first.
    async fn wait_for_frame(
        &mut self,
        window: NightWindow,
        stop: &CancellationToken,
    ) -> Option<Ended> {
        let next = self.next_start(window.night);
        loop {
            let dawn = self.dawn_instant(window);
            let recheck = Instant::now().checked_add(RECHECK).unwrap_or(dawn);
            tokio::select! {
                biased;
                () = stop.cancelled() => return Some(Ended::Stopped),
                () = tokio::time::sleep_until(dawn) => return Some(Ended::Dawn),
                () = tokio::time::sleep_until(next) => return None,
                () = changed(&mut self.view) => {
                    if self.view.borrow_and_update().ready().is_none() {
                        debug!("the camera is gone between frames");
                        return Some(Ended::CameraLost);
                    }
                }
                () = changed(&mut self.night) => {
                    if *self.night.borrow_and_update() != Some(window) {
                        return Some(Ended::NightChanged);
                    }
                }
                // The wall clock is read again, so a jump in it moves dawn.
                () = tokio::time::sleep_until(recheck) => {}
            }
        }
    }

    /// When the next frame starts: `interval` after the night's latest
    /// frame started, or at once for the night's first frame and after an
    /// overrun, never in a burst to catch up.
    fn next_start(&self, night: Date) -> Instant {
        let now = Instant::now();
        match self.last_start {
            Some((last_night, started)) if last_night == night => started
                .checked_add(self.capture.interval.get())
                .map_or(now, |next| next.max(now)),
            _ => now,
        }
    }

    /// `window`'s dawn on tokio's clock.
    fn dawn_instant(&self, window: NightWindow) -> Instant {
        let now = Instant::now();
        now.checked_add(until(self.clock.now(), window.dawn))
            .unwrap_or(now)
    }

    /// The camera read not connected, or did not answer, before an
    /// exposure: the loop waits for the poll to find it again.
    fn camera_lost(&mut self) -> Ended {
        self.monitor.lost();
        self.view.borrow_and_update();
        Ended::CameraLost
    }

    /// One frame at `setting`: its gain, its exposure, the wait for it, and
    /// its download, or why it failed.
    async fn take(&mut self, setting: Setting) -> Result<ImageArray, String> {
        if let Some(gain) = setting.gain {
            let current = self
                .camera
                .gain()
                .await
                .map_err(|e| format!("reading Gain failed: {e}"))?;
            if current != gain {
                self.camera
                    .set_gain(gain)
                    .await
                    .map_err(|e| format!("writing Gain {gain} failed: {e}"))?;
                debug!(from = current, to = gain, "gain written");
            }
        }
        // In flight from the moment it is asked for: a start that got no
        // answer may have started it.
        self.exposing = true;
        self.camera
            .start_exposure(setting.exposure)
            .await
            .map_err(|e| format!("StartExposure failed: {e}"))?;
        let started = Instant::now();
        let end = started.checked_add(setting.exposure).unwrap_or(started);
        let backstop = end.checked_add(READOUT_BACKSTOP).unwrap_or(end);
        let not_ready = || {
            format!(
                "the frame was not ready {} after its exposure of {} ended",
                humantime::format_duration(READOUT_BACKSTOP),
                humantime::format_duration(setting.exposure)
            )
        };
        match tokio::time::timeout_at(backstop, self.wait_ready(end)).await {
            Err(_) => return Err(not_ready()),
            Ok(Err(reason)) => return Err(reason),
            Ok(Ok(())) => {}
        }
        let image = match tokio::time::timeout_at(backstop, self.camera.image_array()).await {
            Err(_) => return Err(not_ready()),
            Ok(Err(error)) => return Err(format!("downloading ImageArray failed: {error}")),
            Ok(Ok(image)) => image,
        };
        self.exposing = false;
        Ok(image)
    }

    /// Read `CameraState` and `ImageReady` until the frame is ready, or
    /// fails: every second while it exposes, more often once its exposure
    /// has ended at `end`.
    async fn wait_ready(&self, end: Instant) -> Result<(), String> {
        loop {
            let state = self
                .camera
                .camera_state()
                .await
                .map_err(|e| format!("reading CameraState failed: {e}"))?;
            if state == CameraState::Error {
                return Err("CameraState reads Error".to_owned());
            }
            if self
                .camera
                .image_ready()
                .await
                .map_err(|e| format!("reading ImageReady failed: {e}"))?
            {
                return Ok(());
            }
            let now = Instant::now();
            let pause = if now < end {
                end.saturating_duration_since(now).min(EXPOSING_POLL)
            } else {
                READY_POLL
            };
            tokio::time::sleep(pause).await;
        }
    }

    /// End the loop's own exposure.
    async fn abort(&mut self) {
        match self.camera.abort_exposure().await {
            Ok(()) => debug!("exposure aborted"),
            Err(error) => debug!(%error, "AbortExposure failed"),
        }
        self.exposing = false;
    }

    /// A frame failed: it is aborted and costs only itself. The first of a
    /// run of failures is logged at `warn!`.
    async fn failed(&mut self, reason: &str) {
        self.abort().await;
        self.failures = self.failures.saturating_add(1);
        if self.failures == 1 {
            warn!(
                reason,
                "a frame failed and was aborted; the next is taken at the next interval"
            );
        } else {
            debug!(
                reason,
                failures = self.failures,
                "a frame failed and was aborted"
            );
        }
    }

    /// A frame succeeded: one after a run of failures is logged at
    /// `info!`.
    fn succeeded(&mut self) {
        if self.failures > 0 {
            info!(
                failed = self.failures,
                "a frame succeeded after a run of failed frames"
            );
            self.failures = 0;
        }
    }

    /// Keep the frame's `night` and `setting`, the measured `f` with the gain step and
    /// the camera it was measured under, and the white balance's averages,
    /// in `state.json`.
    async fn keep(
        &mut self,
        night: Date,
        setting: Setting,
        controller: &Controller,
        gain_step: i32,
        unique_id: Option<&str>,
    ) {
        self.saved.night = Some(night);
        self.saved.exposure = Some(setting.exposure);
        self.saved.gain = setting.gain;
        let factor = controller.factor();
        if let (true, Some(unique_id)) = (factor.measured, unique_id) {
            self.saved.gain_factor = Some(MeasuredFactor {
                f: factor.value,
                gain_step,
                unique_id: unique_id.to_owned(),
            });
        }
        match self.saved.write(&self.data_dir).await {
            Ok(()) => self.state_unwritten = false,
            Err(error) if !self.state_unwritten => {
                warn!(%error, "cannot write state.json; the loop carries on from memory");
                self.state_unwritten = true;
            }
            Err(error) => debug!(%error, "state.json still cannot be written"),
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
