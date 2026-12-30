//! What moonlight costs a goal, by the published sky model (rp.md § Moon
//! Avoidance, The model form).
//!
//! [`FrameSky`] is what the publication knows of a goal's next frame, and
//! [`FrameSky::time_factor`] how many times longer that frame must
//! integrate under the Moon than without it. [`PublishedSky`] looks the
//! figures up for the camera of a call's train, once per call at the tool
//! boundary, so the decision itself reads plain values.
//! [`ReferenceCosts`] is the one figure per filter that orders the goals
//! the Moon allows.

use std::collections::BTreeMap;
use std::time::Duration;

use jiff::Timestamp;
use rp_ephemeris::{AltAz, Ephemeris, IcrsCoord, MoonInfo, Site};
use rp_exposure_model::{CameraMode, DarkLevel, FilterSky, ModeKey, SkyGeometry};

use super::brightness::looks;
use super::decision::{ExposureSpec, PlannerTarget};
use super::live_sky::{LightFrame, SkyCorrection};
use super::progress::filter_key;
use super::sub_length::{Rungs, SwampBand};
use crate::config::{MaxTimeFactor, MoonAvoidanceConfig};
use crate::exposure_model::{CameraIdentity, NamedSettings, NoCameraMode, PublishedExposureModel};

/// How many times longer a frame must integrate under the Moon for the
/// signal-to-noise it reaches with the Moon down: finite, 1 or more.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd)]
pub struct TimeFactor(f64);

impl TimeFactor {
    /// The factor of a frame that collects `moon` electrons of moonlight
    /// over a noise of `variance` without it, both in one output pixel;
    /// `None` when that is no number, as for moonlight over no noise at
    /// all.
    pub(super) fn of(moon: f64, variance: f64) -> Option<Self> {
        if moon == 0.0 {
            return Some(Self(1.0));
        }
        Some(moon / variance + 1.0)
            .filter(|factor| factor.is_finite() && *factor >= 1.0)
            .map(Self)
    }

    /// The factor as a plain number.
    #[must_use]
    pub const fn get(self) -> f64 {
        self.0
    }

    /// Whether a goal that costs this much is within `budget`.
    #[must_use]
    pub fn is_within(self, budget: MaxTimeFactor) -> bool {
        self.0 <= budget.value()
    }
}

/// What the published model knows of the frames of a goal: its filter's
/// sky, the dark level under it and its camera mode; and what tonight's
/// frames say of that sky.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameSky {
    pub filter: FilterSky,
    /// Per output pixel in `mode`, at airmass 1.
    pub dark_level: DarkLevel,
    /// The mode `dark_level` was measured in, when it is another.
    pub measured_in: Option<ModeKey>,
    /// The camera mode the goal's frames are taken in.
    pub mode: CameraMode,
    /// Tonight's correction, where a frame of the goal gives one (rp.md
    /// § Moon Avoidance, Tonight's sky).
    pub correction: Option<SkyCorrection>,
}

impl FrameSky {
    /// What moonlight costs a frame of `exposure` at `geometry`:
    /// `(dark + moon + RN²) / (dark + RN²)` in electrons in one output
    /// pixel. `None` when the model cannot say: the Moon is up and the
    /// filter has no moonlight scale.
    #[must_use]
    pub fn time_factor(&self, exposure: Duration, geometry: &SkyGeometry) -> Option<TimeFactor> {
        self.pass_sky(geometry)
            .ok()?
            .time_factor(exposure, self.mode.read_noise_e)
    }
}

/// Why the published model knows nothing of a goal's frames, which leaves
/// the goal to its rule and a time goal to its `fallback_sub`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NoFrameSky {
    #[error(transparent)]
    CameraMode(#[from] NoCameraMode),
    #[error("the publication holds no sky of the filter")]
    Filter,
    #[error("the publication holds no dark level of the filter")]
    DarkLevel,
}

/// Whose dark level a frame stands on.
#[derive(Debug, Clone, Copy)]
enum LevelOf<'a> {
    /// The target's own, else the typical one.
    Target(&'a str),
    /// The filter's typical one.
    Typical,
}

/// The published model as one call of the planner reads it: for one
/// camera, its ladder, the configured budgets and the band a sub's swamp
/// factor is held in.
#[derive(Debug)]
pub struct PublishedSky<'a> {
    pub model: &'a PublishedExposureModel,
    /// The camera's id in the config, which its frames' documents carry.
    pub camera_id: &'a str,
    pub camera: CameraIdentity,
    /// The camera's `dark_exposures`.
    pub ladder: &'a [Duration],
    pub band: SwampBand,
    pub rules: Option<&'a MoonAvoidanceConfig>,
}

