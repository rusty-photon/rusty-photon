//! The targets inbox (`/targets`) — rp's target store as an operator
//! surface (`docs/services/ui-htmx.md` "Targets inbox").
//!
//! Pending targets await review, active targets sit in the roster
//! section, and the per-target review page shows the target on the sky
//! ([`sky`]), opens the framing view that moves it ([`framing`]), and edits
//! the acquisition goals, the display name, notes and framing position
//! angle, then activates or discards the target.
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

use crate::pages::{layout_with_nav, NavTab, Navigation};
use crate::targets_client::TargetsError;
use crate::{AppState, RpState};

mod choice;
mod framing;
mod goals;
mod sky;
mod tonight;

use std::time::SystemTime;

pub(crate) use choice::ListQuery;
use choice::{Show, Sort};
use tonight::Night;

pub(crate) use framing::{
    apply_framing, framing_readout, framing_view, framing_view_fragment, framing_wider,
    save_framing_as_new_target,
};
use goals::{
    binning_flagged, goal_flagged, mode_flagged, Goal, GoalEntry, GoalRowErrors, Held, StoreChoices,
};
pub(crate) use goals::{goal_chip_fragment, goal_row_fragment, goals_unsaved_fragment};
pub(crate) use sky::{sky_fragment, thumbnail_fragment};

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

/// The inbox's `#targets-page` fragment, or, unless htmx asked, the full
/// page: the controls as `query` chose them, the fragment, the element the
/// **Imaging now** stream swaps its `<style>` into, under the page's one SSE
/// connection (`docs/services/ui-htmx.md` § Imaging now), and the redraw,
/// outside what the list's answers swap, so an error card keeps it.
fn list_page(state: &AppState, query: &ListQuery, fragment: Html, headers: &HeaderMap) -> Response {
    if is_htmx(headers) {
        return fragment.into_response();
    }
    let body = html! {
        script src="/assets/htmx-ext-sse.js" {}
        div #targets-view hx-ext="sse" sse-connect="/targets/imaging" {
            (choice::controls(query))
            (fragment)
            div #imaging-now sse-swap="imaging" {}
            // Every ten minutes, the list as chosen again, so the night's
            // mark, the window that counts and the order move on.
            div.redraw hidden hx-get="/targets" hx-include="#targets-controls"
                hx-trigger="every 600s" hx-target="#targets-page" hx-swap="outerHTML"
                hx-sync="#targets-controls:replace" {}
        }
    };
    layout_with_nav(TITLE, NavTab::Targets, &state.nav_links(headers), &body).into_response()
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
    /// The target as a mosaic of panels (rp.md § Mosaics); `None` for a
    /// single frame.
    mosaic: Option<rp_targets::Mosaic>,
    goals: Vec<Goal>,
    /// Each goal's progress as rp derived it (`good`, `desired_count`),
    /// index-aligned with `goals`: `get_target` and `list_targets` report
    /// one entry per goal, in goal order (rp.md § Progress derivation).
    progress: Vec<Option<(u32, u32)>>,
    /// A mosaic's panels' progress, in panel order, each panel's list
    /// index-aligned with `goals` (rp.md § Mosaics); empty for a single
    /// frame, or a mosaic whose panels rp reports as `null`.
    panel_progress: Vec<Vec<Option<(u32, u32)>>>,
    /// The frames rp's scan finds on disk for the target's goals, rejected
    /// ones included: each goal's `total`, summed.
    frames_on_disk: u64,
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
        mosaic: value
            .get("mosaic")
            .filter(|mosaic| !mosaic.is_null())
            .and_then(|mosaic| serde_json::from_value(mosaic.clone()).ok()),
        goals: value
            .get("goals")
            .and_then(Value::as_array)
            .map_or_default(|goals| goals.iter().map(Goal::from_wire).collect()),
        progress: value
            .get("progress")
            .and_then(Value::as_array)
            .map_or_default(|progress| progress.iter().map(goal_progress).collect()),
        panel_progress: value
            .get("panels")
            .and_then(Value::as_array)
            .map_or_default(|panels| {
                panels
                    .iter()
                    .map(|panel| {
                        panel
                            .get("progress")
                            .and_then(Value::as_array)
                            .map_or_default(|progress| progress.iter().map(goal_progress).collect())
                    })
                    .collect()
            }),
        frames_on_disk: sky::frames_taken(value),
        notes: opt_text("notes"),
        created_by: text("created_by"),
        updated_by: text("updated_by"),
        updated_at: text("updated_at"),
    }
}

impl Row {
    /// The panels the target images: its mosaic's, or 1 for a single
    /// frame.
    fn panel_count(&self) -> u16 {
        self.mosaic
            .as_ref()
            .map_or(1, rp_targets::Mosaic::panel_count)
    }
}

/// A mosaic's grid, columns by rows: `2 × 2`.
fn grid_text(columns: u8, rows: u8) -> String {
    format!("{columns} × {rows}")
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
/// against, and the imaging trains (the PA field's hint, and the frame the
/// sky draws).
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
    /// The imaging trains, in rp's order.
    imaging_trains: Vec<ImagingTrain>,
}

/// An imaging train as `get_target_context` reports it.
#[derive(Debug, Clone, Default, PartialEq)]
struct ImagingTrain {
    id: String,
    /// `default_position_angle_degrees`: the angle a target without its
    /// own inherits, and the angle the camera of a train with no rotator
    /// sits at.
    default_angle: Option<f64>,
    /// The train's sole rotator.
    rotator: Option<String>,
    /// `field_of_view_degrees`, unknown while the train's focal length or
    /// its camera's geometry is.
    field: Option<crate::sky::Field>,
}

impl ImagingTrain {
    fn from_context(train: &Value) -> Self {
        let field = train.get("field_of_view_degrees").and_then(|field| {
            Some(crate::sky::Field {
                width_deg: field.get("width")?.as_f64()?,
                height_deg: field.get("height")?.as_f64()?,
            })
        });
        Self {
            id: train
                .get("train_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            default_angle: train
                .get("default_position_angle_degrees")
                .and_then(Value::as_f64),
            rotator: train
                .get("rotator_id")
                .and_then(Value::as_str)
                .map(str::to_string),
            field,
        }
    }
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
        join.imaging_trains = trains
            .iter()
            .filter(|train| {
                train
                    .get("purpose")
                    .and_then(Value::as_str)
                    .is_none_or(|p| p == "imaging")
            })
            .map(ImagingTrain::from_context)
            .filter(|train| !train.id.is_empty())
            .collect();
    }
    join
}

/// Order a section's rows as `sort` says: tonight's order, by when the
/// window that counts opens, then the targets whose windows have all
/// closed, then those with no window, then complete ones, ties by name;
/// or by name, which tonight's order is too without the night.
fn order(listed: &mut [&Listed], sort: Sort, night: Option<&Night>, now: SystemTime) {
    match (sort, night) {
        (Sort::Tonight, Some(night)) => listed.sort_by(|a, b| {
            let rank = |listed: &Listed| {
                if listed.complete() {
                    (3, None)
                } else {
                    night
                        .of(&listed.row.slug)
                        .map_or((2, None), |target| target.rank(now))
                }
            };
            rank(a)
                .cmp(&rank(b))
                .then_with(|| a.row.display_name.cmp(&b.row.display_name))
        }),
        _ => listed.sort_by(|a, b| a.row.display_name.cmp(&b.row.display_name)),
    }
}

/// Whether the list keeps a row, as the chip and the search choose:
/// **Up tonight** keeps a target with a window tonight and goals left, and
/// an active one without goals, which `deep_sky` images with its fallback
/// exposure; **To review** leaves out the active section, not its rows.
fn keeps(listed: &Listed, query: &ListQuery, night: Option<&Night>) -> bool {
    let row = listed.row;
    let chosen = match query.show() {
        Show::All | Show::Review => true,
        Show::Tonight => {
            let up = night
                .and_then(|night| night.of(&row.slug))
                .is_some_and(|target| !target.windows.is_empty());
            up && if row.goals.is_empty() {
                row.active
            } else {
                !listed.complete()
            }
        }
        Show::Mosaics => row.mosaic.is_some(),
        Show::Complete => listed.complete(),
    };
    chosen
        && query.matches(&[
            &row.display_name,
            &row.slug,
            row.catalog_ref.as_deref().unwrap_or_default(),
        ])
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
                // A reload of the page it is on: the inbox, or a review page
                // whose read or button rp did not answer.
                button.link type="button" data-reload { "Retry" }
            }
        }
    }
}

