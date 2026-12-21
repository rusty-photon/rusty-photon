//! The offsets procedure: rounds of reference-then-filter sweeps, the
//! median of the differences, the writes and the restore.
//!
//! The last round is closed by one more reference sweep, and each
//! filter is differenced against the reference interpolated to the
//! moment it was measured.
//!
//! docs/services/focus-model.md § `determine_filter_offsets` is the
//! contract. Each sweep is the body `focus_train` runs, called here
//! rather than through `rp`: the procedure holds the provider's
//! one-run-at-a-time claim for its whole length, so a call that
//! reached its own tool through `rp` would wait on a claim it is
//! holding itself.

use std::collections::BTreeMap;

use serde::Serialize;
use tokio::time::Instant;
use tracing::{debug, warn};

use crate::config::Config;
use crate::error::{FocusModelError, Result};
use crate::lease;
use crate::prediction::round_steps;
use crate::sizing::plan_sweep;
use crate::store::{filter_sets_differ, fmt_filters, FocusRecord, FocusStore};
use crate::sweep::check_span;
use crate::workflow::{
    append_note, append_store_note, focus_one, lower_middle, model_label, put_back_move,
    record_for_write, release_lease, resolve_train, restart_guiding, resume_under, run_trains,
    stale_fields, take_lease, within_travel, Center, FocusRig, FocusTrainParams, GuideStop,
    Guiding, NoProgress, Outstanding, Progress, Rig, Session, Short, TrainContext,
    GUIDING_NOT_RESUMED, RUN_NOT_RECORDED,
};

/// Rounds a call makes when it does not say.
const DEFAULT_ROUNDS: u32 = 2;

/// The most rounds a call may ask for. Each is a full pass of the
/// wheel, and the interpolation corrects only the drift that is linear
/// across a round: the longer the procedure, the more of the night's
/// unsteadier change its offsets stand on.
const MAX_ROUNDS: u32 = 5;

/// `determine_filter_offsets` arguments.
#[derive(Debug, Clone, Default)]
pub struct OffsetsParams {
    /// An `equipment.optical_trains[]` id.
    pub train_id: String,
    /// The filters to measure; default every name on the wheel.
    pub filters: Option<Vec<String>>,
    /// The filter the others are measured against.
    pub reference: Option<String>,
    /// How many times to walk the list; default 2, at most 5.
    pub rounds: Option<u32>,
    /// The target re-centred after the procedure on a guiding train.
    pub center: Option<Center>,
    /// The caller's train lease; `None` takes one of the procedure's
    /// own.
    pub lease_id: Option<String>,
}

/// One sweep of the procedure, as the result reports it.
#[derive(Debug, Clone, Serialize)]
pub struct OffsetSweep {
    /// The round this sweep belongs to, counting from 1.
    pub round: u32,
    /// The filter it focused through.
    pub filter: String,
    /// Whether the confirmation frame vouched for the vertex; only a
    /// confirmed sweep contributes a difference.
    pub confirmed: bool,
    /// Where the focuser was left, or null on a sweep that failed.
    pub position: Option<i32>,
    /// What was measured there.
    pub hfr: Option<f64>,
    /// Why the sweep gave nothing to difference; null when it focused.
    pub error: Option<String>,
    /// Seconds from the start of the rounds to the moment the sweep
    /// answered, to a tenth: the time its difference interpolates the
    /// reference to, or a reference sweep's place in the interpolation.
    pub elapsed_s: f64,
    /// Why this sweep is missing from the run history; null when it
    /// was written. A sweep that focused and could not be recorded
    /// still measured what it measured — the difference stands — but
    /// the history does not have it. A sweep that *failed* and could
    /// not be recorded says so in `error` instead, after the failure
    /// itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub not_recorded: Option<String>,
}

/// A filter the procedure could not place, and why.
#[derive(Debug, Clone, Serialize)]
pub struct Unmeasured {
    /// The filter's name.
    pub filter: String,
    /// What stopped it being measured.
    pub why: String,
}

/// Where the call left the rig.
#[derive(Debug, Clone, Serialize)]
pub struct Restored {
    /// The filter put back in the path, null on a wheel that reported
    /// none when the call started.
    pub filter: Option<String>,
    /// Where the focuser was left.
    pub position: Option<i32>,
    /// Why the rig could not be put back; null when it was.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// What the store did with the offsets.
#[derive(Debug, Clone, Serialize)]
pub struct OffsetsRecorded {
    /// Whether the reference and the offsets reached the record.
    pub offsets_written: bool,
    /// The stored offsets this write dropped, because the reference
    /// they were differences against is no longer the reference.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub offsets_dropped: Vec<String>,
    /// Runs the record holds, the procedure's own included; null when
    /// the write failed and the count could not be read. The sweeps
    /// before it may well have been recorded.
    pub runs: Option<usize>,
    /// Why the write did not land.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The `determine_filter_offsets` result.
#[derive(Debug, Clone, Serialize)]
pub struct OffsetsView {
    /// The train the procedure ran on.
    pub train_id: String,
    /// The filter every difference was taken against.
    pub reference: String,
    /// How many rounds ran.
    pub rounds: u32,
    /// Filter name to steps from the reference, which is itself 0.
    ///
    /// The record as it stands after this call — what it measured,
    /// plus anything it did not measure that the reference has not
    /// changed under — when `recorded.offsets_written` is true. When
    /// it is false the write did not land and these are this call's
    /// own measurements, with `recorded.error` naming the refusal;
    /// the record still holds whatever it held before.
    /// `unmeasured` names what this call could not place, whether or
    /// not an older offset for it survives here.
    pub offsets: BTreeMap<String, i32>,
    /// What each median was taken over, so a spread the median hid is
    /// still readable.
    pub differences: BTreeMap<String, Vec<i32>>,
    /// Beside each difference, how far the interpolated reference had
    /// moved from the confirmed reference sweep before that filter's
    /// sweep. The difference plus its drift is the difference against
    /// that sweep alone, with no correction.
    pub drift: BTreeMap<String, Vec<i32>>,
    /// The filters that kept no offset.
    pub unmeasured: Vec<Unmeasured>,
    /// Every sweep the procedure ran, in the order it ran them.
    pub sweeps: Vec<OffsetSweep>,
    /// Where the call left the rig.
    pub restored: Restored,
    /// What the store did.
    pub recorded: OffsetsRecorded,
    /// How the record reads against the train now.
    pub model: String,
    /// Whether the procedure stopped guiding and started it again.
    pub guiding_stopped: bool,
    /// `center_on_target`'s result when the procedure re-centred.
    pub recentred: Option<serde_json::Value>,
}

/// The arguments resolved against the train, before anything moves.
#[derive(Debug)]
struct Plan {
    /// The train the sweeps run on.
    ctx: TrainContext,
    /// The wheel the filters sit on.
    wheel: String,
    /// The filters to measure, in the order the rounds walk them.
    filters: Vec<String>,
    /// The filter the differences are taken against.
    reference: String,
    /// How many rounds to walk.
    rounds: u32,
    /// The identity fields the record no longer matched when the call
    /// arrived. The first sweep's write resets it, so by the time the
    /// offsets are written the record reads fresh and the reason would
    /// be lost.
    entering_stale: Vec<String>,
    /// Whether the train had no record when the call arrived. The first
    /// sweep's write creates one, so this too would be lost by then.
    entering_empty: bool,
    /// On a guiding train, the guider the first sweep stops and every
    /// later sweep finds stopped.
    guide_stop: GuideStop,
}

impl Plan {
    /// The order one round walks: the reference first, so a round's
    /// sweeps lie between its own reference sweep and the next one's,
    /// then each other filter.
    fn order(&self) -> impl Iterator<Item = &String> {
        std::iter::once(&self.reference).chain(
            self.filters
                .iter()
                .filter(move |name| *name != &self.reference),
        )
    }

    /// Every sweep the procedure runs, in order, each with its round:
    /// the rounds, then the reference once more, numbered with the last
    /// round. That closing sweep gives the last round the reference
    /// sweep after it that every other round has in the next.
    fn walk(&self) -> impl Iterator<Item = (u32, &String)> {
        (1..=self.rounds)
            .flat_map(move |round| self.order().map(move |filter| (round, filter)))
            .chain(std::iter::once((self.rounds, &self.reference)))
    }

    /// How many sweeps the whole procedure will run, the closing one
    /// included.
    fn sweeps(&self) -> u32 {
        let filters = u32::try_from(self.filters.len()).unwrap_or(u32::MAX);
        self.rounds.saturating_mul(filters).saturating_add(1)
    }
}

/// Where the rig was when the call arrived.
#[derive(Debug)]
struct Started {
    /// The filter in the path, or none the wheel would name.
    filter: Option<String>,
    /// Where the focuser was.
    position: i32,
}

/// What the rounds measured.
#[derive(Default)]
struct Measured {
    /// Every sweep, in order.
    sweeps: Vec<OffsetSweep>,
    /// Per filter, one difference per confirmed sweep that confirmed
    /// reference sweeps bracket.
    differences: BTreeMap<String, Vec<i32>>,
    /// Per filter, beside each difference, the reference's move it was
    /// corrected by.
    drift: BTreeMap<String, Vec<i32>>,
    /// Whether any reference sweep confirmed.
    reference_placed: bool,
    /// Per filter, the confirmed sweeps whose difference did not fit a
    /// focuser position, and so could not be used.
    discarded: BTreeMap<String, usize>,
}

impl Measured {
    /// Where one filter was last left by a sweep that measured a
    /// position, confirmed or not. This is the restore target: a
    /// fallback is the lowest sample the sweep accepted, which is a
    /// place a frame was taken and a better place to leave a focuser
    /// than where the call happened to find it. Differences are a
    /// stricter question and take confirmed positions only.
    fn last_measured(&self, filter: &str) -> Option<i32> {
        self.sweeps
            .iter()
            .rev()
            .filter(|sweep| sweep.filter == filter)
            .find_map(|sweep| sweep.position)
    }

    /// Why one filter kept no offset.
    fn why_unmeasured(&self, filter: &str) -> String {
        if self.discarded.contains_key(filter) {
            return format!(
                "'{filter}' confirmed, but no difference from the reference fits a \
                 focuser position"
            );
        }
        if self.reference_placed {
            format!("no sweep of '{filter}' confirmed between two confirmed reference sweeps")
        } else {
            "no reference sweep confirmed".to_owned()
        }
    }

    /// Difference every confirmed filter sweep against the reference
    /// where it stood when that sweep answered: interpolated in time
    /// between the nearest confirmed reference sweeps before and after
    /// it, so focus that drifts steadily while the wheel turns does not
    /// reach the offset. A filter sweep with no confirmed reference
    /// sweep on one side contributes nothing: one reference position
    /// cannot tell drift from offset.
    fn difference(&mut self, reference: &str) {
        let anchors: Vec<(usize, f64, i32)> = self
            .sweeps
            .iter()
            .enumerate()
            .filter(|(_, sweep)| sweep.filter == reference)
            .filter_map(|(at, sweep)| {
                confirmed_at(sweep).map(|position| (at, sweep.elapsed_s, position))
            })
            .collect();
        self.reference_placed = !anchors.is_empty();
        for (at, sweep) in self.sweeps.iter().enumerate() {
            if sweep.filter == reference {
                continue;
            }
            let Some(position) = confirmed_at(sweep) else {
                continue;
            };
            let before = anchors.iter().rev().find(|(anchor, ..)| *anchor < at);
            let after = anchors.iter().find(|(anchor, ..)| *anchor > at);
            let (Some(&(_, t0, p0)), Some(&(_, t1, p1))) = (before, after) else {
                continue;
            };
            let drift = drift_at(sweep.elapsed_s, (t0, p0), (t1, p1));
            // Clamping here would write a rail as an offset and move a
            // focuser to it later, so a difference that does not fit a
            // focuser position is no difference.
            let difference = i64::from(p0)
                .checked_add(i64::from(drift))
                .and_then(|reference_at| i64::from(position).checked_sub(reference_at))
                .and_then(|difference| i32::try_from(difference).ok());
            if let Some(difference) = difference {
                self.differences
                    .entry(sweep.filter.clone())
                    .or_default()
                    .push(difference);
                self.drift
                    .entry(sweep.filter.clone())
                    .or_default()
                    .push(drift);
            } else {
                let seen = self.discarded.entry(sweep.filter.clone()).or_default();
                *seen = seen.saturating_add(1);
                debug!(
                    filter = %sweep.filter,
                    position,
                    reference = p0,
                    drift,
                    "the difference does not fit a focuser position"
                );
            }
        }
    }

    /// How many sweeps reached no run in the history, whether they
    /// focused or failed. A store that refused a write is named on
    /// the sweep that lost it, but a call that answers nothing has no
    /// sweeps to show, so the refusal carries the count instead.
    fn unrecorded(&self) -> usize {
        self.sweeps
            .iter()
            .filter(|sweep| {
                sweep.not_recorded.is_some()
                    || sweep
                        .error
                        .as_deref()
                        .is_some_and(|error| error.contains(RUN_NOT_RECORDED))
            })
            .count()
    }

    /// The runs the store would not take, or nothing when it took
    /// them all. A call that answers names the refusal on the sweep
    /// that lost it; a call that fails has no sweeps to show, so the
    /// count goes to the error instead — a run missing from the
    /// history is what the morning after cannot see.
    fn missing_runs(&self) -> Option<String> {
        match self.unrecorded() {
            0 => None,
            unrecorded => Some(format!(
                "{unrecorded} of them reached no run in the history"
            )),
        }
    }