impl PublishedSky<'_> {
    /// `target` as the decision sees it. Each time goal, and each goal
    /// whose filter has a budget, carries what the model knows of its
    /// frames, and a time goal what its subs are chosen from.
    ///
    /// A mosaic as a whole stands on the typical dark level, whatever is
    /// published under its slug: its panels do until each has a level of
    /// its own, and the forecast then agrees with the call (rp.md § The
    /// Night, A mosaic).
    #[must_use]
    pub fn view(&self, target: &rp_targets::Target) -> PlannerTarget {
        let mut view = PlannerTarget::from(target);
        let level_of = if target.mosaic.is_some() {
            LevelOf::Typical
        } else {
            LevelOf::Target(target.slug.as_str())
        };
        for (entry, goal) in view.exposures.iter_mut().zip(&target.goals) {
            let filter = entry.filter.as_deref();
            let budget = self.has_budget(filter);
            if !budget && entry.sub.is_none() {
                continue;
            }
            let found = self.frame_sky(level_of, entry);
            if budget {
                log_judge(&view.slug, filter, &found);
            }
            if let Some(sub) = &mut entry.sub {
                sub.choose_from(found.as_ref().map_err(|e| e.clone().into()).and_then(
                    |sky: &FrameSky| {
                        let highlight = self.model.highlight(
                            &self.camera,
                            &target.slug,
                            filter,
                            &sky.mode.key(),
                        );
                        Rungs::of(self.ladder, goal, &target.goals, self.band, highlight)
                    },
                ));
            }
            entry.sky = found.ok();
        }
        view
    }

    /// Give each goal of `target` what `frames`, the target's of tonight,
    /// make of its sky at `now`, and each time goal the sub its next pass
    /// takes under it.
    pub fn with_tonight(
        &self,
        target: &mut PlannerTarget,
        frames: &[LightFrame],
        eph: &impl Ephemeris,
        site: &Site,
        now: Timestamp,
    ) {
        let coord = target.coord.into();
        let geometry = SkyGeometry::at(eph, site, coord, now).ok();
        for entry in &mut target.exposures {
            let filter = entry.filter.as_deref();
            let Some(sky) = &mut entry.sky else { continue };
            sky.correction = sky.correction(eph, site, coord, filter, frames, now);
            if let Some(correction) = &sky.correction {
                tracing::debug!(
                    target = %target.slug,
                    filter = filter.unwrap_or(""),
                    ratio = correction.ratio.get(),
                    measured_e_per_s = correction.measured.get(),
                    predicted_e_per_s = correction.predicted.get(),
                    frame_ended = %correction.frame_ended,
                    document_id = correction.document_id.as_deref(),
                    dark_level = ?sky.dark_level.basis,
                    "tonight's newest measured frame of the goal corrects its predicted sky"
                );
            }
            let taken = sky
                .frames_of(filter, frames)
                .filter(|frame| frame.started <= now);
            let current = entry.sub.as_ref().and_then(|sub| sub.current(taken));
            // A peak over the sky is one in every mode at the binning.
            let key = filter_key(filter);
            let binning = sky.mode.binning;
            let alike = frames.iter().filter(|frame| {
                frame.filter == key && frame.mode.binning == binning && frame.started <= now
            });
            let looks = looks(alike, |mode| self.model.camera_mode_at(&self.camera, mode));
            entry.choose_sub(geometry.as_ref(), &looks, current);
        }
    }

    fn has_budget(&self, filter: Option<&str>) -> bool {
        self.rules
            .and_then(|rules| rules.rule_for(filter))
            .is_some_and(|(rule, _)| rule.max_time_factor.is_some())
    }

    fn frame_sky(
        &self,
        level_of: LevelOf<'_>,
        entry: &ExposureSpec,
    ) -> Result<FrameSky, NoFrameSky> {
        let filter = entry.filter.as_deref();
        let mode = self.model.camera_mode(
            &self.camera,
            &NamedSettings {
                readout_mode: entry.readout_mode.as_deref(),
                gain: entry.gain,
                offset: entry.offset,
                binning: entry.binning,
            },
        )?;
        let sky = self
            .model
            .sky_filter(&self.camera, filter)
            .ok_or(NoFrameSky::Filter)?;
        let key = mode.key();
        let target = match level_of {
            LevelOf::Target(slug) => Some(slug),
            LevelOf::Typical => None,
        };
        let dark = self
            .model
            .dark_level(&self.camera, target, filter, &key)
            .ok_or(NoFrameSky::DarkLevel)?;
        Ok(FrameSky {
            filter: sky,
            dark_level: dark.level,
            measured_in: dark.measured_in,
            mode,
            correction: None,
        })
    }

    /// The reference cost of each filter in play: those of `goals`, in the
    /// store's order and none of a target that opts out, and `plan_less`,
    /// the one a plan-less candidate is judged by (`""` unfiltered).
    /// `None`, saying why, when one of them has none or no rule carries a
    /// budget, and every goal is then ordered by its rule.
    #[must_use]
    pub fn reference_costs(
        &self,
        goals: &[ExposureSpec],
        plan_less: Option<&str>,
    ) -> Option<ReferenceCosts> {
        let rules = self.rules.filter(|rules| rules.has_a_budget())?;
        let costs = reference_costs(rules, goals, plan_less, |entry| {
            self.frame_sky(LevelOf::Typical, entry).ok()
        });
        match costs {
            Ok(costs) => {
                tracing::debug!(
                    ?costs,
                    "the goals are ordered by their filters' reference costs"
                );
                Some(costs)
            }
            Err(filters) => {
                tracing::debug!(
                    ?filters,
                    "these filters have no reference cost; the goals are ordered by the separation their rules require"
                );
                None
            }
        }
    }
}

