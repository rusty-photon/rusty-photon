//! The sub length a time goal's next pass takes, and why (rp.md § The Sub
//! Length).
//!
//! [`Rungs`] is what the choice needs of the rig, looked up once per call,
//! and [`TimeSub::choose`] makes it from the sky at the target and
//! tonight's frames. A plan entry carries the choice as its [`TimeSub`] and
//! its length as its `duration_secs`, so the decision that follows judges
//! the frame that would be taken.

use std::time::Duration;

use rp_exposure_model::{
    CameraMode, DarkLevelBasis, ElectronsPerSecond, Rung, SkyGeometry, SwampFactor, UnitError,
};
use rp_targets::{AcquisitionGoal, GoalQuota};
use serde::Serialize;

use super::brightness::{brightness, shortest_clipped, Brightness, Look, WellSub};
use super::live_sky::LightFrame;
use super::moon_cost::{FrameSky, NoFrameSky};
use crate::config::{ShortenMargin, SubLengthConfig, SwampTarget, DEFAULT_SHORTEN_MARGIN};
use crate::exposure_model::PublishedHighlight;

/// How far a sub's sky must swamp the read noise (`planner.sub_length`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SwampBand {
    /// The factor a sub is chosen to reach.
    target: SwampFactor,
    /// The factor a sub shorter than the one in use must reach.
    shorten_at: SwampFactor,
}

impl From<SubLengthConfig> for SwampBand {
    fn from(config: SubLengthConfig) -> Self {
        let factor = |value| SwampFactor::try_from(value).ok();
        let target = config
            .swamp_target
            .map(SwampTarget::value)
            .and_then(factor)
            .unwrap_or(SwampFactor::COMFORTABLE);
        let margin = config
            .shorten_margin
            .map_or(DEFAULT_SHORTEN_MARGIN, ShortenMargin::value);
        Self {
            target,
            shorten_at: factor(target.get() * (1.0 + margin)).unwrap_or(target),
        }
    }
}

impl Default for SwampBand {
    fn default() -> Self {
        SubLengthConfig::default().into()
    }
}

/// What the planner chooses a goal's subs from.
#[derive(Debug, Clone, PartialEq)]
pub struct Rungs {
    /// The camera's ladder but for the exposures in `fixed`.
    lengths: Vec<Duration>,
    /// The exposures fixed goals of the same frames name. Frames of one are
    /// not this goal's.
    fixed: Vec<Duration>,
    band: SwampBand,
    /// The highlight published for the target in the goal's filter.
    highlight: Option<PublishedHighlight>,
}

impl Rungs {
    /// The rungs of `ladder` for `goal`, one of `goals`, the target's.
    ///
    /// # Errors
    ///
    /// [`NoChoice`] when there are none.
    pub fn of(
        ladder: &[Duration],
        goal: &AcquisitionGoal,
        goals: &[AcquisitionGoal],
        band: SwampBand,
        highlight: Option<PublishedHighlight>,
    ) -> Result<Self, NoChoice> {
        if ladder.is_empty() {
            return Err(NoChoice::NoLadder);
        }
        let fixed: Vec<Duration> = goals
            .iter()
            .filter(|other| goal.takes_frames_like(other))
            .filter_map(|other| match other.quota {
                GoalQuota::Frames {
                    exposure_duration, ..
                } => Some(exposure_duration),
                GoalQuota::Integration { .. } => None,
            })
            .collect();
        let lengths: Vec<Duration> = ladder
            .iter()
            .copied()
            .filter(|length| !fixed.contains(length))
            .collect();
        if lengths.is_empty() {
            return Err(NoChoice::AllFixed);
        }
        Ok(Self {
            lengths,
            fixed,
            band,
            highlight,
        })
    }

