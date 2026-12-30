//! The rp side of a target's mosaic (rp.md § Mosaics).
//!
//! Its panels as the train frames them, a panel resolved from its slug,
//! the frames under a set of slugs, the progress a mosaic sums from its
//! panels, the writes that would strand a panel's frames, and the write
//! that moves a target's frames into its anchor panel's slug or back.
//!
//! The geometry is `rp-targets`' [`Mosaic::panels`]; this module feeds it
//! the train's field and angle as `rp` knows them now, so a panel is
//! derived each time it is read and never stored.

use std::collections::HashMap;

use jiff::civil::Date;
use rp_targets::{AcquisitionGoal, FieldOfView, GoalQuota, IcrsCoord, Mosaic, Target, TargetSlug};
use serde_json::{json, Value};
use tracing::debug;

use crate::equipment::trains::{Train, TrainDeviceKind};
use crate::persistence::{MoveContext, MoveJournals};
pub(crate) use crate::planner::mosaic_blocks::PanelOf;
use crate::planner::progress_scan::{GoalProgress, SlugFrames};

use super::super::handler::McpHandler;
use super::super::target_locks::{Alone, Together};
use super::targets::ProgressRow;

/// One panel of a mosaic as `rp` reads it: its number, and the target it
/// images as ([`panel_target`]).
#[derive(Debug, Clone)]
pub(crate) struct PanelTarget {
    pub number: u16,
    pub target: Target,
}

/// What a slug names: a target-store row, or a mosaic's panel.
#[derive(Debug, Clone)]
pub(crate) struct ResolvedSlug {
    /// What the slug images: the row itself, or the panel as a target
    /// ([`panel_target`]).
    pub target: Target,
    /// The panel's place in its mosaic; `None` for a row.
    pub panel_of: Option<PanelOf>,
    /// Whether the mosaic target the panel belongs to, or the row, is
    /// active.
    pub active: bool,
}

/// A panel as a target: the panel's slug, display name and centre, with
/// its mosaic target's goals, grading, scheduling and angle (rp.md
/// § Mosaics, Panel identity). It carries no mosaic of its own.
#[must_use]
pub(crate) fn panel_target(target: &Target, number: u16, centre: IcrsCoord) -> Target {
    Target {
        slug: target.slug.panel(number),
        display_name: panel_display_name(&target.display_name, number),
        coord: centre,
        mosaic: None,
        ..target.clone()
    }
}

/// A panel's display name: its target's, ` P` and its number
/// (`Andromeda M31 P1`).
#[must_use]
pub(crate) fn panel_display_name(display_name: &str, number: u16) -> String {
    format!("{display_name} P{number}")
}

/// The slugs of a mosaic's panels, in the order the cells run: known
/// whatever the train's field, since the grid alone numbers them.
#[must_use]
pub(crate) fn panel_slugs(slug: &TargetSlug, mosaic: &Mosaic) -> Vec<TargetSlug> {
    mosaic.numbers().iter().map(|n| slug.panel(*n)).collect()
}

/// The middle of a mosaic's grid, where the forecast and the night judge
/// the mosaic as one candidate (rp.md § Mosaic Blocks, § The Night): the
/// target's centre for a grid centred on it, the middle of its panels'
/// centres for one laid out round an anchor panel, which can stand at the
/// grid's edge.
#[must_use]
pub(crate) fn grid_middle(target: &Target, panels: &[PanelTarget]) -> IcrsCoord {
    if target.mosaic.as_ref().is_none_or(|m| m.anchor.is_none()) {
        return target.coord;
    }
    // The direction of the sum of the panels' unit vectors, which no wrap of
    // right ascension or nearness to a pole disturbs.
    let (x, y, z) = panels.iter().fold((0.0, 0.0, 0.0), |(x, y, z), panel| {
        let (sin_ra, cos_ra) = (panel.target.coord.ra_hours() * 15.0)
            .to_radians()
            .sin_cos();
        let (sin_dec, cos_dec) = panel.target.coord.dec_degrees().to_radians().sin_cos();
        (
            cos_dec.mul_add(cos_ra, x),
            cos_dec.mul_add(sin_ra, y),
            z + sin_dec,
        )
    });
    let ra_hours = (y.atan2(x).to_degrees() / 15.0).rem_euclid(24.0);
    let ra_hours = if ra_hours >= 24.0 { 0.0 } else { ra_hours };
    let dec_degrees = z.atan2(x.hypot(y)).to_degrees();
    IcrsCoord::try_new(ra_hours, dec_degrees).unwrap_or(target.coord)
}

/// The angle a mosaic's train frames its target at (rp.md § Mosaics,
/// Panel geometry): on a train with a rotator, the target's effective
/// angle (its own, else the train's default, else 0°); on a train with
/// none, the angle its camera is mounted at, the train's
/// `default_position_angle_degrees`, whatever the target's own says, or
/// 0° while the train configures none.
#[must_use]
pub(crate) fn mosaic_angle(train: &Train, target: &Target) -> f64 {
    let has_rotator = !train.ids_of_kind(TrainDeviceKind::Rotator).is_empty();
    let own = if has_rotator {
        target.position_angle_degrees
    } else {
        None
    };
    own.or(train.default_position_angle_degrees).unwrap_or(0.0)
}