/// The `debug!` line for a goal with a budget the model cannot judge, or
/// not while the Moon is up.
fn log_judge(target: &str, filter: Option<&str>, found: &Result<FrameSky, NoFrameSky>) {
    let filter = filter.unwrap_or("");
    match found {
        Ok(sky) if sky.filter.scale_e_per_s_per_nl.is_none() => tracing::debug!(
            target,
            filter,
            "the published model has no moonlight scale for the filter; its rule judges the goal while the Moon is up"
        ),
        Ok(_) => {}
        Err(reason) => tracing::debug!(
            target,
            filter,
            %reason,
            "the published model cannot judge the goal against the Moon; its rule does"
        ),
    }
}

/// What each filter in play costs under the reference Moon (rp.md § Moon
/// Avoidance, What the planner does with it).
///
/// It holds a figure for every filter in play or does not exist: factors
/// do not compare with a rule's degrees.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReferenceCosts {
    by_filter: BTreeMap<String, TimeFactor>,
}

impl ReferenceCosts {
    /// The reference cost of `filter` (`None` or `""` unfiltered).
    #[must_use]
    pub fn of(&self, filter: Option<&str>) -> Option<TimeFactor> {
        self.by_filter.get(filter.unwrap_or("")).copied()
    }
}

/// The reference Moon: full, 60° from a target at the zenith, and so 30°
/// up. The target's airmass is then 1, where a dark level is given.
fn reference_geometry() -> Option<SkyGeometry> {
    let at = |altitude_degrees| AltAz {
        altitude_degrees,
        azimuth_degrees: 0.0,
    };
    let moon = MoonInfo {
        // The cost reads the Moon's altitude, separation and elongation.
        coords: IcrsCoord {
            ra_hours: 0.0,
            dec_degrees: 0.0,
        },
        alt_az: at(30.0),
        phase_degrees: 180.0,
        illumination_fraction: 1.0,
    };
    SkyGeometry::from_positions(at(90.0), &moon, 60.0).ok()
}

/// [`PublishedSky::reference_costs`], with `typical` answering what is
/// known of a goal's frames on its filter's typical dark level; the
/// filters without a figure when there are any.
fn reference_costs(
    rules: &MoonAvoidanceConfig,
    goals: &[ExposureSpec],
    plan_less: Option<&str>,
    typical: impl Fn(&ExposureSpec) -> Option<FrameSky>,
) -> Result<ReferenceCosts, Vec<String>> {
    // Per filter, each kind of frame its goals take and how many take it.
    let mut frames: BTreeMap<String, Vec<(&ExposureSpec, usize)>> = BTreeMap::new();
    for goal in goals {
        let of_filter = frames
            .entry(filter_key(goal.filter.as_deref()))
            .or_default();
        match of_filter
            .iter_mut()
            .find(|(frame, _)| same_frame(frame, goal))
        {
            Some((_, uses)) => *uses = uses.saturating_add(1),
            None => of_filter.push((goal, 1)),
        }
    }
    if let Some(filter) = plan_less {
        frames.entry(filter.to_string()).or_default();
    }
    let geometry = reference_geometry();
    let mut costs = ReferenceCosts::default();
    let mut without = Vec::new();
    for (filter, uses) in frames {
        let Some((rule, _)) = rules
            .rule_for(Some(&filter))
            .filter(|(rule, _)| !rule.holds_nothing())
        else {
            continue;
        };
        let cost = most_used(&uses)
            .filter(|_| rule.max_time_factor.is_some())
            .and_then(|frame| {
                typical(frame)?.time_factor(frame.frame_length(), geometry.as_ref()?)
            });
        match cost {
            Some(cost) => {
                costs.by_filter.insert(filter, cost);
            }
            None => without.push(filter),
        }
    }
    if without.is_empty() {
        Ok(costs)
    } else {
        Err(without)
    }
}

/// Whether two goals take the same frames but for their filter.
fn same_frame(a: &ExposureSpec, b: &ExposureSpec) -> bool {
    a.frame_length() == b.frame_length()
        && a.binning == b.binning
        && a.readout_mode == b.readout_mode
        && a.gain == b.gain
        && a.offset == b.offset
}

/// The frame most goals take, the first of those that tie.
fn most_used<'a>(uses: &[(&'a ExposureSpec, usize)]) -> Option<&'a ExposureSpec> {
    uses.iter()
        .fold(
            None,
            |best: Option<(&ExposureSpec, usize)>, frame| match best {
                Some((_, most)) if most >= frame.1 => best,
                _ => Some(*frame),
            },
        )
        .map(|(frame, _)| frame)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
pub(crate) mod tests {
    use rp_exposure_model::{
        AirmassTerm, DarkLevelBasis, ElectronsPerSecond, Extinction, MoonlightScale,
    };
    use rp_targets::Binning;

    use super::*;
    use crate::planner::sub_length::ChosenBy;

    const FIVE_MINUTES: Duration = Duration::from_mins(5);

