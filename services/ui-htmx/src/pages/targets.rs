//! The targets inbox (`/targets`) — rp's target store as an operator
//! surface (`docs/services/ui-htmx.md` "Targets inbox").
//!
//! Pending targets await review, active targets sit in the roster
//! section, and the per-target review page edits display name, notes,
//! the framing position angle, and the acquisition goals, then activates
//! or discards the target.
//!
//! Every read and write rides rp's MCP-only target tools through the
//! [`crate::targets_client`] seam, the filter roster, the cameras'
//! readout modes and train position-angle defaults included
//! (`get_target_context`). The htmx
//! swap unit is `#targets-page` — the inbox and the review form are
//! alternate states of that one element.

use std::collections::BTreeSet;

use axum::extract::{Form, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue};
use axum::response::{IntoResponse, Response};
use maud::{html, Html};
use serde_json::{json, Map, Value};
use tracing::debug;

use crate::pages::{layout_with_nav, NavTab};
use crate::targets_client::TargetsError;
use crate::{AppState, RpState};

/// Page title for the targets routes.
const TITLE: &str = "rusty-photon · targets";

/// The stale-goal badge text — a goal whose filter the rig's roster no
/// longer carries would fail mid-session at capture time.
const GOAL_FLAG: &str = "not in the rig's filter roster";

/// The stale-goal badge text for a goal whose readout mode none of the
/// rig's imaging cameras lists any more, which `capture` refuses.
const MODE_FLAG: &str = "not a readout mode of the rig's cameras";

fn is_htmx(headers: &HeaderMap) -> bool {
    headers.contains_key("HX-Request")
}

/// Wrap a `#targets-page` fragment in the full page unless htmx asked.
fn respond(state: &AppState, fragment: Html, headers: &HeaderMap) -> Response {
    if is_htmx(headers) {
        fragment.into_response()
    } else {
        layout_with_nav(TITLE, NavTab::Targets, &state.nav_links(headers), &fragment)
            .into_response()
    }
}

/// Mutation responses push the inbox URL so a browser refresh after an
/// activate/discard lands on `/targets`.
fn with_push_url(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert("HX-Push-Url", HeaderValue::from_static("/targets"));
    response
}

// --- the data joins --------------------------------------------------------

/// One acquisition goal as the page holds it: the tool wire shape's
/// fields as the text an input carries. A camera setting the goal leaves
/// unset (rp.md § Goal camera settings) is an empty string.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Goal {
    filter: String,
    binning: String,
    exposure: String,
    desired_count: String,
    readout_mode: String,
    gain: String,
    offset: String,
}

impl Goal {
    /// A goal object of rp's tool wire (`list_targets` / `get_target`
    /// output), which omits a camera setting the goal leaves unset.
    fn from_wire(goal: &Value) -> Self {
        let text = |key: &str| {
            goal.get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let integer = |key: &str| {
            goal.get(key)
                .and_then(Value::as_i64)
                .map_or_default(|n| n.to_string())
        };
        Self {
            filter: text("filter"),
            binning: text("binning"),
            exposure: text("exposure_duration"),
            desired_count: goal
                .get("desired_count")
                .and_then(Value::as_u64)
                .unwrap_or_default()
                .to_string(),
            readout_mode: text("readout_mode"),
            gain: integer("gain"),
            offset: integer("offset"),
        }
    }

    /// The inbox's one-line summary: `12 × 5m Ha 1x1`, then each camera
    /// setting the goal names — `· High Gain Mode 16BIT · gain 30 ·
    /// offset 30`.
    fn summary(&self) -> String {
        let mut summary = format!(
            "{} × {} {} {}",
            self.desired_count, self.exposure, self.filter, self.binning
        );
        if !self.readout_mode.is_empty() {
            summary.push_str(" · ");
            summary.push_str(&self.readout_mode);
        }
        if !self.gain.is_empty() {
            summary.push_str(" · gain ");
            summary.push_str(&self.gain);
        }
        if !self.offset.is_empty() {
            summary.push_str(" · offset ");
            summary.push_str(&self.offset);
        }
        summary
    }

    /// Every field empty: an unused blank row from "Add goal".
    const fn is_blank(&self) -> bool {
        self.filter.is_empty()
            && self.binning.is_empty()
            && self.exposure.is_empty()
            && self.desired_count.is_empty()
            && self.readout_mode.is_empty()
            && self.gain.is_empty()
            && self.offset.is_empty()
    }
}

/// One store row, parsed leniently from `list_targets` / `get_target`
/// output (`Target`'s derived serialization — rp.md § Target MCP tools).
#[derive(Debug, Clone, Default)]
struct Row {
    slug: String,
    display_name: String,
    active: bool,
    ra_hours: f64,
    dec_degrees: f64,
    catalog_ref: Option<String>,
    object_type: Option<String>,
    magnitude: Option<f64>,
    position_angle_degrees: Option<f64>,
    goals: Vec<Goal>,
    notes: Option<String>,
    created_by: String,
    updated_by: String,
    updated_at: String,
}

fn parse_row(value: &Value) -> Row {
    let text = |field: &str| {
        value
            .get(field)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let opt_text = |field: &str| value.get(field).and_then(Value::as_str).map(str::to_string);
    Row {
        slug: text("slug"),
        display_name: text("display_name"),
        active: value
            .get("active")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        ra_hours: value
            .pointer("/coord/ra_hours")
            .and_then(Value::as_f64)
            .unwrap_or_default(),
        dec_degrees: value
            .pointer("/coord/dec_degrees")
            .and_then(Value::as_f64)
            .unwrap_or_default(),
        catalog_ref: opt_text("catalog_ref"),
        object_type: opt_text("object_type"),
        magnitude: value.get("magnitude").and_then(Value::as_f64),
        position_angle_degrees: value.get("position_angle_degrees").and_then(Value::as_f64),
        goals: value
            .get("goals")
            .and_then(Value::as_array)
            .map_or_default(|goals| goals.iter().map(Goal::from_wire).collect()),
        notes: opt_text("notes"),
        created_by: text("created_by"),
        updated_by: text("updated_by"),
        updated_at: text("updated_at"),
    }
}

/// What the targets pages join in from rp's `get_target_context`: the
/// filter roster and the readout modes goals are validated against, and
/// the imaging trains' configured default position angles (the PA
/// field's inherit hint).
#[derive(Debug, Default)]
struct ConfigJoin {
    filter_roster: BTreeSet<String>,
    /// The imaging cameras' readout modes, in rp's order (the order the
    /// menu offers them in).
    readout_modes: Vec<String>,
    train_defaults: Vec<(String, f64)>,
}

fn config_join(context: &Value) -> ConfigJoin {
    let mut join = ConfigJoin::default();
    if let Some(filters) = context.get("filters").and_then(Value::as_array) {
        join.filter_roster
            .extend(filters.iter().filter_map(Value::as_str).map(str::to_string));
    }
    if let Some(modes) = context.get("readout_modes").and_then(Value::as_array) {
        join.readout_modes
            .extend(modes.iter().filter_map(Value::as_str).map(str::to_string));
    }
    if let Some(trains) = context.get("trains").and_then(Value::as_array) {
        for train in trains {
            let imaging = train
                .get("purpose")
                .and_then(Value::as_str)
                .is_none_or(|p| p == "imaging");
            let id = train
                .get("train_id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if let Some(angle) = train
                .get("default_position_angle_degrees")
                .and_then(Value::as_f64)
            {
                if imaging && !id.is_empty() {
                    join.train_defaults.push((id.to_string(), angle));
                }
            }
        }
    }
    join
}

/// Whether a goal's filter should carry the stale badge: the roster union
/// is non-empty (rp's own permissive rule — no wheels, no validation) and
/// does not contain the filter.
fn goal_flagged(filter: &str, roster: &BTreeSet<String>) -> bool {
    !filter.is_empty() && !roster.is_empty() && !roster.contains(filter)
}

/// Whether a goal's readout mode should carry the stale badge, by rp's
/// rule: the goal names a mode, rp names readout modes, and none of them
/// is it.
fn mode_flagged(mode: &str, modes: &[String]) -> bool {
    !mode.is_empty() && !modes.is_empty() && !modes.iter().any(|m| m == mode)
}

/// Pending first-to-review ordering: newest `updated_at` first (RFC 3339
/// sorts lexicographically). Active rows read as a roster: by name.
fn sort_rows(rows: &mut [Row]) {
    rows.sort_by(|a, b| {
        if a.active == b.active {
            if a.active {
                a.display_name.cmp(&b.display_name)
            } else {
                b.updated_at.cmp(&a.updated_at)
            }
        } else {
            a.active.cmp(&b.active)
        }
    });
}

// --- error cards -----------------------------------------------------------

/// The honest one-card unavailable state: rp down, unreachable, or (only
/// when an operator gated the target tools) refusing the call for
/// safety — the detail names which.
fn unavailable_card(detail: &str) -> Html {
    html! {
        div #targets-page.card {
            div class="banner error targets-unavailable" {
                span.dot {}
                span {
                    "rp's target tools are unavailable: " (detail)
                    ". rp may be down or unreachable, or it refused the \
                     call for safety; the detail says which."
                }
            }
            p {
                button.link type="button" hx-get="/targets"
                    hx-target="#targets-page" hx-swap="outerHTML" { "Retry" }
            }
        }
    }
}

fn error_card(message: &str) -> Html {
    html! {
        div #targets-page.card {
            div class="banner error" { span.dot {} span { (message) } }
            p {
                button.link type="button" hx-get="/targets"
                    hx-target="#targets-page" hx-swap="outerHTML" { "Back to targets" }
            }
        }
    }
}

fn targets_error_card(err: &TargetsError) -> Html {
    match err {
        TargetsError::Unavailable(detail) => unavailable_card(detail),
        TargetsError::Tool(msg) | TargetsError::Malformed(msg) => error_card(msg),
    }
}

// --- the inbox state -------------------------------------------------------

/// Fetch the store and the config join; render the two-section listing.
async fn inbox_state(rp: &RpState) -> Html {
    let targets = match rp.targets.list_targets().await {
        Ok(targets) => targets,
        Err(err) => return targets_error_card(&err),
    };
    // One rp, one health state: the join failing renders the same card
    // rather than a page with silently absent flags.
    let context = match rp.targets.target_context().await {
        Ok(context) => context,
        Err(err) => return targets_error_card(&err),
    };
    let join = config_join(&context);
    let mut rows: Vec<Row> = targets.iter().map(parse_row).collect();
    sort_rows(&mut rows);
    inbox_markup(&rows, &join)
}

fn inbox_markup(rows: &[Row], join: &ConfigJoin) -> Html {
    let pending: Vec<&Row> = rows.iter().filter(|r| !r.active).collect();
    let active: Vec<&Row> = rows.iter().filter(|r| r.active).collect();
    html! {
        div #targets-page.card {
            @if rows.is_empty() {
                div.empty-state {
                    h2 { "No targets yet" }
                    p {
                        "Press Align in your planetarium to import a framed \
                         target through the planetarium bridge, or add one \
                         with rp's add_target tool over MCP. Imports land \
                         here, paused, for review."
                    }
                }
            } @else {
                section #inbox {
                    h2 { "Inbox" }
                    @if pending.is_empty() {
                        p.empty-note { "Inbox empty — every target is active." }
                    }
                    @for row in &pending {
                        (row_markup(row, join))
                    }
                }
                section #active-roster {
                    h2 { "Active roster" }
                    @if active.is_empty() {
                        p.empty-note { "No active targets yet." }
                    }
                    @for row in &active {
                        (row_markup(row, join))
                    }
                }
            }
        }
    }
}

