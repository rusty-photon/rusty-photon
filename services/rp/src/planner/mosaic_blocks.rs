//! How the planner gives a mosaic's panels the night (rp.md § Mosaic
//! Blocks): a forecast of the time the mosaic gets tonight, divided
//! evenly among the panels still short of their goals, one block each.
//!
//! Pure, like [`super::decision`]: the frames on disk are read at the
//! tool boundary and arrive here as counts, and the forecast runs
//! [`super::decision::next_target`] itself, step by step, over the
//! night.

use std::collections::HashMap;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use rp_ephemeris::{Ephemeris, Site};
use serde::Serialize;

use super::decision::{
    next_target, Ask, CurrentTarget, ExposureSpec, MeridianHold, MeridianInputs, PlannerTarget,
};
use super::moon::MoonInputs;
use super::progress::{plan_fraction, plan_is_short, PlanProgress};
use super::progress_scan::GoalProgress;

/// The forecast's step: each step credits the target it chooses with
/// this much of its next exposure.
pub const FORECAST_STEP: Duration = Duration::from_mins(5);

/// A panel's place in its mosaic: the mosaic target's slug, the panel's
/// number and how many panels the mosaic has — the `mosaic` of a
/// recommended panel's `target` (rp.md § Mosaic Blocks).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PanelOf {
    pub slug: String,
    pub panel: u16,
    pub panels: u16,
}

/// One panel as the blocks see it.
#[derive(Debug, Clone)]
pub struct PanelPlan {
    /// The panel as a candidate: its slug, display name and centre, its
    /// mosaic's goals, and its [`PanelOf`].
    pub target: PlannerTarget,
    /// Its per-goal counts as they stood when tonight began.
    pub before_tonight: Vec<GoalProgress>,
    /// Its per-goal counts now.
    pub now: Vec<GoalProgress>,
    /// The exposure time of its frames under tonight's night date.
    pub exposure_tonight: Duration,
}

impl PanelPlan {
    fn number(&self) -> u16 {
        self.target.mosaic.as_ref().map_or(0, |of| of.panel)
    }
}

/// One mosaic as the planner sees it.
#[derive(Debug, Clone)]
pub struct MosaicPlan {
    /// The mosaic as one candidate at its centre, as the forecast judges
    /// it: its slug, its goals, its scheduling.
    pub whole: PlannerTarget,
    /// Its panels, in panel order.
    pub panels: Vec<PanelPlan>,
    /// The exposure start of its first frame tonight; `None` while it has
    /// none, and the forecast is anchored at the call's time.
    pub anchor: Option<Timestamp>,
}

/// The panel the blocks give the call (rp.md § Mosaic Blocks, The
/// blocks), with `forecast` the time the forecast gives the mosaic
/// tonight; `None` when no panel is short of its goals.
///
/// The panels short of their goals when the night began, in order of
/// least progress then panel number, divide the forecast into equal
/// blocks, one each. A block is never shorter than `min_block`: when the
/// division would make it so, the forecast goes to as many of the least
/// advanced panels as can each have a full block, at least one, and the
/// others wait for a later night. The panel recommended is the first in
/// the order, still short of its goals now, whose exposure time tonight
/// has filled the fewest blocks: the first short of its block, and once
/// every panel has had its block, round the order again, a block at a
/// time. A panel that meets its goals hands the rest of its block on to
/// the next panel short of its own; when every panel given a block has
/// met its goals, the panels waiting for a later night take the time.
#[must_use]
pub fn block_panel(
    mosaic: &MosaicPlan,
    forecast: Duration,
    min_block: Duration,
) -> Option<&PanelPlan> {
    let goals = &mosaic.whole.exposures;
    let mut order: Vec<&PanelPlan> = mosaic
        .panels
        .iter()
        .filter(|p| plan_is_short(goals, &p.before_tonight))
        .collect();
    if order.is_empty() {
        // No panel was short when the night began, yet one may be now:
        // a goal raised or a frame removed since. It is taken as short
        // at the night's start.
        order = mosaic
            .panels
            .iter()
            .filter(|p| plan_is_short(goals, &p.now))
            .collect();
    }
    order.sort_by(|a, b| {
        plan_fraction(goals, &a.before_tonight)
            .total_cmp(&plan_fraction(goals, &b.before_tonight))
            .then(a.number().cmp(&b.number()))
    });
    let short = order.len();
    if short == 0 {
        return None;
    }
    let even = u32::try_from(short).unwrap_or(u32::MAX);
    let can_have_full_block = forecast
        .as_nanos()
        .checked_div(min_block.as_nanos())
        .map_or(even, |n| u32::try_from(n).unwrap_or(u32::MAX));
    let given = can_have_full_block.clamp(1, even);
    let block = forecast
        .checked_div(given)
        .unwrap_or(Duration::ZERO)
        .max(min_block);
    let (given_now, later) = order.split_at(usize::try_from(given).unwrap_or(short).min(short));
    tracing::debug!(
        mosaic = %mosaic.whole.slug,
        forecast_secs = forecast.as_secs(),
        short,
        given,
        block_secs = block.as_secs(),
        "divided the mosaic's forecast time into blocks"
    );
    least_blocks_filled(goals, given_now, block)
        .or_else(|| least_blocks_filled(goals, later, block))
}