    /// Bias 500 ADU, half an electron an ADU, a read noise of 1.3 e⁻.
    #[must_use]
    pub fn camera_mode() -> CameraMode {
        serde_json::from_value(serde_json::json!({
            "unique_id": "cam-1", "driver_version": "0.1.0", "readout_mode": "High Gain",
            "gain": 56, "offset": 30, "binning": "1x1", "bias_adu": 500.0,
            "conversion_gain_e_per_adu": 0.5, "read_noise_e": 1.3,
            "usable_well_e": 21900.0, "measured_at": "2026-01-02T10:00:00Z"
        }))
        .unwrap()
    }

    /// A filter's frames on a typical dark level, at 1x1 and a read noise
    /// of 1.3 e⁻.
    pub fn frame_sky(scale: Option<f64>, dark: f64) -> FrameSky {
        FrameSky {
            filter: FilterSky {
                scale_e_per_s_per_nl: scale.map(|s| MoonlightScale::try_from(s).unwrap()),
                extinction_mag_per_airmass: Extinction::try_from(0.061).unwrap(),
                airmass_term: AirmassTerm::try_from(0.37).unwrap(),
                frames: 380,
                moonlit_frames: 189,
                unique_id: "cam-1".to_owned(),
                filter: Some("L".to_owned()),
                fitted_at: jiff::Timestamp::UNIX_EPOCH,
            },
            dark_level: DarkLevel {
                rate: ElectronsPerSecond::try_from(dark).unwrap(),
                basis: DarkLevelBasis::Typical { targets: 6 },
            },
            mode: camera_mode(),
            measured_in: None,
            correction: None,
        }
    }

    impl ReferenceCosts {
        /// The figures given.
        #[must_use]
        pub fn for_test(costs: &[(&str, f64)]) -> Self {
            Self {
                by_filter: costs
                    .iter()
                    .map(|(filter, cost)| ((*filter).to_owned(), TimeFactor(*cost)))
                    .collect(),
            }
        }
    }

    /// Luminance's sky of the study, and Ha's.
    pub fn luminance() -> FrameSky {
        frame_sky(Some(0.018), 0.65)
    }

    pub fn hydrogen() -> FrameSky {
        frame_sky(Some(0.0001), 0.017)
    }

    fn goal(filter: &str, secs: u32) -> ExposureSpec {
        ExposureSpec {
            filter: Some(filter.to_owned()),
            duration_secs: f64::from(secs),
            binning: Binning { x: 1, y: 1 },
            readout_mode: None,
            gain: None,
            offset: None,
            ask: None,
            sky: None,
            sub: None,
        }
    }

    fn rules(json: serde_json::Value) -> MoonAvoidanceConfig {
        serde_json::from_value(json).unwrap()
    }

    fn budgeted() -> MoonAvoidanceConfig {
        rules(serde_json::json!({
            "default": {"distance_degrees": 120, "width_days": 14, "max_time_factor": 3}
        }))
    }

    /// The study's sky by filter: Ha faint and narrow, the rest broad.
    fn typical(entry: &ExposureSpec) -> Option<FrameSky> {
        match entry.filter.as_deref() {
            Some("Ha") => Some(hydrogen()),
            Some("Unpublished") => None,
            _ => Some(luminance()),
        }
    }

    fn factor(sky: &FrameSky, exposure: Duration) -> f64 {
        sky.time_factor(exposure, &reference_geometry().unwrap())
            .unwrap()
            .get()
    }

    #[test]
    fn the_reference_moon_costs_luminance_some_fourteen_times_and_ha_three() {
        let l = factor(&luminance(), FIVE_MINUTES);
        assert!((l - 14.5).abs() < 0.1, "{l}");
        let ha = factor(&hydrogen(), FIVE_MINUTES);
        assert!((ha - 3.2).abs() < 0.1, "{ha}");
    }

    #[test]
    fn the_cost_is_the_ratio_of_the_noise_variances_in_electrons() {
        let sky = hydrogen();
        let geometry = reference_geometry().unwrap();
        let moon = sky
            .filter
            .rate(sky.dark_level.rate, sky.mode.binning, &geometry)
            .unwrap()
            .moonlight
            .get();
        // 300 s of the dark level at airmass 1, and the read noise once.
        let dark = 0.017f64.mul_add(300.0, 1.3 * 1.3);
        let expected = moon.mul_add(300.0, dark) / dark;
        assert!((factor(&sky, FIVE_MINUTES) - expected).abs() < 1e-9);
    }

    #[test]
    fn read_noise_shares_the_cost_so_a_short_frame_costs_less() {
        let sky = hydrogen();
        assert!(factor(&sky, Duration::from_secs(10)) < factor(&sky, FIVE_MINUTES));
    }

    #[test]
    fn a_brighter_dark_level_costs_less() {
        let bright = frame_sky(Some(0.018), 6.5);
        assert!(factor(&bright, FIVE_MINUTES) < factor(&luminance(), FIVE_MINUTES));
    }

    #[test]
    fn without_a_moonlight_scale_there_is_no_cost_under_the_moon() {
        assert_eq!(
            frame_sky(None, 0.65).time_factor(FIVE_MINUTES, &reference_geometry().unwrap()),
            None
        );
    }