fn row_markup(row: &Row, join: &ConfigJoin) -> Html {
    html! {
        div.target-row data-slug=(row.slug) {
            div.row-head {
                span.name { (row.display_name) }
                span.slug { (row.slug) }
            }
            div.coords {
                (format!("RA {:.4} h · Dec {:+.3}°", row.ra_hours, row.dec_degrees))
                @if let Some(catalog_ref) = &row.catalog_ref {
                    " · " (catalog_ref)
                }
                @if let Some(object_type) = &row.object_type {
                    " · " (object_type)
                }
                @if let Some(magnitude) = row.magnitude {
                    (format!(" · mag {magnitude}"))
                }
            }
            div.position-angle {
                "Position angle: "
                @match row.position_angle_degrees {
                    Some(angle) => (format!("{angle}°")),
                    None => "inherit",
                }
            }
            div.goals {
                @if row.goals.is_empty() {
                    span.goal.none { "No acquisition goals yet" }
                }
                @for goal in &row.goals {
                    span.goal {
                        (goal.summary())
                        @if goal_flagged(&goal.filter, &join.filter_roster) {
                            span.goal-flag { (format!("{:?} {GOAL_FLAG}", goal.filter)) }
                        }
                        @if mode_flagged(&goal.readout_mode, &join.readout_modes) {
                            span.goal-flag { (format!("{:?} {MODE_FLAG}", goal.readout_mode)) }
                        }
                    }
                }
            }
            (provenance_markup(row))
            div.actions {
                a.review href={ "/targets/" (row.slug) } { "Review" }
                @if row.active {
                    button.pause type="button"
                        hx-post={ "/targets/" (row.slug) "/active?active=false" }
                        hx-target="#targets-page" hx-swap="outerHTML" { "Pause" }
                } @else {
                    button.activate type="button"
                        hx-post={ "/targets/" (row.slug) "/active?active=true" }
                        hx-target="#targets-page" hx-swap="outerHTML" { "Activate" }
                    button.discard type="button"
                        hx-post={ "/targets/" (row.slug) "/delete" }
                        hx-target="#targets-page" hx-swap="outerHTML"
                        hx-confirm={ "Discard " (row.display_name)
                            "? The store row is removed; frames on disk are untouched." }
                        { "Discard" }
                }
            }
        }
    }
}

fn provenance_markup(row: &Row) -> Html {
    html! {
        div.provenance {
            span {
                "added by " (row.created_by)
                " · last touched by " (row.updated_by)
                " at " (row.updated_at)
            }
            @if let Some(notes) = &row.notes {
                div.notes { (notes) }
            }
        }
    }
}

// --- the review form -------------------------------------------------------

/// The editable values the form renders — either the stored row's (on GET
/// and after a successful save) or the operator's submitted ones (on a
/// rejected save, so nothing typed is lost).
#[derive(Debug, Default)]
struct FormEcho {
    display_name: String,
    /// The raw field text: explicit angle, or empty = inherit.
    position_angle: String,
    goals: Vec<Goal>,
}

impl FormEcho {
    fn from_row(row: &Row) -> Self {
        Self {
            display_name: row.display_name.clone(),
            position_angle: row.position_angle_degrees.map_or_default(trim_float),
            goals: row.goals.clone(),
        }
    }
}

/// `254.0` renders as `254`, `121.25` as `121.25`, and `-0.0` as `0` —
/// the field holds what an operator would type, not float formatting
/// noise.
fn trim_float(value: f64) -> String {
    let mut text = format!("{}", value + 0.0);
    if text.ends_with(".0") {
        text.truncate(text.len().saturating_sub(2));
    }
    text
}

/// Field-level errors on the review form (`div.field.invalid` + `.error`,
/// the setup pages' convention).
#[derive(Debug, Default)]
struct FormErrors {
    display_name: Option<String>,
    position_angle: Option<String>,
    /// Each goal row's field errors, index-aligned with the echoed rows
    /// (empty when no row has one).
    goals: Vec<GoalRowErrors>,
}