/// The first of `panels`, still short of its goals now, whose exposure
/// time tonight has filled the fewest blocks of `block`.
fn least_blocks_filled<'a>(
    goals: &[ExposureSpec],
    panels: &[&'a PanelPlan],
    block: Duration,
) -> Option<&'a PanelPlan> {
    let filled = |p: &PanelPlan| {
        p.exposure_tonight
            .as_nanos()
            .checked_div(block.as_nanos())
            .unwrap_or(0)
    };
    let mut chosen: Option<(&PanelPlan, u128)> = None;
    for panel in panels
        .iter()
        .copied()
        .filter(|p| plan_is_short(goals, &p.now))
    {
        let blocks = filled(panel);
        if chosen.is_none_or(|(_, least)| blocks < least) {
            chosen = Some((panel, blocks));
        }
    }
    chosen.map(|(panel, _)| panel)
}

/// What the forecast judges with beyond the candidates: the sky's
/// ephemeris and site and the decision's settings (rp.md § Decision
/// Logic).
pub struct ForecastSky<'a, E: Ephemeris> {
    pub eph: &'a E,
    pub site: &'a Site,
    pub default_min_altitude_deg: f64,
    pub max_sun_altitude_deg: f64,
    pub moon: &'a MoonInputs<'a>,
    pub acquisition_margin: Duration,
    /// Bullet 5's hold as the call has it: `Some` on a mount that reports
    /// a pier side (rp.md § Decision Logic).
    pub meridian_hold: Option<MeridianHold>,
}

/// The night a forecast runs over: from `start` to `end`, the night's
/// local noon to the next.
#[derive(Debug, Clone, Copy)]
pub struct Night {
    pub start: Timestamp,
    pub end: Timestamp,
}

/// Run the decision logic forward over the whole night, in steps of
/// [`FORECAST_STEP`] (rp.md § Mosaic Blocks, The forecast), and answer,
/// for each mosaic, the starts of the steps that choose it.
///
/// It starts from every target's progress as it stood when the night
/// began (`singles_before_tonight`, and each panel's `before_tonight`),
/// with each mosaic one candidate at its centre judged by its least
/// advanced panel's next exposure. Each step credits the target it
/// chooses — a mosaic's least advanced panel — with a step of its next
/// exposure — a time goal with the step's integration, a fixed one with a
/// frame each time a frame's duration has been credited — so a target the forecast completes drops out of later steps; it holds
/// the previous step's choice as the current target, assumes the wheel
/// holds the previous step's filter, and judges the Sun, the Moon and
/// altitudes at its own time.
#[must_use]
pub fn forecast<E: Ephemeris>(
    sky: &ForecastSky<'_, E>,
    night: Night,
    singles: &[PlannerTarget],
    singles_before_tonight: &PlanProgress,
    mosaics: &[MosaicPlan],
) -> HashMap<String, Vec<Timestamp>> {
    let mut chosen: HashMap<String, Vec<Timestamp>> = HashMap::new();
    if mosaics.is_empty() {
        return chosen;
    }
    let candidates: Vec<PlannerTarget> = singles
        .iter()
        .cloned()
        .chain(mosaics.iter().map(|m| m.whole.clone()))
        .collect();
    let mut credits = Credits::default();
    let mut current_target: Option<String> = None;
    let mut current_filter: Option<String> = None;
    let mut at = night.start;
    let step = SignedDuration::from_secs(i64::try_from(FORECAST_STEP.as_secs()).unwrap_or(300));
    while at < night.end {
        let (progress, least_advanced) = credits.progress(singles, singles_before_tonight, mosaics);
        let rec = next_target(
            sky.eph,
            sky.site,
            at,
            &candidates,
            sky.default_min_altitude_deg,
            sky.max_sun_altitude_deg,
            None,
            &progress,
            current_filter.as_deref(),
            current_target.as_deref().map(CurrentTarget::imaging),
            sky.moon,
            sky.acquisition_margin,
            sky.meridian_hold.map(MeridianInputs::from),
        );
        current_target = rec.target.as_ref().map(|target| {
            // A mosaic's least advanced panel takes its credit.
            let taker = least_advanced.get(target.slug.as_str()).map_or_else(
                || target.slug.clone(),
                |panel| {
                    chosen.entry(target.slug.clone()).or_default().push(at);
                    (*panel).to_string()
                },
            );
            if let Some(exposure) = &rec.exposure {
                credits.credit(taker, target, exposure);
                if let Some(filter) = &exposure.filter {
                    current_filter = Some(filter.clone());
                }
            }
            target.slug.clone()
        });
        let Ok(next) = at.checked_add(step) else {
            break;
        };
        at = next;
    }
    chosen
}