    #[test]
    fn no_moonlight_costs_nothing_and_moonlight_over_no_noise_is_no_cost() {
        assert_eq!(TimeFactor::of(0.0, 0.0), Some(TimeFactor(1.0)));
        assert_eq!(TimeFactor::of(3.0, 1.5), Some(TimeFactor(3.0)));
        assert_eq!(TimeFactor::of(1.0, 0.0), None);
        assert_eq!(TimeFactor::of(f64::NAN, 1.0), None);
    }

    #[test]
    fn a_cost_equal_to_the_budget_is_within_it() {
        let budget = MaxTimeFactor::try_from(3.0).unwrap();
        assert!(TimeFactor(3.0).is_within(budget));
        assert!(!TimeFactor(3.001).is_within(budget));
    }

    #[test]
    fn the_frame_most_goals_take_stands_for_the_filter() {
        let (short, long) = (goal("L", 60), goal("L", 300));
        let most = |goals: &[ExposureSpec]| {
            let costs = reference_costs(&budgeted(), goals, None, typical).unwrap();
            costs.of(Some("L")).unwrap().get()
        };
        let of_short = factor(&luminance(), Duration::from_mins(1));
        let of_long = factor(&luminance(), FIVE_MINUTES);
        assert_eq!(most(&[short.clone(), long.clone(), long.clone()]), of_long);
        assert_eq!(most(&[short.clone(), long.clone()]), of_short);
        assert_eq!(most(&[long, short]), of_long);
    }

    #[test]
    fn frames_of_different_camera_settings_are_different_frames() {
        let base = goal("L", 300);
        let mut others = vec![base.clone(); 4];
        others[0].binning = Binning { x: 2, y: 2 };
        others[1].readout_mode = Some("High Gain".to_owned());
        others[2].gain = Some(56);
        others[3].offset = Some(30);
        for other in others {
            assert!(!same_frame(&base, &other), "{other:?}");
        }
        assert!(same_frame(&base, &goal("Ha", 300)));
    }

    #[test]
    fn a_filter_in_play_without_a_cost_leaves_none_to_any() {
        assert_eq!(
            reference_costs(
                &budgeted(),
                &[goal("L", 300), goal("Unpublished", 300)],
                None,
                typical
            ),
            Err(vec!["Unpublished".to_owned()])
        );
    }

    #[test]
    fn a_rule_without_a_budget_in_play_leaves_the_order_to_the_rules() {
        let mixed = rules(serde_json::json!({
            "default": {"distance_degrees": 120, "width_days": 14, "max_time_factor": 3},
            "filters": {"Ha": {"distance_degrees": 60, "width_days": 7}}
        }));
        let l = goal("L", 300);
        reference_costs(&mixed, std::slice::from_ref(&l), None, typical).unwrap();
        assert_eq!(
            reference_costs(&mixed, &[l, goal("Ha", 300)], None, typical),
            Err(vec!["Ha".to_owned()])
        );
    }

    #[test]
    fn a_filter_nothing_can_hold_back_needs_no_cost() {
        let exempt = rules(serde_json::json!({
            "default": {"distance_degrees": 120, "width_days": 14, "max_time_factor": 3},
            "filters": {"Unpublished": {"distance_degrees": 0, "width_days": 7}}
        }));
        let costs = reference_costs(
            &exempt,
            &[goal("L", 300), goal("Unpublished", 300)],
            None,
            typical,
        )
        .unwrap();
        assert_eq!(costs.of(Some("Unpublished")), None);
        costs.of(Some("L")).unwrap();
    }

    #[test]
    fn a_plan_less_candidates_filter_is_in_play_and_takes_the_goals_frame() {
        let l = goal("L", 300);
        reference_costs(&budgeted(), std::slice::from_ref(&l), Some("L"), typical).unwrap();
        assert_eq!(
            reference_costs(&budgeted(), &[l], Some("Ha"), typical),
            Err(vec!["Ha".to_owned()])
        );
    }

    /// A publication of one mode of camera `cam-1`, Ha's sky with a
    /// typical dark level and `m-31`'s own, and OIII's sky without one.
    async fn publication(dir: &std::path::Path) -> PublishedExposureModel {
        publish(dir, published_document()).await
    }

    pub async fn publish(
        dir: &std::path::Path,
        document: serde_json::Value,
    ) -> PublishedExposureModel {
        let model = serde_json::from_value(document).unwrap();
        let published = PublishedExposureModel::load(dir);
        published
            .publish(model, "2026-01-02T12:00:00Z".parse().unwrap())
            .await
            .unwrap();
        published
    }

