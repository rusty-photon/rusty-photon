//! Tool classes for safety enforcement (rp.md § Safety → In-Flight
//! Tool Calls).
//!
//! Every tool in the catalog is either **gated** — it moves the mount
//! towards the sky or exposes the optics to it — or **ungated**. The
//! class drives exactly two behaviours: which calls the safety gate
//! refuses with [`safety_unsafe_error`] while conditions are unsafe
//! (checked at dispatch in `ServerHandler::call_tool`), and which
//! in-flight calls the unsafe transition cancels
//! ([`super::inflight::InFlight::cancel_for_safety`]). Both read the
//! class of the call, [`call_class`]: the tool's class, except that
//! `capture` is classed by its arguments, gated for a call whose frame
//! needs the sky ([`capture_needs_the_sky`]). A tool that stops or
//! secures (`park`, `abort_slew`, `close_cover`, ...) is never gated,
//! because it is what the transition itself does, and every indoor
//! actuator stays available so an unsafe hour can still go to darks,
//! bias, panel flats and cooling (tenet 1 of docs/workspace.md § Project
//! Tenets).
//!
//! There is no default class: [`class_of`] returns `None` for a name
//! that is in neither list, and the unit test below walks the merged
//! tool router so a new tool that forgets to name its class fails the
//! build rather than silently landing in one class or the other.
//!
//! The built-in table is a default, not a verdict: the operator's
//! `safety.gate` config (rp.md § Configuration) moves tools across the
//! line, and [`ClassTable`] is the effective table after those
//! overrides — the one the dispatch, the registry and
//! `get_safety_status` all read. A tool-provider's tools join the table
//! at startup ([`ClassTable::with_catalog`]): gated unless the
//! registration opts one out, with the operator's override winning over
//! both (rp.md § Tool Provider Registration).

use std::collections::BTreeMap;

use rmcp::model::{ErrorCode, ErrorData, JsonObject};
use rp_vocabulary::FrameType;
use rusty_photon_config::driver::FieldError;
use serde::de::DeserializeOwned;
use serde::Deserialize;

use crate::config::GateOverrides;
use crate::persistence::LightSource;

/// Whether a tool call is refused while unsafe and cancelled by the
/// unsafe transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolClass {
    /// Moves the mount towards the sky or exposes the optics: refused
    /// with `SafetyUnsafe` while conditions are unsafe, cancelled by
    /// the unsafe transition.
    Gated,
    /// Reads, stop/secure commands, and indoor actuators: answers
    /// whatever the conditions and runs to completion through an
    /// unsafe transition.
    Ungated,
}

/// Tools the safety gate refuses and the unsafe transition cancels.
///
/// `unpark` and `set_tracking` move nothing by themselves but are the
/// door to motion; the guiding trio are guide pulses (mount motion)
/// through optics that should be covered; `open_cover` exposes the
/// optics; `acknowledge_meridian_flip` starts the meridian flip, a
/// half-turn of the mount, whose own entry in the registry the unsafe
/// transition cancels.
pub const GATED: &[&str] = &[
    "slew",
    "center_on_target",
    "unpark",
    "set_tracking",
    "dither",
    "start_guiding",
    "resume_guiding",
    "open_cover",
    "acknowledge_meridian_flip",
];

