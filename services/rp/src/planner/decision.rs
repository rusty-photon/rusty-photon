//! Decision logic for the convenience planner tools (`get_next_target`,
//! `get_target_status`).
//!
//! Pure function over (target list, current time, site, `Ephemeris`
//! impl, default min-altitude, the Sun limit, the progress derived from
//! the frames on disk, the filter in the wheel, the caller's current
//! target, the meridian hold of a mount that changes pier side); a
//! hand-rolled mock `Ephemeris` can drive it deterministically in tests.
//!
//! It implements the six decision-logic bullets of rp.md
//! § Decision Logic (inside `get_next_target`): the Sun limit and
//! altitude elimination (bullet 1: a target below its floor now, or at
//! the end of its window — the call's time plus its next exposure, plus
//! the acquisition margin for any target but the caller's current one
//! and for a current target whose next frame changes the filter),
//! transit preference (bullet 2: survivors within [`TRANSIT_TIE_BAND_HOURS`] of
//! the best |HA| count as equally transiting; with the Moon below the
//! horizon the targets near the zenith compete with them and the one
//! whose next exposure needs the darkest sky wins; and the caller's
//! current target holds while it competes and, with the Moon down, no
//! competing target needs a darker one), Moon avoidance (rp.md
//! § Moon Avoidance: bullet 1 eliminates a target the Moon holds back,
//! and a target's next exposure is the goal the Moon allows that needs the
//! darkest sky — see [`super::moon`]), progress + filter
//! tie-breaking (bullets 3–4: when the current target does not hold,
//! least completed-to-goal fraction wins among the tied survivors, then
//! a next-exposure filter matching the filter in the wheel, then
//! target-store list order), the meridian (bullet 5, on a mount that
//! changes pier side: no target is acquired while it crosses the
//! meridian, and when the target bullets 2–4 choose is about to cross it
//! the call goes to a competing target already past the meridian or stays
//! with the surviving current target — see [`MeridianHold`]), and bullet
//! 6 in full — an exhausted target
//! (every plan entry's `ask` met by its derived good frames) is
//! eliminated, all targets exhausted is `EndOfSession`, and otherwise
//! when no target survives, the Sun limit plus the Sun's trend
//! separates `WaitForTwilight` (dusk side), `EndOfSession` (dawn side:
//! the night is over), and, under a dark sky, `MoonAvoidance` (the Moon
//! alone held back a target above its floor) or `AllBelowMinAltitude`.
//! Survivors that would all cross the meridian while they are acquired
//! are `MeridianCrossing`.
//!
//! The returned `NextTargetReason` is a structured discriminant so
//! a planner plugin can branch without parsing free-form text.

use jiff::Timestamp;
use rp_ephemeris::{Ephemeris, Site};
use rp_exposure_model::SkyGeometry;
use rp_targets::{GoalQuota, IcrsCoord};
use serde::Serialize;

use super::brightness::Look;
use super::moon::{MoonInputs, MoonSky, TargetMoon};
use super::moon_cost::FrameSky;
use super::progress::PlanProgress;
use super::progress_scan::GoalProgress;
use super::sub_length::{ChosenSub, TimeSub};
use crate::config::planner::DEFAULT_MERIDIAN_HOLD_AFTER;
use crate::config::DEFAULT_DARK_SKY_ZENITH_DISTANCE_DEG;
use jiff::SignedDuration;
use std::time::Duration;

/// The default Sun limit: the Sun's altitude at astronomical twilight.
///
/// It is the default of `planner.max_sun_altitude_degrees` (rp.md
/// § Decision Logic bullet 1). Above it the sky is too bright for
/// deep-sky imaging (daylight, civil or nautical twilight), and no
/// target is viable.
pub const DEFAULT_MAX_SUN_ALTITUDE_DEG: f64 = -18.0;

/// The default acquisition margin: how long a new target's acquisition
/// (the slew, focus, centring and the start of guiding) takes ahead of
/// its first frame.
///
/// It is the default of `planner.acquisition_margin` (rp.md § Decision
/// Logic bullet 1): a target the caller is to acquire must stay above
/// its floor for this long plus its next exposure.
pub const DEFAULT_ACQUISITION_MARGIN: Duration = Duration::from_secs(300);

/// How far ahead the Sun is re-sampled to read its altitude trend
/// when the sky is brighter than the Sun limit. Over 60 s the Sun
/// moves up to ≈ 0.25° in altitude — far above floating-point noise,
/// yet short enough that the sample cannot jump across a culmination
/// to the other side of the night.
const SUN_TREND_SAMPLE_SECS: i64 = 60;

/// Survivors whose |HA| is within this band of the best candidate's
/// count as equally transiting: the caller's current target holds while
/// it is one of them, and otherwise the progress and filter tie-breakers
/// (rp.md §"Dynamic Planner" bullets 3–4) choose among them. With the
/// Moon down the targets near the zenith compete with them, and how dark a
/// sky their next exposures need comes first (bullet 2). Half an hour of hour angle costs a negligible fraction of a
/// degree of altitude near culmination, so trading it for one
/// acquisition fewer, a moonless hour for broadband work, balanced
/// integration or fewer filter changes is free.
const TRANSIT_TIE_BAND_HOURS: f64 = 0.5;

/// Hours of hour angle a target gains in an hour of clock time: a
/// sidereal day's 24 h of hour angle pass in 23 h 56 min 4.09 s.
const HOUR_ANGLE_HOURS_PER_HOUR: f64 = 1.002_737_909_35;

/// The hour angle, in hours, a target gains in `span` of clock time.
fn hour_angle_gained(span: Duration) -> f64 {
    span.as_secs_f64() / 3600.0 * HOUR_ANGLE_HOURS_PER_HOUR
}

/// Bullet 5's hold (rp.md § Decision Logic): how long a target the
/// caller would acquire waits round its transit while the current target
/// can go on, on a mount that changes pier side.
///
/// A target acquired ahead of its transit is flipped when it crosses the
/// meridian; acquired once it is clear of the meridian, it lands on the
/// side of the pier it keeps. Acquired across the meridian, it changes
/// pier side between its slew and its centring, so the last stretch of
/// the hold ([`MeridianHold::crossed_by_an_acquisition`]) keeps it waiting
/// whether or not another target can go on. `before` and `after` are clock
/// time, as `planner.meridian_hold` gives them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MeridianHold {
    /// How long ahead of its transit a target starts to wait.
    pub before: Duration,
    /// How long past its transit it goes on waiting: the room a mount
    /// needs to agree that the target has crossed.
    pub after: Duration,
}

impl MeridianHold {
    /// Whether a target at signed hour angle `ha_hours` (negative east of
    /// the meridian) is inside the hold: from `before` ahead of its
    /// transit, inclusive, to `after` past it, exclusive. Both at zero
    /// cover no hour angle.
    #[must_use]
    pub fn covers(self, ha_hours: f64) -> bool {
        -hour_angle_gained(self.before) <= ha_hours && ha_hours < hour_angle_gained(self.after)
    }

    /// Whether an acquisition that starts at `ha_hours` and takes
    /// `acquisition` could cross the mount's flip point: the part of the
    /// hold from `acquisition` ahead of the flip point on.
    ///
    /// The flip point is the meridian, unless `after` is longer than its
    /// default: `after` is the mount's flip delay and that margin (rp.md
    /// § Decision Logic), so what it has beyond the margin is the delay.
    #[must_use]
    pub fn crossed_by_an_acquisition(self, ha_hours: f64, acquisition: Duration) -> bool {
        let flip_point = hour_angle_gained(self.after.saturating_sub(DEFAULT_MERIDIAN_HOLD_AFTER));
        self.covers(ha_hours) && flip_point - hour_angle_gained(acquisition) <= ha_hours
    }
}

/// The target the caller is imaging, as its call names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CurrentTarget<'a> {
    /// The slug the caller names. One that names no survivor holds
    /// nothing.
    pub slug: &'a str,
    /// Whether the caller acquires the target again before its next frame,
    /// as after a guider that stopped by itself: its window then carries
    /// the acquisition, and it is not acquired across the meridian.
    pub reacquire: bool,
}

impl<'a> CurrentTarget<'a> {
    /// The target `slug`, which the caller goes on imaging without an
    /// acquisition.
    #[must_use]
    pub const fn imaging(slug: &'a str) -> Self {
        Self {
            slug,
            reacquire: false,
        }
    }

    /// Whether the caller would have to acquire `t` before its next frame:
    /// any target but this one, another panel of its mosaic included, and
    /// this one when it is acquired again.
    fn acquires(self, t: &PlannerTarget) -> bool {
        self.reacquire || self.slug != t.slug
    }
}

/// What bullet 5 takes of a call (rp.md § Decision Logic).
#[derive(Debug, Clone, Copy)]
pub struct MeridianInputs<'a> {
    /// The rig's hold.
    pub hold: MeridianHold,
    /// The panel the caller is imaging, when its mosaic's blocks give the
    /// call another one: it goes on while that one waits (rp.md § Mosaic
    /// Blocks).
    pub current_panel: Option<&'a PlannerTarget>,
}

impl From<MeridianHold> for MeridianInputs<'_> {
    /// The hold of a call whose caller images no panel that could go on.
    fn from(hold: MeridianHold) -> Self {
        Self {
            hold,
            current_panel: None,
        }
    }
}

/// A planner decision candidate: a target's stable identity (its store
/// `slug`) and operator-facing `display_name`, validated ICRS coordinate,
/// altitude floor, and plan.
///
/// This is also the `get_next_target` wire type — its derived
/// `Serialize` produces the tool result's `target` object, so `coord`
/// serializes as a nested `{ra_hours, dec_degrees}` object while the
/// decision-only `exposures` plan is skipped (the selected entry
/// surfaces separately as the recommendation's `exposure`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PlannerTarget {
    /// The target's store slug: what the caller passes back as
    /// `current_target` and to `capture` and `record_exposure`.
    pub slug: String,
    /// The target's operator-facing name, for the caller's logs and
    /// displays.
    pub display_name: String,
    /// Validated ICRS coordinate (the store's plan value type). Nests
    /// on the wire as `coord: {ra_hours, dec_degrees}`.
    pub coord: IcrsCoord,
    /// Per-target altitude floor. `None` falls back to the
    /// planner-wide minimum supplied by the caller.
    pub min_altitude_degrees: Option<f64>,
    /// The target's own framing angle (degrees east of north), layer
    /// one of the effective position angle. A decision input only,
    /// skipped on the wire — the recommendation surfaces the resolved
    /// *effective* angle instead (rp.md § Target Store → Position
    /// angle).
    #[serde(skip)]
    pub position_angle_degrees: Option<f64>,
    /// The target's own `scheduling.avoid_moon`: `Some(false)` opts it
    /// out of the Moon rules (rp.md § Moon Avoidance → A target that opts
    /// out); `None` falls back to the store's default, then to `true`. A
    /// decision input only, skipped on the wire.
    #[serde(skip)]
    pub avoid_moon: Option<bool>,
    /// The target's plan (store goals), in list order — a decision
    /// input only, skipped on the wire. `next_target` surfaces the
    /// first incomplete entry as the recommendation's `exposure`;
    /// empty ⇒ that is null (the orchestrator's own exposure
    /// parameters apply).
    #[serde(skip)]
    pub exposures: Vec<ExposureSpec>,
    /// For a mosaic's panel, its place in its mosaic: the mosaic target's
    /// slug, the panel's number and how many panels the mosaic has (rp.md
    /// § Mosaic Blocks); omitted on the wire for any other target.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mosaic: Option<super::mosaic_blocks::PanelOf>,
}

impl PlannerTarget {
    /// Whether this candidate is the one the caller's `current_target`
    /// names, for bullet 2's hold: its slug, or for a mosaic's panel the
    /// slug of any panel of the same mosaic, since a `current_target`
    /// naming a panel holds its mosaic (rp.md § Mosaic Blocks).
    fn held_by(&self, current_target: &str) -> bool {
        self.slug == current_target
            || self.mosaic.as_ref().is_some_and(|of| {
                rp_targets::TargetSlug::new(current_target)
                    .ok()
                    .and_then(|slug| slug.as_panel())
                    .is_some_and(|(mosaic, _)| mosaic.as_str() == of.slug)
            })
    }
}

/// One entry of a target's plan, projected from a store
/// `AcquisitionGoal` (rp.md § Target Store).
///
/// When this entry is the recommendation `next_target` surfaces,
/// every field but `ask` is the wire `exposure` object (rp.md §
/// Planner Tools): what `capture` needs to take the goal's frames as the
/// goal counts them. `ask` is a decision input (goal tracking) and is
/// skipped on the wire.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ExposureSpec {
    /// `None` for an unfiltered entry (an empty store filter — e.g. an
    /// OSC rig without a filter wheel).
    pub filter: Option<String>,
    /// Exposure duration in seconds; positive and finite.
    pub duration_secs: f64,
    /// The goal's binning, as `"AxB"` on the wire.
    pub binning: rp_targets::Binning,
    /// The goal's camera settings (rp.md § Goal camera settings), each
    /// omitted on the wire when the goal leaves it unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub readout_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gain: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<i32>,
    /// What this entry asks for in all, met by its good frames
    /// on disk (rp.md § Progress derivation). `None` = no finite goal:
    /// the entry recommends forever and its target never exhausts.
    /// Skipped on the wire — a decision input, not part of the tool
    /// result.
    #[serde(skip)]
    pub ask: Option<Ask>,
    /// What the published exposure model knows of the entry's frames, by
    /// which the entry is held to its filter's Moon budget (rp.md § Moon
    /// Avoidance, The model form); `None` leaves the entry to its rule. A
    /// decision input only, skipped on the wire.
    #[serde(skip)]
    pub sky: Option<FrameSky>,
    /// A time goal's sub, whose length is `duration_secs`: its
    /// `fallback_sub` until [`Self::choose_sub`] chooses. `None` for a
    /// fixed goal. The recommendation carries it beside the exposure.
    #[serde(skip)]
    pub sub: Option<TimeSub>,
}

/// What a plan entry asks for: a goal's quota, less the exposure its
/// next frame takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ask {
    /// A fixed goal's good frames.
    Frames(u32),
    /// A time goal's good integration.
    Integration(Duration),
}

impl ExposureSpec {
    /// Whether `progress` meets what the entry asks for; never for an
    /// entry that asks for nothing finite.
    #[must_use]
    pub fn is_met(&self, progress: GoalProgress) -> bool {
        match self.ask {
            None => false,
            Some(Ask::Frames(count)) => progress.good >= count,
            Some(Ask::Integration(integration)) => progress.good_integration >= integration,
        }
    }

    /// The good integration `progress` has of the entry, up to what it
    /// asks for, and the integration it asks for; `None` for an entry that
    /// asks for nothing finite. A fixed goal's are its frames' exposure.
    #[must_use]
    pub fn gathered_and_asked(&self, progress: GoalProgress) -> Option<(Duration, Duration)> {
        self.ask.map(|ask| match ask {
            Ask::Frames(count) => {
                let frame = self.frame_length();
                (
                    frame.saturating_mul(progress.good.min(count)),
                    frame.saturating_mul(count),
                )
            }
            Ask::Integration(integration) => {
                (progress.good_integration.min(integration), integration)
            }
        })
    }

    /// Choose the sub of a time goal's pass at `geometry`, the goal being
    /// taken at `current` and tonight's frames through its filter at its
    /// binning saying `looks` of the target. Nothing for a fixed goal.
    pub fn choose_sub(
        &mut self,
        geometry: Option<&SkyGeometry>,
        looks: &[Look],
        current: Option<Duration>,
    ) {
        if let Some(sub) = &mut self.sub {
            sub.choose(self.sky.as_ref(), geometry, looks, current);
            self.duration_secs = nearest_secs(sub.chosen.length);
        }
    }

    /// `duration_secs` as a [`Duration`]; zero for one
    /// that is not a length.
    #[must_use]
    pub fn frame_length(&self) -> Duration {
        Duration::try_from_secs_f64(self.duration_secs).unwrap_or_default()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NextTargetReason {
    BestTransitingCandidate,
    NoTargetsConfigured,
    AllBelowMinAltitude,
    WaitForTwilight,
    EndOfSession,
    /// Under a dark sky, the Moon alone held back a target above its
    /// floor that has not met its integration goal (rp.md § Moon
    /// Avoidance): wait and re-ask, as the Moon sets or moves away.
    MoonAvoidance,
    /// As `MoonAvoidance`, where a goal of such a target is held back only
    /// by the haze tonight's frames measured (rp.md § Moon Avoidance,
    /// Tonight's sky): wait and re-ask, as the hold ends by itself.
    HazeHold,
    /// Every target that survives would cross the meridian while the
    /// caller acquires it, on a mount that changes pier side (rp.md
    /// § Decision Logic bullet 5): wait minutes and re-ask, where the
    /// mount is.
    MeridianCrossing,
}

#[derive(Debug, Clone, Serialize)]
pub struct NextTargetRecommendation {
    /// `None` when `reason` is `NoTargetsConfigured`,
    /// `AllBelowMinAltitude`, `WaitForTwilight`, `EndOfSession`,
    /// `MoonAvoidance`, `HazeHold` or `MeridianCrossing`.
    pub target: Option<PlannerTarget>,
    pub reason: NextTargetReason,
    /// The recommended target's next exposure: its first *incomplete*
    /// `exposures[]` entry in plan order, or, under Moon avoidance, the
    /// incomplete entry the Moon allows that needs the darkest sky —
    /// what the `filter` / `duration_secs` fields of the tool result
    /// surface. `None` when there is no
    /// target or its plan is empty (the orchestrator's own exposure
    /// parameters apply).
    pub exposure: Option<ExposureSpec>,
    /// For a time goal, why `exposure` is as long as it is (rp.md § The
    /// Sub Length); left out on the wire otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sub: Option<ChosenSub>,
    /// The recommended target's *effective* framing angle: its own
    /// `position_angle_degrees`, else the caller-supplied train
    /// default, else 0.0 north-up (rp.md § Target Store → Position
    /// angle). `None` exactly when `target` is `None`.
    pub position_angle_degrees: Option<f64>,
}

/// Pick the next target to slew to.
///
/// The decision is a pure function of its arguments, so tests can
/// drive it with a hand-rolled `Ephemeris` mock, a frozen `now`, a
/// hand-filled progress store and a stated wheel position.
/// `max_sun_altitude_deg` is the Sun limit: while the Sun stands above
/// it, every target is eliminated. `current_filter` is the filter name
/// in the imaging train's wheel
/// (read by the tool at its boundary — this function never touches a
/// device), `None` when the rig has no wheel or the read failed, which
/// leaves the bullet-4 tie-break neutral. `current_target` is
/// the target the caller is imaging: when it names a survivor that
/// competes — inside the transit tie band, or with the Moon below the
/// horizon near the zenith too — that target is recommended whatever its
/// progress and filter, unless the Moon is down and a competing target
/// has a next exposure that needs a darker sky; a slug that
/// names no survivor holds nothing.
/// `moon` carries the Moon rules, the store's fallback opt-out and the
/// caller's exposure for a plan-less target (rp.md § Moon Avoidance);
/// with no rules the Moon is never consulted. `acquisition_margin` is
/// added to the window of every target but `current_target`, and to
/// `current_target`'s when the caller acquires it again or its next
/// frame's filter is not `current_filter`: a target whose altitude at the
/// end of its window is below its floor is eliminated (rp.md § Decision
/// Logic bullet 1).
/// `meridian` is bullet 5's input, `Some` on a mount that reports a
/// pier side and `None` on any other rig. No target is recommended that
/// the caller would acquire across the meridian, an acquisition taking
/// `acquisition_margin`. While `current_target` names a survivor that can
/// go on, every other survivor inside the hold waits too, unless the Moon
/// is down and its next exposure needs a darker sky than the current
/// target's. When the target bullets 2–4 choose waits, the call goes to a
/// competing target west of the meridian that does not wait, and with
/// none to the current target. With no current target that can go on,
/// bullets 2–4 choose among the survivors that do not cross, and with
/// none of those the answer is `MeridianCrossing`.
#[expect(
    clippy::too_many_arguments,
    reason = "the decision is a pure function of exactly these inputs; bundling them would hide the arity, not reduce it"
)]
pub fn next_target(
    eph: &impl Ephemeris,
    site: &Site,
    now: Timestamp,
    targets: &[PlannerTarget],
    default_min_altitude_deg: f64,
    max_sun_altitude_deg: f64,
    train_default_position_angle_deg: Option<f64>,
    progress: &PlanProgress,
    current_filter: Option<&str>,
    current_target: Option<CurrentTarget<'_>>,
    moon: &MoonInputs<'_>,
    acquisition_margin: Duration,
    meridian: Option<MeridianInputs<'_>>,
) -> NextTargetRecommendation {
    if targets.is_empty() {
        return none_with(NextTargetReason::NoTargetsConfigured);
    }

    let sun_alt = eph.sun_position(site, now).alt_az.altitude_degrees;
    let sky_bright = sun_alt > max_sun_altitude_deg;
    let floor_check = FloorCheck {
        default_min_altitude_deg,
        current_target,
        current_filter,
        acquisition_margin,
    };
    let Elimination {
        mut survivors,
        moon_held,
        haze_held,
        mut moon_down,
    } = if sky_bright {
        tracing::debug!(
            "the Sun is above the planner's Sun limit; every target eliminated from next_target evaluation"
        );
        Elimination::default()
    } else {
        eliminate(eph, site, now, targets, &floor_check, progress, moon)
    };
    if survivors.is_empty() {
        let reason = no_survivors_reason(eph, site, now, sun_alt, sky_bright, targets, progress);
        return none_with(moon_wait_reason(reason, moon_held, haze_held));
    }

    let lst = eph.sidereal_time(site, now).lst_hours;
    // Bullet 5, on a mount that changes pier side: the current panel goes
    // on while the next one waits, and with no current target that can go
    // on, only a target that is not about to cross can be acquired.
    let crossing = meridian.map(|inputs| Crossing {
        hold: inputs.hold,
        lst_hours: lst,
        acquisition_margin,
        current_target,
    });
    if let Some((crossing, panel)) = crossing.zip(meridian.and_then(|inputs| inputs.current_panel))
    {
        let on = std::slice::from_ref(panel);
        let current = eliminate(eph, site, now, on, &floor_check, progress, moon);
        moon_down |= crossing.keep_current_panel(&mut survivors, &current, moon_down);
    }
    if let Some(crossing) = crossing {
        crossing.drop_crossing(&mut survivors);
        if survivors.is_empty() {
            return none_with(NextTargetReason::MeridianCrossing);
        }
    }

    // Step 2: prefer transiting — smallest |HA| from the current LST
    // (bullet 2), with survivors inside `TRANSIT_TIE_BAND_HOURS` of
    // that best |HA| treated as ties: the current target holds among
    // them (with the Moon down, near the zenith too, while no competing
    // target needs a darker sky), and otherwise the Moon-down ranking
    // and the progress and filter tie-breakers (bullets 2–4) order them.
    let abs_ha = |t: &PlannerTarget| signed_hour_angle(lst, t.coord.ra_hours()).abs();
    let Some(best_ha) = survivors
        .iter()
        .map(|s| abs_ha(s.target))
        .min_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
    else {
        // Unreachable: the empty-survivors branch returns above. If a
        // future refactor invalidates that invariant we fall back to
        // the same "nothing above min altitude" outcome rather than
        // panicking.
        return none_with(NextTargetReason::AllBelowMinAltitude);
    };
    // With the Moon below the horizon, the targets in the band and those
    // near the zenith compete for the moonless hour, ranked by how dark a
    // sky their next exposure needs (bullet 2; rp.md § Moon Avoidance), so
    // it goes to work a risen Moon would hold
    // back. With the Moon up only the band competes, on |HA| alone.
    let high_altitude = moonless_reach_altitude(moon);
    let standings: Vec<Standing<'_>> = survivors
        .iter()
        .map(|&survivor| {
            let abs_ha = abs_ha(survivor.target);
            let in_band = abs_ha <= best_ha + TRANSIT_TIE_BAND_HOURS;
            Standing {
                survivor,
                abs_ha,
                in_band,
                competes: in_band || (moon_down && survivor.altitude_degrees >= high_altitude),
                dark_need: if moon_down { survivor.dark_need } else { 0.0 },
            }
        })
        .collect();
    let held = current_target
        .and_then(|current| current_target_holding(&standings, current.slug, best_ha));
    let chosen = match held {
        Some(t) => t,
        None => match break_transit_tie(&standings, progress, current_filter) {
            Some(t) => t,
            // Unreachable for the same reason as above: the best-|HA|
            // survivor is inside its own band, so it competes.
            None => return none_with(NextTargetReason::AllBelowMinAltitude),
        },
    };
    // Bullet 5 again: a choice the caller would acquire minutes before its
    // flip, or across it, waits while the current target can go on.
    let chosen = crossing
        .and_then(|crossing| crossing.instead_of(chosen, &standings, progress, current_filter))
        .unwrap_or(chosen);

    // The three-layer effective angle (rp.md § Target Store → Position
    // angle): target value → the caller's train default → 0.0 north-up.
    let position_angle_degrees = Some(
        chosen
            .target
            .position_angle_degrees
            .or(train_default_position_angle_deg)
            .unwrap_or(0.0),
    );
    NextTargetRecommendation {
        target: Some(chosen.target.clone()),
        reason: NextTargetReason::BestTransitingCandidate,
        exposure: chosen.next.cloned(),
        sub: chosen
            .next
            .and_then(|entry| entry.sub.as_ref())
            .map(|sub| sub.chosen.clone()),
        position_angle_degrees,
    }
}