fn error_card(message: &str) -> Html {
    html! {
        div #targets-page.card {
            div class="banner error" { span.dot {} span { (message) } }
            p {
                a.link href="/targets" data-up { "Back to targets" }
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

/// Fetch the store, the config join and the night; render the list as
/// `query` chose it. The night failing draws the list without it.
async fn inbox_state(rp: &RpState, survey: bool, query: &ListQuery) -> Html {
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
    let night = rp
        .targets
        .night()
        .await
        .map(|night| Night::parse(&night))
        .map_err(|err| {
            debug!(error = %err, "get_night failed; the list draws without the night");
            err.to_string()
        });
    let join = config_join(&context);
    let rows: Vec<Row> = targets.iter().map(parse_row).collect();
    inbox_markup(&rows, &join, survey, &night, query, SystemTime::now())
}

/// The list as `query` chose it, `night` the night or why it could not be
/// read, `now` the time of the draw.
fn inbox_markup(
    rows: &[Row],
    join: &ConfigJoin,
    survey: bool,
    night: &Result<Night, String>,
    query: &ListQuery,
    now: SystemTime,
) -> Html {
    if rows.is_empty() {
        return html! {
            div #targets-page.card {
                div.empty-state {
                    h2 { "No targets yet" }
                    p {
                        "Press Align in your planetarium to import a framed \
                         target through the planetarium bridge, or add one \
                         with rp's add_target tool over MCP. Imports land \
                         here, paused, for review."
                    }
                }
            }
        };
    }
    let listed: Vec<Listed> = rows.iter().map(Listed::of).collect();
    let all_pending: Vec<&Listed> = listed.iter().filter(|r| !r.row.active).collect();
    let all_active: Vec<&Listed> = listed.iter().filter(|r| r.row.active).collect();
    let tonight = night.as_ref().ok();
    let kept = |listed: &&&Listed| keeps(listed, query, tonight);
    let mut pending: Vec<&Listed> = all_pending.iter().filter(kept).copied().collect();
    let mut active: Vec<&Listed> = all_active.iter().filter(kept).copied().collect();
    order(&mut pending, query.sort(), tonight, now);
    order(&mut active, query.sort(), tonight, now);
    let row = |listed: &Listed| row_markup(listed, join, survey, tonight, now);
    html! {
        div #targets-page.targets-list data-nav-address=(query.address()) {
            div.targets-head {
                h1 { "Targets" }
                p.targets-stats {
                    (head_stats(&all_pending, &all_active))
                    " · times in " span data-zone { "UTC" }
                }
                @if let Err(reason) = night {
                    p.night-note { "Tonight is unknown: " (reason) }
                }
            }
            div.list {
                div.list-head aria-hidden="true" {
                    span {} span { "Target" } span { "Frames by filter" }
                    span { "Integration · tonight" }
                }
                section #inbox {
                    h2.list-group { "To review" span.count { (pending.len()) } }
                    @if pending.is_empty() {
                        p.empty-note {
                            @if all_pending.is_empty() {
                                "Nothing to review — every target is active."
                            } @else {
                                "No target here matches."
                            }
                        }
                    }
                    @for listed in &pending {
                        (row(listed))
                    }
                }
                @if query.show() != Show::Review {
                    section #active-roster {
                        h2.list-group { "Active" span.count { (active.len()) } }
                        @if active.is_empty() {
                            p.empty-note {
                                @if all_active.is_empty() {
                                    "No active targets yet."
                                } @else {
                                    "No target here matches."
                                }
                            }
                        }
                        @for listed in &active {
                            (row(listed))
                        }
                    }
                }
            }
        }
    }
}

/// A row of the targets list with what it shows of its goals: each goal's
/// bar as its chip draws it, the integration taken and planned, and the
/// status the row reads.
struct Listed<'a> {
    row: &'a Row,
    /// Each goal's frames taken against its count, index-aligned with the
    /// row's goals ([`goals::stored_bars`]).
    bars: Vec<Option<(u32, u32)>>,
    taken: std::time::Duration,
    planned: std::time::Duration,
}

impl<'a> Listed<'a> {
    fn of(row: &'a Row) -> Self {
        let panels = row.panel_count();
        Self {
            row,
            bars: goals::stored_bars(&row.goals, &row.progress, &row.panel_progress, panels),
            taken: goals::taken_integration(&row.goals, &row.progress, panels),
            planned: goals::planned_integration(&row.goals, panels),
        }
    }

    /// Whether the target has goals and every one has its frames.
    fn complete(&self) -> bool {
        !self.bars.is_empty()
            && self
                .bars
                .iter()
                .all(|bar| bar.is_some_and(|(good, count)| good >= count))
    }

    /// The status the row reads: a pending target is New with no frames
    /// on disk and Paused with some; an active one is Complete once every
    /// goal has its frames.
    fn status(&self) -> Option<Status> {
        if !self.row.active {
            Some(if self.row.frames_on_disk == 0 {
                Status::New
            } else {
                Status::Paused
            })
        } else if self.complete() {
            Some(Status::Complete)
        } else {
            None
        }
    }

    /// The share of the planned integration taken, in whole percent
    /// rounded down, and 100 only once every goal has its frames.
    fn percent(&self) -> u64 {
        if self.complete() {
            return 100;
        }
        self.taken
            .as_secs()
            .saturating_mul(100)
            .checked_div(self.planned.as_secs())
            .map_or(0, |percent| percent.min(99))
    }
}

/// A row's status: what the operator reads of the target at a glance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    New,
    Paused,
    Complete,
}

impl Status {
    const fn words(self) -> &'static str {
        match self {
            Self::New => "New",
            Self::Paused => "Paused",
            Self::Complete => "Complete",
        }
    }

    const fn class(self) -> &'static str {
        match self {
            Self::New => "status status-new",
            Self::Paused => "status status-paused",
            Self::Complete => "status status-complete",
        }
    }
}

/// The head's counts and the active targets' integration:
/// `8 active · 2 to review · 44h 25m of 128h 0m taken`, the integration
/// left out while the active targets plan none.
fn head_stats(pending: &[&Listed], active: &[&Listed]) -> String {
    let mut stats = format!("{} active · {} to review", active.len(), pending.len());
    let planned = active.iter().map(|listed| listed.planned).fold(
        std::time::Duration::ZERO,
        std::time::Duration::saturating_add,
    );
    if !planned.is_zero() {
        let taken = active.iter().map(|listed| listed.taken).fold(
            std::time::Duration::ZERO,
            std::time::Duration::saturating_add,
        );
        stats = format!(
            "{stats} · {} of {} taken",
            goals::integration_span(taken),
            goals::integration_span(planned)
        );
    }
    stats
}

/// The colour class of a goal's filter (`docs/services/ui-htmx.md` § The
/// inbox page, *Filter colours*): its name without case, spaces or
/// punctuation, and with a bandwidth suffix (`3nm`) dropped, matched
/// against each colour's names; `None` for a filter no colour names.
fn filter_hue(filter: &str) -> Option<&'static str> {
    let name: String = filter
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    let name = name.strip_suffix("nm").map_or(name.as_str(), |band| {
        band.trim_end_matches(|c: char| c.is_ascii_digit())
    });
    Some(match name {
        "l" | "lum" | "luminance" => "f-l",
        "r" | "red" => "f-r",
        "g" | "green" => "f-g",
        "b" | "blue" => "f-b",
        "ha" | "h" | "halpha" => "f-ha",
        "oiii" | "o3" | "o" => "f-oiii",
        "sii" | "s2" | "s" => "f-sii",
        _ => return None,
    })
}