    pub fn published_document() -> serde_json::Value {
        let fitted_at = "2026-01-02T10:00:00Z";
        let mode = |mut entry: serde_json::Value| {
            for (field, value) in [
                ("unique_id", serde_json::json!("cam-1")),
                ("readout_mode", serde_json::json!("High Gain")),
                ("gain", serde_json::json!(56)),
                ("offset", serde_json::json!(30)),
                ("binning", serde_json::json!("1x1")),
            ] {
                entry[field] = value;
            }
            entry
        };
        let sky = |filter: &str| {
            serde_json::json!({
                "unique_id": "cam-1", "filter": filter, "scale_e_per_s_per_nl": 0.0001,
                "extinction_mag_per_airmass": 0.061, "airmass_term": 0.37,
                "frames": 380, "moonlit_frames": 189, "fitted_at": fitted_at
            })
        };
        serde_json::json!({
            "fitted_at": fitted_at,
            "camera_modes": [mode(serde_json::json!({
                "driver_version": "0.1.0", "bias_adu": 487.3,
                "conversion_gain_e_per_adu": 0.337, "read_noise_e": 1.3,
                "usable_well_e": 21900.0, "measured_at": fitted_at
            }))],
            "sky_filters": [sky("Ha"), sky("OIII")],
            "typical_dark_levels": [mode(serde_json::json!({
                "filter": "Ha", "rate_e_per_s": 0.017, "targets": 6
            }))],
            "target_dark_levels": [mode(serde_json::json!({
                "target": "m-31", "filter": "Ha", "rate_e_per_s": 0.028, "frames": 41
            }))]
        })
    }

    #[tokio::test]
    async fn a_goals_frames_are_known_by_their_mode_filter_and_dark_level() {
        let dir = tempfile::tempdir().unwrap();
        let model = publication(dir.path()).await;
        let rules = budgeted();
        let published = PublishedSky {
            model: &model,
            camera_id: "main-cam",
            camera: CameraIdentity {
                unique_id: Some("cam-1".to_owned()),
                driver_version: None,
            },
            ladder: &[],
            band: SwampBand::default(),
            rules: Some(&rules),
        };
        let known = |level_of, filter: &str| published.frame_sky(level_of, &goal(filter, 300));

        let own = known(LevelOf::Target("m-31"), "Ha").unwrap();
        assert_eq!(own.dark_level.basis, DarkLevelBasis::Target { frames: 41 });
        assert_eq!(own.mode.read_noise_e.get(), 1.3);
        for level_of in [LevelOf::Target("m-42"), LevelOf::Typical] {
            let typical = known(level_of, "Ha").unwrap();
            assert_eq!(
                typical.dark_level.basis,
                DarkLevelBasis::Typical { targets: 6 }
            );
        }
        assert_eq!(known(LevelOf::Typical, "Red"), Err(NoFrameSky::Filter));
        assert_eq!(known(LevelOf::Typical, "OIII"), Err(NoFrameSky::DarkLevel));
        let binned = ExposureSpec {
            binning: Binning { x: 2, y: 2 },
            ..goal("Ha", 300)
        };
        assert_eq!(
            published.frame_sky(LevelOf::Typical, &binned),
            Err(NoFrameSky::CameraMode(NoCameraMode::None))
        );
    }

    /// A target of M 31's name with a time goal in Ha and a fixed one
    /// each in Ha and OIII.
    pub fn planned() -> rp_targets::Target {
        let goals = serde_json::json!([
            {"filter": "Ha", "binning": "1x1", "integration": "6h", "fallback_sub": "5m"},
            {"filter": "Ha", "binning": "1x1", "exposure_duration": "2m", "desired_count": 5},
            {"filter": "OIII", "binning": "1x1", "integration": "6h", "fallback_sub": "5m"}
        ]);
        let mut target = crate::planner::progress_scan::tests::sample_target();
        target.slug = rp_targets::TargetSlug::new("m-31").unwrap();
        target.goals = serde_json::from_value(goals).unwrap();
        target
    }