/// The altitude from which a target competes for a moonless hour: the
/// configured distance from the zenith, or the default one (rp.md § Moon
/// Avoidance).
fn moonless_reach_altitude(moon: &MoonInputs<'_>) -> f64 {
    90.0 - moon
        .rules
        .map_or(DEFAULT_DARK_SKY_ZENITH_DISTANCE_DEG, |r| {
            r.dark_sky_zenith_distance_degrees()
        })
}

/// The reason a call without survivors gives, once the Moon is counted:
/// under a dark sky a target above its floor that the Moon alone held
/// back makes the wait the Moon's, and the haze's when a goal of such a
/// target is held only for haze (rp.md § Moon Avoidance).
fn moon_wait_reason(
    reason: NextTargetReason,
    moon_held: bool,
    haze_held: bool,
) -> NextTargetReason {
    if reason != NextTargetReason::AllBelowMinAltitude || !moon_held {
        reason
    } else if haze_held {
        NextTargetReason::HazeHold
    } else {
        NextTargetReason::MoonAvoidance
    }
}

/// A target that survived elimination (bullet 1), with the exposure it
/// would take next: its first incomplete goal, or under Moon avoidance
/// the goal the Moon allows that needs the darkest sky; `None` for a
/// plan-less target. `dark_need` is how dark a sky that exposure needs
/// ([`TargetMoon::Allowed`]), and `altitude_degrees` the target's altitude
/// at the call's time.
#[derive(Debug, Clone, Copy)]
struct Survivor<'a> {
    target: &'a PlannerTarget,
    next: Option<&'a ExposureSpec>,
    dark_need: f64,
    altitude_degrees: f64,
}

/// A survivor's standing in bullet 2: its |HA|, whether it is in the
/// transit tie band, whether it competes — it is in the band, or the Moon
/// is down and it stands within the configured distance of the zenith —
/// and how dark a sky its next exposure needs while the Moon is down, else
/// 0.
#[derive(Debug, Clone, Copy)]
struct Standing<'a> {
    survivor: Survivor<'a>,
    abs_ha: f64,
    in_band: bool,
    competes: bool,
    dark_need: f64,
}

/// Bullet 5 as one call applies it: the hold, the sidereal time its hour
/// angles are read at, how long an acquisition takes and what the caller
/// is imaging.
#[derive(Debug, Clone, Copy)]
struct Crossing<'c> {
    hold: MeridianHold,
    lst_hours: f64,
    acquisition_margin: Duration,
    current_target: Option<CurrentTarget<'c>>,
}

impl Crossing<'_> {
    /// `t`'s signed hour angle, negative east of the meridian.
    fn hour_angle(&self, t: &PlannerTarget) -> f64 {
        signed_hour_angle(self.lst_hours, t.coord.ra_hours())
    }

    /// Whether the caller would acquire `t` while it crosses the meridian.
    ///
    /// Its slew would then put the mount on one side of the pier and the
    /// slews that centre it on the other, whose pointing the centring's
    /// sync does not know.
    fn crosses(&self, t: &PlannerTarget) -> bool {
        self.current_target
            .is_none_or(|current| current.acquires(t))
            && self
                .hold
                .crossed_by_an_acquisition(self.hour_angle(t), self.acquisition_margin)
    }

    /// Whether `t` is what the caller's `current_target` names and can go
    /// on: it, or a panel of its mosaic, is not acquired across the
    /// meridian.
    fn goes_on(&self, t: &PlannerTarget) -> bool {
        self.current_target
            .is_some_and(|current| t.held_by(current.slug))
            && !self.crosses(t)
    }

    /// Whether the caller, imaging a target that can go on, waits to
    /// acquire `t`: it would acquire `t` across the meridian, or minutes
    /// before its flip. `dark_need` is how dark a sky `t`'s next exposure
    /// needs and `current_dark_need` the current target's, each 0 while
    /// the Moon is up. A target that needs a darker sky than the current
    /// one while the Moon is down does not wait for its flip: a moonless
    /// hour is worth more than that (bullet 2). It does wait to cross.
    fn waits(&self, t: &PlannerTarget, dark_need: f64, current_dark_need: f64) -> bool {
        self.crosses(t) || (self.hold.covers(self.hour_angle(t)) && dark_need <= current_dark_need)
    }

    /// Put the panel the caller is imaging, what bullet 1 left of it being
    /// `current`, in the place of the panel its mosaic's blocks give the
    /// call when that one waits and the current one can go on. Answers
    /// whether the Moon is down as `current` found it, when it did.
    fn keep_current_panel<'a>(
        &self,
        survivors: &mut [Survivor<'a>],
        current: &Elimination<'a>,
        moon_down: bool,
    ) -> bool {
        let Some(panel) = current
            .survivors
            .first()
            .filter(|panel| self.goes_on(panel.target))
        else {
            return false;
        };
        let Some(next) = survivors.iter_mut().find(|s| {
            self.current_target
                .is_some_and(|c| s.target.held_by(c.slug))
        }) else {
            return false;
        };
        let moon_down = moon_down || current.moon_down;
        let need = |s: &Survivor<'_>| if moon_down { s.dark_need } else { 0.0 };
        if !self.waits(next.target, need(next), need(panel)) {
            return false;
        }
        tracing::debug!(
            panel = %next.target.slug,
            current_target = %panel.target.slug,
            hour_angle_hours = self.hour_angle(next.target),
            "the mosaic's next panel is about to cross the meridian; the current panel goes on"
        );
        *next = *panel;
        current.moon_down
    }

    /// With no current target that can go on, drop the survivors the
    /// caller would acquire across the meridian. With one, they stay for
    /// bullets 2–4 to judge, and [`Crossing::instead_of`] keeps the call
    /// from them.
    fn drop_crossing(&self, survivors: &mut Vec<Survivor<'_>>) {
        if survivors.iter().any(|s| self.goes_on(s.target)) {
            return;
        }
        survivors.retain(|s| {
            let crosses = self.crosses(s.target);
            if crosses {
                tracing::debug!(
                    target = %s.target.slug,
                    hour_angle_hours = self.hour_angle(s.target),
                    "the target would cross the meridian while it is acquired; it waits"
                );
            }
            !crosses
        });
    }

    /// The survivor to recommend in place of `chosen`, when `chosen` waits
    /// for the meridian; `None` when it does not wait.
    ///
    /// A caller imaging a survivor that can go on is not sent to another
    /// target the hold covers: it would acquire that target minutes before
    /// its flip, or across it. With no such current target nothing waits
    /// here, since a flip costs less than a rig with nothing to image, and
    /// [`Crossing::drop_crossing`] has dropped the targets that cross.
    ///
    /// Bullets 2–4 have judged every survivor, so the band is the one the
    /// best of them all sets. When their choice waits, the call goes to a
    /// competing target only where that handover costs nothing: the target
    /// is west of the meridian and does not wait, so it is not flipped; its
    /// hour angle is within the tie band of the waiting target's, so it is
    /// still in that target's band, and holds, once the waiting one has
    /// crossed; and its next exposure needs a sky no less dark than the
    /// current target's or the waiting one's, so the waiting target waits
    /// for it as well, and does not take over from it once it has crossed.
    /// With no such target the call stays with the current target, whatever
    /// its hour angle. The hold thus delays the handover bullets 2–4 make or
    /// gives it to a peer of the waiting target that is clear, and sends the
    /// mount to no target that will be flipped or left again minutes later.
    fn instead_of<'a>(
        &self,
        chosen: Survivor<'a>,
        standings: &[Standing<'a>],
        progress: &PlanProgress,
        current_filter: Option<&str>,
    ) -> Option<Survivor<'a>> {
        // `Standing::dark_need` is 0 for every target while the Moon is up.
        let current = standings.iter().find(|s| self.goes_on(s.survivor.target))?;
        let waits = |s: &Standing<'_>| {
            !self.goes_on(s.survivor.target)
                && self.waits(s.survivor.target, s.dark_need, current.dark_need)
        };
        let chosen = standings
            .iter()
            .find(|s| std::ptr::eq(s.survivor.target, chosen.target))?;
        if !waits(chosen) {
            return None;
        }
        let hour_angle = |s: &Standing<'_>| self.hour_angle(s.survivor.target);
        let takes_over = |s: &Standing<'_>| {
            !self.goes_on(s.survivor.target)
                && hour_angle(s) >= 0.0
                && !waits(s)
                && hour_angle(s) - hour_angle(chosen) <= TRANSIT_TIE_BAND_HOURS
                && s.dark_need >= current.dark_need.max(chosen.dark_need)
        };
        let clear: Vec<Standing<'a>> = standings
            .iter()
            .filter(|s| takes_over(s))
            .copied()
            .collect();
        let instead =
            break_transit_tie(&clear, progress, current_filter).unwrap_or(current.survivor);
        tracing::debug!(
            target = %chosen.survivor.target.slug,
            current_target = %current.survivor.target.slug,
            hour_angle_hours = hour_angle(chosen),
            instead = %instead.target.slug,
            "the chosen target is about to cross the meridian; it waits"
        );
        Some(instead)
    }
}

/// Bullet 2's hold: the survivor `name` names, while it competes — it
/// is in the transit tie band, or the Moon is down and it stands near the
/// zenith — and no competing survivor's next exposure needs a darker sky
/// (with the Moon up, none does). `None` when `name` names no survivor or
/// the survivor does not hold.
///
/// Near culmination, or near the zenith in a moonless hour, staying on
/// the current target costs nothing, and leaving it costs a full
/// acquisition. Without the hold, two competing targets whose progress
/// differs by less than one frame's share would trade the lead after
/// every frame, since `next_target` keeps no state and the orchestrator
/// asks it after each one.
fn current_target_holding<'a>(
    standings: &[Standing<'a>],
    name: &str,
    best_ha: f64,
) -> Option<Survivor<'a>> {
    let Some(t) = standings.iter().find(|s| s.survivor.target.held_by(name)) else {
        tracing::debug!(
            current_target = %name,
            "the current target is not a viable active target; it holds nothing"
        );
        return None;
    };
    if !t.competes {
        tracing::debug!(
            current_target = %name,
            abs_hour_angle = t.abs_ha,
            best_abs_hour_angle = best_ha,
            altitude_degrees = t.survivor.altitude_degrees,
            "the current target no longer competes: it is outside the transit tie band, and not within a moonless hour's zenith reach"
        );
        return None;
    }
    if let Some(darker) = standings
        .iter()
        .find(|s| s.competes && s.dark_need > t.dark_need)
    {
        tracing::debug!(
            current_target = %name,
            dark_need = t.dark_need,
            darker_target = %darker.survivor.target.slug,
            darker_need = darker.dark_need,
            "with the Moon down, a competing target needs a darker sky; the current target does not hold"
        );
        return None;
    }
    tracing::debug!(
        current_target = %name,
        in_band = t.in_band,
        "the current target holds"
    );
    Some(t.survivor)
}

/// [`break_transit_tie`]'s sort key: the negated `dark_need`, whether the
/// survivor is outside the tie band, its progress fraction, whether its
/// next exposure's filter differs from the wheel's, and its |HA|.
type TieKey = (f64, bool, f64, bool, f64);

/// Bullets 2–4: among the competing survivors, the greatest `dark_need`
/// wins, then one in the transit tie band over one outside it, then the
/// least completed-to-goal fraction, then a next exposure whose filter
/// matches `current_filter`, then the closer transit, then target-store
/// list order (survivors keep the store's list order, so the scan's
/// strict `<` is that final tie-break). With the Moon up every
/// `dark_need` is 0 and only the band competes. `None` only when no
/// survivor competes, which the best-|HA| survivor always does.
fn break_transit_tie<'a>(
    standings: &[Standing<'a>],
    progress: &PlanProgress,
    current_filter: Option<&str>,
) -> Option<Survivor<'a>> {
    let mut chosen: Option<(Survivor<'a>, TieKey)> = None;
    for s in standings.iter().filter(|s| s.competes) {
        let survivor = s.survivor;
        // Compared as `&str` — `filter_key`'s normalisation (absent /
        // `null` / `""` all mean the unfiltered slot) applied without
        // its allocation, since this runs per candidate at frame
        // cadence.
        let filter_matches_wheel = match (current_filter, survivor.next) {
            (Some(in_wheel), Some(entry)) => entry.filter.as_deref().unwrap_or("") == in_wheel,
            _ => false,
        };
        // Sort key, in bullet order: the darkest sky needed (bullet 2 —
        // negated so the most sorts first), then a target in the band
        // (negated so `false` = in the band sorts first), then least
        // fraction (bullet 3), then a matching filter (bullet 4 — negated
        // so `false` = match sorts first), then the |HA| itself so two
        // otherwise-equal candidates still prefer the closer transit.
        // Target-store list order wins remaining exact ties via the
        // strict `<`.
        let key = (
            -s.dark_need,
            !s.in_band,
            progress.fraction(survivor.target),
            !filter_matches_wheel,
            s.abs_ha,
        );
        let better = match &chosen {
            None => true,
            Some((_, k)) => key
                .partial_cmp(k)
                .unwrap_or(std::cmp::Ordering::Equal)
                .is_lt(),
        };
        if better {
            chosen = Some((survivor, key));
        }
    }
    chosen.map(|(s, _)| s)
}

/// What bullet 1 leaves of the targets.
#[derive(Debug, Default)]
struct Elimination<'a> {
    survivors: Vec<Survivor<'a>>,
    /// Whether the Moon alone held back a target above its floor.
    moon_held: bool,
    /// Whether one of those has a goal held back only for haze.
    haze_held: bool,
    /// Whether the Moon is below the horizon at the call's time. It is
    /// read only when a survivor's next exposure needs a dark sky, and then
    /// the read is the one its check already made, so a planner without
    /// Moon rules never consults the Moon. A phase the ephemeris cannot
    /// read makes every separation a rule requires NaN, none above 0, so
    /// it leaves this false and the ranking without the rules.
    moon_down: bool,
}

/// A target-less recommendation carrying only `reason`.
const fn none_with(reason: NextTargetReason) -> NextTargetRecommendation {
    NextTargetRecommendation {
        target: None,
        reason,
        exposure: None,
        sub: None,
        position_angle_degrees: None,
    }
}

/// What bullet 1's altitude cut needs beyond the sky and the targets:
/// the floor of a target that sets none of its own, and what a target's
/// window lasts (rp.md § Decision Logic bullet 1).
#[derive(Debug, Clone, Copy)]
struct FloorCheck<'a> {
    /// The floor of a target without its own `min_altitude_degrees`.
    default_min_altitude_deg: f64,
    /// The target the caller is imaging: its window carries no
    /// acquisition while its next frame keeps the filter in the wheel,
    /// unless the caller acquires it again.
    current_target: Option<CurrentTarget<'a>>,
    /// The filter in the wheel; `None` when the rig has none or it could
    /// not be read, which counts as a frame keeping it.
    current_filter: Option<&'a str>,
    /// A new target's acquisition, added to its window.
    acquisition_margin: Duration,
}

impl FloorCheck<'_> {
    /// `t`'s floor: its own, else the default.
    fn floor(&self, t: &PlannerTarget) -> f64 {
        t.min_altitude_degrees
            .unwrap_or(self.default_min_altitude_deg)
    }

    /// Seconds from the call to the end of `t`'s next frame, which lasts
    /// `exposure_secs` through `filter` (`None` or `""` unfiltered): the
    /// exposure alone for the current target keeping the filter in the
    /// wheel, and the acquisition margin before it for any other target,
    /// for a current target the caller acquires again, or for one whose
    /// frame changes the filter, since the caller refocuses after a filter
    /// change. An unfiltered frame keeps
    /// whatever the wheel holds.
    fn window_secs(&self, t: &PlannerTarget, exposure_secs: f64, filter: Option<&str>) -> f64 {
        let keeps_filter = match (filter.filter(|f| !f.is_empty()), self.current_filter) {
            (Some(frame), Some(in_wheel)) => frame == in_wheel,
            _ => true,
        };
        if keeps_filter && self.current_target.is_some_and(|c| !c.acquires(t)) {
            exposure_secs
        } else {
            exposure_secs + self.acquisition_margin.as_secs_f64()
        }
    }
}

/// `coords`' altitude `secs` after `now`: NaN, which clears no floor,
/// when the ephemeris cannot place it then or the instant is out of
/// range.
fn altitude_after(
    eph: &impl Ephemeris,
    site: &Site,
    now: Timestamp,
    coords: rp_ephemeris::IcrsCoord,
    secs: f64,
) -> f64 {
    SignedDuration::try_from_secs_f64(secs)
        .ok()
        .and_then(|d| now.checked_add(d).ok())
        .and_then(|end| eph.alt_az(site, coords, end).ok())
        .map_or(f64::NAN, |aa| aa.altitude_degrees)
}

/// Step 1: eliminate, under a dark sky (the caller drops every target
/// while the Sun is above the Sun limit, however high it stands): a
/// target whose computed alt is below its floor (per-target if set,
/// else `floor_check`'s default) is dropped, and so is an
/// exhausted one — every `exposures[]` entry's `ask` met by its
/// derived good frames (rp.md § Decision Logic bullet 6's "met its
/// integration goal"), and so is one the Moon holds back (rp.md § Moon
/// Avoidance), whose survivors carry the goal the Moon allows next.
/// Last, a target whose altitude at the end of its window — its next
/// exposure, or a plan-less target's `fallback_exposure` duration, plus
/// the acquisition margin unless it is the current target keeping the
/// filter in the wheel — is below its floor is dropped.
fn eliminate<'a>(
    eph: &impl Ephemeris,
    site: &Site,
    now: Timestamp,
    targets: &'a [PlannerTarget],
    floor_check: &FloorCheck<'_>,
    progress: &PlanProgress,
    moon: &MoonInputs<'_>,
) -> Elimination<'a> {
    let mut sky = MoonSky::new(eph, site, now);
    let mut moon_held = false;
    let mut haze_held = false;
    let mut survivors: Vec<Survivor<'a>> = Vec::new();
    for t in targets {
        if progress.is_exhausted(t) {
            tracing::debug!(
                target = %t.slug,
                "target met its integration goal; eliminated from next_target evaluation"
            );
            continue;
        }
        // The validated plan coordinate converts total-ly to the
        // ephemeris crate's computed coordinate: a valid plan coord is
        // always a valid transform input.
        let coords: rp_ephemeris::IcrsCoord = t.coord.into();
        let aa = match eph.alt_az(site, coords, now) {
            Ok(aa) => aa,
            Err(e) => {
                // ERFA can refuse the alt/az transform at degenerate
                // sites (e.g. exactly the pole). Log it so a
                // configuration problem doesn't disguise itself as
                // "all targets below floor"; continue past the
                // offender.
                tracing::debug!(
                    target = %t.slug,
                    error = %e,
                    "alt/az transform failed; skipping target in next_target evaluation"
                );
                continue;
            }
        };
        let floor = floor_check.floor(t);
        // A NaN altitude (an ephemeris that cannot place the target)
        // clears no floor.
        if aa.altitude_degrees.is_nan() || aa.altitude_degrees < floor {
            continue;
        }
        // The Moon is checked over the same window as the altitude below:
        // a frame after a new target's acquisition, or after a refocus for
        // a filter change, starts that much later.
        let window_for = |filter: Option<&str>, exposure_secs: f64| {
            floor_check.window_secs(t, exposure_secs, filter)
        };
        match sky.judge(moon, t, progress, window_for) {
            TargetMoon::Allowed { next, dark_need } => {
                // The window lasts the next exposure, the goal the Moon
                // chose; a plan-less target's is the caller's fallback
                // exposure, or nothing when the caller names no duration.
                let (exposure_secs, filter) = next.map_or_else(
                    || {
                        let fallback = moon.fallback_exposure;
                        (
                            fallback.and_then(|f| f.duration_secs).unwrap_or(0.0),
                            fallback.and_then(|f| f.filter.as_deref()),
                        )
                    },
                    |e| (e.duration_secs, e.filter.as_deref()),
                );
                let window_secs = floor_check.window_secs(t, exposure_secs, filter);
                let altitude_at_end = altitude_after(eph, site, now, coords, window_secs);
                if altitude_at_end.is_nan() || altitude_at_end < floor {
                    tracing::debug!(
                        target = %t.slug,
                        floor,
                        window_secs,
                        altitude_at_end,
                        "the target would sink below its floor before its next frame ends; eliminated from next_target evaluation"
                    );
                    continue;
                }
                survivors.push(Survivor {
                    target: t,
                    next,
                    dark_need,
                    altitude_degrees: aa.altitude_degrees,
                });
            }
            TargetMoon::HeldBack { haze } => {
                tracing::debug!(
                    target = %t.slug,
                    "the Moon holds back every goal the target has left; eliminated from next_target evaluation"
                );
                moon_held = true;
                haze_held |= haze;
            }
        }
    }
    let moon_down = survivors.iter().any(|s| s.dark_need > 0.0) && sky.is_down();
    Elimination {
        survivors,
        moon_held,
        haze_held,
        moon_down,
    }
}

/// Why an empty survivor set ends (or pauses) the night. Every target
/// met its integration goal: the session is complete regardless of
/// what the sky is doing — the other `EndOfSession` trigger of rp.md
/// §"Dynamic Planner" bullet 6. Otherwise, distinguish "the sky is too
/// bright to image" from "all targets are genuinely below the altitude
/// floor": with the Sun at or below the Sun limit (`sky_bright`
/// false) every target under its floor is `AllBelowMinAltitude`.
/// Brighter than that, the Sun's own trend tells the two bright ends
/// of the night apart: a climbing Sun (re-sampled
/// `SUN_TREND_SAMPLE_SECS` ahead from `sun_alt`, its altitude at
/// `now`) is the dawn side — the night is over, `EndOfSession` — while
/// a descending Sun matches rp.md's "the night has not started",
/// `WaitForTwilight`. A level Sun (only at the culminations) ties to
/// waiting, because a wait loop re-asks and self-corrects while ending
/// a session is final.
fn no_survivors_reason(
    eph: &impl Ephemeris,
    site: &Site,
    now: Timestamp,
    sun_alt: f64,
    sky_bright: bool,
    targets: &[PlannerTarget],
    progress: &PlanProgress,
) -> NextTargetReason {
    if targets.iter().all(|t| progress.is_exhausted(t)) {
        return NextTargetReason::EndOfSession;
    }
    if sky_bright {
        // Unreachable overflow degrades to a flat trend, which falls
        // through to the recoverable wait branch below.
        let resample = now
            .checked_add(SignedDuration::from_secs(SUN_TREND_SAMPLE_SECS))
            .unwrap_or(now);
        let sun_alt_later = eph.sun_position(site, resample).alt_az.altitude_degrees;
        if sun_alt_later > sun_alt {
            NextTargetReason::EndOfSession
        } else {
            NextTargetReason::WaitForTwilight
        }
    } else {
        NextTargetReason::AllBelowMinAltitude
    }
}

