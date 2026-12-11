//! The Guide Focus Watch (rp.md § Guide Focus Watch): a background
//! poll over the guider service's per-frame star metrics that turns a
//! degrading HFD trend into **events, never actions**.
//!
//! It emits `guide_focus_degraded` when the trailing median exceeds
//! `baseline × degrade_ratio`. The orchestrator wires the event to a
//! refocus (`deep_sky.json`'s `focus_train` on the guiding train); rp
//! never moves a focuser on its own initiative.
//!
//! The trend logic lives in [`WatchCore`], a pure state machine over
//! `(guiding, measured frames, now)` observations and the focus events
//! of rp's bracket, so the thresholds and the re-arm rules are
//! unit-testable without a runtime; the spawned task owns the polling
//! and feeds it the bus. A guider that has restarted re-arms it too:
//! its answers carry a new `epoch`.

use std::sync::Arc;
use std::time::Instant;

use tracing::debug;

use crate::config::FocusWatchConfig;
use crate::events::EventBus;

/// What one observation asks the surrounding task to emit.
#[derive(Debug, Clone, PartialEq)]
pub enum WatchEvent {
    Degraded { baseline_hfd: f64, current_hfd: f64 },
}

/// One frame of the guider's metrics window, as the watch reads it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ObservedFrame {
    /// The guider's frame number, which only grows under one `epoch`.
    pub frame: u64,
    /// The frame's half-flux diameter; `None` for a star-lost frame or
    /// one with no HFD, which never enters a median.
    pub hfd: Option<f64>,
}

/// A focus event of rp's bracket that concerns the guiding train, as
/// [`focus_signal`] reads it off the bus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FocusSignal {
    /// A `focus_started` of the guiding train or of one of its
    /// focusers: a focus of the guiding train runs, named by the
    /// call's `train_id`.
    Started { train_id: String },
    /// A `focus_complete`, and what it does to the watch.
    Completed {
        train_id: String,
        completion: Completion,
    },
    /// A `focus_failed`, and whether its call was cancelled.
    Failed { train_id: String, cancelled: bool },
}

/// What a `focus_complete` does to the watch (rp.md § Guide Focus
/// Watch).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Completion {
    /// The guiding train's own focus: a fresh reference, so the watch
    /// re-arms.
    Rearms,
    /// A focus of a focuser the guiding train shares with an imaging
    /// train, by what the imaging camera needs: the baseline stands,
    /// and the watch judges only the frames measured after it.
    Marks,
    /// A focus that moved nothing of the guiding train.
    Leaves,
}

/// The guiding train's focusers, split by whether an imaging train
/// holds them.
#[derive(Debug, Clone, Default)]
pub struct GuidingFocusers {
    /// Focusers no imaging train holds: the guide path's own.
    pub own: Vec<String>,
    /// Focusers an imaging train holds, ahead of an off-axis pick-off.
    pub shared: Vec<String>,
}

impl GuidingFocusers {
    /// The guiding train's focusers in `trains`; none without a guiding
    /// train.
    #[must_use]
    pub fn of(trains: &crate::equipment::trains::TrainModel) -> Self {
        let mut focusers = Self::default();
        let guiding_focusers = trains.guiding_train().into_iter().flat_map(|train| {
            train
                .devices
                .iter()
                .filter(|d| d.kind == crate::equipment::trains::TrainDeviceKind::Focuser)
        });
        for focuser in guiding_focusers {
            if trains.imaging_train_focusing(&focuser.id).is_some() {
                focusers.shared.push(focuser.id.clone());
            } else {
                focusers.own.push(focuser.id.clone());
            }
        }
        focusers
    }
}

/// The pure trend state machine. Feed it one observation per poll and
/// every [`FocusSignal`].
pub struct WatchCore {
    config: FocusWatchConfig,
    baseline: Option<f64>,
    /// Whether a degradation episode is open: opened when the degraded
    /// event fires, closed silently on recovery.
    episode: bool,
    cooldown_until: Option<Instant>,
    /// The guider run the observations so far came from.
    epoch: Option<String>,
    /// The `train_id` of the focus of the guiding train in progress,
    /// from its `focus_started` to its `focus_complete` or
    /// `focus_failed`.
    focus: Option<String>,
    /// A focus of the shared focuser has completed, and the next poll
    /// marks the highest frame number in the window.
    mark_pending: bool,
    /// The frame number at or below which frames measured while a focus
    /// of the shared focuser ran: the baseline and the trailing median
    /// leave them out.
    mark: Option<u64>,
}

impl WatchCore {
    #[must_use]
    pub const fn new(config: FocusWatchConfig) -> Self {
        Self {
            config,
            baseline: None,
            episode: false,
            cooldown_until: None,
            epoch: None,
            focus: None,
            mark_pending: false,
            mark: None,
        }
    }