    /// Why nothing was measured, in the words that fit what happened:
    /// the sweeps that came up short, or — when every one of them
    /// confirmed — the differences that would not fit a focuser
    /// position, which is the only other way to get here.
    fn shortfall(&self) -> String {
        let missed = self.sweeps.iter().filter(|sweep| !sweep.confirmed).count();
        let missing = self
            .missing_runs()
            .map_or_else(String::new, |missing| format!(", and {missing}"));
        if missed == 0 {
            let discarded = self
                .discarded
                .values()
                .fold(0_usize, |total, seen| total.saturating_add(*seen));
            return format!(
                "{discarded} confirmed {} produced no difference that fits a focuser \
                 position{missing}",
                if discarded == 1 { "pair" } else { "pairs" }
            );
        }
        format!(
            "{missed} of {} sweeps did not confirm{missing}",
            self.sweeps.len()
        )
    }
}

/// The `determine_filter_offsets` body.
///
/// # Errors
///
/// Returns the resolution errors of [`resolve_train`], a train without
/// a filter wheel or without a filter to measure against the
/// reference, an out-of-range `rounds`, a filter name the wheel does
/// not hold, a reference outside the list it would be measured
/// against, the error of a device that failed or a caller that
/// cancelled mid-procedure, and — when every sweep came up short — the
/// refusal to write an offset that was never measured.
pub async fn determine_filter_offsets(
    rig: Rig<'_>,
    store: &FocusStore,
    config: &Config,
    params: &OffsetsParams,
    progress: &dyn Progress,
) -> Result<OffsetsView> {
    let plan = resolve(rig.active, store, config, params).await?;
    let started = started_state(rig.active, &plan).await?;
    // One lease for the whole procedure, taken once its refusals are
    // behind it, before the first sweep, and released after the
    // restore on every path (focus-model.md § The run's lease).
    let own = if params.lease_id.is_some() {
        None
    } else {
        let mut trains = run_trains(&plan.ctx);
        if let Some(center) = &params.center {
            if !trains.contains(&center.train_id) {
                trains.push(center.train_id.clone());
            }
        }
        Some(take_lease(rig, trains).await?)
    };
    let lease_id = params
        .lease_id
        .as_deref()
        .or(own.as_deref())
        .unwrap_or_default();
    let session = Session { rig, store, config };
    let answered = offsets_under(session, &plan, &started, progress, lease_id).await;
    // After the restore, under the same lease: a procedure that stopped
    // a guide run re-centres and starts guiding again.
    let answered = restart_guiding(
        rig,
        &plan.guide_stop,
        params.center.as_ref(),
        lease_id,
        answered,
    )
    .await
    .map(|(mut view, restarted)| {
        view.guiding_stopped = restarted.started;
        view.recentred = restarted.recentred;
        view
    });
    if let Some(own) = &own {
        release_lease(rig.cleanup, own).await;
    }
    answered
}

/// The procedure under its lease: the rounds, the write and the
/// restore.
async fn offsets_under(
    session: Session<'_>,
    plan: &Plan,
    started: &Started,
    progress: &dyn Progress,
    lease_id: &str,
) -> Result<OffsetsView> {
    let rig = session.rig;
    let store = session.store;
    let (mut measured, fatal, outstanding) = run_rounds(session, plan, progress, lease_id).await;
    measured.difference(&plan.reference);
    let offsets = offsets_from(&measured, &plan.reference);
    // A cancellation that lands after the last sweep still ends the
    // procedure. The sweeps notice one between their own primitive
    // calls, but the last of them has no call left to notice it in,
    // and the write that follows is the one lasting effect a cancelled
    // call would have. Nothing measured is lost by refusing it: every
    // sweep recorded its own run on the way through.
    let fatal = fatal.or_else(|| {
        rig.active
            .is_cancelled()
            .then(|| FocusModelError::Cancelled("the caller cancelled the procedure".to_owned()))
    });
    // Nothing to write: put the rig back and say what happened. The
    // caller may be gone, and the wheel is not left on whichever
    // filter the rounds swept last.
    if fatal.is_some() || offsets.len() <= 1 {
        let mut restored = restore(rig, plan, started, &measured, lease_id).await;
        // Every sweep resumes the guiding it paused, and the sweeps
        // say when one of them could not: that pause is this call's to
        // undo, and the last chance to do it is here, on the client a
        // cancellation cannot reach. It is what the sweeps report
        // rather than what their errors read like, so no guider this
        // call never paused is pulsed by a phrase in a message.
        if outstanding.guiding_paused {
            if let Err(error) = resume_under(rig.cleanup, Some(lease_id)).await {
                note(
                    &mut restored,
                    format!("{GUIDING_NOT_RESUMED}: {}", error.tool_message()),
                );
            }
        }
        let error = fatal.map_or_else(
            || {
                FocusModelError::Workflow(format!(
                    "no filter was measured against '{}': {}",
                    plan.reference,
                    measured.shortfall()
                ))
            },
            // The shortfall counts them itself; a device that failed
            // or a caller that went away says nothing about the store,
            // so the count is named after it, keeping its kind.
            |error| append_store_note(error, measured.missing_runs()),
        );
        return Err(append_note(error, restored.error));
    }
    // Something was measured, so it goes to the record before the rig
    // is touched again: half an hour of sweeps must not be lost to a
    // put-back that hangs.
    let unmeasured = unmeasured(plan, &offsets, &measured);
    let (offsets, recorded, model) = write_offsets(store, plan, offsets).await;
    let restored = restore(rig, plan, started, &measured, lease_id).await;
    Ok(OffsetsView {
        train_id: plan.ctx.train_id.clone(),
        reference: plan.reference.clone(),
        rounds: plan.rounds,
        unmeasured,
        offsets,
        differences: measured.differences,
        drift: measured.drift,
        sweeps: measured.sweeps,
        restored,
        recorded,
        model,
        guiding_stopped: false,
        recentred: None,
    })
}

/// Resolve the train and check every argument against it.
async fn resolve(
    rig: &dyn FocusRig,
    store: &FocusStore,
    config: &Config,
    params: &OffsetsParams,
) -> Result<Plan> {
    let ctx = resolve_train(rig, config, &params.train_id).await?;
    ctx.check_borrowed_focuser()?;
    let Some(wheel) = ctx.filter_wheel_id.clone() else {
        return Err(FocusModelError::Workflow(format!(
            "train '{}' has no filter wheel; an offset is a difference between filters",
            ctx.train_id
        )));
    };
    let rounds = params.rounds.unwrap_or(DEFAULT_ROUNDS);
    if rounds == 0 || rounds > MAX_ROUNDS {
        return Err(FocusModelError::Workflow(format!(
            "rounds must be between 1 and {MAX_ROUNDS}"
        )));
    }
    // One read for both the reference a call that named none inherits
    // and the staleness the first sweep is about to reset.
    let held = store.get(&ctx.train_id).await?;
    let filters = requested_filters(&ctx, params)?;
    let reference = reference_filter(&ctx, held.as_ref(), params, &filters)?;
    if filters.iter().all(|name| name == &reference) {
        return Err(FocusModelError::Workflow(format!(
            "train '{}' has no filter to measure against '{reference}'",
            ctx.train_id
        )));
    }
    let entering_stale = stale_fields(held.as_ref(), &ctx);
    let entering_empty = held.is_none();
    // Every filter's sweep must be sizable before the first one moves.
    // Incomplete optics with no configured sweep is a configuration
    // fault, identical for every filter and recorded as no run at all,
    // so meeting it once per filter would report a procedure that
    // measured nothing instead of the sizing error that explains it.
    let train = config.train(&ctx.train_id);
    let usable = held.as_ref().filter(|_| entering_stale.is_empty());
    for filter in &filters {
        let plan = plan_sweep(
            &ctx.train_id,
            &ctx.optics,
            &train,
            &config.sweep,
            ctx.wavelength_of(Some(filter)),
            usable
                .and_then(|record| record.last_good_for(Some(filter)))
                .map(|entry| entry.hfr),
        )?;
        // And a width no sweep may walk is configuration too: it needs
        // no centre to know, so it is refused here rather than met as
        // one failed sweep per filter. What the focuser's bounds leave
        // of a grid does depend on where it is centred, and stays the
        // run's to find.
        check_span(plan.half_width, plan.step_size)
            .map_err(|failure| FocusModelError::Workflow(failure.to_string()))?;
    }
    Ok(Plan {
        ctx,
        wheel,
        filters,
        reference,
        rounds,
        entering_stale,
        entering_empty,
        guide_stop: GuideStop::default(),
    })
}

/// The filters to measure: the argument when given, else the wheel's
/// own list. Every name is checked against the wheel, and a name given
/// twice is measured once.
fn requested_filters(ctx: &TrainContext, params: &OffsetsParams) -> Result<Vec<String>> {
    let names = params
        .filters
        .clone()
        .unwrap_or_else(|| ctx.filters.clone().unwrap_or_default());
    let mut wanted: Vec<String> = Vec::new();
    for name in names {
        ctx.check_filter(&name)?;
        if !wanted.iter().any(|held| held == &name) {
            wanted.push(name);
        }
    }
    if wanted.is_empty() {
        return Err(FocusModelError::Workflow(format!(
            "train '{}' has no filter to measure",
            ctx.train_id
        )));
    }
    Ok(wanted)
}

/// The reference: the argument, else the record's when the list holds
/// it, else the first of the list.
fn reference_filter(
    ctx: &TrainContext,
    held: Option<&FocusRecord>,
    params: &OffsetsParams,
    filters: &[String],
) -> Result<String> {
    let reference = match params.reference.clone() {
        Some(name) => name,
        None => default_reference(ctx, held, filters)?,
    };
    ctx.check_filter(&reference)?;
    if !filters.iter().any(|filter| filter == &reference) {
        return Err(FocusModelError::Workflow(format!(
            "reference '{reference}' is not in filters: {}",
            filters.join(", ")
        )));
    }
    Ok(reference)
}

/// The reference a call that named none gets: the record's when the
/// list still holds it, else the first of the list.
fn default_reference(
    ctx: &TrainContext,
    held: Option<&FocusRecord>,
    filters: &[String],
) -> Result<String> {
    held.and_then(|record| record.reference_filter.clone())
        .filter(|name| filters.iter().any(|filter| filter == name))
        .or_else(|| filters.first().cloned())
        .ok_or_else(|| {
            FocusModelError::Workflow(format!("train '{}' has no filter to measure", ctx.train_id))
        })
}

/// Read where the rig is, so the procedure can put it back there.
async fn started_state(rig: &dyn FocusRig, plan: &Plan) -> Result<Started> {
    let filter = rig.get_filter(&plan.wheel).await?;
    let position = rig.get_focuser_position(&plan.ctx.focuser_id).await?;
    // A focuser parked outside its configured travel is a fact about
    // the rig, not about a filter: every sweep would refuse it, and
    // the call would end saying its sweeps did not confirm instead of
    // naming the one thing that is wrong. It is refused here, once,
    // before anything moves — as a single sweep refuses it.
    within_travel(&position)?;
    Ok(Started {
        filter,
        position: position.position,
    })
}

/// Walk the rounds and the closing sweep, collecting the sweeps; the
/// differences are taken once they are all in, since each filter's
/// waits on the reference sweep after it. A fatal error stops the walk
/// and is handed back beside what was measured before it, so the caller
/// can still put the rig back — and beside what the sweeps could not
/// undo, so it can finish that too.
async fn run_rounds(
    session: Session<'_>,
    plan: &Plan,
    progress: &dyn Progress,
    lease_id: &str,
) -> (Measured, Option<FocusModelError>, Outstanding) {
    let mut measured = Measured::default();
    let mut outstanding = Outstanding::default();
    let total = plan.sweeps();
    let began = Instant::now();
    let mut done: u32 = 0;
    for (round, filter) in plan.walk() {
        let sweep = match one_sweep(
            session,
            plan,
            (round, filter, lease_id),
            began,
            &mut outstanding,
        )
        .await
        {
            Ok(sweep) => sweep,
            Err(error) => return (measured, Some(error), outstanding),
        };
        done = done.saturating_add(1);
        progress
            .tick(
                f64::from(done),
                Some(f64::from(total)),
                describe(&sweep, plan.rounds, done == total),
            )
            .await;
        measured.sweeps.push(sweep);
    }
    (measured, None, outstanding)
}

/// How the train differs from the one the call resolved, or nothing
/// when it is the same train.
///
/// The filter list counts as much as the devices do, though nothing
/// moves because of it: the record's identity is the focuser, the
/// camera and the filter set, so a wheel re-listed mid-procedure
/// makes every sweep's write replace the record under the new set and
/// the final write replace it back under the old one — the runs of
/// this very procedure dropped twice over. The procedure ends instead.
fn train_changed(started: &TrainContext, now: &TrainContext) -> Option<String> {
    let mut changed = Vec::new();
    let mut note = |what: &str, was: &str, is: &str| {
        if was != is {
            changed.push(format!("the {what} was '{was}' and is '{is}'"));
        }
    };
    note("camera", &started.camera_id, &now.camera_id);
    note("focuser", &started.focuser_id, &now.focuser_id);
    note(
        "filter wheel",
        started.filter_wheel_id.as_deref().unwrap_or("none"),
        now.filter_wheel_id.as_deref().unwrap_or("none"),
    );
    // The filters are a set, as they are to the record's own
    // staleness: the same names in another wheel order are the same
    // optics, and every offset is keyed by name. The message keeps
    // each side's own order, which is how the record names a change
    // too.
    if filter_sets_differ(started.filters.as_ref(), now.filters.as_ref()) {
        changed.push(format!(
            "the filter set was '{}' and is '{}'",
            fmt_filters(started.filters.as_ref()),
            fmt_filters(now.filters.as_ref())
        ));
    }
    (!changed.is_empty()).then(|| changed.join("; "))
}

/// Where a sweep confirmed, or nothing.
fn confirmed_at(sweep: &OffsetSweep) -> Option<i32> {
    sweep.position.filter(|_| sweep.confirmed)
}

/// How far the reference moved, on the straight line between the
/// confirmed reference sweeps `(t0, p0)` and `(t1, p1)`, from the first
/// of them to the moment `t`, in whole steps. A bracket with no time
/// between its ends cannot place `t` in it, and takes the midpoint.
fn drift_at(t: f64, (t0, p0): (f64, i32), (t1, p1): (f64, i32)) -> i32 {
    let span = t1 - t0;
    let share = if span > 0.0 { (t - t0) / span } else { 0.5 };
    round_steps(share * (f64::from(p1) - f64::from(p0)))
}

/// A duration in seconds, to a tenth: fine enough beside sweeps that
/// take minutes, and short enough to read in a result.
fn tenths(elapsed: std::time::Duration) -> f64 {
    (elapsed.as_secs_f64() * 10.0).round() / 10.0
}

/// One filter's sweep. A sweep that did not fit is this filter's loss
/// for this round and the procedure carries on. Everything else ends
/// it — a caller that went away, a rig that failed, a store that
/// could not be read — because each would meet every remaining sweep
/// the same way, and because a failure the procedure survived would be
/// reported as a measurement that came up short.
async fn one_sweep(
    session: Session<'_>,
    plan: &Plan,
    (round, filter, lease_id): (u32, &str, &str),
    began: Instant,
    outstanding: &mut Outstanding,
) -> Result<OffsetSweep> {
    debug!(train_id = %plan.ctx.train_id, round, filter, "sweeping for the offsets");
    let params = FocusTrainParams {
        train_id: plan.ctx.train_id.clone(),
        filter: Some(filter.to_owned()),
        center: None,
        lease_id: None,
    };
    // On a guiding train every sweep runs through the guide camera: the
    // first stops the guider, the rest find it stopped.
    let outcome = focus_one(
        session,
        &params,
        &NoProgress,
        (
            Guiding::Own,
            lease_id,
            plan.ctx.guiding.then_some(&plan.guide_stop),
        ),
        outstanding,
        Short::Never,
    )
    .await;
    // The sweep is placed at its end: that stands as far from the
    // samples its focus was fitted to whichever attempt held, and
    // however long the wheel took to turn first.
    let elapsed_s = tenths(began.elapsed());
    let sweep = match outcome {
        Ok(outcome) => Ok(OffsetSweep {
            round,
            filter: filter.to_owned(),
            confirmed: outcome.confirmed,
            position: Some(outcome.position),
            hfr: Some(outcome.hfr),
            error: None,
            elapsed_s,
            not_recorded: outcome.recorded.error,
        }),
        // `Sweep` is the sweep's own verdict on this filter: a fit
        // that did not hold, or a grid that cannot be walked around
        // where this filter's sweep would centre. Every other kind —
        // a train whose camera or wheel moved on between rounds
        // included — says the rig, the store or the caller cannot
        // carry the procedure, and each would meet the remaining
        // filters the same way.
        Err(error @ FocusModelError::Sweep(_)) => Ok(OffsetSweep {
            round,
            filter: filter.to_owned(),
            confirmed: false,
            position: None,
            hfr: None,
            error: Some(error.tool_message()),
            elapsed_s,
            not_recorded: None,
        }),
        Err(error) => Err(error),
    }?;
    // A train is `rp`'s configuration, and configuration can change
    // while half an hour of sweeps runs. The sweep follows the change,
    // because it reads the train itself; this procedure cannot. Its
    // offsets are differences measured through one camera and one
    // focuser, its record is written under the identity the call
    // resolved, and its put-back drives the devices it found. So the
    // train is read again after each sweep, and a rig that is no
    // longer the same rig ends the procedure rather than having the
    // sweep it was measuring join the median.
    let now = resolve_train(session.rig.active, session.config, &plan.ctx.train_id).await?;
    if let Some(changed) = train_changed(&plan.ctx, &now) {
        return Err(FocusModelError::Workflow(format!(
            "train '{}' changed under the procedure: {changed}; what it measured are \
             differences through the rig it started on, and no offset is written from them",
            plan.ctx.train_id
        )));
    }
    Ok(sweep)
}

/// The progress message for one finished sweep, the closing sweep
/// marked as such.
fn describe(sweep: &OffsetSweep, rounds: u32, closing: bool) -> String {
    let round = sweep.round;
    let filter = &sweep.filter;
    let which = if closing {
        format!("round {round}/{rounds} {filter} (closing)")
    } else {
        format!("round {round}/{rounds} {filter}")
    };
    match (sweep.position, sweep.hfr, &sweep.error) {
        (Some(position), Some(hfr), _) if sweep.confirmed => {
            format!("{which}: focused at {position}, HFR {hfr:.2}")
        }
        (Some(position), _, _) => format!("{which}: did not confirm, left at {position}"),
        (None, _, Some(error)) => format!("{which}: {error}"),
        (None, _, None) => format!("{which}: no position"),
    }
}

/// The offsets: the median of each filter's differences, the reference
/// at 0.
fn offsets_from(measured: &Measured, reference: &str) -> BTreeMap<String, i32> {
    let mut offsets = BTreeMap::new();
    offsets.insert(reference.to_owned(), 0);
    for (filter, differences) in &measured.differences {
        if let Some(median) = median(differences) {
            offsets.insert(filter.clone(), median);
        }
    }
    offsets
}

/// The median of a filter's differences: the middle one, or the mean
/// of the two middles rounded away from zero, an offset being whole
/// steps.
fn median(values: &[i32]) -> Option<i32> {
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    let lower = *sorted.get(lower_middle(sorted.len()))?;
    let upper = *sorted.get(sorted.len() / 2)?;
    if lower == upper {
        return Some(lower);
    }
    let sum = i64::from(lower).saturating_add(i64::from(upper));
    let away = if sum >= 0 { 1 } else { -1 };
    i32::try_from(sum.saturating_add(away).saturating_div(2)).ok()
}

/// The filters that kept no offset, each with why.
fn unmeasured(
    plan: &Plan,
    offsets: &BTreeMap<String, i32>,
    measured: &Measured,
) -> Vec<Unmeasured> {
    plan.filters
        .iter()
        .filter(|filter| !offsets.contains_key(*filter))
        .map(|filter| Unmeasured {
            filter: filter.clone(),
            why: measured.why_unmeasured(filter),
        })
        .collect()
}

/// Write the reference and the offsets onto the train's record, and
/// report how the record reads afterwards. A store that will not take
/// them is named in the result rather than raised: the sweeps
/// happened, and the offsets are in the answer either way.
///
/// A call that measured a subset of the wheel leaves the stored
/// offsets it did not measure alone — they are still differences
/// against the same reference. A call that changes the reference drops
/// them instead, because they are differences against a filter that no
/// longer is one, and names them.
async fn write_offsets(
    store: &FocusStore,
    plan: &Plan,
    offsets: BTreeMap<String, i32>,
) -> (BTreeMap<String, i32>, OffsetsRecorded, String) {
    let ctx = &plan.ctx;
    let reference = plan.reference.clone();
    let measured_offsets = offsets.clone();
    let entering = if plan.entering_empty {
        Some("empty".to_owned())
    } else {
        (!plan.entering_stale.is_empty())
            .then(|| format!("reset: {}", plan.entering_stale.join("; ")))
    };
    let written = store
        .update(&ctx.train_id, move |held| {
            let stale = stale_fields(held.as_ref(), ctx);
            let (mut record, _) = record_for_write(held, &stale, ctx);
            let same_reference = record.reference_filter.as_deref() == Some(reference.as_str());
            let (mut kept, dropped) = if same_reference {
                (record.offsets.clone(), Vec::new())
            } else {
                let dropped = record
                    .offsets
                    .keys()
                    .filter(|name| !offsets.contains_key(*name))
                    .cloned()
                    .collect();
                (BTreeMap::new(), dropped)
            };
            kept.extend(offsets);
            record.set_offsets(Some(&reference), kept);
            let written = record.offsets.clone();
            Ok::<_, FocusModelError>((record, (stale, dropped, written)))
        })
        .await;
    match written {
        Ok((record, (stale, offsets_dropped, offsets))) => (
            offsets,
            OffsetsRecorded {
                offsets_written: true,
                offsets_dropped,
                runs: Some(record.run_count(None)),
                error: None,
            },
            entering.unwrap_or_else(|| model_label(Some(&record), &stale)),
        ),
        Err(error) => {
            warn!(train_id = %ctx.train_id, error = %error, "the offsets could not be recorded");
            (
                // The record would not take them, so the answer
                // carries what the call measured and nothing else.
                measured_offsets,
                OffsetsRecorded {
                    offsets_written: false,
                    offsets_dropped: Vec::new(),
                    runs: None,
                    error: Some(error.tool_message()),
                },
                "unrecorded".to_owned(),
            )
        }
    }
}

/// Put the wheel and the focuser back: the filter the call found in
/// the path, at that filter's measured position from the last sweep
/// that placed it, else where the focuser was when the call arrived.
/// Runs on the client a cancellation cannot reach.
async fn restore(
    rig: Rig<'_>,
    plan: &Plan,
    started: &Started,
    measured: &Measured,
    lease_id: &str,
) -> Restored {
    let mut restored = Restored {
        filter: started.filter.clone(),
        position: None,
        error: None,
    };
    if let Some(name) = &started.filter {
        let set = lease::put_back_under(Some(lease_id), "the wheel's put-back", |lease_id| {
            rig.cleanup.set_filter(&plan.wheel, name, lease_id)
        })
        .await;
        if let Err(error) = set {
            note(&mut restored, error.tool_message());
            // The wheel is wherever the last sweep left it, so naming
            // the call's own filter would pair the reported position
            // with the wrong one. Read it back, and report no filter
            // when even that fails.
            restored.filter = rig.cleanup.get_filter(&plan.wheel).await.ok().flatten();
        }
    }
    // The position follows the filter that is actually in the path.
    // Where the call found the focuser counts only while the path
    // holds the filter it was found under: after a wheel that would
    // not turn back, that position was measured through another
    // filter, and moving to it would be a restore in name only. A
    // wheel that named no filter at the start is the same case — the
    // rounds have since selected one, and there is nothing to put
    // back in the path.
    let restorable = started.filter.is_some() && restored.filter == started.filter;
    let target = restored
        .filter
        .as_deref()
        .and_then(|name| measured.last_measured(name))
        .or_else(|| restorable.then_some(started.position));
    if let Some(target) = target {
        let (reached, failed) =
            settle_at(rig.cleanup, &plan.ctx.focuser_id, target, lease_id).await;
        restored.position = reached;
        if let Some(failed) = failed {
            note(&mut restored, failed);
            // The claim goes when this body ends, so a move `rp` gave
            // up on must not be handed to the next call still
            // travelling.
            note(
                &mut restored,
                wait_until_still(rig.cleanup, &plan.ctx.focuser_id).await,
            );
        }
    } else {
        // Nothing was moved here, but nothing proves the focuser is
        // idle either: a sweep `rp` abandoned mid-travel can still be
        // going, and the claim goes when this body ends. So this path
        // waits as the failed-move path does. What was read goes in
        // the note; the field that means a settled position stays
        // null, because this call put the focuser nowhere.
        note(
            &mut restored,
            wait_until_still(rig.cleanup, &plan.ctx.focuser_id).await,
        );
        let why = if started.filter.is_none() {
            "the wheel named no filter when the call started, so there was nothing to put \
             back in the path and the focuser was left where the last sweep put it"
                .to_owned()
        } else {
            restored.filter.as_ref().map_or_else(
                || {
                    "the wheel would not turn back and the filter it holds could not be \
                     read, so the focuser was left where the last sweep put it"
                        .to_owned()
                },
                |name| {
                    format!(
                        "the wheel holds '{name}', which this call measured nothing \
                         through, so the focuser was left where the last sweep put it"
                    )
                },
            )
        };
        note(&mut restored, why);
    }
    if let Some(error) = &restored.error {
        warn!(train_id = %plan.ctx.train_id, error, "the rig could not be put back");
    }
    restored
}

/// Move the focuser to `target` and prove it landed, trying once more
/// if it did not. `rp` answers a move whose deadline expired while the
/// device was idle with the position it actually reached, so an `Ok`
/// is not on its own a restore; and a move the last sweep abandoned
/// can still be travelling when this one lands.
async fn settle_at(
    rig: &dyn FocusRig,
    focuser_id: &str,
    target: i32,
    lease_id: &str,
) -> (Option<i32>, Option<String>) {
    let mut last = None;
    for _ in 0..2 {
        match put_back_move(rig, focuser_id, target, Some(lease_id)).await {
            Ok(reached) if reached == target => return (Some(reached), None),
            Ok(reached) => last = Some(reached),
            // A move that failed may have travelled before it did,
            // and may still be travelling: `rp` answers a focuser it
            // gave up waiting for while `is_moving` is still true. So
            // there is no settled position to report — the reading is
            // worth having, but it goes in the note, not in a field
            // that means where the focuser was left.
            Err(error) => {
                let note = match rig.get_focuser_position(focuser_id).await {
                    Ok(read) => format!(
                        "{}; the focuser read back at {} and may still be moving",
                        error.tool_message(),
                        read.position
                    ),
                    Err(_) => error.tool_message(),
                };
                return (None, Some(note));
            }
        }
    }
    (
        last,
        last.map(|at| format!("the focuser settled at {at} instead of {target}")),
    )
}

/// Reads to take while waiting for a focuser to stop changing, and
/// the gap between them: ten seconds in all, twice `rp`'s own floor
/// on a move's deadline.
const SETTLE_READS: u32 = 20;
const SETTLE_POLL: std::time::Duration = std::time::Duration::from_millis(500);

/// Wait for the focuser to stop changing, and say how that went.
///
/// A move `rp` gave up on may still be travelling, and so may a sweep
/// it abandoned mid-grid; this provider holds its one-focus-run claim
/// until the tool body ends, so the wait is what keeps the next call
/// from reading a position mid-flight and sweeping from it. Two agreeing reads is the only idleness
/// available: `rp` reports where a focuser is, not whether it is
/// moving. Stopping the travel is `rp`'s to do, not a caller's.
async fn wait_until_still(rig: &dyn FocusRig, focuser_id: &str) -> String {
    let mut last = None;
    let mut unread = false;
    for _ in 0..SETTLE_READS {
        match rig.get_focuser_position(focuser_id).await {
            Ok(read) => {
                if last == Some(read.position) {
                    return format!("the focuser came to rest at {}", read.position);
                }
                last = Some(read.position);
                unread = false;
            }
            // A read that failed says nothing about the focuser, and
            // giving up on one would release the claim on exactly the
            // rig this wait exists for. The pair starts again and the
            // wait runs on; a read that never comes back is named at
            // the end.
            Err(error) => {
                debug!(focuser_id, error = %error, "the focuser could not be read while it settled");
                last = None;
                unread = true;
            }
        }
        tokio::time::sleep(SETTLE_POLL).await;
    }
    let waited = SETTLE_POLL.saturating_mul(SETTLE_READS).as_secs();
    if unread {
        format!("the focuser could not be read in the {waited}s it was given to settle")
    } else {
        format!("the focuser was still moving {waited}s later")
    }
}

/// Add a note to the restore, keeping one already there.
fn note(restored: &mut Restored, note: String) {
    restored.error = Some(match restored.error.take() {
        Some(first) => format!("{first}; {note}"),
        None => note,
    });
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::sizing::Optics;
    use crate::store::LastGood;
    use crate::workflow::{
        rp_frame, CaptureResult, FocuserPosition, MockFocusRig, RefocusPlan, TrainInfo,
    };

    /// A train whose sweep is configured outright, so the tests need no
    /// optics: thirteen points at ±60, step 10 — wide enough that a
    /// filter's own focus is inside the grid the sweep before it left
    /// the focuser in.
    const CONFIGURED: &str = r#"{
        "mcp_server_url": "http://127.0.0.1:1/mcp",
        "trains": {
            "main": {
                "duration": "10ms", "step_size": 10, "half_width": 60,
                "min_fit_points": 3, "max_attempts": 1
            }
        }
    }"#;