impl FormErrors {
    fn any(&self) -> bool {
        self.display_name.is_some()
            || self.position_angle.is_some()
            || self.goals.iter().any(GoalRowErrors::any)
    }
}

/// A goal row's field errors: the camera settings whose integer-ness the
/// BFF checks itself.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct GoalRowErrors {
    gain: Option<String>,
    offset: Option<String>,
}

impl GoalRowErrors {
    const fn any(&self) -> bool {
        self.gain.is_some() || self.offset.is_some()
    }
}

/// The banner over the review form.
enum ReviewBanner {
    Saved,
    /// `update_target` succeeded but `set_goals` was rejected — the store
    /// has no cross-call transaction, so say so honestly.
    GoalsRejected(String),
    Problem(String),
}

fn review_markup(
    row: &Row,
    echo: &FormEcho,
    errors: &FormErrors,
    banner: Option<&ReviewBanner>,
    join: &ConfigJoin,
) -> Html {
    html! {
        div #targets-page.card {
            @if let Some(banner) = banner {
                @match banner {
                    ReviewBanner::Saved => div class="banner ok" { span.dot {} span { "Saved." } },
                    ReviewBanner::GoalsRejected(msg) => div class="banner error" {
                        span.dot {} span { "Details saved; goals were not: " (msg) }
                    },
                    ReviewBanner::Problem(msg) => div class="banner error" {
                        span.dot {} span { (msg) }
                    },
                }
            }
            h2 { (row.display_name) }
            div.meta {
                span.slug { (row.slug) }
                div.coords {
                    (format!("RA {:.4} h · Dec {:+.3}°", row.ra_hours, row.dec_degrees))
                    @if let Some(catalog_ref) = &row.catalog_ref { " · " (catalog_ref) }
                }
                (provenance_markup(row))
            }
            form #target-form hx-post={ "/targets/" (row.slug) }
                hx-target="#targets-page" hx-swap="outerHTML" {
                (text_field("Display name", "display_name", &echo.display_name,
                    errors.display_name.as_deref()))
                div class={ "field" @if errors.position_angle.is_some() { " invalid" } } {
                    label for="position_angle_degrees" { "Position angle" }
                    input type="text" name="position_angle_degrees"
                        id="position_angle_degrees" value=(echo.position_angle);
                    div.pa-hint { (pa_hint(join)) }
                    @if let Some(error) = &errors.position_angle {
                        span.error { (error) }
                    }
                }
                div.field {
                    label for="notes" { "Notes" }
                    textarea name="notes" id="notes" { (row.notes.clone().unwrap_or_default()) }
                }
                fieldset {
                    legend { "Acquisition goals" }
                    div #goal-rows {
                        @for (index, goal) in echo.goals.iter().enumerate() {
                            (goal_row_markup(goal, errors.goals.get(index), join))
                        }
                    }
                    button.add-goal type="button" hx-get="/targets/goal-row"
                        hx-target="#goal-rows" hx-swap="beforeend" { "Add goal" }
                }
                button type="submit" { "Save" }
            }
            div.actions {
                @if row.active {
                    button.pause type="button"
                        hx-post={ "/targets/" (row.slug) "/active?active=false" }
                        hx-target="#targets-page" hx-swap="outerHTML" { "Pause" }
                } @else {
                    button.activate type="button"
                        hx-post={ "/targets/" (row.slug) "/active?active=true" }
                        hx-target="#targets-page" hx-swap="outerHTML" { "Activate" }
                }
                button.discard type="button"
                    hx-post={ "/targets/" (row.slug) "/delete" }
                    hx-target="#targets-page" hx-swap="outerHTML"
                    hx-confirm={ "Delete " (row.display_name) "?" } { "Delete" }
                p.help {
                    "Deleting removes the plan row only; frames on disk are \
                     left orphaned — prefer Pause for a target that has \
                     captured frames."
                }
            }
        }
    }
}

fn text_field(label: &str, name: &str, value: &str, error: Option<&str>) -> Html {
    html! {
        div class={ "field" @if error.is_some() { " invalid" } } {
            label for=(name) { (label) }
            input type="text" name=(name) id=(name) value=(value);
            @if let Some(error) = error {
                span.error { (error) }
            }
        }
    }
}

/// What "blank" currently means, from the config join: the imaging
/// trains' configured defaults, else north-up.
fn pa_hint(join: &ConfigJoin) -> String {
    if join.train_defaults.is_empty() {
        "blank = inherit — north-up (0°)".to_string()
    } else {
        let defaults: Vec<String> = join
            .train_defaults
            .iter()
            .map(|(id, angle)| format!("{id}: {angle:.1}°"))
            .collect();
        format!("blank = inherit — {}", defaults.join(", "))
    }
}

fn goal_row_markup(goal: &Goal, errors: Option<&GoalRowErrors>, join: &ConfigJoin) -> Html {
    html! {
        div.goal-row {
            input type="text" name="goal_filter" value=(goal.filter)
                placeholder="filter" list="filter-roster";
            input type="text" name="goal_binning" value=(goal.binning)
                placeholder="1x1";
            input type="text" name="goal_exposure" value=(goal.exposure)
                placeholder="5m";
            input type="text" name="goal_count" value=(goal.desired_count)
                placeholder="frames";
            (readout_mode_field(&goal.readout_mode, &join.readout_modes))
            (setting_input("goal_gain", &goal.gain, "gain",
                errors.and_then(|e| e.gain.as_deref())))
            (setting_input("goal_offset", &goal.offset, "offset",
                errors.and_then(|e| e.offset.as_deref())))
            @if goal_flagged(&goal.filter, &join.filter_roster) {
                span.goal-flag { (GOAL_FLAG) }
            }
            @if mode_flagged(&goal.readout_mode, &join.readout_modes) {
                span.goal-flag { (MODE_FLAG) }
            }
            button.remove-goal type="button" hx-get="/targets/goal-row?remove=1"
                hx-target="closest .goal-row" hx-swap="outerHTML" { "Remove" }
            datalist id="filter-roster" {
                @for filter in &join.filter_roster {
                    option value=(filter) {}
                }
            }
        }
    }
}

/// A goal row's readout mode: a menu of the modes rp names (`modes`),
/// after a blank entry that leaves the camera's mode alone, so a name no
/// camera lists cannot be chosen. A stored mode outside them is one more
/// option, chosen, so the goal stays as it is until the operator picks
/// another. With no modes named, a text input.
fn readout_mode_field(mode: &str, modes: &[String]) -> Html {
    if modes.is_empty() {
        return html! {
            input type="text" name="goal_readout_mode" value=(mode)
                placeholder="readout mode";
        };
    }
    html! {
        select name="goal_readout_mode" {
            option value="" selected[mode.is_empty()] { "camera's mode" }
            @for listed in modes {
                option value=(listed) selected[listed == mode] { (listed) }
            }
            @if mode_flagged(mode, modes) {
                option value=(mode) selected { (mode) }
            }
        }
    }
}

/// A goal row's gain or offset input. One the BFF rejected sits in an
/// invalid field carrying its error, the convention of the form's other
/// fields.
fn setting_input(name: &str, value: &str, placeholder: &str, error: Option<&str>) -> Html {
    let input = html! {
        input type="text" name=(name) value=(value) placeholder=(placeholder);
    };
    match error {
        Some(error) => html! {
            div class="field invalid" {
                (input)
                span.error { (error) }
            }
        },
        None => input,
    }
}

// --- form parsing ----------------------------------------------------------