/// Every other tool in the catalog. Listed explicitly rather than
/// derived as "not gated" so the no-default invariant holds: a tool
/// missing from both lists has no class.
pub const UNGATED: &[&str] = &[
    // camera
    "capture",
    "get_camera_info",
    // imaging
    "compute_image_stats",
    "measure_basic",
    "estimate_background",
    "detect_stars",
    "measure_stars",
    "compute_snr",
    // filter wheel
    "set_filter",
    "get_filter",
    // cover / calibrator
    "get_cover_state",
    "close_cover",
    "calibrator_on",
    "calibrator_off",
    // focuser
    "move_focuser",
    "get_focuser_position",
    "get_focuser_temperature",
    // mount
    "sync_mount",
    "get_mount_position",
    "get_tracking",
    "park",
    "get_park_state",
    "abort_slew",
    // rotator
    "move_rotator",
    "get_rotator_position",
    // plate solve
    "plate_solve",
    // guider
    "stop_guiding",
    "pause_guiding",
    "get_guiding_stats",
    // safety
    "get_safety_status",
    // observing conditions
    "get_observing_conditions",
    // cooling
    "start_cooldown",
    "get_cooling_status",
    "start_warmup",
    // planner
    "resolve_target",
    "compute_alt_az",
    "compute_transit",
    "compute_rise_set",
    "compute_meridian_flip",
    "get_sun_position",
    "get_twilight",
    "get_moon_position",
    "compute_moon_separation",
    "get_site",
    "get_local_sidereal_time",
    "get_target_status",
    "get_next_target",
    "get_night",
    "record_exposure",
    "get_session_progress",
    "list_frames",
    "get_flats_needed",
    // a frame's grade
    "record_grading",
    "get_meridian_status",
    // targets
    "add_target",
    "get_target",
    "list_targets",
    "update_target",
    "delete_target",
    "set_goals",
    "get_target_context",
    // optical trains
    "get_train_info",
    "get_refocus_plan",
    // train lease: moves and exposes nothing, and acquiring stays
    // allowed while unsafe; the unsafe transition ends every lease
    "acquire_train_lease",
    "renew_train_lease",
    "release_train_lease",
    "list_train_leases",
    // published exposure model
    "publish_exposure_model",
    "get_exposure_model",
    // plan schema / validation
    "get_plan_schema",
    "validate_plan",
    // power: dawn cuts power whatever the weather, and the night
    // schedule checks the sky before dusk powers anything up
    "disconnect_device",
    "connect_device",
    "get_switch",
    "set_switch",
    "restart_service",
    "get_power_map",
    "power_up",
    "power_down",
    // a dark test frame that keeps nothing, as an unsafe hour allows
    "check_camera",
];

/// The built-in class of a catalog tool.
///
/// `None` for a name in neither list (an unknown tool, or a new one
/// that has not yet been classified). The effective class after
/// operator overrides is [`ClassTable::class_of`].
#[must_use]
pub fn class_of(tool: &str) -> Option<ToolClass> {
    if GATED.contains(&tool) {
        Some(ToolClass::Gated)
    } else if UNGATED.contains(&tool) {
        Some(ToolClass::Ungated)
    } else {
        None
    }
}

/// The class of one call of `tool`, whose class in the table is
/// `class`.
///
/// The table's class, except for `capture`: ungated as a tool, it is
/// gated for a call whose frame needs the sky (rp.md § Capture Tool
/// Details, *Light source*). Such a call is refused while unsafe, so an
/// orchestrator pauses at its next sky frame wherever the unsafe
/// transition lands, and cancelled by the transition when it is in
/// flight, so the caller learns its frame died for safety. A dark, a
/// bias or a panel-lit frame is taken whatever the conditions and runs
/// on through the transition. The dispatch reads this once, before it
/// registers the call, so the refusal and the cancellation cannot
/// disagree.
#[must_use]
pub fn call_class(tool: &str, class: ToolClass, arguments: Option<&JsonObject>) -> ToolClass {
    if class == ToolClass::Ungated && tool == "capture" && capture_arguments_need_the_sky(arguments)
    {
        ToolClass::Gated
    } else {
        class
    }
}

/// [`capture_needs_the_sky`] read from a capture's raw arguments. A
/// `frame_type` or `light_source` that does not parse counts as needing
/// the sky: rp cannot tell what the frame is, and the tool router
/// refuses the call as invalid params once it is dispatched.
fn capture_arguments_need_the_sky(arguments: Option<&JsonObject>) -> bool {
    match (
        argument::<FrameType>(arguments, "frame_type"),
        argument::<LightSource>(arguments, "light_source"),
    ) {
        (Ok(frame_type), Ok(light_source)) => capture_needs_the_sky(frame_type, light_source),
        _ => true,
    }
}