    /// The rung a pass under `sky` takes, for a target whose brightest
    /// region collects `peak` and which clips `clipped` and every longer
    /// sub, with the goal being taken at `current`, and the factor it was
    /// held to.
    fn pick(
        &self,
        mode: &CameraMode,
        sky: ElectronsPerSecond,
        peak: Option<ElectronsPerSecond>,
        clipped: Option<WellSub>,
        current: Option<Duration>,
    ) -> Result<Option<Picked>, UnitError> {
        let SwampBand { target, shorten_at } = self.band;
        let picked = |rung, by, held_to| Ok(Some(Picked { rung, by, held_to }));
        let unclipped: Vec<Duration> = self
            .lengths
            .iter()
            .copied()
            .filter(|length| {
                let sub = WellSub {
                    length: *length,
                    usable_well: mode.usable_well_e,
                };
                clipped.is_none_or(|clipped| !sub.fills_as_much_as(&clipped))
            })
            .collect();
        let Some(base) = mode.rung(&unclipped, sky, peak, target)? else {
            let Some(sub) = self.lengths.iter().min().copied() else {
                return Ok(None);
            };
            let swamp_factor = mode.swamp_factor(sky, sub)?;
            return picked(Rung { sub, swamp_factor }, ChosenBy::ShortestSub, target);
        };
        let fits = |sub| peak.is_none_or(|peak| mode.well_fill(peak, sky, sub) <= 1.0);
        if let Some(sub) = current.filter(|sub| unclipped.contains(sub) && fits(*sub)) {
            let swamp_factor = mode.swamp_factor(sky, sub)?;
            if swamp_factor >= target {
                let shorter: Vec<Duration> = unclipped
                    .iter()
                    .copied()
                    .filter(|length| *length < sub)
                    .collect();
                if let Some(rung) = mode
                    .rung(&shorter, sky, peak, shorten_at)?
                    .filter(|rung| rung.swamp_factor >= shorten_at)
                {
                    return picked(rung, ChosenBy::SwampTarget, shorten_at);
                }
                if base.sub != sub {
                    return picked(Rung { sub, swamp_factor }, ChosenBy::CurrentSub, shorten_at);
                }
            }
        }
        let by = if base.swamp_factor >= target {
            ChosenBy::SwampTarget
        } else if self.lengths.iter().any(|length| *length > base.sub) {
            ChosenBy::UsableWell
        } else {
            ChosenBy::LongestSub
        };
        picked(base, by, target)
    }
}

/// A rung, what chose it, and the swamp factor it was held to.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Picked {
    rung: Rung,
    by: ChosenBy,
    held_to: SwampFactor,
}

/// Why the planner has nothing to choose a sub by, which leaves a goal its
/// `fallback_sub`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NoChoice {
    #[error("no exposure model is published for the one camera of the call's train")]
    Unpublished,
    #[error(transparent)]
    Sky(#[from] NoFrameSky),
    #[error("the camera lists no dark_exposures")]
    NoLadder,
    #[error("fixed goals name every one of the camera's dark_exposures")]
    AllFixed,
    #[error("the published model has no sky for the target now")]
    NoSkyNow,
    #[error("nothing says how bright the target is until a frame of it is measured")]
    UnknownBrightness,
    #[error("the published camera mode has no read noise to swamp")]
    NoReadNoise,
}

/// What decided a sub (rp.md § The Sub Length, What the answer says).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChosenBy {
    SwampTarget,
    CurrentSub,
    UsableWell,
    LongestSub,
    ShortestSub,
    FallbackSub,
}

/// The sub a pass takes and why: the `sub` of `get_next_target`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChosenSub {
    #[serde(skip)]
    pub length: Duration,
    pub chosen_by: ChosenBy,
    /// `None` for a `fallback_sub`.
    pub swamp_factor: Option<SwampFactor>,
    /// One line for a person.
    pub why: String,
}

impl ChosenSub {
    fn fallback(length: Duration, reason: &NoChoice) -> Self {
        Self {
            length,
            chosen_by: ChosenBy::FallbackSub,
            swamp_factor: None,
            why: format!("{} is the goal's fallback_sub: {reason}", text(length)),
        }
    }
}

/// A time goal's sub: what it can be, and the one its next pass takes.
#[derive(Debug, Clone, PartialEq)]
pub struct TimeSub {
    fallback: Duration,
    rungs: Result<Rungs, NoChoice>,
    pub chosen: ChosenSub,
}