/// The position-angle tri-state: blank submits an explicit JSON `null`
/// (clear back to inherit), a parseable number submits that number — so
/// `"0"` is an explicit north-up, never collapsed with blank, and `"-0"`
/// submits `0.0` (`+ 0.0`) rather than a negative zero. Only
/// numeric-ness is checked here; the domain rule (`[0, 360)`, finite) is
/// rp's, surfaced from its own error.
fn parse_position_angle(raw: &str) -> Result<Value, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Value::Null);
    }
    trimmed
        .parse::<f64>()
        .ok()
        .and_then(|angle| serde_json::Number::from_f64(angle + 0.0))
        .map(Value::Number)
        .ok_or_else(|| {
            "not a number — degrees east of north, or blank to inherit the train default"
                .to_string()
        })
}

/// A goal's camera-setting field (`gain`, `offset`): blank leaves the
/// setting out of the goal, so the camera's own value stands; an integer
/// is sent as that integer. Only integer-ness is checked here — what the
/// camera takes is rp's to judge, surfaced from its own error.
fn parse_setting(raw: &str) -> Result<Option<i64>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    trimmed.parse().map(Some).map_err(|_| {
        "not a whole number — an integer, or blank to leave the camera's own value".to_string()
    })
}

/// The submitted goal rows: the goal-row columns zipped back together in
/// row order, each cell trimmed. A row whose every field is empty is
/// dropped (the belt-and-braces companion to the htmx row Remove).
fn submitted_goal_rows(pairs: &[(String, String)]) -> Vec<Goal> {
    let column = |name: &str| -> Vec<&str> {
        pairs
            .iter()
            .filter(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
            .collect()
    };
    let filters = column("goal_filter");
    let binnings = column("goal_binning");
    let exposures = column("goal_exposure");
    let counts = column("goal_count");
    let readout_modes = column("goal_readout_mode");
    let gains = column("goal_gain");
    let offsets = column("goal_offset");
    let rows = [
        &filters,
        &binnings,
        &exposures,
        &counts,
        &readout_modes,
        &gains,
        &offsets,
    ]
    .iter()
    .map(|col| col.len())
    .max()
    .unwrap_or_default();
    let cell =
        |col: &[&str], index: usize| col.get(index).copied().unwrap_or("").trim().to_string();
    (0..rows)
        .map(|index| Goal {
            filter: cell(&filters, index),
            binning: cell(&binnings, index),
            exposure: cell(&exposures, index),
            desired_count: cell(&counts, index),
            readout_mode: cell(&readout_modes, index),
            gain: cell(&gains, index),
            offset: cell(&offsets, index),
        })
        .filter(|goal| !goal.is_blank())
        .collect()
}

/// Why the submitted goal rows cannot be sent to `set_goals`.
#[derive(Debug, Default)]
struct GoalRowsRejected {
    /// The first frame count that is not a whole number, naming its row:
    /// the form's banner.
    count: Option<String>,
    /// Each row's field errors, index-aligned with the rows.
    rows: Vec<GoalRowErrors>,
}

/// The goal objects `set_goals` takes, one per row, in row order. Strings
/// pass through untouched — binning, exposure and readout-mode validation
/// is rp's (`GoalWire`'s per-field errors) — and a blank camera setting is
/// left out of its goal. The BFF checks numeric-ness only: a frame count
/// that is not a whole number, or a gain or offset that is not an
/// integer, rejects the set.
fn parse_goal_rows(rows: &[Goal]) -> Result<Vec<Value>, GoalRowsRejected> {
    let mut goals = Vec::with_capacity(rows.len());
    let mut rejected = GoalRowsRejected::default();
    for (index, row) in rows.iter().enumerate() {
        let count = row.desired_count.parse::<u32>();
        if count.is_err() && rejected.count.is_none() {
            rejected.count = Some(format!(
                "goal {}: frame count {:?} is not a whole number",
                index.saturating_add(1),
                row.desired_count
            ));
        }
        let gain = parse_setting(&row.gain);
        let offset = parse_setting(&row.offset);
        rejected.rows.push(GoalRowErrors {
            gain: gain.as_ref().err().cloned(),
            offset: offset.as_ref().err().cloned(),
        });
        if let (Ok(count), Ok(gain), Ok(offset)) = (count, gain, offset) {
            let mut goal = Map::new();
            goal.insert("filter".to_string(), json!(row.filter));
            goal.insert("binning".to_string(), json!(row.binning));
            goal.insert("exposure_duration".to_string(), json!(row.exposure));
            goal.insert("desired_count".to_string(), json!(count));
            if !row.readout_mode.is_empty() {
                goal.insert("readout_mode".to_string(), json!(row.readout_mode));
            }
            if let Some(gain) = gain {
                goal.insert("gain".to_string(), json!(gain));
            }
            if let Some(offset) = offset {
                goal.insert("offset".to_string(), json!(offset));
            }
            goals.push(Value::Object(goal));
        }
    }
    if rejected.count.is_some() || rejected.rows.iter().any(GoalRowErrors::any) {
        Err(rejected)
    } else {
        Ok(goals)
    }
}

fn form_value<'a>(pairs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    pairs
        .iter()
        .rev()
        .find(|(n, _)| n == name)
        .map(|(_, v)| v.as_str())
}

// --- handlers --------------------------------------------------------------

/// `GET /targets` — the inbox.
pub(crate) async fn page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let rp = state.rp();
    respond(&state, inbox_state(rp).await, &headers)
}