    fn config() -> Config {
        crate::config::parse_config(CONFIGURED, "test").unwrap()
    }

    fn filters() -> Vec<String> {
        ["Luminance", "Ha", "OIII"]
            .iter()
            .map(|name| (*name).to_owned())
            .collect()
    }

    /// The rig the procedure drives: a focuser it can move, a wheel it
    /// can turn, and a V per filter — a filter with no vertex measures
    /// starless frames, as a narrowband filter on a poor night does.
    #[derive(Clone)]
    struct Bench {
        position: Arc<Mutex<i32>>,
        filter: Arc<Mutex<String>>,
        vertices: Arc<BTreeMap<String, i32>>,
        /// Moves to answer before `move_focuser` starts answering with
        /// `ends`, and what it answers with then.
        budget: Arc<Mutex<Option<(u32, Ends)>>>,
        /// Whether `get_filter` names the filter in the path; a wheel
        /// between positions names none.
        names_filter: Arc<Mutex<bool>>,
        /// Whether the guiding train shares this focuser.
        guide_coupled: Arc<Mutex<bool>>,
        /// Resume calls the put-back client has answered, and whether
        /// the first of them fails.
        resumes: Arc<Mutex<u32>>,
        first_resume_fails: Arc<Mutex<bool>>,
        /// What a failed move says, for a rig whose words matter.
        failure_text: Arc<Mutex<String>>,
        /// Train reads to answer before the camera is a different one.
        train_reads: Arc<Mutex<u32>>,
        swaps_camera_after: Arc<Mutex<Option<u32>>>,
        /// Train reads to answer before the caller has gone away.
        cancels_after: Arc<Mutex<Option<u32>>>,
        /// Train reads to answer before the wheel lists one filter
        /// fewer, as an operator re-listing it would.
        relists_filters_after: Arc<Mutex<Option<u32>>>,
        /// Train reads to answer before the wheel reports the same
        /// filters in another order.
        reorders_filters_after: Arc<Mutex<Option<u32>>>,
        /// The other trains the focuser is in, when this is the guiding
        /// train, whose every sweep takes a train lease.
        guiding: Arc<Mutex<Option<Vec<String>>>>,
        /// The leases taken and released, and the lease each move and
        /// filter change ran under, in order across both clients.
        log: Arc<Mutex<Vec<String>>>,
        /// When the bench was built, and how far every filter's focus
        /// moves for each minute since: the drift a night puts on all
        /// of them alike.
        epoch: tokio::time::Instant,
        drift_per_minute: Arc<Mutex<f64>>,
        /// How long the wheel takes to turn, on a bench whose clock is
        /// paused and so passes only when something waits on it.
        turn: Arc<Mutex<Option<std::time::Duration>>>,
        /// The guider's state, which a stop returns to `idle`.
        guider: Arc<Mutex<&'static str>>,
    }