    /// Name the guider run the next observation comes from. A new
    /// `epoch` is a guider that has restarted, and what the watch holds
    /// was measured on another run's frames, so it re-arms.
    pub fn under_epoch(&mut self, epoch: &str) {
        if self.epoch.as_deref() == Some(epoch) {
            return;
        }
        if self.epoch.is_some() {
            debug!(%epoch, "guide focus watch re-armed: the guider restarted");
            self.rearm();
        }
        self.epoch = Some(epoch.to_string());
    }

    /// Drop the baseline, any open episode, the cooldown and the mark —
    /// a fresh focus (or a new guide run) is a fresh reference, and a
    /// trend degrading against it deserves a fresh event rather than
    /// suppression left over from the previous episode. A new run
    /// counts its frames anew, so the mark goes too.
    pub const fn rearm(&mut self) {
        self.baseline = None;
        self.episode = false;
        self.cooldown_until = None;
        self.mark_pending = false;
        self.mark = None;
    }

    /// One focus event of the bracket. A focus of the guiding train
    /// holds the watch through the stop of guiding its sweep through
    /// the guide camera takes; its `focus_complete` re-arms, as does
    /// the `focus_failed` of a cancelled call, which leaves guiding
    /// stopped. The `focus_complete` of a focus of the shared focuser
    /// keeps the baseline and marks the frames the sweep moved under.
    /// Any other `focus_failed` keeps the baseline, closes the episode
    /// and starts the cooldown again from `now`, so a trend still
    /// degraded once it has passed fires again.
    pub fn on_focus(&mut self, signal: FocusSignal, now: Instant) {
        match signal {
            FocusSignal::Started { train_id } => {
                debug!(%train_id, "guide focus watch held: a focus of the guiding train runs");
                self.focus = Some(train_id);
            }
            FocusSignal::Completed {
                train_id,
                completion,
            } => {
                if self.focus.as_deref() == Some(train_id.as_str()) {
                    self.focus = None;
                }
                match completion {
                    Completion::Rearms => {
                        debug!(%train_id, "guide focus watch re-armed: a focus completed");
                        self.rearm();
                    }
                    Completion::Marks => {
                        debug!(%train_id, "guide focus watch: the shared focuser was focused; the baseline stands, judged by the frames after it");
                        self.mark_pending = true;
                    }
                    Completion::Leaves => {}
                }
            }
            FocusSignal::Failed {
                train_id,
                cancelled,
            } => {
                if self.focus.as_deref() != Some(train_id.as_str()) {
                    return;
                }
                self.focus = None;
                if cancelled {
                    debug!(%train_id, "guide focus watch re-armed: a focus was cancelled");
                    self.rearm();
                } else {
                    debug!(%train_id, "guide focus watch: a focus failed; the baseline stands and the cooldown restarts");
                    self.episode = false;
                    // Unreachable overflow degrades to an already-elapsed
                    // cooldown rather than a panic.
                    self.cooldown_until =
                        Some(now.checked_add(self.config.cooldown).unwrap_or(now));
                }
            }
        }
    }

    /// One observation: `frames` is the metrics window, oldest first.
    /// Returns the events to emit.
    pub fn observe(
        &mut self,
        guiding: bool,
        frames: &[ObservedFrame],
        now: Instant,
    ) -> Vec<WatchEvent> {
        if !guiding {
            // Between guide runs the ring is stale; the next active
            // poll re-derives the baseline from fresh frames. A focus
            // of the guiding train stops guiding for its sweep and
            // starts it again on the same target, so it holds the
            // watch as it is.
            if self.focus.is_none() {
                self.rearm();
            }
            return Vec::new();
        }
        if self.mark_pending {
            if let Some(highest) = frames.iter().map(|f| f.frame).max() {
                debug!(
                    mark = highest,
                    "guide focus watch: judging the frames after the shared focuser's focus"
                );
                self.mark = Some(highest);
                self.mark_pending = false;
            }
        }
        let valid_hfds: Vec<f64> = frames
            .iter()
            .filter(|f| self.mark.is_none_or(|mark| f.frame > mark))
            .filter_map(|f| f.hfd)
            .collect();
        let window = self.config.window.value();
        if self.baseline.is_none() && valid_hfds.len() >= window {
            // In bounds: the guard above proved `len >= window`.
            self.baseline = Some(median(valid_hfds.get(..window).unwrap_or_default()));
        }
        let Some(baseline) = self.baseline else {
            return Vec::new();
        };
        if valid_hfds.len() < window {
            return Vec::new();
        }
        let current = median(
            valid_hfds
                .get(valid_hfds.len().saturating_sub(window)..)
                .unwrap_or_default(),
        );
        let degraded = current > baseline * self.config.degrade_ratio.value();

        let mut events = Vec::new();
        match (self.episode, degraded) {
            (false, true) => {
                let cooling_down = self.cooldown_until.is_some_and(|until| now < until);
                if !cooling_down {
                    events.push(WatchEvent::Degraded {
                        baseline_hfd: baseline,
                        current_hfd: current,
                    });
                    self.episode = true;
                    // Unreachable overflow degrades to an already-elapsed
                    // cooldown rather than a panic.
                    self.cooldown_until =
                        Some(now.checked_add(self.config.cooldown).unwrap_or(now));
                }
            }
            (true, false) => {
                // Recovery ends the episode silently.
                self.episode = false;
            }
            (true, true) | (false, false) => {}
        }
        events
    }
}