/// The exposure time the forecast has credited to each plan entry, by the
/// slug that takes the frames: a single target's, or a mosaic's panel's.
#[derive(Default)]
struct Credits {
    by_slug: HashMap<String, Vec<Duration>>,
}

impl Credits {
    /// Credit `taker` with a step of `target`'s `exposure`.
    fn credit(&mut self, taker: String, target: &PlannerTarget, exposure: &ExposureSpec) {
        let Some(index) = target.exposures.iter().position(|e| e == exposure) else {
            return;
        };
        let entries = self
            .by_slug
            .entry(taker)
            .or_insert_with(|| vec![Duration::ZERO; target.exposures.len()]);
        if let Some(credit) = entries.get_mut(index) {
            *credit = credit.saturating_add(FORECAST_STEP);
        }
    }

    /// `base` with what the forecast credited to `slug`'s plan of
    /// `exposures`: a fixed goal's whole frames, and all of a time goal's
    /// time.
    fn counts(
        &self,
        slug: &str,
        base: &[GoalProgress],
        exposures: &[ExposureSpec],
    ) -> Vec<GoalProgress> {
        let credit = self.by_slug.get(slug);
        exposures
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let base = base.get(i).copied().unwrap_or_default();
                let credit = credit
                    .and_then(|c| c.get(i))
                    .copied()
                    .unwrap_or(Duration::ZERO);
                let frame = e.frame_length();
                let frames = frames_in(credit, frame);
                let whole_frames = GoalProgress::of_frames(frames, frames, frame);
                base.plus(match e.ask {
                    Some(Ask::Integration(_)) => GoalProgress {
                        good_integration: credit,
                        total_integration: credit,
                        ..whole_frames
                    },
                    Some(Ask::Frames(_)) | None => whole_frames,
                })
            })
            .collect()
    }

    /// A step's progress snapshot: each single target's, and each
    /// mosaic's as its least advanced panel's (least fraction, then panel
    /// number), with that panel's slug by the mosaic's.
    fn progress<'m>(
        &self,
        singles: &[PlannerTarget],
        singles_before_tonight: &PlanProgress,
        mosaics: &'m [MosaicPlan],
    ) -> (PlanProgress, HashMap<&'m str, &'m str>) {
        let mut progress = PlanProgress::default();
        for single in singles {
            progress.insert(
                &single.slug,
                self.counts(
                    &single.slug,
                    &singles_before_tonight.counts(&single.slug),
                    &single.exposures,
                ),
            );
        }
        let mut least_advanced: HashMap<&str, &str> = HashMap::new();
        for mosaic in mosaics {
            let goals = &mosaic.whole.exposures;
            let least = mosaic
                .panels
                .iter()
                .map(|panel| {
                    let counts = self.counts(&panel.target.slug, &panel.before_tonight, goals);
                    (panel, plan_fraction(goals, &counts), counts)
                })
                .min_by(|a, b| a.1.total_cmp(&b.1).then(a.0.number().cmp(&b.0.number())));
            if let Some((panel, _, counts)) = least {
                least_advanced.insert(&mosaic.whole.slug, &panel.target.slug);
                progress.insert(&mosaic.whole.slug, counts);
            }
        }
        (progress, least_advanced)
    }
}