/// `GET /targets/{slug}` — the review form.
pub(crate) async fn review(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Response {
    let rp = state.rp();
    respond(&state, review_state(rp, &slug, None, None).await, &headers)
}

/// Fetch one row + the config join and render the form. `override_form`
/// carries a rejected submission's values and field errors; `banner` the
/// save's outcome.
async fn review_state(
    rp: &RpState,
    slug: &str,
    override_form: Option<(FormEcho, FormErrors)>,
    banner: Option<ReviewBanner>,
) -> Html {
    let target = match rp.targets.get_target(slug).await {
        Ok(target) => target,
        Err(TargetsError::Tool(msg)) => {
            return error_card(&format!("no target {slug:?} — {msg}"));
        }
        Err(err) => return targets_error_card(&err),
    };
    let context = match rp.targets.target_context().await {
        Ok(context) => context,
        Err(err) => return targets_error_card(&err),
    };
    let join = config_join(&context);
    let row = parse_row(&target);
    let (echo, errors) =
        override_form.unwrap_or_else(|| (FormEcho::from_row(&row), FormErrors::default()));
    review_markup(&row, &echo, &errors, banner.as_ref(), &join)
}

/// `POST /targets/{slug}` — save the review form: `update_target` (the
/// scalar subset, with the PA tri-state), then `set_goals` (atomic
/// replacement). Rejections re-render field-level with everything the
/// operator typed preserved.
pub(crate) async fn save(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    headers: HeaderMap,
    Form(form): Form<Vec<(String, String)>>,
) -> Response {
    let rp = state.rp();

    let ScalarFields {
        mut echo,
        mut errors,
        display_name,
        angle,
        notes,
    } = parse_scalar_fields(&form);
    let rows = submitted_goal_rows(&form);
    let parsed = parse_goal_rows(&rows);
    echo.goals = rows;
    let goals = match parsed {
        Ok(goals) => goals,
        Err(rejected) => {
            errors.goals = rejected.rows;
            return respond(
                &state,
                review_state(
                    rp,
                    &slug,
                    Some((echo, errors)),
                    rejected.count.map(ReviewBanner::Problem),
                )
                .await,
                &headers,
            );
        }
    };

    if errors.any() {
        return respond(
            &state,
            review_state(rp, &slug, Some((echo, errors)), None).await,
            &headers,
        );
    }

    let mut fields = Map::new();
    fields.insert("display_name".to_string(), Value::String(display_name));
    fields.insert(
        "position_angle_degrees".to_string(),
        angle.clone().unwrap_or(Value::Null),
    );
    if let Some(notes) = notes {
        fields.insert("notes".to_string(), Value::String(notes));
    }
    if let Err(err) = rp.targets.update_target(&slug, fields).await {
        let markup = match err {
            TargetsError::Tool(msg) if msg.contains("position_angle_degrees") => {
                errors.position_angle = Some(msg);
                review_state(rp, &slug, Some((echo, errors)), None).await
            }
            TargetsError::Tool(msg) => {
                review_state(
                    rp,
                    &slug,
                    Some((echo, errors)),
                    Some(ReviewBanner::Problem(msg)),
                )
                .await
            }
            other => targets_error_card(&other),
        };
        return respond(&state, markup, &headers);
    }

    if let Err(err) = rp.targets.set_goals(&slug, goals).await {
        let markup = match err {
            TargetsError::Tool(msg) => {
                review_state(
                    rp,
                    &slug,
                    Some((echo, errors)),
                    Some(ReviewBanner::GoalsRejected(msg)),
                )
                .await
            }
            other => targets_error_card(&other),
        };
        return respond(&state, markup, &headers);
    }

    respond(
        &state,
        review_state(rp, &slug, None, Some(ReviewBanner::Saved)).await,
        &headers,
    )
}

/// The scalar half of the review form, validated field-level, with the
/// echo carrying the submitted values (trimmed where the field itself
/// trims, matching what a re-render puts back in the inputs).
struct ScalarFields {
    echo: FormEcho,
    errors: FormErrors,
    display_name: String,
    angle: Option<Value>,
    notes: Option<String>,
}

fn parse_scalar_fields(form: &[(String, String)]) -> ScalarFields {
    let display_name = form_value(form, "display_name")
        .unwrap_or("")
        .trim()
        .to_string();
    let angle_raw = form_value(form, "position_angle_degrees")
        .unwrap_or("")
        .to_string();
    let notes = form_value(form, "notes").map(str::to_string);

    let echo = FormEcho {
        display_name: display_name.clone(),
        position_angle: angle_raw.clone(),
        goals: Vec::new(),
    };
    let mut errors = FormErrors::default();

    if display_name.is_empty() {
        errors.display_name = Some("a display name is required".to_string());
    }
    let angle = match parse_position_angle(&angle_raw) {
        Ok(angle) => Some(angle),
        Err(message) => {
            errors.position_angle = Some(message);
            None
        }
    };
    ScalarFields {
        echo,
        errors,
        display_name,
        angle,
        notes,
    }
}

#[derive(Debug, serde::Deserialize)]
pub(crate) struct ActiveQuery {
    active: bool,
}

/// `POST /targets/{slug}/active` — activate (`true`) or pause (`false`).
/// Answers with the refreshed inbox state.
pub(crate) async fn set_active(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    Query(query): Query<ActiveQuery>,
    headers: HeaderMap,
) -> Response {
    let rp = state.rp();
    let mut fields = Map::new();
    fields.insert("active".to_string(), Value::Bool(query.active));
    let markup = match rp.targets.update_target(&slug, fields).await {
        Ok(()) => inbox_state(rp).await,
        Err(err) => targets_error_card(&err),
    };
    with_push_url(respond(&state, markup, &headers))
}

/// `POST /targets/{slug}/delete` — discard. Answers with the refreshed
/// inbox state.
pub(crate) async fn delete(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Response {
    let rp = state.rp();
    let markup = match rp.targets.delete_target(&slug).await {
        Ok(()) => inbox_state(rp).await,
        Err(err) => targets_error_card(&err),
    };
    with_push_url(respond(&state, markup, &headers))
}

#[derive(Debug, Default, serde::Deserialize)]
pub(crate) struct GoalRowQuery {
    remove: Option<String>,
}

/// `GET /targets/goal-row` — the goal-editor fragment: a blank row for
/// the "Add goal" beforeend swap, its readout-mode menu read from rp's
/// `get_target_context`, or an empty body for the per-row Remove
/// (`hx-swap="outerHTML"` of the closest row with nothing). A context read
/// that fails gives the row a text input, rp's own write-time check
/// standing behind it.
pub(crate) async fn goal_row_fragment(
    State(state): State<AppState>,
    Query(query): Query<GoalRowQuery>,
) -> Response {
    if query.remove.is_some() {
        return ().into_response();
    }
    let join = match state.rp().targets.target_context().await {
        Ok(context) => config_join(&context),
        Err(err) => {
            debug!(error = ?err, "a blank goal row could not read the target context; its readout mode is a text input");
            ConfigJoin::default()
        }
    };
    goal_row_markup(&Goal::default(), None, &join).into_response()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::targets_client::MockTargetsClient;
    use crate::AppState;

    // --- the position-angle tri-state --------------------------------------

    #[test]
    fn blank_angle_clears_to_inherit() {
        assert_eq!(parse_position_angle("").unwrap(), Value::Null);
        assert_eq!(parse_position_angle("   ").unwrap(), Value::Null);
    }

    #[test]
    fn zero_angle_is_explicit_north_up_not_inherit() {
        assert_eq!(parse_position_angle("0").unwrap(), json!(0.0));
    }

    #[test]
    fn negative_zero_angle_submits_zero() {
        // `json!(-0.0) == json!(0.0)`, so the serialized form is what the
        // assertion reads.
        let angle = parse_position_angle("-0").unwrap();
        assert_eq!(angle.to_string(), "0.0");
    }

    #[test]
    fn numeric_angles_pass_through_unvalidated() {
        // Domain validation ([0, 360), finite) is rp's — even 360 passes
        // here and comes back as rp's own field error.
        assert_eq!(parse_position_angle("121.25").unwrap(), json!(121.25));
        assert_eq!(parse_position_angle("360").unwrap(), json!(360.0));
    }

    #[test]
    fn non_numeric_angles_are_field_errors() {
        assert!(parse_position_angle("north")
            .unwrap_err()
            .contains("not a number"));
        // `"nan".parse::<f64>()` succeeds but JSON cannot carry it.
        assert!(parse_position_angle("nan")
            .unwrap_err()
            .contains("not a number"));
    }

    #[test]
    fn explicit_angle_renders_typed_not_float_noise() {
        assert_eq!(trim_float(254.0), "254");
        assert_eq!(trim_float(121.25), "121.25");
        assert_eq!(trim_float(-0.0), "0");
    }

    // --- the goals editor ---------------------------------------------------

    /// A submitted form's `(name, value)` pairs.
    fn pairs(fields: &[(&str, &str)]) -> Vec<(String, String)> {
        fields
            .iter()
            .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
            .collect()
    }

    /// One goal row's columns, camera settings included.
    fn goal_row(
        count: &str,
        readout_mode: &str,
        gain: &str,
        offset: &str,
    ) -> Vec<(String, String)> {
        pairs(&[
            ("goal_filter", "Ha"),
            ("goal_binning", "1x1"),
            ("goal_exposure", "5m"),
            ("goal_count", count),
            ("goal_readout_mode", readout_mode),
            ("goal_gain", gain),
            ("goal_offset", offset),
        ])
    }

    #[test]
    fn goal_rows_zip_in_order_and_blank_rows_drop() {
        let pairs = pairs(&[
            ("goal_filter", "Ha"),
            ("goal_binning", "1x1"),
            ("goal_exposure", "5m"),
            ("goal_count", "12"),
            // The all-empty second row (an unused blank from "Add goal").
            ("goal_filter", ""),
            ("goal_binning", ""),
            ("goal_exposure", ""),
            ("goal_count", ""),
        ]);
        let goals = parse_goal_rows(&submitted_goal_rows(&pairs)).unwrap();
        assert_eq!(goals.len(), 1);
        assert_eq!(
            goals[0],
            json!({"filter": "Ha", "binning": "1x1", "exposure_duration": "5m", "desired_count": 12})
        );
    }

    #[test]
    fn goal_rows_trim_their_cells() {
        let rows = submitted_goal_rows(&goal_row(" 5 ", " High Gain Mode 16BIT ", " 30 ", ""));
        assert_eq!(
            rows,
            vec![Goal {
                filter: "Ha".to_string(),
                binning: "1x1".to_string(),
                exposure: "5m".to_string(),
                desired_count: "5".to_string(),
                readout_mode: "High Gain Mode 16BIT".to_string(),
                gain: "30".to_string(),
                offset: String::new(),
            }]
        );
    }

    #[test]
    fn a_row_naming_only_a_camera_setting_is_not_blank() {
        let rows = submitted_goal_rows(&pairs(&[
            ("goal_filter", ""),
            ("goal_binning", ""),
            ("goal_exposure", ""),
            ("goal_count", ""),
            ("goal_readout_mode", ""),
            ("goal_gain", "30"),
            ("goal_offset", ""),
        ]));
        assert_eq!(rows.len(), 1, "{rows:?}");
    }

    #[test]
    fn a_bad_frame_count_names_the_row() {
        let rows = submitted_goal_rows(&goal_row("a dozen", "", "", ""));
        let error = parse_goal_rows(&rows).unwrap_err().count.unwrap();
        assert!(error.contains("goal 1"), "{error}");
        assert!(error.contains("a dozen"), "{error}");
    }

    #[test]
    fn blank_camera_settings_are_left_out_of_the_goal() {
        let rows = submitted_goal_rows(&goal_row("5", "", "", ""));
        let goals = parse_goal_rows(&rows).unwrap();
        assert_eq!(
            goals,
            vec![
                json!({"filter": "Ha", "binning": "1x1", "exposure_duration": "5m", "desired_count": 5})
            ]
        );
    }

    #[test]
    fn named_camera_settings_are_sent_with_the_goal() {
        let rows = submitted_goal_rows(&goal_row("5", "High Gain Mode 16BIT", "30", "-5"));
        let goals = parse_goal_rows(&rows).unwrap();
        assert_eq!(
            goals,
            vec![json!({
                "filter": "Ha", "binning": "1x1", "exposure_duration": "5m", "desired_count": 5,
                "readout_mode": "High Gain Mode 16BIT", "gain": 30, "offset": -5
            })]
        );
    }

    #[test]
    fn each_camera_setting_is_left_out_on_its_own() {
        let rows = submitted_goal_rows(&goal_row("5", "", "30", ""));
        let goals = parse_goal_rows(&rows).unwrap();
        assert_eq!(goals[0].get("gain"), Some(&json!(30)));
        assert_eq!(goals[0].get("readout_mode"), None, "{}", goals[0]);
        assert_eq!(goals[0].get("offset"), None, "{}", goals[0]);
    }

    #[test]
    fn blank_setting_is_unset() {
        assert_eq!(parse_setting("").unwrap(), None);
        assert_eq!(parse_setting("  ").unwrap(), None);
    }

    #[test]
    fn integer_setting_parses_as_typed() {
        assert_eq!(parse_setting("30").unwrap(), Some(30));
        assert_eq!(parse_setting(" 0 ").unwrap(), Some(0));
        assert_eq!(parse_setting("-5").unwrap(), Some(-5));
    }

    #[test]
    fn non_integer_setting_is_an_error() {
        assert!(parse_setting("high")
            .unwrap_err()
            .contains("not a whole number"));
        assert!(parse_setting("1.5")
            .unwrap_err()
            .contains("not a whole number"));
    }

    #[test]
    fn a_non_integer_gain_or_offset_is_its_rows_field_error() {
        let mut submitted = goal_row("5", "", "30", "");
        submitted.extend(goal_row("5", "", "high", "1.5"));
        let rejected = parse_goal_rows(&submitted_goal_rows(&submitted)).unwrap_err();
        assert_eq!(rejected.count, None);
        assert_eq!(rejected.rows.len(), 2);
        assert_eq!(rejected.rows[0], GoalRowErrors::default());
        assert!(rejected.rows[1]
            .gain
            .as_deref()
            .unwrap()
            .contains("not a whole number"));
        assert!(rejected.rows[1]
            .offset
            .as_deref()
            .unwrap()
            .contains("not a whole number"));
    }

    #[test]
    fn a_wire_goal_reads_its_camera_settings() {
        let goal = Goal::from_wire(&json!({
            "filter": "Ha", "binning": "1x1", "exposure_duration": "5m", "desired_count": 5,
            "readout_mode": "High Gain Mode 16BIT", "gain": 30, "offset": -5
        }));
        assert_eq!(goal.readout_mode, "High Gain Mode 16BIT");
        assert_eq!(goal.gain, "30");
        assert_eq!(goal.offset, "-5");
    }

    #[test]
    fn a_wire_goal_without_camera_settings_reads_them_blank() {
        let goal = Goal::from_wire(&json!({
            "filter": "Ha", "binning": "1x1", "exposure_duration": "5m", "desired_count": 12
        }));
        assert_eq!(
            goal,
            Goal {
                filter: "Ha".to_string(),
                binning: "1x1".to_string(),
                exposure: "5m".to_string(),
                desired_count: "12".to_string(),
                ..Goal::default()
            }
        );
    }

    #[test]
    fn a_goal_summary_without_camera_settings_is_count_exposure_filter_binning() {
        let goal = Goal::from_wire(&json!({
            "filter": "Ha", "binning": "1x1", "exposure_duration": "5m", "desired_count": 12
        }));
        assert_eq!(goal.summary(), "12 × 5m Ha 1x1");
    }

    #[test]
    fn a_goal_summary_appends_every_camera_setting_the_goal_names() {
        let goal = Goal::from_wire(&json!({
            "filter": "Ha", "binning": "1x1", "exposure_duration": "5m", "desired_count": 5,
            "readout_mode": "High Gain Mode 16BIT", "gain": 30, "offset": 30
        }));
        assert_eq!(
            goal.summary(),
            "5 × 5m Ha 1x1 · High Gain Mode 16BIT · gain 30 · offset 30"
        );
    }

    #[test]
    fn a_goal_summary_appends_only_the_camera_settings_the_goal_names() {
        let goal = Goal::from_wire(&json!({
            "filter": "Ha", "binning": "1x1", "exposure_duration": "5m", "desired_count": 5,
            "offset": 30
        }));
        assert_eq!(goal.summary(), "5 × 5m Ha 1x1 · offset 30");
    }

    #[test]
    fn goals_flag_only_when_the_roster_knows_better() {
        let roster: BTreeSet<String> = ["Ha".to_string(), "OIII".to_string()].into();
        assert!(goal_flagged("SII", &roster));
        assert!(!goal_flagged("Ha", &roster));
        // rp's permissive rule: no filter wheels, no validation, no flags.
        assert!(!goal_flagged("SII", &BTreeSet::new()));
        assert!(!goal_flagged("", &roster));
    }

    // --- the target-context join --------------------------------------------

    #[test]
    fn join_reads_the_roster_and_collects_imaging_train_defaults() {
        let context = json!({
            "filters": ["Ha", "OIII", "SII"],
            "trains": [
                { "train_id": "main", "purpose": "imaging",
                  "default_position_angle_degrees": 254.0 },
                { "train_id": "guide", "purpose": "guiding",
                  "default_position_angle_degrees": 10.0 },
                { "train_id": "second", "purpose": "imaging",
                  "default_position_angle_degrees": null }
            ]
        });
        let join = config_join(&context);
        assert_eq!(
            join.filter_roster,
            ["Ha", "OIII", "SII"].map(str::to_string).into()
        );
        // Guiding trains never hint; a train without a default contributes
        // nothing.
        assert_eq!(join.train_defaults, vec![("main".to_string(), 254.0)]);
    }

    #[test]
    fn pa_hint_names_train_defaults_or_north_up() {
        let join = ConfigJoin {
            train_defaults: vec![("main".to_string(), 254.0)],
            ..ConfigJoin::default()
        };
        assert_eq!(pa_hint(&join), "blank = inherit — main: 254.0°");
        assert_eq!(
            pa_hint(&ConfigJoin::default()),
            "blank = inherit — north-up (0°)"
        );
    }

    // --- inbox ordering -----------------------------------------------------

    #[test]
    fn pending_sort_newest_first_active_by_name() {
        let row = |slug: &str, active: bool, updated_at: &str| Row {
            slug: slug.to_string(),
            display_name: slug.to_string(),
            active,
            updated_at: updated_at.to_string(),
            ..Row::default()
        };
        let mut rows = vec![
            row("b-active", true, "2026-07-30T00:00:00Z"),
            row("old-pending", false, "2026-07-29T00:00:00Z"),
            row("a-active", true, "2026-07-31T00:00:00Z"),
            row("new-pending", false, "2026-07-31T00:00:00Z"),
        ];
        sort_rows(&mut rows);
        let order: Vec<&str> = rows.iter().map(|r| r.slug.as_str()).collect();
        assert_eq!(
            order,
            ["new-pending", "old-pending", "a-active", "b-active"]
        );
    }

    // --- handler states the end-to-end suite can't produce -------------------

    fn state_with_targets(targets: MockTargetsClient) -> AppState {
        AppState::with_rp_api(Arc::new(crate::rp_client::MockRpApi::new()))
            .with_targets_client(Arc::new(targets))
    }

    async fn body_of(response: Response) -> String {
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    #[tokio::test]
    async fn an_unavailable_store_renders_the_retry_card_with_the_detail() {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_list_targets()
            .returning(|| Err(TargetsError::Unavailable("connection refused".to_string())));
        let response = page(
            axum::extract::State(state_with_targets(targets)),
            HeaderMap::new(),
        )
        .await;
        let html = body_of(response).await;
        assert!(html.contains("down or unreachable"), "{html}");
        assert!(html.contains("refused the call for safety"), "{html}");
        assert!(html.contains("connection refused"), "{html}");
        assert!(html.contains("targets-unavailable"), "{html}");
    }

    #[tokio::test]
    async fn a_malformed_response_renders_the_error_banner_not_the_gate_card() {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_list_targets()
            .returning(|| Err(TargetsError::Malformed("two content blocks".to_string())));
        let response = page(
            axum::extract::State(state_with_targets(targets)),
            HeaderMap::new(),
        )
        .await;
        let html = body_of(response).await;
        assert!(html.contains("two content blocks"), "{html}");
        assert!(!html.contains("targets-unavailable"), "{html}");
    }

    /// The save-path tests need the review re-render's join to succeed.
    fn state_with_targets_and_context(mut targets: MockTargetsClient) -> AppState {
        targets
            .expect_target_context()
            .returning(|| Ok(json!({ "filters": [], "trains": [] })));
        state_with_targets(targets)
    }

    /// The stored row the save-path mocks serve from `get_target`.
    fn stored_target() -> Value {
        json!({
            "slug": "m-82",
            "display_name": "M 82",
            "active": false,
            "coord": { "ra_hours": 5.5, "dec_degrees": 10.0 },
            "goals": [],
            "created_by": "operator",
            "updated_by": "operator",
            "updated_at": "2026-07-31T00:00:00Z"
        })
    }

    fn base_form() -> Vec<(String, String)> {
        vec![
            ("display_name".to_string(), "M 82".to_string()),
            ("position_angle_degrees".to_string(), String::new()),
            ("notes".to_string(), String::new()),
        ]
    }

    async fn run_save(targets: MockTargetsClient, form: Vec<(String, String)>) -> String {
        let response = save(
            axum::extract::State(state_with_targets_and_context(targets)),
            Path("m-82".to_string()),
            HeaderMap::new(),
            Form(form),
        )
        .await;
        body_of(response).await
    }

    #[tokio::test]
    async fn an_empty_display_name_is_a_field_error_and_nothing_is_written() {
        // No expect_update_target / expect_set_goals: a write would panic
        // the mock, proving BFF-side validation short-circuits the save.
        let mut targets = MockTargetsClient::new();
        targets
            .expect_get_target()
            .returning(|_| Ok(stored_target()));
        let mut form = base_form();
        form[0].1 = String::new();
        let html = run_save(targets, form).await;
        assert!(html.contains("a display name is required"), "{html}");
    }

    #[tokio::test]
    async fn a_bad_frame_count_renders_the_problem_banner() {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_get_target()
            .returning(|_| Ok(stored_target()));
        let mut form = base_form();
        form.extend([
            ("goal_filter".to_string(), "Ha".to_string()),
            ("goal_binning".to_string(), "1x1".to_string()),
            ("goal_exposure".to_string(), "5m".to_string()),
            ("goal_count".to_string(), "a dozen".to_string()),
        ]);
        let html = run_save(targets, form).await;
        assert!(html.contains("not a whole number"), "{html}");
        // The submitted row survives the re-render for correction.
        assert!(html.contains("a dozen"), "{html}");
    }

    #[tokio::test]
    async fn a_non_integer_gain_is_a_field_error_and_nothing_is_written() {
        // No expect_update_target / expect_set_goals: a write would panic
        // the mock, proving the BFF's own check short-circuits the save.
        let mut targets = MockTargetsClient::new();
        targets
            .expect_get_target()
            .returning(|_| Ok(stored_target()));
        let mut form = base_form();
        form.extend(goal_row("5", "High Gain Mode 16BIT", "high", "30"));
        let html = run_save(targets, form).await;
        // The offending input sits in the invalid field, its text kept.
        assert!(
            html.contains(
                r#"<div class="field invalid"><input type="text" name="goal_gain" value="high""#
            ),
            "{html}"
        );
        assert!(html.contains("not a whole number"), "{html}");
        // The row's other settings survive the re-render for correction.
        assert!(
            html.contains(r#"name="goal_readout_mode" value="High Gain Mode 16BIT""#),
            "{html}"
        );
        assert!(html.contains(r#"name="goal_offset" value="30""#), "{html}");
        assert!(!html.contains("banner error"), "{html}");
    }

    #[tokio::test]
    async fn a_successful_save_sends_the_goals_camera_settings() {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_get_target()
            .returning(|_| Ok(stored_target()));
        targets.expect_update_target().returning(|_, _| Ok(()));
        targets
            .expect_set_goals()
            .withf(|_, goals| {
                *goals
                    == [json!({
                        "filter": "Ha", "binning": "1x1", "exposure_duration": "5m",
                        "desired_count": 5, "readout_mode": "High Gain Mode 16BIT",
                        "gain": 30, "offset": 30
                    })]
            })
            .returning(|_, _| Ok(()));
        let mut form = base_form();
        form.extend(goal_row("5", "High Gain Mode 16BIT", "30", "30"));
        let html = run_save(targets, form).await;
        assert!(html.contains("Saved."), "{html}");
    }

    #[tokio::test]
    async fn the_review_form_echoes_a_stored_goals_camera_settings() {
        let mut targets = MockTargetsClient::new();
        targets.expect_get_target().returning(|_| {
            let mut target = stored_target();
            target["goals"] = json!([{
                "filter": "Ha", "binning": "1x1", "exposure_duration": "5m",
                "desired_count": 5, "readout_mode": "High Gain Mode 16BIT",
                "gain": 30, "offset": 30
            }]);
            Ok(target)
        });
        let response = review(
            axum::extract::State(state_with_targets_and_context(targets)),
            Path("m-82".to_string()),
            HeaderMap::new(),
        )
        .await;
        let html = body_of(response).await;
        assert!(
            html.contains(r#"name="goal_readout_mode" value="High Gain Mode 16BIT""#),
            "{html}"
        );
        assert!(html.contains(r#"name="goal_gain" value="30""#), "{html}");
        assert!(html.contains(r#"name="goal_offset" value="30""#), "{html}");
    }

    #[tokio::test]
    async fn a_non_pa_tool_rejection_renders_as_the_banner() {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_get_target()
            .returning(|_| Ok(stored_target()));
        targets
            .expect_update_target()
            .returning(|_, _| Err(TargetsError::Tool("display_name: too long".to_string())));
        let html = run_save(targets, base_form()).await;
        assert!(html.contains("display_name: too long"), "{html}");
    }

    #[tokio::test]
    async fn a_goals_rejection_after_a_saved_update_says_so_honestly() {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_get_target()
            .returning(|_| Ok(stored_target()));
        targets.expect_update_target().returning(|_, _| Ok(()));
        targets
            .expect_set_goals()
            .returning(|_, _| Err(TargetsError::Tool("unknown filter `Xx`".to_string())));
        let html = run_save(targets, base_form()).await;
        assert!(html.contains("Details saved; goals were not"), "{html}");
        assert!(html.contains("unknown filter `Xx`"), "{html}");
    }

    #[tokio::test]
    async fn a_successful_save_sends_the_blank_angle_as_an_explicit_null() {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_get_target()
            .returning(|_| Ok(stored_target()));
        targets
            .expect_update_target()
            .withf(|slug, fields| {
                slug == "m-82"
                    && fields.get("position_angle_degrees") == Some(&Value::Null)
                    && fields.get("display_name") == Some(&json!("M 82"))
            })
            .returning(|_, _| Ok(()));
        targets
            .expect_set_goals()
            .withf(|slug, goals| slug == "m-82" && goals.is_empty())
            .returning(|_, _| Ok(()));
        let html = run_save(targets, base_form()).await;
        assert!(html.contains("Saved."), "{html}");
    }

    #[tokio::test]
    async fn a_review_of_an_unavailable_store_renders_the_gate_card() {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_get_target()
            .returning(|_| Err(TargetsError::Unavailable("refused".to_string())));
        let response = review(
            axum::extract::State(state_with_targets_and_context(targets)),
            Path("m-82".to_string()),
            HeaderMap::new(),
        )
        .await;
        let html = body_of(response).await;
        assert!(html.contains("targets-unavailable"), "{html}");
    }

    #[tokio::test]
    async fn activate_and_delete_rejections_render_the_error_card() {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_update_target()
            .returning(|_, _| Err(TargetsError::Tool("unknown target".to_string())));
        let response = set_active(
            axum::extract::State(state_with_targets_and_context(targets)),
            Path("m-82".to_string()),
            Query(ActiveQuery { active: true }),
            HeaderMap::new(),
        )
        .await;
        assert!(body_of(response).await.contains("unknown target"));

        let mut targets = MockTargetsClient::new();
        targets
            .expect_delete_target()
            .returning(|_| Err(TargetsError::Tool("unknown target".to_string())));
        let response = delete(
            axum::extract::State(state_with_targets_and_context(targets)),
            Path("m-82".to_string()),
            HeaderMap::new(),
        )
        .await;
        assert!(body_of(response).await.contains("unknown target"));
    }

    #[tokio::test]
    async fn a_failed_context_read_renders_the_retry_card_not_a_page_without_flags() {
        let mut targets = MockTargetsClient::new();
        targets.expect_list_targets().returning(|| Ok(Vec::new()));
        targets
            .expect_target_context()
            .returning(|| Err(TargetsError::Unavailable("connection reset".to_string())));
        let response = page(
            axum::extract::State(state_with_targets(targets)),
            HeaderMap::new(),
        )
        .await;
        let html = body_of(response).await;
        assert!(html.contains("targets-unavailable"), "{html}");
        assert!(html.contains("connection reset"), "{html}");
    }

    #[tokio::test]
    async fn the_goal_row_fragment_serves_a_blank_row_or_nothing() {
        let state = state_with_targets_and_context(MockTargetsClient::new());
        let added = goal_row_fragment(
            axum::extract::State(state.clone()),
            Query(GoalRowQuery::default()),
        )
        .await;
        let html = body_of(added).await;
        for name in [
            "goal_filter",
            "goal_binning",
            "goal_exposure",
            "goal_count",
            "goal_readout_mode",
            "goal_gain",
            "goal_offset",
        ] {
            assert!(
                html.contains(&format!(r#"name="{name}""#)),
                "{name}: {html}"
            );
        }
        let removed = goal_row_fragment(
            axum::extract::State(state),
            Query(GoalRowQuery {
                remove: Some("1".to_string()),
            }),
        )
        .await;
        assert_eq!(body_of(removed).await, "");
    }

    #[tokio::test]
    async fn a_blank_goal_rows_readout_mode_is_a_menu_of_rps_modes() {
        let mut targets = MockTargetsClient::new();
        targets.expect_target_context().returning(|| {
            Ok(json!({ "filters": [], "readout_modes": ["Normal", "High Gain"], "trains": [] }))
        });
        let added = goal_row_fragment(
            axum::extract::State(state_with_targets(targets)),
            Query(GoalRowQuery::default()),
        )
        .await;
        let html = body_of(added).await;
        assert!(
            html.contains(r#"<select name="goal_readout_mode">"#),
            "{html}"
        );
        assert!(html.contains(r#"<option value="High Gain">"#), "{html}");
    }

    #[tokio::test]
    async fn a_blank_goal_row_whose_context_read_fails_takes_a_typed_mode() {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_target_context()
            .returning(|| Err(TargetsError::Unavailable("connection reset".to_string())));
        let added = goal_row_fragment(
            axum::extract::State(state_with_targets(targets)),
            Query(GoalRowQuery::default()),
        )
        .await;
        let html = body_of(added).await;
        assert!(
            html.contains(r#"<input type="text" name="goal_readout_mode""#),
            "{html}"
        );
    }

    // --- the readout-mode field -------------------------------------------

    fn two_modes() -> Vec<String> {
        vec!["Normal".to_string(), "High Gain".to_string()]
    }

    #[test]
    fn with_no_modes_named_the_readout_mode_is_typed() {
        let html = readout_mode_field("High Gain", &[]).into_string();
        assert_eq!(
            html,
            r#"<input type="text" name="goal_readout_mode" value="High Gain" placeholder="readout mode">"#
        );
    }

    #[test]
    fn a_goal_naming_no_mode_has_the_blank_entry_chosen() {
        let html = readout_mode_field("", &two_modes()).into_string();
        assert_eq!(
            html,
            concat!(
                r#"<select name="goal_readout_mode">"#,
                r#"<option value="" selected>camera's mode</option>"#,
                r#"<option value="Normal">Normal</option>"#,
                r#"<option value="High Gain">High Gain</option>"#,
                "</select>"
            )
        );
    }

    #[test]
    fn a_goals_listed_mode_is_chosen() {
        let html = readout_mode_field("High Gain", &two_modes()).into_string();
        assert!(
            html.contains(r#"<option value="High Gain" selected>"#),
            "{html}"
        );
        assert!(html.contains(r#"<option value="">"#), "{html}");
    }

    #[test]
    fn a_goals_mode_no_camera_lists_is_one_more_option_chosen() {
        let html = readout_mode_field("Old Mode", &two_modes()).into_string();
        assert!(
            html.ends_with(r#"<option value="Old Mode" selected>Old Mode</option></select>"#),
            "{html}"
        );
    }

    #[test]
    fn modes_flag_only_when_rp_names_modes_and_none_is_the_goals() {
        assert!(mode_flagged("Old Mode", &two_modes()));
        assert!(!mode_flagged("Normal", &two_modes()));
        assert!(!mode_flagged("High gain", &[]));
        assert!(!mode_flagged("", &two_modes()));
    }

    #[test]
    fn join_reads_the_readout_modes_in_rps_order() {
        let join = config_join(&json!({
            "filters": [],
            "readout_modes": ["Normal", "High Gain"],
            "trains": []
        }));
        assert_eq!(join.readout_modes, two_modes());
    }
}
