//! A session's end runs (design § Night Schedule → A night, step 7,
//! sub-step 1).
//!
//! The end of a session the night started runs the configured end runs
//! before it warms the cameras: each starts in turn under the night's
//! lease and the session id `night-<date>-end-<n>`, the schedule's hold
//! of the run slot handed to it and taken back once it has ended, and the
//! night's date in its document's `night` parameter when it declares one.
//! The night's panel flats are such a run.

use std::time::Duration;

use jiff::Timestamp;
use tracing::{debug, info, warn};

use super::dawn::later;
use super::schedule::{until, RunSlot, Schedule, INITIAL_BACKOFF, MAX_BACKOFF};
use super::state::NightState;
use crate::engine::{Clock, ToolClient};
use crate::runs::StartRefused;

/// How often the end looks whether its end run has ended.
const END_RUN_POLL: Duration = Duration::from_secs(5);
/// How long the end waits for an end run it stopped to end.
const STOPPED_END_RUN_WAIT: Duration = Duration::from_mins(10);

/// The session id of the end run at `index`. It carries `end-`, so no
/// night's run is ever taken for it, whose id ends in its bare index.
fn session_id(night: &NightState, index: usize) -> String {
    format!("night-{}-end-{index}", night.night)
}

impl<C: ToolClient + Sync, K: Clock + Sync, S: RunSlot> Schedule<'_, C, K, S> {
    /// Run the end runs of the session in progress, each waited for until
    /// `night.end_runs_timeout` has passed from the first one's start;
    /// past it the run still going is stopped and none after it starts.
    /// Panel flats need no darkness, so the window is not cut at dawn; the
    /// end's own `deadline` bounds only the retries of a start `rp` cannot
    /// be reached for, as it bounds every step of the end. The schedule
    /// holds the slot when called. Returns whether it holds the slot again
    /// afterwards.
    pub(super) async fn end_runs(&self, state: &NightState, deadline: Timestamp) -> bool {
        if self.night.end_runs.is_empty() {
            return true;
        }
        // Set at the first start: until then the end's deadline bounds the
        // retries of an unreachable `rp`.
        let mut window: Option<Timestamp> = None;
        let mut backoff = INITIAL_BACKOFF;
        let mut index = 0;
        while let Some(run) = self.night.end_runs.get(index) {
            let now = self.clock.now();
            if window.is_some_and(|ends| now >= ends) {
                warn!(
                    left = self.night.end_runs.len().saturating_sub(index),
                    "the end: end_runs_timeout has passed; the end runs left do not start"
                );
                break;
            }
            let session_id = session_id(state, index);
            match self
                .slot
                .start_run(run, &session_id, true, Some(state.night))
                .await
            {
                Ok(run_id) => {
                    let window =
                        *window.get_or_insert_with(|| later(now, self.night.end_runs_timeout));
                    info!(run_id, session_id, workflow = %run.workflow, "the end: started an end run");
                    self.status.set_run(Some(run_id.clone()));
                    let ended = self.wait_for_end_run(&run_id, window).await;
                    self.status.set_run(None);
                    if !ended {
                        return false;
                    }
                    if !self.slot.hold() {
                        warn!(run_id, "the end: another run took the slot after the end run; the end goes on without it");
                        return false;
                    }
                    backoff = INITIAL_BACKOFF;
                    index = index.saturating_add(1);
                }
                Err(StartRefused::Unreachable(e)) => {
                    let gives_up = window.unwrap_or(deadline);
                    if now >= gives_up {
                        warn!(session_id, error = %e, "the end: rp stayed unreachable for the end runs; the end goes on without them");
                        break;
                    }
                    debug!(session_id, error = %e, wait = ?backoff, "rp unreachable; starting the end run again");
                    self.clock.sleep(backoff.min(until(now, gives_up))).await;
                    backoff = backoff.saturating_mul(2).min(MAX_BACKOFF);
                }
                Err(refused) => {
                    warn!(session_id, workflow = %run.workflow, error = %refused, "the end run was refused; the next starts");
                    if matches!(refused, StartRefused::NotRecorded { .. }) {
                        // The run took the hold with it and never started.
                        self.slot.hold();
                    }
                    index = index.saturating_add(1);
                }
            }
        }
        self.slot.held()
    }

    /// Wait for the end run `run_id` to end, until `deadline`, the end of
    /// the end runs' window; past it, stop it and wait 10 minutes at most
    /// for it to end. Whether it ended.
    async fn wait_for_end_run(&self, run_id: &str, deadline: Timestamp) -> bool {
        while self.slot.active_run().as_deref() == Some(run_id) {
            let now = self.clock.now();
            if now >= deadline {
                warn!(
                    run_id,
                    "the end: the end run has not ended by end_runs_timeout; stopping it"
                );
                self.slot.stop_run(run_id);
                let asked = self.clock.now();
                while self.slot.active_run().as_deref() == Some(run_id) {
                    if until(asked, self.clock.now()) >= STOPPED_END_RUN_WAIT {
                        warn!(run_id, "the end: the end run has not ended 10 minutes after it was stopped; the end goes on and leaves it to end");
                        return false;
                    }
                    self.clock.sleep(END_RUN_POLL).await;
                }
                return true;
            }
            self.clock
                .sleep(END_RUN_POLL.min(until(now, deadline)))
                .await;
        }
        debug!(run_id, "the end: the end run ended");
        true
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::sync::atomic::Ordering;

    use super::super::config::NightRun;
    use super::super::dawn::later;
    use super::super::state::Phase;
    use super::super::test_rig::{at, date, done_up_to, Harness};
    use super::*;
    use jiff::SignedDuration;

    /// The day after night 23, its dawn passed, with `end_runs` of
    /// `workflows` configured and night 23's session in progress, owed
    /// its end runs.
    fn morning_after_a_session(workflows: &[&str]) -> Harness {
        let mut h = Harness::new(at(24, 15));
        h.night.end_runs = workflows
            .iter()
            .map(|w| NightRun {
                workflow: (*w).to_owned(),
                params: None,
            })
            .collect();
        let mut state = done_up_to(23);
        state.phase = Phase::Runs;
        state.end_runs_owed = true;
        h.status.publish(state);
        h
    }

    fn end_session(index: usize) -> String {
        format!("night-2026-11-23-end-{index}")
    }

    /// The end run reads active three times, a 5 s poll after each, and
    /// the warm-up begins only once it has ended. A cooler that never stops keeps the file on night 23,
    /// with both times in it.
    #[tokio::test]
    async fn the_end_of_a_session_in_progress_waits_for_its_end_runs_before_the_warm_up() {
        let h = morning_after_a_session(&["night_flats"]);
        *h.slot.run_reads.lock().unwrap() = Some(3);
        h.rp.rig.lock().unwrap().reads_to_cool = None;
        let mut schedule = h.schedule();

        schedule.tick().await;

        assert_eq!(*h.slot.starts.lock().unwrap(), [(end_session(0), true)]);
        let state = h.status.snapshot().unwrap();
        assert_eq!(state.phase, Phase::AfterEnd);
        let (began, warmed) = (
            state.end_began_at.unwrap(),
            state.warmup_started_at.unwrap(),
        );
        assert_eq!(until(began, warmed), Duration::from_secs(15));
        assert_eq!(h.rp.called("start_warmup"), 1);
        assert_eq!(h.rp.called("power_down"), 1, "the end went on to its cut");
        assert!(
            !h.slot.held.load(Ordering::SeqCst),
            "the slot is let go once the end is done"
        );
    }

    #[tokio::test]
    async fn an_end_run_is_given_the_night_its_session_belongs_to() {
        let h = morning_after_a_session(&["night_flats"]);
        let mut schedule = h.schedule();

        schedule.tick().await;

        assert_eq!(*h.slot.nights.lock().unwrap(), [Some(date(23))]);
    }

    #[tokio::test]
    async fn no_end_run_starts_once_an_operator_has_released_the_night_s_lease() {
        let h = morning_after_a_session(&["night_flats"]).leased(Some("lease-1"));
        h.lease
            .as_ref()
            .unwrap()
            .end_for_good("released by an operator, by its handle")
            .await;
        let mut schedule = h.schedule();

        schedule.tick().await;

        assert_eq!(h.slot.sessions(), Vec::<String>::new());
        assert_eq!(h.rp.called("park"), 1, "the end still secures the rig");
    }

    #[tokio::test]
    async fn the_end_runs_start_in_turn_each_handed_the_slot() {
        let h = morning_after_a_session(&["night_flats", "darks"]);
        *h.slot.run_reads.lock().unwrap() = Some(1);
        let mut schedule = h.schedule();

        schedule.tick().await;

        assert_eq!(
            *h.slot.starts.lock().unwrap(),
            [(end_session(0), true), (end_session(1), true)]
        );
    }

    #[tokio::test]
    async fn a_refused_end_run_is_passed_over_and_the_next_starts() {
        let h = morning_after_a_session(&["no_catalog", "night_flats"]);
        h.slot.refused.lock().unwrap().insert("no_catalog".into());
        let mut schedule = h.schedule();

        schedule.tick().await;

        assert_eq!(h.slot.sessions(), [end_session(1)]);
        assert_eq!(h.rp.called("power_down"), 1);
    }

    #[tokio::test]
    async fn an_end_run_still_going_at_end_runs_timeout_is_stopped_and_the_end_goes_on() {
        let mut h = morning_after_a_session(&["night_flats", "darks"]);
        h.night.end_runs_timeout = Duration::from_mins(1);
        *h.slot.run_reads.lock().unwrap() = Some(u32::MAX);
        let began = h.clock.now();
        let mut schedule = h.schedule();

        schedule.tick().await;

        assert_eq!(
            *h.slot.stopped.lock().unwrap(),
            [format!("run-{}", end_session(0))]
        );
        assert_eq!(
            h.slot.sessions(),
            [end_session(0)],
            "no end run starts after the timeout"
        );
        assert!(until(began, h.clock.now()) >= Duration::from_mins(1));
        assert_eq!(h.rp.called("power_down"), 1, "the end went on");
    }

    /// An end before dawn whose end runs run on past dawn: panel flats
    /// need no darkness, so only `end_runs_timeout` bounds them.
    #[tokio::test]
    async fn the_end_runs_go_on_past_the_end_s_deadline() {
        let h = morning_after_a_session(&["night_flats"]);
        *h.slot.run_reads.lock().unwrap() = Some(3);
        let schedule = h.schedule();
        assert!(h.slot.hold());
        let state = h.status.snapshot().unwrap();
        let past = h
            .clock
            .now()
            .checked_sub(SignedDuration::from_mins(1))
            .unwrap();

        let held = schedule.end_runs(&state, past).await;

        assert!(held, "the slot is the schedule's again");
        assert_eq!(h.slot.sessions(), [end_session(0)]);
        assert_eq!(
            *h.slot.stopped.lock().unwrap(),
            Vec::<String>::new(),
            "the run ended on its own"
        );
    }

    #[tokio::test]
    async fn an_unreachable_rp_is_retried_until_the_end_s_deadline_and_the_end_goes_on() {
        let h = morning_after_a_session(&["night_flats"]);
        h.slot.unreachable_starts.store(u32::MAX, Ordering::SeqCst);
        let schedule = h.schedule();
        assert!(h.slot.hold());
        let state = h.status.snapshot().unwrap();
        let began = h.clock.now();
        let deadline = later(began, Duration::from_mins(5));

        schedule.end_runs(&state, deadline).await;

        assert_eq!(h.slot.sessions(), Vec::<String>::new());
        assert_eq!(h.clock.now(), deadline);
    }

    #[tokio::test]
    async fn the_end_clears_the_end_runs_it_owed() {
        let h = morning_after_a_session(&["night_flats"]);
        h.rp.rig.lock().unwrap().reads_to_cool = None;
        let mut schedule = h.schedule();

        schedule.tick().await;

        let state = h.status.snapshot().unwrap();
        assert_eq!(state.phase, Phase::AfterEnd);
        assert!(!state.end_runs_owed);
        assert_eq!(NightState::load(h.dir.path()).await, Some(state));
    }

    /// A restart in phase `end` after the end ran its end runs: they are
    /// no longer owed, so the end taken up again starts none.
    #[tokio::test]
    async fn an_end_a_restart_takes_up_after_its_end_runs_starts_none() {
        let h = morning_after_a_session(&["night_flats"]);
        let mut state = h.status.snapshot().unwrap();
        state.phase = Phase::End;
        state.end_runs_owed = false;
        h.status.publish(state);
        let mut schedule = h.schedule();

        schedule.tick().await;

        assert_eq!(h.slot.sessions(), Vec::<String>::new());
        assert_eq!(h.rp.called("power_down"), 1, "the end went on");
    }

    #[tokio::test]
    async fn an_end_a_restart_cut_short_of_its_end_runs_runs_them() {
        let h = morning_after_a_session(&["night_flats"]);
        let mut state = h.status.snapshot().unwrap();
        state.phase = Phase::End;
        h.status.publish(state);
        let mut schedule = h.schedule();

        schedule.tick().await;

        assert_eq!(h.slot.sessions(), [end_session(0)]);
    }

    #[tokio::test]
    async fn dawn_with_no_session_in_progress_runs_no_end_run() {
        let mut h = Harness::new(at(24, 15));
        h.night.end_runs = vec![NightRun {
            workflow: "night_flats".into(),
            params: None,
        }];
        let mut schedule = h.schedule();

        schedule.tick().await;

        assert_eq!(h.slot.sessions(), Vec::<String>::new());
        assert_eq!(h.rp.called("power_down"), 1);
    }

    #[tokio::test]
    async fn no_end_run_starts_while_the_stopped_run_still_holds_the_slot() {
        let h = morning_after_a_session(&["night_flats"]);
        *h.slot.active.lock().unwrap() = Some("run-7".into());
        h.slot.never_ends.store(true, Ordering::SeqCst);
        let mut schedule = h.schedule();

        schedule.tick().await;

        assert_eq!(*h.slot.stopped.lock().unwrap(), ["run-7"]);
        assert_eq!(h.slot.sessions(), Vec::<String>::new());
        assert_eq!(h.rp.called("power_down"), 1, "the end went on");
    }
}
