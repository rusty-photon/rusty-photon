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

use axum::extract::{Form, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue};
use axum::response::{IntoResponse, Response};
use maud::{html, Html};
use serde_json::{Map, Value};
use tracing::debug;

use crate::pages::{layout_with_nav, NavTab};
use crate::targets_client::TargetsError;
use crate::{AppState, RpState};

mod goals;

use goals::{
    binning_flagged, goal_flagged, mode_flagged, Goal, GoalEntry, GoalRowErrors, StoreChoices,
};
pub(crate) use goals::{goal_chip_fragment, goal_row_fragment};

/// Page title for the targets routes.
const TITLE: &str = "rusty-photon · targets";

/// The stale-goal badge text — a goal whose filter the rig's roster no
/// longer carries would fail mid-session at capture time.
const GOAL_FLAG: &str = "not in the rig's filter roster";

/// The stale-goal badge text for a goal whose readout mode none of the
/// rig's imaging cameras lists any more, which `capture` refuses.
const MODE_FLAG: &str = "not a readout mode of the rig's cameras";

/// The stale-goal badge text for a goal whose binning is larger than
/// every imaging camera takes, which `set_goals` refuses.
const BINNING_FLAG: &str = "not a binning of the rig's cameras";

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
    /// Each goal's progress as rp derived it (`good`, `desired_count`),
    /// index-aligned with `goals`: `get_target` and `list_targets` report
    /// one entry per goal, in goal order (rp.md § Progress derivation).
    progress: Vec<Option<(u32, u32)>>,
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
        progress: value
            .get("progress")
            .and_then(Value::as_array)
            .map_or_default(|progress| progress.iter().map(goal_progress).collect()),
        notes: opt_text("notes"),
        created_by: text("created_by"),
        updated_by: text("updated_by"),
        updated_at: text("updated_at"),
    }
}

/// One goal's entry of rp's progress list: its `good` frames and its
/// `desired_count`.
fn goal_progress(entry: &Value) -> Option<(u32, u32)> {
    let count = |field: &str| {
        entry
            .get(field)
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
    };
    count("good").zip(count("desired_count"))
}

/// What the targets pages join in from rp's `get_target_context`: the
/// filter roster, the readout modes and the binnings goals are validated
/// against, and the imaging trains' configured default position angles
/// (the PA field's inherit hint).
#[derive(Debug, Default)]
struct ConfigJoin {
    /// The filter roster, in rp's order (the order the menu offers them
    /// in).
    filter_roster: Vec<String>,
    /// The imaging cameras' readout modes, in rp's order.
    readout_modes: Vec<String>,
    /// The square binnings the imaging cameras take, `1x1` up, in rp's
    /// order.
    binnings: Vec<String>,
    train_defaults: Vec<(String, f64)>,
}