/// How many whole frames of `frame` the `credit` holds; none of a frame
/// of no length.
fn frames_in(credit: Duration, frame: Duration) -> u32 {
    credit
        .as_nanos()
        .checked_div(frame.as_nanos())
        .map_or(0, |frames| u32::try_from(frames).unwrap_or(u32::MAX))
}

/// The time the forecast gives a mosaic tonight: its `steps` that end
/// after `anchor`, the exposure start of its first frame tonight or the
/// call's time while it has none.
#[must_use]
pub fn forecast_time(steps: &[Timestamp], anchor: Timestamp) -> Duration {
    let step = SignedDuration::from_secs(i64::try_from(FORECAST_STEP.as_secs()).unwrap_or(300));
    let counted = steps
        .iter()
        .filter(|start| start.checked_add(step).is_ok_and(|end| end > anchor))
        .count();
    FORECAST_STEP.saturating_mul(u32::try_from(counted).unwrap_or(u32::MAX))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use rp_targets::{Binning, IcrsCoord};

    fn spec(filter: &str, duration_secs: f64, count: u32) -> ExposureSpec {
        ExposureSpec {
            filter: Some(filter.to_string()),
            duration_secs,
            binning: Binning { x: 1, y: 1 },
            readout_mode: None,
            gain: None,
            offset: None,
            ask: Some(Ask::Frames(count)),
            sky: None,
            sub: None,
        }
    }

    fn target(slug: &str, exposures: Vec<ExposureSpec>) -> PlannerTarget {
        PlannerTarget {
            slug: slug.to_string(),
            display_name: slug.to_string(),
            coord: IcrsCoord::try_new(0.0, 0.0).unwrap(),
            min_altitude_degrees: None,
            position_angle_degrees: None,
            avoid_moon: None,
            exposures,
            mosaic: None,
        }
    }

    fn good(counts: &[u32]) -> Vec<GoalProgress> {
        counts
            .iter()
            .map(|&n| GoalProgress::of_frames(n, n, minutes(5)))
            .collect()
    }

    /// A panel of `m31` with `before` frames at the night's start, `now`
    /// frames now, and `tonight_mins` minutes of exposure tonight.
    fn panel(number: u16, before: &[u32], now: &[u32], tonight_mins: u64) -> PanelPlan {
        let mut t = target(&format!("m31--p{number}"), goals());
        t.mosaic = Some(PanelOf {
            slug: "m31".to_string(),
            panel: number,
            panels: 4,
        });
        PanelPlan {
            target: t,
            before_tonight: good(before),
            now: good(now),
            exposure_tonight: Duration::from_secs(tonight_mins * 60),
        }
    }

    fn goals() -> Vec<ExposureSpec> {
        vec![spec("L", 300.0, 20)]
    }

    fn mosaic(panels: Vec<PanelPlan>) -> MosaicPlan {
        MosaicPlan {
            whole: target("m31", goals()),
            panels,
            anchor: None,
        }
    }

    fn hours(h: u64) -> Duration {
        Duration::from_secs(h * 3600)
    }

    fn minutes(m: u64) -> Duration {
        Duration::from_secs(m * 60)
    }

    fn chosen(m: &MosaicPlan, forecast: Duration, min_block: Duration) -> Option<u16> {
        block_panel(m, forecast, min_block).map(PanelPlan::number)
    }

    #[test]
    fn the_least_advanced_panel_takes_the_first_block() {
        let m = mosaic(vec![panel(1, &[6], &[6], 0), panel(2, &[2], &[2], 0)]);
        assert_eq!(chosen(&m, hours(4), minutes(30)), Some(2));
    }

    #[test]
    fn panels_equally_advanced_go_in_panel_order() {
        let m = mosaic(vec![panel(1, &[2], &[2], 0), panel(2, &[2], &[2], 0)]);
        assert_eq!(chosen(&m, hours(4), minutes(30)), Some(1));
    }

    /// A goal-less mosaic is never done: its panels share the forecast
    /// in equal blocks, round and round.
    #[test]
    fn a_goal_less_mosaics_panels_take_their_blocks_in_turn() {
        let goal_less = |number: u16, tonight_mins: u64| {
            let mut p = panel(number, &[], &[], tonight_mins);
            p.target.exposures[0].ask = None;
            p
        };
        let mut whole = target("m31", goals());
        whole.exposures[0].ask = None;
        let at = |tonight: [u64; 2]| MosaicPlan {
            whole: whole.clone(),
            panels: vec![goal_less(1, tonight[0]), goal_less(2, tonight[1])],
            anchor: None,
        };
        assert_eq!(chosen(&at([0, 0]), hours(4), minutes(30)), Some(1));
        assert_eq!(chosen(&at([120, 0]), hours(4), minutes(30)), Some(2));
        assert_eq!(chosen(&at([120, 120]), hours(4), minutes(30)), Some(1));
    }

    /// Four hours forecast and two panels short: each block is 2 hours.
    #[test]
    fn the_forecast_divides_evenly_among_the_short_panels() {
        let below = mosaic(vec![panel(1, &[0], &[0], 119), panel(2, &[1], &[1], 0)]);
        assert_eq!(chosen(&below, hours(4), minutes(30)), Some(1));
        let filled = mosaic(vec![panel(1, &[0], &[0], 120), panel(2, &[1], &[1], 0)]);
        assert_eq!(chosen(&filled, hours(4), minutes(30)), Some(2));
    }

    #[test]
    fn a_panel_meeting_its_goals_takes_no_block() {
        let m = mosaic(vec![
            panel(1, &[20], &[20], 0),
            panel(2, &[3], &[3], 0),
            panel(3, &[1], &[1], 0),
        ]);
        assert_eq!(chosen(&m, hours(4), minutes(30)), Some(3));
        let m = mosaic(vec![panel(1, &[20], &[20], 0), panel(2, &[3], &[3], 0)]);
        // Only panel 2 is short: the whole forecast is its block.
        assert_eq!(chosen(&m, hours(4), minutes(30)), Some(2));
    }

    /// Once every panel has had its block, the mosaic's time goes round
    /// the order again, a block at a time.
    #[test]
    fn after_every_block_the_order_goes_round_again() {
        let m = mosaic(vec![panel(1, &[0], &[0], 120), panel(2, &[1], &[1], 120)]);
        assert_eq!(chosen(&m, hours(4), minutes(30)), Some(1));
        let m = mosaic(vec![panel(1, &[0], &[0], 240), panel(2, &[1], &[1], 120)]);
        assert_eq!(chosen(&m, hours(4), minutes(30)), Some(2));
    }

    /// A panel that meets its goals mid-block hands the rest of it to the
    /// next panel short of its own.
    #[test]
    fn a_panel_that_meets_its_goals_tonight_hands_on_its_block() {
        let m = mosaic(vec![panel(1, &[10], &[20], 50), panel(2, &[12], &[12], 0)]);
        assert_eq!(chosen(&m, hours(4), minutes(30)), Some(2));
    }

    /// One hour among four panels would be 15-minute blocks: with 30
    /// minutes the shortest, two panels take full blocks and two wait.
    #[test]
    fn a_short_forecast_gives_full_blocks_to_the_least_advanced() {
        let panels = |tonight: [u64; 4]| {
            mosaic(vec![
                panel(1, &[4], &[4], tonight[0]),
                panel(2, &[1], &[1], tonight[1]),
                panel(3, &[0], &[0], tonight[2]),
                panel(4, &[9], &[9], tonight[3]),
            ])
        };
        assert_eq!(
            chosen(&panels([0, 0, 0, 0]), hours(1), minutes(30)),
            Some(3)
        );
        assert_eq!(
            chosen(&panels([0, 0, 30, 0]), hours(1), minutes(30)),
            Some(2)
        );
        // Both blocks given: round again among the two, not the waiting.
        assert_eq!(
            chosen(&panels([0, 30, 30, 0]), hours(1), minutes(30)),
            Some(3)
        );
    }

    /// The panels waiting for a later night take the time once every
    /// panel given a block has met its goals.
    #[test]
    fn the_waiting_panels_take_the_time_the_given_ones_no_longer_need() {
        let m = mosaic(vec![
            panel(1, &[4], &[4], 0),
            panel(2, &[1], &[20], 60),
            panel(3, &[0], &[20], 60),
        ]);
        assert_eq!(chosen(&m, hours(1), minutes(30)), Some(1));
    }

    /// A forecast shorter than the shortest block gives one panel the
    /// shortest block.
    #[test]
    fn a_forecast_shorter_than_a_block_gives_the_first_panel_a_full_block() {
        let m = mosaic(vec![panel(1, &[1], &[1], 20), panel(2, &[2], &[2], 0)]);
        assert_eq!(chosen(&m, minutes(10), minutes(30)), Some(1));
        let m = mosaic(vec![panel(1, &[1], &[1], 30), panel(2, &[2], &[2], 0)]);
        assert_eq!(chosen(&m, minutes(10), minutes(30)), Some(1), "round again");
        assert_eq!(chosen(&m, Duration::ZERO, minutes(30)), Some(1));
    }

    #[test]
    fn a_mosaic_whose_panels_met_their_goals_has_no_panel() {
        let m = mosaic(vec![panel(1, &[20], &[20], 0), panel(2, &[20], &[20], 0)]);
        assert_eq!(chosen(&m, hours(4), minutes(30)), None);
    }

    #[test]
    fn a_shortest_block_of_zero_divides_the_forecast_among_every_short_panel() {
        let m = mosaic(vec![panel(1, &[0], &[0], 59), panel(2, &[1], &[1], 0)]);
        assert_eq!(chosen(&m, hours(2), Duration::ZERO), Some(1));
        let m = mosaic(vec![panel(1, &[0], &[0], 60), panel(2, &[1], &[1], 0)]);
        assert_eq!(chosen(&m, hours(2), Duration::ZERO), Some(2));
    }

    /// A target on 10-minute frames gains one every second step.
    #[test]
    fn a_credit_holds_its_whole_frames() {
        assert_eq!(frames_in(minutes(5), Duration::from_secs(600)), 0);
        assert_eq!(frames_in(minutes(10), Duration::from_secs(600)), 1);
        assert_eq!(frames_in(minutes(5), Duration::from_secs(60)), 5);
        assert_eq!(frames_in(minutes(5), Duration::from_secs(0)), 0);
        assert_eq!(frames_in(Duration::ZERO, Duration::from_secs(60)), 0);
    }

    /// A time goal of 10 minutes on 10-minute frames has half its
    /// integration after one step, though no whole frame.
    #[test]
    fn a_time_goals_credit_is_its_time() {
        let mut t = target("m31", vec![spec("L", 600.0, 1)]);
        t.exposures[0].ask = Some(Ask::Integration(minutes(10)));
        let mut credits = Credits::default();
        credits.credit("m31".to_string(), &t, &t.exposures[0]);
        let counts = credits.counts("m31", &[], &t.exposures);
        assert_eq!(counts[0].good, 0);
        assert_eq!(counts[0].good_integration, minutes(5));
        assert_eq!(plan_fraction(&t.exposures, &counts), 0.5);
        credits.credit("m31".to_string(), &t, &t.exposures[0]);
        let counts = credits.counts("m31", &[], &t.exposures);
        assert!(!plan_is_short(&t.exposures, &counts));
    }

    fn t0() -> Timestamp {
        crate::test_time::utc(2026, 12, 21, 20, 0, 0)
    }

    fn after(minutes: i64) -> Timestamp {
        t0().checked_add(SignedDuration::from_mins(minutes))
            .unwrap()
    }

    /// A sky dark from `dark_from` to `dark_until` (the Sun 30° down,
    /// else 10° up), every target 50° up, and the local sidereal time
    /// 12 h, so a target's hour angle is 12 h less its right ascension.
    /// A `turning` sky reads 12 h at `dark_from` and gains an hour an
    /// hour.
    struct NightSky {
        dark_from: Timestamp,
        dark_until: Timestamp,
        turning: bool,
    }

    impl Ephemeris for NightSky {
        fn sidereal_time(&self, _site: &Site, t: Timestamp) -> rp_ephemeris::LocalSiderealTime {
            let turned = if self.turning {
                t.duration_since(self.dark_from).as_secs_f64() / 3600.0
            } else {
                0.0
            };
            rp_ephemeris::LocalSiderealTime {
                lst_hours: 12.0 + turned,
            }
        }
        fn alt_az(
            &self,
            _site: &Site,
            _target: rp_ephemeris::IcrsCoord,
            _t: Timestamp,
        ) -> Result<rp_ephemeris::AltAz, rp_ephemeris::EphemerisError> {
            Ok(rp_ephemeris::AltAz {
                altitude_degrees: 50.0,
                azimuth_degrees: 0.0,
            })
        }
        #[cfg_attr(coverage_nightly, coverage(off))]
        fn transit(
            &self,
            _site: &Site,
            _target: rp_ephemeris::IcrsCoord,
            _date: jiff::civil::Date,
        ) -> Option<Timestamp> {
            None
        }
        #[cfg_attr(coverage_nightly, coverage(off))]
        fn rise_set(
            &self,
            _site: &Site,
            _target: rp_ephemeris::IcrsCoord,
            _date: jiff::civil::Date,
            _min: f64,
        ) -> Option<rp_ephemeris::RiseSet> {
            None
        }
        #[cfg_attr(coverage_nightly, coverage(off))]
        fn meridian_flip(
            &self,
            _site: &Site,
            _target: rp_ephemeris::IcrsCoord,
            _t: Timestamp,
            _side: rp_ephemeris::SideOfPier,
        ) -> Option<SignedDuration> {
            None
        }
        fn sun_position(&self, _site: &Site, t: Timestamp) -> rp_ephemeris::SunInfo {
            let dark = t >= self.dark_from && t < self.dark_until;
            rp_ephemeris::SunInfo {
                coords: rp_ephemeris::IcrsCoord {
                    ra_hours: 0.0,
                    dec_degrees: 0.0,
                },
                alt_az: rp_ephemeris::AltAz {
                    altitude_degrees: if dark { -30.0 } else { 10.0 },
                    azimuth_degrees: 0.0,
                },
            }
        }
        #[cfg_attr(coverage_nightly, coverage(off))]
        fn twilight(
            &self,
            _site: &Site,
            _date: jiff::civil::Date,
            _kind: rp_ephemeris::TwilightKind,
        ) -> rp_ephemeris::TwilightWindow {
            rp_ephemeris::TwilightWindow {
                begin_utc: None,
                end_utc: None,
            }
        }
        #[cfg_attr(coverage_nightly, coverage(off))]
        fn moon_position(&self, _site: &Site, _t: Timestamp) -> rp_ephemeris::MoonInfo {
            rp_ephemeris::MoonInfo {
                coords: rp_ephemeris::IcrsCoord {
                    ra_hours: 0.0,
                    dec_degrees: 0.0,
                },
                alt_az: rp_ephemeris::AltAz {
                    altitude_degrees: -10.0,
                    azimuth_degrees: 0.0,
                },
                phase_degrees: 0.0,
                illumination_fraction: 0.0,
            }
        }
        #[cfg_attr(coverage_nightly, coverage(off))]
        fn moon_separation(&self, _target: rp_ephemeris::IcrsCoord, _t: Timestamp) -> f64 {
            180.0
        }
    }

    /// An hour of dark sky, an hour into a two-hour night.
    fn night() -> (NightSky, Night) {
        (
            NightSky {
                dark_from: after(60),
                dark_until: after(120),
                turning: false,
            },
            Night {
                start: t0(),
                end: after(180),
            },
        )
    }

    fn forecast_of(
        singles: &[PlannerTarget],
        mosaics: &[MosaicPlan],
    ) -> HashMap<String, Vec<Timestamp>> {
        forecast_under(night().0, None, singles, mosaics)
    }

    /// The forecast of [`night`] under `eph`, on a mount with
    /// `meridian_hold`.
    fn forecast_under(
        eph: NightSky,
        meridian_hold: Option<MeridianHold>,
        singles: &[PlannerTarget],
        mosaics: &[MosaicPlan],
    ) -> HashMap<String, Vec<Timestamp>> {
        let (_, night) = night();
        let site = Site::new(47.6, -122.3).unwrap();
        let moon = MoonInputs::default();
        let sky = ForecastSky {
            eph: &eph,
            site: &site,
            default_min_altitude_deg: 20.0,
            max_sun_altitude_deg: -18.0,
            moon: &moon,
            acquisition_margin: Duration::ZERO,
            meridian_hold,
        };
        forecast(&sky, night, singles, &PlanProgress::default(), mosaics)
    }

    /// `m31`'s two panels at `ra_hours`, each wanting `count` frames of
    /// `duration_secs`, with none taken.
    fn transiting_mosaic(ra_hours: f64, duration_secs: f64, count: u32) -> MosaicPlan {
        let goals = vec![spec("L", duration_secs, count)];
        let at = |slug: &str| PlannerTarget {
            coord: IcrsCoord::try_new(ra_hours, 0.0).unwrap(),
            ..target(slug, goals.clone())
        };
        let panel = |number: u16| PanelPlan {
            target: PlannerTarget {
                mosaic: Some(PanelOf {
                    slug: "m31".to_string(),
                    panel: number,
                    panels: 2,
                }),
                ..at(&format!("m31--p{number}"))
            },
            before_tonight: good(&[0]),
            now: good(&[0]),
            exposure_tonight: Duration::ZERO,
        };
        MosaicPlan {
            whole: at("m31"),
            panels: vec![panel(1), panel(2)],
            anchor: None,
        }
    }

    /// The single target `ngc7000`, six hours from the meridian, wanting
    /// many frames.
    fn far_target() -> PlannerTarget {
        PlannerTarget {
            coord: IcrsCoord::try_new(6.0, 0.0).unwrap(),
            ..target("ngc7000", vec![spec("L", 300.0, 1000)])
        }
    }

    /// The transiting mosaic takes every dark step of the night, and no
    /// bright one.
    #[test]
    fn the_forecast_gives_a_mosaic_the_dark_steps_it_wins() {
        let chosen = forecast_of(&[far_target()], &[transiting_mosaic(12.0, 300.0, 100)]);
        let steps = &chosen["m31"];
        assert_eq!(steps.len(), 12, "{steps:?}");
        assert_eq!(steps.first(), Some(&after(60)));
        assert_eq!(steps.last(), Some(&after(115)));
    }

    /// Each step credits the mosaic's least advanced panel: two panels of
    /// two 5-minute frames each complete in four steps, after which the
    /// other target takes the night.
    #[test]
    fn the_forecast_completes_a_mosaic_panel_by_panel() {
        let chosen = forecast_of(&[far_target()], &[transiting_mosaic(12.0, 300.0, 2)]);
        assert_eq!(
            chosen["m31"],
            vec![after(60), after(65), after(70), after(75)]
        );
    }

    /// A step credits five minutes of the next exposure: 10-minute frames
    /// take two steps each.
    #[test]
    fn the_forecast_credits_a_frame_each_time_its_duration_is_credited() {
        let chosen = forecast_of(&[far_target()], &[transiting_mosaic(12.0, 600.0, 1)]);
        assert_eq!(chosen["m31"].len(), 4);
    }

    /// A mosaic far from the meridian loses every step to a transiting
    /// target.
    #[test]
    fn a_mosaic_the_forecast_never_chooses_has_no_steps() {
        let transiting = PlannerTarget {
            coord: IcrsCoord::try_new(12.0, 0.0).unwrap(),
            ..target("m42", vec![spec("L", 300.0, 1000)])
        };
        let chosen = forecast_of(&[transiting], &[transiting_mosaic(6.0, 300.0, 100)]);
        assert_eq!(chosen.get("m31"), None);
    }

    /// Under a turning sky, `ngc7000` starts the dark half an hour past
    /// its transit and the mosaic 36 minutes ahead of its own. The tie
    /// band keeps `ngc7000` for 15 minutes; the hold then keeps the
    /// mosaic waiting until it is 5 minutes past its transit, 45 minutes
    /// into the dark, where the band alone hands over 20 minutes in.
    #[test]
    fn the_forecast_takes_the_meridian_hold_as_the_call_has_it() {
        let turning = || NightSky {
            turning: true,
            ..night().0
        };
        let singles = [PlannerTarget {
            coord: IcrsCoord::try_new(11.5, 0.0).unwrap(),
            ..target("ngc7000", vec![spec("L", 300.0, 1000)])
        }];
        let mosaics = [transiting_mosaic(12.6, 300.0, 100)];
        let without = forecast_under(turning(), None, &singles, &mosaics);
        assert_eq!(without["m31"].first(), Some(&after(80)));
        let hold = MeridianHold {
            before: Duration::from_mins(30),
            after: Duration::from_mins(5),
        };
        let with = forecast_under(turning(), Some(hold), &singles, &mosaics);
        assert_eq!(with["m31"], vec![after(105), after(110), after(115)]);
    }

    #[test]
    fn a_forecast_without_a_mosaic_runs_no_step() {
        assert!(forecast_of(&[far_target()], &[]).is_empty());
    }

    #[test]
    fn the_forecast_time_counts_the_steps_ending_after_the_anchor() {
        let steps = [after(0), after(5), after(10), after(60)];
        assert_eq!(forecast_time(&steps, after(0)), minutes(20));
        // The step in progress at the anchor counts.
        assert_eq!(forecast_time(&steps, after(7)), minutes(15));
        assert_eq!(forecast_time(&steps, after(61)), minutes(5));
        assert_eq!(forecast_time(&steps, after(65)), Duration::ZERO);
    }
}