    /// How a focuser stops answering once its move budget runs out.
    #[derive(Clone, Copy)]
    enum Ends {
        /// The device failed.
        Failed,
        /// `rp` forwarded the caller's cancellation.
        Cancelled,
    }

    impl Bench {
        fn new(at: i32, vertices: &[(&str, i32)]) -> Self {
            Self {
                position: Arc::new(Mutex::new(at)),
                filter: Arc::new(Mutex::new("Luminance".to_owned())),
                vertices: Arc::new(
                    vertices
                        .iter()
                        .map(|(name, vertex)| ((*name).to_owned(), *vertex))
                        .collect(),
                ),
                budget: Arc::new(Mutex::new(None)),
                names_filter: Arc::new(Mutex::new(true)),
                guide_coupled: Arc::new(Mutex::new(false)),
                resumes: Arc::new(Mutex::new(0)),
                first_resume_fails: Arc::new(Mutex::new(false)),
                failure_text: Arc::new(Mutex::new(
                    "move_focuser: the focuser stopped answering".to_owned(),
                )),
                train_reads: Arc::new(Mutex::new(0)),
                swaps_camera_after: Arc::new(Mutex::new(None)),
                cancels_after: Arc::new(Mutex::new(None)),
                relists_filters_after: Arc::new(Mutex::new(None)),
                reorders_filters_after: Arc::new(Mutex::new(None)),
                guiding: Arc::new(Mutex::new(None)),
                log: Arc::new(Mutex::new(Vec::new())),
                epoch: tokio::time::Instant::now(),
                drift_per_minute: Arc::new(Mutex::new(0.0)),
                turn: Arc::new(Mutex::new(None)),
                guider: Arc::new(Mutex::new("idle")),
            }
        }

        /// The guider in `state` when the procedure begins.
        fn guider_in(&self, state: &'static str) {
            *self.guider.lock().unwrap() = state;
        }

        /// Every filter's focus moving `per_minute` steps a minute, and
        /// a wheel that takes `turn` to move: the clock the drift runs
        /// on is the one the wheel turns spend.
        fn drifts(&self, per_minute: f64, turn: std::time::Duration) {
            *self.drift_per_minute.lock().unwrap() = per_minute;
            *self.turn.lock().unwrap() = Some(turn);
        }

        /// Make this the guiding train, its focuser also in `shared_with`.
        fn guides(&self, shared_with: &[&str]) {
            *self.guiding.lock().unwrap() =
                Some(shared_with.iter().map(|id| (*id).to_owned()).collect());
        }

        fn log(&self) -> Vec<String> {
            self.log.lock().unwrap().clone()
        }

        /// The same wheel, read back in another order.
        fn reorders_filters_after(&self, reads: u32) {
            *self.reorders_filters_after.lock().unwrap() = Some(reads);
        }

        /// A wheel re-listed with one filter fewer, once the rig has
        /// been read this many times.
        fn relists_filters_after(&self, reads: u32) {
            *self.relists_filters_after.lock().unwrap() = Some(reads);
        }

        /// A caller that goes away once the rig has been read this
        /// many times — the reads being the procedure's clock, one at
        /// the start and two per sweep.
        fn cancels_after_train_reads(&self, reads: u32) {
            *self.cancels_after.lock().unwrap() = Some(reads);
        }

        /// A train whose camera is swapped out from under the
        /// procedure, as an operator editing the equipment config
        /// mid-run would swap it.
        fn swaps_camera_after(&self, reads: u32) {
            *self.swaps_camera_after.lock().unwrap() = Some(reads);
        }

        /// A focuser that fails saying something in particular.
        fn fails_saying(&self, text: &str) {
            *self.failure_text.lock().unwrap() = text.to_owned();
        }

        fn fails_moving_after(&self, moves: u32) {
            *self.budget.lock().unwrap() = Some((moves, Ends::Failed));
        }

        fn is_cancelled_after(&self, moves: u32) {
            *self.budget.lock().unwrap() = Some((moves, Ends::Cancelled));
        }

        /// A wheel that reports no filter in the path, as one between
        /// positions does.
        fn names_no_filter(&self) {
            *self.names_filter.lock().unwrap() = false;
        }

        /// A focuser the guiding train shares, whose first resume
        /// fails — the one case that leaves corrections paused with
        /// no put-back to undo it.
        fn couples_guiding_and_loses_the_first_resume(&self) {
            *self.guide_coupled.lock().unwrap() = true;
            *self.first_resume_fails.lock().unwrap() = true;
        }

        fn resumes(&self) -> u32 {
            *self.resumes.lock().unwrap()
        }

        fn at(&self) -> i32 {
            *self.position.lock().unwrap()
        }

        fn in_path(&self) -> String {
            self.filter.lock().unwrap().clone()
        }

        /// The active client: every read and write a sweep makes.
        fn rig(&self) -> MockFocusRig {
            let mut rig = MockFocusRig::new();
            let reads = Arc::clone(&self.train_reads);
            let swaps = Arc::clone(&self.swaps_camera_after);
            let relists = Arc::clone(&self.relists_filters_after);
            let reorders = Arc::clone(&self.reorders_filters_after);
            let guiding = Arc::clone(&self.guiding);
            rig.expect_get_train_info().returning(move |_| {
                let seen = {
                    let mut seen = reads.lock().unwrap();
                    *seen = seen.saturating_add(1);
                    *seen
                };
                let swapped = swaps.lock().unwrap().is_some_and(|after| seen > after);
                let relisted = relists.lock().unwrap().is_some_and(|after| seen > after);
                let reordered = reorders.lock().unwrap().is_some_and(|after| seen > after);
                let guiding = guiding.lock().unwrap().clone();
                Box::pin(async move {
                    let mut info = train_info(true);
                    if let Some(shared_with) = guiding {
                        info.purpose = Some("guiding".to_owned());
                        info.terminal_focuser_shared_with = shared_with;
                    }
                    if swapped {
                        info.camera_id = Some("spare-cam".to_owned());
                    }
                    if relisted {
                        info.filters = Some(vec!["Luminance".to_owned(), "Ha".to_owned()]);
                    }
                    if reordered {
                        let mut names = filters();
                        names.reverse();
                        info.filters = Some(names);
                    }
                    Ok(info)
                })
            });
            let coupled = Arc::clone(&self.guide_coupled);
            rig.expect_get_refocus_plan().returning(move |_| {
                let guide_coupled = *coupled.lock().unwrap();
                Box::pin(async move {
                    Ok(RefocusPlan {
                        guide_coupled,
                        ..RefocusPlan::default()
                    })
                })
            });
            rig.expect_guiding_active()
                .returning(|| Box::pin(async { Ok(true) }));
            rig.expect_pause_guiding()
                .returning(|_| Box::pin(async { Ok(()) }));
            let guider = Arc::clone(&self.guider);
            rig.expect_guider_state().returning(move || {
                let state = *guider.lock().unwrap();
                Box::pin(async move { Ok(Some(state.to_owned())) })
            });
            let (guider, log) = (Arc::clone(&self.guider), Arc::clone(&self.log));
            rig.expect_stop_guiding().returning(move |lease_id| {
                *guider.lock().unwrap() = "idle";
                log.lock().unwrap().push(format!(
                    "stop {}",
                    lease_id.unwrap_or_else(|| "-".to_owned())
                ));
                Box::pin(async { Ok(()) })
            });
            let (guider, log) = (Arc::clone(&self.guider), Arc::clone(&self.log));
            rig.expect_start_guiding().returning(move |lease_id| {
                *guider.lock().unwrap() = "guiding";
                log.lock().unwrap().push(format!(
                    "start {}",
                    lease_id.unwrap_or_else(|| "-".to_owned())
                ));
                Box::pin(async { Ok(()) })
            });
            rig.expect_get_focuser_temperature()
                .returning(|_| Box::pin(async { Ok(Some(11.0)) }));
            let reads = Arc::clone(&self.train_reads);
            let cancels = Arc::clone(&self.cancels_after);
            rig.expect_is_cancelled().returning(move || {
                let seen = *reads.lock().unwrap();
                cancels.lock().unwrap().is_some_and(|after| seen >= after)
            });
            rig.expect_capture().returning(|_, _, _| {
                Box::pin(async {
                    Ok(CaptureResult {
                        document_id: "doc".to_owned(),
                    })
                })
            });
            let log = Arc::clone(&self.log);
            rig.expect_acquire_train_lease()
                .returning(move |lease_id, _| {
                    log.lock().unwrap().push(format!("acquire {lease_id}"));
                    Box::pin(async { Ok(()) })
                });
            self.wire_focuser(&mut rig);
            self.wire_wheel(&mut rig);
            self.wire_measurement(&mut rig);
            rig
        }

