use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock};
use rmcp::{tool, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;

use super::super::handler::McpHandler;
use super::super::{tool_error, tool_success};

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ResolveTargetParams {
    pub name: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AltAzParams {
    pub ra: f64,
    pub dec: f64,
    #[serde(default)]
    pub time: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TransitParams {
    pub ra: f64,
    pub dec: f64,
    pub date: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RiseSetParams {
    pub ra: f64,
    pub dec: f64,
    pub date: String,
    pub min_alt_degrees: f64,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct MeridianFlipParams {
    pub ra: f64,
    pub dec: f64,
    #[serde(default)]
    pub time: Option<String>,
    /// One of `"east"`, `"west"`, `"unknown"` (the default when omitted):
    /// the side the mount is on. On `"west"` the answer is the time to the
    /// meridian, `0` once the target has crossed it; on `"east"` the time
    /// to the target's lower culmination; on `"unknown"` the time to the
    /// next meridian crossing.
    #[serde(default = "default_side_of_pier")]
    pub side_of_pier: String,
}

fn default_side_of_pier() -> String {
    "unknown".to_string()
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TimeOnlyParams {
    #[serde(default)]
    pub time: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TwilightParams {
    pub date: String,
    /// One of `"civil"`, `"nautical"`, `"astronomical"`.
    pub kind: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct MoonSeparationParams {
    pub ra: f64,
    pub dec: f64,
    #[serde(default)]
    pub time: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetTargetStatusParams {
    /// Catalog name or alias. Mutually exclusive with `ra`+`dec`.
    #[serde(default)]
    pub target_name: Option<String>,
    /// Direct ICRS RA in decimal hours. Must be paired with `dec`.
    #[serde(default)]
    pub ra: Option<f64>,
    /// Direct ICRS Dec in decimal degrees. Must be paired with `ra`.
    #[serde(default)]
    pub dec: Option<f64>,
    #[serde(default)]
    pub time: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetNextTargetParams {
    #[serde(default)]
    pub time: Option<String>,
    /// The imaging train, for the effective-position-angle fallback
    /// (rp.md § Target Store → Position angle): a recommended target
    /// without its own angle inherits this train's
    /// `default_position_angle_degrees`. Unknown ids are an error;
    /// omitted, the train-default layer is skipped (target value →
    /// 0.0 north-up).
    #[serde(default)]
    pub train_id: Option<String>,
    /// Slug of the target the caller is imaging (rp.md § Decision
    /// Logic): it holds while it stays in the transit tie band, so two
    /// equally transiting targets do not trade places after every
    /// frame. With the Moon below the horizon it holds in the band or
    /// near the zenith, while no target there has a next exposure that
    /// needs a darker sky. Omitted, or a slug that names
    /// no viable active target,
    /// holds nothing — never an error, so a target paused while it is
    /// being imaged is simply left.
    #[serde(default)]
    pub current_target: Option<String>,
    /// Whether the caller acquires `current_target` again before its next
    /// frame, as after a guider that stopped by itself: its window then
    /// carries `planner.acquisition_margin`, and on a mount that reports a
    /// pier side it is not recommended while it would cross the meridian
    /// during that acquisition (rp.md § Decision Logic bullets 1 and 5).
    /// False when omitted; without a `current_target` it says nothing.
    #[serde(default)]
    pub reacquire: bool,
    /// The exposure the caller takes for a target with no goals (rp.md
    /// § Moon Avoidance → Which rule a goal takes): the planner judges a
    /// plan-less target by this filter's Moon rule and by its altitude
    /// floor, at the call's time and at the end of its window, which
    /// holds this exposure (§ Decision Logic bullet 1). Omitted, a
    /// plan-less target takes `moon_avoidance.default`, and its window
    /// holds no exposure.
    #[serde(default)]
    pub fallback_exposure: Option<FallbackExposureParams>,
}

/// `get_next_target`'s `fallback_exposure`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FallbackExposureParams {
    /// The filter name; omitted, null or `""` for unfiltered, which
    /// takes `moon_avoidance.default`.
    #[serde(default)]
    pub filter: Option<String>,
    /// The exposure's length as a humantime string (`"300s"`, `"5m"`),
    /// as `capture` takes it. Omitted, the target's window holds no
    /// exposure: the acquisition margin alone for a target to acquire or
    /// change the filter for, and the call's time alone otherwise.
    #[serde(default)]
    pub duration: Option<String>,
}

impl FallbackExposureParams {
    /// The decision's form, or the message for a duration that is not a
    /// positive humantime duration.
    fn parse(&self) -> Result<crate::planner::moon::FallbackExposure, String> {
        let duration_secs = match self.duration.as_deref() {
            None => None,
            Some(text) => match humantime::parse_duration(text) {
                Ok(d) if !d.is_zero() => Some(d.as_secs_f64()),
                Ok(_) => {
                    return Err(format!(
                        "fallback_exposure.duration {text:?} must be longer than zero"
                    ))
                }
                Err(e) => {
                    return Err(format!(
                        "fallback_exposure.duration {text:?} is not a duration: {e}"
                    ))
                }
            },
        };
        Ok(crate::planner::moon::FallbackExposure {
            filter: self.filter.clone(),
            duration_secs,
        })
    }
}

/// How many frames `list_frames` answers before it breaks off, unless
/// asked otherwise, and the most it takes.
const FRAMES_PER_PAGE: u32 = 1000;
const MOST_FRAMES_PER_PAGE: u32 = 5000;

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListFramesParams {
    /// The imaging train whose light frames are listed (rp.md § Frame
    /// Records). Unknown ids are an error.
    pub train_id: String,
    /// The first night to list, as its `YYYY-MM-DD` night date; the first
    /// there is when omitted.
    #[serde(default)]
    pub first_night: Option<String>,
    /// The last night to list, included; the last there is when omitted.
    #[serde(default)]
    pub last_night: Option<String>,
    /// How many frames to answer before the list breaks off at the end of
    /// a night: 1 to 5000, 1000 when omitted.
    #[serde(default)]
    pub limit: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetFlatsNeededParams {
    /// The imaging train whose lights and flats are read (rp.md §
    /// Tonight's Flats). Unknown ids are an error.
    pub train_id: String,
    /// The flats a filter takes at a light's settings for the light to
    /// count as covered: the `count` the night takes flats with. At
    /// least 1.
    pub count: u32,
    /// The night to read, as its `YYYY-MM-DD` night date: the night a
    /// session belongs to, which the night schedule names to its end
    /// runs. Omitted or null, the night `time` falls in, local noon to
    /// noon.
    #[serde(default)]
    pub night: Option<String>,
    /// The call's time, which names tonight; now when omitted.
    #[serde(default)]
    pub time: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetNightParams {
    /// The night to read, as its `YYYY-MM-DD` night date: local noon to
    /// the next. Omitted or null, the night `time` falls in, or the next
    /// once that night's Sun has risen (rp.md § The Night).
    #[serde(default)]
    pub night: Option<String>,
    /// The call's time, which names tonight; now when omitted.
    #[serde(default)]
    pub time: Option<String>,
    /// The exposure a plan-less target is judged by, as
    /// `get_next_target` takes it; omitted, the Moon's `default` rule
    /// judges such a target.
    #[serde(default)]
    pub fallback_exposure: Option<FallbackExposureParams>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RecordExposureParams {
    /// Slug of an active target-store row — the `target.slug` a
    /// `get_next_target` recommendation carries (a target's slug is its
    /// stable identity).
    pub target: String,
    /// Filter of the completed frame. Omit (or pass `null` / `""`)
    /// for an unfiltered frame.
    #[serde(default)]
    pub filter: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetSessionProgressParams {}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetSiteParams {}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetMeridianStatusParams {
    #[serde(default)]
    pub time: Option<String>,
}

impl McpHandler {
    /// The planner's working set: every active target-store row
    /// projected onto the decision candidate type
    /// ([`crate::planner::decision::PlannerTarget`], identified by the
    /// target's slug). The single source of planner targets:
    /// `get_next_target`, `record_exposure`, `get_session_progress`, and
    /// `get_target_status` all read from here. Returns empty when no
    /// store is configured or the listing fails (logged at `debug!`),
    /// which surfaces as `no_targets_configured` / an unknown-target
    /// error rather than a tool failure.
    async fn active_targets(&self) -> Vec<rp_targets::Target> {
        let Some(store) = self.target_store.as_ref() else {
            return Vec::new();
        };
        match store.list_targets().await {
            Ok(mut targets) => {
                targets.retain(|t| t.active);
                targets
            }
            Err(e) => {
                tracing::debug!(error = %e, "target store list_targets failed; planner sees no targets");
                Vec::new()
            }
        }
    }

    /// Whether a target at `ra_hours` acquired at `time` would cross the
    /// meridian meanwhile, as bullet 5 judges it (rp.md § Decision Logic)
    /// on a mount that changes pier side.
    fn acquisition_would_cross(
        &self,
        site: &rp_ephemeris::Site,
        ra_hours: f64,
        time: jiff::Timestamp,
    ) -> bool {
        use rp_ephemeris::Ephemeris;

        let lst = rp_ephemeris::ErfarsEphemeris::new()
            .sidereal_time(site, time)
            .lst_hours;
        self.meridian_hold.crossed_by_an_acquisition(
            crate::planner::decision::signed_hour_angle(lst, ra_hours),
            self.acquisition_margin,
        )
    }

    /// Bullet 5's hold for a planner call (rp.md § Decision Logic): the
    /// configured `planner.meridian_hold` when the mount reports pier East
    /// or West, read with the same `SideOfPier` call `get_meridian_status`
    /// makes. `None` — one `debug!` line, never an error — on a rig
    /// without a mount, when the mount is not connected, reports no side
    /// (`Unknown`, `NOT_IMPLEMENTED`) or the read fails: nothing then
    /// waits for the meridian, so a mount that never flips loses nothing.
    pub(crate) async fn meridian_hold_for_planner(
        &self,
    ) -> Option<crate::planner::decision::MeridianHold> {
        use ascom_alpaca::api::telescope::PierSide;

        let mount = match self.resolve_mount() {
            Ok((_entry, mount)) => mount,
            Err(reason) => {
                tracing::debug!(%reason, "no mount to read a pier side from; nothing waits for the meridian");
                return None;
            }
        };
        match mount.side_of_pier().await {
            Ok(PierSide::East | PierSide::West) => Some(self.meridian_hold),
            Ok(_) => {
                tracing::debug!("the mount reports no pier side; nothing waits for the meridian");
                None
            }
            Err(e) => {
                tracing::debug!(error = %e, "the mount's pier side could not be read; nothing waits for the meridian");
                None
            }
        }
    }

    /// Every target of the store, pending ones as well as active, in the
    /// store's order (rp.md § The Night). Empty when no store is
    /// configured or the listing fails (logged at `debug!`).
    async fn all_targets(&self) -> Vec<rp_targets::Target> {
        let Some(store) = self.target_store.as_ref() else {
            return Vec::new();
        };
        store.list_targets().await.unwrap_or_else(|e| {
            tracing::debug!(error = %e, "target store list_targets failed; the night holds no targets");
            Vec::new()
        })
    }

    /// Each target's decision view and its counts as the night judges
    /// them (rp.md § The Night): a single target's by its slug, and a
    /// mosaic's at the middle of its grid with, for each goal, its least advanced
    /// panel's counts, so a goal is left while any panel is short of it.
    /// A mosaic whose panels `rp` cannot place keeps its own slug's
    /// counts.
    ///
    /// Each view carries what the published exposure model knows of its
    /// goals' frames, for the camera of the mosaic's train, or of the
    /// rig's only imaging train for a single target.
    async fn night_targets(
        &self,
        targets: &[rp_targets::Target],
    ) -> (
        Vec<crate::planner::decision::PlannerTarget>,
        crate::planner::progress::PlanProgress,
    ) {
        let panels: Vec<Option<Vec<super::mosaics::PanelTarget>>> = targets
            .iter()
            .map(|target| {
                target
                    .mosaic
                    .as_ref()
                    .and_then(|_| self.mosaic_panels(target))
            })
            .collect();
        let scanned: Vec<&rp_targets::Target> = targets
            .iter()
            .zip(&panels)
            .flat_map(|(target, panels)| {
                panels.as_ref().map_or_else(
                    || vec![target],
                    |panels| panels.iter().map(|p| &p.target).collect(),
                )
            })
            .collect();
        let frames = self.scan_frames(&scanned, None).await;
        let mut progress = crate::planner::progress::PlanProgress::default();
        for (target, panels) in targets.iter().zip(&panels) {
            let counts = panels.as_ref().map_or_else(
                || super::mosaics::panel_progress(target, &frames),
                |panels| {
                    (0..target.goals.len())
                        .map(|goal| {
                            panels
                                .iter()
                                .map(|panel| {
                                    super::mosaics::panel_progress(&panel.target, &frames)
                                        .get(goal)
                                        .copied()
                                        .unwrap_or_default()
                                })
                                .min_by_key(|counts| counts.good_integration)
                                .unwrap_or_default()
                        })
                        .collect()
                },
            );
            progress.insert(target.slug.as_str(), counts);
        }
        let singles = self.published_sky(None);
        let views = targets
            .iter()
            .zip(&panels)
            .map(|(target, panels)| {
                let Some(mosaic) = &target.mosaic else {
                    return planner_view(singles.as_ref(), target);
                };
                let published = self.published_sky(Some(mosaic.train_id.as_str()));
                panels.as_ref().map_or_else(
                    || planner_view(published.as_ref(), target),
                    |panels| planner_view(published.as_ref(), &at_grid_middle(target, panels)),
                )
            })
            .collect();
        (views, progress)
    }

    /// The published exposure model for the camera of imaging train
    /// `train_id`, or of the rig's only one when none is named (rp.md
    /// § Moon Avoidance, The model form). `None`, one `debug!` line, when
    /// nothing is published or there is no one camera: every goal is then
    /// judged by its rule, and a time goal takes its `fallback_sub`.
    fn published_sky(
        &self,
        train_id: Option<&str>,
    ) -> Option<crate::planner::moon_cost::PublishedSky<'_>> {
        let Some(model) = self
            .exposure_model
            .as_deref()
            .filter(|model| model.current().is_some())
        else {
            tracing::debug!("no exposure model is published; the Moon rules judge every goal, and time goals take their fallback_sub");
            return None;
        };
        let camera_id = train_id.map_or_else(
            || {
                let mut cameras = self.trains.imaging_cameras();
                cameras.next().filter(|_| cameras.next().is_none())
            },
            |id| self.trains.train(id)?.camera_id(),
        );
        let Some(camera) = camera_id.and_then(|id| self.equipment.find_camera(id)) else {
            tracing::debug!(
                train_id,
                "no one imaging camera to read the exposure model for; the Moon rules judge every goal, and time goals take their fallback_sub"
            );
            return None;
        };
        Some(crate::planner::moon_cost::PublishedSky {
            model,
            camera_id: &camera.id,
            camera: crate::exposure_model::CameraIdentity::of(camera),
            ladder: camera.config.dark_exposures.rungs(),
            band: self.sub_band,
            rules: self.moon_avoidance.as_ref(),
        })
    }

    /// The figures that order the goals of `rows` (rp.md § Moon Avoidance,
    /// What the planner does with it); `None` orders them by their rules.
    /// A mosaic's goals count once, and an opted-out target's not at all.
    fn reference_costs(
        &self,
        published: Option<&crate::planner::moon_cost::PublishedSky<'_>>,
        rows: &[CandidateRow<'_>],
        fallback: Option<&crate::planner::moon::FallbackExposure>,
    ) -> Option<crate::planner::moon_cost::ReferenceCosts> {
        let published = published?;
        let default = self.target_store_defaults.default_scheduling.avoid_moon;
        let held: Vec<crate::planner::decision::PlannerTarget> = rows
            .iter()
            .map(|row| crate::planner::decision::PlannerTarget::from(row.target))
            .filter(|target| target.avoid_moon.or(default).unwrap_or(true))
            .collect();
        let plan_less = held
            .iter()
            .any(|target| target.exposures.is_empty())
            .then(|| fallback.and_then(|f| f.filter.as_deref()).unwrap_or(""));
        let goals: Vec<_> = held.into_iter().flat_map(|t| t.exposures).collect();
        published.reference_costs(&goals, plan_less)
    }

    /// The panel `name` names when it is the slug of a panel of an active
    /// mosaic whose panels `rp` can place; `None` otherwise.
    async fn active_panel(&self, name: &str) -> Option<rp_targets::Target> {
        let slug = rp_targets::TargetSlug::new(name).ok()?;
        slug.as_panel()?;
        match self.resolve_slug(&slug).await {
            Ok(resolved) if resolved.active && resolved.panel_of.is_some() => Some(resolved.target),
            Ok(_) => None,
            Err(e) => {
                tracing::debug!(target_name = %name, error = %e, "get_target_status: not a panel rp can place");
                None
            }
        }
    }

    /// The candidate set of `rows` plus the progress snapshot to rank it
    /// against: every active single target projected onto the decision
    /// type, each active mosaic of the call's train as the panel its blocks
    /// give the call (rp.md § Mosaic Blocks), and each one's per-goal counts
    /// derived from the frames on disk (rp.md § Progress derivation), in
    /// one walk of the data directory. A candidate's goals the published
    /// model covers carry the correction its frames of tonight give (rp.md
    /// § Moon Avoidance, Tonight's sky), and its time goals the sub their
    /// next pass takes (§ The Sub Length). The forecast behind the blocks
    /// runs on the `fallback_sub`.
    ///
    /// With them, the panel `current_target` names when its mosaic's blocks
    /// give the call another one that is about to cross the meridian: what
    /// bullet 5 goes on with meanwhile.
    ///
    /// Deriving here — once per call, at the tool boundary — is what
    /// keeps `decision::next_target` a pure function of its arguments.
    async fn planner_candidates(
        &self,
        sky: &crate::planner::mosaic_blocks::ForecastSky<'_, rp_ephemeris::ErfarsEphemeris>,
        time: jiff::Timestamp,
        rows: &[CandidateRow<'_>],
        published: Option<&crate::planner::moon_cost::PublishedSky<'_>>,
        current_target: Option<&str>,
    ) -> Candidates {
        let has_mosaic = rows.iter().any(|row| row.panels.is_some());
        let night = sky.site.night_date(time);
        let tonight = (has_mosaic || published.is_some()).then_some(night);
        let scanned: Vec<&rp_targets::Target> = rows
            .iter()
            .flat_map(|row| {
                row.panels.as_ref().map_or_else(
                    || vec![row.target],
                    |panels| panels.iter().map(|p| &p.target).collect(),
                )
            })
            .collect();
        let frames = self.scan_frames(&scanned, tonight).await;

        let mut plans = Plans {
            published,
            ..Plans::default()
        };
        for row in rows {
            match &row.panels {
                None => plans.add_single(row.target, &frames),
                Some(panels) => plans.add_mosaic(row.target, panels, &frames).await,
            }
        }
        let mut chosen = if has_mosaic {
            plans.block_panels(sky, time, night, self.min_panel_block)
        } else {
            std::collections::HashMap::new()
        };
        let mut current_panel =
            current_target.and_then(|slug| plans.current_panel(sky, time, slug, &chosen));

        let mut singles = plans.singles.into_iter();
        let mut candidates: Vec<crate::planner::decision::PlannerTarget> = rows
            .iter()
            .filter_map(|row| match row.panels {
                None => singles.next(),
                Some(_) => chosen.remove(row.target.slug.as_str()),
            })
            .collect();
        for candidate in candidates.iter_mut().chain(current_panel.as_mut()) {
            if let Some(published) = published {
                let target = scanned
                    .iter()
                    .find(|target| target.slug.as_str() == candidate.slug);
                let taken = self
                    .frames_tonight(published, candidate, target.copied(), &frames)
                    .await;
                published.with_tonight(candidate, &taken, sky.eph, sky.site, time);
            }
            for entry in &candidate.exposures {
                if let Some(sub) = &entry.sub {
                    tracing::debug!(
                        target = %candidate.slug,
                        filter = entry.filter.as_deref().unwrap_or(""),
                        chosen_by = ?sub.chosen.chosen_by,
                        why = %sub.chosen.why,
                        "chose the sub length of the time goal's next pass"
                    );
                }
            }
        }
        Candidates {
            targets: candidates,
            current_panel,
            progress: plans.progress,
        }
    }

    /// `candidate`'s frames of tonight, among the scan's `frames`: what
    /// their exposure documents record, and of one still being written what
    /// it was taken as. None is read for a candidate no
    /// goal of which the published model describes.
    async fn frames_tonight(
        &self,
        published: &crate::planner::moon_cost::PublishedSky<'_>,
        candidate: &crate::planner::decision::PlannerTarget,
        target: Option<&rp_targets::Target>,
        frames: &std::collections::HashMap<String, crate::planner::progress_scan::SlugFrames>,
    ) -> Vec<crate::planner::live_sky::LightFrame> {
        let Some((target, found)) = target
            .zip(frames.get(&candidate.slug))
            .filter(|_| candidate.exposures.iter().any(|entry| entry.sky.is_some()))
        else {
            return Vec::new();
        };
        let thresholds = crate::planner::grading::EffectiveThresholds::of(
            target.grading,
            self.target_store_defaults.default_grading,
        );
        crate::planner::live_sky::light_frames(
            found.tonight_paths(),
            published.camera_id,
            &thresholds,
            self.image_cache.writing(),
        )
        .await
    }

    /// Each active target in list order that is a candidate: a single
    /// target, or a mosaic of the call's train with its panels. A mosaic
    /// of another train, or one whose panels `rp` cannot place while its
    /// train's field is unknown, is none.
    fn candidate_rows<'t>(
        &self,
        targets: &'t [rp_targets::Target],
        train_id: Option<&str>,
    ) -> Vec<CandidateRow<'t>> {
        let mut rows = Vec::with_capacity(targets.len());
        for target in targets {
            let Some(mosaic) = &target.mosaic else {
                rows.push(CandidateRow {
                    target,
                    panels: None,
                });
                continue;
            };
            if Some(mosaic.train_id.as_str()) != train_id {
                tracing::debug!(
                    target = %target.slug,
                    train_id = %mosaic.train_id,
                    "the mosaic is of another train than the call's; no candidate"
                );
                continue;
            }
            if let Some(panels) = self.mosaic_panels(target) {
                rows.push(CandidateRow {
                    target,
                    panels: Some(panels),
                });
            } else {
                tracing::debug!(
                    target = %target.slug,
                    "the mosaic has no panels while its train's field is unknown; no candidate"
                );
            }
        }
        rows
    }
}

/// What a planner call decides on, as [`McpHandler::planner_candidates`]
/// reads it.
struct Candidates {
    /// Every single target, and of each mosaic the panel its blocks give
    /// the call.
    targets: Vec<crate::planner::decision::PlannerTarget>,
    /// The panel the caller is imaging, while the panel its mosaic's
    /// blocks give the call instead is about to cross the meridian.
    current_panel: Option<crate::planner::decision::PlannerTarget>,
    /// The counts of them all.
    progress: crate::planner::progress::PlanProgress,
}

/// One candidate row of [`McpHandler::planner_candidates`]: a single
/// target, or a mosaic with its panels.
struct CandidateRow<'t> {
    target: &'t rp_targets::Target,
    panels: Option<Vec<super::mosaics::PanelTarget>>,
}

/// What the decision and the forecast take of the candidate rows.
#[derive(Default)]
struct Plans<'a> {
    /// What the published exposure model knows of the call's camera, which
    /// each candidate's goals carry.
    published: Option<&'a crate::planner::moon_cost::PublishedSky<'a>>,
    /// Every candidate's counts now, by the slug it is judged by.
    progress: crate::planner::progress::PlanProgress,
    singles: Vec<crate::planner::decision::PlannerTarget>,
    singles_before_tonight: crate::planner::progress::PlanProgress,
    mosaics: Vec<crate::planner::mosaic_blocks::MosaicPlan>,
}

impl Plans<'_> {
    fn add_single(
        &mut self,
        target: &rp_targets::Target,
        frames: &std::collections::HashMap<String, crate::planner::progress_scan::SlugFrames>,
    ) {
        self.progress.insert(
            target.slug.as_str(),
            super::mosaics::panel_progress(target, frames),
        );
        self.singles_before_tonight
            .insert(target.slug.as_str(), before_tonight(target, frames));
        self.singles.push(planner_view(self.published, target));
    }

    /// A mosaic: each panel as a candidate with its counts, its progress
    /// when the night began and its exposure time tonight, and the
    /// forecast's anchor, the exposure start of its first frame tonight.
    async fn add_mosaic(
        &mut self,
        target: &rp_targets::Target,
        panels: &[super::mosaics::PanelTarget],
        frames: &std::collections::HashMap<String, crate::planner::progress_scan::SlugFrames>,
    ) {
        let count = target
            .mosaic
            .as_ref()
            .map_or(0, rp_targets::Mosaic::panel_count);
        let published = self.published;
        let mut anchor_paths = Vec::new();
        let whole = planner_view(published, &at_grid_middle(target, panels));
        let panels = panels
            .iter()
            .map(|panel| {
                let found = frames.get(panel.target.slug.as_str());
                if let Some(found) = found {
                    anchor_paths.extend_from_slice(found.tonight_paths());
                }
                let mut candidate = planner_view(published, &panel.target);
                candidate.mosaic = Some(crate::planner::mosaic_blocks::PanelOf {
                    slug: target.slug.as_str().to_string(),
                    panel: panel.number,
                    panels: count,
                });
                crate::planner::mosaic_blocks::PanelPlan {
                    target: candidate,
                    before_tonight: before_tonight(&panel.target, frames),
                    now: super::mosaics::panel_progress(&panel.target, frames),
                    exposure_tonight: found.map_or(
                        std::time::Duration::ZERO,
                        crate::planner::progress_scan::SlugFrames::exposure_tonight,
                    ),
                }
            })
            .collect();
        self.mosaics
            .push(crate::planner::mosaic_blocks::MosaicPlan {
                whole,
                panels,
                anchor: first_exposure_start(&anchor_paths).await,
            });
    }

    /// Forecast the night `tonight` names and give each mosaic the panel
    /// its blocks give a call at `time`, by the mosaic's slug, recording
    /// that panel's counts. A mosaic every panel of which has met its
    /// goals stands as its first panel, exhausted, so that bullet 6 sees
    /// it.
    fn block_panels(
        &mut self,
        sky: &crate::planner::mosaic_blocks::ForecastSky<'_, rp_ephemeris::ErfarsEphemeris>,
        time: jiff::Timestamp,
        tonight: jiff::civil::Date,
        min_panel_block: std::time::Duration,
    ) -> std::collections::HashMap<String, crate::planner::decision::PlannerTarget> {
        use crate::planner::mosaic_blocks::{block_panel, forecast, forecast_time};
        let steps =
            night_of(sky.site, tonight).map_or_else(std::collections::HashMap::new, |night| {
                forecast(
                    sky,
                    night,
                    &self.singles,
                    &self.singles_before_tonight,
                    &self.mosaics,
                )
            });
        let mut chosen = std::collections::HashMap::new();
        for mosaic in &self.mosaics {
            let anchor = mosaic.anchor.unwrap_or(time);
            let given = steps
                .get(&mosaic.whole.slug)
                .map_or(std::time::Duration::ZERO, |steps| {
                    forecast_time(steps, anchor)
                });
            let Some(panel) =
                block_panel(mosaic, given, min_panel_block).or_else(|| mosaic.panels.first())
            else {
                continue;
            };
            tracing::debug!(
                mosaic = %mosaic.whole.slug,
                panel = %panel.target.slug,
                forecast_secs = given.as_secs(),
                "the mosaic's blocks give the call this panel"
            );
            self.progress.insert(&panel.target.slug, panel.now.clone());
            chosen.insert(mosaic.whole.slug.clone(), panel.target.clone());
        }
        chosen
    }

    /// The panel `current_target` names, when the blocks give its mosaic
    /// another one (`chosen`, by the mosaic's slug) that the meridian hold
    /// covers at `time`, recording the panel's counts: bullet 5 goes on
    /// with it while that one waits (rp.md § Mosaic Blocks). `None` for any
    /// other current target, and on a rig whose mount has no hold.
    fn current_panel(
        &mut self,
        sky: &crate::planner::mosaic_blocks::ForecastSky<'_, rp_ephemeris::ErfarsEphemeris>,
        time: jiff::Timestamp,
        current_target: &str,
        chosen: &std::collections::HashMap<String, crate::planner::decision::PlannerTarget>,
    ) -> Option<crate::planner::decision::PlannerTarget> {
        use rp_ephemeris::Ephemeris;

        let hold = sky.meridian_hold?;
        let (mosaic, panel) = self.mosaics.iter().find_map(|mosaic| {
            let panel = mosaic
                .panels
                .iter()
                .find(|panel| panel.target.slug == current_target)?;
            Some((mosaic, panel))
        })?;
        let next = chosen.get(&mosaic.whole.slug)?;
        let lst = sky.eph.sidereal_time(sky.site, time).lst_hours;
        let hour_angle = crate::planner::decision::signed_hour_angle(lst, next.coord.ra_hours());
        if next.slug == current_target || !hold.covers(hour_angle) {
            return None;
        }
        self.progress.insert(&panel.target.slug, panel.now.clone());
        Some(panel.target.clone())
    }
}

/// `target` as the decision sees it, its goals carrying what `published`
/// knows of their frames.
fn planner_view(
    published: Option<&crate::planner::moon_cost::PublishedSky<'_>>,
    target: &rp_targets::Target,
) -> crate::planner::decision::PlannerTarget {
    published.map_or_else(
        || crate::planner::decision::PlannerTarget::from(target),
        |published| published.view(target),
    )
}

/// The mosaic `target` as one target, at the middle of its grid (rp.md
/// § Mosaic Blocks, The forecast, and § The Night, A mosaic).
fn at_grid_middle(
    target: &rp_targets::Target,
    panels: &[super::mosaics::PanelTarget],
) -> rp_targets::Target {
    rp_targets::Target {
        coord: super::mosaics::grid_middle(target, panels),
        ..target.clone()
    }
}

/// `target`'s per-goal counts as they stood when tonight began, from the
/// scan's `frames`.
fn before_tonight(
    target: &rp_targets::Target,
    frames: &std::collections::HashMap<String, crate::planner::progress_scan::SlugFrames>,
) -> Vec<crate::planner::progress_scan::GoalProgress> {
    frames.get(target.slug.as_str()).map_or_else(
        || vec![crate::planner::progress_scan::GoalProgress::default(); target.goals.len()],
        |found| found.progress_before_tonight(&target.goals),
    )
}

/// The night `date` names at `site`: from its local noon to the next
/// (rp-targets.md § Progress derivation, Night-date rollover), in the
/// site's time zone, or UTC when the time zone database lacks it, as
/// `night_date` reads it. `None` only for a date at the edge of jiff's
/// range.
fn night_of(
    site: &rp_ephemeris::Site,
    date: jiff::civil::Date,
) -> Option<crate::planner::mosaic_blocks::Night> {
    let tz = site.time_zone().unwrap_or(jiff::tz::TimeZone::UTC);
    let noon = |date: jiff::civil::Date| tz.to_timestamp(date.at(12, 0, 0, 0)).ok();
    Some(crate::planner::mosaic_blocks::Night {
        start: noon(date)?,
        end: noon(date.tomorrow().ok()?)?,
    })
}

/// The night `get_night` reads without a `night` (rp.md § The Night): the
/// night `time` falls in, or the next once that night's Sun has risen,
/// with its bounds; `None` only at the edge of jiff's range.
fn night_at(
    site: &rp_ephemeris::Site,
    time: jiff::Timestamp,
) -> Option<(jiff::civil::Date, crate::planner::mosaic_blocks::Night)> {
    let date = site.night_date(time);
    let night = night_of(site, date)?;
    let eph = rp_ephemeris::ErfarsEphemeris::new();
    let risen = crate::planner::night::sunrise(&eph, site, night).is_some_and(|rise| time >= rise);
    if risen {
        let next = date.tomorrow().ok()?;
        return night_of(site, next).map(|night| (next, night));
    }
    Some((date, night))
}

/// The earliest exposure start among `paths`' frames, from each one's
/// sidecar (`exposure_started_at`): a mosaic's first frame tonight, the
/// forecast's anchor (rp.md § Mosaic Blocks). A frame whose sidecar is
/// not on disk yet, still being written, or carries no start, is passed
/// over.
async fn first_exposure_start(paths: &[std::path::PathBuf]) -> Option<jiff::Timestamp> {
    let mut first: Option<jiff::Timestamp> = None;
    for path in paths {
        let sidecar = path.with_extension("json");
        let Ok(bytes) = tokio::fs::read(&sidecar).await else {
            continue;
        };
        let Some(started) = serde_json::from_slice::<serde_json::Value>(&bytes)
            .ok()
            .and_then(|doc| {
                doc.get("exposure_started_at")
                    .and_then(serde_json::Value::as_str)
                    .and_then(|text| text.parse::<jiff::Timestamp>().ok())
            })
        else {
            tracing::debug!(path = %sidecar.display(), "the frame's sidecar gives no exposure start");
            continue;
        };
        first = Some(first.map_or(started, |earliest| earliest.min(started)));
    }
    first
}

/// The night a parameter `name` names by its date; `None` when omitted.
fn night_date(name: &str, text: Option<&str>) -> Result<Option<jiff::civil::Date>, String> {
    text.map(|text| {
        text.parse()
            .map_err(|e| format!("{name} {text:?} is not a YYYY-MM-DD night date: {e}"))
    })
    .transpose()
}

#[tool_router(router = tool_router_planner, vis = "pub")]
impl McpHandler {
    // -------------------------------------------------------------------
    // Catalog lookup
    // -------------------------------------------------------------------

    #[tool(
        description = "Resolve a deep-sky object name to ICRS coordinates from \
                       the embedded Messier + NGC + IC catalogue. Case- and \
                       whitespace-insensitive; common-name aliases are honoured. \
                       Returns ra_hours / dec_degrees / object_type / magnitude / \
                       size_arcmin on hit, or a structured not-found payload with \
                       the top three fuzzy suggestions on miss."
    )]
    pub(crate) async fn resolve_target(
        &self,
        Parameters(params): Parameters<ResolveTargetParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        match crate::planner::catalog::resolve(&params.name) {
            crate::planner::catalog::ResolveOutcome::Resolved(view) => Ok(tool_success!({
                "name": view.name,
                "object_type": view.object_type,
                "ra_hours": view.ra_hours,
                "dec_degrees": view.dec_degrees,
                "magnitude": view.magnitude,
                "size_arcmin": view.size_arcmin,
            })),
            crate::planner::catalog::ResolveOutcome::NotFound { suggestions } => {
                // CallToolResult::error carries text content; we embed
                // a small JSON payload so a client can pick out
                // suggestions without string parsing.
                Ok(CallToolResult::error(vec![ContentBlock::text(
                    serde_json::json!({
                        "error": "target_not_found",
                        "name": params.name,
                        "suggestions": suggestions,
                    })
                    .to_string(),
                )]))
            }
        }
    }

    // -------------------------------------------------------------------
    // Ephemeris primitives — see docs/services/rp.md
    // §"Primitive vs. Convenience MCP Tools"
    // -------------------------------------------------------------------

    #[tool(description = "Topocentric altitude/azimuth for an ICRS target. \
                       Refraction modelled with default amateur conditions. \
                       Requires the deployment's `site` block.")]
    pub(crate) async fn compute_alt_az(
        &self,
        Parameters(params): Parameters<AltAzParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let Some(site) = self.site.as_ref() else {
            return Ok(tool_error!(
                "{}",
                crate::planner::primitives::site_required_error()
            ));
        };
        let target = match crate::planner::primitives::validate_icrs(params.ra, params.dec) {
            Ok(c) => c,
            Err(e) => return Ok(tool_error!("{}", e)),
        };
        let time = match crate::planner::primitives::parse_time_or_now(params.time.as_deref()) {
            Ok(t) => t,
            Err(e) => return Ok(tool_error!("{}", e)),
        };
        match crate::planner::primitives::compute_alt_az(site, target, time) {
            Ok(v) => Ok(CallToolResult::success(vec![ContentBlock::text(
                v.to_string(),
            )])),
            Err(e) => Ok(tool_error!("{}", e)),
        }
    }

    #[tool(description = "UT of upper transit on a given UTC date. Requires `site`.")]
    pub(crate) async fn compute_transit(
        &self,
        Parameters(params): Parameters<TransitParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let Some(site) = self.site.as_ref() else {
            return Ok(tool_error!(
                "{}",
                crate::planner::primitives::site_required_error()
            ));
        };
        let target = match crate::planner::primitives::validate_icrs(params.ra, params.dec) {
            Ok(c) => c,
            Err(e) => return Ok(tool_error!("{}", e)),
        };
        let date = match crate::planner::primitives::parse_date(&params.date) {
            Ok(d) => d,
            Err(e) => return Ok(tool_error!("{}", e)),
        };
        let v = crate::planner::primitives::compute_transit(site, target, date);
        Ok(CallToolResult::success(vec![ContentBlock::text(
            v.to_string(),
        )]))
    }

    #[tool(
        description = "Rise / set times above min_alt_degrees on a given UTC date. \
                       null bounds for circumpolar always-up or always-down. \
                       Requires `site`."
    )]
    pub(crate) async fn compute_rise_set(
        &self,
        Parameters(params): Parameters<RiseSetParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let Some(site) = self.site.as_ref() else {
            return Ok(tool_error!(
                "{}",
                crate::planner::primitives::site_required_error()
            ));
        };
        let target = match crate::planner::primitives::validate_icrs(params.ra, params.dec) {
            Ok(c) => c,
            Err(e) => return Ok(tool_error!("{}", e)),
        };
        let date = match crate::planner::primitives::parse_date(&params.date) {
            Ok(d) => d,
            Err(e) => return Ok(tool_error!("{}", e)),
        };
        if !(-90.0..=90.0).contains(&params.min_alt_degrees) {
            return Ok(tool_error!(
                "min_alt_degrees must be in [-90, 90]; got {}",
                params.min_alt_degrees
            ));
        }
        let v = crate::planner::primitives::compute_rise_set(
            site,
            target,
            date,
            params.min_alt_degrees,
        );
        Ok(CallToolResult::success(vec![ContentBlock::text(
            v.to_string(),
        )]))
    }

    #[tool(
        description = "Time (seconds) until a mount on side_of_pier must change sides \
                       for the target: on west, the time to the meridian, 0 once the \
                       target has crossed it; on east, the time to the target's lower \
                       culmination (hour angle 12 h); on unknown (the default), the \
                       time to the next meridian crossing. Requires `site`."
    )]
    pub(crate) async fn compute_meridian_flip(
        &self,
        Parameters(params): Parameters<MeridianFlipParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let Some(site) = self.site.as_ref() else {
            return Ok(tool_error!(
                "{}",
                crate::planner::primitives::site_required_error()
            ));
        };
        let target = match crate::planner::primitives::validate_icrs(params.ra, params.dec) {
            Ok(c) => c,
            Err(e) => return Ok(tool_error!("{}", e)),
        };
        let time = match crate::planner::primitives::parse_time_or_now(params.time.as_deref()) {
            Ok(t) => t,
            Err(e) => return Ok(tool_error!("{}", e)),
        };
        let side = match crate::planner::primitives::parse_side_of_pier(&params.side_of_pier) {
            Ok(s) => s,
            Err(e) => return Ok(tool_error!("{}", e)),
        };
        let v = crate::planner::primitives::compute_meridian_flip(site, target, time, side);
        Ok(CallToolResult::success(vec![ContentBlock::text(
            v.to_string(),
        )]))
    }

    #[tool(
        description = "Geocentric astrometric Sun position + topocentric alt/az. Requires `site`."
    )]
    pub(crate) async fn get_sun_position(
        &self,
        Parameters(params): Parameters<TimeOnlyParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let Some(site) = self.site.as_ref() else {
            return Ok(tool_error!(
                "{}",
                crate::planner::primitives::site_required_error()
            ));
        };
        let time = match crate::planner::primitives::parse_time_or_now(params.time.as_deref()) {
            Ok(t) => t,
            Err(e) => return Ok(tool_error!("{}", e)),
        };
        let v = crate::planner::primitives::get_sun_position(site, time);
        Ok(CallToolResult::success(vec![ContentBlock::text(
            v.to_string(),
        )]))
    }

    #[tool(
        description = "Civil / nautical / astronomical twilight bounds for the local \
                       night that covers `date` (UTC). null bound at high latitudes \
                       where the Sun never crosses the threshold. Requires `site`."
    )]
    pub(crate) async fn get_twilight(
        &self,
        Parameters(params): Parameters<TwilightParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let Some(site) = self.site.as_ref() else {
            return Ok(tool_error!(
                "{}",
                crate::planner::primitives::site_required_error()
            ));
        };
        let date = match crate::planner::primitives::parse_date(&params.date) {
            Ok(d) => d,
            Err(e) => return Ok(tool_error!("{}", e)),
        };
        let kind = match crate::planner::primitives::parse_twilight_kind(&params.kind) {
            Ok(k) => k,
            Err(e) => return Ok(tool_error!("{}", e)),
        };
        let v = crate::planner::primitives::get_twilight(site, date, kind);
        Ok(CallToolResult::success(vec![ContentBlock::text(
            v.to_string(),
        )]))
    }

    #[tool(
        description = "Geocentric Moon position + topocentric alt/az + Sun-Moon \
                       elongation (phase) + illuminated fraction. Requires `site`."
    )]
    pub(crate) async fn get_moon_position(
        &self,
        Parameters(params): Parameters<TimeOnlyParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let Some(site) = self.site.as_ref() else {
            return Ok(tool_error!(
                "{}",
                crate::planner::primitives::site_required_error()
            ));
        };
        let time = match crate::planner::primitives::parse_time_or_now(params.time.as_deref()) {
            Ok(t) => t,
            Err(e) => return Ok(tool_error!("{}", e)),
        };
        let v = crate::planner::primitives::get_moon_position(site, time);
        Ok(CallToolResult::success(vec![ContentBlock::text(
            v.to_string(),
        )]))
    }

    #[tool(
        description = "Angular separation (degrees) between an ICRS target and the \
                       Moon. Geocentric — does not depend on `site`."
    )]
    pub(crate) async fn compute_moon_separation(
        &self,
        Parameters(params): Parameters<MoonSeparationParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let target = match crate::planner::primitives::validate_icrs(params.ra, params.dec) {
            Ok(c) => c,
            Err(e) => return Ok(tool_error!("{}", e)),
        };
        let time = match crate::planner::primitives::parse_time_or_now(params.time.as_deref()) {
            Ok(t) => t,
            Err(e) => return Ok(tool_error!("{}", e)),
        };
        let v = crate::planner::primitives::compute_moon_separation(target, time);
        Ok(CallToolResult::success(vec![ContentBlock::text(
            v.to_string(),
        )]))
    }

    #[tool(description = "The configured observer site: latitude_degrees (north \
                       positive) and longitude_degrees (east positive). \
                       Cross-checked against the mount's reported site on \
                       connect when the mount exposes one. Requires `site`.")]
    pub(crate) async fn get_site(
        &self,
        Parameters(_params): Parameters<GetSiteParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let Some(site) = self.site.as_ref() else {
            return Ok(tool_error!(
                "{}",
                crate::planner::primitives::site_required_error()
            ));
        };
        Ok(tool_success!({
            "latitude_degrees": site.latitude_degrees,
            "longitude_degrees": site.longitude_degrees,
        }))
    }

    #[tool(description = "Local apparent sidereal time at the configured site. Requires `site`.")]
    pub(crate) async fn get_local_sidereal_time(
        &self,
        Parameters(params): Parameters<TimeOnlyParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let Some(site) = self.site.as_ref() else {
            return Ok(tool_error!(
                "{}",
                crate::planner::primitives::site_required_error()
            ));
        };
        let time = match crate::planner::primitives::parse_time_or_now(params.time.as_deref()) {
            Ok(t) => t,
            Err(e) => return Ok(tool_error!("{}", e)),
        };
        let v = crate::planner::primitives::get_local_sidereal_time(site, time);
        Ok(CallToolResult::success(vec![ContentBlock::text(
            v.to_string(),
        )]))
    }

    // -------------------------------------------------------------------
    // Convenience tools (get_target_status, get_next_target,
    // get_meridian_status) — see docs/services/rp.md §"Dynamic Planner"
    // -------------------------------------------------------------------

    #[tool(description = "Sky position + progress for a target. Accepts either \
                       target_name (resolved via the embedded catalog) or a \
                       raw ra/dec pair. progress is the per-goal list \
                       {filter, binning, exposure_duration, desired_count, \
                       good, total}, or {filter, binning, integration, \
                       fallback_sub, good, total, good_integration, \
                       total_integration} for a time goal, derived from the frames on disk when \
                       target_name (as given or catalog-resolved) slugifies \
                       to an active target-store row, null otherwise. A \
                       target_name that is the panel slug of an active \
                       mosaic, <slug>--p<n>, is that panel: its centre, \
                       display name and progress. Requires `site`.")]
    pub(crate) async fn get_target_status(
        &self,
        Parameters(params): Parameters<GetTargetStatusParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let Some(site) = self.site.as_ref() else {
            return Ok(tool_error!(
                "{}",
                crate::planner::primitives::site_required_error()
            ));
        };
        let time = match crate::planner::primitives::parse_time_or_now(params.time.as_deref()) {
            Ok(t) => t,
            Err(e) => return Ok(tool_error!("{}", e)),
        };
        // A mosaic's panel slug names the panel: its centre, its display
        // name and its progress (rp.md § Mosaics, Panel identity).
        if let (Some(name), None, None) = (params.target_name.as_deref(), params.ra, params.dec) {
            if let Some(panel) = self.active_panel(name).await {
                let read = self.read_targets(std::slice::from_ref(&panel)).await;
                let progress = serde_json::to_value(read.progress_rows(&panel))
                    .unwrap_or(serde_json::Value::Null);
                drop(read);
                return match crate::planner::convenience::target_status_view(
                    site,
                    panel.coord.into(),
                    &panel.display_name,
                    time,
                    self.default_min_altitude_degrees,
                    progress,
                ) {
                    Ok(v) => Ok(CallToolResult::success(vec![ContentBlock::text(
                        v.to_string(),
                    )])),
                    Err(e) => Ok(tool_error!("{}", e)),
                };
            }
        }
        let (target, name) = match (params.target_name.as_ref(), params.ra, params.dec) {
            (Some(name), None, None) => match crate::planner::catalog::resolve(name) {
                crate::planner::catalog::ResolveOutcome::Resolved(view) => (
                    rp_ephemeris::IcrsCoord {
                        ra_hours: view.ra_hours,
                        dec_degrees: view.dec_degrees,
                    },
                    view.name,
                ),
                crate::planner::catalog::ResolveOutcome::NotFound { suggestions } => {
                    return Ok(CallToolResult::error(vec![ContentBlock::text(
                        serde_json::json!({
                            "error": "target_not_found",
                            "name": name,
                            "suggestions": suggestions,
                        })
                        .to_string(),
                    )]));
                }
            },
            (None, Some(ra), Some(dec)) => {
                match crate::planner::primitives::validate_icrs(ra, dec) {
                    Ok(c) => (c, format!("ICRS({ra:.4}, {dec:.4})")),
                    Err(e) => return Ok(tool_error!("{}", e)),
                }
            }
            _ => {
                return Ok(tool_error!(
                    "supply exactly one of `target_name` or (`ra` + `dec`)"
                ))
            }
        };
        // Progress is keyed by a target's slug (its stable identity),
        // while `get_target_status` is queried by a free-form or catalog
        // name — so slugify both the caller's `target_name` and its
        // catalog-resolved form (`name`) and match those against the
        // active store rows. The ra/dec form has no name to match and
        // reports progress: null.
        let progress = match params.target_name.as_deref() {
            Some(raw) => {
                // Both spellings, one derivation: the caller's
                // `target_name` and its catalog-resolved form go through
                // the same `from_display_name` every writer uses, so the
                // slug matched here is by construction the slug stored.
                let wanted: Vec<String> = [raw, name.as_str()]
                    .into_iter()
                    .filter_map(|s| rp_targets::TargetSlug::from_display_name(s).ok())
                    .map(|slug| slug.as_str().to_string())
                    .collect();
                let targets = self.active_targets().await;
                match targets
                    .iter()
                    .find(|t| wanted.iter().any(|w| w == t.slug.as_str()))
                {
                    Some(matched) => {
                        // A mosaic's progress sums its panels' (rp.md
                        // § Mosaics, Reading it).
                        let read = self.read_targets(std::slice::from_ref(matched)).await;
                        let rows = read.progress_rows(matched);
                        drop(read);
                        serde_json::to_value(rows).unwrap_or(serde_json::Value::Null)
                    }
                    None => serde_json::Value::Null,
                }
            }
            None => serde_json::Value::Null,
        };
        match crate::planner::convenience::target_status_view(
            site,
            target,
            &name,
            time,
            self.default_min_altitude_degrees,
            progress,
        ) {
            Ok(v) => Ok(CallToolResult::success(vec![ContentBlock::text(
                v.to_string(),
            )])),
            Err(e) => Ok(tool_error!("{}", e)),
        }
    }

    #[tool(description = "Recommend the next target from the active rows of the \
                       target store (rp.md § Target Store), based on altitude / \
                       approaching transit / integration progress / \
                       sun-elevation gating. No target is recommended while the \
                       Sun is above planner.max_sun_altitude_degrees from config \
                       (default -18, astronomical twilight), however high it \
                       stands. A store-backed target's altitude \
                       floor is target.scheduling.min_altitude_degrees, \
                       falling back to target_store.default_scheduling.\
                       min_altitude_degrees from config; a target is not \
                       recommended when it is below its floor now or would \
                       be when its next frame ends: the call's time plus \
                       that frame's exposure, plus planner.acquisition_margin \
                       (default 5m: slew, focus, centring, guiding) for any \
                       target but current_target, and for current_target \
                       when its next frame changes the filter in the wheel. \
                       filter and \
                       duration_secs are the recommended target's first \
                       incomplete goal per the progress derived from its \
                       frames on disk (null when it has no goals), a time \
                       goal's duration_secs being the sub length the planner \
                       chooses for the pass: the shortest of the train \
                       camera's dark_exposures whose sky, by the published \
                       exposure model and tonight's frames, swamps the read \
                       noise planner.sub_length.swamp_target times (default \
                       10) without clipping the target, or the goal's \
                       fallback_sub while nothing is published to choose by. \
                       sub {chosen_by, swamp_factor, why} says which, for a \
                       time goal only. A \
                       store-backed target's goals always ask for a finite \
                       desired_count or integration, so none of its entries can recommend forever. With \
                       planner.moon_avoidance configured, a goal is held back \
                       while the Moon is up and nearer its target than its \
                       filter's rule allows (or, where the rule carries \
                       max_time_factor and the published exposure model \
                       covers the goal, while moonlight costs it more than \
                       that), at the call's time or at the end \
                       of its exposure (after planner.acquisition_margin for a \
                       target you are to acquire or change filter for); a \
                       target none of whose goals the Moon \
                       allows is not recommended, and the recommended goal is \
                       the one the Moon allows that needs the darkest sky (its \
                       rule requires the most separation, or its filter costs \
                       the most under a full Moon by the published model), then \
                       plan order. With the Moon below the horizon, the \
                       targets within 0.5 h of the best |HA| and those within \
                       moon_avoidance.dark_sky_zenith_distance_degrees \
                       (default 30) of the zenith compete, and the one whose \
                       recommended goal needs the darkest sky \
                       wins, one within 0.5 h first when they need the \
                       same. A target with scheduling.avoid_moon false \
                       is exempt. Pass fallback_exposure {filter, duration}, \
                       the exposure you take for a target with no goals, so \
                       such a target is judged by that filter's rule. Returns \
                       target=null and a structured reason \
                       (no_targets_configured / all_below_min_altitude / \
                       moon_avoidance / haze_hold / meridian_crossing / \
                       wait_for_twilight / end_of_session) \
                       when no candidate is viable: moon_avoidance = the Moon \
                       alone held back a target above its floor (wait and \
                       re-ask); haze_hold = as moon_avoidance, where a goal is \
                       held only because tonight's newest measured frame of it \
                       found a sky so much brighter than the model's that it \
                       costs more than max_time_factor (ends by itself, \
                       moon_avoidance.haze_hold after that frame, default 30m: \
                       wait and re-ask); meridian_crossing = on a mount that \
                       reports a pier side, every viable target would cross \
                       the meridian while you acquire it (stay where you are \
                       and re-ask within minutes); wait_for_twilight = the Sun is above that limit \
                       and not rising (evening — wait and \
                       re-ask); end_of_session = above it and rising (dawn) or \
                       every target's integration goal is met — the session is \
                       over. position_angle_degrees is the recommended \
                       target's effective framing angle (its own value, else \
                       the train_id train's default_position_angle_degrees, \
                       else 0.0 north-up; null when target is null) — pass \
                       train_id (the imaging train) so the per-train layer \
                       applies and so the filter-batching tie-break reads \
                       that train's filter wheel (without it, the rig's only \
                       wheel; no readable wheel leaves the tie-break \
                       neutral). Pass current_target, the slug of the \
                       target being imaged: it is recommended again while \
                       its |HA| stays within 0.5 h of the best candidate's, \
                       whatever its progress, so equally transiting targets \
                       do not alternate frame by frame (with the Moon below \
                       the horizon, while it competes, within 0.5 h or near \
                       the zenith, and no competing target's goal needs a \
                       darker sky); omitted, or naming \
                       no viable active target, it holds nothing. Pass \
                       reacquire true when you will acquire current_target \
                       again before its next frame. On a \
                       mount that reports a pier side, no target is \
                       recommended that you would acquire while it crosses \
                       the meridian, from planner.acquisition_margin ahead \
                       of its transit to planner.meridian_hold.after past \
                       it: another target is, or none (meridian_crossing). \
                       A target that would \
                       take over from current_target waits while it is \
                       about to cross the meridian, from \
                       planner.meridian_hold.before (default 30m) ahead of \
                       its transit to planner.meridian_hold.after (default \
                       5m) past it: the recommendation is then a competing \
                       target already past the meridian, or current_target \
                       again, so a new target is acquired once it is clear \
                       of the meridian and is not flipped; a mosaic's next \
                       panel waits for its current one in the same way (with \
                       the Moon below the horizon, a target whose goal needs \
                       a darker sky than current_target's takes over ahead \
                       of that, unless it would cross during its \
                       acquisition). Requires `site`.")]
    pub(crate) async fn get_next_target(
        &self,
        Parameters(params): Parameters<GetNextTargetParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let Some(site) = self.site.as_ref() else {
            return Ok(tool_error!(
                "{}",
                crate::planner::primitives::site_required_error()
            ));
        };
        let time = match crate::planner::primitives::parse_time_or_now(params.time.as_deref()) {
            Ok(t) => t,
            Err(e) => return Ok(tool_error!("{}", e)),
        };
        let fallback_exposure = match params
            .fallback_exposure
            .as_ref()
            .map(FallbackExposureParams::parse)
        {
            None => None,
            Some(Ok(fallback)) => Some(fallback),
            Some(Err(e)) => return Ok(tool_error!("{}", e)),
        };
        // The named imaging train supplies layer two of the effective
        // position angle (rp.md § Target Store → Position angle). An
        // unknown id is a caller bug — fail loudly rather than
        // silently recommending north-up framing all night.
        let train_default_position_angle_deg = match params.train_id.as_deref() {
            None => None,
            Some(id) => match self.trains.train(id) {
                Some(train) => train.default_position_angle_degrees,
                None => {
                    return Ok(tool_error!(
                        "unknown train_id `{}`: not an equipment.optical_trains[] id",
                        id
                    ))
                }
            },
        };
        let eph = rp_ephemeris::ErfarsEphemeris::new();
        // A store-backed target's own default floor, falling back to
        // the planner-wide default (`planner.min_altitude_degrees`).
        let default_min_altitude_degrees = self
            .target_store_defaults
            .default_scheduling
            .min_altitude_degrees
            .unwrap_or(self.default_min_altitude_degrees);
        let targets = self.active_targets().await;
        let rows = self.candidate_rows(&targets, params.train_id.as_deref());
        // The Moon rules, the store's fallback opt-out, the caller's
        // exposure for a plan-less target and what orders the goals (rp.md
        // § Moon Avoidance).
        let published = self.published_sky(params.train_id.as_deref());
        let reference_costs =
            self.reference_costs(published.as_ref(), &rows, fallback_exposure.as_ref());
        let moon = crate::planner::moon::MoonInputs {
            rules: self.moon_avoidance.as_ref(),
            default_avoid_moon: self.target_store_defaults.default_scheduling.avoid_moon,
            fallback_exposure: fallback_exposure.as_ref(),
            reference_costs: reference_costs.as_ref(),
        };
        // Candidates are every active single target and each active
        // mosaic's panel of the call's train, projected onto the decision
        // candidate type, paired with the progress derived from their
        // frames on disk and the filter in the wheel — both read here, at
        // the tool boundary, so the decision stays pure.
        let sky = crate::planner::mosaic_blocks::ForecastSky {
            eph: &eph,
            site,
            default_min_altitude_deg: default_min_altitude_degrees,
            max_sun_altitude_deg: self.max_sun_altitude_degrees,
            moon: &moon,
            acquisition_margin: self.acquisition_margin,
            meridian_hold: self.meridian_hold_for_planner().await,
        };
        let Candidates {
            targets: candidates,
            current_panel,
            progress,
        } = self
            .planner_candidates(
                &sky,
                time,
                &rows,
                published.as_ref(),
                params.current_target.as_deref(),
            )
            .await;
        let current_filter = self
            .current_filter_for_planner(params.train_id.as_deref())
            .await;
        let rec = crate::planner::decision::next_target(
            &eph,
            site,
            time,
            &candidates,
            default_min_altitude_degrees,
            self.max_sun_altitude_degrees,
            train_default_position_angle_deg,
            &progress,
            current_filter.as_deref(),
            params
                .current_target
                .as_deref()
                .map(|slug| crate::planner::decision::CurrentTarget {
                    slug,
                    reacquire: params.reacquire,
                }),
            &moon,
            self.acquisition_margin,
            sky.meridian_hold
                .map(|hold| crate::planner::decision::MeridianInputs {
                    hold,
                    current_panel: current_panel.as_ref(),
                }),
        );
        // The recommendation's derived `Serialize` is the wire contract
        // (see `PlannerTarget`): `target` nests its `coord`, and the
        // selected plan entry surfaces as a nested `exposure` object.
        let v = serde_json::to_value(&rec).unwrap_or(serde_json::Value::Null);
        Ok(CallToolResult::success(vec![ContentBlock::text(
            v.to_string(),
        )]))
    }

    #[tool(description = "Every target's night, pending ones too, each judged \
                       alone by the planner's floor, darkness and Moon rules \
                       at every 5-minute step from the night's local noon: \
                       night, sunset, dark_from, dark_until, sunrise, moon \
                       {illumination_fraction, up: [{from, until}]}, and \
                       targets [{slug, active, floor_degrees, windows: \
                       [{from, until}] above the floor in the dark, transit \
                       {at, altitude_degrees}, moon_separation_degrees (the \
                       nearest while the Moon is up over the windows), \
                       moon_held (the spans the Moon holds back every goal \
                       left), goals: [{moon_held, subs}] in goal order, subs for a \
                       time goal only: [{from, until, sub, chosen_by, why}], \
                       the sub length a pass would take then}]. Tonight \
                       is `night` (YYYY-MM-DD) when given, else the night \
                       the call's time falls in, or the next once its Sun \
                       has risen. A plan-less target is judged by \
                       fallback_exposure's filter, or the Moon's default \
                       rule. Moves nothing. Requires `site`.")]
    pub(crate) async fn get_night(
        &self,
        Parameters(params): Parameters<GetNightParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let Some(site) = self.site.as_ref() else {
            return Ok(tool_error!(
                "{}",
                crate::planner::primitives::site_required_error()
            ));
        };
        let time = match crate::planner::primitives::parse_time_or_now(params.time.as_deref()) {
            Ok(t) => t,
            Err(e) => return Ok(tool_error!("{}", e)),
        };
        let fallback_exposure = match params
            .fallback_exposure
            .as_ref()
            .map(FallbackExposureParams::parse)
        {
            None => None,
            Some(Ok(fallback)) => Some(fallback),
            Some(Err(e)) => return Ok(tool_error!("{}", e)),
        };
        let eph = rp_ephemeris::ErfarsEphemeris::new();
        let named = match params.night.as_deref() {
            None => None,
            Some(text) => match text.parse::<jiff::civil::Date>() {
                Ok(date) => Some(date),
                Err(e) => {
                    return Ok(tool_error!(
                        "night {:?} is not a YYYY-MM-DD night date: {}",
                        text,
                        e
                    ))
                }
            },
        };
        let Some((tonight, night)) = named.map_or_else(
            || night_at(site, time),
            |date| night_of(site, date).map(|night| (date, night)),
        ) else {
            return Ok(tool_error!(
                "the night of {} is beyond the calendar rp reads",
                time
            ));
        };
        let moon = crate::planner::moon::MoonInputs {
            rules: self.moon_avoidance.as_ref(),
            default_avoid_moon: self.target_store_defaults.default_scheduling.avoid_moon,
            fallback_exposure: fallback_exposure.as_ref(),
            // A night holds goals back and orders none.
            reference_costs: None,
        };
        let sky = crate::planner::night::NightSky {
            eph: &eph,
            site,
            default_min_altitude_deg: self
                .target_store_defaults
                .default_scheduling
                .min_altitude_degrees
                .unwrap_or(self.default_min_altitude_degrees),
            max_sun_altitude_deg: self.max_sun_altitude_degrees,
            moon: &moon,
        };
        let targets = self.all_targets().await;
        let (views, progress) = self.night_targets(&targets).await;
        let entries: Vec<crate::planner::night::NightEntry<'_>> = views
            .iter()
            .zip(&targets)
            .map(|(target, row)| crate::planner::night::NightEntry {
                target,
                active: row.active,
            })
            .collect();
        let view = crate::planner::night::night_view(&sky, tonight, night, &entries, &progress);
        tracing::debug!(%tonight, targets = view.targets.len(), "read the night");
        let v = serde_json::to_value(&view).unwrap_or(serde_json::Value::Null);
        Ok(CallToolResult::success(vec![ContentBlock::text(
            v.to_string(),
        )]))
    }

    #[tool(description = "What rp recorded of the light frames taken through a \
                       train (train_id, an equipment.optical_trains[] id), \
                       read from the exposure documents on disk, in pages of \
                       whole nights, the earliest first. Returns {train_id, \
                       frames, next_night}. Each frame is {document_id, night, \
                       exposure_started_at, exposure_secs, target {slug, \
                       ra_hours, dec_degrees}, filter, binning, readout_mode, \
                       readout_mode_name, gain, offset, pointing, airmass, \
                       site, sky_temperature_c, solved, solution {ra_degrees, \
                       dec_degrees, offset_arcsec}, guiding, image_analysis, \
                       grading}, null where the document holds nothing; \
                       solved is false when the plate solver found no \
                       solution of the frame, null when none has looked; \
                       solution is the solved centre and its distance from \
                       the target's position; guiding, image_analysis and \
                       grading are the document's own, null for a frame \
                       taken without a guider, not measured or not graded. first_night and last_night (YYYY-MM-DD, both \
                       included) bound the nights. The list breaks off after \
                       the night that reaches limit frames (1 to 5000, 1000 by \
                       default), and next_night is then the first_night of the \
                       next call, else null. Waits for frames being written \
                       first. Moves nothing. Requires `site`.")]
    pub(crate) async fn list_frames(
        &self,
        Parameters(params): Parameters<ListFramesParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let Some(site) = self.site.as_ref() else {
            return Ok(tool_error!(
                "{}",
                crate::planner::primitives::site_required_error()
            ));
        };
        if self.trains.train(&params.train_id).is_none() {
            return Ok(tool_error!(
                "unknown train_id `{}`: not an equipment.optical_trains[] id",
                params.train_id
            ));
        }
        let limit = params.limit.unwrap_or(FRAMES_PER_PAGE);
        if !(1..=MOST_FRAMES_PER_PAGE).contains(&limit) {
            return Ok(tool_error!(
                "limit must be 1 to {}, not {}",
                MOST_FRAMES_PER_PAGE,
                limit
            ));
        }
        let nights = match (
            night_date("first_night", params.first_night.as_deref()),
            night_date("last_night", params.last_night.as_deref()),
        ) {
            (Ok(first), Ok(last)) => crate::planner::frame_records::Nights { first, last },
            (Err(e), _) | (_, Err(e)) => return Ok(tool_error!("{}", e)),
        };
        let page = crate::planner::frame_records::light_frames(
            std::path::Path::new(&self.session_config.data_directory),
            self.naming_templates.as_deref(),
            site,
            &params.train_id,
            nights,
            usize::try_from(limit).unwrap_or(usize::MAX),
            self.image_cache.writing(),
        )
        .await;
        tracing::debug!(
            train_id = %params.train_id,
            frames = page.frames.len(),
            next_night = ?page.next_night,
            "listed the train's light frames"
        );
        Ok(tool_success!({
            "train_id": params.train_id,
            "frames": page.frames,
            "next_night": page.next_night,
        }))
    }

    #[tool(
        description = "The flats tonight's light frames still need, read from \
                       their exposure documents: settings is a list of \
                       {binning, readout_mode, gain, offset, \
                       rotator_angle_degrees, filters, lights}, one per \
                       binning, readout mode, gain, offset and rotator angle \
                       (within 0.1°; null without a sole rotator) the \
                       train's Light frames of tonight were taken at, with the \
                       filters they were taken through, less every light that \
                       count Flat frames of tonight on the train cover at the \
                       same binning, settings and filter; filters is null on a \
                       train without a sole filter wheel. skipped lists \
                       {binning, readout_mode, gain, offset, \
                       rotator_angle_degrees, filter, lights, reason} for \
                       lights take_flats could not be asked for: a readout \
                       mode recorded without its name, on a rotator train no \
                       rotator angle, or on a wheel train a filter not \
                       recorded or not in the wheel's configured names. Tonight is `night` (YYYY-MM-DD) when \
                       given, else the night the call's time falls in, local \
                       noon to noon; waits for frames being written first. \
                       Moves nothing. Requires `site`."
    )]
    pub(crate) async fn get_flats_needed(
        &self,
        Parameters(params): Parameters<GetFlatsNeededParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let Some(site) = self.site.as_ref() else {
            return Ok(tool_error!(
                "{}",
                crate::planner::primitives::site_required_error()
            ));
        };
        let time = match crate::planner::primitives::parse_time_or_now(params.time.as_deref()) {
            Ok(t) => t,
            Err(e) => return Ok(tool_error!("{}", e)),
        };
        let Some(train) = self.trains.train(&params.train_id) else {
            return Ok(tool_error!(
                "unknown train_id `{}`: not an equipment.optical_trains[] id",
                params.train_id
            ));
        };
        if params.count == 0 {
            return Ok(tool_error!("count must be at least 1"));
        }
        // The names `take_flats` takes a filter by: the train's sole
        // wheel's configured names, the ones get_train_info reports.
        let wheel: Option<Vec<String>> = train
            .sole_of_kind(crate::equipment::trains::TrainDeviceKind::FilterWheel)
            .map(|id| {
                self.equipment
                    .find_filter_wheel(id)
                    .map_or_else(Vec::new, |entry| entry.config.filter_names())
            });
        let tonight = match night_date("night", params.night.as_deref()) {
            Ok(night) => night.unwrap_or_else(|| site.night_date(time)),
            Err(e) => return Ok(tool_error!("{}", e)),
        };
        let records = crate::planner::flats_needed::scan_tonight(
            std::path::Path::new(&self.session_config.data_directory),
            self.naming_templates.as_deref(),
            site,
            tonight,
            &params.train_id,
            self.image_cache.writing(),
        )
        .await;
        let frames = records.len();
        let shape = crate::planner::flats_needed::TrainShape {
            wheel: wheel.as_deref(),
            rotator: train
                .sole_of_kind(crate::equipment::trains::TrainDeviceKind::Rotator)
                .is_some(),
        };
        let needed = crate::planner::flats_needed::needed(records, shape, params.count);
        tracing::debug!(
            train_id = %params.train_id,
            %tonight,
            frames,
            groups = needed.settings.len(),
            skipped = needed.skipped.len(),
            "read the flats tonight's lights still need"
        );
        Ok(tool_success!({
            "train_id": params.train_id,
            "night": tonight.to_string(),
            "settings": needed.settings,
            "skipped": needed.skipped,
        }))
    }

    #[tool(
        description = "Read back an active target-store row's progress after a \
                       frame. It increments nothing — capture already wrote \
                       the frame the scan finds — and records nothing (the \
                       planner's filter-batching tie-break reads the wheel). \
                       Returns {target, filter, progress}, where filter is the \
                       argument normalised (null for the unfiltered slot — an \
                       omitted, null or \"\" filter — else the name as given) \
                       and progress is the per-goal list {filter, binning, \
                       exposure_duration, desired_count, good, total}, or \
                       {filter, binning, integration, fallback_sub, good, \
                       total, good_integration, total_integration} for a time \
                       goal, derived from the frames on disk. target may be a mosaic's \
                       panel slug, <slug>--p<n>, which reads that panel's \
                       frames."
    )]
    pub(crate) async fn record_exposure(
        &self,
        Parameters(params): Parameters<RecordExposureParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        // Recording against an unknown slug means the orchestrator
        // believes it is imaging a target the planner cannot see — a
        // typo'd call should fail loudly rather than silently succeed.
        // A mosaic's panel slug names the panel (rp.md § Mosaics).
        let unknown = || {
            tool_error!(
                "unknown target `{}`: not an active target-store row or a panel of an active mosaic",
                params.target
            )
        };
        let Ok(slug) = rp_targets::TargetSlug::new(&params.target) else {
            return Ok(unknown());
        };
        let target = match self.resolve_slug(&slug).await {
            Ok(resolved) if resolved.active => resolved.target,
            Ok(_) => return Ok(unknown()),
            Err(e) => {
                tracing::debug!(target = %params.target, error = %e, "record_exposure: the slug names no target");
                return Ok(unknown());
            }
        };
        // Nothing is stored: frame counts live in the frames, and the
        // filter tie-break reads the wheel. The filter is echoed back.
        let key = crate::planner::progress::filter_key(params.filter.as_deref());
        let read = self.read_targets(std::slice::from_ref(&target)).await;
        Ok(tool_success!({
            "target": target.slug.as_str(),
            "filter": if key.is_empty() { serde_json::Value::Null } else { serde_json::Value::String(key) },
            "progress": read.progress_rows(&target),
        }))
    }

    #[tool(
        description = "Full progress overview derived from the frames on disk: \
                       target slug -> the per-goal list {filter, binning, \
                       exposure_duration, desired_count, good, total}, or \
                       {filter, binning, integration, fallback_sub, good, \
                       total, good_integration, total_integration} for a time \
                       goal, for \
                       every active target-store row (a mosaic's summed over \
                       its panels) and every panel of an active mosaic, by \
                       the panel's slug."
    )]
    pub(crate) async fn get_session_progress(
        &self,
        Parameters(_params): Parameters<GetSessionProgressParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let targets = self.active_targets().await;
        let read = self.read_targets(&targets).await;
        // BTreeMap so the payload's target order is stable across calls.
        let mut progress = std::collections::BTreeMap::new();
        for target in &targets {
            progress.insert(target.slug.as_str().to_string(), read.progress_rows(target));
            // Each panel of an active mosaic by its own slug, which its
            // grid alone gives (rp.md § Mosaics, Reading it).
            if let Some(mosaic) = &target.mosaic {
                for slug in crate::mcp::built_in::mosaics::panel_slugs(&target.slug, mosaic) {
                    let panel = rp_targets::Target {
                        slug,
                        mosaic: None,
                        ..target.clone()
                    };
                    progress.insert(panel.slug.as_str().to_string(), read.progress_rows(&panel));
                }
            }
        }
        drop(read);
        Ok(tool_success!({ "progress": progress }))
    }

    #[tool(
        description = "Time-to-flip plus side-of-pier for the mount's current \
                       pointing, and the meridian flip watch's state \
                       (flip_state: idle, due, flipping, overdue or failed; \
                       ack_by while due; last_flip: the operation_id and \
                       outcome, complete or failed, of the last acknowledged \
                       flip). crossing is true on a mount that reports a \
                       pier side while get_next_target would not have you \
                       acquire a target at that pointing, because it would \
                       cross the meridian meanwhile. Reads \
                       RA/Dec/SideOfPier from the \
                       configured mount, then runs the meridian-flip primitive \
                       for that side. Requires `site` and a connected mount."
    )]
    pub(crate) async fn get_meridian_status(
        &self,
        Parameters(params): Parameters<GetMeridianStatusParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let Some(site) = self.site.as_ref() else {
            return Ok(tool_error!(
                "{}",
                crate::planner::primitives::site_required_error()
            ));
        };
        let time = match crate::planner::primitives::parse_time_or_now(params.time.as_deref()) {
            Ok(t) => t,
            Err(e) => return Ok(tool_error!("{}", e)),
        };
        let (_entry, mount) = match self.resolve_mount() {
            Ok(p) => p,
            Err(e) => return Ok(tool_error!("{}", e)),
        };
        let ra = match mount.right_ascension().await {
            Ok(v) => v,
            Err(e) => return Ok(tool_error!("failed to read mount right_ascension: {}", e)),
        };
        let dec = match mount.declination().await {
            Ok(v) => v,
            Err(e) => return Ok(tool_error!("failed to read mount declination: {}", e)),
        };
        // ASCOM SideOfPier returns `NOT_IMPLEMENTED` on mounts that
        // don't expose the property — treat that specifically as
        // `Unknown` so the flip ETA still surfaces. Any other read
        // failure (network error, transient Alpaca issue, etc.) is
        // surfaced loudly: a "valid-looking but stale" payload is
        // worse than a clean error the operator can act on.
        let side = match mount.side_of_pier().await {
            Ok(ascom_alpaca::api::telescope::PierSide::East) => rp_ephemeris::SideOfPier::East,
            Ok(ascom_alpaca::api::telescope::PierSide::West) => rp_ephemeris::SideOfPier::West,
            Ok(_) => rp_ephemeris::SideOfPier::Unknown,
            Err(e) if e.code == ascom_alpaca::ASCOMErrorCode::NOT_IMPLEMENTED => {
                rp_ephemeris::SideOfPier::Unknown
            }
            Err(e) => return Ok(tool_error!("failed to read mount side_of_pier: {}", e)),
        };
        let crossing = side != rp_ephemeris::SideOfPier::Unknown
            && self.acquisition_would_cross(site, ra, time);
        let flip = self.meridian_flip.as_ref().map(|flip| flip.status());
        let v = crate::planner::convenience::meridian_status_view(
            site,
            ra,
            dec,
            time,
            side,
            crossing,
            flip.as_ref(),
        );
        Ok(CallToolResult::success(vec![ContentBlock::text(
            v.to_string(),
        )]))
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use rp_exposure_model::DarkLevelBasis;

    use super::*;
    use crate::planner::decision::PlannerTarget;
    use crate::planner::moon_cost::tests::{grown, planned, publish, published_document};
    use crate::planner::moon_cost::PublishedSky;

    /// The publication holds a dark level of `m-31` itself, from before it
    /// was a mosaic.
    #[tokio::test]
    async fn the_forecast_judges_a_mosaic_on_the_dark_level_its_panels_have() {
        let dir = tempfile::tempdir().unwrap();
        let model = publish(dir.path(), published_document()).await;
        let published = PublishedSky {
            model: &model,
            camera_id: "main-cam",
            camera: crate::exposure_model::CameraIdentity {
                unique_id: Some("cam-1".to_owned()),
                driver_version: None,
            },
            ladder: &[],
            band: crate::planner::sub_length::SwampBand::default(),
            rules: None,
        };
        let mut target = planned();
        target.mosaic = Some(grown());
        let panels = [1, 2].map(|number| super::super::mosaics::PanelTarget {
            number,
            target: super::super::mosaics::panel_target(&target, number, target.coord),
        });
        let mut plans = Plans {
            published: Some(&published),
            ..Plans::default()
        };
        plans
            .add_mosaic(&target, &panels, &std::collections::HashMap::new())
            .await;

        let basis = |target: &PlannerTarget| {
            let sky = target.exposures[0].sky.as_ref().unwrap();
            sky.dark_level.basis
        };
        let mosaic = &plans.mosaics[0];
        let typical = DarkLevelBasis::Typical { targets: 6 };
        assert_eq!(basis(&mosaic.whole), typical);
        for panel in &mosaic.panels {
            assert_eq!(basis(&panel.target), typical);
        }
    }
}
