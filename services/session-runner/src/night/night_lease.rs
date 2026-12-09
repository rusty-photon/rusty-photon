//! The night's train lease (design § The night's lease).
//!
//! It is taken once each session's wait for safe conditions ends, held
//! again across a restart, taken first by an end the night reaches
//! without it, and released after each end's last step. A night whose
//! lease ends for good, released by an operator or not granted again,
//! starts no other run, stops its covers' retries and runs no end until
//! dawn's.

use std::time::Duration;

use chrono::{DateTime, NaiveDate, Utc};
use serde_json::json;
use tracing::{debug, info, warn};

use super::schedule::{until, RunSlot, Schedule};
use super::state::NightState;
use crate::engine::{Clock, ToolCallError, ToolClient};
use crate::lease::{self, HeldLease, LeaseTerms, Renewed, Unheld};

/// How often an acquire `rp` refused is tried again.
pub(super) const ACQUIRE_RETRY: Duration = Duration::from_mins(1);

impl<C: ToolClient + Sync, K: Clock + Sync, S: RunSlot> Schedule<'_, C, K, S> {
    /// Take the night's lease on every train and the mount, trying again
    /// every minute while `rp` refuses it, until `deadline`. An id the
    /// last attempt or the last process left is the night's while `rp`
    /// holds it, and is released otherwise. Whether the night goes on:
    /// `true` once the lease is held, or on a rig with no train or a
    /// schedule that holds no lease; `false` at `deadline`.
    pub(super) async fn take_lease(&mut self, night: NaiveDate, deadline: DateTime<Utc>) -> bool {
        let Some(held) = self.lease else {
            return true;
        };
        held.renew_holding();
        let mut logged: Option<String> = None;
        loop {
            let now = self.clock.now();
            if now >= deadline {
                return false;
            }
            let message = match self.try_lease(held, night, deadline).await {
                Ok(()) => return true,
                Err(message) => message,
            };
            if logged.as_deref() == Some(message.as_str()) {
                debug!(error = %message, "the night's lease is still refused");
            } else {
                info!(error = %message, "the night's lease is refused; trying again every minute");
                logged = Some(message);
            }
            self.clock
                .sleep(ACQUIRE_RETRY.min(until(self.clock.now(), deadline)))
                .await;
        }
    }

    /// One attempt at the night's lease.
    ///
    /// # Errors
    ///
    /// Why the lease is not held.
    async fn try_lease(
        &mut self,
        held: &HeldLease,
        night: NaiveDate,
        deadline: DateTime<Utc>,
    ) -> Result<(), String> {
        if held.id().is_some() {
            match held.renew(self.rp).await {
                Renewed::Held => return Ok(()),
                Renewed::Unavailable(message) => return Err(format!("rp unreachable: {message}")),
                Renewed::Nothing | Renewed::NotHeld { .. } | Renewed::Failed(_) => {
                    held.release(self.rp).await;
                }
            }
        }
        let answer = self.call("get_target_context", json!({}), deadline).await?;
        let (trains, _) = lease::trains_of(&answer);
        if trains.is_empty() {
            debug!("rp has no optical train; the night takes no lease");
            return Ok(());
        }
        held.set_terms(LeaseTerms {
            train_ids: trains,
            holder: format!("session-runner night {night}"),
        });
        held.acquire(self.rp)
            .await
            .map_err(|(Unheld::Refused(message) | Unheld::Unavailable(message))| message)
    }

    /// Hold the night's lease again after a restart, before the first
    /// call under it: renew the id `night.json` keeps, take the lease
    /// again with a fresh id once it has ended, or take it as dusk does
    /// when there is none. Whether the night goes on: `false` once the
    /// lease ended for good, or at `deadline` without it.
    pub(super) async fn hold_lease(&mut self, night: NaiveDate, deadline: DateTime<Utc>) -> bool {
        let Some(held) = self.lease else {
            return true;
        };
        if held.id().is_none() {
            return self.take_lease(night, deadline).await;
        }
        match held.hold_again(self.rp).await {
            // An unreachable `rp`: the night's calls retry, and meet the
            // lease's end themselves.
            Ok(()) | Err(ToolCallError::Unavailable(_)) => true,
            Err(_) => false,
        }
    }

    /// Whether the night's lease has ended for good: it already has, or an
    /// operator released it, which a renewal finds out. A lease the unsafe
    /// transition ended, or one another workflow now holds a train of, is
    /// no end of the night: an end takes its lease as dusk does, waiting
    /// for that workflow (design § A night, step 7).
    pub(super) async fn lease_gone_for_good(&self) -> bool {
        let Some(held) = self.lease else {
            return false;
        };
        if held.ended().is_some() {
            return true;
        }
        held.id().is_some() && held.released(self.rp).await.is_some()
    }

    /// Whether the night's lease ended for good.
    pub(super) fn lease_ended(&self) -> bool {
        self.lease.is_some_and(|held| held.ended().is_some())
    }

    /// End the night when its lease ended for good: no run left to start
    /// and no cover to open again, logged once at `warn!`. Whether it
    /// has ended.
    pub(super) async fn end_night_with_its_lease(&mut self, state: &mut NightState) -> bool {
        let Some(why) = self.lease.and_then(HeldLease::ended) else {
            return false;
        };
        if !self.memory.night_ended {
            self.memory.night_ended = true;
            warn!(night = %state.night, why, "the night's lease ended; the night starts no other run and stops its covers' retries, and dawn still runs");
        }
        let left = self.night.runs.len();
        if state.next_run < left || !state.covers_to_open.is_empty() {
            state.next_run = left;
            state.covers_to_open.clear();
            self.save(state).await;
        }
        true
    }

    /// Hold the lease an end runs under: the night's, renewed, or taken
    /// again once it ended; or a fresh one, for a night that took none or
    /// ended, waiting while another workflow holds a train, until
    /// `deadline`. The end goes on at `deadline` either way: its warm-up,
    /// park and cover closing pass every lease.
    pub(super) async fn lease_for_end(&mut self, night: NaiveDate, deadline: DateTime<Utc>) {
        let Some(held) = self.lease else {
            return;
        };
        if held.id().is_some() && held.ended().is_none() {
            match held.hold_again(self.rp).await {
                Ok(()) | Err(ToolCallError::Unavailable(_)) => return,
                Err(e) => {
                    debug!(error = %e, "the end: the night's lease ended; the end takes one of its own");
                }
            }
        }
        if !self.take_lease(night, deadline).await {
            warn!("the end: no lease until its deadline; the end goes on without one");
        }
    }

    /// Release the night's lease after an end's last step.
    pub(super) async fn release_lease(&self) {
        if let Some(held) = self.lease {
            held.release(self.rp).await;
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::sync::atomic::Ordering;

    use serde_json::json;

    use super::super::state::Phase;
    use super::super::test_rig::{at, done_up_to, Harness};
    use super::*;

    fn position(steps: &[String], tool: &str) -> usize {
        steps.iter().position(|s| s == tool).unwrap()
    }

    #[tokio::test]
    async fn dusk_takes_the_nights_lease_on_every_train_and_the_mount_before_the_power_up() {
        let h = Harness::with_runs(at(24, 1), &["deep_sky"]).leased(None);
        let mut schedule = h.schedule();

        schedule.tick().await;

        let steps = h.rp.steps();
        assert!(position(&steps, "get_safety_status") < position(&steps, "acquire_train_lease"));
        assert!(position(&steps, "acquire_train_lease") < position(&steps, "power_up"));
        let acquire = &h.rp.args_of("acquire_train_lease")[0];
        assert_eq!(acquire["train_ids"], json!(["main", "guide"]));
        assert_eq!(acquire["claim_mount"], json!(true));
        assert_eq!(acquire["holder"], json!("session-runner night 2026-11-23"));
        let id = h.lease.as_ref().unwrap().id().unwrap();
        assert_eq!(acquire["lease_id"], json!(id));
        assert_eq!(
            h.status.snapshot().unwrap().lease_id,
            Some(id),
            "night.json keeps the id"
        );
    }

    #[tokio::test]
    async fn a_refused_acquire_is_tried_again_every_minute_and_the_power_up_waits_for_it() {
        let h = Harness::with_runs(at(24, 1), &["deep_sky"]).leased(None);
        h.rp.rig.lock().unwrap().acquires_refused = 2;
        let mut schedule = h.schedule();

        schedule.tick().await;

        assert_eq!(h.rp.called("acquire_train_lease"), 3);
        assert_eq!(h.rp.called("power_up"), 1);
        let ids: std::collections::BTreeSet<String> =
            h.rp.args_of("acquire_train_lease")
                .iter()
                .map(|a| a["lease_id"].as_str().unwrap().to_owned())
                .collect();
        assert_eq!(ids.len(), 3, "each attempt under a fresh id");
        assert_eq!(h.clock.now(), at(24, 1) + chrono::TimeDelta::minutes(2));
    }

    #[tokio::test]
    async fn a_lease_refused_until_dawn_powers_nothing_and_lets_the_slot_go() {
        let h = Harness::with_runs(at(24, 1), &["deep_sky"]).leased(None);
        h.rp.rig.lock().unwrap().acquires_refused = u32::MAX;
        let mut schedule = h.schedule();

        schedule.tick().await;

        assert_eq!(h.rp.called("power_up"), 0);
        assert!(!h.slot.held.load(Ordering::SeqCst));
        assert_eq!(h.slot.sessions(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_restart_in_phase_dusk_releases_an_id_rp_does_not_hold_and_takes_a_fresh_one() {
        let h = Harness::with_runs(at(24, 1), &["deep_sky"]).leased(Some("left"));
        let mut dusk = done_up_to(23);
        dusk.phase = Phase::Waiting;
        h.status.publish(dusk);
        let mut schedule = h.schedule();

        schedule.tick().await;

        assert_eq!(
            h.rp.args_of("renew_train_lease")[0]["lease_id"],
            json!("left")
        );
        assert_eq!(
            h.rp.args_of("release_train_lease")[0]["lease_id"],
            json!("left")
        );
        let fresh = h.lease.as_ref().unwrap().id().unwrap();
        assert_ne!(fresh, "left");
        assert_eq!(h.rp.called("power_up"), 1);
    }

    #[tokio::test]
    async fn a_restart_in_phase_dusk_goes_on_under_an_id_rp_still_holds() {
        let h = Harness::with_runs(at(24, 1), &["deep_sky"]).leased(Some("left"));
        h.rp.rig.lock().unwrap().leases.insert("left".into());
        let mut dusk = done_up_to(23);
        dusk.phase = Phase::Waiting;
        h.status.publish(dusk);
        let mut schedule = h.schedule();

        schedule.tick().await;

        assert_eq!(h.rp.called("acquire_train_lease"), 0);
        assert_eq!(h.lease.as_ref().unwrap().id().as_deref(), Some("left"));
        assert_eq!(h.rp.called("power_up"), 1);
    }

    #[tokio::test]
    async fn a_night_whose_lease_ended_starts_no_other_run_and_lets_the_slot_go() {
        let h = Harness::with_runs(at(24, 1), &["deep_sky", "sky_flat"]).leased(None);
        let mut schedule = h.schedule();
        schedule.tick().await;
        h.lease
            .as_ref()
            .unwrap()
            .end_for_good("released by an operator, by its handle")
            .await;

        schedule.tick().await;

        assert_eq!(h.slot.sessions(), Vec::<String>::new());
        let state = h.status.snapshot().unwrap();
        assert_eq!(state.next_run, 2, "no run left to start");
        assert_eq!(state.covers_to_open, Vec::<String>::new());
        assert_eq!(state.lease_id, None);
        assert!(!h.slot.held.load(Ordering::SeqCst));
        assert_eq!(state.phase, Phase::AfterEnd);
        assert_eq!(
            h.rp.called("start_warmup"),
            0,
            "another workflow, or an operator, has the rig: no end until dawn's"
        );

        // Dawn's end still runs, under a lease it takes then.
        h.clock.sleep(std::time::Duration::from_hours(14)).await;
        schedule.tick().await;
        assert_eq!(h.rp.called("start_warmup"), 1);
        assert_eq!(h.rp.called("power_down"), 1);
    }

    #[tokio::test]
    async fn dawn_releases_the_nights_lease_after_its_cut() {
        let h = Harness::new(at(24, 15)).leased(Some("night"));
        h.rp.rig.lock().unwrap().leases.insert("night".into());
        let mut schedule = h.schedule();

        schedule.tick().await;

        let steps = h.rp.steps();
        assert!(position(&steps, "renew_train_lease") < position(&steps, "start_warmup"));
        assert!(position(&steps, "power_down") < position(&steps, "release_train_lease"));
        assert_eq!(
            h.rp.args_of("release_train_lease")[0]["lease_id"],
            json!("night")
        );
        assert_eq!(h.status.snapshot().unwrap().lease_id, None);
        assert_eq!(h.rp.called("acquire_train_lease"), 0);
    }

    #[tokio::test]
    async fn a_dawn_the_night_reaches_without_a_lease_takes_one_first() {
        let h = Harness::new(at(24, 15)).leased(None);
        h.rp.rig.lock().unwrap().acquires_refused = 1;
        let mut schedule = h.schedule();

        schedule.tick().await;

        let steps = h.rp.steps();
        assert_eq!(
            h.rp.called("acquire_train_lease"),
            2,
            "tried again a minute later"
        );
        assert!(position(&steps, "acquire_train_lease") < position(&steps, "start_warmup"));
        assert_eq!(h.rp.called("release_train_lease"), 1);
    }

    #[tokio::test]
    async fn a_night_left_in_progress_runs_its_dawn_after_its_runs_are_removed() {
        let mut h = Harness::new(at(24, 15));
        h.night.runs.clear();
        let h = h.leased(None);
        let mut runs = done_up_to(23);
        runs.phase = Phase::Runs;
        h.status.publish(runs);
        let mut schedule = h.schedule();

        schedule.tick().await;

        assert_eq!(h.rp.called("park"), 1);
        assert_eq!(h.rp.called("power_down"), 1);
        assert_eq!(h.rp.called("release_train_lease"), 1);
    }

    #[tokio::test]
    async fn a_night_left_in_its_dusk_wait_or_an_earlier_nights_checks_does_nothing_once_its_runs_are_removed(
    ) {
        for (night, phase) in [(23, Phase::Waiting), (22, Phase::AfterEnd)] {
            let mut h = Harness::new(at(24, 1));
            h.night.runs.clear();
            let h = h.leased(None);
            let mut left = done_up_to(night);
            left.phase = phase;
            h.status.publish(left);
            let mut schedule = h.schedule();

            schedule.tick().await;

            for tool in ["acquire_train_lease", "power_up", "power_down"] {
                assert_eq!(h.rp.called(tool), 0, "{tool} was called from {phase:?}");
            }
        }
    }

    #[tokio::test]
    async fn a_night_with_no_configured_run_does_nothing_at_dusk_or_at_dawn() {
        let h = Harness::with_runs(at(24, 1), &[]).leased(None);
        let mut schedule = h.schedule();

        schedule.tick().await;
        h.clock.sleep(std::time::Duration::from_hours(14)).await;
        schedule.tick().await;

        for tool in [
            "acquire_train_lease",
            "power_up",
            "start_cooldown",
            "power_down",
            "park",
        ] {
            assert_eq!(h.rp.called(tool), 0, "{tool} was called");
        }
        assert_eq!(h.status.snapshot().unwrap().phase, Phase::Day);
    }
}