        /// The put-back client, which answers the same moves and reads
        /// — and keeps answering after the active one has stopped,
        /// because a cancellation does not reach it.
        fn cleanup(&self) -> MockFocusRig {
            let mut rig = MockFocusRig::new();
            self.wire_moves(&mut rig, &Arc::new(Mutex::new(None)));
            self.wire_wheel(&mut rig);
            let log = Arc::clone(&self.log);
            rig.expect_release_train_lease().returning(move |lease_id| {
                log.lock().unwrap().push(format!("release {lease_id}"));
                Box::pin(async { Ok(true) })
            });
            let resumes = Arc::clone(&self.resumes);
            let loses_first = Arc::clone(&self.first_resume_fails);
            rig.expect_resume_guiding().returning(move |_| {
                let mut seen = resumes.lock().unwrap();
                *seen = seen.saturating_add(1);
                let lost = *seen == 1 && *loses_first.lock().unwrap();
                Box::pin(async move {
                    if lost {
                        return Err(FocusModelError::ToolCall(
                            "resume_guiding: the guider did not answer".to_owned(),
                        ));
                    }
                    Ok(())
                })
            });
            rig
        }

        fn wire_focuser(&self, rig: &mut MockFocusRig) {
            let budget = Arc::clone(&self.budget);
            self.wire_moves(rig, &budget);
        }

        fn wire_moves(&self, rig: &mut MockFocusRig, budget: &Arc<Mutex<Option<(u32, Ends)>>>) {
            let position = Arc::clone(&self.position);
            rig.expect_get_focuser_position().returning(move |_| {
                let position = *position.lock().unwrap();
                Box::pin(async move {
                    Ok(FocuserPosition {
                        position,
                        ..FocuserPosition::default()
                    })
                })
            });
            let position = Arc::clone(&self.position);
            let budget = Arc::clone(budget);
            let failure_text = Arc::clone(&self.failure_text);
            let log = Arc::clone(&self.log);
            rig.expect_move_focuser().returning(move |_, to, lease_id| {
                log.lock()
                    .unwrap()
                    .push(format!("move {to} {}", lease_id.as_deref().unwrap_or("-")));
                let spent = {
                    let mut budget = budget.lock().unwrap();
                    match budget.as_mut() {
                        Some((0, ends)) => Some(*ends),
                        Some((left, _)) => {
                            *left -= 1;
                            None
                        }
                        None => None,
                    }
                };
                match spent {
                    Some(Ends::Failed) => {
                        let text = failure_text.lock().unwrap().clone();
                        return Box::pin(async move { Err(FocusModelError::ToolCall(text)) });
                    }
                    Some(Ends::Cancelled) => {
                        return Box::pin(async {
                            Err(FocusModelError::Cancelled(
                                "the caller cancelled the focus run".to_owned(),
                            ))
                        })
                    }
                    None => {}
                }
                *position.lock().unwrap() = to;
                Box::pin(async move { Ok(to) })
            });
        }

        fn wire_wheel(&self, rig: &mut MockFocusRig) {
            let filter = Arc::clone(&self.filter);
            let names = Arc::clone(&self.names_filter);
            rig.expect_get_filter().returning(move |_| {
                let named = *names.lock().unwrap();
                let filter = filter.lock().unwrap().clone();
                Box::pin(async move { Ok(named.then_some(filter)) })
            });
            let filter = Arc::clone(&self.filter);
            let log = Arc::clone(&self.log);
            let turn = Arc::clone(&self.turn);
            rig.expect_set_filter().returning(move |_, name, lease_id| {
                log.lock().unwrap().push(format!(
                    "filter {name} {}",
                    lease_id.as_deref().unwrap_or("-")
                ));
                *filter.lock().unwrap() = name.to_owned();
                let turn = *turn.lock().unwrap();
                Box::pin(async move {
                    if let Some(turn) = turn {
                        tokio::time::sleep(turn).await;
                    }
                    Ok(())
                })
            });
        }

        fn wire_measurement(&self, rig: &mut MockFocusRig) {
            let position = Arc::clone(&self.position);
            let filter = Arc::clone(&self.filter);
            let vertices = Arc::clone(&self.vertices);
            let epoch = self.epoch;
            let drift_per_minute = Arc::clone(&self.drift_per_minute);
            rig.expect_measure_stars()
                .returning(move |_, _, _, _, stars| {
                    let at = *position.lock().unwrap();
                    let vertex = vertices.get(&*filter.lock().unwrap()).copied();
                    let drift =
                        *drift_per_minute.lock().unwrap() * epoch.elapsed().as_secs_f64() / 60.0;
                    let hfr =
                        vertex.map(|vertex| ((f64::from(at - vertex) - drift) / 10.0).hypot(1.0));
                    Box::pin(async move { Ok(rp_frame(hfr, 100, stars)) })
                });
        }
    }

    fn train_info(wheel: bool) -> TrainInfo {
        TrainInfo {
            camera_id: Some("main-cam".to_owned()),
            filter_wheel_id: wheel.then(|| "main-fw".to_owned()),
            filters: wheel.then(filters),
            filter_wavelengths_nm: None,
            terminal_focuser_id: Some("main-focuser".to_owned()),
            terminal_focuser_shared_with: Vec::new(),
            purpose: None,
            optics: Optics::default(),
        }
    }

    /// A record the train's identity matches, holding offsets measured
    /// against `reference` on an earlier night.
    fn seeded(reference: &str) -> crate::store::FocusRecord {
        let mut record = crate::store::FocusRecord::new(
            "main",
            Some("main-focuser"),
            Some("main-cam"),
            Some(filters()),
        );
        record.set_offsets(
            Some(reference),
            [("Ha".to_owned(), 46), ("OIII".to_owned(), -20)].into(),
        );
        record
    }

    fn params(rounds: u32) -> OffsetsParams {
        OffsetsParams {
            train_id: "main".to_owned(),
            rounds: Some(rounds),
            ..OffsetsParams::default()
        }
    }

    async fn run(bench: &Bench, store: &FocusStore, params: &OffsetsParams) -> Result<OffsetsView> {
        let active = bench.rig();
        let cleanup = bench.cleanup();
        determine_filter_offsets(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            store,
            &config(),
            params,
            &NoProgress,
        )
        .await
    }

    // --- the median -----------------------------------------------------

    /// Two rounds is the default, so the even split is the common case:
    /// the two differences are averaged, and a half step goes away from
    /// zero rather than towards it, an offset being whole steps.
    #[test]
    fn the_median_of_an_even_split_is_the_mean_rounded_away_from_zero() {
        assert_eq!(median(&[45, 46]), Some(46));
        assert_eq!(median(&[-45, -46]), Some(-46));
        assert_eq!(median(&[45, 47]), Some(46));
        assert_eq!(median(&[46, 46]), Some(46));
    }

    #[test]
    fn an_odd_count_takes_the_middle_difference() {
        assert_eq!(median(&[10]), Some(10));
        assert_eq!(median(&[3, 1, 2]), Some(2));
        assert_eq!(median(&[-9, 100, 4, 5, 6]), Some(5));
        assert_eq!(median(&[]), None);
    }

    // --- the procedure --------------------------------------------------

    /// Each round focuses the reference and then each other filter, and
    /// one more reference sweep closes the last round, so every filter
    /// is measured between two reference sweeps.
    #[tokio::test]
    async fn every_filter_is_measured_against_the_reference_each_round() {
        let store = FocusStore::in_memory();
        let bench = Bench::new(
            25_000,
            &[("Luminance", 25_000), ("Ha", 25_030), ("OIII", 24_980)],
        );

        let view = run(&bench, &store, &params(2)).await.unwrap();

        assert_eq!(view.reference, "Luminance");
        assert_eq!(view.offsets.get("Luminance"), Some(&0));
        assert_eq!(view.offsets.get("Ha"), Some(&30));
        assert_eq!(view.offsets.get("OIII"), Some(&-20));
        assert_eq!(view.differences.get("Ha"), Some(&vec![30, 30]));
        assert_eq!(
            view.drift.get("Ha"),
            Some(&vec![0, 0]),
            "a focus that held still"
        );
        let walked: Vec<(u32, &str)> = view
            .sweeps
            .iter()
            .map(|sweep| (sweep.round, sweep.filter.as_str()))
            .collect();
        assert_eq!(
            walked,
            [
                (1, "Luminance"),
                (1, "Ha"),
                (1, "OIII"),
                (2, "Luminance"),
                (2, "Ha"),
                (2, "OIII"),
                (2, "Luminance"),
            ],
            "three filters, twice, and the reference closing the last round"
        );
        assert!(view.unmeasured.is_empty(), "{:?}", view.unmeasured);
        assert!(view.recorded.offsets_written);
        assert_eq!(view.recorded.runs, Some(7));
        assert_eq!(view.model, "empty", "no record before this call");

        let record = store.get("main").await.unwrap().unwrap();
        assert_eq!(record.reference_filter.as_deref(), Some("Luminance"));
        assert_eq!(record.offset_for(Some("Ha")), Some(30));
        assert_eq!(record.run_count(None), 7);
    }

    /// The wheel goes back to the filter the call found in the path,
    /// and the focuser to that filter's own measured position — a place
    /// a sweep found, not one the offsets computed.
    #[tokio::test]
    async fn the_rig_goes_back_to_the_filter_the_call_found() {
        let store = FocusStore::in_memory();
        let bench = Bench::new(
            25_000,
            &[("Luminance", 25_000), ("Ha", 25_030), ("OIII", 24_980)],
        );
        *bench.filter.lock().unwrap() = "Ha".to_owned();

        let view = run(&bench, &store, &params(1)).await.unwrap();

        assert_eq!(view.restored.filter.as_deref(), Some("Ha"));
        assert_eq!(view.restored.position, Some(25_030));
        assert_eq!(view.restored.error, None);
        assert_eq!(bench.in_path(), "Ha");
        assert_eq!(bench.at(), 25_030);
    }

    /// A wheel that names no filter at the start has nothing to put
    /// back in the path: the rounds have selected one since, and
    /// reporting the starting position beside a null filter would pair
    /// a position with a path that was never restored.
    #[tokio::test]
    async fn a_wheel_that_named_no_filter_is_not_reported_as_restored() {
        let store = FocusStore::in_memory();
        let bench = Bench::new(
            25_000,
            &[("Luminance", 25_000), ("Ha", 25_030), ("OIII", 24_980)],
        );
        bench.names_no_filter();

        let view = run(&bench, &store, &params(1)).await.unwrap();

        assert_eq!(view.restored.filter, None);
        assert!(
            view.restored
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("named no filter when the call started"),
            "{:?}",
            view.restored
        );
        assert!(
            view.restored
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("came to rest"),
            "the claim is not handed on until the focuser stops: {:?}",
            view.restored
        );
        assert_eq!(
            bench.at(),
            25_000,
            "the focuser stays where the last sweep, the closing one, put it"
        );
    }

    /// A filter whose frames carry no stars keeps no offset and is
    /// named with why; the filters that did confirm are still written.
    #[tokio::test]
    async fn a_filter_that_never_confirms_is_named_rather_than_guessed() {
        let store = FocusStore::in_memory();
        let bench = Bench::new(25_000, &[("Luminance", 25_000), ("Ha", 25_030)]);

        let view = run(&bench, &store, &params(1)).await.unwrap();

        assert_eq!(view.offsets.get("Ha"), Some(&30));
        assert!(!view.offsets.contains_key("OIII"));
        assert_eq!(view.unmeasured.len(), 1);
        let unmeasured = view.unmeasured.first().unwrap();
        assert_eq!(unmeasured.filter, "OIII");
        assert_eq!(
            unmeasured.why,
            "no sweep of 'OIII' confirmed between two confirmed reference sweeps"
        );
        let starless = view
            .sweeps
            .iter()
            .find(|sweep| sweep.filter == "OIII")
            .unwrap();
        assert!(!starless.confirmed);
        assert!(
            starless.error.as_deref().unwrap().contains("not enough"),
            "{starless:?}"
        );
    }

    /// A reference sweep that did not confirm gives no filter anything
    /// to difference against — and when none does, the call refuses to
    /// write rather than inventing an offset.
    #[tokio::test]
    async fn a_reference_that_never_confirms_leaves_nothing_to_write() {
        let store = FocusStore::in_memory();
        let bench = Bench::new(25_000, &[("Ha", 25_030), ("OIII", 24_980)]);

        let err = run(&bench, &store, &params(1)).await.unwrap_err();

        assert_eq!(
            err.tool_message(),
            "no filter was measured against 'Luminance': 2 of 4 sweeps did not confirm"
        );
        let record = store.get("main").await.unwrap().unwrap();
        assert_eq!(record.reference_filter, None, "nothing was written");
        assert_eq!(record.run_count(None), 4, "every sweep is still recorded");
    }

