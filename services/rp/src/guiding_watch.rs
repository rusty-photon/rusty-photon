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
//! `(guiding, valid HFDs, now)` observations and the focus events of
//! rp's bracket, so the thresholds and the re-arm rules are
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

/// A focus event of rp's bracket that concerns the guiding train, as
/// [`focus_signal`] reads it off the bus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FocusSignal {
    /// A `focus_started` of the guiding train or of one of its
    /// focusers: a focus of the guiding train runs, named by the
    /// call's `train_id`.
    Started { train_id: String },
    /// A `focus_complete`. `rearms` when it involved the guiding train
    /// or moved one of its focusers.
    Completed { train_id: String, rearms: bool },
    /// A `focus_failed`, and whether its call was cancelled.
    Failed { train_id: String, cancelled: bool },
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

    /// Drop the baseline, any open episode, and the cooldown — a
    /// fresh focus (or a new guide run) is a fresh reference, and a
    /// trend degrading against it deserves a fresh event rather than
    /// suppression left over from the previous episode.
    pub const fn rearm(&mut self) {
        self.baseline = None;
        self.episode = false;
        self.cooldown_until = None;
    }

    /// One focus event of the bracket. A focus of the guiding train
    /// holds the watch through the stop of guiding its sweep through
    /// the guide camera takes; its `focus_complete` re-arms, as does
    /// the `focus_failed` of a cancelled call, which leaves guiding
    /// stopped. Any other `focus_failed` keeps the baseline, closes the
    /// episode and starts the cooldown again from `now`, so a trend
    /// still degraded once it has passed fires again.
    pub fn on_focus(&mut self, signal: FocusSignal, now: Instant) {
        match signal {
            FocusSignal::Started { train_id } => {
                debug!(%train_id, "guide focus watch held: a focus of the guiding train runs");
                self.focus = Some(train_id);
            }
            FocusSignal::Completed { train_id, rearms } => {
                if self.focus.as_deref() == Some(train_id.as_str()) {
                    self.focus = None;
                }
                if rearms {
                    debug!(%train_id, "guide focus watch re-armed: a focus completed");
                    self.rearm();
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

    /// One observation: `valid_hfds` are the metrics ring's valid
    /// HFDs (no star-lost, no null), oldest first. Returns the events
    /// to emit.
    pub fn observe(&mut self, guiding: bool, valid_hfds: &[f64], now: Instant) -> Vec<WatchEvent> {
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
/// guiding train.
pub fn spawn(
    client: Arc<dyn rp_guider::GuiderClient>,
    event_bus: Arc<EventBus>,
    config: FocusWatchConfig,
    guiding_train_id: Option<String>,
    guiding_focusers: Vec<String>,
) -> tokio::task::JoinHandle<()> {
    let mut core = WatchCore::new(config);
    let mut bus_rx = event_bus.subscribe();
    tokio::spawn(async move {
        debug!("guide focus watch started");
        loop {
            tokio::select! {
                () = tokio::time::sleep(config.poll_interval) => {
                    let (guiding, valid) = match client.guiding_metrics().await {
                        Ok(metrics) => {
                            core.under_epoch(&metrics.epoch);
                            let valid: Vec<f64> = metrics
                                .frames
                                .iter()
                                .filter(|f| !f.star_lost)
                                .filter_map(|f| f.hfd)
                                .collect();
                            (metrics.guiding, valid)
                        }
                        Err(e) => {
                            debug!(error = %e, "guide focus watch: metrics unavailable");
                            continue;
                        }
                    };
                    for event in core.observe(guiding, &valid, Instant::now()) {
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
/// focusers. A `focus_complete` always counts, re-arming when it
/// involved the guiding train or moved one of its focusers — its own
/// `train_id` / `focuser_id`, or any entry of its `steps` by
/// `run_train_id` / `focuser_id` (a shared guiding-member focuser swept
/// in an imaging train changes the guide focus just the same). A
/// `focus_failed` always counts; [`WatchCore::on_focus`] acts on it only
/// for the focus it holds.
fn focus_signal(
    event: &str,
    payload: &serde_json::Value,
    guiding_train_id: Option<&str>,
    guiding_focusers: &[String],
) -> Option<FocusSignal> {
    let touches_guiding = |entry: &serde_json::Value| {
        let train_matches = guiding_train_id.is_some_and(|id| {
            entry["train_id"].as_str() == Some(id) || entry["run_train_id"].as_str() == Some(id)
        });
        let focuser_matches = entry["focuser_id"]
            .as_str()
            .is_some_and(|f| guiding_focusers.iter().any(|g| g == f));
        train_matches || focuser_matches
    };
    let train_id = payload["train_id"].as_str().unwrap_or_default().to_string();
    match event {
        "focus_started" => touches_guiding(payload).then_some(FocusSignal::Started { train_id }),
        "focus_complete" => {
            let rearms = touches_guiding(payload)
                || payload["steps"]
                    .as_array()
                    .is_some_and(|steps| steps.iter().any(touches_guiding));
            Some(FocusSignal::Completed { train_id, rearms })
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
        assert_eq!(core.observe(true, &BASELINE, t0), Vec::<WatchEvent>::new());
        assert_eq!(core.observe(true, &DEGRADED, t0).len(), 1);
        core
    }

    #[test]
    fn a_degrading_trend_fires_once_per_episode() {
        let mut core = WatchCore::new(config(3, 1.25, Duration::from_mins(10)));
        let t0 = Instant::now();

        // Baseline forms from the first window; stable trend is quiet.
        assert_eq!(core.observe(true, &BASELINE, t0), Vec::<WatchEvent>::new());
        assert_eq!(
            core.observe(true, &[2.0, 2.0, 2.0, 2.1], t0),
            Vec::<WatchEvent>::new()
        );

        // Trailing median 3.0 > 2.0 × 1.25 → one degraded event.
        let events = core.observe(true, &DEGRADED, t0 + Duration::from_secs(1));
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
                core.observe(true, &DEGRADED, t0 + Duration::from_secs(secs)),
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
            core.observe(true, &recovered, t0 + Duration::from_secs(5)),
            Vec::<WatchEvent>::new()
        );

        // Degrading again inside the cooldown: still silent.
        assert_eq!(
            core.observe(true, &DEGRADED, t0 + Duration::from_secs(10)),
            Vec::<WatchEvent>::new()
        );

        // Past the cooldown: fires again.
        assert_eq!(
            core.observe(true, &DEGRADED, t0 + cooldown + Duration::from_secs(1))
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
            core.observe(true, &BASELINE, t0 + Duration::from_secs(1)),
            Vec::<WatchEvent>::new()
        );
        assert_eq!(
            core.observe(true, &DEGRADED, t0 + Duration::from_secs(2))
                .len(),
            1
        );
    }

    #[test]
    fn not_guiding_resets_the_baseline() {
        let mut core = WatchCore::new(config(3, 1.25, Duration::from_mins(10)));
        let t0 = Instant::now();
        assert_eq!(core.observe(true, &BASELINE, t0), Vec::<WatchEvent>::new());
        assert_eq!(core.observe(false, &[], t0), Vec::<WatchEvent>::new());
        // Fresh baseline derives from the new frames — 3.0 is now
        // normal, not degraded.
        assert_eq!(
            core.observe(true, &[3.0, 3.0, 3.0], t0),
            Vec::<WatchEvent>::new()
        );
        assert_eq!(
            core.observe(true, &[3.0, 3.0, 3.0, 3.2, 3.2, 3.2], t0),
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
        assert_eq!(core.observe(true, &DEGRADED, t0), Vec::<WatchEvent>::new());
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
                rearms: true,
            },
            t0,
        );
        assert_eq!(core.baseline, None);
        assert_eq!(core.focus, None);

        // Out of the focus, a stop of guiding re-arms again.
        assert_eq!(core.observe(true, &BASELINE, t0), Vec::<WatchEvent>::new());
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
        assert_eq!(core.observe(true, &BASELINE, t0), Vec::<WatchEvent>::new());
        assert_eq!(
            core.observe(true, &DEGRADED, t0).len(),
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
            core.observe(true, &DEGRADED, failed_at + Duration::from_mins(5)),
            Vec::<WatchEvent>::new(),
            "the cooldown runs from the failure"
        );
        assert_eq!(
            core.observe(
                true,
                &DEGRADED,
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
            core.observe(true, &DEGRADED, t0 + Duration::from_hours(2)),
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
        core.observe(true, &BASELINE, t0);

        // The same run: the baseline of 2.0 stands, and 3.0 degrades it.
        core.under_epoch("run-1");
        let events = core.observe(true, &DEGRADED, t0);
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
            core.observe(true, &[3.0, 3.0, 3.0], t0),
            Vec::<WatchEvent>::new()
        );
        let events = core.observe(true, &[3.0, 3.0, 3.0, 4.5, 4.5, 4.5], t0);
        assert_eq!(
            events,
            vec![WatchEvent::Degraded {
                baseline_hfd: 3.0,
                current_hfd: 4.5
            }]
        );
    }

    #[test]
    fn focus_signals_follow_the_guiding_train_and_its_focusers() {
        let focusers = vec!["guide-focuser".to_string()];
        let signal = |event: &str, payload: serde_json::Value| {
            focus_signal(event, &payload, Some("guide"), &focusers)
        };
        let completed = |train_id: &str, rearms: bool| {
            Some(FocusSignal::Completed {
                train_id: train_id.to_string(),
                rearms,
            })
        };

        // focus_started: the guiding train, or one of its focusers.
        assert_eq!(
            signal("focus_started", serde_json::json!({ "train_id": "guide" })),
            Some(started("guide"))
        );
        assert_eq!(
            signal(
                "focus_started",
                serde_json::json!({ "train_id": "main", "focuser_id": "guide-focuser" })
            ),
            Some(started("main"))
        );
        assert_eq!(
            signal(
                "focus_started",
                serde_json::json!({ "train_id": "main", "focuser_id": "main-focuser" })
            ),
            None
        );

        // focus_complete: re-arms for the guiding train, one of its
        // focusers, or a step that names either.
        for (payload, rearms) in [
            (serde_json::json!({ "train_id": "guide" }), true),
            (
                serde_json::json!({ "train_id": "main", "focuser_id": "guide-focuser" }),
                true,
            ),
            (
                serde_json::json!({ "train_id": "main", "focuser_id": "main-focuser" }),
                false,
            ),
            (
                serde_json::json!({ "train_id": "main", "focuser_id": "main-focuser", "steps": [
                    { "run_train_id": "main", "focuser_id": "guide-focuser" }
                ] }),
                true,
            ),
            (
                serde_json::json!({ "train_id": "main", "focuser_id": "main-focuser", "steps": [
                    { "run_train_id": "guide", "focuser_id": "other" }
                ] }),
                true,
            ),
            (
                serde_json::json!({ "train_id": "main", "focuser_id": "main-focuser", "steps": [
                    { "run_train_id": "main", "focuser_id": "main-focuser" }
                ] }),
                false,
            ),
        ] {
            let train_id = payload["train_id"].as_str().unwrap().to_string();
            assert_eq!(
                signal("focus_complete", payload.clone()),
                completed(&train_id, rearms),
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