impl TimeSub {
    /// `goal`'s, at its `fallback_sub` until [`Self::choose`] chooses;
    /// `None` for a fixed goal.
    #[must_use]
    pub fn of(goal: &AcquisitionGoal) -> Option<Self> {
        match goal.quota {
            GoalQuota::Integration { fallback_sub, .. } => Some(Self {
                fallback: fallback_sub,
                rungs: Err(NoChoice::Unpublished),
                chosen: ChosenSub::fallback(fallback_sub, &NoChoice::Unpublished),
            }),
            GoalQuota::Frames { .. } => None,
        }
    }

    /// Choose from `rungs` from now on.
    pub fn choose_from(&mut self, rungs: Result<Rungs, NoChoice>) {
        if let Err(reason) = &rungs {
            self.chosen = ChosenSub::fallback(self.fallback, reason);
        }
        self.rungs = rungs;
    }

    /// The exposure of the newest of `frames`, tonight's of the goal's
    /// filter and camera mode, that is this goal's: the sub it is being
    /// taken at.
    #[must_use]
    pub fn current<'a>(
        &self,
        frames: impl IntoIterator<Item = &'a LightFrame>,
    ) -> Option<Duration> {
        let fixed = &self.rungs.as_ref().ok()?.fixed;
        frames
            .into_iter()
            .filter(|frame| !fixed.contains(&frame.exposure))
            .max_by_key(|frame| frame.started)
            .map(|frame| frame.exposure)
    }

    /// Choose the sub of a pass at `geometry` whose frames `sky` describes,
    /// with the goal being taken at `current`. `looks` are what tonight's
    /// frames through the goal's filter at its binning say of the target.
    pub fn choose(
        &mut self,
        sky: Option<&FrameSky>,
        geometry: Option<&SkyGeometry>,
        looks: &[Look],
        current: Option<Duration>,
    ) {
        self.chosen = self
            .choice(sky, geometry, looks, current)
            .unwrap_or_else(|reason| ChosenSub::fallback(self.fallback, &reason));
    }

    fn choice(
        &self,
        sky: Option<&FrameSky>,
        geometry: Option<&SkyGeometry>,
        looks: &[Look],
        current: Option<Duration>,
    ) -> Result<ChosenSub, NoChoice> {
        let rungs = self.rungs.as_ref().map_err(Clone::clone)?;
        let frame_sky = sky.ok_or(NoChoice::Unpublished)?;
        let expected = geometry
            .and_then(|geometry| frame_sky.pass_sky(geometry).ok()?.expected().ok())
            .ok_or(NoChoice::NoSkyNow)?;
        let bright =
            brightness(rungs.highlight.as_ref(), looks).ok_or(NoChoice::UnknownBrightness)?;
        let clipped = shortest_clipped(looks);
        let picked = rungs
            .pick(&frame_sky.mode, expected, bright.peak(), clipped, current)
            .ok()
            .flatten()
            .ok_or(NoChoice::NoReadNoise)?;
        Ok(ChosenSub {
            length: picked.rung.sub,
            chosen_by: picked.by,
            swamp_factor: Some(picked.rung.swamp_factor),
            why: why(&picked, frame_sky, expected, &bright, clipped),
        })
    }
}

fn text(length: Duration) -> String {
    humantime::format_duration(length).to_string()
}

/// One line for a person: the rung, its swamp factor, the sky that is of,
/// and the target's peak and the sub it clipped tonight where they decided.
fn why(
    picked: &Picked,
    sky: &FrameSky,
    expected: ElectronsPerSecond,
    bright: &Brightness,
    clipped: Option<WellSub>,
) -> String {
    let sub = text(picked.rung.sub);
    let factor = picked.rung.swamp_factor.get();
    let held_to = (picked.held_to.get() * 10.0).round() / 10.0;
    let peak = match bright {
        Brightness::Peak { rate, source } => {
            format!("its peak is {:.1} e⁻/s, {source}", rate.get())
        }
        Brightness::NothingToMeasure => String::new(),
    };
    let peak = clipped.map_or_else(
        || peak.clone(),
        |clipped| {
            format!(
                "{peak}; it clipped a sub of {} tonight",
                text(clipped.length)
            )
        },
    );
    let chosen = match picked.by {
        ChosenBy::SwampTarget => {
            format!("{sub} is the shortest sub whose sky swamps the read noise {held_to} times: {factor:.1} times")
        }
        ChosenBy::CurrentSub => format!(
            "{sub}, the sub in use, is kept while no shorter one swamps the read noise {held_to} times: it does {factor:.1} times"
        ),
        ChosenBy::UsableWell => format!(
            "{sub} is the longest sub that does not clip the target ({peak}); its sky swamps the read noise {factor:.1} times"
        ),
        ChosenBy::LongestSub => format!(
            "{sub} is the longest sub there is; its sky swamps the read noise {factor:.1} times"
        ),
        ChosenBy::ShortestSub | ChosenBy::FallbackSub => format!(
            "{sub}, the shortest sub there is, clips the target least, as every sub does ({peak}); its sky swamps the read noise {factor:.1} times"
        ),
    };
    format!("{chosen}, by {}", sky_text(sky, expected))
}

