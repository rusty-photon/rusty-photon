//! The rp side of a target's mosaic (rp.md § Mosaics).
//!
//! Its panels as the train frames them, a panel resolved from its slug,
//! the frames under a set of slugs, the progress a mosaic sums from its
//! panels, and the writes that would strand a panel's frames.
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
pub(crate) use crate::planner::mosaic_blocks::PanelOf;
use crate::planner::progress_scan::{GoalProgress, SlugFrames};

use super::super::handler::McpHandler;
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

/// The slugs of a mosaic's panels, in panel order: known whatever the
/// train's field, since the grid alone numbers them.
#[must_use]
pub(crate) fn panel_slugs(slug: &TargetSlug, mosaic: &Mosaic) -> Vec<TargetSlug> {
    (1..=mosaic.panel_count()).map(|n| slug.panel(n)).collect()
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

    /// The panels of `target`'s mosaic, in panel order, each as the
    /// target it images as; `None` for a single target, and for a mosaic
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
    /// grading and scheduling.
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
            return Err(unknown());
        };
        if number > mosaic.panel_count() {
            return Err(format!(
                "no target with slug {:?}: the mosaic `{}` has {} panels",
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

    /// Refuse a change of `slug`'s mosaic from `before` to `after` that
    /// would strand frames or give a panel what is not its own (rp.md
    /// § Mosaics, Writing the block), since a panel's frames are counted
    /// by its slug: making a target with Light frames under its own slug a
    /// mosaic, and changing the train or the grid, or clearing the block,
    /// while a panel has Light frames; and making a target a mosaic, or
    /// changing its grid, while a new panel's slug already holds Light
    /// frames or is a stored target's. A new overlap moves the panels and
    /// keeps their frames theirs.
    ///
    /// # Errors
    ///
    /// The message saying which frames or which target, and why.
    pub(crate) async fn check_mosaic_change(
        &self,
        slug: &TargetSlug,
        before: Option<&Mosaic>,
        after: Option<&Mosaic>,
    ) -> Result<(), String> {
        match (before, after) {
            (None, None) => Ok(()),
            (None, Some(after)) => {
                let stranded = self.light_frames_under(std::slice::from_ref(slug)).await;
                if let Some((_, frames)) = stranded.first() {
                    return Err(format!(
                        "mosaic: `{}` has {frames} Light frames under its own slug, which no \
                         panel of a mosaic counts; make the mosaic a new target beside it",
                        slug.as_str()
                    ));
                }
                self.check_new_panels(slug, after).await
            }
            (Some(before), after) => {
                if after.is_some_and(|after| !before.renumbers(after)) {
                    return Ok(());
                }
                let stranded = self.light_frames_under(&panel_slugs(slug, before)).await;
                if stranded.is_empty() {
                    return match after {
                        Some(after) => self.check_new_panels(slug, after).await,
                        None => Ok(()),
                    };
                }
                let listed = stranded
                    .iter()
                    .map(|(panel, frames)| format!("{panel}: {frames}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let change = if after.is_some() {
                    "a new train_id, columns or rows would number another place by each \
                     panel's slug and leave its frames to it"
                } else {
                    "a single frame counts no panel's frames"
                };
                Err(format!(
                    "mosaic: the panels of `{}` have Light frames ({listed}); {change}; keep \
                     the grid, or make the new framing a new target beside it",
                    slug.as_str()
                ))
            }
        }
    }

    /// Refuse the panels of `after`, `slug`'s new grid, when one of their
    /// slugs is a stored target's, whose row and frames the panel would
    /// share, or already holds Light frames, which a deleted mosaic's grid
    /// took at its own panels' places and the panel would count. A store
    /// that cannot be read refuses the write, since it cannot be told
    /// whether a panel would share a target's row.
    async fn check_new_panels(&self, slug: &TargetSlug, after: &Mosaic) -> Result<(), String> {
        let panels = panel_slugs(slug, after);
        if let Some(store) = self.target_store.as_ref() {
            for panel in &panels {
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
        let adopted = self.light_frames_under(&panels).await;
        if adopted.is_empty() {
            return Ok(());
        }
        let listed = adopted
            .iter()
            .map(|(panel, frames)| format!("{panel}: {frames}"))
            .collect::<Vec<_>>()
            .join(", ");
        Err(format!(
            "mosaic: the slugs of `{}`'s panels already hold Light frames ({listed}), taken \
             where another grid put its panels, which these panels would count; make the \
             mosaic a new target beside it",
            slug.as_str()
        ))
    }

    /// The `panels` a mosaic target reports (rp.md § Mosaics, Reading
    /// it): `[{number, slug, display_name, coord, progress}]` in panel
    /// order, or `null` while its panels are not known. `frames` holds
    /// the frames the scan found under the panels' slugs.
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
                        json!({
                            "number": panel.number,
                            "slug": panel.target.slug.as_str(),
                            "display_name": panel.target.display_name,
                            "coord": panel.target.coord,
                            "progress": super::targets::progress_rows(&panel.target, &counts),
                        })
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

/// The per-goal counts of each of a mosaic's panels, in panel order, from
/// the scan's `frames`, by the panels' slugs alone.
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