/// One optional argument, read as the tool router reads it: absent and
/// `null` are both `None`.
fn argument<T: DeserializeOwned>(
    arguments: Option<&JsonObject>,
    name: &str,
) -> Result<Option<T>, serde_json::Error> {
    arguments
        .and_then(|arguments| arguments.get(name))
        .map_or(Ok(None), Option::<T>::deserialize)
}

/// Whether a `capture` asks for a frame that needs the sky.
///
/// A `Dark` or `Bias` needs no light and a frame the panel lights needs
/// no sky; a `Light`, a sky flat and a capture that does not say what
/// lights it all do. A caller that never names its light source is
/// refused, not trusted. [`call_class`] gates such a capture.
#[must_use]
pub const fn capture_needs_the_sky(
    frame_type: Option<FrameType>,
    light_source: Option<LightSource>,
) -> bool {
    match (frame_type, light_source) {
        (Some(FrameType::Dark | FrameType::Bias), _)
        | (Some(FrameType::Flat) | None, Some(LightSource::Panel)) => false,
        (Some(FrameType::Light), _)
        | (Some(FrameType::Flat) | None, Some(LightSource::Sky) | None) => true,
    }
}

/// The JSON-RPC error code of a safety refusal (`SafetyUnsafe`).
///
/// In the implementation-defined range the MCP spec leaves to servers
/// (`-32000..=-32019`). Pinned by rp.md § Safety → In-Flight Tool Calls
/// and mirrored by `rp-mcp-client`'s `SAFETY_UNSAFE_CODE`.
pub const SAFETY_UNSAFE_CODE: ErrorCode = ErrorCode(-32010);

/// The one-line message on every safety refusal.
pub const SAFETY_UNSAFE_MESSAGE: &str = "safety: conditions are unsafe";

/// The `SafetyUnsafe` error a gated tool is answered with while unsafe.
///
/// Code [`SAFETY_UNSAFE_CODE`], `data.reason` `"safety"`, `data.monitor`
/// naming an unsafe monitor (`null` when none can be named).
#[must_use]
pub fn safety_unsafe_error(monitor: Option<&str>) -> ErrorData {
    ErrorData::new(
        SAFETY_UNSAFE_CODE,
        SAFETY_UNSAFE_MESSAGE,
        Some(serde_json::json!({ "reason": "safety", "monitor": monitor })),
    )
}

/// The effective class table: the built-in [`GATED`] / [`UNGATED`]
/// default with the operator's `safety.gate` overrides applied. One
/// table drives the gate and the cancellation alike — there is one
/// class.
#[derive(Debug, Clone)]
pub struct ClassTable {
    classes: BTreeMap<String, ToolClass>,
}

impl Default for ClassTable {
    fn default() -> Self {
        Self::built_in()
    }
}

impl ClassTable {
    /// The built-in table, no overrides.
    #[must_use]
    pub fn built_in() -> Self {
        let classes = GATED
            .iter()
            .map(|name| ((*name).to_owned(), ToolClass::Gated))
            .chain(
                UNGATED
                    .iter()
                    .map(|name| ((*name).to_owned(), ToolClass::Ungated)),
            )
            .collect();
        Self { classes }
    }

    /// The built-in table with `overrides` applied: every name in
    /// `gated` becomes gated, every name in `ungated` ungated.
    ///
    /// # Errors
    ///
    /// Returns every offending entry, with its dotted config path
    /// (`safety.gate.gated.0`): a name that is not in the catalog, or a
    /// name listed on both sides. Same rules as [`override_errors`] —
    /// this is the constructor the startup path uses after the config
    /// loader already ran them, so a failure here is a programming
    /// error rather than an operator one.
    pub fn with_overrides(overrides: &GateOverrides) -> Result<Self, Vec<FieldError>> {
        Self::with_catalog(overrides, &[])
    }

