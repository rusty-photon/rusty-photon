//! Target store MCP tools (`docs/services/rp.md` § Target Store):
//! `add_target` / `get_target` / `list_targets` / `update_target` /
//! `delete_target` / `set_goals`, backed by [`rp_targets::TargetStore`].
//!
//! `get_target_context` reads what a target is checked against and
//! inherits from the rig's config.
//!
//! The store is the sole source of planner targets ([`super::planner`]'s
//! `get_next_target` / `record_exposure` / `get_session_progress` read
//! its active rows); its settings live under the `target_store` config
//! key (`crate::config::target_store`). Progress is derived per read
//! from the frames on disk by [`crate::planner::progress_scan`] — never
//! stored — so `good`/`total` here are the same numbers the planner
//! decides on (rp.md § Progress derivation).

use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock};
use rmcp::{tool, tool_router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::debug;

use rp_targets::{
    AcquisitionGoal, IcrsCoord, Target, TargetSlug, TargetStore, WriteStamp, OPERATOR_WRITER,
};

use crate::config::naming_template::SettingTokens;
use crate::planner::goal_wire::GoalWire;

use super::super::handler::McpHandler;
use super::super::{tool_error, tool_success};
use jiff::Timestamp;

/// Coordinates are the same object when within 10′ of each other
/// (rp-targets.md § Slug allocation). A flat, `cos(dec)`-weighted
/// approximation rather than a full great-circle formula — at this
/// scale the two are indistinguishable, and every case this guards
/// against (a genuine re-add vs. a framing a degree away) is nowhere
/// near the boundary.
const DEDUP_TOLERANCE_DEGREES: f64 = 10.0 / 60.0;

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AddTargetParams {
    /// Catalog name, resolved via `resolve_target`. Mutually exclusive
    /// with `display_name`; not accepted with `source`.
    #[serde(default)]
    pub catalog_ref: Option<String>,
    /// Custom target name. Requires `ra_hours` + `dec_degrees`.
    /// Mutually exclusive with `catalog_ref`; not accepted with
    /// `source` (rp names imports itself).
    #[serde(default)]
    pub display_name: Option<String>,
    /// Required with `display_name` and with `source`; optional with
    /// `catalog_ref` to override the catalog centroid with a
    /// precisely-framed pointing.
    #[serde(default)]
    pub ra_hours: Option<f64>,
    #[serde(default)]
    pub dec_degrees: Option<f64>,
    /// Defaults to true. Not accepted with `source` — imports always
    /// land paused pending operator review.
    #[serde(default)]
    pub active: Option<bool>,
    /// Defaults to `target_store.default_goals` from config when omitted.
    #[serde(default)]
    pub goals: Option<Vec<GoalWire>>,
    /// Per-target scheduling overrides. Omitted fields fall back to
    /// `target_store.default_scheduling` from config.
    #[serde(default)]
    pub scheduling: Option<SchedulingWire>,
    /// Not accepted with `source` — rp writes the provenance line into
    /// `notes` itself for imports.
    #[serde(default)]
    pub notes: Option<String>,
    /// Framing angle in degrees east of north, `0.0 ≤ angle < 360.0`
    /// (rp.md § Target Store → Position angle). Omitted → inherit the
    /// imaging train's configured default at read time. Not accepted
    /// with `source` — imports never carry an angle.
    #[serde(default)]
    pub position_angle_degrees: Option<f64>,
    /// Per-target grading overrides (rp.md § Progress derivation).
    /// Omitted fields fall back to `target_store.default_grading` from
    /// config, and the four ratios past it to rp's own defaults. Not
    /// accepted with `source` — imports carry no thresholds.
    #[serde(default)]
    pub grading: Option<GradingWire>,
    /// The target as a mosaic of panels (rp.md § Mosaics): the imaging
    /// train whose field sizes them, the grid and the overlap. Omitted,
    /// a single frame. Not accepted with `source`.
    #[serde(default)]
    pub mosaic: Option<MosaicWire>,
    /// Selects the import form (rp.md § Target Store → Import form):
    /// bare `ra_hours` + `dec_degrees` plus this typed provenance.
    #[serde(default)]
    pub source: Option<SourceWire>,
}

/// `add_target`'s `source` parameter — typed provenance from a
/// non-operator writer (such as the planetarium bridge).
///
/// `kind` becomes the row's `created_by`/`updated_by` writer identity;
/// all three fields feed the human-readable provenance line in `notes`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct SourceWire {
    /// Writer identity, e.g. `"planetarium-bridge"`. `"operator"` is
    /// reserved for the operator surface and rejected here.
    pub kind: String,
    /// Originating client address, `"ip:port"`.
    pub client: String,
    /// RFC3339 receipt time at the importing service.
    pub received_at: String,
}

/// The wire shape of `add_target`/`update_target`'s `scheduling`
/// parameter — field-for-field [`rp_targets::SchedulingConstraints`].
///
/// Restated here (rather than deriving `JsonSchema` on the crate type
/// directly) because `rp-targets` carries no `schemars` dependency, the
/// same reasoning [`GoalWire`] follows for goals.
#[derive(Debug, Clone, Copy, Default, Deserialize, JsonSchema)]
pub struct SchedulingWire {
    #[serde(default)]
    pub min_altitude_degrees: Option<f64>,
    /// `false` opts the target out of the planner's per-filter Moon
    /// rules (rp.md § Moon Avoidance → A target that opts out).
    #[serde(default)]
    pub avoid_moon: Option<bool>,
    #[serde(default)]
    pub meridian_window_hours: Option<f64>,
}

/// The wire shape of `add_target`/`update_target`'s `grading` parameter.
///
/// Field-for-field [`rp_targets::GradingThresholds`], restated for the same
/// reason as [`SchedulingWire`]. The floats are plain so that one out of
/// range is refused naming its field (`plan_validation`), rather than
/// failing the parameters' parse.
#[derive(Debug, Clone, Copy, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct GradingWire {
    /// Maximum half-flux radius, in pixels.
    pub max_hfr_pixels: Option<f64>,
    /// Minimum detected star count.
    pub min_star_count: Option<u32>,
    /// Maximum PSF eccentricity.
    pub max_eccentricity: Option<f64>,
    /// Minimum signal-to-noise ratio.
    pub min_snr: Option<f64>,
    /// Minimum transparency: the share of a clear sky's starlight that
    /// reached the frame, from 0 to 1. Set nowhere, 0.9; 0 rejects no frame.
    pub min_transparency: Option<f64>,
    /// Maximum background over that of the darker frames around the frame.
    /// Set nowhere, 1.06; a value no frame reaches, such as 1000, rejects
    /// none.
    pub max_background_rise: Option<f64>,
    /// Maximum half-flux radius over the median of the frames around the
    /// frame. Set nowhere, 1.4; a value no frame reaches, such as 1000,
    /// rejects none.
    pub max_hfr_ratio: Option<f64>,
    /// Minimum star count over the clear count of the frame's kind. Set
    /// nowhere, 0.25; 0 rejects no frame.
    pub min_star_count_ratio: Option<f64>,
}

impl From<GradingWire> for rp_targets::GradingThresholds {
    fn from(w: GradingWire) -> Self {
        Self {
            max_hfr_pixels: w.max_hfr_pixels,
            min_star_count: w.min_star_count,
            max_eccentricity: w.max_eccentricity,
            min_snr: w.min_snr,
            min_transparency: w.min_transparency,
            max_background_rise: w.max_background_rise,
            max_hfr_ratio: w.max_hfr_ratio,
            min_star_count_ratio: w.min_star_count_ratio,
        }
    }
}

/// The wire shape of `add_target`/`update_target`'s `mosaic` parameter.
///
/// Field-for-field [`rp_targets::Mosaic`], restated for the same reason
/// as [`SchedulingWire`]. The counts are taken as any integer so that a
/// value out of range is refused naming its field (rp.md § Mosaics),
/// rather than failing the parameters' parse.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MosaicWire {
    /// The imaging train whose field sizes the panels.
    pub train_id: String,
    /// Panels along the frame's width, the sensor's x axis: 1–8.
    pub columns: i64,
    /// Panels along the frame's height: 1–8; columns × rows at least 2.
    pub rows: i64,
    /// How much of a frame two neighbouring panels share, in percent:
    /// 0–50.
    pub overlap_percent: i64,
    /// Each cell's panel number, along each row and then down the rows,
    /// from 1 and each a different one, with gaps allowed. A panel's number
    /// names its slug, so a panel that has frames keeps its number wherever
    /// its cell falls as the grid grows, and a new panel takes one above
    /// every number the grid holds. Omitted, the cells are numbered 1, 2, …
    /// in that order.
    #[serde(default)]
    pub numbers: Option<Vec<i64>>,
    /// The anchor panel, one of the numbers: the panel at the target's
    /// centre, round which the grid lies, as a single frame grown into a
    /// mosaic keeps its frame. Omitted, the grid is centred on the target.
    #[serde(default)]
    pub anchor: Option<i64>,
}