fn row_markup(
    listed: &Listed,
    join: &ConfigJoin,
    survey: bool,
    night: Option<&Night>,
    now: SystemTime,
) -> Html {
    let row = listed.row;
    let target_night = night.and_then(|night| night.of(&row.slug));
    let review = format!("/targets/{}", row.slug);
    let catalog: Vec<String> = [
        row.catalog_ref.clone(),
        row.object_type.clone(),
        row.magnitude.map(|magnitude| format!("mag {magnitude}")),
    ]
    .into_iter()
    .flatten()
    .collect();
    html! {
        div.target-row data-slug=(row.slug) {
            a.thumb href=(review) tabindex="-1" aria-hidden="true" {
                (sky::thumbnail(row, join, survey))
                @if let Some(mosaic) = &row.mosaic {
                    span.grid-badge { (grid_text(mosaic.columns, mosaic.rows)) }
                }
            }
            div.who {
                div.name-line {
                    a.review href=(review) { (row.display_name) }
                    @if let Some(status) = listed.status() {
                        span class=(status.class()) { (status.words()) }
                    }
                    // Hidden but on the target rp is imaging, which the
                    // Imaging now stream's style names.
                    span.imaging-pill { "Imaging now" }
                }
                @if !catalog.is_empty() {
                    div.catalog { (catalog.join(" · ")) }
                }
                div.coords {
                    (row.slug)
                    (format!(" · RA {:.4} h · Dec {:+.3}° · ", row.ra_hours, row.dec_degrees))
                    span.position-angle {
                        "PA "
                        @match row.position_angle_degrees {
                            Some(angle) => (format!("{angle}°")),
                            None => "inherit",
                        }
                    }
                }
                @if !row.active {
                    (list_provenance(row))
                }
                div.actions {
                    // Each answer draws the list as the controls chose it,
                    // under the controls' one sync.
                    @if row.active {
                        button.pause type="button"
                            hx-post={ "/targets/" (row.slug) "/active?active=false" }
                            hx-include="#targets-controls" hx-sync="#targets-controls:replace"
                            hx-target="#targets-page" hx-swap="outerHTML" { "Pause" }
                    } @else {
                        button.activate type="button"
                            hx-post={ "/targets/" (row.slug) "/active?active=true" }
                            hx-include="#targets-controls" hx-sync="#targets-controls:replace"
                            hx-target="#targets-page" hx-swap="outerHTML" { "Activate" }
                        button.discard type="button"
                            hx-post={ "/targets/" (row.slug) "/delete" }
                            hx-include="#targets-controls" hx-sync="#targets-controls:replace"
                            hx-target="#targets-page" hx-swap="outerHTML"
                            hx-confirm={ "Discard " (row.display_name)
                                "? The store row is removed; frames on disk are untouched." }
                            { "Discard" }
                    }
                }
            }
            div.goals {
                @if row.goals.is_empty() {
                    span.goals-none { "No acquisition goals yet" }
                }
                @for (index, (goal, bar)) in row.goals.iter().zip(&listed.bars).enumerate() {
                    (goal_line(
                        goal,
                        *bar,
                        row.panel_count(),
                        join,
                        target_night.and_then(|target| target.goal_held(index)),
                    ))
                }
            }
            div.row-integration {
                @if !row.goals.is_empty() {
                    @if listed.taken.is_zero() {
                        span.row-integration-text {
                            (goals::integration_span(listed.planned)) " planned"
                        }
                    } @else {
                        (ring(listed.percent(), listed.complete()))
                        span.row-integration-text {
                            span.taken { (goals::integration_span(listed.taken)) }
                            " "
                            span.planned { "of " (goals::integration_span(listed.planned)) }
                        }
                    }
                }
            }
            (tonight::cell(night, &row.slug, now))
            a.chev href=(review) tabindex="-1" aria-hidden="true" { "›" }
        }
    }
}

/// A goal's line in the list: its filter's swatch, a bar of its frames
/// against its count, and the goal in its chip's words with the frames
/// taken before the count (`Ha 31/50 × 5m`, the binning when it is not
/// `1x1`, its camera settings abbreviated), the whole summary its title,
/// its stale-goal badges after it, and how the Moon holds it back tonight,
/// when it does.
fn goal_line(
    goal: &Goal,
    bar: Option<(u32, u32)>,
    panels: u16,
    join: &ConfigJoin,
    moon: Option<tonight::Held>,
) -> Html {
    let met = bar.is_some_and(|(good, count)| good >= count);
    let class = [
        Some("goal-line"),
        filter_hue(&goal.filter),
        met.then_some("met"),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" ");
    let mut frames = bar.map_or_else(
        || {
            let count = goal.desired_count.parse::<u32>().map_or_else(
                |_| goal.desired_count.clone(),
                |count| count.saturating_mul(u32::from(panels)).to_string(),
            );
            format!("{count} × {}", goal.exposure)
        },
        |(good, count)| format!("{good}/{count} × {}", goal.exposure),
    );
    if !goal.binning.is_empty() && goal.binning != "1x1" {
        frames.push(' ');
        frames.push_str(&goal.binning);
    }
    html! {
        div class=(class) title=(goal.summary(panels)) {
            span.swatch aria-hidden="true" {}
            span.goal-filter { (goal.filter) }
            @if let Some((good, count)) = bar {
                progress value=(good.min(count)) max=(count)
                    aria-label={ (goal.filter) " frames" } {}
            }
            span.goal-frames { (frames) }
            @if let Some(camera) = goal.camera_abbreviation() {
                span.goal-camera { (camera) }
            }
            @if goal_flagged(&goal.filter, &join.filter_roster) {
                span.goal-flag { (format!("{:?} {GOAL_FLAG}", goal.filter)) }
            }
            @if binning_flagged(&goal.binning, &join.binnings) {
                span.goal-flag { (format!("{:?} {BINNING_FLAG}", goal.binning)) }
            }
            @if mode_flagged(&goal.readout_mode, &join.readout_modes) {
                span.goal-flag { (format!("{:?} {MODE_FLAG}", goal.readout_mode)) }
            }
            @if let Some(held) = moon {
                (tonight::held_mark(held))
            }
        }
    }
}

/// The ring of a row's share of its planned integration taken, `percent`
/// whole percent, green once `complete`. A row that has taken some but
/// under 1 % reads "<1%" with the ring empty, rather than a dot at its
/// top reading 0.
fn ring(percent: u64, complete: bool) -> Html {
    html! {
        svg class={ "ring" @if complete { " done" } } viewBox="0 0 36 36"
            data-percent=(percent) role="img"
            aria-label={ @if percent == 0 { "under 1 % taken" } @else { (percent) " % taken" } } {
            circle.ring-track cx="18" cy="18" r="15.5" {}
            @if percent > 0 {
                circle.ring-fill cx="18" cy="18" r="15.5" pathLength="100"
                    stroke-dasharray={ (percent) " 100" } transform="rotate(-90 18 18)" {}
            }
            text x="18" y="18" text-anchor="middle" dominant-baseline="central" {
                @if percent == 0 { "<1%" } @else { (percent) "%" }
            }
        }
    }
}

/// A pending row's provenance in the list: who added it, then the
/// target's notes, which for an import say how it was imported, clamped
/// to two lines by the stylesheet and whole in the line's title. The
/// review page carries the whole line ([`provenance_markup`]).
fn list_provenance(row: &Row) -> Html {
    let added = format!("added by {}", row.created_by);
    let whole = row
        .notes
        .as_ref()
        .map_or_else(|| added.clone(), |notes| format!("{added} · {notes}"));
    html! {
        div.provenance title=(whole) { (whole) }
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
    /// The stored row's values, each goal resting as a chip.
    fn from_row(row: &Row) -> Self {
        Self {
            display_name: row.display_name.clone(),
            position_angle: row.position_angle_degrees.map_or_default(trim_float),
            goals: row
                .goals
                .iter()
                .enumerate()
                .map(|(index, goal)| GoalEntry::stored(index, goal.clone()))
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
    /// The framing view's **Save as a new target** created this target,
    /// and paused the original it names, when it was active.
    FramingSavedAsNew {
        paused: Option<String>,
    },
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
                    // Said once: the entry's address drops the query that
                    // asked for it (`data-nav-address`, nav.js).
                    ReviewBanner::FramingSavedAsNew { paused } => div class="banner ok"
                        data-nav-address={ "/targets/" (row.slug) } {
                        span.dot {}
                        span {
                            "Framing saved as a new target."
                            @if let Some(original) = paused {
                                " " (original) " is paused."
                            }
                        }
                    },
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
                @if let Some(line) =
                    goals::integration_line(&row.goals, &row.progress, row.panel_count()) {
                    div.integration { (line) }
                }
                (provenance_markup(row))
            }
            (sky::placeholder(&row.slug))
            p.sky-actions {
                a.frame-open href={ "/targets/" (row.slug) "/frame" } { "Frame…" }
            }
            form #target-form hx-post={ "/targets/" (row.slug) }
                hx-target="#targets-page" hx-swap="outerHTML" {
                (goals::goals_card(&echo.goals, &errors.goals,
                    &Held::stored(&row.goals, &row.progress, row.panel_count())
                        .with_panel_progress(&row.panel_progress), (join, store)))
                // Open while a field in it carries an error, so the error
                // shows.
                details.target-details
                    open[errors.display_name.is_some() || errors.position_angle.is_some()] {
                    summary { "Name, angle and notes · " (details_summary(join, row)) }
                    (text_field("Display name", "display_name", &echo.display_name,
                        errors.display_name.as_deref()))
                    div class={ "field" @if errors.position_angle.is_some() { " invalid" } } {
                        label for="position_angle_degrees" { "Position angle" }
                        input type="text" name="position_angle_degrees"
                            id="position_angle_degrees" value=(echo.position_angle);
                        div.pa-hint { (pa_hint(join)) }
                        @for line in rotator_lines(join) {
                            div.pa-rotator { (line) }
                        }
                        @if let Some(error) = &errors.position_angle {
                            span.error { (error) }
                        }
                    }
                    div.field {
                        label for="notes" { "Notes" }
                        textarea name="notes" id="notes" { (row.notes.clone().unwrap_or_default()) }
                    }
                }
                button type="submit" { "Save" }
            }
            (review_actions(row))
        }
    }
}