/// Hour angle of `target_ra_hours` at `lst_hours`, normalised to
/// the half-open interval `(-12, 12]` (negative = east of meridian,
/// positive = west).
#[must_use]
pub fn signed_hour_angle(lst_hours: f64, target_ra_hours: f64) -> f64 {
    let mut ha = (lst_hours - target_ra_hours).rem_euclid(24.0);
    if ha > 12.0 {
        ha -= 24.0;
    }
    ha
}

/// Project a store-backed [`rp_targets::Target`] onto a [`PlannerTarget`]
/// candidate for `next_target` (rp.md § Target Store). `slug` is the
/// target's stable identity; `display_name` rides along for the caller,
/// freely operator-editable and unsuited as a lookup key. The validated
/// `coord` is shared directly — both types hold the same
/// `rp_targets::IcrsCoord`, so no re-validation is needed. Every goal's
/// quota is required and finite (`validate_goals`
/// rejects zero), so each maps to an `ask: Some(_)` entry — a
/// store-backed target's plan never "recommends forever": every plan
/// entry it projects to carries a finite goal.
impl From<&rp_targets::Target> for PlannerTarget {
    fn from(t: &rp_targets::Target) -> Self {
        Self {
            slug: t.slug.as_str().to_string(),
            display_name: t.display_name.clone(),
            coord: t.coord,
            min_altitude_degrees: t.scheduling.and_then(|s| s.min_altitude_degrees),
            position_angle_degrees: t.position_angle_degrees,
            avoid_moon: t.scheduling.and_then(|s| s.avoid_moon),
            exposures: t
                .goals
                .iter()
                .map(|g| ExposureSpec {
                    filter: (!g.filter.is_empty()).then(|| g.filter.clone()),
                    duration_secs: nearest_secs(match g.quota {
                        GoalQuota::Frames {
                            exposure_duration, ..
                        } => exposure_duration,
                        GoalQuota::Integration { fallback_sub, .. } => fallback_sub,
                    }),
                    binning: g.binning,
                    readout_mode: g.readout_mode.clone(),
                    gain: g.gain,
                    offset: g.offset,
                    ask: Some(match g.quota {
                        GoalQuota::Frames { desired_count, .. } => Ask::Frames(desired_count),
                        GoalQuota::Integration { integration, .. } => Ask::Integration(integration),
                    }),
                    sky: None,
                    sub: TimeSub::of(g),
                })
                .collect(),
            mosaic: None,
        }
    }
}