impl From<SchedulingWire> for rp_targets::SchedulingConstraints {
    fn from(w: SchedulingWire) -> Self {
        Self {
            min_altitude_degrees: w.min_altitude_degrees,
            avoid_moon: w.avoid_moon,
            meridian_window_hours: w.meridian_window_hours,
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetTargetParams {
    pub slug: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListTargetsParams {
    #[serde(default)]
    pub active_only: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetTargetContextParams {}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct UpdateTargetParams {
    pub slug: String,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub ra_hours: Option<f64>,
    #[serde(default)]
    pub dec_degrees: Option<f64>,
    #[serde(default)]
    pub active: Option<bool>,
    /// Replaces the target's scheduling overrides wholesale when
    /// present (not a field-wise merge — omit the whole parameter to
    /// leave the existing overrides untouched).
    #[serde(default)]
    pub scheduling: Option<SchedulingWire>,
    #[serde(default)]
    pub notes: Option<String>,
    /// Framing angle in degrees east of north, `0.0 ≤ angle < 360.0`.
    /// The one field with explicit-null semantics (rp.md § Target
    /// Store → Position angle): omitted → untouched; a number → set;
    /// an explicit `null` → cleared back to inherit-the-train-default
    /// — "blank" and "0.0 north-up" must stay distinguishable for the
    /// ui-htmx targets inbox.
    #[serde(default, deserialize_with = "deserialize_patch")]
    #[schemars(with = "Option<f64>")]
    pub position_angle_degrees: Patch<f64>,
    /// Replaces the target's grading overrides wholesale when present,
    /// like `scheduling`; an explicit `null` clears them back to
    /// inherit-`target_store.default_grading` (rp.md § Progress
    /// derivation).
    #[serde(default, deserialize_with = "deserialize_patch")]
    #[schemars(with = "Option<GradingWire>")]
    pub grading: Patch<GradingWire>,
    /// Makes the target a mosaic, or changes its grid, when present; an
    /// explicit `null` makes it a single frame again (rp.md § Mosaics).
    /// The target's frames move into its anchor panel's slug, and back; a
    /// change that would strand a panel's frames is refused.
    #[serde(default, deserialize_with = "deserialize_patch")]
    #[schemars(with = "Option<MosaicWire>")]
    pub mosaic: Patch<MosaicWire>,
}

/// Tri-state PATCH field: distinguishes an absent key (leave the
/// stored value untouched) from an explicit JSON `null` (clear back to
/// inherit) and a present value (set).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Patch<T> {
    /// Key absent — leave the stored value untouched.
    #[default]
    Keep,
    /// Key present as explicit `null` — clear back to inherit.
    Clear,
    /// Key present with a value — replace the stored value.
    Set(T),
}

impl<T> Patch<T> {
    /// What the field holds once patched over `stored`.
    fn over(self, stored: Option<T>) -> Option<T> {
        match self {
            Self::Keep => stored,
            Self::Clear => None,
            Self::Set(value) => Some(value),
        }
    }
}

/// Serde only invokes a field deserializer when the key is present, so
/// a present key maps to [`Patch::Clear`] or [`Patch::Set`] here and
/// `#[serde(default)]` covers absence as [`Patch::Keep`].
fn deserialize_patch<'de, D, T>(deserializer: D) -> Result<Patch<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.map_or(Patch::Clear, Patch::Set))
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DeleteTargetParams {
    pub slug: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SetGoalsParams {
    pub slug: String,
    pub goals: Vec<GoalWire>,
}

#[tool_router(router = tool_router_targets, vis = "pub")]
impl McpHandler {
    #[tool(description = "Create or upsert a target. Supply exactly one of \
                       catalog_ref (resolved via the embedded catalog) or \
                       display_name + ra_hours + dec_degrees. The slug is \
                       derived from catalog_ref, or a kebab-cased \
                       display_name, and resolved against the store: \
                       absent -> created; present and the same object \
                       (coordinates within ~10 arcmin) -> in-place update \
                       (created: false, slug unchanged); present and a \
                       different object -> a suffixed slug is allocated. \
                       goals[] defaults to target_store.default_goals from \
                       config when omitted, each a time goal or a fixed \
                       goal as set_goals takes them; every goal's filter must be \
                       in the connected rig's configured filter roster \
                       (the import form stores the config's own defaults \
                       unchecked). \
                       scheduling overrides fall back field-wise to \
                       target_store.default_scheduling from config when \
                       omitted. \
                       position_angle_degrees is the framing angle in \
                       degrees east of north (at least 0.0, below 360.0); \
                       omitted, the imaging train's configured default \
                       applies at read time. \
                       mosaic {train_id, columns, rows, overlap_percent, \
                       numbers, anchor} makes the target a grid of panels \
                       of an imaging train whose field rp knows (columns \
                       and rows 1-8, at least 2 panels, overlap 0-50 \
                       percent); each panel is imaged under its own slug, \
                       <slug>--p<n>. numbers, optional, gives each cell's \
                       panel number along each row and then down the rows \
                       (omitted: 1, 2, ...), and anchor, optional, names \
                       the panel at the target's centre, round which the \
                       grid lies (omitted: the grid is centred on the \
                       target). A target with Light frames under its own \
                       slug is not made a mosaic here: update_target moves \
                       its frames into an anchor panel. \
                       A third form for importers: bare ra_hours + \
                       dec_degrees + source {kind, client, received_at} — \
                       catalog_ref, display_name, active, notes, \
                       position_angle_degrees, grading and mosaic are \
                       all rejected with source; the import lands paused \
                       (active: false), rp names it by reverse cone-search \
                       against the catalog, dedup is proximity-only \
                       (target_store.import.dedup_arcsec), and only a \
                       still-pending row last written by the same \
                       source.kind is ever upserted in place.")]
    pub(crate) async fn add_target(
        &self,
        Parameters(params): Parameters<AddTargetParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let Some(store) = self.target_store.as_ref() else {
            return Ok(tool_error!("target store not configured"));
        };

        if let Some(source) = &params.source {
            return self.add_target_import(&params, source).await;
        }

        // Every payload rule, in one place, shared with `validate_plan`
        // (rp.md § Plan schema and validation). A writer stops at the
        // first offending field; the structured list is what the
        // read-only tool reports. The per-field parsing below re-runs
        // the same checks as it produces values — belt and braces, and
        // the reason those branches are unreachable rather than dead.
        let payload_errors = super::plan_validation::validate_add_target(
            &params,
            &self.target_store_defaults.default_goals,
            &self.goal_roster(),
            self.setting_tokens(),
            &self.mosaic_trains(),
        );
        if !payload_errors.is_empty() {
            return Ok(tool_error!("{}", render_first(&payload_errors)));
        }

        let (
            display_name,
            ra_hours,
            dec_degrees,
            catalog_ref,
            object_type,
            magnitude,
            size_arcmin,
            base_slug_input,
        ) = match (&params.catalog_ref, &params.display_name) {
            (Some(_), Some(_)) | (None, None) => {
                return Ok(tool_error!(
                    "supply exactly one of catalog_ref or display_name"
                ))
            }
            (Some(cat), None) => {
                let resolved = match crate::planner::catalog::resolve(cat) {
                    crate::planner::catalog::ResolveOutcome::Resolved(v) => v,
                    crate::planner::catalog::ResolveOutcome::NotFound { suggestions } => {
                        return Ok(CallToolResult::error(vec![ContentBlock::text(
                            json!({
                                "error": "target_not_found",
                                "name": cat,
                                "suggestions": suggestions,
                            })
                            .to_string(),
                        )]));
                    }
                };
                let (ra, dec) = match (params.ra_hours, params.dec_degrees) {
                    (Some(ra), Some(dec)) => (ra, dec),
                    (None, None) => (resolved.ra_hours, resolved.dec_degrees),
                    _ => {
                        return Ok(tool_error!(
                            "ra_hours and dec_degrees must both be supplied together"
                        ))
                    }
                };
                (
                    resolved.name.clone(),
                    ra,
                    dec,
                    Some(resolved.name.clone()),
                    Some(resolved.object_type.clone()),
                    resolved.magnitude,
                    resolved.size_arcmin,
                    resolved.name,
                )
            }
            (None, Some(name)) => {
                let (Some(ra), Some(dec)) = (params.ra_hours, params.dec_degrees) else {
                    return Ok(tool_error!(
                        "the display_name form requires ra_hours and dec_degrees"
                    ));
                };
                (name.clone(), ra, dec, None, None, None, None, name.clone())
            }
        };

        // Validate coordinates up front — the newtype admits no
        // out-of-range coordinate by construction, so an out-of-range
        // add is rejected here before any store I/O.
        let coord = match IcrsCoord::try_new(ra_hours, dec_degrees) {
            Ok(c) => c,
            Err(e) => return Ok(tool_error!("{}", e)),
        };

        let base_slug = match TargetSlug::from_display_name(&base_slug_input) {
            Ok(s) => s,
            Err(e) => return Ok(tool_error!("{}", e)),
        };

        let goals = match parse_goals(
            params.goals.as_deref(),
            &self.target_store_defaults.default_goals,
            &self.goal_roster(),
            self.setting_tokens(),
        ) {
            Ok(g) => g,
            Err(e) => return Ok(tool_error!("{}", e)),
        };
        let position_angle_degrees = match validate_position_angle(params.position_angle_degrees) {
            Ok(v) => v,
            Err(e) => return Ok(tool_error!("{}", e)),
        };
        let mosaic = match params.mosaic.as_ref().map(|wire| {
            super::plan_validation::validate_mosaic(wire, &self.mosaic_trains(), "mosaic")
        }) {
            None => None,
            Some(Ok(mosaic)) => Some(mosaic),
            Some(Err(errors)) => return Ok(tool_error!("{}", render_first(&errors))),
        };
        let edits = |row: &Target| {
            same_object(
                ra_hours,
                dec_degrees,
                row.coord.ra_hours(),
                row.coord.dec_degrees(),
            )
        };
        // An in-place edit replaces the stored row's mosaic and angle, and a
        // new row takes whatever frames its slug already has.
        let changes = |row: Option<&Target>| {
            row.is_none_or(|row| {
                row.mosaic != mosaic || row.position_angle_degrees != position_angle_degrees
            })
        };
        let AddHeld {
            slug: final_slug,
            prior,
            hold,
        } = match self
            .hold_for_add(store.as_ref(), &base_slug, edits, changes)
            .await
        {
            Ok(held) => held,
            Err(e) => return Ok(tool_error!("{}", e)),
        };
        let created = prior.is_none();

        let now = format!("{:.3}", Timestamp::now());
        let target = Target {
            slug: final_slug,
            display_name,
            coord,
            catalog_ref,
            object_type,
            magnitude,
            size_arcmin,
            position_angle_degrees,
            mosaic,
            active: params.active.unwrap_or(true),
            goals,
            scheduling: params.scheduling.map(Into::into),
            grading: params.grading.map(Into::into),
            notes: params.notes,
            created_at: now.clone(),
            updated_at: now,
            created_by: OPERATOR_WRITER.to_string(),
            updated_by: OPERATOR_WRITER.to_string(),
        };
        // Only `update_target` moves frames, so an add that a mistaken name
        // lands on another target's row never renames that target's files.
        let checked = self.check_mosaic_change(prior.as_ref(), &target).await;
        let written = match checked {
            Ok(Some(moving)) if moving.light_frames > 0 => Err(format!(
                "mosaic: `{}` has {} Light frames, which the target as added counts only under \
                 `{}`: change the target's mosaic with update_target, which moves them there, or \
                 make it a new target beside it",
                moving.from, moving.light_frames, moving.to
            )),
            Ok(_) => self.write_target(hold, prior, target.clone(), None).await,
            Err(e) => Err(e),
        };
        if let Err(e) = written {
            return Ok(tool_error!("{}", e));
        }

        Ok(tool_success!({
            "slug": target.slug.as_str(),
            "created": created,
            "target": target_to_json(&target),
        }))
    }

    #[tool(description = "Fetch one target with progress derived from the \
                       frames on disk, per goal: a fixed goal's {filter, \
                       binning, exposure_duration, desired_count, good, \
                       total} in frames, a time goal's {filter, binning, \
                       integration, fallback_sub, good, total, \
                       good_integration, total_integration}, met when \
                       good_integration reaches integration. \
                       A mosaic's progress sums its panels' (what the goal \
                       asks times the panels, each panel's good frames or \
                       good_integration capped at the goal), and its panels \
                       lists each panel's number, slug, display_name, coord, \
                       progress and light_frames, along each row and then \
                       down the rows, the anchor panel with anchor: true \
                       (null while the train's field is unknown). \
                       light_frames counts every Light frame under a slug, \
                       whether or not a goal does; a single target carries \
                       its own. \
                       Takes a target's slug, not a panel's.")]
    pub(crate) async fn get_target(
        &self,
        Parameters(params): Parameters<GetTargetParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let Some(store) = self.target_store.as_ref() else {
            return Ok(tool_error!("target store not configured"));
        };
        let slug = match TargetSlug::new(&params.slug) {
            Ok(s) => s,
            Err(e) => return Ok(tool_error!("{}", e)),
        };
        match store.get_target(&slug).await {
            Ok(Some(t)) => {
                let read = self.read_targets(std::slice::from_ref(&t)).await;
                let mut v = json!({ "target": target_to_json(&t) });
                read.extend(&t, &mut v);
                drop(read);
                Ok(tool_success!(v))
            }
            Ok(None) => Ok(tool_error!("{}", no_row_error(&slug))),
            Err(e) => Ok(tool_error!("target store error: {}", e)),
        }
    }

    #[tool(description = "List all targets, each with derived progress, \
                       optionally filtered to active == true. A mosaic \
                       carries its summed progress and its panels as \
                       get_target reports them.")]
    pub(crate) async fn list_targets(
        &self,
        Parameters(params): Parameters<ListTargetsParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let Some(store) = self.target_store.as_ref() else {
            return Ok(tool_error!("target store not configured"));
        };
        let mut targets = match store.list_targets().await {
            Ok(v) => v,
            Err(e) => return Ok(tool_error!("target store error: {}", e)),
        };
        if params.active_only == Some(true) {
            targets.retain(|t| t.active);
        }
        let read = self.read_targets(&targets).await;
        let mut items: Vec<Value> = Vec::with_capacity(targets.len());
        for t in &targets {
            let mut v = target_to_json(t);
            read.extend(t, &mut v);
            items.push(v);
        }
        drop(read);
        Ok(tool_success!({ "targets": items }))
    }

    #[tool(
        description = "What a target is checked against and inherits from the rig's \
                       config, without touching any device or the store. filters: \
                       the filter roster add_target and set_goals validate goal \
                       filters against, each name in equipment.filter_wheels[].filters \
                       once, in config order (empty when no wheel names its filters, \
                       and then any filter is accepted). readout_modes: the list they \
                       validate a goal's readout_mode against, each mode the imaging \
                       trains' cameras list once, in train order and then each \
                       camera's own: what the camera's session read when it \
                       connected, else its configured readout_modes, which rp \
                       records from the camera (empty when none has a list, and \
                       then any mode is accepted). binnings: the square binnings \
                       a goal may take, 1x1 up to the largest an imaging train's \
                       camera takes (the smaller of its max_bin_x and max_bin_y), \
                       from what its session read, else its configured geometry, \
                       which rp records from the camera (empty when none is \
                       known). dark_exposures: the sub lengths the imaging \
                       trains' cameras list in their dark_exposures, once each, \
                       shortest first, as humantime strings (empty when none \
                       lists any); once each of those cameras lists some, a time \
                       goal's fallback_sub is one of them. trains: every optical train's train_id, purpose, \
                       default_position_angle_degrees (null when unset; the angle \
                       get_next_target gives a target without its own on that \
                       train), rotator_id (its sole rotator, null when none or \
                       several), field_of_view_degrees ({width, height} along \
                       the sensor's x and y axes, from its focal_length_mm and its \
                       camera's geometry; null while either is unknown), \
                       pixel_scale_arcsec (what one unbinned pixel sees along the \
                       x axis, from the same two; null likewise) and its own \
                       camera's dark_exposures, shortest first (empty when it \
                       lists none)."
    )]
    pub(crate) async fn get_target_context(
        &self,
        Parameters(_params): Parameters<GetTargetContextParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let mut filters: Vec<String> = Vec::new();
        for name in super::plan_validation::filter_roster(&self.equipment) {
            if !filters.contains(&name) {
                filters.push(name);
            }
        }
        let readout_modes =
            crate::readout_modes::imaging_readout_modes(&self.equipment, &self.trains);
        let binnings = crate::readout_modes::ImagingBinning::of(&self.equipment, &self.trains)
            .square_binnings();
        let dark_exposures =
            crate::readout_modes::ImagingDarkExposures::of(&self.equipment, &self.trains).names();
        let trains: Vec<Value> = self
            .trains
            .trains()
            .iter()
            .map(|train| {
                json!({
                    "train_id": train.id,
                    "purpose": train.purpose,
                    "default_position_angle_degrees": train.default_position_angle_degrees,
                    "rotator_id": train.sole_of_kind(crate::equipment::trains::TrainDeviceKind::Rotator),
                    "field_of_view_degrees": self.train_field(train).map(|field| json!({
                        "width": field.width_degrees,
                        "height": field.height_degrees,
                    })),
                    "pixel_scale_arcsec": self.train_pixel_scale(train),
                    "dark_exposures": self.train_dark_exposures(train),
                })
            })
            .collect();
        debug!(
            filters = filters.len(),
            readout_modes = readout_modes.len(),
            binnings = binnings.len(),
            dark_exposures = dark_exposures.len(),
            trains = trains.len(),
            "described the target context"
        );
        Ok(tool_success!({
            "filters": filters,
            "readout_modes": readout_modes,
            "binnings": binnings,
            "dark_exposures": dark_exposures,
            "trains": trains
        }))
    }

    #[tool(description = "Edit a target's fields in place. Does not touch \
                       the slug, nor the frames on disk but for the move \
                       below. Setting active: true is \
                       how a pending target is accepted into rotation. \
                       scheduling, when supplied, replaces the whole \
                       overrides object (not a field-wise merge). \
                       position_angle_degrees set to an explicit null \
                       clears the framing angle back to \
                       inherit-the-train-default; omitted it is untouched. \
                       mosaic {train_id, columns, rows, overlap_percent, \
                       numbers, anchor} makes the target a mosaic or \
                       changes its grid; an explicit null makes it a \
                       single frame again. A target with frames made a \
                       mosaic round an anchor panel has its files renamed \
                       into that panel's slug, and back when the mosaic is \
                       cleared to its anchor; a rename that fails undoes \
                       the others and refuses the write. Refused when it \
                       would strand Light frames: a target that has them \
                       made a mosaic without an anchor; and while a panel \
                       has them, a new train_id, a new anchor, a grid \
                       without its number or that moves it from its place \
                       among the others, a grid of other columns or rows \
                       with neither numbers nor an anchor, a position angle \
                       that numbers the cells from another corner, and \
                       clearing the block \
                       while a panel other than the anchor has them (a \
                       grid grown or shrunk round the panels that keep \
                       their numbers, a new overlap and a new centre are \
                       accepted). A change of the mosaic or the angle \
                       waits for the target's captures in progress.")]
    pub(crate) async fn update_target(
        &self,
        Parameters(params): Parameters<UpdateTargetParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let Some(store) = self.target_store.as_ref() else {
            return Ok(tool_error!("target store not configured"));
        };
        let slug = match TargetSlug::new(&params.slug) {
            Ok(s) => s,
            Err(e) => return Ok(tool_error!("{}", e)),
        };
        // Absent → untouched, explicit null → cleared back to inherit,
        // a number → validated and set (rp.md § Target Store →
        // Position angle).
        let position_angle_degrees = match params.position_angle_degrees {
            Patch::Set(v) => match validate_position_angle(Some(v)) {
                Ok(v) => v.map_or(Patch::Clear, Patch::Set),
                Err(e) => return Ok(tool_error!("{}", e)),
            },
            unset => unset,
        };
        // Absent → untouched, explicit null → a single frame again, an
        // object → validated and set.
        let mosaic = match &params.mosaic {
            Patch::Keep => Patch::Keep,
            Patch::Clear => Patch::Clear,
            Patch::Set(wire) => {
                match super::plan_validation::validate_mosaic(wire, &self.mosaic_trains(), "mosaic")
                {
                    Ok(mosaic) => Patch::Set(mosaic),
                    Err(errors) => return Ok(tool_error!("{}", render_first(&errors))),
                }
            }
        };
        // Held from before the row is read to after it is written, alone
        // when the write changes where the target's frames or its panels
        // are (rp.md § Mosaics, The target's lock).
        let held = self
            .hold_for_write(&slug, |row| {
                row.is_some_and(|row| {
                    mosaic.clone().over(row.mosaic.clone()) != row.mosaic
                        || position_angle_degrees.over(row.position_angle_degrees)
                            != row.position_angle_degrees
                })
            })
            .await;
        let hold = match held {
            Ok(hold) => hold,
            Err(e) => return Ok(tool_error!("{}", e)),
        };
        let before = match store.get_target(&slug).await {
            Ok(Some(t)) => t,
            Ok(None) => return Ok(tool_error!("{}", no_row_error(&slug))),
            Err(e) => return Ok(tool_error!("target store error: {}", e)),
        };
        let mut target = before.clone();
        if let Some(v) = params.display_name {
            target.display_name = v;
        }
        // Re-validate through the newtype whenever either coordinate moves,
        // so an out-of-range edit is rejected before it reaches the store.
        if params.ra_hours.is_some() || params.dec_degrees.is_some() {
            let ra = params.ra_hours.unwrap_or_else(|| target.coord.ra_hours());
            let dec = params
                .dec_degrees
                .unwrap_or_else(|| target.coord.dec_degrees());
            match IcrsCoord::try_new(ra, dec) {
                Ok(c) => target.coord = c,
                Err(e) => return Ok(tool_error!("{}", e)),
            }
        }
        if let Some(v) = params.active {
            target.active = v;
        }
        if let Some(v) = params.scheduling {
            let errors = super::plan_validation::validate_scheduling(&v, "scheduling");
            if !errors.is_empty() {
                return Ok(tool_error!("{}", render_first(&errors)));
            }
            target.scheduling = Some(v.into());
        }
        if params.notes.is_some() {
            target.notes = params.notes;
        }
        target.position_angle_degrees = position_angle_degrees.over(target.position_angle_degrees);
        // The same tri-state: absent → untouched, explicit null → cleared
        // back to inherit `target_store.default_grading`, an object →
        // replaces the overrides wholesale.
        match params.grading {
            Patch::Keep => {}
            Patch::Clear => target.grading = None,
            Patch::Set(g) => {
                let errors = super::plan_validation::validate_grading(&g, "grading");
                if !errors.is_empty() {
                    return Ok(tool_error!("{}", render_first(&errors)));
                }
                target.grading = Some(g.into());
            }
        }
        target.mosaic = mosaic.over(target.mosaic);
        target.updated_at = format!("{:.3}", Timestamp::now());
        target.updated_by = OPERATOR_WRITER.to_string();
        let written = match self.check_mosaic_change(Some(&before), &target).await {
            Ok(moving) => {
                self.write_target(hold, Some(before), target.clone(), moving)
                    .await
            }
            Err(e) => Err(e),
        };
        if let Err(e) = written {
            return Ok(tool_error!("{}", e));
        }
        Ok(tool_success!({ "target": target_to_json(&target) }))
    }

    #[tool(description = "Remove a target's plan row (deleted: false for \
                       an absent slug). Frames already captured under the \
                       slug are left untouched on disk.")]
    pub(crate) async fn delete_target(
        &self,
        Parameters(params): Parameters<DeleteTargetParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let Some(store) = self.target_store.as_ref() else {
            return Ok(tool_error!("target store not configured"));
        };
        let slug = match TargetSlug::new(&params.slug) {
            Ok(s) => s,
            Err(e) => return Ok(tool_error!("{}", e)),
        };
        // Together with the target's captures, since a target removed while
        // a frame exposes changes nothing about the frame; alone only to
        // settle a move of its frames that was cut short, which no row would
        // be left to judge.
        let pending = |_: Option<&Target>| self.has_unsettled_move(&slug);
        let _hold = match self.hold_for_write(&slug, pending).await {
            Ok(hold) => hold,
            Err(e) => return Ok(tool_error!("{}", e)),
        };
        let deleted = store.delete_target(&slug).await;
        if matches!(deleted, Ok(true)) {
            self.target_locks.note_cleared_anchor(&slug, None);
        }
        match deleted {
            Ok(false) if slug.as_panel().is_some() => Ok(tool_error!("{}", no_row_error(&slug))),
            Ok(deleted) => Ok(tool_success!({ "deleted": deleted })),
            Err(e) => Ok(tool_error!("target store error: {}", e)),
        }
    }

    #[tool(description = "Replace a target's goal set atomically (not a \
                       merge). A goal takes one of two forms: a time goal \
                       {integration, fallback_sub} asks for good integration \
                       in subs of any length, taken at fallback_sub; a fixed \
                       goal {exposure_duration, desired_count} for good frames \
                       of one exposure. A time goal counts every frame of its \
                       filter, binning and camera settings but those a fixed \
                       goal beside it counts. Refused: two goals that could \
                       count the same frame, a time goal whose fallback_sub is \
                       the exposure_duration of a fixed goal of the same \
                       frames, and a fallback_sub no imaging camera has in its \
                       dark_exposures once each lists some. Same filter-roster \
                       validation as add_target.")]
    pub(crate) async fn set_goals(
        &self,
        Parameters(params): Parameters<SetGoalsParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let Some(store) = self.target_store.as_ref() else {
            return Ok(tool_error!("target store not configured"));
        };
        let slug = match TargetSlug::new(&params.slug) {
            Ok(s) => s,
            Err(e) => return Ok(tool_error!("{}", e)),
        };
        let goals = match super::plan_validation::validate_goals(
            &params.goals,
            &self.goal_roster(),
            self.setting_tokens(),
            "goals",
        ) {
            Ok(g) => g,
            Err(errors) => return Ok(tool_error!("{}", render_first(&errors))),
        };
        let stamp = WriteStamp {
            updated_at: format!("{:.3}", Timestamp::now()),
            updated_by: OPERATOR_WRITER.to_string(),
        };
        let _held = self.target_locks.together(&slug).await;
        match store.set_goals(&slug, goals, stamp).await {
            Ok(()) => {}
            Err(rp_targets::TargetStoreError::NotFound { .. }) => {
                return Ok(tool_error!("{}", no_row_error(&slug)));
            }
            Err(e) => return Ok(tool_error!("target store error: {}", e)),
        }
        match store.get_target(&slug).await {
            Ok(Some(t)) => Ok(tool_success!({ "target": target_to_json(&t) })),
            Ok(None) => Ok(tool_error!("{}", no_row_error(&slug))),
            Err(e) => Ok(tool_error!("target store error: {}", e)),
        }
    }
}

impl McpHandler {
    /// The slug an `add_target` writes (rp-targets.md § Slug allocation),
    /// its lock held for the write and its stored row read under it: `base`
    /// when it is free, or when `edits` says the add edits the row it holds
    /// in place, else the lowest free suffix. `changes` says whether the add
    /// changes the mosaic or the angle of the row it finds
    /// ([`Self::hold_for_write`]).
    ///
    /// The slug is chosen before its lock is held, so another add can take
    /// it in between; it is then chosen again.
    async fn hold_for_add(
        &self,
        store: &dyn TargetStore,
        base: &TargetSlug,
        edits: impl Fn(&Target) -> bool + Send + Sync,
        changes: impl Fn(Option<&Target>) -> bool + Send + Sync,
    ) -> Result<AddHeld, String> {
        let store_error = |e: String| format!("target store error: {e}");
        loop {
            let (slug, is_base) = match taken_base(store, base).await.map_err(store_error)? {
                Taken::Free => (base.clone(), true),
                Taken::Row(row) if edits(&row) => (base.clone(), true),
                Taken::Row(_) | Taken::PanelShaped => (
                    allocate_suffix(store, base).await.map_err(store_error)?,
                    false,
                ),
            };
            let hold = self.hold_for_write(&slug, &changes).await?;
            let prior = store
                .get_target(&slug)
                .await
                .map_err(|e| store_error(e.to_string()))?;
            if prior.as_ref().is_none_or(|row| is_base && edits(row)) {
                return Ok(AddHeld { slug, prior, hold });
            }
            debug!(%slug, "another add took the slug first; choosing again");
        }
    }

    /// `add_target`'s import form (rp.md § Target Store → Import form):
    /// bare coordinates plus typed provenance. Naming is rp's job here —
    /// reverse cone-search against the catalog — identity is proximity-only
    /// dedup, and the import always lands paused.
    async fn add_target_import(
        &self,
        params: &AddTargetParams,
        source: &SourceWire,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let Some(store) = self.target_store.as_ref() else {
            return Ok(tool_error!("target store not configured"));
        };
        if let Some(rejected) = reject_import_incompatible_fields(params, source) {
            return Ok(*rejected);
        }
        let (Some(ra_hours), Some(dec_degrees)) = (params.ra_hours, params.dec_degrees) else {
            return Ok(tool_error!(
                "the source form requires ra_hours and dec_degrees"
            ));
        };
        let coord = match IcrsCoord::try_new(ra_hours, dec_degrees) {
            Ok(c) => c,
            Err(e) => return Ok(tool_error!("{}", e)),
        };
        let goals = match parse_goals(
            params.goals.as_deref(),
            &self.target_store_defaults.default_goals,
            &self.goal_roster(),
            self.setting_tokens(),
        ) {
            Ok(g) => g,
            Err(e) => return Ok(tool_error!("{}", e)),
        };

        let import = &self.target_store_defaults.import;
        let all = match store.list_targets().await {
            Ok(v) => v,
            Err(e) => return Ok(tool_error!("target store error: {}", e)),
        };
        let now = format!("{:.3}", Timestamp::now());

        // Identity: proximity-only dedup — the nearest stored row within
        // dedup_arcsec, whatever its name. The catalog_ref-match branch of
        // slug allocation is never consulted for imports: two framings of
        // the same object beyond tolerance are two targets (mosaic panels).
        let dedup_degrees = import.dedup_arcsec / 3600.0;
        let neighbor = all
            .iter()
            .map(|t| {
                (
                    t,
                    flat_separation_degrees(
                        ra_hours,
                        dec_degrees,
                        t.coord.ra_hours(),
                        t.coord.dec_degrees(),
                    ),
                )
            })
            .filter(|(_, separation)| *separation < dedup_degrees)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(t, _)| t);

        if let Some(existing) = neighbor {
            if let Some(refreshed) = self
                .refresh_import_in_place(existing, coord, source, &now)
                .await
            {
                return refreshed;
            }
            // Active, operator-edited, or operator-created: the row is
            // never modified — fall through and create a new pending
            // target beside it (rp.md § Target Store → Import form).
        }

        let naming = self.import_naming(&coord, ra_hours, dec_degrees, &all);

        let base_slug = match TargetSlug::from_display_name(&naming.base_slug_input) {
            Ok(s) => s,
            Err(e) => return Ok(tool_error!("{}", e)),
        };
        // Imports never take over an existing slug — dedup above already
        // decided this is a distinct target, so a collision always
        // suffix-allocates.
        let AddHeld { slug, hold, .. } = match self
            .hold_for_add(store.as_ref(), &base_slug, |_| false, |row| row.is_none())
            .await
        {
            Ok(held) => held,
            Err(e) => return Ok(tool_error!("{}", e)),
        };

        let target = Target {
            slug,
            display_name: naming.display_name,
            coord,
            catalog_ref: naming.catalog_ref,
            object_type: naming.object_type,
            magnitude: naming.magnitude,
            size_arcmin: naming.size_arcmin,
            // Imports never carry a framing angle — the operator enters
            // one in the ui-htmx targets inbox; until then the train
            // default applies.
            position_angle_degrees: None,
            // Imports are single frames: the operator makes a mosaic.
            mosaic: None,
            active: false,
            goals,
            scheduling: params.scheduling.map(Into::into),
            grading: None,
            notes: Some(provenance_line(source)),
            created_at: now.clone(),
            updated_at: now,
            created_by: source.kind.clone(),
            updated_by: source.kind.clone(),
        };
        if let Err(e) = self.write_target(hold, None, target.clone(), None).await {
            return Ok(tool_error!("{}", e));
        }
        Ok(tool_success!({
            "slug": target.slug.as_str(),
            "created": true,
            "target": target_to_json(&target),
        }))
    }

    /// The import form's refresh-in-place (rp.md § Target Store → Import
    /// form): a still-pending row unedited since the same importer wrote
    /// it takes new coordinates and provenance; slug, `display_name`, and
    /// goals stay. `None` when the row is protected — the caller creates a
    /// new pending target beside it.
    async fn refresh_import_in_place(
        &self,
        existing: &Target,
        coord: IcrsCoord,
        source: &SourceWire,
        now: &str,
    ) -> Option<Result<CallToolResult, rmcp::ErrorData>> {
        let slug = &existing.slug;
        let hold = match self.hold_for_write(slug, |_| false).await {
            Ok(hold) => hold,
            Err(e) => return Some(Ok(tool_error!("{}", e))),
        };
        // Read again under the hold: a write that moved the target's frames
        // can have come between the listing and it.
        let mut target = match self.target_store.as_ref()?.get_target(slug).await {
            Ok(row) => row?,
            Err(e) => return Some(Ok(tool_error!("target store error: {}", e))),
        };
        if target.active || target.updated_by != source.kind {
            return None;
        }
        let before = target.clone();
        target.coord = coord;
        target.notes = Some(provenance_line(source));
        target.updated_at = now.to_string();
        target.updated_by = source.kind.clone();
        if let Err(e) = self
            .write_target(hold, Some(before), target.clone(), None)
            .await
        {
            return Some(Ok(tool_error!("{}", e)));
        }
        Some(Ok(tool_success!({
            "slug": target.slug.as_str(),
            "created": false,
            "target": target_to_json(&target),
        })))
    }

    /// Naming for an import: one reverse cone-search over the one
    /// logical catalog; coverage bounds naming quality only, never
    /// import correctness.
    fn import_naming(
        &self,
        coord: &IcrsCoord,
        ra_hours: f64,
        dec_degrees: f64,
        all: &[Target],
    ) -> ImportNaming {
        let import = &self.target_store_defaults.import;
        let tolerances = rp_catalog::NearestTolerances {
            dso_arcmin: import.naming_tolerance_arcmin,
            star_arcmin: import.star_naming_tolerance_arcmin,
        };
        if let Some(hit) = crate::planner::catalog::nearest(coord, &tolerances) {
            let name = hit.target.name.clone();
            // The plain name is reserved for a dead-center import
            // of an object no stored target already claims; any
            // other hit reads as *how this framing differs*.
            let sole_claim = !all
                .iter()
                .any(|t| t.catalog_ref.as_deref() == Some(name.as_str()));
            let centered = hit.separation_arcmin * 60.0 <= import.dedup_arcsec;
            let display = if sole_claim && centered {
                name.clone()
            } else {
                offset_display_name(&name, hit.east_offset_arcmin, hit.north_offset_arcmin)
            };
            ImportNaming {
                display_name: display,
                catalog_ref: Some(name.clone()),
                object_type: Some(hit.target.object_type.clone()),
                magnitude: hit.target.magnitude,
                size_arcmin: hit.target.size_arcmin,
                base_slug_input: name,
            }
        } else {
            let display = coordinate_name(ra_hours, dec_degrees);
            ImportNaming {
                display_name: display.clone(),
                catalog_ref: None,
                object_type: None,
                magnitude: None,
                size_arcmin: None,
                base_slug_input: display,
            }
        }
    }
}

/// What the reverse cone-search names an import: the display name,
/// catalog linkage, and the slug seed.
struct ImportNaming {
    display_name: String,
    catalog_ref: Option<String>,
    object_type: Option<String>,
    magnitude: Option<f64>,
    size_arcmin: Option<f64>,
    base_slug_input: String,
}

/// The import form rejects every field rp derives itself (rp.md
/// § Target Store → Import form); each rejection explains where the
/// value comes from instead. Also rejects a writer identity that is
/// empty or claims to be the operator.
fn reject_import_incompatible_fields(
    params: &AddTargetParams,
    source: &SourceWire,
) -> Option<Box<CallToolResult>> {
    if params.catalog_ref.is_some() || params.display_name.is_some() {
        return Some(Box::new(tool_error!(
            "catalog_ref and display_name are not accepted with source — rp names imports itself"
        )));
    }
    if params.active.is_some() {
        return Some(Box::new(tool_error!(
            "active is not accepted with source — imports always land paused (active: false)"
        )));
    }
    if params.position_angle_degrees.is_some() {
        return Some(Box::new(tool_error!(
            "position_angle_degrees is not accepted with source — imports \
             never carry a framing angle (it is entered by the operator)"
        )));
    }
    if params.notes.is_some() {
        return Some(Box::new(tool_error!(
            "notes is not accepted with source — rp writes the provenance line itself"
        )));
    }
    if params.grading.is_some() {
        return Some(Box::new(tool_error!(
            "grading is not accepted with source — imports inherit \
             target_store.default_grading until the operator sets thresholds"
        )));
    }
    if params.mosaic.is_some() {
        return Some(Box::new(tool_error!(
            "mosaic is not accepted with source — imports land as single \
             frames, which the operator makes mosaics"
        )));
    }
    if source.kind.trim().is_empty() || source.kind == OPERATOR_WRITER {
        return Some(Box::new(tool_error!(
            "source.kind must be a non-empty writer identity other than {:?}",
            OPERATOR_WRITER
        )));
    }
    None
}

/// Boundary validation for the per-target framing angle, sharing the
/// domain (and validator) of the per-train config default
/// ([`crate::config::PositionAngleDegrees`]), with the error naming
/// the tool parameter. The angle returned is the one the validator
/// holds, so a `-0.0` is stored as `0.0`.
fn validate_position_angle(value: Option<f64>) -> Result<Option<f64>, String> {
    value
        .map(|v| {
            crate::config::PositionAngleDegrees::try_new(v)
                .map(crate::config::PositionAngleDegrees::value)
                .map_err(|e| format!("position_angle_degrees: {e}"))
        })
        .transpose()
}

/// Renders the first [`FieldError`] of a validation pass into the flat
/// string the write tools return. The structured list is what
/// `validate_plan` reports; a writer stops at the first offending
/// field, so it only ever needs this one.
fn render_first(errors: &[rusty_photon_config::driver::FieldError]) -> String {
    errors
        .first()
        .map_or_else(String::new, |e| format!("{}: {}", e.path, e.msg))
}

fn same_object(ra1_hours: f64, dec1_degrees: f64, ra2_hours: f64, dec2_degrees: f64) -> bool {
    flat_separation_degrees(ra1_hours, dec1_degrees, ra2_hours, dec2_degrees)
        < DEDUP_TOLERANCE_DEGREES
}

/// Flat, `cos(dec)`-weighted angular separation in degrees, wrap-correct
/// in RA. At arcsecond-to-arcminute dedup scales the flat approximation
/// is indistinguishable from the great-circle distance.
fn flat_separation_degrees(
    ra1_hours: f64,
    dec1_degrees: f64,
    ra2_hours: f64,
    dec2_degrees: f64,
) -> f64 {
    let mut ra_diff_hours = (ra1_hours - ra2_hours).rem_euclid(24.0);
    if ra_diff_hours > 12.0 {
        ra_diff_hours -= 24.0;
    }
    let ra_deg_diff = ra_diff_hours * 15.0 * dec1_degrees.to_radians().cos();
    let dec_diff = dec1_degrees - dec2_degrees;
    ra_deg_diff.hypot(dec_diff)
}

/// The goals an `add_target` stores: the call's own, held to the goal
/// rules, or the config's defaults as they stand when it names none. An
/// import stores them whatever the rig has (rp.md § Import form); every
/// other form has had them checked by
/// [`validate_add_target`](super::plan_validation::validate_add_target).
fn parse_goals(
    wire: Option<&[GoalWire]>,
    defaults: &[AcquisitionGoal],
    roster: &super::plan_validation::GoalRoster,
    settings: SettingTokens,
) -> Result<Vec<AcquisitionGoal>, String> {
    wire.map_or_else(
        || Ok(defaults.to_vec()),
        |wire_goals| {
            super::plan_validation::validate_goals(wire_goals, roster, settings, "goals")
                .map_err(|errors| render_first(&errors))
        },
    )
}

/// The human-readable provenance line an import writes into `notes` —
/// display data, never parsed. Refreshed wholesale on an in-place
/// import upsert, which is safe because only rows the importer itself
/// last wrote are ever upserted.
fn provenance_line(source: &SourceWire) -> String {
    format!(
        "Imported via {} from {} at {}",
        source.kind, source.client, source.received_at
    )
}

/// The offset display form for a framed import of a catalog object —
/// `"NGC 7000 +8′E −4′N"`: East = Δα·cos δ and North = Δδ of the framing
/// from the catalog centroid, reading as *how this framing differs*.
fn offset_display_name(base: &str, east_arcmin: f64, north_arcmin: f64) -> String {
    let mut name = base.to_string();
    for (value, axis) in [(east_arcmin, 'E'), (north_arcmin, 'N')] {
        if let Some(component) = offset_component(value, axis) {
            name.push(' ');
            name.push_str(&component);
        }
    }
    name
}

/// One offset component, rendered to 0.1′ with a trailing `.0` stripped
/// (`+8′E`, `+0.3′E`); `None` under 0.05′. Typography matches the design
/// doc: U+2032 prime, U+2212 minus.
fn offset_component(value_arcmin: f64, axis: char) -> Option<String> {
    let magnitude = value_arcmin.abs();
    if magnitude < 0.05 {
        return None;
    }
    let sign = if value_arcmin < 0.0 { '\u{2212}' } else { '+' };
    let rendered = format!("{magnitude:.1}");
    let rendered = rendered.strip_suffix(".0").unwrap_or(&rendered);
    Some(format!("{sign}{rendered}\u{2032}{axis}"))
}

/// The last minute of right ascension, 23h59m. `IcrsCoord` bounds RA to
/// `[0, 24)`, but [`truncated_minutes`]' rounding to the micro-minute
/// carries an RA a hair below 24 h to 24h00m, which names as this.
const RA_LAST_MINUTE: u32 = 24 * 60 - 1;

/// The last minute of declination, ±90°00′, which the pole reaches.
const DEC_LAST_MINUTE: u32 = 90 * 60;

/// The display name for an import with no catalog neighbor: IAU-style
/// truncation `Jhhmm±ddmm` (`"J2059+4432"`). Its slug comes from
/// [`TargetSlug::from_display_name`] like every other name's
/// (`"j2059p4432"`, `"j0530-0045"`), so an operator who adds the same
/// name by hand lands on the same slug.
fn coordinate_name(ra_hours: f64, dec_degrees: f64) -> String {
    let (ra_hh, ra_mm) = truncated_minutes(ra_hours, RA_LAST_MINUTE);
    let (dec_dd, dec_mm) = truncated_minutes(dec_degrees.abs(), DEC_LAST_MINUTE);
    let sign = if dec_degrees < 0.0 { '-' } else { '+' };
    format!("J{ra_hh:02}{ra_mm:02}{sign}{dec_dd:02}{dec_mm:02}")
}

/// Splits a non-negative value into truncated `(whole, minutes)` — the
/// IAU convention truncates rather than rounds. Decimal inputs like
/// `1.9` h sit a hair *below* the exact minute boundary in binary
/// floating point (`1.9 * 60` = 53.999…96), so round to a micro-minute
/// first: truncation then reflects the intended coordinate, not its
/// representation. The minutes stop at `last_minute`, the last one the
/// coordinate's range holds.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
#[expect(
    clippy::as_conversions,
    reason = "coordinates are bounded (RA < 1,440 arc-minutes, |dec| <= 5,400), far inside u32; no total f64-to-u32 spelling exists"
)]
fn truncated_minutes(value: f64, last_minute: u32) -> (u32, u32) {
    let total_minutes = (((value * 60.0 * 1e6).round() / 1e6) as u32).min(last_minute);
    (total_minutes / 60, total_minutes % 60)
}

/// The slug an `add_target` writes, the row it finds there, and the hold
/// it writes under ([`McpHandler::hold_for_add`]).
struct AddHeld {
    slug: TargetSlug,
    /// The stored row the add edits in place; `None` for a new target.
    prior: Option<Target>,
    hold: super::mosaics::WriteHold,
}

/// What a base slug finds in the store at add time.
enum Taken {
    /// No row holds it, and it is not a panel's shape.
    Free,
    /// A row holds it.
    Row(Box<Target>),
    /// It has a mosaic panel's shape, `--p` and digits at its end, which
    /// is reserved for panels whatever the store holds (rp-targets.md
    /// § Identity: the slug), so it is suffixed as a taken base is.
    PanelShaped,
}

/// Whether `base` is free for a new target (rp-targets.md § Slug
/// allocation).
async fn taken_base(store: &dyn TargetStore, base: &TargetSlug) -> Result<Taken, String> {
    if base.is_panel_shaped() {
        debug!(slug = %base, "the base slug has a panel's shape; it is suffixed");
        return Ok(Taken::PanelShaped);
    }
    match store.get_target(base).await {
        Ok(None) => Ok(Taken::Free),
        Ok(Some(row)) => Ok(Taken::Row(Box::new(row))),
        Err(e) => Err(e.to_string()),
    }
}

/// The error for a slug that names no target-store row: for a panel's
/// slug, that the tool takes its mosaic's (rp.md § Mosaics, Panel
/// identity).
fn no_row_error(slug: &TargetSlug) -> String {
    match slug.as_panel() {
        Some((base, number)) => format!(
            "no target with slug {:?}; a mosaic's panel has no row of its own, so for panel \
             {number} of the mosaic `{}` pass the mosaic's slug",
            slug.as_str(),
            base.as_str()
        ),
        None => format!("no target with slug {:?}", slug.as_str()),
    }
}

/// Lowest unused `"{base}-{n}"` for `n` from 2. Terminates by the
/// pigeonhole principle (rp-targets.md § Slug allocation): the store
/// holds finitely many targets, so some suffix is always free.
async fn allocate_suffix(store: &dyn TargetStore, base: &TargetSlug) -> Result<TargetSlug, String> {
    let mut n: u32 = 2;
    loop {
        let candidate = TargetSlug::new(&format!("{base}-{n}")).map_err(|e| e.to_string())?;
        match store.get_target(&candidate).await {
            Ok(None) => return Ok(candidate),
            Ok(Some(_)) => {
                n = n
                    .checked_add(1)
                    .ok_or_else(|| "slug suffix space exhausted".to_string())?;
            }
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// The MCP wire shape of one target is [`Target`]'s **derived**
/// `Serialize` (rp.md § Target MCP tools) — no hand-keyed re-statement.
/// The derived shape and the [`GoalWire`] input shape agree because
/// `Binning` serializes as its canonical `"AxB"` string and a goal's
/// durations as humantime; `grading` rides along as `null`
/// on a target that inherits `target_store.default_grading` rather than
/// overriding it.
fn target_to_json(t: &Target) -> Value {
    // Infallible for `Target` (string map keys, infallible Serialize
    // impls); `Null` could only surface a serializer bug.
    serde_json::to_value(t).unwrap_or(Value::Null)
}

/// One per-goal progress row (rp.md § Progress derivation): the goal's
/// wire shape plus the scan counters. `#[serde(flatten)]` embeds
/// [`GoalWire`] verbatim — one declaration, no re-keyed copy — so a
/// row's goal part is byte-for-byte the `goals[]` shape `set_goals`
/// accepts (including the `desired_count` or `integration` key).
#[derive(Debug, Serialize)]
pub(crate) struct ProgressRow {
    #[serde(flatten)]
    goal: GoalWire,
    /// Frames the goal counts that grading did not demonstrably reject.
    good: u32,
    /// Every frame the goal counts.
    total: u32,
    /// A time goal's `good` frames' summed exposure, as a humantime
    /// string: what it is measured by.
    #[serde(skip_serializing_if = "Option::is_none")]
    good_integration: Option<String>,
    /// A time goal's `total` frames' summed exposure.
    #[serde(skip_serializing_if = "Option::is_none")]
    total_integration: Option<String>,
}

impl ProgressRow {
    /// The row for `goal` with its progress.
    pub(crate) fn new(
        goal: &AcquisitionGoal,
        progress: crate::planner::progress_scan::GoalProgress,
    ) -> Self {
        let of_time_goal = |integration: std::time::Duration| match goal.quota {
            rp_targets::GoalQuota::Integration { .. } => {
                Some(humantime::format_duration(integration).to_string())
            }
            rp_targets::GoalQuota::Frames { .. } => None,
        };
        Self {
            goal: GoalWire::from(goal),
            good: progress.good,
            total: progress.total,
            good_integration: of_time_goal(progress.good_integration),
            total_integration: of_time_goal(progress.total_integration),
        }
    }
}

/// What reading a set of targets derives beyond their stored rows: the
/// frames under every slug their progress reads (rp.md § Progress
/// derivation, § Mosaics).
pub(crate) struct TargetReads<'a> {
    handler: &'a McpHandler,
    frames: std::collections::HashMap<String, crate::planner::progress_scan::SlugFrames>,
}

impl TargetReads<'_> {
    /// `target`'s per-goal progress rows: its own frames', or for a
    /// mosaic its panels' summed (rp.md § Mosaics, Reading it).
    pub(crate) fn progress_rows(&self, target: &Target) -> Vec<ProgressRow> {
        if target.mosaic.is_some() {
            let panels = super::mosaics::panels_progress(target, &self.frames);
            super::mosaics::mosaic_progress_rows(target, &panels)
        } else {
            let counts = super::mosaics::panel_progress(target, &self.frames);
            progress_rows(target, &counts)
        }
    }

    /// Add `target`'s `progress`, and a mosaic's `panels` or a single
    /// target's own `light_frames`, to `value`, a JSON object (rp.md
    /// § Target MCP tools).
    fn extend(&self, target: &Target, value: &mut Value) {
        let Some(map) = value.as_object_mut() else {
            return;
        };
        map.insert("progress".to_owned(), json!(self.progress_rows(target)));
        if target.mosaic.is_some() {
            map.insert(
                "panels".to_owned(),
                self.handler.panels_json(target, &self.frames),
            );
        } else {
            map.insert(
                "light_frames".to_owned(),
                json!(super::mosaics::light_frames(&target.slug, &self.frames)),
            );
        }
    }
}

impl McpHandler {
    /// Scan the frames every one of `targets`' progress reads, in one
    /// walk, each target's graded against its effective thresholds
    /// (rp.md § Progress derivation). There is one definition of a
    /// target's progress: the target tools and the planner's progress
    /// tools read it here, and `get_next_target` from the same scan
    /// (`scan_frames`).
    pub(crate) async fn read_targets(&self, targets: &[Target]) -> TargetReads<'_> {
        let mut slugs: Vec<Target> = Vec::new();
        for target in targets {
            match target.mosaic {
                None => slugs.push(target.clone()),
                Some(_) => slugs.extend(super::mosaics::progress_slugs(target).into_iter().map(
                    |slug| Target {
                        slug,
                        mosaic: None,
                        ..target.clone()
                    },
                )),
            }
        }
        let refs: Vec<&Target> = slugs.iter().collect();
        TargetReads {
            handler: self,
            frames: self.scan_frames(&refs, None).await,
        }
    }

    /// The rig's optical trains as a mosaic is checked against (rp.md
    /// § Mosaics): each one's purpose and whether `rp` knows its field.
    pub(crate) fn mosaic_trains(&self) -> super::plan_validation::MosaicTrains {
        super::plan_validation::MosaicTrains {
            trains: self
                .trains
                .trains()
                .iter()
                .map(|train| super::plan_validation::MosaicTrain {
                    id: train.id.clone(),
                    imaging: train.purpose == crate::config::TrainPurpose::Imaging,
                    field_known: self.train_field(train).is_some(),
                })
                .collect(),
        }
    }
}

/// Pair a target's goals with the counts the on-disk scan derived for
/// them. `counts` comes back from
/// [`crate::planner::progress_scan::scan_target`] in goal order, so the
/// zip is positional; a short `counts` (only possible if the two ever
/// disagreed about goal count) reports zeros rather than panicking.
pub(crate) fn progress_rows(
    t: &Target,
    counts: &[crate::planner::progress_scan::GoalProgress],
) -> Vec<ProgressRow> {
    t.goals
        .iter()
        .enumerate()
        .map(|(i, g)| ProgressRow::new(g, counts.get(i).copied().unwrap_or_default()))
        .collect()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn offset_component_renders_to_tenth_arcmin_with_trailing_zero_stripped() {
        assert_eq!(offset_component(8.0, 'E').unwrap(), "+8\u{2032}E");
        assert_eq!(offset_component(-4.0, 'N').unwrap(), "\u{2212}4\u{2032}N");
        assert_eq!(offset_component(0.3, 'E').unwrap(), "+0.3\u{2032}E");
        assert_eq!(offset_component(12.34, 'N').unwrap(), "+12.3\u{2032}N");
    }

    #[test]
    fn offset_component_omits_under_a_twentieth_arcmin() {
        assert_eq!(offset_component(0.04, 'E'), None);
        assert_eq!(offset_component(-0.04, 'N'), None);
    }

    #[test]
    fn offset_display_name_matches_the_design_doc_example() {
        assert_eq!(
            offset_display_name("NGC 7000", 8.0, -4.0),
            "NGC 7000 +8\u{2032}E \u{2212}4\u{2032}N"
        );
    }

    #[test]
    fn offset_display_name_degenerates_to_the_plain_name() {
        assert_eq!(offset_display_name("NGC 7000", 0.01, -0.02), "NGC 7000");
    }

    #[test]
    fn coordinate_name_truncates_iau_style() {
        // The design doc's own example shape: Jhhmm±ddmm, truncated.
        assert_eq!(coordinate_name(20.99, 44.54), "J2059+4432");
        assert_eq!(coordinate_name(5.5, -0.75), "J0530-0045");
    }

    /// The import's slug is the one `add_target` derives from the same
    /// name, so a hand-added "J2059+4432" edits the imported row in place.
    #[test]
    fn a_coordinate_name_derives_its_slug_like_any_name() {
        for (ra_hours, dec_degrees, slug) in
            [(20.99, 44.54, "j2059p4432"), (5.5, -0.75, "j0530-0045")]
        {
            let name = coordinate_name(ra_hours, dec_degrees);
            assert_eq!(
                TargetSlug::from_display_name(&name).unwrap().as_str(),
                slug,
                "{name}"
            );
        }
    }

    #[test]
    fn coordinate_name_names_an_ra_a_hair_below_24h_as_its_last_minute() {
        // Rounding to the micro-minute carries both to 24h00m; the
        // second is the RA of the largest `f64` below 360°.
        for ra_hours in [23.999_999_992, 359.999_999_999_999_94 / 15.0] {
            assert_eq!(coordinate_name(ra_hours, 90.0), "J2359+9000", "{ra_hours}");
        }
    }

    #[test]
    fn flat_separation_is_wrap_correct_in_ra() {
        let separation = flat_separation_degrees(23.999, 0.0, 0.001, 0.0);
        assert!(separation < 0.05, "wrapped separation was {separation}");
    }

    #[test]
    fn provenance_line_names_kind_client_and_receipt_time() {
        let source = SourceWire {
            kind: "planetarium-bridge".to_string(),
            client: "192.0.2.10:52441".to_string(),
            received_at: "2026-07-30T01:23:45.678Z".to_string(),
        };
        assert_eq!(
            provenance_line(&source),
            "Imported via planetarium-bridge from 192.0.2.10:52441 at 2026-07-30T01:23:45.678Z"
        );
    }

    // Pins the empty-sky fixture point the import BDD suite uses for the
    // coordinate-form naming scenario: no deep-sky object within 10' and
    // no star within 2' at the default tolerances. If a catalog expansion
    // ever populates this spot, move both this test and the scenario.
    #[test]
    fn empty_sky_fixture_point_has_no_catalog_neighbor() {
        let coord = IcrsCoord::try_new(1.9, -44.9).unwrap();
        let tolerances = rp_catalog::NearestTolerances {
            dso_arcmin: 10.0,
            star_arcmin: 2.0,
        };
        assert_eq!(crate::planner::catalog::nearest(&coord, &tolerances), None);
    }

    // The tri-state contract of update_target's
    // position_angle_degrees (rp.md § Target Store → Position angle):
    // absent → untouched, explicit null → clear, number → set.
    #[test]
    fn update_params_distinguish_absent_null_and_value_position_angles() {
        let absent: UpdateTargetParams = serde_json::from_value(json!({ "slug": "m31" })).unwrap();
        assert_eq!(absent.position_angle_degrees, Patch::Keep);

        let cleared: UpdateTargetParams =
            serde_json::from_value(json!({ "slug": "m31", "position_angle_degrees": null }))
                .unwrap();
        assert_eq!(cleared.position_angle_degrees, Patch::Clear);

        let set: UpdateTargetParams =
            serde_json::from_value(json!({ "slug": "m31", "position_angle_degrees": 254.5 }))
                .unwrap();
        assert_eq!(set.position_angle_degrees, Patch::Set(254.5));
    }

    #[test]
    fn position_angle_validation_bounds_the_move_rotator_domain() {
        assert_eq!(validate_position_angle(None).unwrap(), None);
        assert_eq!(validate_position_angle(Some(0.0)).unwrap(), Some(0.0));
        assert_eq!(
            validate_position_angle(Some(359.999)).unwrap(),
            Some(359.999)
        );
        for bad in [360.0, -0.001, f64::NAN, f64::INFINITY] {
            let err = validate_position_angle(Some(bad)).unwrap_err();
            assert!(err.contains("position_angle_degrees"), "{err}");
        }
    }

    #[test]
    fn a_negative_zero_position_angle_is_stored_as_zero() {
        // `-0.0 == 0.0`, so the sign is what the assertion reads.
        let angle = validate_position_angle(Some(-0.0)).unwrap().unwrap();
        assert!(angle.is_sign_positive(), "{angle:?}");
    }
}