/// The list of names `get_target_context` reports under `field`.
fn context_names(context: &Value, field: &str) -> Vec<String> {
    context
        .get(field)
        .and_then(Value::as_array)
        .map_or_default(|names| {
            names
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
}

fn config_join(context: &Value) -> ConfigJoin {
    let mut join = ConfigJoin {
        filter_roster: context_names(context, "filters"),
        readout_modes: context_names(context, "readout_modes"),
        binnings: context_names(context, "binnings"),
        ..ConfigJoin::default()
    };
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
                        @if binning_flagged(&goal.binning, &join.binnings) {
                            span.goal-flag { (format!("{:?} {BINNING_FLAG}", goal.binning)) }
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
    /// Each goal under its key, drawn as a chip or an open row.
    goals: Vec<GoalEntry>,
}

impl FormEcho {
    /// The stored row's values, each goal resting as a chip with the
    /// progress rp derived for it.
    fn from_row(row: &Row) -> Self {
        Self {
            display_name: row.display_name.clone(),
            position_angle: row.position_angle_degrees.map_or_default(trim_float),
            goals: row
                .goals
                .iter()
                .enumerate()
                .map(|(index, goal)| {
                    let progress = row.progress.get(index).copied().flatten();
                    GoalEntry::stored(index, goal.clone(), progress)
                })
                .collect(),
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
    /// Each goal's field errors, index-aligned with the echoed goals
    /// (empty when no goal has one).
    goals: Vec<GoalRowErrors>,
}

impl FormErrors {
    fn any(&self) -> bool {
        self.display_name.is_some()
            || self.position_angle.is_some()
            || self.goals.iter().any(GoalRowErrors::any)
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
    (join, store): (&ConfigJoin, &StoreChoices),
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
                @if let Some(line) = goals::integration_line(&row.goals, &row.progress) {
                    div.integration { (line) }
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
                        @for (index, entry) in echo.goals.iter().enumerate() {
                            (goals::entry_markup(entry, errors.goals.get(index), join, store))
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

/// Fetch one row, the config join and the store's goals (the goals
/// editor's menus), and render the form. `override_form` carries a
/// rejected submission's values and field errors; `banner` the save's
/// outcome.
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
    let store = match rp.targets.list_targets().await {
        Ok(targets) => StoreChoices::from_targets(&targets),
        Err(err) => return targets_error_card(&err),
    };
    let join = config_join(&context);
    let row = parse_row(&target);
    let (echo, errors) =
        override_form.unwrap_or_else(|| (FormEcho::from_row(&row), FormErrors::default()));
    review_markup(&row, &echo, &errors, banner.as_ref(), (&join, &store))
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
    // A goal whose every field is empty is dropped: the belt-and-braces
    // companion to a row's Remove.
    echo.goals = goals::submitted_goals(&form)
        .into_iter()
        .filter(|entry| !entry.goal.is_blank())
        .collect();
    let goals = match goals::wire_goals(&echo.goals) {
        Ok(goals) => goals,
        Err(rejected) => {
            // The offending goals open: a bad count as its row, a bad
            // gain or offset in Custom…, where its field carries the error.
            for (entry, row_errors) in echo.goals.iter_mut().zip(&rejected.rows) {
                if row_errors.any() {
                    entry.open(true);
                }
            }
            let banner = rejected.count.map(|(index, message)| {
                if let Some(entry) = echo.goals.get_mut(index) {
                    entry.open(false);
                }
                ReviewBanner::Problem(message)
            });
            errors.goals = rejected.rows;
            debug!(slug, "the goal set is rejected before any write");
            return respond(
                &state,
                review_state(rp, &slug, Some((echo, errors)), banner).await,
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
                // The goal rp's refusal names opens, every goal kept.
                if let Some((index, camera)) = goals::refused_goal(&msg) {
                    if let Some(entry) = echo.goals.get_mut(index) {
                        entry.open(camera);
                    }
                }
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

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::sync::Arc;

    use serde_json::json;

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
        assert_eq!(join.filter_roster, ["Ha", "OIII", "SII"]);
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

    /// The review page's reads beside `get_target` — the config join and
    /// the store's goals — answering, as the save-path re-render needs.
    fn state_with_review_reads(mut targets: MockTargetsClient) -> AppState {
        targets
            .expect_target_context()
            .returning(|| Ok(json!({ "filters": [], "trains": [] })));
        targets.expect_list_targets().returning(|| Ok(Vec::new()));
        state_with_targets(targets)
    }

    /// One goal as an open row submits it on the camera menu, under the
    /// key `n1`: the menu's value stands for the three settings, over the
    /// hidden ones the row was drawn on.
    fn camera_menu_goal(count: &str, camera: &str) -> Vec<(String, String)> {
        [
            ("goal[n1][open]", "1"),
            ("goal[n1][filter]", "Ha"),
            ("goal[n1][exposure_duration]", "5m"),
            ("goal[n1][desired_count]", count),
            ("goal[n1][binning]", "1x1"),
            ("goal[n1][readout_mode]", ""),
            ("goal[n1][gain]", ""),
            ("goal[n1][offset]", ""),
            ("goal[n1][camera]", camera),
        ]
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .to_vec()
    }

    /// One goal as an open row in Custom… submits it: the three settings
    /// themselves.
    fn custom_goal(readout_mode: &str, gain: &str, offset: &str) -> Vec<(String, String)> {
        [
            ("goal[n1][open]", "1"),
            ("goal[n1][filter]", "Ha"),
            ("goal[n1][exposure_duration]", "5m"),
            ("goal[n1][desired_count]", "5"),
            ("goal[n1][binning]", "1x1"),
            ("goal[n1][readout_mode]", readout_mode),
            ("goal[n1][gain]", gain),
            ("goal[n1][offset]", offset),
        ]
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .to_vec()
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
            axum::extract::State(state_with_review_reads(targets)),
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
        form.extend(camera_menu_goal("a dozen", "||"));
        let html = run_save(targets, form).await;
        assert!(html.contains("not a whole number"), "{html}");
        // The submitted row survives the re-render, open, for correction.
        assert!(
            html.contains(
                r#"name="goal[n1][desired_count]" id="goal-n1-desired_count" value="a dozen""#
            ),
            "{html}"
        );
    }

    #[tokio::test]
    async fn a_bad_frame_count_on_a_chip_opens_its_row() {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_get_target()
            .returning(|_| Ok(stored_target()));
        let mut form = base_form();
        // A resting chip carries no `open` marker.
        form.extend(
            camera_menu_goal("a dozen", "||")
                .into_iter()
                .filter(|(name, _)| name != "goal[n1][open]" && name != "goal[n1][camera]"),
        );
        let html = run_save(targets, form).await;
        assert!(
            html.contains(r#"<div class="goal-row" data-key="n1">"#),
            "{html}"
        );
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
        form.extend(custom_goal("High Gain Mode 16BIT", "high", "30"));
        let html = run_save(targets, form).await;
        // The offending input sits in the invalid field, its text kept.
        assert!(
            html.contains(
                r#"<div class="field invalid"><input type="text" name="goal[n1][gain]" id="goal-n1-gain" value="high""#
            ),
            "{html}"
        );
        assert!(html.contains("not a whole number"), "{html}");
        // The row's other settings survive the re-render for correction.
        assert!(
            html.contains(r#"name="goal[n1][readout_mode]" id="goal-n1-readout_mode" value="High Gain Mode 16BIT""#),
            "{html}"
        );
        assert!(
            html.contains(r#"name="goal[n1][offset]" id="goal-n1-offset" value="30""#),
            "{html}"
        );
        assert!(!html.contains("banner error"), "{html}");
    }

    #[tokio::test]
    async fn a_non_integer_gain_on_the_camera_menu_opens_custom_with_its_error() {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_get_target()
            .returning(|_| Ok(stored_target()));
        let mut form = base_form();
        form.extend(camera_menu_goal("5", "high|30|"));
        let html = run_save(targets, form).await;
        assert!(
            html.contains(
                r#"<div class="field invalid"><input type="text" name="goal[n1][gain]" id="goal-n1-gain" value="high""#
            ),
            "{html}"
        );
    }

    #[tokio::test]
    async fn rps_refusal_of_a_goal_opens_that_goal_and_keeps_the_others() {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_get_target()
            .returning(|_| Ok(stored_target()));
        targets.expect_update_target().returning(|_, _| Ok(()));
        targets.expect_set_goals().returning(|_, _| {
            Err(TargetsError::Tool(
                "goals[1].binning: 4x4 is larger than every imaging camera takes".to_string(),
            ))
        });
        let mut form = base_form();
        for key in ["0", "1"] {
            form.extend(
                [
                    ("filter", "Ha"),
                    ("exposure_duration", "5m"),
                    ("desired_count", "5"),
                    ("binning", if key == "1" { "4x4" } else { "1x1" }),
                ]
                .map(|(field, value)| (format!("goal[{key}][{field}]"), value.to_string())),
            );
        }
        let html = run_save(targets, form).await;
        assert!(html.contains("Details saved; goals were not"), "{html}");
        assert!(
            html.contains(r#"<div class="goal-chip" data-key="0">"#),
            "{html}"
        );
        assert!(
            html.contains(r#"<div class="goal-row" data-key="1">"#),
            "{html}"
        );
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
        form.extend(camera_menu_goal("5", "30|30|High Gain Mode 16BIT"));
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
            axum::extract::State(state_with_review_reads(targets)),
            Path("m-82".to_string()),
            HeaderMap::new(),
        )
        .await;
        let html = body_of(response).await;
        // The goal rests as a chip carrying its settings.
        assert!(
            html.contains(
                r#"<input type="hidden" name="goal[0][readout_mode]" value="High Gain Mode 16BIT">"#
            ),
            "{html}"
        );
        assert!(
            html.contains(r#"<input type="hidden" name="goal[0][gain]" value="30">"#),
            "{html}"
        );
        assert!(
            html.contains(r#"<input type="hidden" name="goal[0][offset]" value="30">"#),
            "{html}"
        );
        assert!(html.contains(">HGM g30 o30<"), "{html}");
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
            axum::extract::State(state_with_review_reads(targets)),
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
            axum::extract::State(state_with_review_reads(targets)),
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
            axum::extract::State(state_with_review_reads(targets)),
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
    async fn a_failed_store_read_on_the_review_page_renders_the_retry_card() {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_get_target()
            .returning(|_| Ok(stored_target()));
        targets
            .expect_target_context()
            .returning(|| Ok(json!({ "filters": [], "trains": [] })));
        targets
            .expect_list_targets()
            .returning(|| Err(TargetsError::Unavailable("connection reset".to_string())));
        let response = review(
            axum::extract::State(state_with_targets(targets)),
            Path("m-82".to_string()),
            HeaderMap::new(),
        )
        .await;
        let html = body_of(response).await;
        assert!(html.contains("targets-unavailable"), "{html}");
    }

    #[tokio::test]
    async fn the_review_page_draws_each_goals_progress_and_the_integration_header() {
        let mut targets = MockTargetsClient::new();
        targets.expect_get_target().returning(|_| {
            let mut target = stored_target();
            target["goals"] = json!([
                { "filter": "L", "binning": "1x1", "exposure_duration": "1m", "desired_count": 100 },
                { "filter": "Ha", "binning": "1x1", "exposure_duration": "5m", "desired_count": 80 }
            ]);
            target["progress"] = json!([
                { "filter": "L", "binning": "1x1", "exposure_duration": "1m",
                  "desired_count": 100, "good": 62, "total": 64 },
                { "filter": "Ha", "binning": "1x1", "exposure_duration": "5m",
                  "desired_count": 80, "good": 40, "total": 40 }
            ]);
            Ok(target)
        });
        let response = review(
            axum::extract::State(state_with_review_reads(targets)),
            Path("m-82".to_string()),
            HeaderMap::new(),
        )
        .await;
        let html = body_of(response).await;
        assert!(
            html.contains(r#"<div class="integration">4h 22m of 8h 20m taken</div>"#),
            "{html}"
        );
        assert!(html.contains(">62/100<"), "{html}");
        assert!(html.contains(">40/80<"), "{html}");
    }

    // --- the stale-goal flags in the inbox --------------------------------------

    #[test]
    fn an_inbox_goal_larger_than_the_rigs_binnings_is_flagged() {
        let row = Row {
            slug: "m-82".to_string(),
            goals: vec![goals::Goal {
                binning: "4x4".to_string(),
                ..goals::Goal::default()
            }],
            ..Row::default()
        };
        let join = ConfigJoin {
            binnings: vec!["1x1".to_string(), "2x2".to_string()],
            ..ConfigJoin::default()
        };
        let html = row_markup(&row, &join).into_string();
        assert!(
            html.contains(&format!(
                r#"<span class="goal-flag">&quot;4x4&quot; {BINNING_FLAG}</span>"#
            )),
            "{html}"
        );
    }

    #[test]
    fn join_reads_the_readout_modes_and_binnings_in_rps_order() {
        let join = config_join(&json!({
            "filters": [],
            "readout_modes": ["Normal", "High Gain"],
            "binnings": ["1x1", "2x2", "3x3"],
            "trains": []
        }));
        assert_eq!(join.readout_modes, ["Normal", "High Gain"]);
        assert_eq!(join.binnings, ["1x1", "2x2", "3x3"]);
    }

    #[test]
    fn a_row_reads_each_goals_progress_in_goal_order() {
        let row = parse_row(&json!({
            "goals": [
                { "filter": "L", "binning": "1x1", "exposure_duration": "1m", "desired_count": 100 },
                { "filter": "Ha", "binning": "1x1", "exposure_duration": "5m", "desired_count": 80 }
            ],
            "progress": [
                { "desired_count": 100, "good": 62, "total": 64 },
                { "desired_count": 80, "good": 0, "total": 3 }
            ]
        }));
        assert_eq!(row.progress, [Some((62, 100)), Some((0, 80))]);
    }
}