/// The sky a choice is made for, and what it rests on.
fn sky_text(sky: &FrameSky, expected: ElectronsPerSecond) -> String {
    let level = match sky.dark_level.basis {
        DarkLevelBasis::Target { .. } => "the target's own dark level",
        DarkLevelBasis::Typical { .. } => "the filter's typical dark level",
    };
    let measured_in = sky
        .measured_in
        .as_ref()
        .map_or_else(String::new, |mode| format!(" measured in {mode}"));
    let corrected = sky.correction.as_ref().map_or_else(String::new, |found| {
        format!(
            ", {:.2} times that by tonight's newest measured frame",
            found.ratio.get()
        )
    });
    format!(
        "{:.2} e⁻/min, the published model's on {level}{measured_in}{corrected}",
        expected.get() * 60.0
    )
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
pub(crate) mod tests {
    use jiff::Timestamp;
    use rp_ephemeris::{AltAz, IcrsCoord, MoonInfo};

    use super::*;
    use crate::planner::brightness::looks;
    use crate::planner::live_sky::tests::{correction, light};
    use crate::planner::moon_cost::tests::{camera_mode, frame_sky};

    fn rate(value: f64) -> ElectronsPerSecond {
        ElectronsPerSecond::try_from(value).unwrap()
    }

    fn secs(length: u64) -> Duration {
        Duration::from_secs(length)
    }

    const LADDER: [u64; 7] = [30, 60, 120, 180, 300, 480, 720];

    fn time_goal() -> AcquisitionGoal {
        AcquisitionGoal {
            filter: "L".to_owned(),
            binning: rp_targets::Binning { x: 1, y: 1 },
            quota: GoalQuota::Integration {
                integration: Duration::from_hours(6),
                fallback_sub: secs(300),
            },
            readout_mode: None,
            gain: None,
            offset: None,
        }
    }

    fn fixed_goal(length: u64) -> AcquisitionGoal {
        AcquisitionGoal {
            quota: GoalQuota::Frames {
                exposure_duration: secs(length),
                desired_count: 10,
            },
            ..time_goal()
        }
    }

    fn rungs_beside(goals: &[AcquisitionGoal]) -> Result<Rungs, NoChoice> {
        Rungs::of(
            &LADDER.map(secs),
            &time_goal(),
            goals,
            SwampBand::default(),
            None,
        )
    }

    fn rungs() -> Rungs {
        rungs_beside(&[time_goal()]).unwrap()
    }

    /// What `rungs` pick under a sky of `sky` e⁻/s, the mode's read noise
    /// 1.3 e⁻ and its well 21900 e⁻: the sub in seconds, and by what.
    fn pick(rungs: &Rungs, sky: f64, peak: Option<f64>, current: Option<u64>) -> (u64, ChosenBy) {
        let picked = rungs
            .pick(
                &camera_mode(),
                rate(sky),
                peak.map(rate),
                None,
                current.map(secs),
            )
            .unwrap()
            .unwrap();
        (picked.rung.sub.as_secs(), picked.by)
    }

    #[test]
    fn a_first_pass_takes_the_shortest_sub_that_swamps_or_the_longest_there_is() {
        for (sky, taken) in [
            (0.657, (30, ChosenBy::SwampTarget)),
            (0.2, (120, ChosenBy::SwampTarget)),
            (0.0282, (720, ChosenBy::SwampTarget)),
            (0.014, (720, ChosenBy::LongestSub)),
            (0.0, (720, ChosenBy::LongestSub)),
        ] {
            assert_eq!(pick(&rungs(), sky, None, None), taken, "{sky}");
        }
    }

    #[test]
    fn a_target_that_would_clip_caps_the_sub() {
        // 21900 e⁻ fill in 169 s at 129 e⁻/s.
        assert_eq!(
            pick(&rungs(), 0.028, Some(129.0), None),
            (120, ChosenBy::UsableWell)
        );
        assert_eq!(
            pick(&rungs(), 0.2, Some(129.0), None),
            (120, ChosenBy::SwampTarget)
        );
        // Even 30 s would hold 30000 e⁻.
        assert_eq!(
            pick(&rungs(), 0.2, Some(1000.0), Some(120)),
            (30, ChosenBy::ShortestSub)
        );
    }

    #[test]
    fn the_sky_fills_the_well_with_the_target() {
        // 182 e⁻/s for 120 s leave 60 e⁻, which the sky's half an electron a
        // second just fills.
        assert_eq!(pick(&rungs(), 0.5, Some(182.0), Some(120)).0, 60);
        let (sub, _) = pick(&rungs(), 0.1, Some(182.4), None);
        assert_eq!(sub, 120);
        let (sub, _) = pick(&rungs(), 0.11, Some(182.4), None);
        assert_eq!(sub, 60);
    }

    #[test]
    fn a_longer_sub_is_taken_once_the_one_in_use_falls_below_the_target() {
        // 120 s have a factor of 10.0 at 0.1409 e⁻/s.
        let in_use = |sky| pick(&rungs(), sky, None, Some(120));
        assert_eq!(in_use(0.1409), (120, ChosenBy::SwampTarget));
        assert_eq!(in_use(0.1407), (180, ChosenBy::SwampTarget));
        // Not the next one: as far as the sky asks for.
        assert_eq!(in_use(0.05), (480, ChosenBy::SwampTarget));
    }

    #[test]
    fn a_shorter_sub_is_taken_once_it_clears_the_margin() {
        // 120 s have a factor of 12.0 at 0.169 e⁻/s.
        let in_use = |sky| pick(&rungs(), sky, None, Some(180));
        assert_eq!(in_use(0.1409), (180, ChosenBy::CurrentSub));
        assert_eq!(in_use(0.1689), (180, ChosenBy::CurrentSub));
        assert_eq!(in_use(0.1691), (120, ChosenBy::SwampTarget));
        // 30 s have a factor of 11.7 and 60 s one of 23.
        assert_eq!(
            pick(&rungs(), 0.657, None, Some(180)),
            (60, ChosenBy::SwampTarget)
        );
    }

    #[test]
    fn a_sub_in_use_that_would_clip_or_is_no_rung_leaves_the_choice_open() {
        // The choice is 120 s, though 180 s would be kept if it did not clip.
        assert_eq!(
            pick(&rungs(), 0.15, Some(129.0), Some(180)),
            (120, ChosenBy::SwampTarget)
        );
        assert_eq!(
            pick(&rungs(), 0.15, None, Some(200)),
            (120, ChosenBy::SwampTarget)
        );
    }

    #[test]
    fn fixed_goals_of_the_same_frames_take_their_exposures_out() {
        let other_filter = AcquisitionGoal {
            filter: "R".to_owned(),
            ..fixed_goal(60)
        };
        let other_gain = AcquisitionGoal {
            gain: Some(0),
            ..fixed_goal(30)
        };
        let beside = rungs_beside(&[time_goal(), fixed_goal(120), other_filter]).unwrap();
        assert_eq!(pick(&beside, 0.2, None, None), (180, ChosenBy::SwampTarget));
        assert_eq!(pick(&beside, 0.7, None, None), (30, ChosenBy::SwampTarget));

        let at_56 = AcquisitionGoal {
            gain: Some(56),
            ..time_goal()
        };
        let apart = Rungs::of(
            &LADDER.map(secs),
            &at_56,
            &[at_56.clone(), other_gain],
            SwampBand::default(),
            None,
        )
        .unwrap();
        assert_eq!(pick(&apart, 0.7, None, None), (30, ChosenBy::SwampTarget));
    }

    #[test]
    fn a_ladder_with_nothing_on_it_for_the_goal_is_no_choice() {
        let of = |ladder: &[Duration], goals: &[AcquisitionGoal]| {
            Rungs::of(ladder, &time_goal(), goals, SwampBand::default(), None)
        };
        assert_eq!(of(&[], &[]), Err(NoChoice::NoLadder));
        assert_eq!(of(&[secs(60)], &[fixed_goal(60)]), Err(NoChoice::AllFixed));
    }

    #[test]
    fn the_band_is_the_configured_target_and_margin() {
        let band = |json| -> SwampBand {
            serde_json::from_value::<SubLengthConfig>(json)
                .unwrap()
                .into()
        };
        let factors = |band: SwampBand| (band.target.get(), band.shorten_at.get());
        assert_eq!(factors(SwampBand::default()), (10.0, 12.0));
        assert_eq!(
            factors(band(
                serde_json::json!({"swamp_target": 20, "shorten_margin": 0.5})
            )),
            (20.0, 30.0)
        );
    }

    /// A target at the zenith with the Moon down.
    fn moonless() -> SkyGeometry {
        let at = |altitude_degrees| AltAz {
            altitude_degrees,
            azimuth_degrees: 0.0,
        };
        let moon = MoonInfo {
            coords: IcrsCoord {
                ra_hours: 0.0,
                dec_degrees: 0.0,
            },
            alt_az: at(-30.0),
            phase_degrees: 90.0,
            illumination_fraction: 0.5,
        };
        SkyGeometry::from_positions(at(90.0), &moon, 60.0).unwrap()
    }

    /// The sub of a goal on a dark sky of `dark` e⁻/s after `frames`.
    fn chosen(sub: &mut TimeSub, sky: Option<&FrameSky>, frames: &[LightFrame]) -> ChosenSub {
        let current = sub.current(frames);
        let looks = looks(frames, |_| Some(camera_mode()));
        sub.choose(sky, Some(&moonless()), &looks, current);
        sub.chosen.clone()
    }

    fn time_sub(goals: &[AcquisitionGoal]) -> TimeSub {
        let mut sub = TimeSub::of(&time_goal()).unwrap();
        sub.choose_from(rungs_beside(goals));
        sub
    }

    /// A frame that found nothing to look for, `minutes` into the night.
    fn looked(minutes: i64, length: u64) -> LightFrame {
        light(
            Timestamp::from_second(minutes * 60).unwrap(),
            secs(length),
            Some(crate::planner::brightness::FrameHighlight::NothingToMeasure),
        )
    }

    #[test]
    fn a_fixed_goal_has_no_sub_to_choose() {
        assert_eq!(TimeSub::of(&fixed_goal(60)), None);
    }

    #[test]
    fn what_is_missing_leaves_the_fallback_sub_and_is_said() {
        let sky = frame_sky(None, 0.2);
        let mut unpublished = TimeSub::of(&time_goal()).unwrap();
        let mut no_ladder = unpublished.clone();
        no_ladder.choose_from(Err(NoChoice::NoLadder));
        let mut unknown = time_sub(&[]);
        let mut no_sky = time_sub(&[]);
        no_sky.choose(Some(&sky), None, &[Look::NothingToMeasure], None);
        for (chosen, says) in [
            (chosen(&mut unpublished, None, &[]), "no exposure model"),
            (chosen(&mut no_ladder, Some(&sky), &[]), "dark_exposures"),
            (chosen(&mut unknown, Some(&sky), &[]), "how bright"),
            (no_sky.chosen, "no sky for the target now"),
        ] {
            assert_eq!(chosen.length, secs(300));
            assert_eq!(chosen.chosen_by, ChosenBy::FallbackSub);
            assert_eq!(chosen.swamp_factor, None);
            assert!(chosen.why.starts_with("5m is the goal's fallback_sub: "));
            assert!(chosen.why.contains(says), "{}", chosen.why);
        }
    }

    #[test]
    fn a_mode_without_read_noise_leaves_the_fallback_sub() {
        let mut sky = frame_sky(None, 0.2);
        sky.mode.read_noise_e = rp_exposure_model::Electrons::try_from(0.0).unwrap();
        let chosen = chosen(&mut time_sub(&[]), Some(&sky), &[looked(0, 300)]);
        assert_eq!(chosen.chosen_by, ChosenBy::FallbackSub);
        assert!(chosen.why.contains("no read noise"), "{}", chosen.why);
    }

    #[test]
    fn the_sub_in_use_is_the_newest_frames_of_the_goal() {
        let sub = time_sub(&[fixed_goal(30)]);
        let frames = [looked(10, 180), looked(20, 120), looked(5, 480)];
        assert_eq!(sub.current(&frames), Some(secs(120)));
        // A fixed goal's frame between them is not this goal's.
        let mut frames = frames.to_vec();
        frames.push(looked(30, 30));
        assert_eq!(sub.current(&frames), Some(secs(120)));
        assert_eq!(sub.current(&[]), None);
    }

    #[test]
    fn why_names_the_factor_the_sky_and_what_it_rests_on() {
        let mut sky = frame_sky(None, 0.2);
        let mut sub = time_sub(&[]);
        assert_eq!(
            chosen(&mut sub, Some(&sky), &[looked(0, 120)]).why,
            "2m is the shortest sub whose sky swamps the read noise 10 times: 14.2 times, by \
             12.00 e⁻/min, the published model's on the filter's typical dark level"
        );
        sky.correction = Some(correction(0.75, Timestamp::UNIX_EPOCH));
        sky.measured_in = Some(rp_exposure_model::ModeKey {
            gain: Some(0),
            ..camera_mode().key()
        });
        sky.dark_level.basis = DarkLevelBasis::Target { frames: 4 };
        let kept = chosen(&mut sub, Some(&sky), &[looked(0, 180)]);
        assert_eq!(kept.chosen_by, ChosenBy::CurrentSub);
        for part in [
            "3m, the sub in use, is kept while no shorter one swamps the read noise 12 times: it does 16.0 times",
            "9.00 e⁻/min",
            "the target's own dark level measured in ",
            "gain 0",
            "0.75 times that by tonight's newest measured frame",
        ] {
            assert!(kept.why.contains(part), "{part}: {}", kept.why);
        }
    }

    #[test]
    fn why_names_the_peak_where_it_decided() {
        let mut sub = catalogued(&LADDER, 129.0);
        let capped = chosen(&mut sub, Some(&frame_sky(None, 0.028)), &[]);
        assert_eq!(capped.chosen_by, ChosenBy::UsableWell);
        assert!(
            capped.why.starts_with(
                "2m is the longest sub that does not clip the target (its peak is 129.0 e⁻/s, \
                 estimated from the catalogue); its sky swamps the read noise 2.0 times"
            ),
            "{}",
            capped.why
        );
        let longest = chosen(
            &mut time_sub(&[]),
            Some(&frame_sky(None, 0.01)),
            &[looked(0, 720)],
        );
        assert!(longest.why.starts_with("12m is the longest sub there is"));
    }

    /// A frame of `length` whose 5 × 5 median collects `peak` e⁻/s, over
    /// pixels past the well when it is `full`.
    fn showing(length: u64, peak: f64, full: bool) -> LightFrame {
        let adu = |level| rp_exposure_model::Adu::try_from(level).unwrap();
        let exposure = secs(length);
        let peak = rp_exposure_model::FramePeak {
            background: adu(1000.0),
            peak: adu((peak * exposure.as_secs_f64()).mul_add(2.0, 1000.0)),
            footprint_pixels: 1000,
            has_full_pixels: full,
            clip_level: None,
        };
        light(
            Timestamp::UNIX_EPOCH,
            exposure,
            Some(crate::planner::brightness::FrameHighlight::Peak(peak)),
        )
    }

    /// The sub, in seconds, after `frames` under a sky no rung swamps.
    fn after(frames: &[LightFrame]) -> u64 {
        chosen(&mut time_sub(&[]), Some(&frame_sky(None, 0.01)), frames)
            .length
            .as_secs()
    }

    /// The core is sharper than the median: 300 s fill 0.6 of the well by
    /// the median, and the pixels under it to the brim.
    #[test]
    fn a_sub_that_clipped_the_core_tonight_stays_out_whatever_the_rate_says() {
        let clipped = showing(300, 44.0, true);
        assert_eq!(after(std::slice::from_ref(&clipped)), 180);
        // Frames of the shorter sub say 44 e⁻/s, or a little more or less,
        // of which 480 s would hold 21120 e⁻ and the well 21900.
        for rate in [43.0, 44.0, 45.0] {
            for count in [1, 9, 40] {
                let mut frames = vec![showing(180, rate, false); count];
                frames.push(clipped.clone());
                assert_eq!(after(&frames), 180, "{count} at {rate}");
            }
        }
        let sky = frame_sky(None, 0.01);
        let frames = [showing(180, 45.0, false), clipped];
        let why = chosen(&mut time_sub(&[]), Some(&sky), &frames).why;
        assert!(
            why.starts_with(
                "3m is the longest sub that does not clip the target (its peak is 45.0 e⁻/s, \
                 measured on 1 of tonight's frames; it clipped a sub of 5m tonight)"
            ),
            "{why}"
        );
    }

    #[test]
    fn a_sub_in_use_that_clipped_is_left_at_once_and_the_shortest_when_all_did() {
        let sky = frame_sky(None, 0.2);
        // 180 s would be kept: 120 s swamp the read noise 14 times, but
        // clipped.
        let frames = [showing(180, 50.0, false), showing(120, 100.0, true)];
        let found = chosen(&mut time_sub(&[]), Some(&sky), &frames);
        assert_eq!(
            (found.length, found.chosen_by),
            (secs(60), ChosenBy::UsableWell)
        );
        let found = chosen(&mut time_sub(&[]), Some(&sky), &[showing(30, 500.0, true)]);
        assert_eq!(
            (found.length, found.chosen_by),
            (secs(30), ChosenBy::ShortestSub)
        );
    }

    #[test]
    fn frames_as_long_that_did_not_clip_outvote_one_that_did() {
        let clipped = showing(300, 44.0, true);
        for (length, count, taken) in [
            (300, 8, 180),
            (300, 9, 720),
            // Longer ones say as much of 300 s, and shorter ones nothing.
            (480, 9, 720),
            (180, 9, 180),
        ] {
            let mut frames = vec![showing(length, 20.0, false); count];
            frames.push(clipped.clone());
            assert_eq!(after(&frames), taken, "{count} of {length} s");
        }
    }

    #[test]
    fn a_trail_across_a_target_too_faint_to_show_is_outvoted() {
        let trail = showing(720, 60.0, true);
        for (lost, taken) in [(8, 480), (9, 720), (20, 720)] {
            let mut frames = vec![showing(720, 0.0, false); lost];
            frames.push(trail.clone());
            assert_eq!(after(&frames), taken, "{lost}");
        }
        // One that did not clip would hold the target from a longer sub.
        let mut frames = vec![showing(60, 0.0, false); 9];
        frames.push(showing(60, 300.0, false));
        assert_eq!(after(&frames), 720);
    }

    #[test]
    fn a_choice_goes_on_the_wire_without_its_length() {
        let chosen = TimeSub::of(&time_goal()).unwrap().chosen;
        let wire = serde_json::to_value(&chosen).unwrap();
        assert_eq!(wire["chosen_by"], "fallback_sub");
        assert!(wire["swamp_factor"].is_null());
        assert!(wire.get("length").is_none(), "{wire}");
    }

    /// The sub of a time goal with a `fallback_sub` of 5 minutes on a
    /// camera whose ladder is `ladder` seconds, of a target the catalogue
    /// says collects `peak` e⁻/s.
    pub fn catalogued(ladder: &[u64], peak: f64) -> TimeSub {
        let highlight = serde_json::from_value(serde_json::json!({
            "unique_id": "cam-1", "target": "m31", "filter": "L", "readout_mode": "High Gain",
            "gain": 56, "offset": 30, "binning": "1x1", "peak_e_per_s": peak,
            "basis": "catalogue"
        }))
        .unwrap();
        let mut sub = TimeSub::of(&time_goal()).unwrap();
        let band = SwampBand::default();
        let ladder: Vec<Duration> = ladder.iter().copied().map(secs).collect();
        sub.choose_from(Rungs::of(
            &ladder,
            &time_goal(),
            &[],
            band,
            Some(PublishedHighlight::Own(highlight)),
        ));
        sub
    }
}