    /// A device that failed would meet every remaining sweep the same
    /// way, so the procedure stops there — and still puts the rig back.
    #[tokio::test]
    async fn a_failed_device_ends_the_procedure() {
        let store = FocusStore::in_memory();
        let bench = Bench::new(25_000, &[("Luminance", 25_000), ("Ha", 25_030)]);
        // Enough moves for the first sweep and its confirmation, then
        // the focuser stops answering part way through the second.
        bench.fails_moving_after(20);

        let err = run(&bench, &store, &params(2)).await.unwrap_err();

        assert!(
            err.tool_message().contains("the focuser stopped answering"),
            "{err}"
        );
        let record = store.get("main").await.unwrap().unwrap();
        assert!(
            record.run_count(None) < 7,
            "the procedure stopped rather than walking every round"
        );
    }

    /// A call that measures part of the wheel leaves the rest of the
    /// stored offsets alone: they are still differences against the
    /// same reference, and this call measured nothing that contradicts
    /// them.
    #[tokio::test]
    async fn a_subset_call_keeps_the_offsets_it_did_not_measure() {
        let store = FocusStore::in_memory();
        store.put(seeded("Luminance")).await.unwrap();
        let bench = Bench::new(25_000, &[("Luminance", 25_000), ("Ha", 25_030)]);
        let subset = OffsetsParams {
            filters: Some(vec!["Luminance".to_owned(), "Ha".to_owned()]),
            ..params(1)
        };

        let view = run(&bench, &store, &subset).await.unwrap();

        assert!(
            view.recorded.offsets_dropped.is_empty(),
            "{:?}",
            view.recorded.offsets_dropped
        );
        let record = store.get("main").await.unwrap().unwrap();
        assert_eq!(record.offset_for(Some("Ha")), Some(30), "measured again");
        assert_eq!(record.offset_for(Some("OIII")), Some(-20), "left alone");
    }

    /// A filter this call could not place keeps whatever the record
    /// held for it: an offset measured on an earlier night is better
    /// than none, and tonight's clouds do not unmeasure it. The
    /// result says both things — the offset the record carries, and
    /// that this call measured nothing for that filter.
    #[tokio::test]
    async fn a_filter_this_call_could_not_place_keeps_what_the_record_held() {
        let store = FocusStore::in_memory();
        store.put(seeded("Luminance")).await.unwrap();
        // OIII has no vertex, so its frames carry no stars.
        let bench = Bench::new(25_000, &[("Luminance", 25_000), ("Ha", 25_030)]);

        let view = run(&bench, &store, &params(1)).await.unwrap();

        assert_eq!(view.offsets.get("Ha"), Some(&30), "measured again");
        assert_eq!(
            view.offsets.get("OIII"),
            Some(&-20),
            "the record's, and this call took nothing away"
        );
        assert_eq!(view.unmeasured.len(), 1);
        assert_eq!(view.unmeasured.first().unwrap().filter, "OIII");
    }

    /// Changing the reference invalidates what the old offsets were
    /// differences against, so they go rather than being carried onto a
    /// filter they were never measured against — and they are named.
    #[tokio::test]
    async fn changing_the_reference_drops_the_offsets_it_invalidates() {
        let store = FocusStore::in_memory();
        store.put(seeded("Luminance")).await.unwrap();
        let bench = Bench::new(25_030, &[("Luminance", 25_000), ("Ha", 25_030)]);
        let rebased = OffsetsParams {
            filters: Some(vec!["Ha".to_owned(), "Luminance".to_owned()]),
            reference: Some("Ha".to_owned()),
            ..params(1)
        };

        let view = run(&bench, &store, &rebased).await.unwrap();

        assert_eq!(view.recorded.offsets_dropped, vec!["OIII".to_owned()]);
        let record = store.get("main").await.unwrap().unwrap();
        assert_eq!(record.reference_filter.as_deref(), Some("Ha"));
        assert_eq!(record.offset_for(Some("Luminance")), Some(-30));
        assert_eq!(record.offset_for(Some("OIII")), None);
    }

    /// A put-back that did not land leaves the focuser somewhere the
    /// next sweep would measure from, so it ends the procedure like any
    /// other device failure — and the caller is told, rather than
    /// reading it in the log.
    #[tokio::test]
    async fn a_put_back_that_did_not_land_ends_the_procedure() {
        let store = FocusStore::in_memory();
        let bench = Bench::new(25_000, &[]);
        let active = bench.rig();
        let mut cleanup = MockFocusRig::new();
        cleanup
            .expect_release_train_lease()
            .returning(|_| Box::pin(async { Ok(true) }));
        cleanup
            .expect_get_filter()
            .returning(|_| Box::pin(async { Ok(Some("Luminance".to_owned())) }));
        cleanup
            .expect_set_filter()
            .returning(|_, _, _| Box::pin(async { Ok(()) }));
        cleanup.expect_get_focuser_position().returning(|_| {
            Box::pin(async {
                Ok(FocuserPosition {
                    position: 25_000,
                    ..FocuserPosition::default()
                })
            })
        });
        cleanup.expect_move_focuser().returning(|_, _, _| {
            Box::pin(async {
                Err(FocusModelError::ToolCall(
                    "move_focuser: the focuser is not responding".to_owned(),
                ))
            })
        });

        let err = determine_filter_offsets(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config(),
            &params(1),
            &NoProgress,
        )
        .await
        .unwrap_err();

        assert!(
            err.tool_message().contains("the focuser is not responding"),
            "{err}"
        );
        let record = store.get("main").await.unwrap().unwrap();
        assert_eq!(
            record.run_count(None),
            1,
            "the procedure stopped at the first sweep"
        );
    }

    /// A cancellation reaches the procedure the way it reaches a
    /// sweep, through the `rp` call in flight. It stops the rounds
    /// where they are, leaves the record without an offsets write, and
    /// still puts the rig back — the restore runs on the client the
    /// cancellation cannot reach.
    #[tokio::test]
    async fn a_cancelled_sweep_stops_the_rounds_and_still_puts_the_rig_back() {
        let store = FocusStore::in_memory();
        let bench = Bench::new(
            25_000,
            &[("Luminance", 25_000), ("Ha", 25_030), ("OIII", 24_980)],
        );
        // Through the first sweep and its confirmation, then part way
        // into the second.
        bench.is_cancelled_after(20);

        let err = run(&bench, &store, &params(2)).await.unwrap_err();

        assert!(err.is_cancelled(), "{err}");
        let record = store.get("main").await.unwrap().unwrap();
        assert_eq!(record.reference_filter, None, "no offsets were written");
        assert!(
            record.run_count(None) < 7,
            "the rounds stopped where the cancellation landed"
        );
        assert_eq!(bench.in_path(), "Luminance", "the wheel went back");
        assert_eq!(bench.at(), 25_000, "and the focuser with it");
    }

    /// A record trained on another camera is reset by the first sweep,
    /// and the result still says so: by the time the offsets are
    /// written the record reads fresh, and reporting "fresh" would
    /// hide the reset this very call caused.
    #[tokio::test]
    async fn the_result_reports_the_reset_the_procedure_caused() {
        let store = FocusStore::in_memory();
        let record = crate::store::FocusRecord::new(
            "main",
            Some("main-focuser"),
            Some("retired-cam"),
            Some(filters()),
        );
        store.put(record).await.unwrap();
        let bench = Bench::new(
            25_000,
            &[("Luminance", 25_000), ("Ha", 25_030), ("OIII", 24_980)],
        );

        let view = run(&bench, &store, &params(1)).await.unwrap();

        assert_eq!(
            view.model,
            "reset: camera_id changed from retired-cam to main-cam"
        );
    }

    #[tokio::test]
    async fn a_call_onto_a_matching_record_reports_it_fresh() {
        let store = FocusStore::in_memory();
        let record = crate::store::FocusRecord::new(
            "main",
            Some("main-focuser"),
            Some("main-cam"),
            Some(filters()),
        );
        store.put(record).await.unwrap();
        let bench = Bench::new(
            25_000,
            &[("Luminance", 25_000), ("Ha", 25_030), ("OIII", 24_980)],
        );

        let view = run(&bench, &store, &params(1)).await.unwrap();

        assert_eq!(view.model, "fresh");
    }

    /// A sweep that fell back measured a position: the lowest sample it
    /// accepted. That is where the focuser is left when its filter goes
    /// back in the path, rather than the place the call started from —
    /// which was measured through some other filter, or not at all. The
    /// differences stay stricter and take confirmed positions only.
    #[test]
    fn a_fallback_position_is_still_where_the_focuser_is_left() {
        let sweep = |filter: &str, confirmed, position| OffsetSweep {
            round: 1,
            filter: filter.to_owned(),
            confirmed,
            position: Some(position),
            hfr: Some(1.0),
            error: None,
            elapsed_s: 0.0,
            not_recorded: None,
        };
        let measured = Measured {
            sweeps: vec![
                sweep("Luminance", true, 25_000),
                sweep("Ha", false, 25_030),
                sweep("OIII", true, 24_980),
            ],
            ..Measured::default()
        };

        assert_eq!(measured.last_measured("Ha"), Some(25_030));
        assert_eq!(measured.last_measured("Luminance"), Some(25_000));
        assert_eq!(measured.last_measured("SII"), None);
    }

    /// A run the store refused is counted whichever way its sweep
    /// ended: one that focused says so in `not_recorded`, one that
    /// failed carries the marker in the error it already had. A call
    /// that measured nothing has no result to show either on, so the
    /// refusal carries the count.
    #[test]
    fn a_run_the_store_refused_is_counted_whichever_way_the_sweep_ended() {
        let sweep = |confirmed, position, error, not_recorded: Option<&str>| OffsetSweep {
            round: 1,
            filter: "Ha".to_owned(),
            confirmed,
            position,
            hfr: position.map(|_| 1.0),
            error,
            elapsed_s: 0.0,
            not_recorded: not_recorded.map(str::to_owned),
        };
        let measured = Measured {
            sweeps: vec![
                sweep(
                    true,
                    Some(25_030),
                    None,
                    Some("the run could not be recorded: the store is full"),
                ),
                sweep(
                    false,
                    None,
                    Some(format!(
                        "not enough stars: 2 of 9 samples passed the gate; \
                         {RUN_NOT_RECORDED}: the store is full"
                    )),
                    None,
                ),
                sweep(true, Some(25_031), None, None),
            ],
            ..Measured::default()
        };

        assert_eq!(measured.unrecorded(), 2);
        assert_eq!(
            measured.shortfall(),
            "1 of 3 sweeps did not confirm, and 2 of them reached no run in the history"
        );
        assert_eq!(
            measured.missing_runs().unwrap(),
            "2 of them reached no run in the history",
            "a call that fails on the rig names the count too, after its own failure"
        );

        let recorded = Measured {
            sweeps: vec![sweep(
                false,
                None,
                Some("not enough stars".to_owned()),
                None,
            )],
            ..Measured::default()
        };
        assert_eq!(recorded.unrecorded(), 0);
        assert_eq!(recorded.shortfall(), "1 of 1 sweeps did not confirm");
    }

    /// A filter that confirmed and still kept no offset did not fail to
    /// measure: its difference would not fit a focuser position, and
    /// saying it never confirmed would contradict its own sweep.
    #[test]
    fn a_discarded_difference_is_its_own_reason() {
        let mut measured = Measured {
            reference_placed: true,
            ..Measured::default()
        };
        measured.discarded.insert("Ha".to_owned(), 1);
        assert_eq!(
            measured.why_unmeasured("Ha"),
            "'Ha' confirmed, but no difference from the reference fits a focuser position"
        );
        assert_eq!(
            measured.why_unmeasured("OIII"),
            "no sweep of 'OIII' confirmed between two confirmed reference sweeps"
        );
        assert_eq!(
            Measured::default().why_unmeasured("Ha"),
            "no reference sweep confirmed"
        );
    }

    // --- the drift ------------------------------------------------------

    /// A sweep at a moment, confirmed at `position` or failed without
    /// one.
    fn timed(filter: &str, elapsed_s: f64, position: Option<i32>) -> OffsetSweep {
        OffsetSweep {
            round: 1,
            filter: filter.to_owned(),
            confirmed: position.is_some(),
            position,
            hfr: position.map(|_| 1.0),
            error: position.is_none().then(|| "not enough stars".to_owned()),
            elapsed_s,
            not_recorded: None,
        }
    }

    fn differenced(sweeps: Vec<OffsetSweep>) -> Measured {
        let mut measured = Measured {
            sweeps,
            ..Measured::default()
        };
        measured.difference("Luminance");
        measured
    }

    /// Focus that drifts while the wheel turns does not reach the
    /// offsets. Every filter's focus rises a step a minute and the
    /// wheel takes five minutes to turn, so a filter swept ten minutes
    /// after its round's reference reads ten steps high against it.
    /// Against the reference interpolated to its own moment, it reads
    /// what the optics have, and the result says by how much each
    /// difference was corrected.
    #[tokio::test(start_paused = true)]
    async fn focus_that_drifts_while_the_wheel_turns_does_not_reach_the_offsets() {
        let store = FocusStore::in_memory();
        let bench = Bench::new(
            25_000,
            &[("Luminance", 25_000), ("Ha", 25_030), ("OIII", 24_980)],
        );
        bench.drifts(1.0, std::time::Duration::from_secs(300));

        let view = run(&bench, &store, &params(2)).await.unwrap();

        let walked: Vec<(f64, Option<i32>)> = view
            .sweeps
            .iter()
            .map(|sweep| (sweep.elapsed_s, sweep.position))
            .collect();
        assert_eq!(
            walked,
            [
                (0.0, Some(25_000)),
                (300.0, Some(25_035)),
                (600.0, Some(24_990)),
                (900.0, Some(25_015)),
                (1200.0, Some(25_050)),
                (1500.0, Some(25_005)),
                (1800.0, Some(25_030)),
            ],
            "each sweep focused where the drift had taken its filter"
        );
        assert_eq!(view.differences.get("Ha"), Some(&vec![30, 30]));
        assert_eq!(view.differences.get("OIII"), Some(&vec![-20, -20]));
        assert_eq!(view.drift.get("Ha"), Some(&vec![5, 5]));
        assert_eq!(view.drift.get("OIII"), Some(&vec![10, 10]));
        assert_eq!(view.offsets.get("Ha"), Some(&30));
        assert_eq!(view.offsets.get("OIII"), Some(&-20));
    }