/// `d` in seconds, as the `f64` nearest it: a `4.56s` goal is `4.56`.
///
/// `Duration::as_secs_f64` adds the whole seconds to a fraction already
/// rounded on its own, so it rounds twice and reads 4.5600000000000005.
/// Here the nanosecond count is formed exactly — `mul_add` rounds once,
/// and the count is exact below 2^53 ns, about 104 days — and the
/// division by 10^9 is the one rounding. A duration of 2^32 s or more,
/// which no exposure is, falls back to `as_secs_f64`.
fn nearest_secs(d: std::time::Duration) -> f64 {
    u32::try_from(d.as_secs()).map_or(d.as_secs_f64(), |secs| {
        f64::from(secs).mul_add(1e9, f64::from(d.subsec_nanos())) / 1e9
    })
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use jiff::civil::Date;

    use super::*;
    use rp_ephemeris::{
        AltAz, EphemerisError, IcrsCoord, LocalSiderealTime, MoonInfo, RiseSet, Site, SunInfo,
        TwilightKind, TwilightWindow,
    };

    /// A progress snapshot with `good == total` counts per plan entry,
    /// in plan order — the ungraded case, which is what every decision
    /// test here cares about. The scan derives these for real; the
    /// decision logic only ever reads them.
    fn met(entries: &[(&str, &[u32])]) -> PlanProgress {
        let mut p = PlanProgress::default();
        for (name, counts) in entries {
            p.insert(
                name,
                counts
                    .iter()
                    .map(|&n| GoalProgress::of_frames(n, n, std::time::Duration::from_mins(1)))
                    .collect(),
            );
        }
        p
    }

    /// Hand-rolled mock so the decision logic is testable without
    /// hitting real ERFA. The closures fix the answers per-target.
    #[derive(Default)]
    struct MockEphemeris {
        /// (`ra_hours`, `dec_degrees`) → `altitude_degrees`
        alt_overrides: Vec<((f64, f64), f64)>,
        /// Sun altitude at the tests' `now()` epoch.
        sun_alt: f64,
        /// Sun-altitude change per minute after `now()` — drives the
        /// dusk/dawn trend check. `0.0` freezes the Sun (a level Sun
        /// reads as the dusk side).
        sun_alt_rate_deg_per_min: f64,
        lst_hours: f64,
        /// (`ra_hours`, `dec_degrees`) → altitude change per minute
        /// after `now()`: a negative rate sets the target. Absent, its
        /// altitude holds.
        alt_rates: Vec<((f64, f64), f64)>,
    }

    impl Ephemeris for MockEphemeris {
        fn sidereal_time(&self, _site: &Site, _t: Timestamp) -> LocalSiderealTime {
            LocalSiderealTime {
                lst_hours: self.lst_hours,
            }
        }
        fn alt_az(
            &self,
            _site: &Site,
            target: IcrsCoord,
            t: Timestamp,
        ) -> Result<AltAz, EphemerisError> {
            let of_target = |table: &[((f64, f64), f64)]| {
                table.iter().find_map(|((ra, dec), value)| {
                    ((ra - target.ra_hours).abs() < 1e-9 && (dec - target.dec_degrees).abs() < 1e-9)
                        .then_some(*value)
                })
            };
            let minutes = t.duration_since(now()).as_secs_f64() / 60.0;
            let alt = of_target(&self.alt_overrides).unwrap_or(0.0)
                + of_target(&self.alt_rates).unwrap_or(0.0) * minutes;
            Ok(AltAz {
                altitude_degrees: alt,
                azimuth_degrees: 0.0,
            })
        }
        // The decision logic only consults `alt_az` and
        // `sun_position`; the remaining trait methods exist to satisfy
        // the impl block but are never called from these tests.
        // Mark them coverage-skip so they don't depress the patch %.
        #[cfg_attr(coverage_nightly, coverage(off))]
        fn transit(&self, _site: &Site, _target: IcrsCoord, _date: Date) -> Option<Timestamp> {
            None
        }
        #[cfg_attr(coverage_nightly, coverage(off))]
        fn rise_set(
            &self,
            _site: &Site,
            _target: IcrsCoord,
            _date: Date,
            _min: f64,
        ) -> Option<RiseSet> {
            None
        }
        #[cfg_attr(coverage_nightly, coverage(off))]
        fn meridian_flip(
            &self,
            _site: &Site,
            _target: IcrsCoord,
            _t: Timestamp,
            _side: rp_ephemeris::SideOfPier,
        ) -> Option<SignedDuration> {
            None
        }
        fn sun_position(&self, _site: &Site, t: Timestamp) -> SunInfo {
            let minutes = (t - now()).as_secs() as f64 / 60.0;
            SunInfo {
                coords: IcrsCoord {
                    ra_hours: 0.0,
                    dec_degrees: 0.0,
                },
                alt_az: AltAz {
                    altitude_degrees: self.sun_alt + self.sun_alt_rate_deg_per_min * minutes,
                    azimuth_degrees: 0.0,
                },
            }
        }
        #[cfg_attr(coverage_nightly, coverage(off))]
        fn twilight(&self, _site: &Site, _date: Date, _kind: TwilightKind) -> TwilightWindow {
            TwilightWindow {
                begin_utc: None,
                end_utc: None,
            }
        }
        #[cfg_attr(coverage_nightly, coverage(off))]
        fn moon_position(&self, _site: &Site, _t: Timestamp) -> MoonInfo {
            MoonInfo {
                coords: IcrsCoord {
                    ra_hours: 0.0,
                    dec_degrees: 0.0,
                },
                alt_az: AltAz {
                    altitude_degrees: 0.0,
                    azimuth_degrees: 0.0,
                },
                phase_degrees: 0.0,
                illumination_fraction: 0.5,
            }
        }
        #[cfg_attr(coverage_nightly, coverage(off))]
        fn moon_separation(&self, _target: IcrsCoord, _t: Timestamp) -> f64 {
            0.0
        }
    }

    fn site() -> Site {
        Site::new(47.6062, -122.3321).unwrap()
    }

    fn now() -> Timestamp {
        crate::test_time::utc(2026, 11, 1, 6, 0, 0)
    }

    #[test]
    fn empty_targets_return_no_targets_configured() {
        let rec = next_target(
            &MockEphemeris::default(),
            &site(),
            now(),
            &[],
            20.0,
            DEFAULT_MAX_SUN_ALTITUDE_DEG,
            None,
            &PlanProgress::default(),
            None,
            None,
            &MoonInputs::default(),
            Duration::ZERO,
            None,
        );
        assert!(rec.target.is_none());
        assert_eq!(rec.reason, NextTargetReason::NoTargetsConfigured);
    }

    #[test]
    fn target_below_min_alt_is_eliminated() {
        let eph = MockEphemeris {
            alt_overrides: vec![((0.7123, 41.27), 10.0)],
            sun_alt: -25.0, // true astronomical night (sun < -18°)
            sun_alt_rate_deg_per_min: 0.0,
            lst_hours: 12.0,
            alt_rates: Vec::new(),
        };
        let targets = vec![PlannerTarget {
            slug: "M31".into(),
            display_name: "M31".into(),
            coord: rp_targets::IcrsCoord::try_new(0.7123, 41.27).unwrap(),
            min_altitude_degrees: None,
            position_angle_degrees: None,
            avoid_moon: None,
            exposures: Vec::new(),
            mosaic: None,
        }];
        let rec = next_target(
            &eph,
            &site(),
            now(),
            &targets,
            30.0,
            DEFAULT_MAX_SUN_ALTITUDE_DEG,
            None,
            &PlanProgress::default(),
            None,
            None,
            &MoonInputs::default(),
            Duration::ZERO,
            None,
        );
        assert!(rec.target.is_none());
        assert_eq!(rec.reason, NextTargetReason::AllBelowMinAltitude);
    }

    #[test]
    fn a_level_daytime_sun_is_wait_for_twilight() {
        let eph = MockEphemeris {
            alt_overrides: vec![((0.7123, 41.27), 10.0)],
            sun_alt: 30.0, // the Sun is up and, frozen at rate 0, not climbing
            sun_alt_rate_deg_per_min: 0.0,
            lst_hours: 12.0,
            alt_rates: Vec::new(),
        };
        let targets = vec![PlannerTarget {
            slug: "M31".into(),
            display_name: "M31".into(),
            coord: rp_targets::IcrsCoord::try_new(0.7123, 41.27).unwrap(),
            min_altitude_degrees: None,
            position_angle_degrees: None,
            avoid_moon: None,
            exposures: Vec::new(),
            mosaic: None,
        }];
        let rec = next_target(
            &eph,
            &site(),
            now(),
            &targets,
            30.0,
            DEFAULT_MAX_SUN_ALTITUDE_DEG,
            None,
            &PlanProgress::default(),
            None,
            None,
            &MoonInputs::default(),
            Duration::ZERO,
            None,
        );
        assert!(rec.target.is_none());
        assert_eq!(rec.reason, NextTargetReason::WaitForTwilight);
    }

    #[test]
    fn nautical_twilight_returns_wait_for_twilight_not_all_below_min_altitude() {
        // Sun at -10° (nautical twilight, between civil at -6° and
        // astronomical at -18°). Per rp.md bullet 6, the night has not
        // started → WaitForTwilight, not AllBelowMinAltitude.
        let eph = MockEphemeris {
            alt_overrides: vec![((0.7123, 41.27), 10.0)],
            sun_alt: -10.0,
            sun_alt_rate_deg_per_min: 0.0,
            lst_hours: 12.0,
            alt_rates: Vec::new(),
        };
        let targets = vec![PlannerTarget {
            slug: "M31".into(),
            display_name: "M31".into(),
            coord: rp_targets::IcrsCoord::try_new(0.7123, 41.27).unwrap(),
            min_altitude_degrees: None,
            position_angle_degrees: None,
            avoid_moon: None,
            exposures: Vec::new(),
            mosaic: None,
        }];
        let rec = next_target(
            &eph,
            &site(),
            now(),
            &targets,
            30.0,
            DEFAULT_MAX_SUN_ALTITUDE_DEG,
            None,
            &PlanProgress::default(),
            None,
            None,
            &MoonInputs::default(),
            Duration::ZERO,
            None,
        );
        assert_eq!(rec.reason, NextTargetReason::WaitForTwilight);
    }

    #[test]
    fn a_descending_twilight_sun_is_wait_for_twilight() {
        // Evening twilight: the Sun at -10° and sinking — the night
        // has not started, wait for it.
        let eph = MockEphemeris {
            alt_overrides: vec![((0.7123, 41.27), 10.0)],
            sun_alt: -10.0,
            sun_alt_rate_deg_per_min: -0.2,
            lst_hours: 12.0,
            alt_rates: Vec::new(),
        };
        let targets = vec![PlannerTarget {
            slug: "M31".into(),
            display_name: "M31".into(),
            coord: rp_targets::IcrsCoord::try_new(0.7123, 41.27).unwrap(),
            min_altitude_degrees: None,
            position_angle_degrees: None,
            avoid_moon: None,
            exposures: Vec::new(),
            mosaic: None,
        }];
        let rec = next_target(
            &eph,
            &site(),
            now(),
            &targets,
            30.0,
            DEFAULT_MAX_SUN_ALTITUDE_DEG,
            None,
            &PlanProgress::default(),
            None,
            None,
            &MoonInputs::default(),
            Duration::ZERO,
            None,
        );
        assert_eq!(rec.reason, NextTargetReason::WaitForTwilight);
    }

    #[test]
    fn a_climbing_twilight_sun_is_end_of_session() {
        // Morning twilight: the Sun at -10° and climbing — the night
        // is over.
        let eph = MockEphemeris {
            alt_overrides: vec![((0.7123, 41.27), 10.0)],
            sun_alt: -10.0,
            sun_alt_rate_deg_per_min: 0.2,
            lst_hours: 12.0,
            alt_rates: Vec::new(),
        };
        let targets = vec![PlannerTarget {
            slug: "M31".into(),
            display_name: "M31".into(),
            coord: rp_targets::IcrsCoord::try_new(0.7123, 41.27).unwrap(),
            min_altitude_degrees: None,
            position_angle_degrees: None,
            avoid_moon: None,
            exposures: Vec::new(),
            mosaic: None,
        }];
        let rec = next_target(
            &eph,
            &site(),
            now(),
            &targets,
            30.0,
            DEFAULT_MAX_SUN_ALTITUDE_DEG,
            None,
            &PlanProgress::default(),
            None,
            None,
            &MoonInputs::default(),
            Duration::ZERO,
            None,
        );
        assert!(rec.target.is_none());
        assert_eq!(rec.reason, NextTargetReason::EndOfSession);
    }

    #[test]
    fn a_climbing_daytime_sun_is_end_of_session() {
        // A session invoked mid-morning: the Sun is high and still
        // climbing. This calendar night is over — end, don't wait.
        let eph = MockEphemeris {
            alt_overrides: vec![((0.7123, 41.27), 10.0)],
            sun_alt: 30.0,
            sun_alt_rate_deg_per_min: 0.2,
            lst_hours: 12.0,
            alt_rates: Vec::new(),
        };
        let targets = vec![PlannerTarget {
            slug: "M31".into(),
            display_name: "M31".into(),
            coord: rp_targets::IcrsCoord::try_new(0.7123, 41.27).unwrap(),
            min_altitude_degrees: None,
            position_angle_degrees: None,
            avoid_moon: None,
            exposures: Vec::new(),
            mosaic: None,
        }];
        let rec = next_target(
            &eph,
            &site(),
            now(),
            &targets,
            30.0,
            DEFAULT_MAX_SUN_ALTITUDE_DEG,
            None,
            &PlanProgress::default(),
            None,
            None,
            &MoonInputs::default(),
            Duration::ZERO,
            None,
        );
        assert_eq!(rec.reason, NextTargetReason::EndOfSession);
    }

    #[test]
    fn a_climbing_sun_still_below_astronomical_dusk_is_all_below_min_altitude() {
        // Pre-dawn astronomical night: the Sun rises toward -18° but
        // has not crossed it. It is still properly dark, so a
        // below-floor target set is reported as such — dawn is only
        // declared once the sky is actually bright.
        let eph = MockEphemeris {
            alt_overrides: vec![((0.7123, 41.27), 10.0)],
            sun_alt: -25.0,
            sun_alt_rate_deg_per_min: 0.2,
            lst_hours: 12.0,
            alt_rates: Vec::new(),
        };
        let targets = vec![PlannerTarget {
            slug: "M31".into(),
            display_name: "M31".into(),
            coord: rp_targets::IcrsCoord::try_new(0.7123, 41.27).unwrap(),
            min_altitude_degrees: None,
            position_angle_degrees: None,
            avoid_moon: None,
            exposures: Vec::new(),
            mosaic: None,
        }];
        let rec = next_target(
            &eph,
            &site(),
            now(),
            &targets,
            30.0,
            DEFAULT_MAX_SUN_ALTITUDE_DEG,
            None,
            &PlanProgress::default(),
            None,
            None,
            &MoonInputs::default(),
            Duration::ZERO,
            None,
        );
        assert_eq!(rec.reason, NextTargetReason::AllBelowMinAltitude);
    }

    // --- the Sun limit (rp.md bullet 1's bright-sky elimination) ---

    /// One dec-0 target at RA 12 h — transiting at the mocks' LST and
    /// standing at 50°, far above the 20° floor — under a Sun at
    /// `sun_alt`, moving `rate` degrees a minute.
    fn up_target_under_sun(sun_alt: f64, rate: f64) -> (MockEphemeris, Vec<PlannerTarget>) {
        let eph = MockEphemeris {
            alt_overrides: vec![((12.0, 0.0), 50.0)],
            sun_alt,
            sun_alt_rate_deg_per_min: rate,
            lst_hours: 12.0,
            alt_rates: Vec::new(),
        };
        (eph, vec![target_with_plan("M42", 12.0, Vec::new())])
    }

    fn decide_with_sun_limit(
        eph: &MockEphemeris,
        targets: &[PlannerTarget],
        max_sun_altitude_deg: f64,
        progress: &PlanProgress,
    ) -> NextTargetRecommendation {
        next_target(
            eph,
            &site(),
            now(),
            targets,
            20.0,
            max_sun_altitude_deg,
            None,
            progress,
            None,
            None,
            &MoonInputs::default(),
            Duration::ZERO,
            None,
        )
    }

    #[test]
    fn an_up_target_under_an_evening_twilight_sun_is_wait_for_twilight() {
        // The Sun at -8° and sinking: nautical twilight, the night not
        // started. The target stands high above its floor and is still
        // not recommended.
        let (eph, targets) = up_target_under_sun(-8.0, -0.2);
        let rec = decide_with_sun_limit(
            &eph,
            &targets,
            DEFAULT_MAX_SUN_ALTITUDE_DEG,
            &PlanProgress::default(),
        );
        assert!(rec.target.is_none(), "recommended {:?}", rec.target);
        assert_eq!(rec.reason, NextTargetReason::WaitForTwilight);
    }

    #[test]
    fn an_up_target_under_a_morning_twilight_sun_is_end_of_session() {
        // The Sun at -15° and climbing: dawn's astronomical twilight.
        // The target is still up, and the night is over.
        let (eph, targets) = up_target_under_sun(-15.0, 0.2);
        let rec = decide_with_sun_limit(
            &eph,
            &targets,
            DEFAULT_MAX_SUN_ALTITUDE_DEG,
            &PlanProgress::default(),
        );
        assert!(rec.target.is_none(), "recommended {:?}", rec.target);
        assert_eq!(rec.reason, NextTargetReason::EndOfSession);
    }

    #[test]
    fn a_sun_exactly_at_the_limit_counts_as_dark() {
        let (eph, targets) = up_target_under_sun(DEFAULT_MAX_SUN_ALTITUDE_DEG, -0.2);
        let rec = decide_with_sun_limit(
            &eph,
            &targets,
            DEFAULT_MAX_SUN_ALTITUDE_DEG,
            &PlanProgress::default(),
        );
        assert_eq!(rec.reason, NextTargetReason::BestTransitingCandidate);
        assert_eq!(rec.target.expect("expected a target").slug, "M42");
    }

    #[test]
    fn a_brighter_sun_limit_recommends_an_up_target_in_twilight() {
        let (eph, targets) = up_target_under_sun(-8.0, -0.2);
        let rec = decide_with_sun_limit(&eph, &targets, -6.0, &PlanProgress::default());
        assert_eq!(rec.reason, NextTargetReason::BestTransitingCandidate);
        assert_eq!(rec.target.expect("expected a target").slug, "M42");
    }

    #[test]
    fn a_sun_limit_of_90_eliminates_no_target_in_daylight() {
        let (eph, targets) = up_target_under_sun(30.0, 0.2);
        let rec = decide_with_sun_limit(&eph, &targets, 90.0, &PlanProgress::default());
        assert_eq!(rec.reason, NextTargetReason::BestTransitingCandidate);
    }

    #[test]
    fn under_a_brighter_limit_a_below_floor_target_in_twilight_is_all_below_min_altitude() {
        // The same sinking -8° Sun, but -6° is the limit: the sky counts
        // as dark, so a target below its floor is reported as such, not
        // as a wait for twilight.
        let (eph, mut targets) = up_target_under_sun(-8.0, -0.2);
        targets[0].min_altitude_degrees = Some(60.0);
        let rec = decide_with_sun_limit(&eph, &targets, -6.0, &PlanProgress::default());
        assert!(rec.target.is_none(), "recommended {:?}", rec.target);
        assert_eq!(rec.reason, NextTargetReason::AllBelowMinAltitude);
    }

    #[test]
    fn every_target_exhausted_under_a_twilight_sun_is_end_of_session() {
        // A met plan ends the session at dusk too: the sinking Sun that
        // would otherwise be a wait does not outrank it.
        let (eph, _) = up_target_under_sun(-8.0, -0.2);
        let targets = vec![target_with_plan("M42", 12.0, vec![spec("L", 1)])];
        let rec = decide_with_sun_limit(
            &eph,
            &targets,
            DEFAULT_MAX_SUN_ALTITUDE_DEG,
            &met(&[("M42", &[1])]),
        );
        assert!(rec.target.is_none(), "recommended {:?}", rec.target);
        assert_eq!(rec.reason, NextTargetReason::EndOfSession);
    }

    /// A target no computed altitude can reach — forces the
    /// no-survivors branch against the real ephemeris.
    fn never_visible_target() -> Vec<PlannerTarget> {
        vec![PlannerTarget {
            slug: "below floor".into(),
            display_name: "below floor".into(),
            coord: rp_targets::IcrsCoord::try_new(0.0, 0.0).unwrap(),
            min_altitude_degrees: Some(90.0),
            position_angle_degrees: None,
            avoid_moon: None,
            exposures: Vec::new(),
            mosaic: None,
        }]
    }

    // The two real-ephemeris tests below pin the same equinox
    // instants the BDD dusk/dawn scenarios use, but through
    // `next_target` directly — the mock tests above fix the trend
    // maths, these keep it honest against the real sky. At the UK
    // site on 2026-03-20 the Sun sits near -11° descending at
    // 19:20 UTC and near -10° climbing at 05:00 UTC.

    #[test]
    fn real_ephemeris_evening_twilight_is_wait_for_twilight() {
        let eph = rp_ephemeris::ErfarsEphemeris::new();
        let site = Site::new(51.0786, -0.2944).unwrap();
        let t = crate::test_time::utc(2026, 3, 20, 19, 20, 0);
        let sun_alt = eph.sun_position(&site, t).alt_az.altitude_degrees;
        assert!(
            (-18.0..0.0).contains(&sun_alt),
            "the pinned instant must sit in twilight; the Sun is at {sun_alt}°"
        );
        let rec = next_target(
            &eph,
            &site,
            t,
            &never_visible_target(),
            20.0,
            DEFAULT_MAX_SUN_ALTITUDE_DEG,
            None,
            &PlanProgress::default(),
            None,
            None,
            &MoonInputs::default(),
            Duration::ZERO,
            None,
        );
        assert_eq!(rec.reason, NextTargetReason::WaitForTwilight);
    }

    #[test]
    fn real_ephemeris_morning_twilight_is_end_of_session() {
        let eph = rp_ephemeris::ErfarsEphemeris::new();
        let site = Site::new(51.0786, -0.2944).unwrap();
        let t = crate::test_time::utc(2026, 3, 20, 5, 0, 0);
        let sun_alt = eph.sun_position(&site, t).alt_az.altitude_degrees;
        assert!(
            (-18.0..0.0).contains(&sun_alt),
            "the pinned instant must sit in twilight; the Sun is at {sun_alt}°"
        );
        let rec = next_target(
            &eph,
            &site,
            t,
            &never_visible_target(),
            20.0,
            DEFAULT_MAX_SUN_ALTITUDE_DEG,
            None,
            &PlanProgress::default(),
            None,
            None,
            &MoonInputs::default(),
            Duration::ZERO,
            None,
        );
        assert_eq!(rec.reason, NextTargetReason::EndOfSession);
    }

    #[test]
    fn full_astronomical_night_with_no_targets_above_floor_is_all_below_min() {
        // Sun well below -18° (true astronomical night) and every
        // target still below the floor → distinguish from twilight.
        let eph = MockEphemeris {
            alt_overrides: vec![((0.7123, 41.27), 10.0)],
            sun_alt: -25.0,
            sun_alt_rate_deg_per_min: 0.0,
            lst_hours: 12.0,
            alt_rates: Vec::new(),
        };
        let targets = vec![PlannerTarget {
            slug: "M31".into(),
            display_name: "M31".into(),
            coord: rp_targets::IcrsCoord::try_new(0.7123, 41.27).unwrap(),
            min_altitude_degrees: None,
            position_angle_degrees: None,
            avoid_moon: None,
            exposures: Vec::new(),
            mosaic: None,
        }];
        let rec = next_target(
            &eph,
            &site(),
            now(),
            &targets,
            30.0,
            DEFAULT_MAX_SUN_ALTITUDE_DEG,
            None,
            &PlanProgress::default(),
            None,
            None,
            &MoonInputs::default(),
            Duration::ZERO,
            None,
        );
        assert_eq!(rec.reason, NextTargetReason::AllBelowMinAltitude);
    }

    #[test]
    fn picks_target_closest_to_transit() {
        // LST = 12.0. Two targets above min alt:
        //   M31 at ra=0.7 → HA = 11.3 → very far from transit
        //   M42 at ra=11.0 → HA = 1.0 → close to transit
        let eph = MockEphemeris {
            alt_overrides: vec![((0.7, 41.0), 50.0), ((11.0, -5.0), 50.0)],
            sun_alt: -20.0,
            sun_alt_rate_deg_per_min: 0.0,
            lst_hours: 12.0,
            alt_rates: Vec::new(),
        };
        let targets = vec![
            PlannerTarget {
                slug: "M31".into(),
                display_name: "M31".into(),
                coord: rp_targets::IcrsCoord::try_new(0.7, 41.0).unwrap(),
                min_altitude_degrees: None,
                position_angle_degrees: None,
                avoid_moon: None,
                exposures: Vec::new(),
                mosaic: None,
            },
            PlannerTarget {
                slug: "M42".into(),
                display_name: "M42".into(),
                coord: rp_targets::IcrsCoord::try_new(11.0, -5.0).unwrap(),
                min_altitude_degrees: None,
                position_angle_degrees: None,
                avoid_moon: None,
                exposures: Vec::new(),
                mosaic: None,
            },
        ];
        let rec = next_target(
            &eph,
            &site(),
            now(),
            &targets,
            20.0,
            DEFAULT_MAX_SUN_ALTITUDE_DEG,
            None,
            &PlanProgress::default(),
            None,
            None,
            &MoonInputs::default(),
            Duration::ZERO,
            None,
        );
        let target = rec.target.expect("expected a target");
        assert_eq!(target.slug, "M42");
        assert_eq!(rec.reason, NextTargetReason::BestTransitingCandidate);
    }

    // --- progress-aware selection (rp.md bullets 3, 4, and the
    // exhausted-targets half of bullet 6) -------------------------

    /// A dec-0 target above the floor at `ra_hours`, with a plan.
    fn target_with_plan(name: &str, ra_hours: f64, exposures: Vec<ExposureSpec>) -> PlannerTarget {
        PlannerTarget {
            slug: name.into(),
            display_name: name.into(),
            coord: rp_targets::IcrsCoord::try_new(ra_hours, 0.0).unwrap(),
            min_altitude_degrees: None,
            position_angle_degrees: None,
            avoid_moon: None,
            exposures,
            mosaic: None,
        }
    }

    fn spec(filter: &str, count: u32) -> ExposureSpec {
        ExposureSpec {
            filter: Some(filter.into()),
            duration_secs: 60.0,
            binning: rp_targets::Binning { x: 1, y: 1 },
            readout_mode: None,
            gain: None,
            offset: None,
            ask: Some(Ask::Frames(count)),
            sky: None,
            sub: None,
        }
    }

    /// Every dec-0 target at the given RAs sits at 50° — selection
    /// tests care about hour angle and progress, not elimination.
    fn night_eph(ras: &[f64]) -> MockEphemeris {
        MockEphemeris {
            alt_overrides: ras.iter().map(|ra| ((*ra, 0.0), 50.0)).collect(),
            sun_alt: -25.0,
            sun_alt_rate_deg_per_min: 0.0,
            lst_hours: 12.0,
            alt_rates: Vec::new(),
        }
    }

    #[test]
    fn effective_angle_prefers_the_targets_own_value_over_the_train_default() {
        let eph = night_eph(&[12.0]);
        let mut t = target_with_plan("M31", 12.0, Vec::new());
        t.position_angle_degrees = Some(121.25);
        let rec = next_target(
            &eph,
            &site(),
            now(),
            &[t],
            20.0,
            DEFAULT_MAX_SUN_ALTITUDE_DEG,
            Some(254.0),
            &PlanProgress::default(),
            None,
            None,
            &MoonInputs::default(),
            Duration::ZERO,
            None,
        );
        assert_eq!(rec.position_angle_degrees, Some(121.25));
    }

    #[test]
    fn effective_angle_falls_back_to_the_train_default_then_north_up() {
        let eph = night_eph(&[12.0]);
        let targets = vec![target_with_plan("M31", 12.0, Vec::new())];
        let rec = next_target(
            &eph,
            &site(),
            now(),
            &targets,
            20.0,
            DEFAULT_MAX_SUN_ALTITUDE_DEG,
            Some(254.0),
            &PlanProgress::default(),
            None,
            None,
            &MoonInputs::default(),
            Duration::ZERO,
            None,
        );
        assert_eq!(rec.position_angle_degrees, Some(254.0));
        let rec = next_target(
            &eph,
            &site(),
            now(),
            &targets,
            20.0,
            DEFAULT_MAX_SUN_ALTITUDE_DEG,
            None,
            &PlanProgress::default(),
            None,
            None,
            &MoonInputs::default(),
            Duration::ZERO,
            None,
        );
        assert_eq!(rec.position_angle_degrees, Some(0.0));
    }

    #[test]
    fn no_recommendation_carries_no_effective_angle() {
        let rec = next_target(
            &MockEphemeris::default(),
            &site(),
            now(),
            &[],
            20.0,
            DEFAULT_MAX_SUN_ALTITUDE_DEG,
            Some(254.0),
            &PlanProgress::default(),
            None,
            None,
            &MoonInputs::default(),
            Duration::ZERO,
            None,
        );
        assert_eq!(rec.position_angle_degrees, None);
    }

    #[test]
    fn an_exhausted_target_is_eliminated_and_the_backup_recommended() {
        // "M31" transits (HA 0) but its whole plan is complete; the
        // farther "M42" is the only live candidate.
        let eph = night_eph(&[12.0, 10.0]);
        let targets = vec![
            target_with_plan("M31", 12.0, vec![spec("L", 1)]),
            target_with_plan("M42", 10.0, vec![spec("L", 1)]),
        ];
        let p = met(&[("M31", &[1])]);
        let rec = next_target(
            &eph,
            &site(),
            now(),
            &targets,
            20.0,
            DEFAULT_MAX_SUN_ALTITUDE_DEG,
            None,
            &p,
            None,
            None,
            &MoonInputs::default(),
            Duration::ZERO,
            None,
        );
        assert_eq!(rec.target.expect("expected a target").slug, "M42");
    }

    #[test]
    fn all_targets_exhausted_is_end_of_session_even_in_deep_night() {
        // Sun at -25° (true astronomical night) and the target still
        // above its floor — but its integration goal is met, so the
        // session is over. This is the non-dawn `EndOfSession`.
        let eph = night_eph(&[12.0]);
        let targets = vec![target_with_plan("M31", 12.0, vec![spec("L", 1)])];
        let p = met(&[("M31", &[1])]);
        let rec = next_target(
            &eph,
            &site(),
            now(),
            &targets,
            20.0,
            DEFAULT_MAX_SUN_ALTITUDE_DEG,
            None,
            &p,
            None,
            None,
            &MoonInputs::default(),
            Duration::ZERO,
            None,
        );
        assert!(rec.target.is_none());
        assert_eq!(rec.reason, NextTargetReason::EndOfSession);
    }

    #[test]
    fn a_below_floor_survivor_prevents_the_exhaustion_end_of_session() {
        // One target exhausted, the other merely below its floor: the
        // night is not over — the sky gating answers (dark sky ⇒
        // AllBelowMinAltitude), so the orchestrator keeps waiting for
        // the unfinished target to rise.
        let eph = MockEphemeris {
            alt_overrides: vec![((12.0, 0.0), 50.0), ((10.0, 0.0), 5.0)],
            sun_alt: -25.0,
            sun_alt_rate_deg_per_min: 0.0,
            lst_hours: 12.0,
            alt_rates: Vec::new(),
        };
        let targets = vec![
            target_with_plan("done", 12.0, vec![spec("L", 1)]),
            target_with_plan("still rising", 10.0, vec![spec("L", 1)]),
        ];
        let p = met(&[("done", &[1])]);
        let rec = next_target(
            &eph,
            &site(),
            now(),
            &targets,
            20.0,
            DEFAULT_MAX_SUN_ALTITUDE_DEG,
            None,
            &p,
            None,
            None,
            &MoonInputs::default(),
            Duration::ZERO,
            None,
        );
        assert!(rec.target.is_none());
        assert_eq!(rec.reason, NextTargetReason::AllBelowMinAltitude);
    }

    #[test]
    fn the_recommendation_rotates_to_the_first_incomplete_plan_entry() {
        let eph = night_eph(&[12.0]);
        let targets = vec![target_with_plan(
            "M31",
            12.0,
            vec![spec("L", 1), spec("R", 1)],
        )];
        let p = PlanProgress::default();
        let rec = next_target(
            &eph,
            &site(),
            now(),
            &targets,
            20.0,
            DEFAULT_MAX_SUN_ALTITUDE_DEG,
            None,
            &p,
            None,
            None,
            &MoonInputs::default(),
            Duration::ZERO,
            None,
        );
        assert_eq!(
            rec.exposure.expect("plan entry").filter.as_deref(),
            Some("L")
        );
        let p = met(&[("M31", &[1, 0])]);
        let rec = next_target(
            &eph,
            &site(),
            now(),
            &targets,
            20.0,
            DEFAULT_MAX_SUN_ALTITUDE_DEG,
            None,
            &p,
            None,
            None,
            &MoonInputs::default(),
            Duration::ZERO,
            None,
        );
        assert_eq!(
            rec.exposure.expect("plan entry").filter.as_deref(),
            Some("R"),
            "the completed Luminance goal must rotate the recommendation to Red"
        );
    }

    #[test]
    fn least_progress_wins_inside_the_transit_tie_band() {
        // "closer" transits exactly (HA 0) but is half done; "fresh"
        // sits 0.3 h away — inside the 0.5 h band, so bullet 3 hands
        // it the recommendation.
        let eph = night_eph(&[12.0, 11.7]);
        let targets = vec![
            target_with_plan("closer", 12.0, vec![spec("L", 2)]),
            target_with_plan("fresh", 11.7, vec![spec("L", 2)]),
        ];
        let p = met(&[("closer", &[1])]);
        let rec = next_target(
            &eph,
            &site(),
            now(),
            &targets,
            20.0,
            DEFAULT_MAX_SUN_ALTITUDE_DEG,
            None,
            &p,
            None,
            None,
            &MoonInputs::default(),
            Duration::ZERO,
            None,
        );
        assert_eq!(rec.target.expect("expected a target").slug, "fresh");
    }

    #[test]
    fn the_filter_in_the_wheel_breaks_a_progress_tie() {
        // Both candidates are untouched (fraction 0) and in-band; Red
        // is in the wheel, so the target whose next exposure is Red
        // wins (bullet 4) despite the larger |HA| and later store
        // position.
        let eph = night_eph(&[12.0, 11.7]);
        let targets = vec![
            target_with_plan("blue next", 12.0, vec![spec("Blue", 5)]),
            target_with_plan("red next", 11.7, vec![spec("Red", 5)]),
        ];
        let p = PlanProgress::default();
        let rec = next_target(
            &eph,
            &site(),
            now(),
            &targets,
            20.0,
            DEFAULT_MAX_SUN_ALTITUDE_DEG,
            None,
            &p,
            Some("Red"),
            None,
            &MoonInputs::default(),
            Duration::ZERO,
            None,
        );
        assert_eq!(rec.target.expect("expected a target").slug, "red next");
    }

    #[test]
    fn no_wheel_reading_leaves_the_tie_break_neutral() {
        // Same tie, no filter reading (no wheel, or the read failed):
        // bullet 4 abstains and the closer transit wins.
        let eph = night_eph(&[12.0, 11.7]);
        let targets = vec![
            target_with_plan("blue next", 12.0, vec![spec("Blue", 5)]),
            target_with_plan("red next", 11.7, vec![spec("Red", 5)]),
        ];
        let p = PlanProgress::default();
        let rec = next_target(
            &eph,
            &site(),
            now(),
            &targets,
            20.0,
            DEFAULT_MAX_SUN_ALTITUDE_DEG,
            None,
            &p,
            None,
            None,
            &MoonInputs::default(),
            Duration::ZERO,
            None,
        );
        assert_eq!(rec.target.expect("expected a target").slug, "blue next");
    }

    #[test]
    fn an_unfiltered_goal_never_matches_a_named_filter() {
        // The unfiltered slot is the empty key; a wheel reporting a
        // real filter name does not match it, so the in-band closer
        // transit still wins.
        let eph = night_eph(&[12.0, 11.7]);
        let targets = vec![
            target_with_plan("closer", 12.0, vec![spec("Blue", 5)]),
            target_with_plan("unfiltered", 11.7, vec![spec("", 5)]),
        ];
        let p = PlanProgress::default();
        let rec = next_target(
            &eph,
            &site(),
            now(),
            &targets,
            20.0,
            DEFAULT_MAX_SUN_ALTITUDE_DEG,
            None,
            &p,
            Some("Red"),
            None,
            &MoonInputs::default(),
            Duration::ZERO,
            None,
        );
        assert_eq!(rec.target.expect("expected a target").slug, "closer");
    }

    #[test]
    fn outside_the_band_the_closer_transit_wins_regardless_of_progress() {
        // 1.1 h of hour angle is past the 0.5 h tie band: transit
        // preference (bullet 2) stays primary and the nearly-done
        // transiting target still wins.
        let eph = night_eph(&[12.0, 10.9]);
        let targets = vec![
            target_with_plan("transiting", 12.0, vec![spec("L", 10)]),
            target_with_plan("far and fresh", 10.9, vec![spec("L", 10)]),
        ];
        let p = met(&[("transiting", &[9])]);
        let rec = next_target(
            &eph,
            &site(),
            now(),
            &targets,
            20.0,
            DEFAULT_MAX_SUN_ALTITUDE_DEG,
            None,
            &p,
            None,
            None,
            &MoonInputs::default(),
            Duration::ZERO,
            None,
        );
        assert_eq!(rec.target.expect("expected a target").slug, "transiting");
    }

    /// `next_target` at the tests' night with the caller naming
    /// `current` — the band and tie-break tests' shape.
    fn decide_holding(
        eph: &MockEphemeris,
        targets: &[PlannerTarget],
        progress: &PlanProgress,
        current_filter: Option<&str>,
        current: Option<&str>,
    ) -> String {
        next_target(
            eph,
            &site(),
            now(),
            targets,
            20.0,
            DEFAULT_MAX_SUN_ALTITUDE_DEG,
            None,
            progress,
            current_filter,
            current.map(CurrentTarget::imaging),
            &MoonInputs::default(),
            Duration::ZERO,
            None,
        )
        .target
        .expect("expected a target")
        .slug
    }

    /// Panel `panel` of the 2-panel mosaic `m31`, at `ra_hours`.
    fn panel_of_m31(panel: u16, ra_hours: f64) -> PlannerTarget {
        PlannerTarget {
            mosaic: Some(super::super::mosaic_blocks::PanelOf {
                slug: "m31".into(),
                panel,
                panels: 2,
            }),
            ..target_with_plan(&format!("m31--p{panel}"), ra_hours, vec![spec("L", 2)])
        }
    }

    /// A `current_target` naming a mosaic's panel holds the mosaic: when
    /// its blocks give the call the next panel, that panel holds in the
    /// band against a target with less progress (rp.md § Mosaic Blocks).
    #[test]
    fn a_current_panel_holds_its_mosaic_when_the_next_panel_is_its_candidate() {
        let eph = night_eph(&[12.0, 11.7]);
        let targets = vec![
            panel_of_m31(2, 12.0),
            target_with_plan("fresh", 11.7, vec![spec("L", 2)]),
        ];
        let p = met(&[("m31--p2", &[1])]);
        assert_eq!(
            decide_holding(&eph, &targets, &p, None, Some("m31--p1")),
            "m31--p2"
        );
        // Without the hold, least progress takes the call.
        assert_eq!(decide_holding(&eph, &targets, &p, None, None), "fresh");
    }

    /// Another mosaic's panel, or a slug that only resembles one, holds
    /// nothing.
    #[test]
    fn a_panel_of_another_mosaic_holds_nothing() {
        let eph = night_eph(&[12.0, 11.7]);
        let targets = vec![
            panel_of_m31(2, 12.0),
            target_with_plan("fresh", 11.7, vec![spec("L", 2)]),
        ];
        let p = met(&[("m31--p2", &[1])]);
        for current in ["m33--p1", "m31", "m31-p1"] {
            assert_eq!(
                decide_holding(&eph, &targets, &p, None, Some(current)),
                "fresh",
                "{current}"
            );
        }
    }

    /// A change of panel is an acquisition: the new panel's window carries
    /// the acquisition margin even while the caller names its mosaic's
    /// other panel.
    #[test]
    fn a_change_of_panel_takes_the_acquisition_margin() {
        let panel = panel_of_m31(2, 12.0);
        // 20.5° up, sinking 0.1° a minute: above the floor of 20 after its
        // 1-minute frame, below it after 5 minutes' acquisition as well.
        let eph = MockEphemeris {
            alt_overrides: vec![((12.0, 0.0), 20.5)],
            alt_rates: vec![((12.0, 0.0), -0.1)],
            sun_alt: -30.0,
            lst_hours: 12.0,
            ..MockEphemeris::default()
        };
        let decide = |current: Option<&str>| {
            next_target(
                &eph,
                &site(),
                now(),
                std::slice::from_ref(&panel),
                20.0,
                DEFAULT_MAX_SUN_ALTITUDE_DEG,
                None,
                &PlanProgress::default(),
                None,
                current.map(CurrentTarget::imaging),
                &MoonInputs::default(),
                Duration::from_secs(300),
                None,
            )
            .target
            .map(|t| t.slug)
        };
        assert_eq!(decide(Some("m31--p2")), Some("m31--p2".to_string()));
        assert_eq!(decide(Some("m31--p1")), None);
    }

    /// A panel's recommendation carries its mosaic on the wire.
    #[test]
    fn a_recommended_panel_names_its_mosaic_on_the_wire() {
        let wire = serde_json::to_value(panel_of_m31(2, 12.0)).unwrap();
        assert_eq!(
            wire["mosaic"],
            serde_json::json!({"slug": "m31", "panel": 2, "panels": 2})
        );
        let single = serde_json::to_value(target_with_plan("m33", 1.0, Vec::new())).unwrap();
        assert_eq!(single.get("mosaic"), None, "{single}");
    }

    #[test]
    fn the_current_target_holds_against_less_progress_inside_the_tie_band() {
        // The tie of `least_progress_wins_inside_the_transit_tie_band`,
        // which hands "fresh" the recommendation: the caller imaging
        // "closer" keeps it.
        let eph = night_eph(&[12.0, 11.7]);
        let targets = vec![
            target_with_plan("closer", 12.0, vec![spec("L", 2)]),
            target_with_plan("fresh", 11.7, vec![spec("L", 2)]),
        ];
        let p = met(&[("closer", &[1])]);
        assert_eq!(
            decide_holding(&eph, &targets, &p, None, Some("closer")),
            "closer"
        );
    }

    #[test]
    fn the_current_target_holds_against_the_filter_in_the_wheel() {
        // Red is in the wheel, which hands "red next" a tie of equal
        // progress: the caller imaging "blue next" keeps it.
        let eph = night_eph(&[12.0, 11.7]);
        let targets = vec![
            target_with_plan("blue next", 12.0, vec![spec("Blue", 5)]),
            target_with_plan("red next", 11.7, vec![spec("Red", 5)]),
        ];
        let p = PlanProgress::default();
        assert_eq!(
            decide_holding(&eph, &targets, &p, Some("Red"), Some("blue next")),
            "blue next"
        );
    }

    #[test]
    fn a_current_target_outside_the_tie_band_yields_to_the_closer_transit() {
        // "far" is 0.6 h of hour angle from the transiting target, past
        // the 0.5 h band: transit preference wins over the hold.
        let eph = night_eph(&[12.0, 11.4]);
        let targets = vec![
            target_with_plan("transiting", 12.0, vec![spec("L", 10)]),
            target_with_plan("far", 11.4, vec![spec("L", 10)]),
        ];
        let p = PlanProgress::default();
        assert_eq!(
            decide_holding(&eph, &targets, &p, None, Some("far")),
            "transiting"
        );
    }

    #[test]
    fn a_current_target_that_met_its_goal_is_not_held() {
        let eph = night_eph(&[12.0, 11.7]);
        let targets = vec![
            target_with_plan("done", 12.0, vec![spec("L", 2)]),
            target_with_plan("other", 11.7, vec![spec("L", 2)]),
        ];
        let p = met(&[("done", &[2])]);
        assert_eq!(
            decide_holding(&eph, &targets, &p, None, Some("done")),
            "other"
        );
    }

    #[test]
    fn a_current_target_below_its_floor_is_not_held() {
        // "sinking" stands at 10°, under the 20° floor.
        let eph = MockEphemeris {
            alt_overrides: vec![((12.0, 0.0), 10.0), ((11.7, 0.0), 50.0)],
            ..night_eph(&[])
        };
        let targets = vec![
            target_with_plan("sinking", 12.0, vec![spec("L", 2)]),
            target_with_plan("up", 11.7, vec![spec("L", 2)]),
        ];
        let p = PlanProgress::default();
        assert_eq!(
            decide_holding(&eph, &targets, &p, None, Some("sinking")),
            "up"
        );
    }

    #[test]
    fn a_current_target_that_names_no_target_holds_nothing() {
        // A slug no survivor carries — a target paused or deleted while
        // it was imaged — leaves the tie to bullet 3.
        let eph = night_eph(&[12.0, 11.7]);
        let targets = vec![
            target_with_plan("closer", 12.0, vec![spec("L", 2)]),
            target_with_plan("fresh", 11.7, vec![spec("L", 2)]),
        ];
        let p = met(&[("closer", &[1])]);
        assert_eq!(
            decide_holding(&eph, &targets, &p, None, Some("paused")),
            "fresh"
        );
    }

    /// Image two untouched targets, "first" at RA 12 h and "second" at
    /// `second_ra`, one 8-minute frame per pass from LST 11.8 h, the
    /// caller naming the target of its last frame as `deep_sky` does
    /// after every frame. Each pass's pick, with first's hour angle.
    fn image_frame_by_frame(second_ra: f64, passes: u32) -> Vec<(f64, String)> {
        let targets = vec![
            target_with_plan("first", 12.0, vec![spec("L", 400)]),
            target_with_plan("second", second_ra, vec![spec("L", 400)]),
        ];
        let frame_hours = 8.0 / 60.0;
        let (mut first_frames, mut second_frames) = (0_u32, 0_u32);
        let mut current: Option<String> = None;
        let mut picks = Vec::new();
        for pass in 0..passes {
            let lst = f64::from(pass).mul_add(frame_hours, 11.8);
            let eph = MockEphemeris {
                lst_hours: lst,
                ..night_eph(&[12.0, second_ra])
            };
            let p = met(&[("first", &[first_frames]), ("second", &[second_frames])]);
            let name = decide_holding(&eph, &targets, &p, None, current.as_deref());
            if name == "first" {
                first_frames += 1;
            } else {
                second_frames += 1;
            }
            picks.push((lst - 12.0, name.clone()));
            current = Some(name);
        }
        picks
    }

    #[test]
    fn tied_targets_with_equal_progress_do_not_alternate_frame_by_frame() {
        // 0.31 h of RA apart, the two stay in one another's band all
        // night. "first" leads on |HA| at the first pass and holds for
        // all 30 frames. Without the hold, the least-progress tie-break
        // hands the lead to whichever has fewer frames, and the two
        // alternate after every frame.
        let picks = image_frame_by_frame(12.31, 30);
        assert!(
            picks.iter().all(|(_, name)| name == "first"),
            "the first pass's target must hold every pass: {picks:?}"
        );
    }

    #[test]
    fn the_current_target_holds_until_it_leaves_the_tie_band() {
        // An hour of RA apart: "first" holds until its |HA| exceeds
        // "second"'s by more than the band, past first's HA 0.75 h, and
        // "second" holds from then on — one change in 40 frames.
        let picks = image_frame_by_frame(13.0, 40);
        for (first_ha, name) in &picks {
            let expected = if *first_ha <= 0.75 { "first" } else { "second" };
            assert_eq!(
                name, expected,
                "at first's HA {first_ha:.3} h the pick must be {expected}: {picks:?}"
            );
        }
    }

    #[test]
    fn per_target_min_altitude_overrides_default() {
        let eph = MockEphemeris {
            alt_overrides: vec![((1.0, 0.0), 25.0)],
            sun_alt: -20.0,
            sun_alt_rate_deg_per_min: 0.0,
            lst_hours: 1.0,
            alt_rates: Vec::new(),
        };
        let targets = vec![PlannerTarget {
            slug: "T1".into(),
            display_name: "T1".into(),
            coord: rp_targets::IcrsCoord::try_new(1.0, 0.0).unwrap(),
            min_altitude_degrees: Some(20.0),
            position_angle_degrees: None,
            avoid_moon: None,
            exposures: Vec::new(),
            mosaic: None,
        }];
        // default 30 would eliminate; per-target 20 keeps it.
        let rec = next_target(
            &eph,
            &site(),
            now(),
            &targets,
            30.0,
            DEFAULT_MAX_SUN_ALTITUDE_DEG,
            None,
            &PlanProgress::default(),
            None,
            None,
            &MoonInputs::default(),
            Duration::ZERO,
            None,
        );
        assert!(
            rec.target.is_some(),
            "per-target floor must override default"
        );
    }

    #[test]
    fn signed_hour_angle_wraps_correctly() {
        assert!((signed_hour_angle(0.0, 23.5) - 0.5).abs() < 1e-9);
        assert!((signed_hour_angle(23.5, 0.0) - (-0.5)).abs() < 1e-9);
        assert!((signed_hour_angle(12.0, 0.0) - 12.0).abs() < 1e-9);
    }

    fn store_target(
        slug: &str,
        scheduling: Option<rp_targets::SchedulingConstraints>,
        goals: Vec<rp_targets::AcquisitionGoal>,
    ) -> rp_targets::Target {
        rp_targets::Target {
            slug: rp_targets::TargetSlug::new(slug).unwrap(),
            display_name: slug.to_string(),
            coord: rp_targets::IcrsCoord::try_new(1.0, 2.0).unwrap(),
            catalog_ref: None,
            object_type: None,
            magnitude: None,
            size_arcmin: None,
            position_angle_degrees: None,
            active: true,
            goals,
            scheduling,
            grading: None,
            notes: None,
            created_at: "2026-01-01T00:00:00.000Z".to_string(),
            updated_at: "2026-01-01T00:00:00.000Z".to_string(),
            created_by: "operator".to_string(),
            updated_by: "operator".to_string(),
            mosaic: None,
        }
    }

    #[test]
    fn from_store_target_uses_slug_as_identity() {
        let mut t = store_target("ngc7000", None, Vec::new());
        t.display_name = "NGC 7000 (North America)".to_string();
        let planner_target = PlannerTarget::from(&t);
        assert_eq!(planner_target.slug, "ngc7000");
        assert_eq!(planner_target.display_name, "NGC 7000 (North America)");
        assert_eq!(planner_target.coord.ra_hours(), 1.0);
        assert_eq!(planner_target.coord.dec_degrees(), 2.0);
        assert_eq!(planner_target.min_altitude_degrees, None);
    }

    #[test]
    fn from_store_target_reads_the_scheduling_override() {
        let t = store_target(
            "ngc7000",
            Some(rp_targets::SchedulingConstraints {
                min_altitude_degrees: Some(35.0),
                ..Default::default()
            }),
            Vec::new(),
        );
        assert_eq!(PlannerTarget::from(&t).min_altitude_degrees, Some(35.0));
    }

    #[test]
    fn from_store_target_converts_goals_to_finite_exposure_specs() {
        let goal = rp_targets::AcquisitionGoal {
            filter: "L".to_string(),
            binning: rp_targets::Binning { x: 1, y: 1 },
            quota: GoalQuota::Frames {
                exposure_duration: std::time::Duration::from_mins(5),
                desired_count: 20,
            },
            readout_mode: None,
            gain: None,
            offset: None,
        };
        let t = store_target("ngc7000", None, vec![goal]);
        let planner_target = PlannerTarget::from(&t);
        assert_eq!(
            planner_target.exposures,
            vec![ExposureSpec {
                filter: Some("L".to_string()),
                duration_secs: 300.0,
                binning: rp_targets::Binning { x: 1, y: 1 },
                readout_mode: None,
                gain: None,
                offset: None,
                ask: Some(Ask::Frames(20)),
                sky: None,
                sub: None,
            }]
        );
    }

    #[test]
    fn from_store_target_takes_a_time_goals_fallback_sub_and_asks_its_integration() {
        let goal = rp_targets::AcquisitionGoal {
            filter: "L".to_string(),
            binning: rp_targets::Binning { x: 1, y: 1 },
            quota: GoalQuota::Integration {
                integration: std::time::Duration::from_hours(6),
                fallback_sub: std::time::Duration::from_mins(2),
            },
            readout_mode: None,
            gain: None,
            offset: None,
        };
        let t = store_target("ngc7000", None, vec![goal]);
        let entry = PlannerTarget::from(&t).exposures.remove(0);
        assert_eq!(entry.duration_secs, 120.0);
        assert_eq!(
            entry.ask,
            Some(Ask::Integration(std::time::Duration::from_hours(6)))
        );
    }

    #[test]
    fn from_store_target_reports_a_fractional_exposure_as_the_nearest_f64() {
        // `Duration::as_secs_f64` reads these as 4.5600000000000005 and
        // 1.3599999999999999.
        for (humantime, secs) in [("4.56s", 4.56), ("1.36s", 1.36), ("300s", 300.0)] {
            let goal = rp_targets::AcquisitionGoal {
                filter: "L".to_string(),
                binning: rp_targets::Binning { x: 1, y: 1 },
                quota: GoalQuota::Frames {
                    exposure_duration: humantime::parse_duration(humantime).unwrap(),
                    desired_count: 1,
                },
                readout_mode: None,
                gain: None,
                offset: None,
            };
            let t = store_target("ngc7000", None, vec![goal]);
            let duration_secs = PlannerTarget::from(&t).exposures[0].duration_secs;
            assert_eq!(duration_secs, secs, "{humantime}");
        }
    }

    // --- get_next_target wire shape ------------------------------------
    // The derived `Serialize` of a `NextTargetRecommendation` *is* the
    // tool result, so these pin its contract: a nested `coord` object,
    // a nested `exposure` object, and the decision-only `exposures` /
    // `ask` fields kept off the wire.

    #[test]
    fn serialized_no_targets_branch_nulls_target_and_exposure() {
        let rec = NextTargetRecommendation {
            target: None,
            reason: NextTargetReason::NoTargetsConfigured,
            exposure: None,
            sub: None,
            position_angle_degrees: None,
        };
        let v = serde_json::to_value(&rec).unwrap();
        assert_eq!(v["reason"], "no_targets_configured");
        assert!(v["target"].is_null());
        assert!(v["exposure"].is_null());
    }

    #[test]
    fn serialized_recommendation_nests_coord_and_hides_the_plan() {
        let rec = NextTargetRecommendation {
            target: Some(PlannerTarget {
                slug: "m31".into(),
                display_name: "Andromeda (M31)".into(),
                coord: rp_targets::IcrsCoord::try_new(0.7, 41.0).unwrap(),
                min_altitude_degrees: Some(25.0),
                position_angle_degrees: None,
                avoid_moon: None,
                exposures: vec![ExposureSpec {
                    filter: Some("Luminance".to_string()),
                    duration_secs: 300.0,
                    binning: rp_targets::Binning { x: 1, y: 1 },
                    readout_mode: None,
                    gain: None,
                    offset: None,
                    ask: Some(Ask::Frames(1)),
                    sky: None,
                    sub: None,
                }],
                mosaic: None,
            }),
            reason: NextTargetReason::BestTransitingCandidate,
            exposure: Some(ExposureSpec {
                filter: Some("Red".to_string()),
                duration_secs: 120.0,
                binning: rp_targets::Binning { x: 1, y: 1 },
                readout_mode: None,
                gain: None,
                offset: None,
                ask: Some(Ask::Frames(2)),
                sky: None,
                sub: None,
            }),
            sub: None,
            position_angle_degrees: Some(25.0),
        };
        let v = serde_json::to_value(&rec).unwrap();
        assert_eq!(v["reason"], "best_transiting_candidate");
        assert_eq!(v["target"]["slug"], "m31");
        assert_eq!(v["target"]["display_name"], "Andromeda (M31)");
        assert!(v["target"].get("name").is_none(), "{v}");
        // The coordinate nests as an object, not flat ra/dec keys.
        assert_eq!(v["target"]["coord"]["ra_hours"], 0.7);
        assert_eq!(v["target"]["coord"]["dec_degrees"], 41.0);
        assert_eq!(v["target"]["min_altitude_degrees"], 25.0);
        // The full plan stays off the wire (the target carries identity
        // + coordinate only).
        assert!(
            v["target"].get("exposures").is_none(),
            "the wire target must not leak the plan: {v}"
        );
        // The effective angle is a top-level recommendation field; the
        // target's raw layer-one value stays off the wire.
        assert_eq!(v["position_angle_degrees"], 25.0);
        assert!(
            v["target"].get("position_angle_degrees").is_none(),
            "the wire target must not leak the raw angle: {v}"
        );
        // The selected exposure nests; the goal's `ask` is not surfaced.
        assert_eq!(v["exposure"]["filter"], "Red");
        assert_eq!(v["exposure"]["duration_secs"], 120.0);
        assert_eq!(v["exposure"]["binning"], "1x1");
        for unset in ["readout_mode", "gain", "offset"] {
            assert!(
                v["exposure"].get(unset).is_none(),
                "a setting the goal leaves unset is omitted: {v}"
            );
        }
        assert!(
            v["exposure"].get("ask").is_none(),
            "the goal's ask is a decision input, not wire: {v}"
        );
    }

    #[test]
    fn serialized_exposure_carries_the_goal_s_binning_and_camera_settings() {
        let goal = rp_targets::AcquisitionGoal {
            filter: "Ha".to_string(),
            binning: rp_targets::Binning { x: 2, y: 2 },
            quota: GoalQuota::Frames {
                exposure_duration: std::time::Duration::from_mins(5),
                desired_count: 5,
            },
            readout_mode: Some("High Gain Mode 16BIT".to_string()),
            gain: Some(30),
            offset: Some(10),
        };
        let t = store_target("m31", None, vec![goal]);
        let entry = PlannerTarget::from(&t).exposures.remove(0);
        let v = serde_json::to_value(&entry).unwrap();
        assert_eq!(
            v,
            serde_json::json!({
                "filter": "Ha",
                "duration_secs": 300.0,
                "binning": "2x2",
                "readout_mode": "High Gain Mode 16BIT",
                "gain": 30,
                "offset": 10
            })
        );
    }

    #[test]
    fn serialized_unfiltered_exposure_leaves_filter_null() {
        let entry = ExposureSpec {
            filter: None,
            duration_secs: 60.0,
            binning: rp_targets::Binning { x: 1, y: 1 },
            readout_mode: None,
            gain: None,
            offset: None,
            ask: None,
            sky: None,
            sub: None,
        };
        let rec = NextTargetRecommendation {
            target: Some(PlannerTarget {
                slug: "OSC Field".into(),
                display_name: "OSC Field".into(),
                coord: rp_targets::IcrsCoord::try_new(0.7, 41.0).unwrap(),
                min_altitude_degrees: None,
                position_angle_degrees: None,
                avoid_moon: None,
                exposures: vec![entry.clone()],
                mosaic: None,
            }),
            reason: NextTargetReason::BestTransitingCandidate,
            exposure: Some(entry),
            sub: None,
            position_angle_degrees: Some(0.0),
        };
        let v = serde_json::to_value(&rec).unwrap();
        assert!(v["exposure"]["filter"].is_null());
        assert_eq!(v["exposure"]["duration_secs"], 60.0);
    }

    // --- the meridian hold (rp.md bullet 5) ---

    mod meridian_hold {
        use super::*;

        /// `planner.meridian_hold`'s defaults: 30 minutes ahead of a
        /// transit to 5 minutes past it.
        const HOLD: MeridianHold = MeridianHold {
            before: Duration::from_mins(30),
            after: Duration::from_mins(5),
        };

        /// The pick at LST 12 h, on a mount with `hold`, of a caller
        /// imaging `current`.
        fn decide(
            eph: &MockEphemeris,
            targets: &[PlannerTarget],
            progress: &PlanProgress,
            current: Option<&str>,
            hold: Option<MeridianHold>,
        ) -> String {
            next_target(
                eph,
                &site(),
                now(),
                targets,
                20.0,
                DEFAULT_MAX_SUN_ALTITUDE_DEG,
                None,
                progress,
                None,
                current.map(CurrentTarget::imaging),
                &MoonInputs::default(),
                Duration::ZERO,
                hold.map(MeridianInputs::from),
            )
            .target
            .expect("expected a target")
            .slug
        }

        /// "old", 1.8 h west of the meridian, and "new" at `new_ra`: "old"
        /// stands more than the tie band beyond any "new" within 1.2 h of
        /// the meridian, so without the hold it yields to it.
        fn old_and_new(new_ra: f64) -> (MockEphemeris, Vec<PlannerTarget>) {
            (
                night_eph(&[10.2, new_ra]),
                vec![
                    target_with_plan("old", 10.2, vec![spec("L", 10)]),
                    target_with_plan("new", new_ra, vec![spec("L", 10)]),
                ],
            )
        }

        /// The answer at LST 12 h on a mount with [`HOLD`] and a caller
        /// whose acquisition takes 5 minutes. `current_panel` is the panel
        /// it is imaging when its mosaic's blocks give the call another.
        fn answer(
            targets: &[PlannerTarget],
            progress: &PlanProgress,
            current: Option<CurrentTarget<'_>>,
            current_panel: Option<&PlannerTarget>,
        ) -> NextTargetRecommendation {
            let ras: Vec<f64> = targets
                .iter()
                .chain(current_panel)
                .map(|t| t.coord.ra_hours())
                .collect();
            next_target(
                &night_eph(&ras),
                &site(),
                now(),
                targets,
                20.0,
                DEFAULT_MAX_SUN_ALTITUDE_DEG,
                None,
                progress,
                None,
                current,
                &MoonInputs::default(),
                Duration::from_mins(5),
                Some(MeridianInputs {
                    hold: HOLD,
                    current_panel,
                }),
            )
        }

        /// The target or the reason of [`answer`].
        fn says(rec: &NextTargetRecommendation) -> Result<&str, NextTargetReason> {
            rec.target
                .as_ref()
                .map(|t| t.slug.as_str())
                .ok_or(rec.reason)
        }

        fn again(slug: &str) -> CurrentTarget<'_> {
            CurrentTarget {
                slug,
                reacquire: true,
            }
        }

        fn at(slug: &str, ra: f64) -> PlannerTarget {
            target_with_plan(slug, ra, vec![spec("L", 10)])
        }

        #[test]
        fn an_acquisition_crosses_from_its_length_ahead_of_the_meridian_to_the_holds_end() {
            let five = Duration::from_mins(5);
            let edge = 5.0 / 60.0 * HOUR_ANGLE_HOURS_PER_HOUR;
            assert!(HOLD.crossed_by_an_acquisition(-edge, five));
            assert!(!HOLD.crossed_by_an_acquisition(-edge - 1e-9, five));
            assert!(HOLD.crossed_by_an_acquisition(edge - 1e-9, five));
            assert!(!HOLD.crossed_by_an_acquisition(edge, five));
        }

        #[test]
        fn an_acquisition_crosses_a_late_flip_point_and_not_the_meridian() {
            // A mount that flips an hour past the meridian: `after` is that
            // delay and the 5-minute margin.
            let late = MeridianHold {
                after: Duration::from_mins(65),
                ..HOLD
            };
            let five = Duration::from_mins(5);
            for (ha, crosses) in [(0.0, false), (0.9, false), (0.95, true), (1.08, true)] {
                assert_eq!(late.crossed_by_an_acquisition(ha, five), crosses, "{ha} h");
            }
            assert!(!late.crossed_by_an_acquisition(1.1, five));
        }

        #[test]
        fn an_acquisition_crosses_nothing_outside_the_hold() {
            let five = Duration::from_mins(5);
            let off = MeridianHold {
                before: Duration::ZERO,
                after: Duration::ZERO,
            };
            assert!(!off.crossed_by_an_acquisition(0.0, five));
            assert!(!off.crossed_by_an_acquisition(-0.01, five));
            let short = MeridianHold {
                before: Duration::from_mins(2),
                ..HOLD
            };
            assert!(!short.crossed_by_an_acquisition(-0.05, five));
            assert!(short.crossed_by_an_acquisition(-0.03, five));
        }

        #[test]
        fn a_first_target_about_to_cross_is_not_acquired() {
            // 3 minutes ahead of its transit, then 3 minutes past it.
            for ra in [12.05, 11.95] {
                let rec = answer(&[at("new", ra)], &PlanProgress::default(), None, None);
                assert_eq!(says(&rec), Err(NextTargetReason::MeridianCrossing), "{ra}");
            }
        }

        #[test]
        fn a_first_target_that_is_acquired_before_it_crosses_does_not_wait() {
            // 12 minutes ahead of its transit: flipped later, but centred
            // on the side it is acquired on.
            let rec = answer(&[at("new", 12.2)], &PlanProgress::default(), None, None);
            assert_eq!(says(&rec), Ok("new"));
        }

        #[test]
        fn a_clear_target_is_acquired_in_place_of_one_about_to_cross() {
            let targets = [at("new", 12.05), at("far", 9.0)];
            let rec = answer(&targets, &PlanProgress::default(), None, None);
            assert_eq!(says(&rec), Ok("far"));
        }

        #[test]
        fn a_target_about_to_cross_waits_when_the_current_one_met_its_goal() {
            let targets = [at("old", 10.2), at("new", 12.05)];
            let met = met(&[("old", &[10])]);
            let rec = answer(&targets, &met, Some(CurrentTarget::imaging("old")), None);
            assert_eq!(says(&rec), Err(NextTargetReason::MeridianCrossing));
        }

        #[test]
        fn the_current_target_images_on_through_the_meridian() {
            let current = Some(CurrentTarget::imaging("old"));
            let rec = answer(&[at("old", 12.05)], &PlanProgress::default(), current, None);
            assert_eq!(says(&rec), Ok("old"));
        }

        #[test]
        fn a_current_target_is_not_acquired_again_while_it_crosses() {
            let p = PlanProgress::default();
            let rec = answer(&[at("old", 12.05)], &p, Some(again("old")), None);
            assert_eq!(says(&rec), Err(NextTargetReason::MeridianCrossing));
            // Another target clear of the meridian takes the call.
            let targets = [at("old", 12.05), at("far", 9.0)];
            let rec = answer(&targets, &p, Some(again("old")), None);
            assert_eq!(says(&rec), Ok("far"));
        }

        #[test]
        fn a_current_target_acquired_again_clear_of_the_meridian_keeps_others_waiting() {
            let targets = [at("old", 10.2), at("new", 12.2)];
            let rec = answer(&targets, &PlanProgress::default(), Some(again("old")), None);
            assert_eq!(says(&rec), Ok("old"));
        }

        /// The panel the blocks give the call, at `next_ra`, for a caller
        /// imaging panel 1 at `current_ra`.
        fn change_of_panel(
            next_ra: f64,
            current_ra: f64,
            progress: &PlanProgress,
            current: CurrentTarget<'_>,
        ) -> NextTargetRecommendation {
            let current_panel = panel_of_m31(1, current_ra);
            answer(
                &[panel_of_m31(2, next_ra)],
                progress,
                Some(current),
                Some(&current_panel),
            )
        }

        #[test]
        fn the_current_panel_goes_on_while_the_next_one_waits() {
            let p = PlanProgress::default();
            let current = CurrentTarget::imaging("m31--p1");
            // 12 minutes and 3 minutes ahead of its transit, and 3 past it.
            for next_ra in [12.2, 12.05, 11.95] {
                let rec = change_of_panel(next_ra, 11.8, &p, current);
                assert_eq!(says(&rec), Ok("m31--p1"), "{next_ra}");
            }
        }

        #[test]
        fn the_next_panel_takes_over_once_it_is_outside_the_hold() {
            let p = PlanProgress::default();
            let current = CurrentTarget::imaging("m31--p1");
            // 12 minutes past its transit, and 36 minutes ahead of it.
            for next_ra in [11.8, 12.6] {
                let rec = change_of_panel(next_ra, 11.7, &p, current);
                assert_eq!(says(&rec), Ok("m31--p2"), "{next_ra}");
            }
        }

        #[test]
        fn a_panel_that_met_its_goals_keeps_no_panel_waiting_but_one_that_crosses() {
            let done = met(&[("m31--p1", &[2])]);
            let current = CurrentTarget::imaging("m31--p1");
            let rec = change_of_panel(12.2, 11.8, &done, current);
            assert_eq!(says(&rec), Ok("m31--p2"));
            let rec = change_of_panel(12.05, 11.8, &done, current);
            assert_eq!(says(&rec), Err(NextTargetReason::MeridianCrossing));
        }

        #[test]
        fn neither_panel_is_acquired_while_both_cross() {
            let p = PlanProgress::default();
            let rec = change_of_panel(12.05, 12.0, &p, again("m31--p1"));
            assert_eq!(says(&rec), Err(NextTargetReason::MeridianCrossing));
        }

        #[test]
        fn a_target_about_to_cross_the_meridian_waits_while_the_current_target_survives() {
            // "new" is 12 minutes ahead of its transit.
            let (eph, targets) = old_and_new(12.2);
            let p = PlanProgress::default();
            assert_eq!(decide(&eph, &targets, &p, Some("old"), Some(HOLD)), "old");
        }

        #[test]
        fn on_a_mount_without_a_hold_nothing_waits() {
            let (eph, targets) = old_and_new(12.2);
            let p = PlanProgress::default();
            assert_eq!(decide(&eph, &targets, &p, Some("old"), None), "new");
        }

        #[test]
        fn a_target_clear_of_the_meridian_takes_over() {
            // 12 minutes past its transit, with 5 minutes to clear.
            let (eph, targets) = old_and_new(11.8);
            let p = PlanProgress::default();
            assert_eq!(decide(&eph, &targets, &p, Some("old"), Some(HOLD)), "new");
        }

        #[test]
        fn a_target_just_past_its_transit_still_waits() {
            // 3 minutes past its transit.
            let (eph, targets) = old_and_new(11.95);
            let p = PlanProgress::default();
            assert_eq!(decide(&eph, &targets, &p, Some("old"), Some(HOLD)), "old");
        }

        #[test]
        fn a_target_further_ahead_of_its_transit_than_the_hold_takes_over() {
            // 36 minutes ahead of its transit.
            let (eph, targets) = old_and_new(12.6);
            let p = PlanProgress::default();
            assert_eq!(decide(&eph, &targets, &p, Some("old"), Some(HOLD)), "new");
        }

        #[test]
        fn a_longer_before_reaches_a_target_further_ahead() {
            let (eph, targets) = old_and_new(12.6);
            let p = PlanProgress::default();
            let hold = MeridianHold {
                before: Duration::from_hours(1),
                ..HOLD
            };
            assert_eq!(decide(&eph, &targets, &p, Some("old"), Some(hold)), "old");
        }

        #[test]
        fn a_hold_of_zero_keeps_nothing_waiting() {
            // "new" is on the meridian, where any other hold covers it.
            let (eph, targets) = old_and_new(12.0);
            let p = PlanProgress::default();
            let off = MeridianHold {
                before: Duration::ZERO,
                after: Duration::ZERO,
            };
            assert_eq!(decide(&eph, &targets, &p, Some("old"), Some(off)), "new");
            assert_eq!(decide(&eph, &targets, &p, Some("old"), Some(HOLD)), "old");
        }

        #[test]
        fn the_hold_covers_from_before_inclusive_to_after_exclusive_in_clock_time() {
            // 30 minutes of clock time are 0.501 37 h of hour angle, and 5
            // minutes 0.083 56 h.
            let before = 0.5 * HOUR_ANGLE_HOURS_PER_HOUR;
            let after = 5.0 / 60.0 * HOUR_ANGLE_HOURS_PER_HOUR;
            assert!(HOLD.covers(-before));
            assert!(!HOLD.covers(-before - 1e-9));
            assert!(HOLD.covers(-0.501));
            assert!(!HOLD.covers(-0.502));
            assert!(HOLD.covers(0.0));
            assert!(HOLD.covers(after - 1e-9));
            assert!(!HOLD.covers(after));
        }

        #[test]
        fn a_caller_that_names_no_current_target_is_given_the_target_about_to_cross() {
            let (eph, targets) = old_and_new(12.2);
            let p = PlanProgress::default();
            assert_eq!(decide(&eph, &targets, &p, None, Some(HOLD)), "new");
        }

        #[test]
        fn a_current_target_that_met_its_goal_keeps_nothing_waiting() {
            let (eph, targets) = old_and_new(12.2);
            let p = met(&[("old", &[10])]);
            assert_eq!(decide(&eph, &targets, &p, Some("old"), Some(HOLD)), "new");
        }

        #[test]
        fn a_current_target_that_names_no_survivor_keeps_nothing_waiting() {
            let (eph, targets) = old_and_new(12.2);
            let p = PlanProgress::default();
            assert_eq!(
                decide(&eph, &targets, &p, Some("paused"), Some(HOLD)),
                "new"
            );
        }

        #[test]
        fn the_current_target_holds_however_far_it_stands_from_the_meridian() {
            // "old" is 6 h west of the meridian, and above its floor.
            let eph = night_eph(&[6.0, 12.2]);
            let targets = vec![
                target_with_plan("old", 6.0, vec![spec("L", 10)]),
                target_with_plan("new", 12.2, vec![spec("L", 10)]),
            ];
            let p = PlanProgress::default();
            assert_eq!(decide(&eph, &targets, &p, Some("old"), Some(HOLD)), "old");
        }

        #[test]
        fn a_target_clear_of_the_meridian_takes_over_while_another_waits() {
            // "new" is 12 minutes ahead of its transit and "clear" 9
            // minutes past its own: 21 minutes of hour angle apart.
            let eph = night_eph(&[10.2, 12.2, 11.85]);
            let targets = vec![
                target_with_plan("old", 10.2, vec![spec("L", 10)]),
                target_with_plan("new", 12.2, vec![spec("L", 10)]),
                target_with_plan("clear", 11.85, vec![spec("L", 10)]),
            ];
            let p = PlanProgress::default();
            assert_eq!(decide(&eph, &targets, &p, Some("old"), Some(HOLD)), "clear");
        }

        /// "clear", 24 minutes past its transit, is in the band now and 36
        /// minutes of hour angle from "new", so it would leave the band,
        /// and the call, once "new" has crossed: "old" holds.
        #[test]
        fn a_clear_target_that_would_not_hold_once_the_waiting_one_crosses_does_not_take_over() {
            let eph = night_eph(&[10.2, 12.2, 11.6]);
            let targets = vec![
                target_with_plan("old", 10.2, vec![spec("L", 10)]),
                target_with_plan("new", 12.2, vec![spec("L", 10)]),
                target_with_plan("clear", 11.6, vec![spec("L", 10)]),
            ];
            let p = PlanProgress::default();
            assert_eq!(decide(&eph, &targets, &p, Some("old"), Some(HOLD)), "old");
        }

        #[test]
        fn the_tie_band_is_measured_from_every_survivor_waiting_or_not() {
            // "new" is a minute ahead of its transit, "clear" 24 minutes
            // past its own and "old" 42 minutes past: within half an hour
            // of "clear", beyond the band "new" sets. "old" leaves that
            // band whether or not "new" waits, and yields to "clear".
            let eph = night_eph(&[11.3, 12.02, 11.6]);
            let targets = vec![
                target_with_plan("old", 11.3, vec![spec("L", 10)]),
                target_with_plan("new", 12.02, vec![spec("L", 10)]),
                target_with_plan("clear", 11.6, vec![spec("L", 10)]),
            ];
            let p = PlanProgress::default();
            assert_eq!(decide(&eph, &targets, &p, Some("old"), Some(HOLD)), "clear");
            assert_eq!(decide(&eph, &targets, &p, Some("old"), None), "new");
        }

        /// "new" waits 3 minutes ahead of its transit and "east" is 51
        /// minutes ahead of its own, outside the band "new" sets: "old"
        /// holds, where measuring the band without "new" would hand over
        /// to "east" and flip it.
        #[test]
        fn a_target_east_of_the_meridian_does_not_take_a_waiting_targets_place() {
            let eph = night_eph(&[10.65, 12.05, 12.85]);
            let targets = vec![
                target_with_plan("old", 10.65, vec![spec("L", 10)]),
                target_with_plan("new", 12.05, vec![spec("L", 10)]),
                target_with_plan("east", 12.85, vec![spec("L", 10)]),
            ];
            let p = PlanProgress::default();
            assert_eq!(decide(&eph, &targets, &p, Some("old"), Some(HOLD)), "old");
            assert_eq!(decide(&eph, &targets, &p, Some("old"), None), "new");
        }

        /// "new" waits 4 minutes past its transit and "east", 32 minutes
        /// ahead of its own, is in its band and outside the hold. "east"
        /// takes over when bullets 2–4 choose it, and not because "new"
        /// waits.
        #[test]
        fn a_target_east_of_the_meridian_takes_over_only_when_bullets_2_to_4_choose_it() {
            let eph = night_eph(&[10.9, 11.94, 12.54]);
            let targets = vec![
                target_with_plan("old", 10.9, vec![spec("L", 10)]),
                target_with_plan("new", 11.94, vec![spec("L", 10)]),
                target_with_plan("east", 12.54, vec![spec("L", 10)]),
            ];
            let untouched = PlanProgress::default();
            assert_eq!(
                decide(&eph, &targets, &untouched, Some("old"), Some(HOLD)),
                "old"
            );
            // With less progress than "new", "east" is bullet 3's choice.
            let new_ahead = met(&[("new", &[5])]);
            assert_eq!(
                decide(&eph, &targets, &new_ahead, Some("old"), Some(HOLD)),
                "east"
            );
        }

        /// "east", 21 minutes ahead of its transit, wins bullet 3 and
        /// waits; "new", 6 minutes past its own and 27 minutes of hour
        /// angle from "east", takes the call.
        #[test]
        fn a_waiting_target_that_wins_the_tie_leaves_the_call_to_one_that_is_clear() {
            let eph = night_eph(&[10.5, 11.9, 12.35]);
            let targets = vec![
                target_with_plan("old", 10.5, vec![spec("L", 10)]),
                target_with_plan("new", 11.9, vec![spec("L", 10)]),
                target_with_plan("east", 12.35, vec![spec("L", 10)]),
            ];
            let p = met(&[("new", &[5])]);
            assert_eq!(decide(&eph, &targets, &p, Some("old"), Some(HOLD)), "new");
            assert_eq!(decide(&eph, &targets, &p, Some("old"), None), "east");
        }

        /// With no panel of its mosaic that can go on, the panel the blocks
        /// give a caller imaging another one does not wait for its flip.
        #[test]
        fn a_panel_of_the_current_mosaic_does_not_wait_with_no_panel_to_go_on_with() {
            let eph = night_eph(&[12.2, 10.2]);
            let targets = vec![
                panel_of_m31(2, 12.2),
                target_with_plan("other", 10.2, vec![spec("L", 2)]),
            ];
            let p = PlanProgress::default();
            assert_eq!(
                decide(&eph, &targets, &p, Some("m31--p1"), Some(HOLD)),
                "m31--p2"
            );
        }

        /// A panel about to cross waits as any target does while the
        /// caller images something else.
        #[test]
        fn a_panel_of_another_mosaic_waits() {
            let eph = night_eph(&[12.2, 10.2]);
            let targets = vec![
                panel_of_m31(2, 12.2),
                target_with_plan("old", 10.2, vec![spec("L", 2)]),
            ];
            let p = PlanProgress::default();
            assert_eq!(decide(&eph, &targets, &p, Some("old"), Some(HOLD)), "old");
        }
    }

    // --- the window (rp.md bullet 1's last cut) ---

    mod window {
        use super::*;
        use crate::planner::moon::FallbackExposure;

        /// "Setting" transits at the mocks' LST (RA 12 h) and stands at
        /// 21°, sinking 0.2° a minute: it crosses the 20° floor 5 minutes
        /// after `now()`. "Steady" stands at 50° three hours of hour
        /// angle away, outside the transit tie band, so it is
        /// recommended only when "Setting" does not survive.
        fn sky() -> MockEphemeris {
            MockEphemeris {
                alt_overrides: vec![((12.0, 0.0), 21.0), ((15.0, 0.0), 50.0)],
                sun_alt: -25.0,
                sun_alt_rate_deg_per_min: 0.0,
                lst_hours: 12.0,
                alt_rates: vec![((12.0, 0.0), -0.2)],
            }
        }

        fn exposure(duration_secs: f64) -> ExposureSpec {
            ExposureSpec {
                duration_secs,
                ..spec("L", 10)
            }
        }

        fn setting(duration_secs: f64) -> PlannerTarget {
            target_with_plan("Setting", 12.0, vec![exposure(duration_secs)])
        }

        fn steady() -> PlannerTarget {
            target_with_plan("Steady", 15.0, vec![exposure(60.0)])
        }

        fn decide(
            eph: &MockEphemeris,
            targets: &[PlannerTarget],
            current: Option<&str>,
            moon: &MoonInputs<'_>,
            margin: Duration,
        ) -> NextTargetRecommendation {
            decide_with_wheel(eph, targets, current, None, moon, margin)
        }

        fn decide_with_wheel(
            eph: &MockEphemeris,
            targets: &[PlannerTarget],
            current: Option<&str>,
            in_wheel: Option<&str>,
            moon: &MoonInputs<'_>,
            margin: Duration,
        ) -> NextTargetRecommendation {
            next_target(
                eph,
                &site(),
                now(),
                targets,
                20.0,
                DEFAULT_MAX_SUN_ALTITUDE_DEG,
                None,
                &PlanProgress::default(),
                in_wheel,
                current.map(CurrentTarget::imaging),
                moon,
                margin,
                None,
            )
        }

        fn recommended(rec: &NextTargetRecommendation) -> Option<&str> {
            rec.target.as_ref().map(|t| t.slug.as_str())
        }

        #[test]
        fn a_current_target_that_crosses_its_floor_during_its_next_exposure_is_not_recommended() {
            // A 10-minute frame would end at 19°.
            let rec = decide(
                &sky(),
                &[setting(600.0)],
                Some("Setting"),
                &MoonInputs::default(),
                DEFAULT_ACQUISITION_MARGIN,
            );
            assert_eq!(recommended(&rec), None);
            assert_eq!(rec.reason, NextTargetReason::AllBelowMinAltitude);
        }

        #[test]
        fn a_current_target_that_stays_above_its_floor_through_its_next_exposure_is_recommended() {
            // A 2-minute frame ends at 20.6°.
            let rec = decide(
                &sky(),
                &[setting(120.0)],
                Some("Setting"),
                &MoonInputs::default(),
                DEFAULT_ACQUISITION_MARGIN,
            );
            assert_eq!(recommended(&rec), Some("Setting"));
            assert_eq!(rec.reason, NextTargetReason::BestTransitingCandidate);
        }

        #[test]
        fn a_target_change_adds_the_acquisition_margin_and_the_next_target_is_recommended() {
            // Five minutes' acquisition and a 2-minute frame end at
            // 19.6°, so the caller imaging "Steady" keeps it.
            let rec = decide(
                &sky(),
                &[setting(120.0), steady()],
                Some("Steady"),
                &MoonInputs::default(),
                DEFAULT_ACQUISITION_MARGIN,
            );
            assert_eq!(recommended(&rec), Some("Steady"));
        }

        #[test]
        fn a_caller_that_names_no_current_target_acquires_and_takes_the_margin() {
            let rec = decide(
                &sky(),
                &[setting(120.0), steady()],
                None,
                &MoonInputs::default(),
                DEFAULT_ACQUISITION_MARGIN,
            );
            assert_eq!(recommended(&rec), Some("Steady"));
        }

        #[test]
        fn the_current_target_is_judged_without_the_margin() {
            let rec = decide(
                &sky(),
                &[setting(120.0), steady()],
                Some("Setting"),
                &MoonInputs::default(),
                DEFAULT_ACQUISITION_MARGIN,
            );
            assert_eq!(recommended(&rec), Some("Setting"));
        }

        #[test]
        fn a_current_target_that_is_acquired_again_takes_the_margin() {
            let rec = next_target(
                &sky(),
                &site(),
                now(),
                &[setting(120.0), steady()],
                20.0,
                DEFAULT_MAX_SUN_ALTITUDE_DEG,
                None,
                &PlanProgress::default(),
                None,
                Some(CurrentTarget {
                    slug: "Setting",
                    reacquire: true,
                }),
                &MoonInputs::default(),
                DEFAULT_ACQUISITION_MARGIN,
                None,
            );
            assert_eq!(recommended(&rec), Some("Steady"));
        }

        #[test]
        fn a_current_target_whose_next_frame_changes_the_filter_takes_the_margin() {
            // The wheel holds Ha and the 2-minute frame is through L: the
            // caller changes the filter and refocuses first, and five
            // minutes and the frame end at 19.6°.
            let rec = decide_with_wheel(
                &sky(),
                &[setting(120.0), steady()],
                Some("Setting"),
                Some("Ha"),
                &MoonInputs::default(),
                DEFAULT_ACQUISITION_MARGIN,
            );
            assert_eq!(recommended(&rec), Some("Steady"));
        }

        #[test]
        fn a_current_target_whose_next_frame_keeps_the_filter_in_the_wheel_takes_no_margin() {
            let rec = decide_with_wheel(
                &sky(),
                &[setting(120.0), steady()],
                Some("Setting"),
                Some("L"),
                &MoonInputs::default(),
                DEFAULT_ACQUISITION_MARGIN,
            );
            assert_eq!(recommended(&rec), Some("Setting"));
        }

        #[test]
        fn an_unfiltered_frame_keeps_whatever_the_wheel_holds() {
            let unfiltered = ExposureSpec {
                filter: None,
                ..exposure(120.0)
            };
            let rec = decide_with_wheel(
                &sky(),
                &[
                    target_with_plan("Setting", 12.0, vec![unfiltered]),
                    steady(),
                ],
                Some("Setting"),
                Some("Ha"),
                &MoonInputs::default(),
                DEFAULT_ACQUISITION_MARGIN,
            );
            assert_eq!(recommended(&rec), Some("Setting"));
        }

        #[test]
        fn a_plan_less_current_target_is_judged_by_the_fallback_exposures_filter() {
            let fallback = FallbackExposure {
                filter: Some("L".to_string()),
                duration_secs: Some(120.0),
            };
            let moon = MoonInputs {
                fallback_exposure: Some(&fallback),
                ..MoonInputs::default()
            };
            let plan_less = target_with_plan("Setting", 12.0, Vec::new());
            let rec = decide_with_wheel(
                &sky(),
                &[plan_less, steady()],
                Some("Setting"),
                Some("Ha"),
                &moon,
                DEFAULT_ACQUISITION_MARGIN,
            );
            assert_eq!(recommended(&rec), Some("Steady"));
        }

        #[test]
        fn a_zero_margin_judges_a_new_target_by_its_next_exposure_alone() {
            let rec = decide(
                &sky(),
                &[setting(120.0), steady()],
                None,
                &MoonInputs::default(),
                Duration::ZERO,
            );
            assert_eq!(recommended(&rec), Some("Setting"));
        }

        #[test]
        fn a_current_target_whose_next_frame_would_end_below_its_floor_does_not_hold_in_the_tie_band(
        ) {
            // "Beside" transits 0.2 h from "Setting", inside the band,
            // where the current target would otherwise hold.
            let mut eph = sky();
            eph.alt_overrides.push(((12.2, 0.0), 50.0));
            let beside = target_with_plan("Beside", 12.2, vec![exposure(60.0)]);
            let rec = decide(
                &eph,
                &[setting(600.0), beside],
                Some("Setting"),
                &MoonInputs::default(),
                DEFAULT_ACQUISITION_MARGIN,
            );
            assert_eq!(recommended(&rec), Some("Beside"));
        }

        #[test]
        fn a_plan_less_target_is_judged_by_the_callers_fallback_exposure() {
            let fallback = FallbackExposure {
                filter: None,
                duration_secs: Some(600.0),
            };
            let moon = MoonInputs {
                fallback_exposure: Some(&fallback),
                ..MoonInputs::default()
            };
            let plan_less = target_with_plan("Setting", 12.0, Vec::new());
            let rec = decide(
                &sky(),
                &[plan_less],
                Some("Setting"),
                &moon,
                DEFAULT_ACQUISITION_MARGIN,
            );
            assert_eq!(recommended(&rec), None);
        }

        #[test]
        fn a_plan_less_current_target_without_a_fallback_duration_clears_an_empty_window() {
            let plan_less = target_with_plan("Setting", 12.0, Vec::new());
            let rec = decide(
                &sky(),
                &[plan_less],
                Some("Setting"),
                &MoonInputs::default(),
                DEFAULT_ACQUISITION_MARGIN,
            );
            assert_eq!(recommended(&rec), Some("Setting"));
        }

        #[test]
        fn a_target_below_its_floor_that_rises_above_it_during_the_window_is_eliminated() {
            // At 19.5° and climbing 0.2° a minute it clears 20° after
            // 2.5 minutes, inside its 10-minute frame.
            let mut eph = sky();
            eph.alt_overrides = vec![((12.0, 0.0), 19.5)];
            eph.alt_rates = vec![((12.0, 0.0), 0.2)];
            let rec = decide(
                &eph,
                &[setting(600.0)],
                Some("Setting"),
                &MoonInputs::default(),
                DEFAULT_ACQUISITION_MARGIN,
            );
            assert_eq!(rec.reason, NextTargetReason::AllBelowMinAltitude);
        }

        #[test]
        fn a_window_that_ends_past_the_last_instant_clears_no_floor() {
            // "Steady" holds 50° forever, but no instant ends its window.
            let rec = decide(
                &sky(),
                &[steady()],
                None,
                &MoonInputs::default(),
                Duration::MAX,
            );
            assert_eq!(rec.reason, NextTargetReason::AllBelowMinAltitude);
        }
    }

    /// Moon avoidance (rp.md § Moon Avoidance), against a Moon the tests
    /// place: its altitude now and its rate of climb, its elongation from
    /// the Sun, and each target's separation from it.
    mod moon {
        use super::*;
        use crate::config::MoonAvoidanceConfig;
        use crate::planner::live_sky::tests::correction;
        use crate::planner::moon::FallbackExposure;
        use crate::planner::moon_cost::tests::{frame_sky, hydrogen, luminance};
        use crate::planner::moon_cost::ReferenceCosts;
        use rp_exposure_model::DarkLevelBasis;

        /// `MockEphemeris` with a Moon the test sets.
        struct MoonMock {
            sky: MockEphemeris,
            /// Topocentric altitude at `now()`.
            moon_alt: f64,
            /// Degrees of altitude per minute after `now()`.
            moon_alt_rate_deg_per_min: f64,
            /// Sun–Moon elongation: 180 full, 90 quarter.
            elongation: f64,
            /// (`ra_hours`, `dec_degrees`) → separation in degrees.
            separations: Vec<((f64, f64), f64)>,
        }

        impl MoonMock {
            /// Every dec-0 target at `ras` stands at 50° under a dark
            /// sky, and the Moon is full, 40° up.
            fn full_moon_up(ras: &[f64]) -> Self {
                Self {
                    sky: night_eph(ras),
                    moon_alt: 40.0,
                    moon_alt_rate_deg_per_min: 0.0,
                    elongation: 180.0,
                    separations: Vec::new(),
                }
            }

            fn separated(mut self, ra: f64, degrees: f64) -> Self {
                self.separations.push(((ra, 0.0), degrees));
                self
            }
        }

        impl Ephemeris for MoonMock {
            fn sidereal_time(&self, site: &Site, t: Timestamp) -> LocalSiderealTime {
                self.sky.sidereal_time(site, t)
            }
            fn alt_az(
                &self,
                site: &Site,
                target: IcrsCoord,
                t: Timestamp,
            ) -> Result<AltAz, EphemerisError> {
                self.sky.alt_az(site, target, t)
            }
            fn transit(&self, site: &Site, target: IcrsCoord, date: Date) -> Option<Timestamp> {
                self.sky.transit(site, target, date)
            }
            fn rise_set(
                &self,
                site: &Site,
                target: IcrsCoord,
                date: Date,
                min: f64,
            ) -> Option<RiseSet> {
                self.sky.rise_set(site, target, date, min)
            }
            fn meridian_flip(
                &self,
                site: &Site,
                target: IcrsCoord,
                t: Timestamp,
                side: rp_ephemeris::SideOfPier,
            ) -> Option<SignedDuration> {
                self.sky.meridian_flip(site, target, t, side)
            }
            fn sun_position(&self, site: &Site, t: Timestamp) -> SunInfo {
                self.sky.sun_position(site, t)
            }
            fn twilight(&self, site: &Site, date: Date, kind: TwilightKind) -> TwilightWindow {
                self.sky.twilight(site, date, kind)
            }
            fn moon_position(&self, _site: &Site, t: Timestamp) -> MoonInfo {
                let minutes = (t - now()).as_secs() as f64 / 60.0;
                MoonInfo {
                    coords: IcrsCoord {
                        ra_hours: 0.0,
                        dec_degrees: 0.0,
                    },
                    alt_az: AltAz {
                        altitude_degrees: self.moon_alt + self.moon_alt_rate_deg_per_min * minutes,
                        azimuth_degrees: 0.0,
                    },
                    phase_degrees: self.elongation,
                    illumination_fraction: f64::NAN,
                }
            }
            fn moon_separation(&self, target: IcrsCoord, _t: Timestamp) -> f64 {
                self.separations
                    .iter()
                    .find_map(|((ra, dec), sep)| {
                        ((ra - target.ra_hours).abs() < 1e-9
                            && (dec - target.dec_degrees).abs() < 1e-9)
                            .then_some(*sep)
                    })
                    .unwrap_or(f64::NAN)
            }
        }

        /// The starting values for a dark-site rig: L, G and B take the
        /// broadband default, Ha its own looser rule.
        fn rules() -> MoonAvoidanceConfig {
            serde_json::from_value(serde_json::json!({
                "default": {"distance_degrees": 120, "width_days": 14},
                "filters": {
                    "OIII": {"distance_degrees": 90, "width_days": 10},
                    "Ha": {"distance_degrees": 60, "width_days": 7},
                    "Exempt": {"distance_degrees": 0, "width_days": 7}
                }
            }))
            .unwrap()
        }

        fn field(name: &str, ra: f64, exposures: Vec<ExposureSpec>) -> PlannerTarget {
            PlannerTarget {
                slug: name.into(),
                display_name: name.into(),
                coord: rp_targets::IcrsCoord::try_new(ra, 0.0).unwrap(),
                min_altitude_degrees: None,
                position_angle_degrees: None,
                avoid_moon: None,
                exposures,
                mosaic: None,
            }
        }

        fn timed(filter: &str, duration_secs: f64) -> ExposureSpec {
            ExposureSpec {
                duration_secs,
                ..spec(filter, 10)
            }
        }

        fn decide(
            eph: &MoonMock,
            targets: &[PlannerTarget],
            moon: &MoonInputs<'_>,
        ) -> NextTargetRecommendation {
            next_target(
                eph,
                &site(),
                now(),
                targets,
                20.0,
                DEFAULT_MAX_SUN_ALTITUDE_DEG,
                None,
                &PlanProgress::default(),
                None,
                None,
                moon,
                Duration::ZERO,
                None,
            )
        }

        fn with_rules(rules: &MoonAvoidanceConfig) -> MoonInputs<'_> {
            MoonInputs {
                rules: Some(rules),
                ..MoonInputs::default()
            }
        }

        fn next_filter(rec: &NextTargetRecommendation) -> Option<&str> {
            rec.exposure.as_ref().and_then(|e| e.filter.as_deref())
        }

        #[test]
        fn without_rules_a_target_beside_the_full_moon_takes_its_first_goal() {
            let eph = MoonMock::full_moon_up(&[12.0]).separated(12.0, 2.0);
            let targets = [field("Beside", 12.0, vec![spec("L", 10), spec("Ha", 10)])];
            let rec = decide(&eph, &targets, &MoonInputs::default());
            assert_eq!(rec.reason, NextTargetReason::BestTransitingCandidate);
            assert_eq!(next_filter(&rec), Some("L"));
        }

        #[test]
        fn a_full_moon_75_degrees_away_holds_l_back_and_lets_ha_through() {
            let eph = MoonMock::full_moon_up(&[12.0]).separated(12.0, 75.0);
            let targets = [field("Field", 12.0, vec![spec("L", 10), spec("Ha", 10)])];
            let rules = rules();
            let rec = decide(&eph, &targets, &with_rules(&rules));
            assert_eq!(rec.reason, NextTargetReason::BestTransitingCandidate);
            assert_eq!(next_filter(&rec), Some("Ha"));
        }

        /// [`rules`] with a budget beside each: 3 for the default, 5 for
        /// Ha.
        fn budgets() -> MoonAvoidanceConfig {
            serde_json::from_value(serde_json::json!({
                "default": {"distance_degrees": 120, "width_days": 14, "max_time_factor": 3},
                "filters": {
                    "Ha": {"distance_degrees": 60, "width_days": 7, "max_time_factor": 5}
                }
            }))
            .unwrap()
        }

        /// A goal of 300 s whose frames the published model knows.
        fn published(filter: &str, sky: FrameSky) -> ExposureSpec {
            ExposureSpec {
                sky: Some(sky),
                sub: None,
                ..timed(filter, 300.0)
            }
        }

        #[test]
        fn a_goal_within_its_budget_is_taken_nearer_the_moon_than_its_rule_allows() {
            let eph = MoonMock::full_moon_up(&[12.0]).separated(12.0, 50.0);
            let targets = [field(
                "Field",
                12.0,
                vec![published("L", luminance()), published("Ha", hydrogen())],
            )];
            let budgets = budgets();
            let rec = decide(&eph, &targets, &with_rules(&budgets));
            assert_eq!(next_filter(&rec), Some("Ha"));
        }

        #[test]
        fn a_goal_over_its_budget_is_held_back_where_its_rule_allows_it() {
            let eph = MoonMock::full_moon_up(&[12.0]).separated(12.0, 125.0);
            let budgets = budgets();
            let decide = |goal| {
                decide(
                    &eph,
                    &[field("Field", 12.0, vec![goal])],
                    &with_rules(&budgets),
                )
            };
            assert_eq!(
                decide(published("L", luminance())).reason,
                NextTargetReason::MoonAvoidance
            );
            assert_eq!(next_filter(&decide(timed("L", 300.0))), Some("L"));
        }

        #[test]
        fn a_sky_without_a_moonlight_scale_leaves_the_goal_to_its_rule() {
            let budgets = budgets();
            for (separation, taken) in [(125.0, Some("L")), (115.0, None)] {
                let eph = MoonMock::full_moon_up(&[12.0]).separated(12.0, separation);
                let targets = [field(
                    "Field",
                    12.0,
                    vec![published("L", frame_sky(None, 0.65))],
                )];
                let rec = decide(&eph, &targets, &with_rules(&budgets));
                assert_eq!(next_filter(&rec), taken, "{separation}");
            }
        }

        #[test]
        fn a_known_sky_changes_nothing_for_a_rule_without_a_budget() {
            let rules = rules();
            for (separation, taken) in [(125.0, Some("L")), (115.0, None)] {
                let eph = MoonMock::full_moon_up(&[12.0]).separated(12.0, separation);
                let targets = [field("Field", 12.0, vec![published("L", luminance())])];
                let rec = decide(&eph, &targets, &with_rules(&rules));
                assert_eq!(next_filter(&rec), taken, "{separation}");
            }
        }

        #[test]
        fn a_zero_distance_with_a_budget_holds_only_what_the_model_judges() {
            let zero: MoonAvoidanceConfig = serde_json::from_value(serde_json::json!({
                "default": {"distance_degrees": 0, "width_days": 7, "max_time_factor": 3}
            }))
            .unwrap();
            let eph = MoonMock::full_moon_up(&[12.0]).separated(12.0, 50.0);
            let decide = |goal| {
                decide(
                    &eph,
                    &[field("Field", 12.0, vec![goal])],
                    &with_rules(&zero),
                )
            };
            assert_eq!(
                decide(published("L", luminance())).reason,
                NextTargetReason::MoonAvoidance
            );
            assert_eq!(next_filter(&decide(timed("L", 300.0))), Some("L"));
        }

        #[test]
        fn a_moon_that_rises_within_the_window_costs_the_goal_its_budget() {
            let budgets = budgets();
            for (altitude, taken) in [(-1.0, None), (-30.0, Some("L"))] {
                let mut eph = MoonMock::full_moon_up(&[12.0]).separated(12.0, 50.0);
                eph.moon_alt = altitude;
                // The window of the 300 s frame ends 5 degrees higher.
                eph.moon_alt_rate_deg_per_min = 1.0;
                let targets = [field("Field", 12.0, vec![published("L", luminance())])];
                let rec = decide(&eph, &targets, &with_rules(&budgets));
                assert_eq!(next_filter(&rec), taken, "{altitude}");
            }
        }

        #[test]
        fn a_moon_the_ephemeris_cannot_place_holds_back_a_goal_with_a_budget() {
            let budgets = budgets();
            let mut no_altitude = MoonMock::full_moon_up(&[12.0]).separated(12.0, 170.0);
            no_altitude.moon_alt = f64::NAN;
            let mut no_phase = MoonMock::full_moon_up(&[12.0]).separated(12.0, 170.0);
            no_phase.elongation = f64::NAN;
            let no_separation = MoonMock::full_moon_up(&[12.0]);
            for eph in [no_altitude, no_phase, no_separation] {
                let targets = [field("Field", 12.0, vec![published("Ha", hydrogen())])];
                let rec = decide(&eph, &targets, &with_rules(&budgets));
                assert_eq!(rec.reason, NextTargetReason::MoonAvoidance);
            }
        }

        #[test]
        fn reference_costs_order_the_goals_in_place_of_the_rules() {
            // The rules put Ha first, the costs L.
            let ha_first: MoonAvoidanceConfig = serde_json::from_value(serde_json::json!({
                "default": {"distance_degrees": 60, "width_days": 7, "max_time_factor": 3},
                "filters": {
                    "Ha": {"distance_degrees": 120, "width_days": 14, "max_time_factor": 5}
                }
            }))
            .unwrap();
            let mut eph = MoonMock::full_moon_up(&[12.0]).separated(12.0, 5.0);
            eph.moon_alt = -10.0;
            let goals = vec![published("Ha", hydrogen()), published("L", luminance())];
            let costs = ReferenceCosts::for_test(&[("Ha", 3.2), ("L", 14.5)]);
            for (reference_costs, first) in [(Some(&costs), "L"), (None, "Ha")] {
                let moon = MoonInputs {
                    reference_costs,
                    ..with_rules(&ha_first)
                };
                let rec = decide(&eph, &[field("Field", 12.0, goals.clone())], &moon);
                assert_eq!(next_filter(&rec), Some(first));
            }
        }

        /// A Red sky on the target's own dark level of 6.5, corrected by
        /// `ratio` from a frame that ended `minutes` before the call.
        /// Under the full Moon of [`MoonMock`] it is well within a budget
        /// of 5 uncorrected.
        fn corrected(ratio: f64, minutes: i64) -> FrameSky {
            let mut sky = frame_sky(Some(0.018), 6.5);
            sky.dark_level.basis = DarkLevelBasis::Target { frames: 41 };
            sky.correction = Some(correction(
                ratio,
                now()
                    .checked_sub(SignedDuration::from_mins(minutes))
                    .unwrap(),
            ));
            sky
        }

        fn hazy_reason(eph: &MoonMock, goals: Vec<ExposureSpec>) -> NextTargetReason {
            let rules: MoonAvoidanceConfig = serde_json::from_value(serde_json::json!({
                "default": {"distance_degrees": 180, "width_days": 7, "max_time_factor": 5}
            }))
            .unwrap();
            decide(eph, &[field("Field", 12.0, goals)], &with_rules(&rules)).reason
        }

        #[test]
        fn a_sky_brighter_than_the_budget_bears_holds_the_goal_for_haze() {
            let eph = MoonMock::full_moon_up(&[12.0]).separated(12.0, 90.0);
            for (ratio, reason) in [
                (1.0, NextTargetReason::BestTransitingCandidate),
                (4.0, NextTargetReason::HazeHold),
            ] {
                let goal = published("R", corrected(ratio, 5));
                assert_eq!(hazy_reason(&eph, vec![goal]), reason, "{ratio}");
            }
        }

        #[test]
        fn a_haze_hold_ends_with_its_time() {
            let eph = MoonMock::full_moon_up(&[12.0]).separated(12.0, 90.0);
            for (minutes, reason) in [
                (29, NextTargetReason::HazeHold),
                (30, NextTargetReason::BestTransitingCandidate),
            ] {
                let goal = published("R", corrected(4.0, minutes));
                assert_eq!(hazy_reason(&eph, vec![goal]), reason, "{minutes}");
            }
        }

        #[test]
        fn a_haze_hold_ends_when_the_moon_sets() {
            let mut eph = MoonMock::full_moon_up(&[12.0]).separated(12.0, 90.0);
            eph.moon_alt = -10.0;
            assert_eq!(
                hazy_reason(&eph, vec![published("R", corrected(4.0, 5))]),
                NextTargetReason::BestTransitingCandidate
            );
        }

        #[test]
        fn a_ratio_on_a_typical_dark_level_holds_nothing() {
            let eph = MoonMock::full_moon_up(&[12.0]).separated(12.0, 90.0);
            let mut sky = corrected(4.0, 5);
            sky.dark_level.basis = DarkLevelBasis::Typical { targets: 6 };
            assert_eq!(
                hazy_reason(&eph, vec![published("R", sky)]),
                NextTargetReason::BestTransitingCandidate
            );
        }

        #[test]
        fn a_dark_sky_lets_no_goal_past_its_budget() {
            let eph = MoonMock::full_moon_up(&[12.0]).separated(12.0, 50.0);
            let mut sky = corrected(0.1, 5);
            sky.dark_level = luminance().dark_level;
            sky.dark_level.basis = DarkLevelBasis::Target { frames: 41 };
            assert_eq!(
                hazy_reason(&eph, vec![published("R", sky)]),
                NextTargetReason::MoonAvoidance
            );
        }

        #[test]
        fn a_target_goes_on_with_a_goal_the_haze_does_not_hold() {
            let eph = MoonMock::full_moon_up(&[12.0]).separated(12.0, 90.0);
            let goals = vec![
                published("R", corrected(4.0, 5)),
                published("Ha", corrected(1.0, 5)),
            ];
            let budgets = budgets();
            let mut rules = budgets;
            rules.default.as_mut().unwrap().max_time_factor =
                Some(crate::config::MaxTimeFactor::try_from(5.0).unwrap());
            let rec = decide(&eph, &[field("Field", 12.0, goals)], &with_rules(&rules));
            assert_eq!(next_filter(&rec), Some("Ha"));
        }

        #[test]
        fn a_target_whose_every_goal_the_moon_holds_back_answers_moon_avoidance() {
            let eph = MoonMock::full_moon_up(&[12.0]).separated(12.0, 50.0);
            let targets = [field("Field", 12.0, vec![spec("L", 10), spec("Ha", 10)])];
            let rules = rules();
            let rec = decide(&eph, &targets, &with_rules(&rules));
            assert!(rec.target.is_none());
            assert_eq!(rec.reason, NextTargetReason::MoonAvoidance);
        }

        #[test]
        fn a_moon_held_target_is_left_for_one_the_moon_allows() {
            let eph = MoonMock::full_moon_up(&[12.0, 12.2])
                .separated(12.0, 50.0)
                .separated(12.2, 130.0);
            let targets = [
                field("Near Moon", 12.0, vec![spec("L", 10)]),
                field("Far From Moon", 12.2, vec![spec("L", 10)]),
            ];
            let rules = rules();
            let rec = decide(&eph, &targets, &with_rules(&rules));
            assert_eq!(rec.target.unwrap().slug, "Far From Moon");
        }

        #[test]
        fn with_the_moon_down_the_strictest_goal_goes_before_plan_order() {
            let mut eph = MoonMock::full_moon_up(&[12.0]).separated(12.0, 5.0);
            eph.moon_alt = -10.0;
            let targets = [field(
                "Field",
                12.0,
                vec![spec("Ha", 10), spec("OIII", 10), spec("L", 10)],
            )];
            let rules = rules();
            let rec = decide(&eph, &targets, &with_rules(&rules));
            assert_eq!(next_filter(&rec), Some("L"));
        }

        #[test]
        fn goals_that_require_the_same_keep_plan_order() {
            let mut eph = MoonMock::full_moon_up(&[12.0]).separated(12.0, 5.0);
            eph.moon_alt = -10.0;
            let targets = [field("Field", 12.0, vec![spec("R", 10), spec("G", 10)])];
            let rules = rules();
            let rec = decide(&eph, &targets, &with_rules(&rules));
            assert_eq!(next_filter(&rec), Some("R"));
        }

        #[test]
        fn a_quarter_moon_lets_oiii_through_where_l_is_held_back() {
            // At quarter L requires about 94°, OIII about 58°, Ha about 28°.
            let mut eph = MoonMock::full_moon_up(&[12.0]).separated(12.0, 75.0);
            eph.elongation = 90.0;
            let targets = [field(
                "Field",
                12.0,
                vec![spec("Ha", 10), spec("L", 10), spec("OIII", 10)],
            )];
            let rules = rules();
            let rec = decide(&eph, &targets, &with_rules(&rules));
            assert_eq!(next_filter(&rec), Some("OIII"));
        }

        #[test]
        fn a_goal_whose_exposure_would_end_after_moonrise_is_held_back() {
            // The Moon is 1° below the horizon and climbs 0.2° a minute:
            // a 600 s frame ends with it 1° up, 30° from the target, while
            // a 60 s frame ends before it rises.
            let mut eph = MoonMock::full_moon_up(&[12.0]).separated(12.0, 30.0);
            eph.moon_alt = -1.0;
            eph.moon_alt_rate_deg_per_min = 0.2;
            let targets = [field(
                "Field",
                12.0,
                vec![timed("L", 600.0), timed("OIII", 60.0)],
            )];
            let rules = rules();
            let rec = decide(&eph, &targets, &with_rules(&rules));
            assert_eq!(next_filter(&rec), Some("OIII"));
        }

        /// `decide` with an acquisition margin, the caller's current
        /// target and the filter in the wheel.
        fn decide_acquiring(
            eph: &MoonMock,
            targets: &[PlannerTarget],
            moon: &MoonInputs<'_>,
            current: Option<&str>,
            in_wheel: Option<&str>,
            margin: Duration,
        ) -> NextTargetRecommendation {
            next_target(
                eph,
                &site(),
                now(),
                targets,
                20.0,
                DEFAULT_MAX_SUN_ALTITUDE_DEG,
                None,
                &PlanProgress::default(),
                in_wheel,
                current.map(CurrentTarget::imaging),
                moon,
                margin,
                None,
            )
        }

        /// The Moon 1° below the horizon, climbing 0.2° a minute, 30° from
        /// a field whose one goal is a 60 s OIII frame (OIII requires 90°
        /// at full Moon): the frame alone ends before moonrise, and 5
        /// minutes of acquisition before it end with the Moon up.
        fn moonrise_field() -> (MoonMock, [PlannerTarget; 1]) {
            let mut eph = MoonMock::full_moon_up(&[12.0]).separated(12.0, 30.0);
            eph.moon_alt = -1.0;
            eph.moon_alt_rate_deg_per_min = 0.2;
            (eph, [field("Field", 12.0, vec![timed("OIII", 60.0)])])
        }

        #[test]
        fn a_new_target_whose_frame_after_its_acquisition_ends_in_moonlight_is_held_back() {
            let (eph, targets) = moonrise_field();
            let rules = rules();
            let rec = decide_acquiring(
                &eph,
                &targets,
                &with_rules(&rules),
                None,
                None,
                Duration::from_secs(300),
            );
            assert_eq!(rec.reason, NextTargetReason::MoonAvoidance);
        }

        #[test]
        fn the_current_target_keeping_the_filter_is_checked_over_its_frame_alone() {
            let (eph, targets) = moonrise_field();
            let rules = rules();
            let rec = decide_acquiring(
                &eph,
                &targets,
                &with_rules(&rules),
                Some("Field"),
                Some("OIII"),
                Duration::from_secs(300),
            );
            assert_eq!(next_filter(&rec), Some("OIII"));
        }

        #[test]
        fn the_current_target_changing_the_filter_takes_the_margin_in_the_moon_check() {
            let (eph, targets) = moonrise_field();
            let rules = rules();
            let rec = decide_acquiring(
                &eph,
                &targets,
                &with_rules(&rules),
                Some("Field"),
                Some("L"),
                Duration::from_secs(300),
            );
            assert_eq!(rec.reason, NextTargetReason::MoonAvoidance);
        }

        #[test]
        fn a_target_that_opts_out_takes_its_first_goal_beside_the_full_moon() {
            let eph = MoonMock::full_moon_up(&[12.0]).separated(12.0, 2.0);
            let mut target = field(
                "Calibration Field",
                12.0,
                vec![spec("L", 10), spec("Ha", 10)],
            );
            target.avoid_moon = Some(false);
            let rules = rules();
            let rec = decide(&eph, &[target], &with_rules(&rules));
            assert_eq!(rec.reason, NextTargetReason::BestTransitingCandidate);
            assert_eq!(next_filter(&rec), Some("L"));
        }

        #[test]
        fn the_stores_default_opt_out_applies_to_a_target_that_leaves_it_unset() {
            let eph = MoonMock::full_moon_up(&[12.0]).separated(12.0, 2.0);
            let targets = [field("Field", 12.0, vec![spec("L", 10)])];
            let rules = rules();
            let moon = MoonInputs {
                rules: Some(&rules),
                default_avoid_moon: Some(false),
                fallback_exposure: None,
                reference_costs: None,
            };
            let rec = decide(&eph, &targets, &moon);
            assert_eq!(rec.reason, NextTargetReason::BestTransitingCandidate);
        }

        #[test]
        fn a_target_that_sets_avoid_moon_overrides_the_stores_default() {
            let eph = MoonMock::full_moon_up(&[12.0]).separated(12.0, 2.0);
            let mut target = field("Field", 12.0, vec![spec("L", 10)]);
            target.avoid_moon = Some(true);
            let rules = rules();
            let moon = MoonInputs {
                rules: Some(&rules),
                default_avoid_moon: Some(false),
                fallback_exposure: None,
                reference_costs: None,
            };
            let rec = decide(&eph, &[target], &moon);
            assert_eq!(rec.reason, NextTargetReason::MoonAvoidance);
        }

        #[test]
        fn a_plan_less_target_is_judged_by_the_callers_fallback_filter() {
            let eph = MoonMock::full_moon_up(&[12.0]).separated(12.0, 75.0);
            let targets = [field("Bare Field", 12.0, Vec::new())];
            let rules = rules();
            let fallback = FallbackExposure {
                filter: Some("Ha".into()),
                duration_secs: Some(300.0),
            };
            let moon = MoonInputs {
                rules: Some(&rules),
                default_avoid_moon: None,
                fallback_exposure: Some(&fallback),
                reference_costs: None,
            };
            let rec = decide(&eph, &targets, &moon);
            assert_eq!(rec.reason, NextTargetReason::BestTransitingCandidate);
            assert!(rec.exposure.is_none());
        }

        #[test]
        fn a_plan_less_target_without_a_fallback_takes_the_default_and_answers_moon_avoidance() {
            let eph = MoonMock::full_moon_up(&[12.0]).separated(12.0, 75.0);
            let targets = [field("Bare Field", 12.0, Vec::new())];
            let rules = rules();
            let rec = decide(&eph, &targets, &with_rules(&rules));
            assert_eq!(rec.reason, NextTargetReason::MoonAvoidance);
        }

        #[test]
        fn a_moon_the_ephemeris_cannot_place_holds_back_every_goal_with_a_rule() {
            let mut eph = MoonMock::full_moon_up(&[12.0]).separated(12.0, 170.0);
            eph.moon_alt = f64::NAN;
            let targets = [field("Field", 12.0, vec![spec("L", 10), spec("Ha", 10)])];
            let rules = rules();
            let rec = decide(&eph, &targets, &with_rules(&rules));
            assert_eq!(rec.reason, NextTargetReason::MoonAvoidance);
        }

        #[test]
        fn a_zero_degree_rule_exempts_its_filter_even_from_an_unplaced_moon() {
            let mut eph = MoonMock::full_moon_up(&[12.0]).separated(12.0, 2.0);
            eph.moon_alt = f64::NAN;
            let targets = [field(
                "Field",
                12.0,
                vec![spec("L", 10), spec("Exempt", 10)],
            )];
            let rules = rules();
            let rec = decide(&eph, &targets, &with_rules(&rules));
            assert_eq!(next_filter(&rec), Some("Exempt"));
        }

        #[test]
        fn a_target_below_its_floor_and_another_held_by_the_moon_answer_moon_avoidance() {
            let mut eph = MoonMock::full_moon_up(&[12.0]).separated(12.0, 50.0);
            eph.sky.alt_overrides.push(((6.0, 0.0), 5.0));
            let targets = [
                field("Low Field", 6.0, vec![spec("L", 10)]),
                field("Moonlit Field", 12.0, vec![spec("L", 10)]),
            ];
            let rules = rules();
            let rec = decide(&eph, &targets, &with_rules(&rules));
            assert_eq!(rec.reason, NextTargetReason::MoonAvoidance);
        }

        #[test]
        fn targets_only_below_their_floors_still_answer_all_below_min_altitude() {
            let mut eph = MoonMock::full_moon_up(&[]).separated(6.0, 50.0);
            eph.sky.alt_overrides.push(((6.0, 0.0), 5.0));
            let targets = [field("Low Field", 6.0, vec![spec("L", 10)])];
            let rules = rules();
            let rec = decide(&eph, &targets, &with_rules(&rules));
            assert_eq!(rec.reason, NextTargetReason::AllBelowMinAltitude);
        }

        #[test]
        fn the_filter_tie_break_reads_the_goal_the_moon_allows() {
            // Both fields stand 75° from a full Moon and tie on transit and
            // progress, with L in the wheel. "Plan Starts With L"'s first
            // goal matches the wheel, but the Moon holds L back, so its
            // next exposure is Ha and neither field matches: store order
            // keeps "Ha Field" first.
            let eph = MoonMock::full_moon_up(&[12.0]).separated(12.0, 75.0);
            let targets = [
                field("Ha Field", 12.0, vec![spec("Ha", 10)]),
                field(
                    "Plan Starts With L",
                    12.0,
                    vec![spec("L", 10), spec("Ha", 10)],
                ),
            ];
            let rules = rules();
            let rec = next_target(
                &eph,
                &site(),
                now(),
                &targets,
                20.0,
                DEFAULT_MAX_SUN_ALTITUDE_DEG,
                None,
                &PlanProgress::default(),
                Some("L"),
                None,
                &with_rules(&rules),
                Duration::ZERO,
                None,
            );
            assert_eq!(rec.target.unwrap().slug, "Ha Field");
        }

        /// The Moon 10° below the horizon, every dec-0 target at `ras` 50°
        /// up under a dark sky, the LST 12 h.
        fn moon_down(ras: &[f64]) -> MoonMock {
            let mut eph = MoonMock::full_moon_up(ras);
            eph.moon_alt = -10.0;
            eph
        }

        /// "Narrowband", transiting, with only Ha left and none of it
        /// taken, and "Broadband" at `broadband_ra` with L left and half of
        /// it taken: progress and store order both prefer "Narrowband".
        fn narrowband_and_broadband(broadband_ra: f64) -> ([PlannerTarget; 2], PlanProgress) {
            (
                [
                    field("Narrowband", 12.0, vec![spec("Ha", 10)]),
                    field("Broadband", broadband_ra, vec![spec("L", 10)]),
                ],
                met(&[("Broadband", &[5])]),
            )
        }

        fn choose(
            eph: &MoonMock,
            targets: &[PlannerTarget],
            moon: &MoonInputs<'_>,
            progress: &PlanProgress,
            current: Option<&str>,
        ) -> String {
            next_target(
                eph,
                &site(),
                now(),
                targets,
                20.0,
                DEFAULT_MAX_SUN_ALTITUDE_DEG,
                None,
                progress,
                None,
                current.map(CurrentTarget::imaging),
                moon,
                Duration::ZERO,
                None,
            )
            .target
            .expect("expected a target")
            .slug
        }

        #[test]
        fn with_the_moon_down_a_tied_target_with_broadband_work_beats_one_with_less_progress() {
            let (targets, progress) = narrowband_and_broadband(12.0);
            let rules = rules();
            let chosen = choose(
                &moon_down(&[12.0]),
                &targets,
                &with_rules(&rules),
                &progress,
                None,
            );
            assert_eq!(chosen, "Broadband");
        }

        #[test]
        fn with_the_moon_down_a_narrowband_only_current_target_yields_to_broadband_work() {
            let (targets, progress) = narrowband_and_broadband(12.0);
            let rules = rules();
            let chosen = choose(
                &moon_down(&[12.0]),
                &targets,
                &with_rules(&rules),
                &progress,
                Some("Narrowband"),
            );
            assert_eq!(chosen, "Broadband");
        }

        #[test]
        fn with_the_moon_down_a_current_target_with_broadband_work_holds() {
            // "Narrowband" has less progress, so without the hold it wins.
            let (targets, progress) = narrowband_and_broadband(12.0);
            let rules = rules();
            let chosen = choose(
                &moon_down(&[12.0]),
                &targets,
                &with_rules(&rules),
                &progress,
                Some("Broadband"),
            );
            assert_eq!(chosen, "Broadband");
        }

        #[test]
        fn with_the_moon_down_a_current_target_holds_against_one_that_requires_the_same() {
            // L and G both take the default rule; "G Field" has less
            // progress, so without the hold it wins.
            let targets = [
                field("L Field", 12.0, vec![spec("L", 10)]),
                field("G Field", 12.0, vec![spec("G", 10)]),
            ];
            let progress = met(&[("L Field", &[5])]);
            let rules = rules();
            let chosen = choose(
                &moon_down(&[12.0]),
                &targets,
                &with_rules(&rules),
                &progress,
                Some("L Field"),
            );
            assert_eq!(chosen, "L Field");
        }

        #[test]
        fn with_the_moon_down_targets_that_require_the_same_rank_by_progress() {
            let targets = [
                field("L Field", 12.0, vec![spec("L", 10)]),
                field("G Field", 12.0, vec![spec("G", 10)]),
            ];
            let progress = met(&[("L Field", &[5])]);
            let rules = rules();
            let chosen = choose(
                &moon_down(&[12.0]),
                &targets,
                &with_rules(&rules),
                &progress,
                None,
            );
            assert_eq!(chosen, "G Field");
        }

        #[test]
        fn with_the_moon_down_broadband_work_outside_the_tie_band_loses_on_hour_angle() {
            // "Broadband" stands 1 h from the meridian and 50° up, below
            // the zenith reach; "Narrowband" on the meridian.
            let (targets, progress) = narrowband_and_broadband(13.0);
            let rules = rules();
            let chosen = choose(
                &moon_down(&[12.0, 13.0]),
                &targets,
                &with_rules(&rules),
                &progress,
                None,
            );
            assert_eq!(chosen, "Narrowband");
        }

        /// `moon_down` with every dec-0 target at `ras` 50° up and the one
        /// at `high_ra` at `altitude`.
        fn moon_down_with(ras: &[f64], high_ra: f64, altitude: f64) -> MoonMock {
            let mut eph = moon_down(ras);
            eph.sky.alt_overrides.push(((high_ra, 0.0), altitude));
            eph
        }

        /// `rules()` reaching `degrees` from the zenith.
        fn rules_reaching(degrees: f64) -> MoonAvoidanceConfig {
            let mut rules = rules();
            rules.dark_sky_zenith_distance_degrees =
                Some(serde_json::Value::from(degrees).try_into().unwrap());
            rules
        }

        #[test]
        fn with_the_moon_down_broadband_work_outside_the_band_near_the_zenith_wins() {
            // "Broadband" stands 2 h from the meridian, 65° up.
            let (targets, progress) = narrowband_and_broadband(14.0);
            let rules = rules();
            let chosen = choose(
                &moon_down_with(&[12.0], 14.0, 65.0),
                &targets,
                &with_rules(&rules),
                &progress,
                None,
            );
            assert_eq!(chosen, "Broadband");
        }

        #[test]
        fn with_the_moon_down_a_target_exactly_at_the_zenith_reach_competes() {
            let (targets, progress) = narrowband_and_broadband(14.0);
            let rules = rules();
            let chosen = choose(
                &moon_down_with(&[12.0], 14.0, 60.0),
                &targets,
                &with_rules(&rules),
                &progress,
                None,
            );
            assert_eq!(chosen, "Broadband");
        }

        #[test]
        fn with_the_moon_down_a_target_just_below_the_zenith_reach_does_not_compete() {
            let (targets, progress) = narrowband_and_broadband(14.0);
            let rules = rules();
            let chosen = choose(
                &moon_down_with(&[12.0], 14.0, 59.9),
                &targets,
                &with_rules(&rules),
                &progress,
                None,
            );
            assert_eq!(chosen, "Narrowband");
        }

        #[test]
        fn a_configured_zenith_reach_moves_the_altitude_a_target_competes_from() {
            let (targets, progress) = narrowband_and_broadband(14.0);
            let eph = moon_down_with(&[12.0], 14.0, 55.0);
            let wide = rules_reaching(40.0);
            let none = rules_reaching(0.0);
            assert_eq!(
                choose(&eph, &targets, &with_rules(&wide), &progress, None),
                "Broadband"
            );
            let eph = moon_down_with(&[12.0], 14.0, 89.0);
            assert_eq!(
                choose(&eph, &targets, &with_rules(&none), &progress, None),
                "Narrowband"
            );
        }

        #[test]
        fn with_the_moon_down_a_target_near_the_zenith_requiring_the_same_loses_to_the_band() {
            // Both have L left; "High L" has less progress but stands
            // outside the band, so the transiting "Band L" wins.
            let targets = [
                field("Band L", 12.0, vec![spec("L", 10)]),
                field("High L", 14.0, vec![spec("L", 10)]),
            ];
            let progress = met(&[("Band L", &[5])]);
            let rules = rules();
            let chosen = choose(
                &moon_down_with(&[12.0], 14.0, 65.0),
                &targets,
                &with_rules(&rules),
                &progress,
                None,
            );
            assert_eq!(chosen, "Band L");
        }

        #[test]
        fn with_the_moon_up_a_target_near_the_zenith_outside_the_band_does_not_compete() {
            let (targets, progress) = narrowband_and_broadband(14.0);
            let mut eph = MoonMock::full_moon_up(&[12.0])
                .separated(12.0, 170.0)
                .separated(14.0, 170.0);
            eph.sky.alt_overrides.push(((14.0, 0.0), 65.0));
            let rules = rules();
            let chosen = choose(&eph, &targets, &with_rules(&rules), &progress, None);
            assert_eq!(chosen, "Narrowband");
        }

        #[test]
        fn with_the_moon_down_a_current_target_yields_to_broadband_work_near_the_zenith() {
            let (targets, progress) = narrowband_and_broadband(14.0);
            let rules = rules();
            let chosen = choose(
                &moon_down_with(&[12.0], 14.0, 65.0),
                &targets,
                &with_rules(&rules),
                &progress,
                Some("Narrowband"),
            );
            assert_eq!(chosen, "Broadband");
        }

        #[test]
        fn with_the_moon_down_a_current_target_near_the_zenith_holds_against_another_requiring_the_same(
        ) {
            // "High B" and "High C" both stand 65° up outside the band with
            // L left; "High C" has less progress and would win without
            // the hold.
            let targets = [
                field("Narrowband", 12.0, vec![spec("Ha", 10)]),
                field("High B", 14.0, vec![spec("L", 10)]),
                field("High C", 15.0, vec![spec("L", 10)]),
            ];
            let progress = met(&[("High B", &[5])]);
            let mut eph = moon_down_with(&[12.0], 14.0, 65.0);
            eph.sky.alt_overrides.push(((15.0, 0.0), 65.0));
            let rules = rules();
            let chosen = choose(
                &eph,
                &targets,
                &with_rules(&rules),
                &progress,
                Some("High B"),
            );
            assert_eq!(chosen, "High B");
        }

        #[test]
        fn with_the_moon_down_a_current_target_near_the_zenith_holds_against_the_band() {
            // "Band L" is transiting with L left and less progress; without
            // the hold the band would win on the equal requirement.
            let targets = [
                field("Band L", 12.0, vec![spec("L", 10)]),
                field("High L", 14.0, vec![spec("L", 10)]),
            ];
            let progress = met(&[("High L", &[5])]);
            let rules = rules();
            let chosen = choose(
                &moon_down_with(&[12.0], 14.0, 65.0),
                &targets,
                &with_rules(&rules),
                &progress,
                Some("High L"),
            );
            assert_eq!(chosen, "High L");
        }

        #[test]
        fn with_the_moon_down_a_current_target_outside_the_band_and_the_zenith_reach_is_left() {
            // "Broadband" stands 1 h out and 50° up: it does not compete,
            // so it neither holds nor wins.
            let (targets, progress) = narrowband_and_broadband(13.0);
            let rules = rules();
            let chosen = choose(
                &moon_down(&[12.0, 13.0]),
                &targets,
                &with_rules(&rules),
                &progress,
                Some("Broadband"),
            );
            assert_eq!(chosen, "Narrowband");
        }

        #[test]
        fn with_the_moon_up_a_current_target_near_the_zenith_outside_the_band_is_left() {
            let (targets, progress) = narrowband_and_broadband(14.0);
            let mut eph = MoonMock::full_moon_up(&[12.0])
                .separated(12.0, 170.0)
                .separated(14.0, 170.0);
            eph.sky.alt_overrides.push(((14.0, 0.0), 65.0));
            let rules = rules();
            let chosen = choose(
                &eph,
                &targets,
                &with_rules(&rules),
                &progress,
                Some("Broadband"),
            );
            assert_eq!(chosen, "Narrowband");
        }

        #[test]
        fn with_the_moon_down_broadband_work_that_does_not_compete_leaves_the_hold() {
            // "Broadband" stands 1 h out and 50° up, so it does not
            // compete. "Other Ha", tied, has less progress than the
            // current target, and would win if the hold broke.
            let targets = [
                field("Narrowband", 12.0, vec![spec("Ha", 10)]),
                field("Other Ha", 12.2, vec![spec("Ha", 10)]),
                field("Broadband", 13.0, vec![spec("L", 10)]),
            ];
            let progress = met(&[("Narrowband", &[5])]);
            let rules = rules();
            let chosen = choose(
                &moon_down(&[12.0, 12.2, 13.0]),
                &targets,
                &with_rules(&rules),
                &progress,
                Some("Narrowband"),
            );
            assert_eq!(chosen, "Narrowband");
        }

        #[test]
        fn with_the_moon_down_broadband_work_at_the_edge_of_the_band_breaks_the_hold() {
            // "Broadband" stands exactly 0.5 h from the meridian, 50° up.
            let (targets, progress) = narrowband_and_broadband(12.5);
            let rules = rules();
            let chosen = choose(
                &moon_down(&[12.0, 12.5]),
                &targets,
                &with_rules(&rules),
                &progress,
                Some("Narrowband"),
            );
            assert_eq!(chosen, "Broadband");
        }

        #[test]
        fn with_the_moon_up_a_tied_target_with_less_progress_wins_whatever_its_filter() {
            // The full Moon stands 170° from both, so it allows L and Ha.
            let (targets, progress) = narrowband_and_broadband(12.0);
            let rules = rules();
            let chosen = choose(
                &MoonMock::full_moon_up(&[12.0]).separated(12.0, 170.0),
                &targets,
                &with_rules(&rules),
                &progress,
                None,
            );
            assert_eq!(chosen, "Narrowband");
        }

        #[test]
        fn with_the_moon_up_a_narrowband_only_current_target_holds() {
            let (targets, progress) = narrowband_and_broadband(12.0);
            let rules = rules();
            let chosen = choose(
                &MoonMock::full_moon_up(&[12.0]).separated(12.0, 170.0),
                &targets,
                &with_rules(&rules),
                &progress,
                Some("Narrowband"),
            );
            assert_eq!(chosen, "Narrowband");
        }

        #[test]
        fn without_rules_the_moon_down_ranks_no_target_ahead() {
            let (targets, progress) = narrowband_and_broadband(12.0);
            let chosen = choose(
                &moon_down(&[12.0]),
                &targets,
                &MoonInputs::default(),
                &progress,
                None,
            );
            assert_eq!(chosen, "Narrowband");
        }

        #[test]
        fn with_the_moon_down_a_target_that_opts_out_is_ranked_as_without_rules() {
            let (mut targets, progress) = narrowband_and_broadband(12.0);
            targets[1].avoid_moon = Some(false);
            let rules = rules();
            let chosen = choose(
                &moon_down(&[12.0]),
                &targets,
                &with_rules(&rules),
                &progress,
                None,
            );
            assert_eq!(chosen, "Narrowband");
        }

        #[test]
        fn with_the_moon_down_a_plan_less_target_ranks_by_its_fallback_exposures_rule() {
            // Neither has progress, so store order would pick "Narrowband";
            // the fallback L takes the default rule, which requires more
            // than Ha's.
            let targets = [
                field("Narrowband", 12.0, vec![spec("Ha", 10)]),
                field("Bare Field", 12.0, Vec::new()),
            ];
            let rules = rules();
            let fallback = FallbackExposure {
                filter: Some("L".into()),
                duration_secs: Some(60.0),
            };
            let moon = MoonInputs {
                fallback_exposure: Some(&fallback),
                ..with_rules(&rules)
            };
            let chosen = choose(
                &moon_down(&[12.0]),
                &targets,
                &moon,
                &PlanProgress::default(),
                None,
            );
            assert_eq!(chosen, "Bare Field");
        }

        #[test]
        fn with_the_moon_down_a_phase_that_reads_nan_ranks_no_target_ahead() {
            let mut eph = moon_down(&[12.0]);
            eph.elongation = f64::NAN;
            let (targets, progress) = narrowband_and_broadband(12.0);
            let rules = rules();
            let chosen = choose(&eph, &targets, &with_rules(&rules), &progress, None);
            assert_eq!(chosen, "Narrowband");
        }

        #[test]
        fn a_target_whose_altitude_reads_nan_is_still_eliminated() {
            let mut eph = MoonMock::full_moon_up(&[]).separated(12.0, 170.0);
            eph.sky.alt_overrides.push(((12.0, 0.0), f64::NAN));
            let targets = [field("Unplaced Field", 12.0, vec![spec("L", 10)])];
            let rules = rules();
            let rec = decide(&eph, &targets, &with_rules(&rules));
            assert!(rec.target.is_none());
            assert_eq!(rec.reason, NextTargetReason::AllBelowMinAltitude);
        }

        #[test]
        fn the_recommendation_surfaces_moon_avoidance_on_the_wire() {
            let v = serde_json::to_value(NextTargetReason::MoonAvoidance).unwrap();
            assert_eq!(v, "moon_avoidance");
        }

        #[test]
        fn from_store_target_reads_avoid_moon() {
            let t = store_target(
                "calibration",
                Some(rp_targets::SchedulingConstraints {
                    avoid_moon: Some(false),
                    ..Default::default()
                }),
                Vec::new(),
            );
            assert_eq!(PlannerTarget::from(&t).avoid_moon, Some(false));
        }

        /// Bullet 5's input on a mount with the default meridian hold.
        fn default_hold() -> MeridianInputs<'static> {
            MeridianHold {
                before: Duration::from_mins(30),
                after: Duration::from_mins(5),
            }
            .into()
        }

        /// "Narrowband", the current target 1.8 h west of the meridian with
        /// Ha left, and "Newcomer" 12 minutes ahead of its transit with
        /// `filter` left, on a mount with the default meridian hold.
        fn hold_against_a_newcomer(eph: &MoonMock, filter: &str) -> String {
            let targets = [
                field("Narrowband", 10.2, vec![spec("Ha", 10)]),
                field("Newcomer", 12.2, vec![spec(filter, 10)]),
            ];
            let rules = rules();
            next_target(
                eph,
                &site(),
                now(),
                &targets,
                20.0,
                DEFAULT_MAX_SUN_ALTITUDE_DEG,
                None,
                &PlanProgress::default(),
                None,
                Some(CurrentTarget::imaging("Narrowband")),
                &with_rules(&rules),
                Duration::ZERO,
                Some(default_hold()),
            )
            .target
            .expect("expected a target")
            .slug
        }

        #[test]
        fn with_the_moon_down_a_target_about_to_cross_that_needs_a_darker_sky_takes_over() {
            assert_eq!(
                hold_against_a_newcomer(&moon_down(&[10.2, 12.2]), "L"),
                "Newcomer"
            );
        }

        #[test]
        fn with_the_moon_down_a_target_about_to_cross_that_needs_no_darker_sky_waits() {
            assert_eq!(
                hold_against_a_newcomer(&moon_down(&[10.2, 12.2]), "Ha"),
                "Narrowband"
            );
        }

        /// The recommendation for a caller imaging "Narrowband", with Ha
        /// left 1.8 h west of the meridian, whose acquisition takes 5
        /// minutes, under a moonless sky on a mount with the default hold:
        /// "Newcomer" stands at `newcomer_ra` with L left, and `clear` 12
        /// minutes past its transit.
        fn broadband_newcomer(newcomer_ra: f64, clear: Option<PlannerTarget>) -> String {
            let mut targets = vec![
                field("Narrowband", 10.2, vec![spec("Ha", 10)]),
                field("Newcomer", newcomer_ra, vec![spec("L", 10)]),
            ];
            targets.extend(clear);
            let rules = rules();
            next_target(
                &moon_down(&[10.2, newcomer_ra, 11.8]),
                &site(),
                now(),
                &targets,
                20.0,
                DEFAULT_MAX_SUN_ALTITUDE_DEG,
                None,
                &PlanProgress::default(),
                None,
                Some(CurrentTarget::imaging("Narrowband")),
                &with_rules(&rules),
                Duration::from_mins(5),
                Some(default_hold()),
            )
            .target
            .expect("expected a target")
            .slug
        }

        /// The moonless hour is worth the newcomer's flip, and not an
        /// acquisition across the meridian.
        #[test]
        fn with_the_moon_down_a_target_that_needs_a_darker_sky_waits_only_to_cross() {
            // 12 minutes ahead of its transit, 3 ahead, 3 past, 12 past.
            for (ra, recommended) in [
                (12.2, "Newcomer"),
                (12.05, "Narrowband"),
                (11.95, "Narrowband"),
                (11.8, "Newcomer"),
            ] {
                assert_eq!(broadband_newcomer(ra, None), recommended, "{ra}");
            }
        }

        /// The newcomer, needing a darker sky than "Clear", would take over
        /// from it as soon as it has crossed: "Clear" takes the call only
        /// when it needs as dark a sky.
        #[test]
        fn with_the_moon_down_a_clear_target_takes_over_only_if_the_crossing_one_would_not_follow()
        {
            let clear = |filter: &str| Some(field("Clear", 11.8, vec![spec(filter, 10)]));
            assert_eq!(broadband_newcomer(12.05, clear("Ha")), "Narrowband");
            // "Newcomer" stands first in the store, so it is bullet 2's choice.
            assert_eq!(broadband_newcomer(12.05, clear("L")), "Clear");
        }

        /// "Broadband", the current target 1.8 h west of the meridian with
        /// L left, "Newcomer" with L left 12 minutes ahead of its transit,
        /// and "Clear" with `filter` left 12 minutes past its own, under a
        /// moonless sky on a mount with the default meridian hold.
        fn hold_with_a_clear_target(filter: &str) -> String {
            let targets = [
                field("Broadband", 10.2, vec![spec("L", 10)]),
                field("Newcomer", 12.2, vec![spec("L", 10)]),
                field("Clear", 11.8, vec![spec(filter, 10)]),
            ];
            let rules = rules();
            next_target(
                &moon_down(&[10.2, 12.2, 11.8]),
                &site(),
                now(),
                &targets,
                20.0,
                DEFAULT_MAX_SUN_ALTITUDE_DEG,
                None,
                &PlanProgress::default(),
                None,
                Some(CurrentTarget::imaging("Broadband")),
                &with_rules(&rules),
                Duration::ZERO,
                Some(default_hold()),
            )
            .target
            .expect("expected a target")
            .slug
        }

        /// A clear target whose work needs a less dark sky than the current
        /// target's does not take the call while the Moon is down: the
        /// waiting target, needing a darker sky than it, would not wait for
        /// it and would be acquired ahead of its transit after all.
        #[test]
        fn with_the_moon_down_a_clear_target_that_needs_a_less_dark_sky_does_not_take_over() {
            assert_eq!(hold_with_a_clear_target("Ha"), "Broadband");
        }

        #[test]
        fn with_the_moon_down_a_clear_target_that_needs_as_dark_a_sky_takes_over() {
            assert_eq!(hold_with_a_clear_target("L"), "Clear");
        }

        /// With the Moon up no target's need counts (bullet 2), so the
        /// newcomer's broadband work does not end its wait. The Moon is far
        /// enough from both for every goal.
        #[test]
        fn with_the_moon_up_a_target_about_to_cross_waits_whatever_its_filter() {
            let eph = MoonMock::full_moon_up(&[10.2, 12.2])
                .separated(10.2, 170.0)
                .separated(12.2, 170.0);
            assert_eq!(hold_against_a_newcomer(&eph, "L"), "Narrowband");
        }
    }
}