/// Median of a non-empty slice (upper median for even lengths).
fn median(values: &[f64]) -> f64 {
    if values.is_empty() {
        // Callers guarantee non-empty (window >= 1); NaN poisons the
        // comparison conspicuously instead of panicking.
        return f64::NAN;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    // `len / 2` is in bounds for the non-empty slice checked above.
    sorted.get(sorted.len() / 2).copied().unwrap_or(f64::NAN)
}

/// Spawn the watch task. `guiding_train_id` / `guiding_focusers`
/// scope the focus events it follows to those that involved the
/// guiding train, and tell its own focus from one of a focuser it
/// shares.
pub fn spawn(
    client: Arc<dyn rp_guider::GuiderClient>,
    event_bus: Arc<EventBus>,
    config: FocusWatchConfig,
    guiding_train_id: Option<String>,
    guiding_focusers: GuidingFocusers,
) -> tokio::task::JoinHandle<()> {
    let mut core = WatchCore::new(config);
    let mut bus_rx = event_bus.subscribe();
    tokio::spawn(async move {
        debug!("guide focus watch started");
        loop {
            tokio::select! {
                () = tokio::time::sleep(config.poll_interval) => {
                    let (guiding, frames) = match client.guiding_metrics().await {
                        Ok(metrics) => {
                            core.under_epoch(&metrics.epoch);
                            let frames: Vec<ObservedFrame> = metrics
                                .frames
                                .iter()
                                .map(|f| ObservedFrame {
                                    frame: f.frame,
                                    hfd: f.hfd.filter(|_| !f.star_lost),
                                })
                                .collect();
                            (metrics.guiding, frames)
                        }
                        Err(e) => {
                            debug!(error = %e, "guide focus watch: metrics unavailable");
                            continue;
                        }
                    };
                    for event in core.observe(guiding, &frames, Instant::now()) {
                        // The payload names the guiding train (null
                        // without one) so an orchestrator trigger can
                        // address the responding focus rig-agnostically.
                        let WatchEvent::Degraded { baseline_hfd, current_hfd } = event;
                        debug!(baseline_hfd, current_hfd, "guide focus degraded");
                        event_bus.emit(
                            "guide_focus_degraded",
                            serde_json::json!({
                                "train_id": guiding_train_id,
                                "baseline_hfd": baseline_hfd,
                                "current_hfd": current_hfd,
                                "window": config.window.value(),
                            }),
                        );
                    }
                }
                envelope = bus_rx.recv() => {
                    match envelope {
                        Ok(envelope) => {
                            if let Some(signal) = focus_signal(
                                &envelope.event,
                                &envelope.payload,
                                guiding_train_id.as_deref(),
                                &guiding_focusers,
                            ) {
                                core.on_focus(signal, Instant::now());
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                            debug!("guide focus watch lagged {n} events");
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }
    })
}

/// The focus event of rp's bracket an envelope is, when the watch
/// follows it. A `focus_started` counts when its `train_id` is the
/// guiding train or its `focuser_id` one of the guiding train's
/// focusers. A `focus_complete` always counts: it re-arms when it was
/// the guiding train's own focus — its own `train_id` or a `steps`
/// entry's `run_train_id` naming the guiding train, or its own or a
/// `steps` entry's `focuser_id` naming a focuser no imaging train
/// holds — and otherwise marks when it moved a focuser the guiding
/// train shares with an imaging train. A `focus_failed` always counts;
/// [`WatchCore::on_focus`] acts on it only for the focus it holds.
fn focus_signal(
    event: &str,
    payload: &serde_json::Value,
    guiding_train_id: Option<&str>,
    focusers: &GuidingFocusers,
) -> Option<FocusSignal> {
    let names_guiding_train = |entry: &serde_json::Value| {
        guiding_train_id.is_some_and(|id| {
            entry["train_id"].as_str() == Some(id) || entry["run_train_id"].as_str() == Some(id)
        })
    };
    let moves_one_of = |entry: &serde_json::Value, ids: &[String]| {
        entry["focuser_id"]
            .as_str()
            .is_some_and(|f| ids.iter().any(|id| id == f))
    };
    let train_id = payload["train_id"].as_str().unwrap_or_default().to_string();
    match event {
        "focus_started" => (names_guiding_train(payload)
            || moves_one_of(payload, &focusers.own)
            || moves_one_of(payload, &focusers.shared))
        .then_some(FocusSignal::Started { train_id }),
        "focus_complete" => {
            let steps = payload["steps"].as_array().map_or(&[][..], Vec::as_slice);
            let entries = || std::iter::once(payload).chain(steps);
            let completion = if entries()
                .any(|entry| names_guiding_train(entry) || moves_one_of(entry, &focusers.own))
            {
                Completion::Rearms
            } else if entries().any(|entry| moves_one_of(entry, &focusers.shared)) {
                Completion::Marks
            } else {
                Completion::Leaves
            };
            Some(FocusSignal::Completed {
                train_id,
                completion,
            })
        }
        "focus_failed" => Some(FocusSignal::Failed {
            train_id,
            cancelled: payload["cancelled"].as_bool().unwrap_or(false),
        }),
        _ => None,
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::time::Duration;

    use super::*;

    fn config(window: i64, ratio: f64, cooldown: Duration) -> FocusWatchConfig {
        serde_json::from_value(serde_json::json!({
            "window": window,
            "degrade_ratio": ratio,
            "cooldown": format!("{}ms", cooldown.as_millis()),
        }))
        .unwrap()
    }

    const BASELINE: [f64; 3] = [2.0, 2.0, 2.0];
    const DEGRADED: [f64; 6] = [2.0, 2.0, 2.0, 3.0, 3.0, 3.0];

    /// A metrics window of `hfds`, numbered from 1.
    fn frames(hfds: &[f64]) -> Vec<ObservedFrame> {
        numbered(1, hfds)
    }

    /// A metrics window of `hfds`, numbered from `first`.
    fn numbered(first: u64, hfds: &[f64]) -> Vec<ObservedFrame> {
        (first..)
            .zip(hfds)
            .map(|(frame, hfd)| ObservedFrame {
                frame,
                hfd: Some(*hfd),
            })
            .collect()
    }

    fn started(train_id: &str) -> FocusSignal {
        FocusSignal::Started {
            train_id: train_id.to_string(),
        }
    }

    fn failed(train_id: &str, cancelled: bool) -> FocusSignal {
        FocusSignal::Failed {
            train_id: train_id.to_string(),
            cancelled,
        }
    }

    /// A core with a baseline of 2.0 whose degraded event has fired at
    /// `t0`.
    fn fired(cooldown: Duration, t0: Instant) -> WatchCore {
        let mut core = WatchCore::new(config(3, 1.25, cooldown));
        assert_eq!(
            core.observe(true, &frames(&BASELINE), t0),
            Vec::<WatchEvent>::new()
        );
        assert_eq!(core.observe(true, &frames(&DEGRADED), t0).len(), 1);
        core
    }

    #[test]
    fn a_degrading_trend_fires_once_per_episode() {
        let mut core = WatchCore::new(config(3, 1.25, Duration::from_mins(10)));
        let t0 = Instant::now();

        // Baseline forms from the first window; stable trend is quiet.
        assert_eq!(
            core.observe(true, &frames(&BASELINE), t0),
            Vec::<WatchEvent>::new()
        );
        assert_eq!(
            core.observe(true, &frames(&[2.0, 2.0, 2.0, 2.1]), t0),
            Vec::<WatchEvent>::new()
        );

        // Trailing median 3.0 > 2.0 × 1.25 → one degraded event.
        let events = core.observe(true, &frames(&DEGRADED), t0 + Duration::from_secs(1));
        assert_eq!(
            events,
            vec![WatchEvent::Degraded {
                baseline_hfd: 2.0,
                current_hfd: 3.0
            }]
        );

        // Still degraded, however long: silent while the episode is open.
        for secs in [5, 60, 3600] {
            assert_eq!(
                core.observe(true, &frames(&DEGRADED), t0 + Duration::from_secs(secs)),
                Vec::<WatchEvent>::new()
            );
        }
    }

    #[test]
    fn recovery_ends_the_episode_silently_and_cooldown_gates_the_next_fire() {
        let cooldown = Duration::from_mins(1);
        let t0 = Instant::now();
        let mut core = fired(cooldown, t0);

        // Recovery: silent.
        let recovered = [2.0, 2.0, 2.0, 3.0, 3.0, 3.0, 2.0, 2.0, 2.0];
        assert_eq!(
            core.observe(true, &frames(&recovered), t0 + Duration::from_secs(5)),
            Vec::<WatchEvent>::new()
        );

        // Degrading again inside the cooldown: still silent.
        assert_eq!(
            core.observe(true, &frames(&DEGRADED), t0 + Duration::from_secs(10)),
            Vec::<WatchEvent>::new()
        );

        // Past the cooldown: fires again.
        assert_eq!(
            core.observe(
                true,
                &frames(&DEGRADED),
                t0 + cooldown + Duration::from_secs(1)
            )
            .len(),
            1
        );
    }

    #[test]
    fn rearm_clears_the_cooldown_so_a_fresh_baseline_can_fire() {
        let t0 = Instant::now();
        let mut core = fired(Duration::from_hours(1), t0);

        // A refocus re-arms; the new baseline degrading again fires
        // immediately — the old episode's cooldown must not linger.
        core.rearm();
        assert_eq!(
            core.observe(true, &frames(&BASELINE), t0 + Duration::from_secs(1)),
            Vec::<WatchEvent>::new()
        );
        assert_eq!(
            core.observe(true, &frames(&DEGRADED), t0 + Duration::from_secs(2))
                .len(),
            1
        );
    }

    #[test]
    fn not_guiding_resets_the_baseline() {
        let mut core = WatchCore::new(config(3, 1.25, Duration::from_mins(10)));
        let t0 = Instant::now();
        assert_eq!(
            core.observe(true, &frames(&BASELINE), t0),
            Vec::<WatchEvent>::new()
        );
        assert_eq!(core.observe(false, &[], t0), Vec::<WatchEvent>::new());
        // Fresh baseline derives from the new frames — 3.0 is now
        // normal, not degraded.
        assert_eq!(
            core.observe(true, &frames(&[3.0, 3.0, 3.0]), t0),
            Vec::<WatchEvent>::new()
        );
        assert_eq!(
            core.observe(true, &frames(&[3.0, 3.0, 3.0, 3.2, 3.2, 3.2]), t0),
            Vec::<WatchEvent>::new()
        );
    }

    /// Inside a focus of the guiding train a stop of guiding leaves the
    /// watch as it is: the baseline and the open episode stand.
    #[test]
    fn a_stop_of_guiding_inside_a_focus_of_the_guiding_train_holds_the_watch() {
        let t0 = Instant::now();
        let mut core = fired(Duration::from_mins(10), t0);
        core.on_focus(started("guide"), t0);
        assert_eq!(core.observe(false, &[], t0), Vec::<WatchEvent>::new());

        // Guiding again on the same stars, still degraded: the episode is
        // still open, so nothing fires, and the baseline is still 2.0.
        assert_eq!(
            core.observe(true, &frames(&DEGRADED), t0),
            Vec::<WatchEvent>::new()
        );
        assert_eq!(core.baseline, Some(2.0));
    }

    #[test]
    fn a_focus_complete_rearms_and_ends_the_hold() {
        let t0 = Instant::now();
        let mut core = fired(Duration::from_hours(1), t0);
        core.on_focus(started("guide"), t0);
        core.on_focus(
            FocusSignal::Completed {
                train_id: "guide".to_string(),
                completion: Completion::Rearms,
            },
            t0,
        );
        assert_eq!(core.baseline, None);
        assert_eq!(core.focus, None);

        // Out of the focus, a stop of guiding re-arms again.
        assert_eq!(
            core.observe(true, &frames(&BASELINE), t0),
            Vec::<WatchEvent>::new()
        );
        assert_eq!(core.observe(false, &[], t0), Vec::<WatchEvent>::new());
        assert_eq!(core.baseline, None);
    }

    #[test]
    fn a_cancelled_focus_failed_rearms() {
        let t0 = Instant::now();
        let mut core = fired(Duration::from_hours(1), t0);
        core.on_focus(started("guide"), t0);
        core.on_focus(failed("guide", true), t0);
        assert_eq!(core.baseline, None);
        assert_eq!(core.focus, None);
        assert_eq!(
            core.observe(true, &frames(&BASELINE), t0),
            Vec::<WatchEvent>::new()
        );
        assert_eq!(
            core.observe(true, &frames(&DEGRADED), t0).len(),
            1,
            "no cooldown left"
        );
    }

    /// A failed focus keeps the reference from before the degradation,
    /// closes the episode and starts the cooldown from the failure: a
    /// trend still degraded once it has passed fires again.
    #[test]
    fn any_other_focus_failed_keeps_the_baseline_and_restarts_the_cooldown() {
        let cooldown = Duration::from_mins(10);
        let t0 = Instant::now();
        let mut core = fired(cooldown, t0);
        core.on_focus(started("guide"), t0);
        // The walk outlasts the cooldown it started under.
        let failed_at = t0 + Duration::from_mins(15);
        core.on_focus(failed("guide", false), failed_at);
        assert_eq!(core.baseline, Some(2.0));
        assert_eq!(core.focus, None);

        assert_eq!(
            core.observe(true, &frames(&DEGRADED), failed_at + Duration::from_mins(5)),
            Vec::<WatchEvent>::new(),
            "the cooldown runs from the failure"
        );
        assert_eq!(
            core.observe(
                true,
                &frames(&DEGRADED),
                failed_at + cooldown + Duration::from_secs(1)
            ),
            vec![WatchEvent::Degraded {
                baseline_hfd: 2.0,
                current_hfd: 3.0
            }]
        );
    }

    /// A `focus_failed` of a focus the watch does not hold changes nothing.
    #[test]
    fn a_focus_failed_of_another_focus_changes_nothing() {
        let t0 = Instant::now();
        let mut core = fired(Duration::from_hours(1), t0);
        core.on_focus(failed("main", false), t0 + Duration::from_hours(2));
        assert_eq!(core.baseline, Some(2.0));
        assert_eq!(
            core.observe(true, &frames(&DEGRADED), t0 + Duration::from_hours(2)),
            Vec::<WatchEvent>::new(),
            "the episode is still open"
        );

        core.on_focus(started("guide"), t0);
        core.on_focus(failed("main", true), t0);
        assert_eq!(core.focus.as_deref(), Some("guide"), "the hold stands");
    }

    #[test]
    fn a_new_epoch_rearms_the_watch_and_the_same_one_does_not() {
        let mut core = WatchCore::new(config(3, 1.25, Duration::from_mins(10)));
        let t0 = Instant::now();
        core.under_epoch("run-1");
        core.observe(true, &frames(&BASELINE), t0);

        // The same run: the baseline of 2.0 stands, and 3.0 degrades it.
        core.under_epoch("run-1");
        let events = core.observe(true, &frames(&DEGRADED), t0);
        assert_eq!(
            events,
            vec![WatchEvent::Degraded {
                baseline_hfd: 2.0,
                current_hfd: 3.0
            }]
        );

        // A restarted guider: 3.0 is the new run's baseline, and the
        // cooldown of the run before does not hold a fire against it.
        core.under_epoch("run-2");
        assert_eq!(
            core.observe(true, &frames(&[3.0, 3.0, 3.0]), t0),
            Vec::<WatchEvent>::new()
        );
        let events = core.observe(true, &frames(&[3.0, 3.0, 3.0, 4.5, 4.5, 4.5]), t0);
        assert_eq!(
            events,
            vec![WatchEvent::Degraded {
                baseline_hfd: 3.0,
                current_hfd: 4.5
            }]
        );
    }

    /// The imaging train's focus of the shared focuser, after a baseline
    /// of 2.0 from frames 1–3: the guider is paused for the sweep, whose
    /// defocused frames 4–9 stay in the window after guiding resumes.
    fn after_a_focus_of_the_shared_focuser(core: &mut WatchCore, t0: Instant) {
        assert_eq!(
            core.observe(true, &frames(&BASELINE), t0),
            Vec::<WatchEvent>::new()
        );
        core.on_focus(started("main"), t0);
        assert_eq!(core.observe(false, &[], t0), Vec::<WatchEvent>::new());
        core.on_focus(
            FocusSignal::Completed {
                train_id: "main".to_string(),
                completion: Completion::Marks,
            },
            t0,
        );
        assert_eq!(core.focus, None, "the completion ends the hold");
        assert_eq!(
            core.observe(
                true,
                &frames(&[2.0, 2.0, 2.0, 6.0, 6.0, 6.0, 6.0, 6.0, 6.0]),
                t0
            ),
            Vec::<WatchEvent>::new(),
            "the sweep's frames are marked off, not read as a degradation"
        );
    }

    #[test]
    fn a_focus_of_the_shared_focuser_keeps_the_baseline_and_judges_the_frames_after_it() {
        let t0 = Instant::now();
        let mut core = WatchCore::new(config(3, 1.25, Duration::from_mins(10)));
        after_a_focus_of_the_shared_focuser(&mut core, t0);

        // The guide path the focus brought back: quiet, on the old baseline.
        let mut window = frames(&[2.0, 2.0, 2.0, 6.0, 6.0, 6.0, 6.0, 6.0, 6.0]);
        window.extend(numbered(10, &[2.1, 2.1, 2.1]));
        assert_eq!(core.observe(true, &window, t0), Vec::<WatchEvent>::new());
        assert_eq!(core.baseline, Some(2.0));
    }

    #[test]
    fn a_guide_path_the_shared_focus_left_soft_degrades_against_the_baseline_from_before_it() {
        let t0 = Instant::now();
        let mut core = WatchCore::new(config(3, 1.25, Duration::from_mins(10)));
        after_a_focus_of_the_shared_focuser(&mut core, t0);

        let mut window = frames(&[2.0, 2.0, 2.0, 6.0, 6.0, 6.0, 6.0, 6.0, 6.0]);
        window.extend(numbered(10, &[3.0, 3.0, 3.0]));
        assert_eq!(
            core.observe(true, &window, t0),
            vec![WatchEvent::Degraded {
                baseline_hfd: 2.0,
                current_hfd: 3.0
            }]
        );
    }

    /// The baseline and the open episode stand.
    #[test]
    fn a_focus_of_the_shared_focuser_keeps_the_open_episode() {
        let t0 = Instant::now();
        let mut core = fired(Duration::from_mins(10), t0);
        core.on_focus(
            FocusSignal::Completed {
                train_id: "main".to_string(),
                completion: Completion::Marks,
            },
            t0,
        );
        let mut window = frames(&DEGRADED);
        window.extend(numbered(7, &[3.0, 3.0, 3.0]));
        assert_eq!(
            core.observe(true, &frames(&DEGRADED), t0),
            Vec::<WatchEvent>::new()
        );
        assert_eq!(
            core.observe(true, &window, t0 + Duration::from_hours(1)),
            Vec::<WatchEvent>::new(),
            "the episode is still open"
        );
        assert_eq!(core.baseline, Some(2.0));
    }

    /// The cooldown of the event before the focus stands: a recovery
    /// after it, and a degradation inside the cooldown, stay quiet until
    /// the cooldown has passed.
    #[test]
    fn a_focus_of_the_shared_focuser_keeps_the_cooldown() {
        let cooldown = Duration::from_mins(10);
        let t0 = Instant::now();
        let mut core = fired(cooldown, t0);
        core.on_focus(
            FocusSignal::Completed {
                train_id: "main".to_string(),
                completion: Completion::Marks,
            },
            t0,
        );
        // The mark falls at frame 6; frames 7–9 recover, closing the
        // episode, and frames 10–12 degrade again.
        assert_eq!(
            core.observe(true, &frames(&DEGRADED), t0),
            Vec::<WatchEvent>::new()
        );
        let mut recovered = frames(&DEGRADED);
        recovered.extend(numbered(7, &[2.0, 2.0, 2.0]));
        assert_eq!(
            core.observe(true, &recovered, t0 + Duration::from_mins(1)),
            Vec::<WatchEvent>::new()
        );
        let mut degraded = recovered.clone();
        degraded.extend(numbered(10, &[3.0, 3.0, 3.0]));
        assert_eq!(
            core.observe(true, &degraded, t0 + Duration::from_mins(2)),
            Vec::<WatchEvent>::new(),
            "inside the cooldown of the event before the focus"
        );
        assert_eq!(
            core.observe(true, &degraded, t0 + cooldown + Duration::from_secs(1)),
            vec![WatchEvent::Degraded {
                baseline_hfd: 2.0,
                current_hfd: 3.0
            }]
        );
    }

    /// A restarted guider counts its frames anew, so a re-arm drops the
    /// mark: the new run's frames form a baseline although their numbers
    /// lie below it.
    #[test]
    fn a_rearm_drops_the_mark() {
        let t0 = Instant::now();
        let mut core = WatchCore::new(config(3, 1.25, Duration::from_mins(10)));
        core.under_epoch("run-1");
        after_a_focus_of_the_shared_focuser(&mut core, t0);
        core.under_epoch("run-2");
        assert_eq!(
            core.observe(true, &frames(&BASELINE), t0),
            Vec::<WatchEvent>::new()
        );
        assert_eq!(core.baseline, Some(2.0));
    }

    /// A focus that moved nothing of the guiding train leaves the watch
    /// as it was.
    #[test]
    fn a_focus_of_another_train_leaves_the_watch() {
        let t0 = Instant::now();
        let mut core = fired(Duration::from_hours(1), t0);
        core.on_focus(
            FocusSignal::Completed {
                train_id: "wide".to_string(),
                completion: Completion::Leaves,
            },
            t0,
        );
        assert_eq!(core.baseline, Some(2.0));
        assert_eq!(
            core.observe(true, &frames(&DEGRADED), t0),
            Vec::<WatchEvent>::new(),
            "the episode is still open"
        );
    }

    /// The reference rig's guiding train: its own `guide-focuser` behind
    /// `main-focuser`, which the imaging train holds.
    fn reference_focusers() -> GuidingFocusers {
        GuidingFocusers {
            own: vec!["guide-focuser".to_string()],
            shared: vec!["main-focuser".to_string()],
        }
    }

    /// The guiding train's own focuser behind the shared one, as on the
    /// reference rig; no guiding train, no focusers.
    #[test]
    fn the_guiding_focusers_split_into_its_own_and_the_shared() {
        let equipment: crate::config::EquipmentConfig = serde_json::from_value(serde_json::json!({
            "cameras": [
                {"id": "main-cam", "alpaca_url": "http://x"},
                {"id": "guide-cam", "alpaca_url": "http://x"}
            ],
            "focusers": [
                {"id": "main-focuser", "alpaca_url": "http://x"},
                {"id": "guide-focuser", "alpaca_url": "http://x"}
            ],
            "mount": {"alpaca_url": "http://x", "guiding": {"url": "http://x"}},
            "optical_trains": [
                {"id": "main", "devices": ["main-focuser", "main-cam"]},
                {"id": "guide", "purpose": "guiding",
                 "devices": ["main-focuser", "guide-focuser", "guide-cam"]}
            ]
        }))
        .unwrap();
        let trains = crate::equipment::trains::TrainModel::try_from_equipment(&equipment).unwrap();
        let focusers = GuidingFocusers::of(&trains);
        assert_eq!(focusers.own, ["guide-focuser"]);
        assert_eq!(focusers.shared, ["main-focuser"]);

        let none = GuidingFocusers::of(&crate::equipment::trains::TrainModel::default());
        assert!(none.own.is_empty() && none.shared.is_empty());
    }

    #[test]
    fn focus_signals_follow_the_guiding_train_and_its_focusers() {
        let focusers = reference_focusers();
        let signal = |event: &str, payload: serde_json::Value| {
            focus_signal(event, &payload, Some("guide"), &focusers)
        };
        let completed = |train_id: &str, completion: Completion| {
            Some(FocusSignal::Completed {
                train_id: train_id.to_string(),
                completion,
            })
        };

        // focus_started: the guiding train, or one of its focusers, its
        // own or the shared one.
        assert_eq!(
            signal("focus_started", serde_json::json!({ "train_id": "guide" })),
            Some(started("guide"))
        );
        for focuser in ["guide-focuser", "main-focuser"] {
            assert_eq!(
                signal(
                    "focus_started",
                    serde_json::json!({ "train_id": "main", "focuser_id": focuser })
                ),
                Some(started("main")),
                "{focuser}"
            );
        }
        assert_eq!(
            signal(
                "focus_started",
                serde_json::json!({ "train_id": "wide", "focuser_id": "wide-focuser" })
            ),
            None
        );

        // focus_complete: re-arms for the guiding train's own focus,
        // marks for a focus of the shared focuser, and leaves the watch
        // for any other.
        for (payload, completion) in [
            (
                serde_json::json!({ "train_id": "guide" }),
                Completion::Rearms,
            ),
            (
                serde_json::json!({ "train_id": "main", "focuser_id": "guide-focuser" }),
                Completion::Rearms,
            ),
            (
                serde_json::json!({ "train_id": "main", "focuser_id": "main-focuser", "steps": [
                    { "run_train_id": "guide", "focuser_id": "guide-focuser" }
                ] }),
                Completion::Rearms,
            ),
            (
                serde_json::json!({ "train_id": "main", "focuser_id": "main-focuser" }),
                Completion::Marks,
            ),
            (
                serde_json::json!({ "train_id": "main", "steps": [
                    { "run_train_id": "main", "focuser_id": "main-focuser" }
                ] }),
                Completion::Marks,
            ),
            (
                serde_json::json!({ "train_id": "wide", "focuser_id": "wide-focuser" }),
                Completion::Leaves,
            ),
        ] {
            let train_id = payload["train_id"].as_str().unwrap().to_string();
            assert_eq!(
                signal("focus_complete", payload.clone()),
                completed(&train_id, completion),
                "{payload}"
            );
        }

        // focus_failed carries its train and whether it was cancelled.
        assert_eq!(
            signal(
                "focus_failed",
                serde_json::json!({ "train_id": "guide", "cancelled": true })
            ),
            Some(failed("guide", true))
        );
        assert_eq!(
            signal(
                "focus_failed",
                serde_json::json!({ "train_id": "guide", "cancelled": false })
            ),
            Some(failed("guide", false))
        );

        // No other event is a focus signal.
        assert_eq!(signal("exposure_complete", serde_json::json!({})), None);
        assert_eq!(
            signal(
                "refocus_complete",
                serde_json::json!({ "train_id": "guide" })
            ),
            None
        );
    }
}