    /// A reference sweep that did not confirm is passed over, not the
    /// round it opened: the filters either side of it are bracketed by
    /// the nearest confirmed reference sweeps instead, over the longer
    /// span between them.
    #[test]
    fn a_reference_sweep_that_did_not_confirm_is_passed_over() {
        let measured = differenced(vec![
            timed("Luminance", 0.0, Some(25_000)),
            timed("Ha", 300.0, Some(25_027)),
            timed("Luminance", 600.0, None),
            timed("Ha", 900.0, Some(25_021)),
            timed("Luminance", 1200.0, Some(24_988)),
        ]);

        assert_eq!(measured.drift.get("Ha"), Some(&vec![-3, -9]));
        assert_eq!(measured.differences.get("Ha"), Some(&vec![30, 30]));
    }

    /// A filter sweep with a confirmed reference sweep on one side only
    /// contributes nothing: one reference position cannot tell drift
    /// from offset, and taking it alone would put the drift back.
    #[test]
    fn a_filter_sweep_with_a_reference_on_one_side_only_contributes_nothing() {
        let measured = differenced(vec![
            timed("Luminance", 0.0, None),
            timed("Ha", 300.0, Some(25_030)),
            timed("Luminance", 600.0, Some(25_000)),
            timed("Ha", 900.0, Some(25_028)),
            timed("Luminance", 1200.0, None),
        ]);

        assert!(
            measured.differences.is_empty(),
            "{:?}",
            measured.differences
        );
        assert!(measured.reference_placed);
        assert_eq!(
            measured.why_unmeasured("Ha"),
            "no sweep of 'Ha' confirmed between two confirmed reference sweeps"
        );
    }

    /// The drift is whole steps, half a step going away from zero as an
    /// offset's does, and a bracket whose ends answered at the same
    /// moment has no time to place a sweep in, so it takes the midpoint.
    #[test]
    fn drift_is_whole_steps_and_a_bracket_without_time_takes_its_midpoint() {
        assert_eq!(drift_at(1.0, (0.0, 0), (2.0, 5)), 3);
        assert_eq!(drift_at(1.0, (0.0, 0), (2.0, -5)), -3);
        assert_eq!(drift_at(5.0, (5.0, 100), (5.0, 90)), -5);
    }

    /// Progress counts the closing sweep among the sweeps the
    /// procedure will run, and names it, so its tick does not read as
    /// a round of its own.
    #[tokio::test]
    async fn progress_counts_and_names_the_closing_sweep() {
        #[derive(Default)]
        struct Ticks(Mutex<Vec<(f64, Option<f64>, String)>>);

        #[async_trait::async_trait]
        impl Progress for Ticks {
            async fn tick(&self, progress: f64, total: Option<f64>, message: String) {
                self.0.lock().unwrap().push((progress, total, message));
            }
        }

        let store = FocusStore::in_memory();
        let bench = Bench::new(
            25_000,
            &[("Luminance", 25_000), ("Ha", 25_030), ("OIII", 24_980)],
        );
        let ticks = Ticks::default();
        let active = bench.rig();
        let cleanup = bench.cleanup();

        determine_filter_offsets(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config(),
            &params(1),
            &ticks,
        )
        .await
        .unwrap();

        let ticks = ticks.0.lock().unwrap();
        let counted: Vec<(f64, Option<f64>)> = ticks
            .iter()
            .map(|(progress, total, _)| (*progress, *total))
            .collect();
        assert_eq!(
            counted,
            [
                (1.0, Some(4.0)),
                (2.0, Some(4.0)),
                (3.0, Some(4.0)),
                (4.0, Some(4.0))
            ]
        );
        let messages: Vec<&str> = ticks
            .iter()
            .map(|(_, _, message)| message.as_str())
            .collect();
        assert_eq!(
            messages,
            [
                "round 1/1 Luminance: focused at 25000, HFR 1.00",
                "round 1/1 Ha: focused at 25030, HFR 1.00",
                "round 1/1 OIII: focused at 24980, HFR 1.00",
                "round 1/1 Luminance (closing): focused at 25000, HFR 1.00",
            ]
        );
    }

    /// A sweep that focused and then could not resume guiding ends the
    /// procedure without a put-back to undo its own pause — that path
    /// leaves corrections paused, and it is the one the procedure has
    /// to clean up after. It tries the resume once more on its way
    /// out, on the client a cancellation cannot reach.
    #[tokio::test]
    async fn a_procedure_that_died_holding_a_pause_resumes_on_its_way_out() {
        let store = FocusStore::in_memory();
        let bench = Bench::new(25_000, &[("Luminance", 25_000), ("Ha", 25_030)]);
        bench.couples_guiding_and_loses_the_first_resume();

        let err = run(&bench, &store, &params(1)).await.unwrap_err();

        assert!(
            err.tool_message().contains("guiding could not be resumed"),
            "{err}"
        );
        assert_eq!(
            bench.resumes(),
            2,
            "the sweep's own resume, then the procedure's on the way out"
        );
    }

    /// A sweep that failed and then could not resume the guiding it
    /// paused leaves that pause behind too — its put-back ran, and the
    /// resume inside it did not. The procedure finishes it on the way
    /// out, as it does for the sweep that focused first.
    #[tokio::test]
    async fn a_sweep_whose_put_back_could_not_resume_is_finished_on_the_way_out() {
        let store = FocusStore::in_memory();
        let bench = Bench::new(25_000, &[("Luminance", 25_000), ("Ha", 25_030)]);
        bench.couples_guiding_and_loses_the_first_resume();
        bench.fails_moving_after(6);

        let err = run(&bench, &store, &params(1)).await.unwrap_err();

        assert!(
            err.tool_message().contains("guiding could not be resumed"),
            "{err}"
        );
        assert_eq!(
            bench.resumes(),
            2,
            "the put-back's resume, then the procedure's on the way out"
        );
    }

    /// What the sweeps report decides the resume, not what their
    /// errors read like. A rig that fails in the words of a resume
    /// that did not land, on a train no guider shares, has left no
    /// pause — and none is undone.
    #[tokio::test]
    async fn a_failure_that_only_sounds_like_a_pause_pulses_no_guider() {
        let store = FocusStore::in_memory();
        let bench = Bench::new(25_000, &[("Luminance", 25_000), ("Ha", 25_030)]);
        bench.fails_saying("move_focuser: guiding could not be resumed");
        bench.fails_moving_after(6);

        let err = run(&bench, &store, &params(1)).await.unwrap_err();

        assert!(
            err.tool_message().contains("guiding could not be resumed"),
            "{err}"
        );
        assert_eq!(
            bench.resumes(),
            0,
            "nothing paused this train's guider, so nothing resumes it"
        );
    }

    /// A train is configuration, and an operator can edit it while the
    /// rounds run. A sweep measured through a different camera is not
    /// this call's to average into a difference, so the procedure ends
    /// rather than write offsets that mix two rigs.
    #[tokio::test]
    async fn a_train_that_changed_under_the_procedure_writes_nothing() {
        let store = FocusStore::in_memory();
        store.put(seeded("Luminance")).await.unwrap();
        // The focuser starts away from the vertex, so a restore to
        // the sweep's measured focus would read differently from a
        // restore to where the call found it.
        let bench = Bench::new(24_970, &[("Luminance", 25_000), ("Ha", 25_030)]);
        // The call resolves the train, the first sweep reads it, and
        // the swap lands before the read that follows that sweep.
        bench.swaps_camera_after(2);

        let err = run(&bench, &store, &params(1)).await.unwrap_err();

        assert!(
            err.tool_message().contains("changed under the procedure"),
            "{err}"
        );
        assert!(
            err.tool_message().contains("'main-cam' and is 'spare-cam'"),
            "{err}"
        );
        assert_eq!(
            bench.at(),
            24_970,
            "the restore goes to where this call found the focuser, not to what the \
             sweep measured after the swap"
        );
        let record = store.get("main").await.unwrap().unwrap();
        assert_eq!(
            record.offset_for(Some("Ha")),
            Some(46),
            "the record keeps the night it was measured on"
        );
        assert_eq!(
            record.run_count(None),
            1,
            "the sweep that ran is in the history, as every sweep is"
        );
    }

    /// A cancellation that arrives after the last sweep still ends the
    /// procedure: the record is the one lasting mark a cancelled call
    /// would leave, and the sweeps are in the history either way.
    #[tokio::test]
    async fn a_cancellation_after_the_last_sweep_writes_no_offsets() {
        let store = FocusStore::in_memory();
        store.put(seeded("Luminance")).await.unwrap();
        let bench = Bench::new(25_000, &[("Luminance", 25_000), ("Ha", 25_030)]);
        // One read resolves the train and two follow each sweep, so
        // the seventh is the closing sweep's: the caller goes away
        // with every measurement taken and nothing yet written.
        bench.cancels_after_train_reads(7);

        let err = run(&bench, &store, &params(1)).await.unwrap_err();

        assert!(err.is_cancelled(), "{err}");
        let record = store.get("main").await.unwrap().unwrap();
        assert_eq!(
            record.offset_for(Some("Ha")),
            Some(46),
            "the night this call measured is not written over a cancellation"
        );
    }

    /// A wheel re-listed mid-procedure ends it too, though nothing
    /// moved because of it. The filter set is part of the identity a
    /// record is valid at, so sweeps under a new set replace the
    /// record and the final write would replace it back — the runs of
    /// this very procedure dropped twice over.
    #[tokio::test]
    async fn a_wheel_relisted_under_the_procedure_ends_it() {
        let store = FocusStore::in_memory();
        store.put(seeded("Luminance")).await.unwrap();
        let bench = Bench::new(25_000, &[("Luminance", 25_000), ("Ha", 25_030)]);
        bench.relists_filters_after(2);

        let err = run(&bench, &store, &params(1)).await.unwrap_err();

        assert!(err.tool_message().contains("the filter set was"), "{err}");
        let record = store.get("main").await.unwrap().unwrap();
        assert_eq!(record.offset_for(Some("Ha")), Some(46));
    }

    /// A wheel read back in another order is the same wheel. The
    /// filters are a set to the record's staleness and to this check
    /// alike, so a reordered list costs the procedure nothing.
    #[tokio::test]
    async fn a_wheel_read_back_in_another_order_is_the_same_wheel() {
        let store = FocusStore::in_memory();
        let bench = Bench::new(25_000, &[("Luminance", 25_000), ("Ha", 25_030)]);
        bench.reorders_filters_after(1);

        let view = run(&bench, &store, &params(1)).await.unwrap();

        assert_eq!(view.offsets.get("Ha"), Some(&30));
    }

    /// A difference that does not fit a focuser position is no
    /// difference. Two filters focused at opposite ends of an `i32`
    /// cannot be subtracted, and the answer is to measure nothing for
    /// that filter rather than to clamp: a clamped offset is a
    /// position, and a later call would move a focuser to it.
    #[tokio::test]
    async fn a_difference_too_wide_for_a_focuser_position_is_not_clamped() {
        let store = FocusStore::in_memory();
        // Each filter is predicted to its own last good focus, so
        // each sweep walks a small grid around a reachable vertex.
        let far_out = i32::MAX.saturating_sub(100_000);
        let far_in = i32::MIN.saturating_add(100_000);
        let mut record = crate::store::FocusRecord::new(
            "main",
            Some("main-focuser"),
            Some("main-cam"),
            Some(filters()),
        );
        for (filter, position) in [("Luminance", far_in), ("Ha", far_out)] {
            record.set_last_good(crate::store::LastGood {
                filter: Some(filter.to_owned()),
                position,
                temperature_c: None,
                hfr: 2.0,
                at: crate::store::now_rfc3339(),
            });
        }
        store.put(record).await.unwrap();
        let bench = Bench::new(far_in, &[("Luminance", far_in), ("Ha", far_out)]);
        // Only the two that focus, so every sweep confirms and the
        // overflow is the one thing standing between the call and an
        // offset.
        let asked = OffsetsParams {
            filters: Some(vec!["Luminance".to_owned(), "Ha".to_owned()]),
            ..params(1)
        };

        let err = run(&bench, &store, &asked).await.unwrap_err();

        assert!(
            err.tool_message().contains("no difference that fits"),
            "{err}"
        );
        let record = store.get("main").await.unwrap().unwrap();
        assert!(
            record.offsets.is_empty(),
            "no offset is written from a difference that overflowed: {:?}",
            record.offsets
        );
    }