    /// The grid of two panels a single target grows into.
    pub fn grown() -> rp_targets::Mosaic {
        serde_json::from_value(serde_json::json!({
            "train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15,
            "numbers": [1, 2], "anchor": 1
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn without_a_budget_only_the_time_goals_get_a_sky() {
        let dir = tempfile::tempdir().unwrap();
        let model = publication(dir.path()).await;
        let unbudgeted = rules(serde_json::json!({
            "default": {"distance_degrees": 120, "width_days": 14}
        }));
        let budgeted = budgeted();
        for (rules, known) in [
            (None, [true, false, false]),
            (Some(&unbudgeted), [true, false, false]),
            (Some(&budgeted), [true, true, false]),
        ] {
            let published = PublishedSky {
                model: &model,
                camera_id: "main-cam",
                camera: CameraIdentity {
                    unique_id: Some("cam-1".to_owned()),
                    driver_version: None,
                },
                ladder: &[Duration::from_mins(2), Duration::from_mins(8)],
                band: SwampBand::default(),
                rules,
            };
            let view = published.view(&planned());
            let skies: Vec<bool> = view.exposures.iter().map(|e| e.sky.is_some()).collect();
            assert_eq!(skies, known);
            let costs = published.reference_costs(&view.exposures, None);
            // OIII has a budget and no dark level, so none has a cost.
            assert_eq!(costs, None);
        }
    }

    #[tokio::test]
    async fn a_time_goal_the_model_covers_takes_the_sub_its_sky_asks_for() {
        let dir = tempfile::tempdir().unwrap();
        let model = publication(dir.path()).await;
        let published = PublishedSky {
            model: &model,
            camera_id: "main-cam",
            camera: CameraIdentity {
                unique_id: Some("cam-1".to_owned()),
                driver_version: None,
            },
            ladder: &[Duration::from_mins(2), Duration::from_mins(8)],
            band: SwampBand::default(),
            rules: None,
        };
        let mut target = published.view(&planned());
        let now: jiff::Timestamp = "2026-01-18T00:00:00Z".parse().unwrap();
        target.coord = rp_targets::IcrsCoord::try_new(8.0, 51.0).unwrap();
        let frame = LightFrame {
            filter: "Ha".to_owned(),
            background: None,
            ..crate::planner::live_sky::tests::light(
                now.checked_sub(jiff::SignedDuration::from_mins(9)).unwrap(),
                Duration::from_mins(5),
                None,
            )
        };
        let measured = LightFrame {
            highlight: Some(crate::planner::brightness::FrameHighlight::NothingToMeasure),
            background: Some(rp_exposure_model::Adu::try_from(500.0).unwrap()),
            ..frame.clone()
        };
        let eph = rp_ephemeris::ErfarsEphemeris::new();
        let site = Site::new(51.0786, -0.2944).unwrap();
        for (frames, secs) in [
            (&[][..], 300.0),
            (&[frame][..], 300.0),
            (&[measured][..], 480.0),
        ] {
            published.with_tonight(&mut target, frames, &eph, &site, now);
            let taken: Vec<f64> = target.exposures.iter().map(|e| e.duration_secs).collect();
            assert_eq!(taken, [secs, 120.0, 300.0]);
        }
    }

    /// `m-31` was a single target before it grew, ten times as bright as
    /// the typical sky: enough to bring Ha's cost within the budget of 3
    /// and its sub from 20 minutes to 2.
    #[tokio::test]
    async fn a_whole_mosaic_is_judged_on_the_typical_dark_level_as_its_panels_are() {
        let mut document = published_document();
        document["target_dark_levels"][0]["rate_e_per_s"] = serde_json::json!(0.17);
        let mut highlight = document["target_dark_levels"][0].clone();
        highlight.as_object_mut().unwrap().remove("rate_e_per_s");
        highlight["peak_e_per_s"] = serde_json::json!(1.0);
        highlight["basis"] = serde_json::json!("measured");
        highlight["at_least"] = serde_json::json!(false);
        document["target_highlights"] = serde_json::json!([highlight]);
        let dir = tempfile::tempdir().unwrap();
        let model = publish(dir.path(), document).await;
        let rules = budgeted();
        let published = PublishedSky {
            model: &model,
            camera_id: "main-cam",
            camera: CameraIdentity {
                unique_id: Some("cam-1".to_owned()),
                driver_version: None,
            },
            ladder: &[2, 20].map(Duration::from_mins),
            band: SwampBand::default(),
            rules: Some(&rules),
        };
        let mut single = planned();
        single.goals.truncate(1);
        single.coord = rp_targets::IcrsCoord::try_new(8.0, 51.0).unwrap();
        let mut whole = single.clone();
        whole.mosaic = Some(grown());
        let mut panel = single.clone();
        panel.slug = single.slug.panel(1);

        let now: jiff::Timestamp = "2026-01-18T00:00:00Z".parse().unwrap();
        let eph = rp_ephemeris::ErfarsEphemeris::new();
        let site = Site::new(51.0786, -0.2944).unwrap();
        for (target, within_budget, minutes) in
            [(single, true, 2), (panel, false, 20), (whole, false, 20)]
        {
            let mut view = published.view(&target);
            published.with_tonight(&mut view, &[], &eph, &site, now);
            let entry = &view.exposures[0];
            let cost = factor(entry.sky.as_ref().unwrap(), FIVE_MINUTES);
            assert_eq!(cost <= 3.0, within_budget, "{}: {cost}", target.slug);
            let chosen = &entry.sub.as_ref().unwrap().chosen;
            assert_eq!(
                chosen.length,
                Duration::from_mins(minutes),
                "{}",
                chosen.why
            );
        }
    }

    /// The goal is of gain 56, and tonight's one frame of its filter was
    /// taken at `gain` and `binning`. It shows 50 e⁻/s.
    #[tokio::test]
    async fn a_frame_in_another_mode_at_the_binning_says_how_bright_the_target_is() {
        let mut document = published_document();
        let mut other = document["camera_modes"][0].clone();
        other["gain"] = serde_json::json!(0);
        document["camera_modes"].as_array_mut().unwrap().push(other);
        let dir = tempfile::tempdir().unwrap();
        let model = publish(dir.path(), document).await;
        let published = PublishedSky {
            model: &model,
            camera_id: "main-cam",
            camera: CameraIdentity {
                unique_id: Some("cam-1".to_owned()),
                driver_version: None,
            },
            ladder: &[2, 5, 8].map(Duration::from_mins),
            band: SwampBand::default(),
            rules: None,
        };
        let mut row = planned();
        row.goals.truncate(1);
        row.goals[0].gain = Some(56);
        row.coord = rp_targets::IcrsCoord::try_new(8.0, 51.0).unwrap();
        let now: jiff::Timestamp = "2026-01-18T00:00:00Z".parse().unwrap();
        let adu = |level: f64| rp_exposure_model::Adu::try_from(level).unwrap();
        let eph = rp_ephemeris::ErfarsEphemeris::new();
        let site = Site::new(51.0786, -0.2944).unwrap();
        // 50 e⁻/s fill the well in 438 s: past 5 minutes and short of 8.
        for (gain, binning) in [(0, "1x1"), (0, "2x2"), (7, "1x1")] {
            let highlight =
                crate::planner::brightness::FrameHighlight::Peak(rp_exposure_model::FramePeak {
                    background: adu(600.0),
                    peak: adu(600.0 + 50.0 * 60.0 / 0.337),
                    footprint_pixels: 40_000,
                    has_full_pixels: false,
                    clip_level: None,
                });
            let mut frame = crate::planner::live_sky::tests::light(
                now.checked_sub(jiff::SignedDuration::from_mins(9)).unwrap(),
                Duration::from_mins(1),
                Some(highlight),
            );
            frame.filter = "Ha".to_owned();
            frame.mode.gain = Some(gain);
            frame.mode.binning = binning.parse().unwrap();
            let mut target = published.view(&row);
            published.with_tonight(&mut target, &[frame], &eph, &site, now);
            let entry = &target.exposures[0];
            // The frame is of the goal's mode in none of them, so no sub is
            // in use.
            let by = entry.sub.as_ref().unwrap().chosen.chosen_by;
            let counts = gain == 0 && binning == "1x1";
            assert_eq!(
                by == ChosenBy::UsableWell,
                counts,
                "{gain} {binning}: {by:?}"
            );
        }
    }

    /// The mosaic's published highlight, its bright neighbour's, allows
    /// the panel 2 minutes. The sky asks for 8.
    #[tokio::test]
    async fn a_panels_own_frames_outrank_the_highlight_it_has_of_its_mosaic() {
        let mut document = published_document();
        let mut highlight = document["typical_dark_levels"][0].clone();
        for (field, value) in [
            ("target", serde_json::json!("m-31")),
            ("peak_e_per_s", serde_json::json!(129.0)),
            ("basis", serde_json::json!("measured")),
            ("frames", serde_json::json!(40)),
            ("at_least", serde_json::json!(false)),
        ] {
            highlight[field] = value;
        }
        let fields = highlight.as_object_mut().unwrap();
        fields.remove("rate_e_per_s");
        fields.remove("targets");
        document["target_highlights"] = serde_json::json!([highlight]);
        let dir = tempfile::tempdir().unwrap();
        let model = publish(dir.path(), document).await;
        let published = PublishedSky {
            model: &model,
            camera_id: "main-cam",
            camera: CameraIdentity {
                unique_id: Some("cam-1".to_owned()),
                driver_version: None,
            },
            ladder: &[2, 5, 8].map(Duration::from_mins),
            band: SwampBand::default(),
            rules: None,
        };
        let mut row = planned();
        row.goals.truncate(1);
        row.coord = rp_targets::IcrsCoord::try_new(8.0, 51.0).unwrap();
        let now: jiff::Timestamp = "2026-01-18T00:00:00Z".parse().unwrap();
        let eph = rp_ephemeris::ErfarsEphemeris::new();
        let site = Site::new(51.0786, -0.2944).unwrap();
        let adu = |level: f64| rp_exposure_model::Adu::try_from(level).unwrap();
        // A minute's frame whose peak is so many electrons a second over
        // its background.
        let shows = |peak: f64| {
            crate::planner::brightness::FrameHighlight::Peak(rp_exposure_model::FramePeak {
                background: adu(490.0),
                peak: adu(490.0 + peak * 60.0 / 0.337),
                footprint_pixels: 40_000,
                has_full_pixels: false,
                clip_level: None,
            })
        };
        for (slug, highlight, minutes) in [
            // What the frame shows and what it is lost in outrank the
            // mosaic's figure; a frame that says nothing leaves it.
            ("m-31--p1", Some(shows(50.0)), 5),
            ("m-31--p1", Some(shows(0.0)), 8),
            ("m-31--p1", None, 2),
            // Of the target's own two figures the larger serves.
            ("m-31", Some(shows(50.0)), 2),
            ("m-31", Some(shows(0.0)), 2),
        ] {
            row.slug = rp_targets::TargetSlug::new(slug).unwrap();
            let mut frame = crate::planner::live_sky::tests::light(
                now.checked_sub(jiff::SignedDuration::from_mins(9)).unwrap(),
                Duration::from_mins(1),
                highlight,
            );
            frame.filter = "Ha".to_owned();
            frame.background = None;
            let mut target = published.view(&row);
            published.with_tonight(&mut target, &[frame], &eph, &site, now);
            let chosen = &target.exposures[0].sub.as_ref().unwrap().chosen;
            assert_eq!(
                chosen.length,
                Duration::from_mins(minutes),
                "{slug}: {}",
                chosen.why
            );
            assert_eq!(
                chosen
                    .why
                    .contains("its peak is 129.0 e⁻/s, the mosaic's, measured on 40 frames"),
                slug == "m-31--p1" && minutes == 2,
                "{slug}: {}",
                chosen.why
            );
        }
    }
}