/// A mosaic's progress, per goal in goal order (rp.md § Mosaics, Reading
/// it): what the goal asks times the number of panels, and what it is
/// measured by — a fixed goal's `good`, a time goal's `good_integration` —
/// summed over the panels with each panel's capped at what the goal asks,
/// so one panel's surplus never hides another's shortfall; the rest summed
/// as it is. `panels` holds each panel's per-goal counts.
#[must_use]
pub(crate) fn mosaic_progress_rows(
    target: &Target,
    panels: &[Vec<GoalProgress>],
) -> Vec<ProgressRow> {
    let panel_count = target
        .mosaic
        .as_ref()
        .map_or(1, rp_targets::Mosaic::panel_count);
    target
        .goals
        .iter()
        .enumerate()
        .map(|(i, goal)| {
            let progress = panels.iter().fold(GoalProgress::default(), |sum, counts| {
                let mut panel = counts.get(i).copied().unwrap_or_default();
                match goal.quota {
                    GoalQuota::Frames { desired_count, .. } => {
                        panel.good = panel.good.min(desired_count);
                    }
                    GoalQuota::Integration { integration, .. } => {
                        panel.good_integration = panel.good_integration.min(integration);
                    }
                }
                sum.plus(panel)
            });
            let quota = match goal.quota {
                GoalQuota::Frames {
                    exposure_duration,
                    desired_count,
                } => GoalQuota::Frames {
                    exposure_duration,
                    desired_count: desired_count.saturating_mul(u32::from(panel_count)),
                },
                GoalQuota::Integration {
                    integration,
                    fallback_sub,
                } => GoalQuota::Integration {
                    integration: integration.saturating_mul(u32::from(panel_count)),
                    fallback_sub,
                },
            };
            ProgressRow::new(
                &AcquisitionGoal {
                    quota,
                    ..goal.clone()
                },
                progress,
            )
        })
        .collect()
}

/// A move of the files under one slug to another, which a write of a
/// target's mosaic makes to keep them ([`McpHandler::check_mosaic_change`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SlugMove {
    pub from: TargetSlug,
    pub to: TargetSlug,
    /// The Light frames under `from`. There can be files to move without
    /// one: a flat taken for the target.
    pub light_frames: u32,
}

/// A target's lock as a write holds it, one way or the other
/// ([`McpHandler::hold_for_write`]).
#[must_use = "dropping it lets the target's captures and writes go on"]
pub(crate) struct WriteHold {
    _together: Option<Together>,
    _alone: Option<Alone>,
}