    /// The measurements are written before the rig is touched again,
    /// so a put-back that fails costs the rig's position and nothing
    /// else: the offsets are in the record and in the answer, with
    /// the failure named beside them.
    #[tokio::test]
    async fn a_rig_that_will_not_go_back_still_answers_with_the_offsets() {
        let store = FocusStore::in_memory();
        let bench = Bench::new(
            25_000,
            &[("Luminance", 25_000), ("Ha", 25_030), ("OIII", 24_980)],
        );
        let active = bench.rig();
        let mut cleanup = MockFocusRig::new();
        cleanup
            .expect_release_train_lease()
            .returning(|_| Box::pin(async { Ok(true) }));
        cleanup
            .expect_set_filter()
            .returning(|_, _, _| Box::pin(async { Ok(()) }));
        cleanup
            .expect_get_filter()
            .returning(|_| Box::pin(async { Ok(Some("Luminance".to_owned())) }));
        cleanup.expect_move_focuser().returning(|_, _, _| {
            Box::pin(async {
                Err(FocusModelError::ToolCall(
                    "move_focuser: the focuser is not responding".to_owned(),
                ))
            })
        });
        cleanup.expect_get_focuser_position().returning(|_| {
            Box::pin(async {
                Ok(FocuserPosition {
                    position: 24_980,
                    ..FocuserPosition::default()
                })
            })
        });

        let view = determine_filter_offsets(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config(),
            &params(1),
            &NoProgress,
        )
        .await
        .unwrap();

        assert!(view.recorded.offsets_written);
        assert_eq!(view.offsets.get("Ha"), Some(&30));
        assert!(
            view.restored
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("not responding"),
            "{:?}",
            view.restored
        );
        let record = store.get("main").await.unwrap().unwrap();
        assert_eq!(record.offset_for(Some("Ha")), Some(30));
    }

    /// Two rounds is what a call that does not say gets — one round
    /// gives each filter a single difference, and a median of one
    /// shows no spread — and zero is refused like any other number
    /// outside the range.
    #[tokio::test]
    async fn rounds_default_to_two_and_zero_is_refused() {
        let store = FocusStore::in_memory();
        let bench = Bench::new(
            25_000,
            &[("Luminance", 25_000), ("Ha", 25_030), ("OIII", 24_980)],
        );
        let unsaid = OffsetsParams {
            train_id: "main".to_owned(),
            ..OffsetsParams::default()
        };

        let view = run(&bench, &store, &unsaid).await.unwrap();

        assert_eq!(view.rounds, 2);
        assert_eq!(view.differences.get("Ha").map(Vec::len), Some(2));

        let zero = OffsetsParams {
            rounds: Some(0),
            ..params(1)
        };
        let rig = bench.rig();
        assert_eq!(
            resolve(&rig, &store, &config(), &zero)
                .await
                .unwrap_err()
                .tool_message(),
            "rounds must be between 1 and 5"
        );
    }

    // --- the arguments --------------------------------------------------

    #[tokio::test]
    async fn a_train_without_a_wheel_has_no_difference_to_measure() {
        let store = FocusStore::in_memory();
        let mut rig = MockFocusRig::new();
        rig.expect_get_train_info()
            .returning(|_| Box::pin(async { Ok(train_info(false)) }));

        let err = resolve(&rig, &store, &config(), &params(1))
            .await
            .unwrap_err();

        assert_eq!(
            err.tool_message(),
            "train 'main' has no filter wheel; an offset is a difference between filters"
        );
    }

    /// A grid wider than the cap a sweep may walk needs no centre to
    /// know it cannot be walked, so the call says so before the first
    /// filter rather than meeting it once per filter.
    #[tokio::test]
    async fn a_grid_wider_than_the_cap_is_refused_up_front() {
        let store = FocusStore::in_memory();
        let bench = Bench::new(25_000, &[("Luminance", 25_000)]);
        let rig = bench.rig();
        let wide = crate::config::parse_config(
            r#"{
                "mcp_server_url": "http://127.0.0.1:1/mcp",
                "trains": {
                    "main": {
                        "duration": "10ms", "step_size": 1, "half_width": 5000,
                        "min_fit_points": 3, "max_attempts": 1
                    }
                }
            }"#,
            "test",
        )
        .unwrap();

        let err = resolve(&rig, &store, &wide, &params(1)).await.unwrap_err();

        assert!(
            err.tool_message().contains("more than the cap of 1000"),
            "{err}"
        );
        assert_eq!(bench.at(), 25_000, "nothing moved");
    }

    /// A focuser parked outside its configured travel is a fact about
    /// the rig: every sweep would refuse it, so the call says so once
    /// rather than ending on a count of sweeps that did not confirm.
    #[tokio::test]
    async fn a_focuser_outside_its_travel_is_refused_before_the_rounds() {
        let store = FocusStore::in_memory();
        // The reads `resolve` and `started_state` make, and nothing
        // else: a refusal this early touches no device.
        let mut rig = MockFocusRig::new();
        rig.expect_get_train_info()
            .returning(|_| Box::pin(async { Ok(train_info(true)) }));
        rig.expect_get_refocus_plan()
            .returning(|_| Box::pin(async { Ok(RefocusPlan::default()) }));
        rig.expect_get_filter()
            .returning(|_| Box::pin(async { Ok(Some("Luminance".to_owned())) }));
        rig.expect_get_focuser_position().returning(|_| {
            Box::pin(async {
                Ok(FocuserPosition {
                    position: 61_000,
                    min_position: Some(0),
                    max_position: Some(60_000),
                    backlash: None,
                })
            })
        });
        let plan = resolve(&rig, &store, &config(), &params(1)).await.unwrap();

        let err = started_state(&rig, &plan).await.unwrap_err();

        assert_eq!(
            err.tool_message(),
            "the focuser is at 61000, outside its configured travel [0, 60000]; nothing was moved"
        );
    }

    /// Optics the sweep cannot be sized from is a configuration fault,
    /// identical for every filter and recorded as no run at all.
    /// Meeting it once per filter would report a procedure that
    /// measured nothing; it is named once, before the first move.
    #[tokio::test]
    async fn optics_the_sweep_cannot_be_sized_from_are_refused_up_front() {
        let store = FocusStore::in_memory();
        let bench = Bench::new(25_000, &[("Luminance", 25_000)]);
        let rig = bench.rig();
        let bare = crate::config::parse_config(
            r#"{ "mcp_server_url": "http://127.0.0.1:1/mcp" }"#,
            "test",
        )
        .unwrap();

        let err = resolve(&rig, &store, &bare, &params(1)).await.unwrap_err();

        assert!(err.tool_message().contains("has no derived sweep"), "{err}");
        assert_eq!(bench.at(), 25_000, "nothing moved");
    }

    #[tokio::test]
    async fn the_arguments_are_refused_before_anything_moves() {
        let store = FocusStore::in_memory();
        let bench = Bench::new(25_000, &[("Luminance", 25_000)]);
        let rig = bench.rig();

        let out_of_range = OffsetsParams {
            rounds: Some(6),
            ..params(1)
        };
        assert_eq!(
            resolve(&rig, &store, &config(), &out_of_range)
                .await
                .unwrap_err()
                .tool_message(),
            "rounds must be between 1 and 5"
        );

        let unknown = OffsetsParams {
            filters: Some(vec!["Luminance".to_owned(), "SII".to_owned()]),
            ..params(1)
        };
        assert!(resolve(&rig, &store, &config(), &unknown)
            .await
            .unwrap_err()
            .tool_message()
            .starts_with("filter 'SII' is not on train 'main'"));

        let outside = OffsetsParams {
            filters: Some(vec!["Ha".to_owned()]),
            reference: Some("Luminance".to_owned()),
            ..params(1)
        };
        assert_eq!(
            resolve(&rig, &store, &config(), &outside)
                .await
                .unwrap_err()
                .tool_message(),
            "reference 'Luminance' is not in filters: Ha"
        );

        let alone = OffsetsParams {
            filters: Some(vec!["Luminance".to_owned()]),
            ..params(1)
        };
        assert_eq!(
            resolve(&rig, &store, &config(), &alone)
                .await
                .unwrap_err()
                .tool_message(),
            "train 'main' has no filter to measure against 'Luminance'"
        );

        assert_eq!(bench.at(), 25_000, "nothing moved");
    }

    /// A call that names no reference takes the one the record already
    /// holds, so a second night's offsets are against the same filter
    /// as the first night's.
    #[tokio::test]
    async fn the_reference_defaults_to_the_one_the_record_holds() {
        let store = FocusStore::in_memory();
        let mut record = crate::store::FocusRecord::new("main", None, None, Some(filters()));
        record.set_offsets(Some("Ha"), BTreeMap::new());
        record.set_last_good(LastGood {
            filter: Some("Ha".to_owned()),
            position: 25_030,
            temperature_c: None,
            hfr: 1.0,
            at: crate::store::now_rfc3339(),
        });
        store.put(record).await.unwrap();
        let bench = Bench::new(
            25_030,
            &[("Luminance", 25_000), ("Ha", 25_030), ("OIII", 24_980)],
        );

        let view = run(&bench, &store, &params(1)).await.unwrap();

        assert_eq!(view.reference, "Ha");
        assert_eq!(view.offsets.get("Ha"), Some(&0));
        assert_eq!(view.offsets.get("Luminance"), Some(&-30));
        assert_eq!(view.offsets.get("OIII"), Some(&-50));
    }

    // --- the guiding train ------------------------------------------------

    /// One lease holds the whole procedure: taken before the first
    /// sweep, every move and filter change of every sweep under it, the
    /// restore too, and released last.
    #[tokio::test]
    async fn one_lease_holds_the_procedure_from_its_first_sweep_to_its_restore() {
        let store = FocusStore::in_memory();
        let bench = Bench::new(25_000, &[("Luminance", 25_000), ("Ha", 25_030)]);
        bench.guides(&[]);
        let params = OffsetsParams {
            filters: Some(vec!["Luminance".to_owned(), "Ha".to_owned()]),
            ..params(1)
        };

        let view = run(&bench, &store, &params).await.unwrap();

        assert_eq!(view.offsets.get("Ha"), Some(&30));
        let log = bench.log();
        let acquires: Vec<&str> = log
            .iter()
            .filter_map(|entry| entry.strip_prefix("acquire "))
            .collect();
        assert_eq!(acquires.len(), 1, "one lease for the procedure: {log:?}");
        let id = acquires[0];
        assert_eq!(log.first(), Some(&format!("acquire {id}")), "{log:?}");
        assert_eq!(log.last(), Some(&format!("release {id}")), "{log:?}");
        for entry in &log[1..log.len() - 1] {
            assert!(
                entry.ends_with(&format!(" {id}")),
                "{entry} ran outside {id}: {log:?}"
            );
        }
    }

    /// On a guiding train the procedure stops guiding once, before its
    /// first sweep moves anything, keeps it stopped across every sweep,
    /// and starts it again after the restore, under the one lease.
    #[tokio::test]
    async fn a_guiding_trains_procedure_stops_guiding_once_and_starts_it_after_the_restore() {
        let store = FocusStore::in_memory();
        let bench = Bench::new(25_000, &[("Luminance", 25_000), ("Ha", 25_030)]);
        bench.guides(&[]);
        bench.guider_in("guiding");
        let params = OffsetsParams {
            filters: Some(vec!["Luminance".to_owned(), "Ha".to_owned()]),
            ..params(2)
        };

        let view = run(&bench, &store, &params).await.unwrap();

        assert!(view.guiding_stopped);
        let log = bench.log();
        let id = log
            .iter()
            .find_map(|entry| entry.strip_prefix("acquire "))
            .unwrap()
            .to_owned();
        let at = |prefix: &str| log.iter().position(|e| e.starts_with(prefix)).unwrap();
        let stops: Vec<_> = log.iter().filter(|e| e.starts_with("stop ")).collect();
        let starts: Vec<_> = log.iter().filter(|e| e.starts_with("start ")).collect();
        assert_eq!(stops, [&format!("stop {id}")], "{log:?}");
        assert_eq!(starts, [&format!("start {id}")], "{log:?}");
        assert!(at("stop ") < at("move "), "the stop comes first: {log:?}");
        let last_move = log.iter().rposition(|e| e.starts_with("move ")).unwrap();
        assert!(
            last_move < at("start "),
            "the start comes after the restore: {log:?}"
        );
        assert_eq!(log.last(), Some(&format!("release {id}")), "{log:?}");
    }

    /// A caller's lease is carried on every call, and the procedure
    /// takes and releases none of its own.
    #[tokio::test]
    async fn a_procedure_under_the_callers_lease_takes_none_of_its_own() {
        let store = FocusStore::in_memory();
        let bench = Bench::new(25_000, &[("Luminance", 25_000), ("Ha", 25_030)]);
        let params = OffsetsParams {
            filters: Some(vec!["Luminance".to_owned(), "Ha".to_owned()]),
            lease_id: Some("night".to_owned()),
            ..params(1)
        };

        run(&bench, &store, &params).await.unwrap();

        let log = bench.log();
        assert!(!log.is_empty(), "nothing moved");
        for entry in &log {
            assert!(
                entry.ends_with(" night"),
                "{entry} ran outside the caller's lease"
            );
        }
    }

    /// The guard is a fact about the train, so the procedure refuses on
    /// it before its first sweep.
    #[tokio::test]
    async fn the_guiding_train_is_refused_up_front_on_a_shared_focuser() {
        let store = FocusStore::in_memory();
        let bench = Bench::new(25_000, &[("Luminance", 25_000)]);
        bench.guides(&["main-imaging"]);
        let rig = bench.rig();

        let err = resolve(&rig, &store, &config(), &params(1))
            .await
            .unwrap_err();
        assert!(
            err.tool_message().contains("has no focuser of its own"),
            "{err}"
        );

        assert_eq!(bench.at(), 25_000, "nothing moved");
        assert!(bench.log().is_empty(), "{:?}", bench.log());
    }
}