/// The review page's buttons: **Activate** or **Pause**, which answer the
/// buttons alone, so what the page's form holds stays, and **Delete**.
fn review_actions(row: &Row) -> Html {
    html! {
        div #review-actions.actions {
            @if row.active {
                button.pause type="button"
                    hx-post={ "/targets/" (row.slug) "/active?active=false&from=review" }
                    hx-target="#review-actions" hx-swap="outerHTML" { "Pause" }
            } @else {
                button.activate type="button"
                    hx-post={ "/targets/" (row.slug) "/active?active=true&from=review" }
                    hx-target="#review-actions" hx-swap="outerHTML" { "Activate" }
            }
            button.discard type="button"
                hx-post={ "/targets/" (row.slug) "/delete?from=review" }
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
    let defaults: Vec<String> = join
        .imaging_trains
        .iter()
        .filter_map(|train| {
            train
                .default_angle
                .map(|angle| format!("{}: {angle:.1}°", train.id))
        })
        .collect();
    if defaults.is_empty() {
        "blank = inherit — north-up (0°)".to_string()
    } else {
        format!("blank = inherit — {}", defaults.join(", "))
    }
}

/// For each imaging train with no rotator, the angle its frames are at
/// whatever the field says, since nothing turns its camera; or, with no
/// default, that the angle its camera sits at is not configured.
fn rotator_lines(join: &ConfigJoin) -> Vec<String> {
    join.imaging_trains
        .iter()
        .filter(|train| train.rotator.is_none())
        .map(|train| {
            train.default_angle.map_or_else(
                || {
                    format!(
                        "{} has no rotator, and the angle its camera sits at is not \
                         configured (default_position_angle_degrees)",
                        train.id
                    )
                },
                |angle| format!("{} has no rotator: its frames are at {angle:.1}°", train.id),
            )
        })
        .collect()
}

/// The disclosure's summary: the angle the frame is at, as the sky draws
/// it on the first imaging train; with no imaging train, the target's own
/// angle.
fn details_summary(join: &ConfigJoin, row: &Row) -> String {
    join.imaging_trains.first().map_or_else(
        || {
            row.position_angle_degrees.map_or_else(
                || "angle: inherit".to_string(),
                |angle| format!("angle {angle:.1}°"),
            )
        },
        |train| match sky::frame_angle(train, row.position_angle_degrees) {
            sky::FrameAngle::At(angle) => format!("the frame is at {angle:.1}°"),
            sky::FrameAngle::NotConfigured => {
                format!("the angle {}'s camera sits at is not configured", train.id)
            }
        },
    )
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

/// `GET /targets` — the inbox, as the query's chip, sort and search choose.
pub(crate) async fn page(
    State(state): State<AppState>,
    Query(query): Query<ListQuery>,
    headers: HeaderMap,
) -> Response {
    let rp = state.rp();
    let markup = inbox_state(rp, state.survey_camera().is_some(), &query).await;
    list_page(&state, &query, markup, &headers)
}

/// The review page's query: `framing=new` when the framing view's **Save
/// as a new target** opens the new target, with `paused` naming the
/// original it paused.
#[derive(Debug, Default, serde::Deserialize)]
pub(crate) struct ReviewQuery {
    framing: Option<String>,
    paused: Option<String>,
}

impl ReviewQuery {
    fn banner(self) -> Option<ReviewBanner> {
        match self.framing.as_deref() {
            Some("new") => Some(ReviewBanner::FramingSavedAsNew {
                paused: self.paused,
            }),
            _ => None,
        }
    }
}

/// `GET /targets/{slug}` — the review form, saying that the framing was
/// saved as this new target when the framing view's **Save as a new
/// target** opened it.
pub(crate) async fn review(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    Query(query): Query<ReviewQuery>,
    headers: HeaderMap,
) -> Response {
    let rp = state.rp();
    let banner = query.banner();
    respond(
        &state,
        review_state(rp, &slug, None, banner).await,
        &headers,
    )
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
            // The offending goals open as their rows: a bad count, and a
            // bad gain or offset, whose field carries the error.
            for (entry, row_errors) in echo.goals.iter_mut().zip(&rejected.rows) {
                if row_errors.any() {
                    entry.open();
                }
            }
            let banner = rejected.count.map(|(index, message)| {
                if let Some(entry) = echo.goals.get_mut(index) {
                    entry.open();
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
                if let Some(entry) =
                    goals::refused_goal(&msg).and_then(|index| echo.goals.get_mut(index))
                {
                    entry.open();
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

/// The page a button that changes a target was pressed on: the inbox,
/// or, with `from=review`, the target's review page, whose answer keeps
/// to it (docs/services/ui-htmx.md § Navigation and the browser's
/// history).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum PressedOn {
    #[default]
    Inbox,
    Review,
}

#[derive(Debug, serde::Deserialize)]
pub(crate) struct ActiveQuery {
    active: bool,
    #[serde(default)]
    from: PressedOn,
}

#[derive(Debug, Default, serde::Deserialize)]
pub(crate) struct DeleteQuery {
    #[serde(default)]
    from: PressedOn,
}

/// `POST /targets/{slug}/active` — activate (`true`) or pause (`false`).
/// Answers with the refreshed inbox as the controls' values in the body
/// choose it, or, pressed on the review page,
/// the review page's buttons drawn again from rp's target, so what the
/// page's form holds stays; either under the address the page has. A
/// failure pressed on the review page answers the error card over the
/// whole page.
pub(crate) async fn set_active(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    Query(query): Query<ActiveQuery>,
    headers: HeaderMap,
    body: String,
) -> Response {
    let rp = state.rp();
    let list = ListQuery::from_form(&body);
    let mut fields = Map::new();
    fields.insert("active".to_string(), Value::Bool(query.active));
    let updated = rp.targets.update_target(&slug, fields).await;
    match (query.from, updated) {
        (PressedOn::Inbox, Ok(())) => list_page(
            &state,
            &list,
            inbox_state(rp, state.survey_camera().is_some(), &list).await,
            &headers,
        ),
        (PressedOn::Inbox, Err(err)) => {
            list_page(&state, &list, targets_error_card(&err), &headers)
        }
        (PressedOn::Review, Ok(())) => match rp.targets.get_target(&slug).await {
            Ok(target) => review_actions(&parse_row(&target)).into_response(),
            Err(err) => over_the_page(targets_error_card(&err)),
        },
        (PressedOn::Review, Err(err)) => over_the_page(targets_error_card(&err)),
    }
}

/// `card` in place of the whole `#targets-page`, whatever the control that
/// asked targets (`HX-Retarget`).
fn over_the_page(card: Html) -> Response {
    let mut response = card.into_response();
    let headers = response.headers_mut();
    headers.insert("HX-Retarget", HeaderValue::from_static("#targets-page"));
    headers.insert("HX-Reswap", HeaderValue::from_static("outerHTML"));
    response
}

/// `POST /targets/{slug}/delete` — discard. Answers with the refreshed
/// inbox as the controls' values in the body choose it, or, pressed on the review
/// page, up to the inbox, so the page of a target that no longer exists
/// leaves the browser's history.
pub(crate) async fn delete(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    Query(query): Query<DeleteQuery>,
    headers: HeaderMap,
    body: String,
) -> Response {
    let rp = state.rp();
    let list = ListQuery::from_form(&body);
    let markup = match rp.targets.delete_target(&slug).await {
        Ok(()) if query.from == PressedOn::Review => {
            debug!(slug, "deleted from its review page; up to the inbox");
            return Navigation::Up.to("/targets");
        }
        Ok(()) => inbox_state(rp, state.survey_camera().is_some(), &list).await,
        Err(err) => targets_error_card(&err),
    };
    list_page(&state, &list, markup, &headers)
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
    fn join_reads_the_roster_and_the_imaging_trains() {
        let context = json!({
            "filters": ["Ha", "OIII", "SII"],
            "trains": [
                { "train_id": "main", "purpose": "imaging",
                  "default_position_angle_degrees": 254.0, "rotator_id": null,
                  "field_of_view_degrees": { "width": 3.89, "height": 2.59 } },
                { "train_id": "guide", "purpose": "guiding",
                  "default_position_angle_degrees": 10.0 },
                { "train_id": "second", "purpose": "imaging",
                  "default_position_angle_degrees": null, "rotator_id": "falcon",
                  "field_of_view_degrees": null }
            ]
        });
        let join = config_join(&context);
        assert_eq!(join.filter_roster, ["Ha", "OIII", "SII"]);
        // Guiding trains are never the frame's, nor hint.
        assert_eq!(
            join.imaging_trains,
            [
                ImagingTrain {
                    id: "main".to_string(),
                    default_angle: Some(254.0),
                    rotator: None,
                    field: Some(crate::sky::Field {
                        width_deg: 3.89,
                        height_deg: 2.59
                    }),
                },
                ImagingTrain {
                    id: "second".to_string(),
                    default_angle: None,
                    rotator: Some("falcon".to_string()),
                    field: None,
                },
            ]
        );
    }

    fn imaging_train(id: &str, default_angle: Option<f64>, rotator: Option<&str>) -> ImagingTrain {
        ImagingTrain {
            id: id.to_string(),
            default_angle,
            rotator: rotator.map(str::to_string),
            field: None,
        }
    }

    #[test]
    fn pa_hint_names_train_defaults_or_north_up() {
        let join = ConfigJoin {
            imaging_trains: vec![
                imaging_train("main", Some(254.0), None),
                imaging_train("second", None, None),
            ],
            ..ConfigJoin::default()
        };
        assert_eq!(pa_hint(&join), "blank = inherit — main: 254.0°");
        assert_eq!(
            pa_hint(&ConfigJoin::default()),
            "blank = inherit — north-up (0°)"
        );
    }

    #[test]
    fn a_train_with_no_rotator_names_the_angle_its_frames_are_at() {
        let join = ConfigJoin {
            imaging_trains: vec![
                imaging_train("main", Some(351.5), None),
                imaging_train("rotated", Some(10.0), Some("falcon")),
                imaging_train("second", None, None),
            ],
            ..ConfigJoin::default()
        };
        assert_eq!(
            rotator_lines(&join),
            [
                "main has no rotator: its frames are at 351.5°",
                "second has no rotator, and the angle its camera sits at is not configured \
                 (default_position_angle_degrees)"
            ]
        );
    }

    #[test]
    fn the_disclosure_names_the_angle_the_frame_is_at() {
        let row = Row {
            position_angle_degrees: Some(30.0),
            ..Row::default()
        };
        let join = |train: ImagingTrain| ConfigJoin {
            imaging_trains: vec![train],
            ..ConfigJoin::default()
        };
        assert_eq!(
            details_summary(&join(imaging_train("main", Some(351.5), None)), &row),
            "the frame is at 351.5°"
        );
        assert_eq!(
            details_summary(
                &join(imaging_train("main", Some(351.5), Some("falcon"))),
                &row
            ),
            "the frame is at 30.0°"
        );
        assert_eq!(
            details_summary(&join(imaging_train("main", None, None)), &row),
            "the angle main's camera sits at is not configured"
        );
        assert_eq!(details_summary(&ConfigJoin::default(), &row), "angle 30.0°");
        assert_eq!(
            details_summary(&ConfigJoin::default(), &Row::default()),
            "angle: inherit"
        );
    }

    // --- the list's order and chips -------------------------------------------

    /// A row named `name` (its slug too), active, with one L goal of
    /// `count` frames, `good` of them taken.
    fn named(name: &str, count: u32, good: u32) -> Row {
        Row {
            slug: name.to_string(),
            display_name: name.to_string(),
            ..listed_row(true, &[("L", "1m", count, good)])
        }
    }

    /// A night naming each `(slug, windows)`, each window an hour range.
    fn night_with(targets: &[(&str, &[(u32, u32)])]) -> Night {
        let hour = |h: u32| format!("2026-12-25T{h:02}:00:00Z");
        let targets: Vec<Value> = targets
            .iter()
            .map(|(slug, windows)| {
                let windows: Vec<Value> = windows
                    .iter()
                    .map(|(from, until)| json!({ "from": hour(*from), "until": hour(*until) }))
                    .collect();
                json!({ "slug": slug, "windows": windows, "moon_held": [], "goals": [] })
            })
            .collect();
        Night::parse(&json!({
            "sunset": "2026-12-25T00:00:00Z", "sunrise": "2026-12-25T12:00:00Z",
            "dark_from": "2026-12-25T00:00:00Z", "dark_until": "2026-12-25T12:00:00Z",
            "targets": targets
        }))
    }

    fn at_hour(hour: u32) -> SystemTime {
        humantime::parse_rfc3339(&format!("2026-12-25T{hour:02}:30:00Z")).unwrap()
    }

    fn ordered(rows: &[Row], sort: Sort, night: Option<&Night>, now: SystemTime) -> Vec<String> {
        let listed: Vec<Listed> = rows.iter().map(Listed::of).collect();
        let mut refs: Vec<&Listed> = listed.iter().collect();
        order(&mut refs, sort, night, now);
        refs.iter()
            .map(|listed| listed.row.display_name.clone())
            .collect()
    }

    #[test]
    fn tonights_order_runs_by_the_window_that_counts_then_closed_then_none_then_complete() {
        let rows = [
            named("Never", 10, 0),
            named("Done", 10, 10),
            named("Late", 10, 0),
            named("Absent", 10, 0),
            named("Closed", 10, 0),
            named("Early", 10, 0),
            named("Also Early", 10, 0),
        ];
        let night = night_with(&[
            ("Never", &[]),
            ("Done", &[(1, 5)]),
            ("Late", &[(4, 6)]),
            ("Closed", &[(0, 2)]),
            ("Early", &[(1, 5)]),
            ("Also Early", &[(1, 5)]),
        ]);
        assert_eq!(
            ordered(&rows, Sort::Tonight, Some(&night), at_hour(2)),
            [
                "Also Early",
                "Early",
                "Late",
                "Closed",
                "Absent",
                "Never",
                "Done"
            ]
        );
        assert_eq!(
            ordered(&rows, Sort::Name, Some(&night), at_hour(2)),
            [
                "Absent",
                "Also Early",
                "Closed",
                "Done",
                "Early",
                "Late",
                "Never"
            ]
        );
        // Without the night, tonight's order is by name.
        assert_eq!(
            ordered(&rows, Sort::Tonight, None, at_hour(2)),
            ordered(&rows, Sort::Name, None, at_hour(2))
        );
    }

    fn kept(rows: &[Row], show: &str, q: &str, night: Option<&Night>) -> Vec<String> {
        let query = ListQuery::from_form(&format!("show={show}&q={q}"));
        rows.iter()
            .filter(|row| keeps(&Listed::of(row), &query, night))
            .map(|row| row.display_name.clone())
            .collect()
    }

    #[test]
    fn up_tonight_keeps_a_target_with_a_window_and_goals_left() {
        let goalless = |name: &str, active: bool| Row {
            slug: name.to_string(),
            display_name: name.to_string(),
            active,
            ..Row::default()
        };
        let rows = [
            named("Up", 10, 0),
            named("Up but done", 10, 10),
            named("Down", 10, 0),
            goalless("Up active without goals", true),
            goalless("Up pending without goals", false),
        ];
        let night = night_with(&[
            ("Up", &[(1, 5)]),
            ("Up but done", &[(1, 5)]),
            ("Down", &[]),
            ("Up active without goals", &[(1, 5)]),
            ("Up pending without goals", &[(1, 5)]),
        ]);
        assert_eq!(
            kept(&rows, "tonight", "", Some(&night)),
            ["Up", "Up active without goals"]
        );
        assert_eq!(kept(&rows, "tonight", "", None), Vec::<String>::new());
        assert_eq!(kept(&rows, "complete", "", Some(&night)), ["Up but done"]);
        assert_eq!(kept(&rows, "all", "", Some(&night)).len(), rows.len());
    }

    #[test]
    fn the_mosaics_chip_and_the_search_keep_their_own() {
        let mut mosaic = named("Heart Nebula", 10, 0);
        mosaic.mosaic = Some(
            serde_json::from_value(
                json!({ "train_id": "main", "columns": 2, "rows": 1, "overlap_percent": 15 }),
            )
            .unwrap(),
        );
        mosaic.catalog_ref = Some("IC 1805".to_string());
        let rows = [named("Andromeda", 10, 0), mosaic];
        assert_eq!(kept(&rows, "mosaics", "", None), ["Heart Nebula"]);
        assert_eq!(kept(&rows, "all", "ic+18", None), ["Heart Nebula"]);
        assert_eq!(kept(&rows, "all", "ANDRO", None), ["Andromeda"]);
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
            Query(ListQuery::default()),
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
            Query(ListQuery::default()),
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
        targets
            .expect_night()
            .returning(|| Ok(json!({ "targets": [] })));
        state_with_targets(targets)
    }

    /// One goal **Add goal** appended, open as its row, submits it under
    /// the key `n1`: its count, its three camera settings, and **Settings
    /// in use** on its blank entry.
    fn row_goal(
        count: &str,
        readout_mode: &str,
        gain: &str,
        offset: &str,
    ) -> Vec<(String, String)> {
        [
            ("goal[n1][open]", "1"),
            ("goal[n1][filter]", "Ha"),
            ("goal[n1][exposure_duration]", "5m"),
            ("goal[n1][desired_count]", count),
            ("goal[n1][binning]", "1x1"),
            ("goal[n1][readout_mode]", readout_mode),
            ("goal[n1][gain]", gain),
            ("goal[n1][offset]", offset),
            ("goal[n1][fill]", ""),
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
        form.extend(row_goal("a dozen", "", "", ""));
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
            row_goal("a dozen", "", "", "")
                .into_iter()
                .filter(|(name, _)| name != "goal[n1][open]" && name != "goal[n1][fill]"),
        );
        let html = run_save(targets, form).await;
        assert!(
            html.contains(r#"<div class="goal-row" data-key="n1" "#),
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
        form.extend(row_goal("5", "High Gain Mode 16BIT", "high", "30"));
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
    async fn a_non_integer_gain_on_a_chip_opens_its_row_with_the_error() {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_get_target()
            .returning(|_| Ok(stored_target()));
        let mut form = base_form();
        // A resting chip carries no `open` marker and no Settings in use.
        form.extend(
            row_goal("5", "", "high", "30")
                .into_iter()
                .filter(|(name, _)| name != "goal[n1][open]" && name != "goal[n1][fill]"),
        );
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
            html.contains(r#"<div class="goal-row" data-key="1" "#),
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
        form.extend(row_goal("5", "High Gain Mode 16BIT", "30", "30"));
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
            Query(ReviewQuery::default()),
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

    /// A stored target with one goal, `L 100 × 1m`, of which rp has
    /// taken 3.
    fn target_with_a_goal() -> Value {
        let mut target = stored_target();
        target["goals"] = json!([
            { "filter": "L", "binning": "1x1", "exposure_duration": "1m", "desired_count": 100 }
        ]);
        target["progress"] = json!([
            { "filter": "L", "binning": "1x1", "exposure_duration": "1m",
              "desired_count": 100, "good": 3, "total": 3 }
        ]);
        target
    }

    #[tokio::test]
    async fn the_review_pages_goals_card_carries_what_rp_holds_and_no_unsaved_changes() {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_get_target()
            .returning(|_| Ok(target_with_a_goal()));
        let response = review(
            axum::extract::State(state_with_review_reads(targets)),
            Path("m-82".to_string()),
            Query(ReviewQuery::default()),
            HeaderMap::new(),
        )
        .await;
        let html = body_of(response).await;
        assert!(
            html.contains(concat!(
                r#"<input type="hidden" name="held" value="{&quot;panels&quot;:1,&quot;goals&quot;:"#,
                r#"[{&quot;key&quot;:&quot;0&quot;,&quot;goal&quot;:{&quot;filter&quot;:&quot;L&quot;,"#,
            )),
            "{html}"
        );
        assert!(html.contains(r#"&quot;good&quot;:3}]}">"#), "{html}");
        assert!(html.contains(r#"<div id="goals-unsaved"></div>"#), "{html}");
        assert!(!html.contains("goal-unsaved"), "{html}");
        assert!(html.contains(">3/100<"), "{html}");
    }

    #[tokio::test]
    async fn a_rejected_save_counts_the_changes_against_what_rp_still_holds() {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_get_target()
            .returning(|_| Ok(target_with_a_goal()));
        let mut form = base_form();
        // The stored goal's count changed to one that is not a number, and
        // a goal added.
        form.extend(
            [
                ("goal[0][filter]", "L"),
                ("goal[0][binning]", "1x1"),
                ("goal[0][exposure_duration]", "1m"),
                ("goal[0][desired_count]", "a hundred"),
            ]
            .map(|(name, value)| (name.to_string(), value.to_string())),
        );
        form.extend(row_goal("5", "", "", ""));
        let html = run_save(targets, form).await;
        assert!(html.contains("not a whole number"), "{html}");
        assert!(
            html.contains(concat!(
                r#"<div id="goals-unsaved"><div class="goals-unsaved"><span class="dot"></span>"#,
                r#"<span class="goals-unsaved-text">Unsaved changes"#,
                r#"<span class="goals-unsaved-detail"> · 1 changed · 1 new</span>"#
            )),
            "{html}"
        );
    }

    #[tokio::test]
    async fn the_review_page_loads_the_sky_and_folds_name_angle_and_notes() {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_get_target()
            .returning(|_| Ok(stored_target()));
        targets.expect_target_context().returning(|| {
            Ok(json!({ "filters": [], "trains": [
                { "train_id": "main", "purpose": "imaging",
                  "default_position_angle_degrees": 351.5, "rotator_id": null }
            ] }))
        });
        targets.expect_list_targets().returning(|| Ok(Vec::new()));
        let response = review(
            axum::extract::State(state_with_targets(targets)),
            Path("m-82".to_string()),
            Query(ReviewQuery::default()),
            HeaderMap::new(),
        )
        .await;
        let html = body_of(response).await;
        assert!(
            html.contains(
                r#"<div class="sky awaiting" id="sky" hx-get="/targets/m-82/sky" hx-trigger="load" hx-swap="outerHTML">"#
            ),
            "{html}"
        );
        assert!(
            html.contains(
                r#"<details class="target-details"><summary>Name, angle and notes · the frame is at 351.5°</summary>"#
            ),
            "{html}"
        );
        assert!(
            html.contains(
                r#"<div class="pa-rotator">main has no rotator: its frames are at 351.5°</div>"#
            ),
            "{html}"
        );
        // The sky comes before the goals, and the goals before the
        // disclosure.
        let sky = html.find(r#"id="sky""#).unwrap();
        let goals = html.find(r#"id="goal-rows""#).unwrap();
        let details = html.find("<details").unwrap();
        assert!(sky < goals && goals < details, "{html}");
    }

    /// The review page of M 82, requested with `query`.
    async fn review_page(query: ReviewQuery) -> String {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_get_target()
            .returning(|_| Ok(stored_target()));
        let response = review(
            axum::extract::State(state_with_review_reads(targets)),
            Path("m-82".to_string()),
            Query(query),
            HeaderMap::new(),
        )
        .await;
        body_of(response).await
    }

    #[tokio::test]
    async fn the_review_page_offers_the_framing_view_under_the_sky() {
        let html = review_page(ReviewQuery::default()).await;
        let link = r#"<p class="sky-actions"><a class="frame-open" href="/targets/m-82/frame">Frame…</a></p>"#;
        let at = html.find(link).unwrap_or_else(|| panic!("{html}"));
        assert!(html.find(r#"id="sky""#).unwrap() < at, "{html}");
        assert!(!html.contains("Framing saved."), "{html}");
    }

    #[tokio::test]
    async fn the_review_page_says_nothing_for_a_framing_it_does_not_know() {
        // A `framing` value the page does not know draws no banner.
        let html = review_page(ReviewQuery {
            framing: Some("saved".to_string()),
            paused: None,
        })
        .await;
        assert!(!html.contains(r#"class="banner"#), "{html}");
    }

    #[tokio::test]
    async fn the_new_target_a_framing_was_saved_as_says_so_and_names_the_paused_original() {
        let html = review_page(ReviewQuery {
            framing: Some("new".to_string()),
            paused: Some("m-31".to_string()),
        })
        .await;
        // The banner names the address the page is at without the query
        // that asked for it, which the entry takes (nav.js).
        assert!(
            html.contains(
                r#"<div class="banner ok" data-nav-address="/targets/m-82"><span class="dot"></span><span>Framing saved as a new target. m-31 is paused.</span></div>"#
            ),
            "{html}"
        );
        let html = review_page(ReviewQuery {
            framing: Some("new".to_string()),
            paused: None,
        })
        .await;
        assert!(
            html.contains("<span>Framing saved as a new target.</span>"),
            "{html}"
        );
    }

    #[tokio::test]
    async fn a_mosaics_review_header_plans_its_goals_on_every_panel() {
        let mut targets = MockTargetsClient::new();
        targets.expect_get_target().returning(|_| {
            let mut target = stored_target();
            target["mosaic"] = json!({ "train_id": "main", "columns": 2, "rows": 2,
                                       "overlap_percent": 15 });
            target["goals"] = json!([
                { "filter": "L", "binning": "1x1", "exposure_duration": "1m", "desired_count": 100 }
            ]);
            // rp's progress of a mosaic: the goal's count times its panels.
            target["progress"] = json!([
                { "filter": "L", "binning": "1x1", "exposure_duration": "1m",
                  "desired_count": 400, "good": 150, "total": 152 }
            ]);
            // Each panel's own, uncapped.
            target["panels"] = json!([100, 50, 0, 0]
                .iter()
                .enumerate()
                .map(|(index, good)| json!({
                    "number": index + 1, "slug": format!("m-82-p{}", index + 1),
                    "progress": [{ "filter": "L", "binning": "1x1", "exposure_duration": "1m",
                                   "desired_count": 100, "good": good, "total": good }]
                }))
                .collect::<Vec<_>>());
            Ok(target)
        });
        let response = review(
            axum::extract::State(state_with_review_reads(targets)),
            Path("m-82".to_string()),
            Query(ReviewQuery::default()),
            HeaderMap::new(),
        )
        .await;
        let html = body_of(response).await;
        assert!(
            html.contains(r#"<div class="integration">2h 30m of 6h 40m taken</div>"#),
            "{html}"
        );
        // The chip's bar is rp's: the mosaic's frames, summed over its
        // panels, whose own frames the goals card holds.
        assert!(html.contains(">150/400<"), "{html}");
        assert!(
            html.contains("&quot;panel_good&quot;:[100,50,0,0]"),
            "{html}"
        );
    }

    #[test]
    fn a_mosaics_row_names_its_grid_and_counts_its_frames() {
        let row = parse_row(&json!({
            "slug": "m-82",
            "mosaic": { "train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15 },
            "goals": [
                { "filter": "Ha", "binning": "1x1", "exposure_duration": "5m", "desired_count": 12 }
            ]
        }));
        assert_eq!(row.panel_count(), 2);
        assert_eq!(row.panel_progress, Vec::<Vec<Option<(u32, u32)>>>::new());
        let html = row_markup(
            &Listed::of(&row),
            &ConfigJoin::default(),
            false,
            None,
            SystemTime::now(),
        )
        .into_string();
        assert!(
            html.contains(r#"<span class="grid-badge">1 × 2</span>"#),
            "{html}"
        );
        assert!(
            html.contains(r#"<div class="goal-line f-ha" title="24 × 5m Ha 1x1">"#),
            "{html}"
        );
        assert!(
            html.contains(r#"<span class="goal-frames">24 × 5m</span>"#),
            "{html}"
        );
    }

    #[test]
    fn a_single_targets_row_names_no_grid() {
        let row = parse_row(&json!({
            "slug": "m-82",
            "mosaic": null,
            "goals": [
                { "filter": "Ha", "binning": "1x1", "exposure_duration": "5m", "desired_count": 12 }
            ]
        }));
        assert_eq!(row.mosaic, None);
        let html = row_markup(
            &Listed::of(&row),
            &ConfigJoin::default(),
            false,
            None,
            SystemTime::now(),
        )
        .into_string();
        assert!(!html.contains("grid-badge"), "{html}");
        assert!(
            html.contains(r#"<div class="goal-line f-ha" title="12 × 5m Ha 1x1">"#),
            "{html}"
        );
    }

    #[test]
    fn a_goal_line_reads_its_frames_before_its_count_then_binning_and_camera() {
        let goal = goals::Goal::from_wire(&json!({
            "filter": "OIII", "binning": "2x2", "exposure_duration": "3m",
            "desired_count": 30, "readout_mode": "High Gain Mode 16BIT", "gain": 56
        }));
        let html = goal_line(&goal, Some((31, 30)), 1, &ConfigJoin::default(), None).into_string();
        assert_eq!(
            html,
            concat!(
                r#"<div class="goal-line f-oiii met" "#,
                r#"title="30 × 3m OIII 2x2 · High Gain Mode 16BIT · gain 56">"#,
                r#"<span class="swatch" aria-hidden="true"></span>"#,
                r#"<span class="goal-filter">OIII</span>"#,
                r#"<progress value="30" max="30" aria-label="OIII frames"></progress>"#,
                r#"<span class="goal-frames">31/30 × 3m 2x2</span>"#,
                r#"<span class="goal-camera">HGM g56</span></div>"#
            )
        );
    }

    #[test]
    fn filter_colours_match_names_without_case_punctuation_or_bandwidth() {
        for (filter, hue) in [
            ("L", Some("f-l")),
            ("Lum", Some("f-l")),
            ("Luminance", Some("f-l")),
            ("r", Some("f-r")),
            ("Green", Some("f-g")),
            ("B", Some("f-b")),
            ("Ha", Some("f-ha")),
            ("H-alpha", Some("f-ha")),
            ("H", Some("f-ha")),
            ("Ha 3nm", Some("f-ha")),
            ("OIII", Some("f-oiii")),
            ("O3", Some("f-oiii")),
            ("O III 6.5nm", Some("f-oiii")),
            ("S", Some("f-sii")),
            ("SII", Some("f-sii")),
            ("UV/IR cut", None),
            ("", None),
        ] {
            assert_eq!(filter_hue(filter), hue, "{filter:?}");
        }
    }

    /// A row of `goals` (filter, exposure, count) with rp's `good` frames
    /// for each.
    fn listed_row(active: bool, goals: &[(&str, &str, u32, u32)]) -> Row {
        let wire: Vec<Value> = goals
            .iter()
            .map(|(filter, exposure, count, _)| {
                json!({ "filter": filter, "binning": "1x1", "exposure_duration": exposure,
                        "desired_count": count })
            })
            .collect();
        let progress: Vec<Value> = goals
            .iter()
            .map(|(_, _, count, good)| json!({ "desired_count": count, "good": good, "total": good }))
            .collect();
        parse_row(&json!({ "slug": "t", "active": active, "goals": wire, "progress": progress }))
    }

    #[test]
    fn the_ring_rounds_down_and_fills_only_once_every_goal_has_its_frames() {
        let row = listed_row(true, &[("L", "1m", 3, 1)]);
        assert_eq!(Listed::of(&row).percent(), 33);
        let met = listed_row(true, &[("L", "2m", 3, 3)]);
        assert_eq!(
            (Listed::of(&met).percent(), Listed::of(&met).complete()),
            (100, true)
        );
        // L taken thrice over its count, OIII half: L counts to its 10,
        // so 15m of 20m, the ring three quarters full.
        let lopsided = listed_row(true, &[("L", "1m", 10, 30), ("OIII", "1m", 10, 5)]);
        let listed = Listed::of(&lopsided);
        assert_eq!((listed.percent(), listed.complete()), (75, false));
        // Some taken, under 1 % of the plan.
        let started = listed_row(true, &[("L", "1m", 1000, 3)]);
        assert_eq!(Listed::of(&started).percent(), 0);
        let html = ring(0, false).into_string();
        assert!(
            html.contains(">&lt;1%</text>") && !html.contains("ring-fill"),
            "{html}"
        );
    }

    #[test]
    fn a_row_reads_new_paused_complete_or_nothing() {
        let status = |row: &Row| Listed::of(row).status();
        assert_eq!(
            status(&listed_row(false, &[("L", "1m", 3, 0)])),
            Some(Status::New)
        );
        assert_eq!(
            status(&listed_row(false, &[("L", "1m", 3, 1)])),
            Some(Status::Paused)
        );
        assert_eq!(
            status(&listed_row(true, &[("L", "1m", 3, 3)])),
            Some(Status::Complete)
        );
        assert_eq!(status(&listed_row(true, &[("L", "1m", 3, 2)])), None);
        assert_eq!(status(&listed_row(true, &[])), None);
    }

    #[test]
    fn the_head_sums_the_active_targets_and_names_no_integration_they_do_not_plan() {
        let active = listed_row(true, &[("L", "2m", 3, 3)]);
        let pending = listed_row(false, &[("L", "1m", 100, 0)]);
        let (active, pending) = (Listed::of(&active), Listed::of(&pending));
        assert_eq!(
            head_stats(&[&pending], &[&active]),
            "1 active · 1 to review · 6m of 6m taken"
        );
        assert_eq!(head_stats(&[&pending], &[]), "0 active · 1 to review");
    }

    #[tokio::test]
    async fn a_field_error_opens_the_disclosure() {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_get_target()
            .returning(|_| Ok(stored_target()));
        let mut form = base_form();
        form[1].1 = "north".to_string();
        let html = run_save(targets, form).await;
        assert!(
            html.contains(r#"<details class="target-details" open>"#),
            "{html}"
        );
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
            Query(ReviewQuery::default()),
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
            Query(ActiveQuery {
                active: true,
                from: PressedOn::Inbox,
            }),
            HeaderMap::new(),
            String::new(),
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
            Query(DeleteQuery {
                from: PressedOn::Review,
            }),
            HeaderMap::new(),
            String::new(),
        )
        .await;
        assert!(body_of(response).await.contains("unknown target"));
    }

    #[tokio::test]
    async fn pause_pressed_on_the_review_page_draws_the_review_page_under_its_own_address() {
        let mut targets = MockTargetsClient::new();
        targets.expect_update_target().returning(|_, _| Ok(()));
        targets
            .expect_get_target()
            .returning(|_| Ok(stored_target()));
        let response = set_active(
            axum::extract::State(state_with_review_reads(targets)),
            Path("m-82".to_string()),
            Query(ActiveQuery {
                active: false,
                from: PressedOn::Review,
            }),
            HeaderMap::new(),
            String::new(),
        )
        .await;
        assert!(response.headers().get("HX-Push-Url").is_none());
        assert!(response.headers().get("HX-Retarget").is_none());
        let html = body_of(response).await;
        // The page's buttons alone, so what its form holds stays.
        assert!(
            html.starts_with(r#"<div class="actions" id="review-actions">"#),
            "{html}"
        );
        assert!(html.contains(r##"hx-target="#review-actions""##), "{html}");
        assert!(!html.contains("target-form"), "{html}");
    }

    #[tokio::test]
    async fn a_failure_pressed_on_the_review_page_answers_the_error_card_over_the_page() {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_update_target()
            .returning(|_, _| Err(TargetsError::Tool("unknown target".to_string())));
        let response = set_active(
            axum::extract::State(state_with_review_reads(targets)),
            Path("m-82".to_string()),
            Query(ActiveQuery {
                active: false,
                from: PressedOn::Review,
            }),
            HeaderMap::new(),
            String::new(),
        )
        .await;
        assert_eq!(response.headers()["HX-Retarget"], "#targets-page");
        assert_eq!(response.headers()["HX-Reswap"], "outerHTML");
        assert!(body_of(response).await.contains("unknown target"));

        let mut targets = MockTargetsClient::new();
        targets.expect_update_target().returning(|_, _| Ok(()));
        targets
            .expect_get_target()
            .returning(|_| Err(TargetsError::Unavailable("refused".to_string())));
        let response = set_active(
            axum::extract::State(state_with_review_reads(targets)),
            Path("m-82".to_string()),
            Query(ActiveQuery {
                active: true,
                from: PressedOn::Review,
            }),
            HeaderMap::new(),
            String::new(),
        )
        .await;
        assert_eq!(response.headers()["HX-Retarget"], "#targets-page");
        assert!(body_of(response).await.contains("targets-unavailable"));
    }

    #[tokio::test]
    async fn delete_pressed_on_the_review_page_goes_up_to_the_inbox() {
        let mut targets = MockTargetsClient::new();
        targets.expect_delete_target().returning(|_| Ok(()));
        let response = delete(
            axum::extract::State(state_with_review_reads(targets)),
            Path("m-82".to_string()),
            Query(DeleteQuery {
                from: PressedOn::Review,
            }),
            HeaderMap::new(),
            String::new(),
        )
        .await;
        assert_eq!(
            response.headers()["HX-Trigger"],
            r#"{"nav-up":{"target":"body","value":"/targets"}}"#
        );
        assert_eq!(response.headers()["HX-Reswap"], "none");
        assert_eq!(body_of(response).await, "");
    }

    #[tokio::test]
    async fn the_inboxs_buttons_answer_the_inbox_under_its_own_address() {
        let mut targets = MockTargetsClient::new();
        targets.expect_update_target().returning(|_, _| Ok(()));
        targets.expect_delete_target().returning(|_| Ok(()));
        let state = state_with_review_reads(targets);
        let response = set_active(
            axum::extract::State(state.clone()),
            Path("m-82".to_string()),
            Query(ActiveQuery {
                active: true,
                from: PressedOn::default(),
            }),
            HeaderMap::new(),
            String::new(),
        )
        .await;
        assert!(response.headers().get("HX-Push-Url").is_none());
        let response = delete(
            axum::extract::State(state),
            Path("m-82".to_string()),
            Query(DeleteQuery::default()),
            HeaderMap::new(),
            String::new(),
        )
        .await;
        assert!(response.headers().get("HX-Push-Url").is_none());
        assert!(response.headers().get("HX-Trigger").is_none());
    }

    #[tokio::test]
    async fn the_list_page_draws_the_controls_the_list_as_chosen_and_the_imaging_stream() {
        let mut targets = MockTargetsClient::new();
        targets.expect_list_targets().returning(|| {
            Ok(vec![
                json!({ "slug": "m-31", "display_name": "Andromeda", "active": true,
                        "ra_hours": 0.7, "dec_degrees": 41.0, "goals": [] }),
                json!({ "slug": "ngc-7000", "display_name": "North America", "active": false,
                        "ra_hours": 20.9, "dec_degrees": 44.3, "goals": [] }),
            ])
        });
        targets
            .expect_target_context()
            .returning(|| Ok(json!({ "filters": [], "trains": [] })));
        targets
            .expect_night()
            .returning(|| Err(TargetsError::Tool("the planner has no site".to_string())));
        let response = page(
            axum::extract::State(state_with_targets(targets)),
            Query(ListQuery::from_form("show=review&q=north")),
            HeaderMap::new(),
        )
        .await;
        let html = body_of(response).await;
        assert!(
            html.contains(r#"<div id="targets-view" hx-ext="sse" sse-connect="/targets/imaging">"#),
            "{html}"
        );
        assert!(
            html.contains(r#"<div id="imaging-now" sse-swap="imaging"></div>"#),
            "{html}"
        );
        // The redraw sits outside the list its answers swap.
        assert!(
            html.contains(
                r#"sse-swap="imaging"></div><div class="redraw" hidden hx-get="/targets""#
            ),
            "{html}"
        );
        assert!(html.contains(r#"value="review" checked"#), "{html}");
        assert!(
            html.contains(r#"data-nav-address="/targets?show=review&amp;q=north""#),
            "{html}"
        );
        // The night failing draws the list without it, saying why.
        assert!(
            html.contains("Tonight is unknown: the planner has no site"),
            "{html}"
        );
        assert!(html.contains("North America"), "{html}");
        // To review leaves the active section out.
        assert!(!html.contains("active-roster"), "{html}");
        assert!(!html.contains("Andromeda"), "{html}");
        assert!(
            html.contains(r##"hx-include="#targets-controls""##),
            "{html}"
        );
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
            Query(ListQuery::default()),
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
            Query(ReviewQuery::default()),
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
            Query(ReviewQuery::default()),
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
        let html =
            row_markup(&Listed::of(&row), &join, false, None, SystemTime::now()).into_string();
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

    #[test]
    fn a_mosaics_row_reads_each_panels_progress_in_panel_order() {
        let row = parse_row(&json!({
            "mosaic": { "train_id": "main", "columns": 2, "rows": 1, "overlap_percent": 15 },
            "panels": [
                { "number": 1, "slug": "m-82-p1",
                  "progress": [{ "desired_count": 100, "good": 130, "total": 131 }] },
                { "number": 2, "slug": "m-82-p2",
                  "progress": [{ "desired_count": 100, "good": 20, "total": 20 }] }
            ]
        }));
        assert_eq!(
            row.panel_progress,
            [vec![Some((130, 100))], vec![Some((20, 100))]]
        );
        // Panels rp reports as null, its field unknown: none.
        let unknown = parse_row(&json!({ "panels": null }));
        assert_eq!(
            unknown.panel_progress,
            Vec::<Vec<Option<(u32, u32)>>>::new()
        );
    }
}