/// `slug: frames` for each of `frames`, as the refusals list them.
fn listed(frames: &[(TargetSlug, u32)]) -> String {
    frames
        .iter()
        .map(|(slug, frames)| format!("{slug}: {frames}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The refusal of a write of `slug`'s mosaic that would strand the Light
/// frames `stranded`, and why it would.
fn strands_panels(slug: &TargetSlug, stranded: &[(TargetSlug, u32)], why: &str) -> String {
    format!(
        "mosaic: the panels of `{}` have Light frames ({}); {why}; leave it as it is, or make \
         the new framing a new target beside it",
        slug.as_str(),
        listed(stranded)
    )
}

impl McpHandler {
    /// `train`'s field from its focal length and its camera's geometry, as
    /// a frame's `optics` block derives it (rp.md § Recorded Camera
    /// Geometry); `None` while either is unknown.
    pub(crate) fn train_field(&self, train: &Train) -> Option<FieldOfView> {
        let geometry = train
            .camera_id()
            .and_then(|id| self.equipment.find_camera(id))
            .map_or_else(Default::default, crate::equipment::CameraEntry::geometry);
        let optics = crate::persistence::document::Optics::from_inputs(
            crate::persistence::document::OpticsInputs {
                focal_length_mm: train.focal_length_mm,
                pixel_size_x_um: geometry.pixel_size_x_um,
                pixel_size_y_um: geometry.pixel_size_y_um,
                sensor_width_px: geometry.sensor_width_px,
                sensor_height_px: geometry.sensor_height_px,
                ..Default::default()
            },
        )?;
        let (width_degrees, height_degrees) = optics.fov_width_deg.zip(optics.fov_height_deg)?;
        Some(FieldOfView {
            width_degrees,
            height_degrees,
        })
    }

    /// What one unbinned pixel of `train`'s camera sees along the sensor's
    /// x axis, in arcseconds; `None` while the focal length or the
    /// camera's pixel size is unknown.
    pub(crate) fn train_pixel_scale(&self, train: &Train) -> Option<f64> {
        let geometry = self.equipment.find_camera(train.camera_id()?)?.geometry();
        crate::persistence::document::Optics::from_inputs(
            crate::persistence::document::OpticsInputs {
                focal_length_mm: train.focal_length_mm,
                pixel_size_x_um: geometry.pixel_size_x_um,
                ..Default::default()
            },
        )?
        .pixel_scale_x_arcsec_per_pixel
    }

    /// The sub lengths `train`'s own camera lists, shortest first, as
    /// humantime strings (rp.md § Dark exposures).
    pub(crate) fn train_dark_exposures(&self, train: &Train) -> Vec<String> {
        train
            .camera_id()
            .and_then(|id| self.equipment.find_camera(id))
            .map_or_else(Vec::new, |camera| {
                camera
                    .config
                    .dark_exposures
                    .rungs()
                    .iter()
                    .map(|rung| humantime::format_duration(*rung).to_string())
                    .collect()
            })
    }

    /// The panels of `target`'s mosaic, in the order the cells run, each as
    /// the target it images as; `None` for a single target, and for a mosaic
    /// whose train `rp` does not have or whose field it does not know,
    /// which has no panels (rp.md § Mosaics).
    pub(crate) fn mosaic_panels(&self, target: &Target) -> Option<Vec<PanelTarget>> {
        let mosaic = target.mosaic.as_ref()?;
        let Some(train) = self.trains.train(&mosaic.train_id) else {
            debug!(target = %target.slug, train_id = %mosaic.train_id, "the mosaic's train is not configured; it has no panels");
            return None;
        };
        let Some(field) = self.train_field(train) else {
            debug!(target = %target.slug, train_id = %mosaic.train_id, "the mosaic's train field is not known; it has no panels");
            return None;
        };
        let layout = mosaic.panels(target.coord, field, mosaic_angle(train, target))?;
        Some(
            layout
                .panels
                .iter()
                .map(|panel| PanelTarget {
                    number: panel.number,
                    target: panel_target(target, panel.number, panel.centre),
                })
                .collect(),
        )
    }

    /// Resolve `slug` against the store: a row, or a mosaic's panel
    /// (rp.md § Mosaics, Panel identity). A panel slug resolves to the
    /// panel's centre and display name, and to its target's goals,
    /// grading and scheduling. The slug of the anchor panel a single target
    /// was cleared from resolves to the target, which points where the panel
    /// did, so a run that chose the panel just before goes on.
    ///
    /// # Errors
    ///
    /// The message for a slug that names no row and no panel: an unknown
    /// slug, a panel number the grid does not have, or a panel of a
    /// mosaic whose panels `rp` cannot place while its train's field is
    /// unknown.
    pub(crate) async fn resolve_slug(&self, slug: &TargetSlug) -> Result<ResolvedSlug, String> {
        let Some(store) = self.target_store.as_ref() else {
            return Err("target store not configured".to_string());
        };
        if let Some(row) = store
            .get_target(slug)
            .await
            .map_err(|e| format!("target store error: {e}"))?
        {
            return Ok(ResolvedSlug {
                active: row.active,
                target: row,
                panel_of: None,
            });
        }
        let unknown = || format!("no target with slug {:?}", slug.as_str());
        let Some((base, number)) = slug.as_panel() else {
            return Err(unknown());
        };
        let Some(row) = store
            .get_target(&base)
            .await
            .map_err(|e| format!("target store error: {e}"))?
        else {
            return Err(unknown());
        };
        let Some(mosaic) = row.mosaic.as_ref() else {
            if self.target_locks.cleared_anchor(&base) == Some(number) {
                debug!(%slug, target = %base, "the slug of the anchor panel the target was cleared from names the target");
                return Ok(ResolvedSlug {
                    active: row.active,
                    target: row,
                    panel_of: None,
                });
            }
            return Err(unknown());
        };
        if !mosaic.numbers().contains(&number) {
            return Err(format!(
                "no target with slug {:?}: the mosaic `{}` has {} panels, none of them \
                 number {number}",
                slug.as_str(),
                base.as_str(),
                mosaic.panel_count()
            ));
        }
        let Some(panel) = self
            .mosaic_panels(&row)
            .and_then(|panels| panels.into_iter().find(|p| p.number == number))
        else {
            return Err(format!(
                "`{}` is panel {number} of the mosaic `{}`, whose panels are not known while \
                 the field of train `{}` is not (its focal_length_mm and its camera's geometry)",
                slug.as_str(),
                base.as_str(),
                mosaic.train_id
            ));
        };
        Ok(ResolvedSlug {
            active: row.active,
            panel_of: Some(PanelOf {
                slug: base.as_str().to_string(),
                panel: number,
                panels: mosaic.panel_count(),
            }),
            target: panel.target,
        })
    }

    /// The frames under each of `targets`' slugs, each graded against its
    /// target's effective thresholds, in one walk; `tonight` as for
    /// [`crate::planner::progress_scan::scan_slugs`].
    pub(crate) async fn scan_frames(
        &self,
        targets: &[&Target],
        tonight: Option<Date>,
    ) -> HashMap<String, SlugFrames> {
        let slugs: Vec<(String, rp_targets::GradingThresholds)> = targets
            .iter()
            .map(|t| {
                (
                    t.slug.as_str().to_string(),
                    crate::planner::progress_scan::effective_thresholds(
                        t,
                        self.target_store_defaults.default_grading,
                    ),
                )
            })
            .collect();
        crate::planner::progress_scan::scan_slugs(
            std::path::Path::new(&self.session_config.data_directory),
            self.naming_templates.as_deref(),
            &slugs,
            tonight,
            self.image_cache.writing(),
        )
        .await
    }

    /// The Light frames under each of `slugs`, on any night, whatever the
    /// goals: what a write that changes a target's mosaic would strand.
    async fn light_frames_under(&self, slugs: &[TargetSlug]) -> Vec<(TargetSlug, u32)> {
        let wanted: Vec<(String, rp_targets::GradingThresholds)> = slugs
            .iter()
            .map(|slug| {
                (
                    slug.as_str().to_string(),
                    rp_targets::GradingThresholds::default(),
                )
            })
            .collect();
        let found = crate::planner::progress_scan::scan_slugs(
            std::path::Path::new(&self.session_config.data_directory),
            self.naming_templates.as_deref(),
            &wanted,
            None,
            self.image_cache.writing(),
        )
        .await;
        slugs
            .iter()
            .filter_map(|slug| {
                let frames = found.get(slug.as_str())?.light_frames();
                (frames > 0).then(|| (slug.clone(), frames))
            })
            .collect()
    }

    /// Check a write that changes a target from `before`, its stored row if
    /// it has one, to `after`, and answer the move of its frames the write
    /// needs (rp.md § Mosaics, Writing the block and Renaming the target's
    /// frames).
    ///
    /// A panel's frames are counted by its slug and count for the place the
    /// panel stood at, so the writes that would leave frames to no panel, or
    /// to another place, are refused, and so are those that would give a new
    /// panel a stored target's slug or frames another grid took. A single
    /// target made a mosaic round an anchor panel, and a mosaic cleared to
    /// its anchor, keep their frames by moving them.
    ///
    /// # Errors
    ///
    /// The message saying which frames or which target, and why.
    pub(crate) async fn check_mosaic_change(
        &self,
        before: Option<&Target>,
        after: &Target,
    ) -> Result<Option<SlugMove>, String> {
        let slug = &after.slug;
        let stored = before.and_then(|target| target.mosaic.as_ref());
        match (stored, after.mosaic.as_ref()) {
            (None, None) => Ok(None),
            (None, Some(mosaic)) => self.check_becomes_mosaic(slug, mosaic).await,
            (Some(stored), None) => self.check_becomes_single(slug, stored).await,
            (Some(stored), Some(mosaic)) => {
                let turned = before.is_some_and(|before| self.changes_corner(before, after));
                if stored != mosaic || turned {
                    self.check_regrid(slug, stored, mosaic, turned).await?;
                }
                Ok(None)
            }
        }
    }

    /// Whether the angle `after`'s mosaic is laid out at runs its cells from
    /// another corner than `before`'s did, both on the block's train as `rp`
    /// has it now. A train `rp` does not have is taken to turn the target's
    /// own angle.
    fn changes_corner(&self, before: &Target, after: &Target) -> bool {
        let train = after
            .mosaic
            .as_ref()
            .and_then(|mosaic| self.trains.train(&mosaic.train_id));
        let angle = |target: &Target| {
            train.map_or_else(
                || target.position_angle_degrees.unwrap_or(0.0),
                |train| mosaic_angle(train, target),
            )
        };
        Mosaic::runs_from_another_corner(angle(before), angle(after))
    }

    /// A single target, or a new one, made the mosaic `mosaic`: refused
    /// without an anchor panel while Light frames are under its own slug,
    /// which no panel would count, and moving its files into the anchor
    /// panel's slug with one.
    async fn check_becomes_mosaic(
        &self,
        slug: &TargetSlug,
        mosaic: &Mosaic,
    ) -> Result<Option<SlugMove>, String> {
        let own = self
            .light_frames_under(std::slice::from_ref(slug))
            .await
            .first()
            .map_or(0, |(_, frames)| *frames);
        if own > 0 && mosaic.anchor.is_none() {
            return Err(format!(
                "mosaic: `{}` has {own} Light frames under its own slug, which no panel of a \
                 mosaic counts; make the mosaic a new target beside it",
                slug.as_str()
            ));
        }
        self.check_new_panels(slug, &panel_slugs(slug, mosaic))
            .await?;
        Ok(mosaic.anchor.map(|anchor| SlugMove {
            from: slug.clone(),
            to: slug.panel(anchor),
            light_frames: own,
        }))
    }

    /// The mosaic `stored` cleared to a single frame: refused while a panel
    /// other than its anchor has Light frames, and moving the anchor panel's
    /// files back under the target's slug.
    async fn check_becomes_single(
        &self,
        slug: &TargetSlug,
        stored: &Mosaic,
    ) -> Result<Option<SlugMove>, String> {
        let anchor = stored.anchor.map(|anchor| slug.panel(anchor));
        let with_frames = self.light_frames_under(&panel_slugs(slug, stored)).await;
        let (kept, stranded): (Vec<_>, Vec<_>) = with_frames
            .into_iter()
            .partition(|(panel, _)| Some(panel) == anchor.as_ref());
        if !stranded.is_empty() {
            let why = if anchor.is_some() {
                "a single frame counts its anchor panel's frames alone"
            } else {
                "a single frame counts no panel's frames"
            };
            return Err(strands_panels(slug, &stranded, why));
        }
        Ok(anchor.map(|anchor| SlugMove {
            from: anchor,
            to: slug.clone(),
            light_frames: kept.first().map_or(0, |(_, frames)| *frames),
        }))
    }

    /// The mosaic `stored` given the block `mosaic`, or an angle that runs
    /// its cells from another corner (`turned`): refused when a panel that
    /// has Light frames loses its number, its field or its place, and when a
    /// panel the write brings in would share what is not its own.
    async fn check_regrid(
        &self,
        slug: &TargetSlug,
        stored: &Mosaic,
        mosaic: &Mosaic,
        turned: bool,
    ) -> Result<(), String> {
        let with_frames = self.light_frames_under(&panel_slugs(slug, stored)).await;
        if !with_frames.is_empty() {
            let numbers = mosaic.numbers();
            let mut held: Vec<u16> = with_frames
                .iter()
                .filter_map(|(panel, _)| panel.as_panel().map(|(_, number)| number))
                .collect();
            let lost = held.iter().find(|number| !numbers.contains(number));
            let why = if stored.train_id != mosaic.train_id {
                Some("a new train_id would give every panel another field".to_string())
            } else if let Some(lost) = lost {
                Some(format!("the new grid has no panel {lost}"))
            } else if stored.anchor != mosaic.anchor {
                Some("a new anchor, or none, would move every panel".to_string())
            } else {
                // The grid lies round its anchor panel, so a panel's place is
                // its place from the anchor, frames there or not.
                held.extend(stored.anchor);
                if !stored.kept(mosaic, &held) {
                    Some(
                        "the new numbers, columns or rows would move a panel from its place \
                         among the others"
                            .to_string(),
                    )
                } else if mosaic.numbers.is_none()
                    && mosaic.anchor.is_none()
                    && (stored.columns, stored.rows) != (mosaic.columns, mosaic.rows)
                {
                    // Such a grid lies round its centre, which the same write
                    // can move: a row added on the top and one added at the
                    // bottom read alike, and only one of them leaves the
                    // panels where they were.
                    Some(
                        "a grid of other columns or rows without numbers does not say which \
                         cell each panel has, and could give its number to another place"
                            .to_string(),
                    )
                } else if turned {
                    Some(
                        "the new position_angle_degrees runs the grid's cells from another \
                         corner, which would give each panel's number to another place"
                            .to_string(),
                    )
                } else {
                    None
                }
            };
            if let Some(why) = why {
                return Err(strands_panels(slug, &with_frames, &why));
            }
        }
        let before = stored.numbers();
        let new: Vec<TargetSlug> = mosaic
            .numbers()
            .iter()
            .filter(|number| !before.contains(number))
            .map(|number| slug.panel(*number))
            .collect();
        self.check_new_panels(slug, &new).await
    }

    /// Refuse `panels`, the slugs of the panels a write brings into `slug`'s
    /// grid, when one of them is a stored target's, whose row and frames the
    /// panel would share, or already holds Light frames, which a deleted
    /// mosaic's grid took at its own panels' places and the panel would
    /// count. A store that cannot be read refuses the write, since it cannot
    /// be told whether a panel would share a target's row.
    async fn check_new_panels(
        &self,
        slug: &TargetSlug,
        panels: &[TargetSlug],
    ) -> Result<(), String> {
        if let Some(store) = self.target_store.as_ref() {
            for panel in panels {
                match store.get_target(panel).await {
                    Ok(None) => {}
                    Ok(Some(_)) => {
                        return Err(format!(
                            "mosaic: `{}` is the slug of a target of its own, which a panel of \
                             `{}` would share; make the mosaic a new target beside it",
                            panel.as_str(),
                            slug.as_str()
                        ));
                    }
                    Err(e) => {
                        return Err(format!(
                            "mosaic: the target store cannot tell whether `{}` is a target's \
                             slug: {e}",
                            panel.as_str()
                        ));
                    }
                }
            }
        }
        let adopted = self.light_frames_under(panels).await;
        if adopted.is_empty() {
            return Ok(());
        }
        Err(format!(
            "mosaic: the slugs of `{}`'s panels already hold Light frames ({}), taken \
             where another grid put its panels, which these panels would count; make the \
             mosaic a new target beside it",
            slug.as_str(),
            listed(&adopted)
        ))
    }

    /// Hold the lock of the target `slug` names for a write (rp.md
    /// § Mosaics, The target's lock): together with its captures
    /// and its other writes when `moves` says of the stored row that the
    /// write leaves its mosaic and its angle as they are, and alone when it
    /// changes one. The caller reads the row again under the hold.
    ///
    /// A write alone first settles the move of the target's frames an
    /// earlier write was cut short in, since the change it makes would leave
    /// that move's journal with nothing to say which way it goes.
    ///
    /// # Errors
    ///
    /// The message of a store that cannot be read, or of a move that cannot
    /// be settled.
    pub(crate) async fn hold_for_write(
        &self,
        slug: &TargetSlug,
        moves: impl Fn(Option<&Target>) -> bool + Send,
    ) -> Result<WriteHold, String> {
        let Some(store) = self.target_store.as_ref() else {
            return Err("target store not configured".to_string());
        };
        let together = self.target_locks.together(slug).await;
        let row = store
            .get_target(slug)
            .await
            .map_err(|e| format!("target store error: {e}"))?;
        if !moves(row.as_ref()) {
            return Ok(WriteHold {
                _together: Some(together),
                _alone: None,
            });
        }
        drop(together);
        let alone = self.target_locks.alone(slug).await;
        // On a task of its own, as the write is ([`Self::write_target`]): a
        // call that ends early lets go of the lock once the files are still.
        let (this, target) = (self.clone(), slug.clone());
        tokio::spawn(async move { this.settle_move(&target).await.map(|()| alone) })
            .await
            .map_err(|e| format!("settling `{slug}`'s frames did not end: {e}"))?
            .map(|alone| WriteHold {
                _together: None,
                _alone: Some(alone),
            })
    }

    /// Settle the move of `slug`'s frames that was cut short, if one was.
    async fn settle_move(&self, slug: &TargetSlug) -> Result<(), String> {
        let Some(files) = self.frame_moves() else {
            return Ok(());
        };
        let names = self.image_cache.hold_names().await;
        let settled = files.settle(slug).await;
        if !matches!(settled, Ok(None)) {
            self.image_cache.forget_moved().await;
        }
        drop(names);
        if let Some(settled) = settled? {
            debug!(%slug, ?settled, "settled an earlier move of the target's frames");
        }
        Ok(())
    }

    /// Whether a move of `slug`'s frames was cut short and is not settled.
    pub(crate) fn has_unsettled_move(&self, slug: &TargetSlug) -> bool {
        self.frame_moves()
            .is_some_and(|files| files.journals.holds(slug))
    }

    /// Where a move of a target's frames works: the store, the journals
    /// beside it and the data directory. `None` without a store.
    fn frame_moves(&self) -> Option<MoveContext> {
        let data_directory = &self.session_config.data_directory;
        Some(MoveContext {
            store: self.target_store.clone()?,
            journals: MoveJournals::beside(self.target_store_defaults.store_path(data_directory)),
            data_directory: std::path::PathBuf::from(data_directory),
        })
    }

    /// Write `after` over `before`, its stored row if it has one, moving the
    /// target's files as `moving` says, under `hold`.
    ///
    /// The write runs on a task of its own, so a call whose client has gone
    /// does not leave it part made; a crash of `rp` leaves the move's
    /// journal to settle it.
    ///
    /// # Errors
    ///
    /// The message of what failed; the row and the frames are then as they
    /// were ([`MoveContext::write_moved`]).
    pub(crate) async fn write_target(
        &self,
        hold: WriteHold,
        before: Option<Target>,
        after: Target,
        moving: Option<SlugMove>,
    ) -> Result<(), String> {
        let this = self.clone();
        tokio::spawn(async move {
            let written = this.write_held(before.as_ref(), after, moving).await;
            drop(hold);
            written
        })
        .await
        .map_err(|e| format!("the target's write did not end: {e}"))?
    }

    /// [`Self::write_target`]'s body, which its task holds the lock for.
    async fn write_held(
        &self,
        before: Option<&Target>,
        after: Target,
        moving: Option<SlugMove>,
    ) -> Result<(), String> {
        let Some(files) = self.frame_moves() else {
            return Err("target store not configured".to_string());
        };
        let slug = after.slug.clone();
        let stored = before.and_then(|before| before.mosaic.as_ref());
        let cleared_anchor = match (stored, after.mosaic.as_ref()) {
            (Some(stored), None) => stored.anchor,
            (None, None) => self.target_locks.cleared_anchor(&slug),
            (_, Some(_)) => None,
        };
        if let Some(SlugMove { from, to, .. }) = moving {
            let names = self.image_cache.hold_names().await;
            let written = files
                .write_moved(self.naming_templates.clone(), from, to, after)
                .await;
            self.image_cache.forget_moved().await;
            drop(names);
            written.map_err(|e| format!("mosaic: {e}"))?;
        } else {
            files
                .store
                .upsert_target(after)
                .await
                .map_err(|e| format!("target store error: {e}"))?;
        }
        self.target_locks.note_cleared_anchor(&slug, cleared_anchor);
        Ok(())
    }

    /// The `panels` a mosaic target reports (rp.md § Mosaics, Reading
    /// it): `[{number, slug, display_name, coord, progress, light_frames}]`
    /// in the order the cells run, the anchor panel carrying
    /// `anchor: true`, or `null` while its panels are not known. `frames`
    /// holds the frames the scan found under the panels' slugs.
    pub(crate) fn panels_json(
        &self,
        target: &Target,
        frames: &HashMap<String, SlugFrames>,
    ) -> Value {
        self.mosaic_panels(target).map_or(Value::Null, |panels| {
            Value::Array(
                panels
                    .iter()
                    .map(|panel| {
                        let counts = panel_progress(&panel.target, frames);
                        let mut value = json!({
                            "number": panel.number,
                            "slug": panel.target.slug.as_str(),
                            "display_name": panel.target.display_name,
                            "coord": panel.target.coord,
                            "progress": super::targets::progress_rows(&panel.target, &counts),
                            "light_frames": light_frames(&panel.target.slug, frames),
                        });
                        let anchor = target.mosaic.as_ref().and_then(|m| m.anchor);
                        if let (true, Some(panel)) =
                            (anchor == Some(panel.number), value.as_object_mut())
                        {
                            panel.insert("anchor".to_owned(), Value::Bool(true));
                        }
                        value
                    })
                    .collect(),
            )
        })
    }
}

/// `target`'s per-goal progress over every night from the scan's `frames`;
/// zero for each goal when the scan found none under its slug.
#[must_use]
pub(crate) fn panel_progress(
    target: &Target,
    frames: &HashMap<String, SlugFrames>,
) -> Vec<GoalProgress> {
    frames.get(target.slug.as_str()).map_or_else(
        || vec![GoalProgress::default(); target.goals.len()],
        |found| found.progress(&target.goals),
    )
}

/// Every Light frame the scan's `frames` holds under `slug`, whether or
/// not a goal counts it.
#[must_use]
pub(crate) fn light_frames(slug: &TargetSlug, frames: &HashMap<String, SlugFrames>) -> u32 {
    frames
        .get(slug.as_str())
        .map_or(0, SlugFrames::light_frames)
}

/// The per-goal counts of each of a mosaic's panels, in the order the
/// cells run, from the scan's `frames`, by the panels' slugs alone.
#[must_use]
pub(crate) fn panels_progress(
    target: &Target,
    frames: &HashMap<String, SlugFrames>,
) -> Vec<Vec<GoalProgress>> {
    target.mosaic.as_ref().map_or_else(Vec::new, |mosaic| {
        panel_slugs(&target.slug, mosaic)
            .iter()
            .map(|slug| {
                frames.get(slug.as_str()).map_or_else(
                    || vec![GoalProgress::default(); target.goals.len()],
                    |found| found.progress(&target.goals),
                )
            })
            .collect()
    })
}

/// The slugs whose frames `target`'s progress reads: its own, or its
/// panels' for a mosaic.
#[must_use]
pub(crate) fn progress_slugs(target: &Target) -> Vec<TargetSlug> {
    target.mosaic.as_ref().map_or_else(
        || vec![target.slug.clone()],
        |mosaic| panel_slugs(&target.slug, mosaic),
    )
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use rp_targets::Binning;
    use std::time::Duration;

    fn goal(filter: &str, desired_count: u32) -> AcquisitionGoal {
        AcquisitionGoal {
            filter: filter.to_string(),
            binning: Binning { x: 1, y: 1 },
            quota: GoalQuota::Frames {
                exposure_duration: Duration::from_secs(300),
                desired_count,
            },
            readout_mode: None,
            gain: None,
            offset: None,
        }
    }

    fn mosaic_target(columns: u8, rows: u8) -> Target {
        Target {
            slug: TargetSlug::new("andromeda-m31").unwrap(),
            display_name: "Andromeda M31".to_string(),
            coord: IcrsCoord::try_new(0.712, 41.269).unwrap(),
            catalog_ref: None,
            object_type: None,
            magnitude: None,
            size_arcmin: None,
            position_angle_degrees: Some(10.0),
            mosaic: Some(Mosaic {
                train_id: "main".to_string(),
                columns,
                rows,
                overlap_percent: 15,
                numbers: None,
                anchor: None,
            }),
            active: true,
            goals: vec![goal("L", 10), goal("R", 4)],
            scheduling: None,
            grading: None,
            notes: None,
            created_at: "2026-12-21T00:00:00Z".to_string(),
            updated_at: "2026-12-21T00:00:00Z".to_string(),
            created_by: "operator".to_string(),
            updated_by: "operator".to_string(),
        }
    }

    fn counts(pairs: &[(u32, u32)]) -> Vec<GoalProgress> {
        pairs
            .iter()
            .map(|&(good, total)| GoalProgress::of_frames(good, total, Duration::from_mins(5)))
            .collect()
    }

    #[test]
    fn a_mosaics_time_goal_sums_its_panels_integration_each_capped_at_the_goal() {
        let mut target = mosaic_target(1, 2);
        target.goals = vec![AcquisitionGoal {
            quota: GoalQuota::Integration {
                integration: Duration::from_mins(60),
                fallback_sub: Duration::from_mins(5),
            },
            ..goal("L", 1)
        }];
        // Panel 1 has 70 good minutes of the 60 asked, panel 2 has 15.
        let rows = mosaic_progress_rows(&target, &[counts(&[(14, 16)]), counts(&[(3, 3)])]);
        assert_eq!(
            serde_json::to_value(&rows).unwrap(),
            serde_json::json!([{
                "filter": "L", "binning": "1x1", "integration": "2h", "fallback_sub": "5m",
                "good": 17, "total": 19,
                "good_integration": "1h 15m", "total_integration": "1h 35m"
            }])
        );
    }

    #[test]
    fn a_panel_targets_its_panels_slug_name_and_centre_with_its_mosaics_goals() {
        let target = mosaic_target(1, 2);
        let centre = IcrsCoord::try_new(0.75, 42.5).unwrap();
        let panel = panel_target(&target, 2, centre);
        assert_eq!(panel.slug.as_str(), "andromeda-m31--p2");
        assert_eq!(panel.display_name, "Andromeda M31 P2");
        assert_eq!(panel.coord, centre);
        assert_eq!(panel.mosaic, None);
        assert_eq!(panel.goals, target.goals);
        assert_eq!(panel.position_angle_degrees, Some(10.0));
    }

    fn train(default_angle: Option<f64>, rotator: bool) -> Train {
        use crate::equipment::trains::TrainDevice;
        let mut devices = Vec::new();
        if rotator {
            devices.push(TrainDevice {
                id: "rot".to_string(),
                kind: TrainDeviceKind::Rotator,
            });
        }
        devices.push(TrainDevice {
            id: "cam".to_string(),
            kind: TrainDeviceKind::Camera,
        });
        Train {
            id: "main".to_string(),
            purpose: crate::config::TrainPurpose::Imaging,
            telescope: None,
            focal_length_mm: Some(530.0),
            aperture_mm: None,
            obstruction_mm: None,
            default_position_angle_degrees: default_angle,
            centering: None,
            devices,
        }
    }

    /// On a train with no rotator nothing turns the camera: the panels
    /// stand at the angle it is mounted at, whatever the target's own.
    #[test]
    fn a_train_without_a_rotator_frames_at_its_mounted_angle() {
        let target = mosaic_target(1, 2);
        assert_eq!(mosaic_angle(&train(Some(351.5), false), &target), 351.5);
        assert_eq!(mosaic_angle(&train(None, false), &target), 0.0);
    }

    /// On a train with a rotator the panels stand at the target's
    /// effective angle: its own, else the train's default.
    #[test]
    fn a_train_with_a_rotator_frames_at_the_targets_effective_angle() {
        let mut target = mosaic_target(1, 2);
        assert_eq!(mosaic_angle(&train(Some(351.5), true), &target), 10.0);
        target.position_angle_degrees = None;
        assert_eq!(mosaic_angle(&train(Some(351.5), true), &target), 351.5);
        assert_eq!(mosaic_angle(&train(None, true), &target), 0.0);
    }

    #[test]
    fn a_mosaics_panel_slugs_follow_its_grid() {
        let slugs: Vec<String> = panel_slugs(
            &TargetSlug::new("m31").unwrap(),
            mosaic_target(3, 2).mosaic.as_ref().unwrap(),
        )
        .iter()
        .map(|s| s.as_str().to_string())
        .collect();
        assert_eq!(
            slugs,
            ["m31--p1", "m31--p2", "m31--p3", "m31--p4", "m31--p5", "m31--p6"]
        );
    }

    #[test]
    fn a_mosaics_panel_slugs_carry_its_cells_numbers() {
        let mut target = mosaic_target(1, 3);
        let mosaic = target.mosaic.as_mut().unwrap();
        mosaic.numbers = Some(vec![3, 1, 2]);
        assert_eq!(
            panel_slugs(&target.slug, target.mosaic.as_ref().unwrap()),
            [3, 1, 2].map(|n| target.slug.panel(n))
        );
    }

    /// The panels of `target`'s mosaic, as a 3.89° × 2.59° field places
    /// them at 0°.
    fn placed(target: &Target) -> Vec<PanelTarget> {
        let field = FieldOfView {
            width_degrees: 3.89,
            height_degrees: 2.59,
        };
        let mosaic = target.mosaic.as_ref().unwrap();
        let layout = mosaic.panels(target.coord, field, 0.0).unwrap();
        layout
            .panels
            .iter()
            .map(|panel| PanelTarget {
                number: panel.number,
                target: panel_target(target, panel.number, panel.centre),
            })
            .collect()
    }

    /// A column of three hanging south from its anchor panel is judged at
    /// its middle panel, a step south of the target.
    #[test]
    fn an_anchored_grids_middle_is_its_panels_middle() {
        for ra_hours in [0.0, 6.0, 23.99] {
            let mut target = mosaic_target(1, 3);
            target.coord = IcrsCoord::try_new(ra_hours, 41.269).unwrap();
            target.mosaic.as_mut().unwrap().anchor = Some(1);
            let panels = placed(&target);
            let middle = grid_middle(&target, &panels);
            let expected = panels[1].target.coord;
            assert!(
                (middle.dec_degrees() - expected.dec_degrees()).abs() < 0.01,
                "{middle:?} is not {expected:?}"
            );
            let ra_apart = (middle.ra_hours() - expected.ra_hours() + 12.0).rem_euclid(24.0) - 12.0;
            assert!(ra_apart.abs() < 1e-9, "{middle:?} is not {expected:?}");
        }
    }

    #[test]
    fn a_centred_grids_middle_is_its_target() {
        let target = mosaic_target(2, 2);
        assert_eq!(grid_middle(&target, &placed(&target)), target.coord);
    }

    #[test]
    fn a_single_targets_progress_reads_its_own_slug_and_a_mosaics_its_panels() {
        let mut single = mosaic_target(1, 2);
        single.mosaic = None;
        assert_eq!(progress_slugs(&single), vec![single.slug.clone()]);
        let mosaic = mosaic_target(1, 2);
        assert_eq!(
            progress_slugs(&mosaic),
            vec![mosaic.slug.panel(1), mosaic.slug.panel(2)]
        );
    }

    /// Each goal's count is wanted of every panel; a panel's surplus is
    /// capped at the goal's count, so it never hides another's shortfall.
    #[test]
    fn a_mosaics_progress_sums_its_panels_capping_each_at_the_goal() {
        let target = mosaic_target(1, 2);
        let rows = mosaic_progress_rows(
            &target,
            &[counts(&[(14, 15), (1, 1)]), counts(&[(3, 4), (0, 0)])],
        );
        let wire = serde_json::to_value(&rows).unwrap();
        assert_eq!(wire[0]["desired_count"], 20);
        assert_eq!(wire[0]["good"], 13, "10 of panel 1's 14, and panel 2's 3");
        assert_eq!(wire[0]["total"], 19);
        assert_eq!(wire[1]["desired_count"], 8);
        assert_eq!(wire[1]["good"], 1);
        assert_eq!(wire[1]["total"], 1);
    }

    #[test]
    fn a_panel_with_no_counts_reads_as_zero_in_the_sum() {
        let target = mosaic_target(2, 2);
        let rows = mosaic_progress_rows(&target, &[counts(&[(2, 2)])]);
        let wire = serde_json::to_value(&rows).unwrap();
        assert_eq!(wire[0]["desired_count"], 40);
        assert_eq!(wire[0]["good"], 2);
        assert_eq!(wire[1]["good"], 0);
    }
}