    /// The full catalog's table: the built-in default, then every
    /// tool-provider tool with the class its registration gives it,
    /// then `overrides` on top — a `safety.gate` entry naming a
    /// provider tool wins over the registration's own `gate` key
    /// (rp.md § Tool Provider Registration).
    ///
    /// # Errors
    ///
    /// Returns every offending override entry, with its dotted config
    /// path: a name that is neither a built-in nor a provider tool, or a
    /// name listed on both sides. The config loader could only defer
    /// the unknown-name check while a provider was registered, so this
    /// is where such a name is finally rejected — at startup, before
    /// the first client is answered.
    pub fn with_catalog(
        overrides: &GateOverrides,
        provider_tools: &[(String, ToolClass)],
    ) -> Result<Self, Vec<FieldError>> {
        let errors = override_errors_against(overrides, |name| {
            class_of(name).is_some() || provider_tools.iter().any(|(tool, _)| tool == name)
        });
        if !errors.is_empty() {
            return Err(errors);
        }
        let mut table = Self::built_in();
        for (name, class) in provider_tools {
            table.classes.insert(name.clone(), *class);
        }
        for name in &overrides.gated {
            table.classes.insert(name.clone(), ToolClass::Gated);
        }
        for name in &overrides.ungated {
            table.classes.insert(name.clone(), ToolClass::Ungated);
        }
        Ok(table)
    }

    /// The effective class of `tool`, or `None` for a name that is not
    /// in the catalog.
    #[must_use]
    pub fn class_of(&self, tool: &str) -> Option<ToolClass> {
        self.classes.get(tool).copied()
    }

    /// The gated tools, in name order — what `get_safety_status`
    /// reports and the startup log prints.
    #[must_use]
    pub fn gated(&self) -> Vec<&str> {
        self.classes
            .iter()
            .filter(|(_, class)| **class == ToolClass::Gated)
            .map(|(name, _)| name.as_str())
            .collect()
    }
}

/// Validate a `safety.gate` block against the built-in catalog.
///
/// For the config loader and the setup page's save (rp.md § In-Flight Tool
/// Calls → Operator overrides): each name must exist in the catalog,
/// and a name may not be on both sides. Every offending entry is
/// reported with its dotted path so a UI can point at it. Empty means
/// valid.
#[must_use]
pub fn override_errors(overrides: &GateOverrides) -> Vec<FieldError> {
    override_errors_against(overrides, |name| class_of(name).is_some())
}

/// [`override_errors`] against a caller-defined catalog.
///
/// `is_known` says whether a name is a tool the override may name. The
/// config loader passes "a built-in, or anything at all while a tool
/// provider is registered" (the provider's tools are only known at
/// startup); [`ClassTable::with_catalog`] passes the merged catalog.
#[must_use]
pub fn override_errors_against(
    overrides: &GateOverrides,
    is_known: impl Fn(&str) -> bool,
) -> Vec<FieldError> {
    let mut errors = Vec::new();
    for (index, name) in overrides.gated.iter().enumerate() {
        if overrides.ungated.contains(name) {
            errors.push(FieldError {
                path: format!("safety.gate.gated.{index}"),
                msg: format!("tool `{name}` is listed as both gated and ungated"),
            });
        } else if !is_known(name) {
            errors.push(unknown_tool("gated", index, name));
        }
    }
    for (index, name) in overrides.ungated.iter().enumerate() {
        // The both-sides case was already reported on the gated side.
        if !overrides.gated.contains(name) && !is_known(name) {
            errors.push(unknown_tool("ungated", index, name));
        }
    }
    errors
}

fn unknown_tool(list: &str, index: usize, name: &str) -> FieldError {
    FieldError {
        path: format!("safety.gate.{list}.{index}"),
        msg: format!("unknown tool `{name}`: safety.gate names must exist in the tool catalog"),
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::mcp::McpHandler;

    fn catalog() -> BTreeSet<String> {
        McpHandler::merged_tool_router()
            .list_all()
            .into_iter()
            .map(|tool| tool.name.to_string())
            .collect()
    }

    fn overrides(gated: &[&str], ungated: &[&str]) -> GateOverrides {
        GateOverrides {
            gated: gated.iter().map(|s| (*s).to_owned()).collect(),
            ungated: ungated.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    /// The no-default invariant: a tool that reaches the catalog
    /// without a class fails here, naming the offender.
    #[test]
    fn every_catalog_tool_has_a_class() {
        let unclassified: Vec<String> = catalog()
            .into_iter()
            .filter(|name| class_of(name).is_none())
            .collect();
        assert!(
            unclassified.is_empty(),
            "tools without a class (add them to GATED or UNGATED in mcp/gate.rs): {unclassified:?}"
        );
    }

    /// It writes a record and moves nothing, and the night's grading runs
    /// after an unsafe end as well.
    #[test]
    fn record_grading_is_ungated() {
        assert_eq!(class_of("record_grading"), Some(ToolClass::Ungated));
    }

    /// The reverse: a classified name that no longer exists in the
    /// catalog is a stale entry, not a harmless one.
    #[test]
    fn every_classified_tool_is_in_the_catalog() {
        let catalog = catalog();
        let stale: Vec<&str> = GATED
            .iter()
            .chain(UNGATED.iter())
            .copied()
            .filter(|name| !catalog.contains(*name))
            .collect();
        assert!(
            stale.is_empty(),
            "classified tools missing from the catalog: {stale:?}"
        );
    }

    #[test]
    fn no_tool_is_in_both_lists() {
        let both: Vec<&str> = GATED
            .iter()
            .copied()
            .filter(|name| UNGATED.contains(name))
            .collect();
        assert!(
            both.is_empty(),
            "tools listed as both gated and ungated: {both:?}"
        );
    }

    /// The built-in gated set, pinned: a change to it is a design
    /// change (rp.md § In-Flight Tool Calls) and should show up here.
    #[test]
    fn the_gated_set_matches_the_design_table() {
        let gated: BTreeSet<&str> = GATED.iter().copied().collect();
        let expected: BTreeSet<&str> = [
            "slew",
            "center_on_target",
            "unpark",
            "set_tracking",
            "dither",
            "start_guiding",
            "resume_guiding",
            "open_cover",
            "acknowledge_meridian_flip",
        ]
        .into_iter()
        .collect();
        assert_eq!(gated, expected);
    }

    fn capture_call(arguments: &serde_json::Value) -> ToolClass {
        call_class("capture", ToolClass::Ungated, arguments.as_object())
    }

    /// rp.md § Capture Tool Details, *Light source*, read from the
    /// call's own arguments: a capture is gated for a call whose frame
    /// needs the sky.
    #[test]
    fn a_capture_is_gated_for_a_call_whose_frame_needs_the_sky() {
        use serde_json::json;
        use ToolClass::{Gated, Ungated};
        let cases = [
            (json!({ "frame_type": "Dark" }), Ungated),
            (json!({ "frame_type": "Bias" }), Ungated),
            (
                json!({ "frame_type": "Flat", "light_source": "panel" }),
                Ungated,
            ),
            (json!({ "light_source": "panel" }), Ungated),
            (
                json!({ "frame_type": "Dark", "light_source": null }),
                Ungated,
            ),
            (json!({ "frame_type": "Light", "target": "m31" }), Gated),
            (
                json!({ "frame_type": "Flat", "light_source": "sky" }),
                Gated,
            ),
            (json!({ "frame_type": "Flat" }), Gated),
            (json!({ "light_source": "sky" }), Gated),
            (json!({ "frame_type": null, "light_source": null }), Gated),
            (json!({ "camera_id": "cam", "duration": "1s" }), Gated),
        ];
        for (arguments, class) in cases {
            assert_eq!(capture_call(&arguments), class, "capture {arguments}");
        }
        assert_eq!(call_class("capture", Ungated, None), Gated);
    }

    /// A frame rp cannot read is not trusted to need no sky.
    #[test]
    fn a_capture_whose_frame_does_not_parse_needs_the_sky() {
        use serde_json::json;
        for arguments in [
            json!({ "frame_type": "dark" }),
            json!({ "frame_type": 3 }),
            json!({ "frame_type": "Flat", "light_source": "Panel" }),
            json!({ "frame_type": "Dark", "light_source": "lamp" }),
        ] {
            assert_eq!(
                capture_call(&arguments),
                ToolClass::Gated,
                "capture {arguments}"
            );
        }
    }

    /// Only `capture` reads its arguments, and only when its class is
    /// ungated: an operator who gates `capture` gates every capture.
    #[test]
    fn every_other_call_keeps_its_tools_class() {
        let dark = serde_json::json!({ "frame_type": "Dark" });
        let light = serde_json::json!({ "frame_type": "Light" });
        assert_eq!(
            call_class("capture", ToolClass::Gated, dark.as_object()),
            ToolClass::Gated
        );
        assert_eq!(call_class("slew", ToolClass::Gated, None), ToolClass::Gated);
        assert_eq!(
            call_class("park", ToolClass::Ungated, None),
            ToolClass::Ungated
        );
        assert_eq!(
            call_class("set_filter", ToolClass::Ungated, light.as_object()),
            ToolClass::Ungated
        );
    }

    /// rp.md § Capture Tool Details, *Light source*: the while-unsafe
    /// table, every frame type (untyped included) against every light
    /// source.
    #[test]
    fn only_darks_bias_and_panel_lit_frames_need_no_sky() {
        use FrameType::{Bias, Dark, Flat, Light};
        use LightSource::{Panel, Sky};
        let cases = [
            (Some(Dark), None, false),
            (Some(Dark), Some(Panel), false),
            (Some(Dark), Some(Sky), false),
            (Some(Bias), None, false),
            (Some(Bias), Some(Panel), false),
            (Some(Bias), Some(Sky), false),
            (Some(Flat), Some(Panel), false),
            (None, Some(Panel), false),
            (Some(Flat), None, true),
            (Some(Flat), Some(Sky), true),
            (None, None, true),
            (None, Some(Sky), true),
            (Some(Light), None, true),
            (Some(Light), Some(Panel), true),
            (Some(Light), Some(Sky), true),
        ];
        for (frame_type, light_source, needs_the_sky) in cases {
            assert_eq!(
                capture_needs_the_sky(frame_type, light_source),
                needs_the_sky,
                "frame_type {frame_type:?}, light_source {light_source:?}"
            );
        }
    }

    #[test]
    fn class_of_reports_each_class_and_unknown() {
        assert_eq!(class_of("slew"), Some(ToolClass::Gated));
        assert_eq!(class_of("park"), Some(ToolClass::Ungated));
        assert_eq!(class_of("no_such_tool"), None);
    }

    /// The wire shape rp.md pins: `-32010`, `data.reason`, `data.monitor`.
    #[test]
    fn the_safety_unsafe_error_carries_code_reason_and_monitor() {
        let error = safety_unsafe_error(Some("weather-watcher"));
        assert_eq!(error.code, ErrorCode(-32010));
        assert_eq!(error.message, SAFETY_UNSAFE_MESSAGE);
        let data = error.data.expect("data expected");
        assert_eq!(data["reason"], "safety");
        assert_eq!(data["monitor"], "weather-watcher");
    }

    #[test]
    fn the_safety_unsafe_error_names_no_monitor_as_null() {
        let error = safety_unsafe_error(None);
        let data = error.data.expect("data expected");
        assert!(data["monitor"].is_null(), "got: {data}");
    }

    #[test]
    fn the_built_in_table_matches_the_lists() {
        let table = ClassTable::built_in();
        assert_eq!(table.class_of("slew"), Some(ToolClass::Gated));
        assert_eq!(table.class_of("capture"), Some(ToolClass::Ungated));
        assert_eq!(table.class_of("no_such_tool"), None);
        let gated: BTreeSet<&str> = table.gated().into_iter().collect();
        assert_eq!(gated, GATED.iter().copied().collect());
    }

    #[test]
    fn an_override_moves_a_tool_across_the_gate_in_both_directions() {
        let table = ClassTable::with_overrides(&overrides(&["move_focuser"], &["open_cover"]))
            .expect("valid overrides");
        assert_eq!(table.class_of("move_focuser"), Some(ToolClass::Gated));
        assert_eq!(table.class_of("open_cover"), Some(ToolClass::Ungated));
        // Everything else is untouched.
        assert_eq!(table.class_of("slew"), Some(ToolClass::Gated));
        assert_eq!(table.class_of("capture"), Some(ToolClass::Ungated));
        let gated = table.gated();
        assert!(gated.contains(&"move_focuser"), "got: {gated:?}");
        assert!(!gated.contains(&"open_cover"), "got: {gated:?}");
        assert!(
            gated.windows(2).all(|pair| pair[0] < pair[1]),
            "gated list must be sorted: {gated:?}"
        );
    }

    #[test]
    fn an_unknown_tool_is_rejected_naming_its_entry() {
        let errors = override_errors(&overrides(&["slew", "no_such_tool"], &["nor_this"]));
        let paths: Vec<&str> = errors.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, ["safety.gate.gated.1", "safety.gate.ungated.0"]);
        assert!(errors[0].msg.contains("no_such_tool"), "{}", errors[0].msg);
        assert!(errors[1].msg.contains("nor_this"), "{}", errors[1].msg);
        assert!(ClassTable::with_overrides(&overrides(&["no_such_tool"], &[])).is_err());
    }

    #[test]
    fn a_tool_on_both_sides_is_rejected_once_on_the_gated_side() {
        let errors = override_errors(&overrides(&["open_cover"], &["open_cover"]));
        assert_eq!(errors.len(), 1, "got: {errors:?}");
        assert_eq!(errors[0].path, "safety.gate.gated.0");
        assert!(
            errors[0].msg.contains("both gated and ungated"),
            "{}",
            errors[0].msg
        );
    }

    #[test]
    fn empty_overrides_are_valid_and_change_nothing() {
        let errors = override_errors(&GateOverrides::default());
        assert!(errors.is_empty(), "{errors:?}");
        let table = ClassTable::with_overrides(&GateOverrides::default()).expect("valid");
        assert_eq!(table.gated(), ClassTable::built_in().gated());
    }

    fn provider_tools() -> Vec<(String, ToolClass)> {
        vec![
            ("classify_image_quality".to_owned(), ToolClass::Ungated),
            ("measure_wavefront".to_owned(), ToolClass::Gated),
        ]
    }

    /// Provider tools join the table with the class their registration
    /// gave them, and show up in the gated list like a built-in.
    #[test]
    fn provider_tools_join_the_table_with_their_registration_class() {
        let table =
            ClassTable::with_catalog(&GateOverrides::default(), &provider_tools()).expect("valid");
        assert_eq!(
            table.class_of("classify_image_quality"),
            Some(ToolClass::Ungated)
        );
        assert_eq!(table.class_of("measure_wavefront"), Some(ToolClass::Gated));
        assert_eq!(table.class_of("slew"), Some(ToolClass::Gated));
        assert!(table.gated().contains(&"measure_wavefront"));
        assert!(!table.gated().contains(&"classify_image_quality"));
    }

    /// The operator's `safety.gate` wins over the registration's `gate`
    /// key, in both directions.
    #[test]
    fn an_override_on_a_provider_tool_wins_over_the_registration() {
        let table = ClassTable::with_catalog(
            &overrides(&["classify_image_quality"], &["measure_wavefront"]),
            &provider_tools(),
        )
        .expect("valid");
        assert_eq!(
            table.class_of("classify_image_quality"),
            Some(ToolClass::Gated)
        );
        assert_eq!(
            table.class_of("measure_wavefront"),
            Some(ToolClass::Ungated)
        );
    }

    /// A name in neither the built-in nor the provider catalog is the
    /// deferred rejection the loader could not make: it fails here.
    #[test]
    fn an_override_naming_no_catalog_tool_fails_with_providers_too() {
        let errors =
            ClassTable::with_catalog(&overrides(&["no_such_tool"], &[]), &provider_tools())
                .expect_err("unknown name");
        assert_eq!(errors[0].path, "safety.gate.gated.0");
        assert!(errors[0].msg.contains("no_such_tool"), "{}", errors[0].msg);
    }

    /// The loader's deferral: with `is_known` accepting anything, only
    /// the both-sides rule still fires.
    #[test]
    fn override_errors_against_an_open_catalog_only_reports_both_sides() {
        let errors = override_errors_against(&overrides(&["anything", "x"], &["x"]), |_| true);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].path, "safety.gate.gated.1");
    }
}
