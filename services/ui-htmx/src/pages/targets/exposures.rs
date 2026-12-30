//! **Suggest exposures** in the framing view (`docs/services/ui-htmx.md`
//! § Suggest exposures): what goals `exposure-model` recommends for a total
//! time at a ratio across the train's filters, what they rest on, and the
//! goals written once the operator applies them.
//!
//! The provider's `recommend_exposures` is reached through rp's catalog
//! ([`crate::exposures_client`]); the goals are written with rp's
//! `set_goals`, as the goals editor writes them. Asking writes no goal, but
//! the provider keeps and publishes the target's highlights, so it is a
//! `POST`. The panel lies outside the framing view's form, in
//! `#framing-exposures`, since a form holds none.

use std::collections::HashSet;

use axum::extract::{Form, Path, State};
use axum::http::HeaderValue;
use axum::response::{IntoResponse, Response};
use maud::{html, Html};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use tracing::debug;

use super::framing::{unsaved_framing, READOUT_AGAIN};
use super::goals::{integration_span, Ask, Goal, Good};
use super::sky::{self, spinner, TrainFrame};
use super::{filter_hue, form_value, parse_row, Row};
use crate::exposures_client::ExposuresError;
use crate::targets_client::TargetsError;
use crate::AppState;

/// The hues a target is imaged in for its light rather than for one line,
/// and the parts each opens on.
const BROADBAND: [(&str, u32); 4] = [("f-l", 4), ("f-r", 1), ("f-g", 1), ("f-b", 1)];

// --- the button ---------------------------------------------------------------

/// Whether the framing view offers the suggestion: rp's catalog holds the
/// provider's tool. A catalog that cannot be read offers nothing.
pub(super) async fn offered(state: &AppState) -> bool {
    match state.rp().exposures.offered().await {
        Ok(offered) => offered,
        Err(err) => {
            debug!(error = %err, "rp's catalog cannot be read, so no suggestion is offered");
            false
        }
    }
}

/// **Suggest exposures** in the view's bar.
pub(super) fn button(slug: &str) -> Html {
    html! {
        button.framing-suggest type="button" hx-get={ "/targets/" (slug) "/frame/exposures" }
            hx-target="#framing-exposures" hx-swap="innerHTML" { "Suggest exposures" }
    }
}

/// The element the panel is drawn into, beside the view's form.
pub(super) const fn slot() -> Html {
    html! { div #framing-exposures.framing-exposures {} }
}

// --- the form -----------------------------------------------------------------

/// The parts the ratio opens on for a wheel's `filters`, blank for one left
/// out: L 4 and R, G and B 1 where the wheel has any of them; on a wheel
/// without, 1 for each narrowband filter; and 1 for every filter on a wheel
/// whose names say neither.
fn default_parts(filters: &[String]) -> Vec<Option<u32>> {
    let hues: Vec<Option<&str>> = filters.iter().map(|filter| filter_hue(filter)).collect();
    let broadband = |hue: Option<&str>| {
        BROADBAND
            .iter()
            .find(|(broad, _)| hue == Some(broad))
            .map(|(_, parts)| *parts)
    };
    if hues.iter().any(|hue| broadband(*hue).is_some()) {
        hues.into_iter().map(broadband).collect()
    } else if hues.iter().any(Option::is_some) {
        hues.into_iter().map(|hue| hue.map(|_| 1)).collect()
    } else {
        vec![Some(1); filters.len()]
    }
}

/// `n panels` for a mosaic, nothing for a single frame.
fn panels_text(panels: u16) -> Option<String> {
    (panels > 1).then(|| format!("{panels} panels"))
}

/// The panel round its `content`: what it is of, and **Close**.
fn panel_markup(slug: &str, row: &Row, train: Option<&str>, content: &Html) -> Html {
    let panels = panels_text(row.panel_count());
    let of = [Some(row.display_name.as_str()), train, panels.as_deref()];
    let of: Vec<&str> = of.into_iter().flatten().collect();
    html! {
        section.exposures aria-labelledby="exposures-title" {
            header.exposures-head {
                h2 #exposures-title { "Suggest exposures" }
                button.exposures-close.link type="button"
                    hx-get={ "/targets/" (slug) "/frame/exposures/none" }
                    hx-target="#framing-exposures" hx-swap="innerHTML" { "Close" }
            }
            p.exposures-of { (of.join(" · ")) }
            (content)
        }
    }
}

/// The form that asks: the total, the parts of each of the wheel's
/// `filters`, and **Suggest**, whose answer lands under it.
fn form_markup(slug: &str, train: &str, filters: &[String], panels: u16) -> Html {
    html! {
        form #exposures-form.exposures-form hx-post={ "/targets/" (slug) "/frame/exposures" }
            hx-include="#framing-form" hx-target="#exposures-answer" hx-swap="innerHTML"
            hx-disabled-elt="find button[type=submit]"
            hx-on--before-request=(ASKED) hx-on--send-error=(LOST) {
            input type="hidden" name="train_id" value=(train);
            div.field {
                label for="exposures-total" {
                    @if panels > 1 { "Total integration, each panel" } @else { "Total integration" }
                }
                input #exposures-total type="text" name="total" placeholder="9h"
                    autocomplete="off" autofocus;
                p.hint {
                    "Over all the filters: "
                    code { "9h" } " or " code { "7h 30m" }
                    @if panels > 1 { ". Each of the " (panels) " panels takes it." } @else { "." }
                }
            }
            fieldset.exposures-ratio {
                legend { "Ratio, in parts of the total" }
                @for (filter, parts) in filters.iter().zip(default_parts(filters)) {
                    label class=(hue_class("exposures-part", filter)) {
                        span.swatch aria-hidden="true" {}
                        span { (filter) }
                        input type="number" name={ "parts[" (filter) "]" } min="0" step="1"
                            inputmode="numeric" value=[parts];
                    }
                }
            }
            div.exposures-ask {
                button type="submit" { "Suggest" }
                span.exposures-wait role="status" {
                    (spinner())
                    "Working it out…"
                }
            }
            (lost_markup("The connection ended before the suggestion arrived. Press Suggest again."))
        }
        div #exposures-answer.exposures-answer {}
    }
}

/// `class` with the colour class of `filter`, if a colour names it.
fn hue_class(class: &str, filter: &str) -> String {
    filter_hue(filter).map_or_else(|| class.to_string(), |hue| format!("{class} {hue}"))
}

/// The names of the train's filter wheel, in position order; `None` when it
/// has none, or several.
fn wheel_filters(info: &Value) -> Option<Vec<String>> {
    let filters = info.get("filters")?.as_array()?;
    Some(
        filters
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
    )
}

/// `GET /targets/{slug}/frame/exposures` — the panel, from rp's reads
/// alone: no tool of the provider's is called until **Suggest**.
pub async fn exposures_panel(State(state): State<AppState>, Path(slug): Path<String>) -> Response {
    match panel(&state, &slug).await {
        Ok(markup) => markup.into_response(),
        Err(err) => {
            debug!(slug, error = %err, "the suggestion's panel cannot be drawn");
            let row = Row {
                display_name: slug.clone(),
                ..Row::default()
            };
            panel_markup(&slug, &row, None, &problem(&err.to_string())).into_response()
        }
    }
}

async fn panel(state: &AppState, slug: &str) -> Result<Html, TargetsError> {
    let targets = &state.rp().targets;
    let row = parse_row(&targets.get_target(slug).await?);
    let train = match sky::imaging_frame(state, &row).await? {
        TrainFrame::Drawn { train, .. } | TrainFrame::FieldUnknown { train, .. } => train,
        TrainFrame::NoTrain => {
            let content = problem("rp's configuration has no imaging train to suggest goals for.");
            return Ok(panel_markup(slug, &row, None, &content));
        }
    };
    let content = match wheel_filters(&targets.train_info(&train).await?) {
        Some(filters) if !filters.is_empty() => {
            form_markup(slug, &train, &filters, row.panel_count())
        }
        _ => problem(&format!(
            "Train {train} has no one filter wheel with filters, and a suggestion divides the \
             total among a wheel's filters."
        )),
    };
    debug!(slug, train, "drew the suggestion's panel");
    Ok(panel_markup(slug, &row, Some(&train), &content))
}

/// `GET /targets/{slug}/frame/exposures/none` — what **Close** swaps in.
pub async fn exposures_closed() -> Response {
    Html::default().into_response()
}

// --- asking -------------------------------------------------------------------

/// `recommend_exposures`' arguments from the panel's form, or what the
/// operator has yet to give.
fn request(slug: &str, pairs: &[(String, String)]) -> Result<Map<String, Value>, String> {
    let total = form_value(pairs, "total").unwrap_or_default().trim();
    if total.is_empty() {
        return Err("Give the total integration, such as 9h.".to_string());
    }
    let mut ratio = Vec::new();
    for (name, parts) in pairs {
        let Some(filter) = name
            .strip_prefix("parts[")
            .and_then(|name| name.strip_suffix(']'))
        else {
            continue;
        };
        let parts = parts.trim();
        if parts.is_empty() {
            continue;
        }
        let parts: u32 = parts
            .parse()
            .map_err(|_| format!("The parts of {filter}, {parts:?}, are not a whole number."))?;
        if parts > 0 {
            ratio.push(json!({ "filter": filter, "parts": parts }));
        }
    }
    if ratio.is_empty() {
        return Err("Give at least one filter a part of the total.".to_string());
    }
    let mut args = Map::new();
    let train = form_value(pairs, "train_id").unwrap_or_default();
    args.insert("train_id".to_string(), json!(train));
    args.insert("target".to_string(), json!(slug));
    args.insert("total".to_string(), json!(total));
    args.insert("ratio".to_string(), Value::Array(ratio));
    Ok(args)
}

/// `recommend_exposures`' answer (exposure-model.md § `recommend_exposures`),
/// as far as the panel shows it.
#[derive(Debug, Clone, Deserialize)]
struct Suggestion {
    total: String,
    swamp_target: f64,
    recommendations: Vec<Recommendation>,
    published: bool,
    warnings: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct Recommendation {
    filter: String,
    share: String,
    /// As `set_goals` takes them, sent back field for field.
    goals: Vec<Value>,
    sky: Option<Sky>,
    swamp_factor: Option<f64>,
    read_noise_adds: Option<f64>,
    highlight: Option<Highlight>,
    stars: Option<Stars>,
    overhead: Option<Overhead>,
    reasons: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct Sky {
    e_per_s: f64,
    #[serde(flatten)]
    basis: SkyBasis,
    measured_in: Option<String>,
    airmass: f64,
    moonlight_nl: f64,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(tag = "basis", rename_all = "snake_case")]
enum SkyBasis {
    Target { frames: u32 },
    Typical { targets: u32 },
}

#[derive(Debug, Clone, Deserialize)]
struct Highlight {
    #[serde(flatten)]
    basis: HighlightBasis,
    measured_in: Option<String>,
    well_fill: f64,
    clips_after: String,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(tag = "basis", rename_all = "snake_case")]
enum HighlightBasis {
    Measured { frames: u32, at_least: bool },
    Catalogue,
}

#[derive(Debug, Clone, Deserialize)]
struct Stars {
    clipped_per_frame: u32,
    #[serde(flatten)]
    basis: StarsBasis,
    clips_brighter_than_v: Option<f64>,
    brightest: Option<Star>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(tag = "basis", rename_all = "snake_case")]
enum StarsBasis {
    Measured { frames: u32 },
    Catalogue,
}

#[derive(Debug, Clone, Deserialize)]
struct Star {
    name: String,
    v: f64,
}

#[derive(Debug, Clone, Copy, Deserialize)]
struct Overhead {
    share_of_hour: f64,
    frames_per_hour: f64,
}

/// `POST /targets/{slug}/frame/exposures` — **Suggest**: what the provider
/// recommends for the form's total and ratio, beside the goals the target
/// has, or what is missing. Writes no goal.
pub async fn suggest_exposures(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let args = match request(&slug, &pairs) {
        Ok(args) => args,
        Err(message) => return problem(&message).into_response(),
    };
    let answer = match state.rp().exposures.recommend(args).await {
        Ok(answer) => answer,
        Err(err) => {
            debug!(slug, error = %err, "no exposures suggested");
            return no_suggestion(&err).into_response();
        }
    };
    let suggestion = match serde_json::from_value::<Suggestion>(answer) {
        Ok(suggestion) => suggestion,
        Err(err) => {
            debug!(slug, error = %err, "a suggestion the BFF cannot read");
            return no_suggestion(&ExposuresError::Malformed(err.to_string())).into_response();
        }
    };
    // Read after the provider's answer, which takes as long as reading the
    // target's frames does: the goals shown are the ones applying checks.
    let target = match state.rp().targets.get_target(&slug).await {
        Ok(target) => target,
        Err(err) => return problem(&err.to_string()).into_response(),
    };
    debug!(slug, "suggested exposures");
    let unsaved = unsaved_framing(&state, &slug, &pairs).await;
    suggestion_markup(&slug, &suggestion, &target, unsaved).into_response()
}

/// A banner that says `message`, with nothing to apply.
fn problem(message: &str) -> Html {
    html! {
        div class="banner error" role="alert" { span.dot {} span { (message) } }
    }
}

/// A form's `htmx:beforeRequest` handler: its request goes out, so none of
/// its requests is lost.
const ASKED: &str = "this.classList.remove('lost')";

/// A form's `htmx:sendError` handler: the connection ended with no answer
/// to draw, so its [`lost_markup`] shows.
const LOST: &str = "this.classList.add('lost')";

/// A form's banner for a request the connection lost, which the stylesheet
/// shows while the form is `lost`.
fn lost_markup(message: &str) -> Html {
    html! {
        div class="banner error exposures-lost" role="alert" {
            span.dot {} span { (message) }
        }
    }
}

/// Why there is no suggestion, in the operator's terms: the provider's
/// message, and what brings the thing it is missing.
fn no_suggestion(err: &ExposuresError) -> Html {
    let hint = match err {
        ExposuresError::Unavailable(detail) => {
            return problem(&format!(
                "exposure-model cannot be asked: it is not registered in rp's plugins or not \
                 running, or rp cannot be reached: {detail}"
            ));
        }
        ExposuresError::Malformed(detail) => {
            return problem(&format!("exposure-model's answer cannot be read: {detail}"));
        }
        ExposuresError::Tool(message) if message.contains("run characterize_mode first") => Some(
            "characterize_mode measures the camera's modes by day, behind the closed cover and \
             with the flat panel, once for each readout mode and gain to choose from.",
        ),
        ExposuresError::Tool(message) if message.contains("dark_exposures") => Some(
            "The sub lengths are chosen from the ones the camera's dark_exposures list on rp's \
             setup page.",
        ),
        ExposuresError::Tool(_) => None,
    };
    hint.map_or_else(
        || problem(&err.to_string()),
        |hint| problem(&format!("{err}. {hint}")),
    )
}

// --- the suggestion -------------------------------------------------------------

/// `value` to one decimal, a whole number without it.
fn figure(value: f64) -> String {
    let text = format!("{value:.1}");
    text.strip_suffix(".0").unwrap_or(&text).to_string()
}

/// A rate of electrons to two significant figures or two decimals.
fn rate(value: f64) -> String {
    if value < 0.1 {
        format!("{value:.3}")
    } else {
        format!("{value:.2}")
    }
}

fn percent(fraction: f64) -> String {
    format!("{} %", figure(fraction * 100.0))
}

fn count_of(count: u32, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// The share as hours and minutes, or as the provider wrote it.
fn share_text(share: &str) -> String {
    humantime::parse_duration(share).map_or_else(|_| share.to_string(), integration_span)
}

/// The mark beside a figure that is not measured on this target in this
/// mode.
fn estimate(estimated: bool) -> Html {
    html! { @if estimated { " " span.estimate { "estimate" } } }
}

/// A card's line: what it is about, and `text`, marked when `estimated`.
fn line(class: &str, label: &str, text: &str, estimated: bool) -> Html {
    html! {
        div.suggestion-line {
            dt { (label) }
            dd class=(class) { (text) (estimate(estimated)) }
        }
    }
}

fn sky_line(sky: &Sky) -> Html {
    let basis = match sky.basis {
        SkyBasis::Target { frames } => {
            format!("from {} of the target", count_of(frames, "frame", "frames"))
        }
        SkyBasis::Typical { targets } => format!(
            "a typical dark level, over {}",
            count_of(targets, "target", "targets")
        ),
    };
    let moonlight = if sky.moonlight_nl > 0.0 {
        format!(", moonlight {} nL", figure(sky.moonlight_nl))
    } else {
        String::new()
    };
    let text = format!(
        "{} e⁻ a second in a pixel · {basis}{} · airmass {}{moonlight}",
        rate(sky.e_per_s),
        measured_in(sky.measured_in.as_deref()),
        figure(sky.airmass),
    );
    let estimated = matches!(sky.basis, SkyBasis::Typical { .. }) || sky.measured_in.is_some();
    line("suggestion-sky", "Sky", &text, estimated)
}

/// The other camera mode a figure was measured in, if it was.
fn measured_in(mode: Option<&str>) -> String {
    mode.map_or_default(|mode| format!(", measured in {mode}"))
}

fn read_noise_line(rec: &Recommendation, asked: f64) -> Option<Html> {
    let adds = rec
        .read_noise_adds
        .map_or_default(|adds| format!(" · adds {} to a frame's noise", percent(adds)));
    let text = format!(
        "swamp factor {}, {} asked{adds}",
        figure(rec.swamp_factor?),
        figure(asked)
    );
    Some(line("suggestion-read-noise", "Read noise", &text, false))
}

/// The target's margin to clipping; without a highlight, that nothing is
/// known of it. A brightness its frames measured holds in every camera
/// mode, so only the catalogue's is an estimate.
fn target_line(highlight: Option<&Highlight>) -> Html {
    let Some(highlight) = highlight else {
        let text = "its brightness is not known, so it limits no sub";
        return line("suggestion-target", "Target", text, false);
    };
    let (basis, at_least, estimated) = match highlight.basis {
        HighlightBasis::Measured { frames, at_least } => (
            format!("from {} of it", count_of(frames, "frame", "frames")),
            at_least,
            false,
        ),
        HighlightBasis::Catalogue => ("from the catalogue".to_string(), false, true),
    };
    let mode = highlight.measured_in.as_deref();
    let clips = highlight.well_fill > 1.0;
    let least = if at_least { "at least " } else { "" };
    let mut fill = format!(
        "{least}{} of the well in a sub",
        percent(highlight.well_fill)
    );
    if clips {
        fill = format!("clips: {fill}");
    } else {
        fill = format!("fills {fill}");
    }
    let after = if highlight.clips_after == "never" {
        "never clips".to_string()
    } else {
        format!("clips after {}", highlight.clips_after)
    };
    let class = if clips {
        "suggestion-target clips"
    } else {
        "suggestion-target"
    };
    line(
        class,
        "Target",
        &format!("{fill} · {after} · {basis}{}", measured_in(mode)),
        estimated,
    )
}

fn stars_line(stars: Option<&Stars>) -> Html {
    let Some(stars) = stars else {
        return line(
            "suggestion-stars",
            "Stars",
            "how many clip is not known",
            false,
        );
    };
    let clipped = if stars.clipped_per_frame == 0 {
        "none clips in a sub".to_string()
    } else {
        format!(
            "{} in a sub",
            count_of(stars.clipped_per_frame, "clips", "clip")
        )
    };
    let limit = stars
        .clips_brighter_than_v
        .map(|v| format!("those brighter than V {}", figure(v)));
    let brightest = stars
        .brightest
        .as_ref()
        .map(|star| format!("the brightest {}, V {}", star.name, figure(star.v)));
    let (basis, estimated) = match stars.basis {
        StarsBasis::Measured { frames } => (
            format!("counted on {}", count_of(frames, "frame", "frames")),
            false,
        ),
        StarsBasis::Catalogue => ("from the catalogue".to_string(), true),
    };
    let parts: Vec<String> = [Some(clipped), limit, brightest, Some(basis)]
        .into_iter()
        .flatten()
        .collect();
    line("suggestion-stars", "Stars", &parts.join(" · "), estimated)
}

/// One filter's card.
fn recommendation_markup(rec: &Recommendation, swamp_target: f64) -> Html {
    html! {
        article class=(hue_class("suggestion", &rec.filter)) data-filter=(rec.filter) {
            h3 { span.swatch aria-hidden="true" {} (rec.filter) " · " (share_text(&rec.share)) }
            @if rec.goals.is_empty() {
                p.suggestion-unset {
                    "No goal: its camera mode and sub are yours to set in the goals editor."
                }
            } @else {
                ul.suggestion-goals {
                    @for goal in rec.goals.iter().map(Goal::from_wire) {
                        li {
                            @if matches!(goal.ask, Ask::Frames { .. }) { "Star cores: " }
                            span.suggestion-goal { (goal.summary(1)) }
                        }
                    }
                }
                dl {
                    @if let Some(sky) = &rec.sky { (sky_line(sky)) }
                    @if let Some(line) = read_noise_line(rec, swamp_target) { (line) }
                    (target_line(rec.highlight.as_ref()))
                    (stars_line(rec.stars.as_ref()))
                    @if let Some(overhead) = rec.overhead {
                        (line(
                            "suggestion-overhead",
                            "Overhead",
                            &format!(
                                "{} of the time · {} frames an hour",
                                percent(overhead.share_of_hour),
                                figure(overhead.frames_per_hour)
                            ),
                            false,
                        ))
                    }
                }
            }
            @if !rec.reasons.is_empty() {
                ul.suggestion-reasons aria-label="Why" {
                    @for reason in &rec.reasons { li { (reason) } }
                }
            }
        }
    }
}

// --- the goals the target has -----------------------------------------------------

/// Where a goal's frames count once the suggested goals stand in its
/// place.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Follow {
    /// Toward none of them.
    Nowhere,
    /// Toward one, those taken at its settings or its exposure.
    InPart,
    /// Toward one, all of them.
    Whole,
}

/// How much of `held`'s frames `suggested` counts: a camera setting that
/// only the suggested goal names counts some of them, one the two name
/// differently none (rp.md § Goal camera settings); a time goal counts
/// frames of every exposure and a fixed goal those of its own (rp.md § Goal
/// forms).
fn followed(held: &Goal, suggested: &Goal) -> Follow {
    if held.filter != suggested.filter || held.binning != suggested.binning {
        return Follow::Nowhere;
    }
    let setting = |held: &str, suggested: &str| {
        if suggested.is_empty() || held == suggested {
            Follow::Whole
        } else if held.is_empty() {
            Follow::InPart
        } else {
            Follow::Nowhere
        }
    };
    let exposure = match (&held.ask, &suggested.ask) {
        (_, Ask::Integration { .. }) => Follow::Whole,
        (Ask::Integration { .. }, Ask::Frames { .. }) => Follow::InPart,
        (Ask::Frames { exposure: held, .. }, Ask::Frames { exposure, .. }) => {
            if humantime::parse_duration(held).ok() == humantime::parse_duration(exposure).ok() {
                Follow::Whole
            } else {
                Follow::Nowhere
            }
        }
    };
    [
        setting(&held.readout_mode, &suggested.readout_mode),
        setting(&held.gain, &suggested.gain),
        setting(&held.offset, &suggested.offset),
        exposure,
    ]
    .into_iter()
    .min()
    .unwrap_or(Follow::Nowhere)
}

/// What a goal has taken, in words; `None` for one with nothing.
fn taken(good: Good) -> Option<String> {
    match good {
        Good::Frames(0) => None,
        Good::Frames(count) => Some(format!("{} taken", count_of(count, "frame", "frames"))),
        Good::Integration(span) if span.is_zero() => None,
        Good::Integration(span) => Some(format!("{} taken", integration_span(span))),
    }
}

/// One of the target's goals beside the suggestion: its **Keep** box,
/// ticked when no suggested goal stands in its place, and what becomes of
/// it and its frames as the box stands. The stylesheet shows the words of
/// the box's state, so they follow it with no request.
fn held_markup(index: usize, goal: &Goal, good: Option<Good>, suggested: &[Goal]) -> Html {
    let replaced = suggested.iter().any(|s| s.filter == goal.filter);
    let frames = good.and_then(taken);
    let follow = suggested
        .iter()
        .map(|suggested| followed(goal, suggested))
        .max()
        .unwrap_or(Follow::Nowhere);
    html! {
        li.held-goal {
            label {
                input type="checkbox" name="keep" value=(index) checked[!replaced];
                span.held-goal-keep { "Keep" }
                span.held-goal-words { (goal.summary(1)) }
                span.held-goal-fate {
                    span.when-kept { "stays" }
                    span.when-dropped { "goes" }
                }
            }
            @if let Some(frames) = frames {
                p.held-goal-taken {
                    span.held-goal-frames { (frames) }
                    span.held-goal-dropped.when-dropped {
                        @match follow {
                            Follow::Whole => "counting toward the suggested goal",
                            Follow::InPart => "counting where taken at the suggested settings",
                            Follow::Nowhere => "counting toward no suggested goal",
                        }
                    }
                }
            }
        }
    }
}

/// The whole answer: the cards, the target's goals and **Apply these
/// goals**; nothing to apply when no filter has a goal.
fn suggestion_markup(
    slug: &str,
    suggestion: &Suggestion,
    target: &Value,
    unsaved_framing: bool,
) -> Html {
    let row = parse_row(target);
    let wire: Vec<&Value> = suggestion
        .recommendations
        .iter()
        .flat_map(|rec| &rec.goals)
        .collect();
    let suggested: Vec<Goal> = wire.iter().map(|goal| Goal::from_wire(goal)).collect();
    let without = suggestion
        .recommendations
        .iter()
        .filter(|rec| rec.goals.is_empty())
        .map(|rec| &rec.filter);
    let progress = |index: usize| row.progress.get(index).copied().flatten();
    html! {
        p.exposures-for {
            (share_text(&suggestion.total))
            @if row.panel_count() > 1 { " on each of the " (row.panel_count()) " panels" }
            ". Nothing is saved until you apply it."
        }
        @if unsaved_framing {
            p.exposures-note {
                "The frame is moved or changed and not applied: this is for the saved framing."
            }
        }
        @if !suggestion.published {
            p.exposures-note {
                "rp has not been given what this says of the target's brightness and stars, so \
                 its planner does not choose subs by it yet."
            }
        }
        @for warning in &suggestion.warnings { p.exposures-note { (warning) } }
        @for rec in &suggestion.recommendations {
            (recommendation_markup(rec, suggestion.swamp_target))
        }
        @if !wire.is_empty() {
            form #exposures-apply.exposures-apply-form
                hx-post={ "/targets/" (slug) "/frame/exposures/goals" }
                hx-target="#exposures-banner" hx-swap="innerHTML"
                hx-disabled-elt="find button[type=submit]"
                hx-on--before-request=(ASKED) hx-on--send-error=(LOST) {
                input type="hidden" name="suggested" value=(json!(wire));
                input type="hidden" name="held" value=(held_goals(target));
                @for filter in without { input type="hidden" name="without" value=(filter); }
                @if !row.goals.is_empty() {
                    h3 { "The target's goals" }
                    ul.held-goals {
                        @for (index, goal) in row.goals.iter().enumerate() {
                            (held_markup(index, goal, progress(index), &suggested))
                        }
                    }
                }
                div #exposures-banner {}
                (lost_markup(
                    "The connection ended before the answer arrived: the goals may be saved or \
                     not. The review page shows the ones the target has."
                ))
                button.exposures-apply type="submit" { "Apply these goals" }
            }
        }
    }
}

// --- applying -------------------------------------------------------------------

/// The goals `target` holds, as rp's wire has them.
fn held_goals(target: &Value) -> Value {
    target.get("goals").cloned().unwrap_or_else(|| json!([]))
}

fn filter_of(goal: &Value) -> &str {
    goal.get("filter")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// The goals to write: `held`'s kept ones, at the indices `keep` names,
/// and `suggested`, a filter's in the place of its first goal, before those
/// of its goals that are kept, and a filter `held` has none in after them.
/// Goals of one filter lie together, so the planner changes filters seldom.
fn merged(held: &[Value], suggested: &[Value], keep: &HashSet<usize>) -> Vec<Value> {
    let mut merged = Vec::new();
    let mut placed: HashSet<&str> = HashSet::new();
    let order = held.iter().chain(suggested).map(filter_of);
    for filter in order {
        if !placed.insert(filter) {
            continue;
        }
        merged.extend(
            suggested
                .iter()
                .filter(|goal| filter_of(goal) == filter)
                .cloned(),
        );
        merged.extend(
            held.iter()
                .enumerate()
                .filter(|(index, goal)| keep.contains(index) && filter_of(goal) == filter)
                .map(|(_, goal)| goal.clone()),
        );
    }
    merged
}

/// `POST /targets/{slug}/frame/exposures/goals` — **Apply these goals**:
/// `set_goals` with the suggested goals and the ones kept, once rp still
/// holds the goals the suggestion was shown beside.
pub async fn apply_exposures(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let goals_field = |name: &str| {
        form_value(&pairs, name).and_then(|goals| serde_json::from_str::<Vec<Value>>(goals).ok())
    };
    let (Some(suggested), Some(held)) = (goals_field("suggested"), goals_field("held")) else {
        return problem("The suggestion cannot be read: ask for it again.").into_response();
    };
    let keep: HashSet<usize> = pairs
        .iter()
        .filter(|(name, _)| name == "keep")
        .filter_map(|(_, index)| index.parse().ok())
        .collect();
    let targets = &state.rp().targets;
    let target = match targets.get_target(&slug).await {
        Ok(target) => target,
        Err(err) => return problem(&err.to_string()).into_response(),
    };
    if held_goals(&target) != Value::Array(held.clone()) {
        debug!(slug, "the target's goals changed since the suggestion");
        return problem(
            "Nothing is written: the target's goals have changed since this was suggested. Press \
             Suggest again to see them beside it.",
        )
        .into_response();
    }
    let goals = merged(&held, &suggested, &keep);
    match targets.set_goals(&slug, goals.clone()).await {
        Ok(()) => {
            debug!(slug, goals = goals.len(), "applied the suggested goals");
            saved(&slug, &goals, &pairs)
        }
        Err(TargetsError::Tool(message)) => {
            debug!(slug, message, "rp refused the suggested goals");
            problem(&format!("rp refused the goals: {message}")).into_response()
        }
        Err(err) => problem(&err.to_string()).into_response(),
    }
}

/// What the target now has, in the answer's place, the filters of the
/// ratio that still have no goal, and the way to the goals editor; the
/// view's readout, whose planned integration is the goals', is asked for
/// again.
fn saved(slug: &str, goals: &[Value], pairs: &[(String, String)]) -> Response {
    let without: Vec<&str> = pairs
        .iter()
        .filter(|(name, filter)| {
            name == "without" && !goals.iter().any(|goal| filter_of(goal) == filter)
        })
        .map(|(_, filter)| filter.as_str())
        .collect();
    let markup = html! {
        div class="banner ok" role="status" { span.dot {} span { "Goals saved." } }
        ul.saved-goals {
            @for goal in goals { li { (Goal::from_wire(goal).summary(1)) } }
        }
        @if !without.is_empty() {
            p.exposures-note { "Still without a goal: " (without.join(", ")) "." }
        }
        p { a href={ "/targets/" (slug) } data-up { "Open the goals editor" } }
    };
    let mut response = markup.into_response();
    let headers = response.headers_mut();
    headers.insert("HX-Retarget", HeaderValue::from_static("#exposures-answer"));
    headers.insert(
        "HX-Trigger-After-Swap",
        HeaderValue::from_static(READOUT_AGAIN),
    );
    response
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::super::framing::framing_view_fragment;
    use super::*;
    use crate::exposures_client::MockExposuresClient;
    use crate::targets_client::MockTargetsClient;

    fn names(filters: &[&str]) -> Vec<String> {
        filters.iter().map(|f| (*f).to_string()).collect()
    }

    fn pairs(fields: &[(&str, &str)]) -> Vec<(String, String)> {
        fields
            .iter()
            .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
            .collect()
    }

    fn target(goals: &Value) -> Value {
        json!({
            "slug": "m-31", "display_name": "M 31", "active": false,
            "coord": { "ra_hours": 0.7, "dec_degrees": 41.25 },
            "goals": goals, "progress": []
        })
    }

    fn time_goal(filter: &str) -> Value {
        json!({ "filter": filter, "binning": "1x1", "integration": "4h", "fallback_sub": "30s",
                "readout_mode": "HGM", "gain": 56, "offset": 30 })
    }

    fn fixed_goal(filter: &str) -> Value {
        json!({ "filter": filter, "binning": "1x1", "exposure_duration": "5m",
                "desired_count": 40 })
    }

    /// A recommendation for L whose fields are `changes`' where it names
    /// them.
    fn recommendation(changes: &Value) -> Value {
        let mut rec = json!({
            "filter": "L", "share": "4h", "goals": [time_goal("L")],
            "sky": { "e_per_s": 0.657, "basis": "target", "frames": 38, "measured_in": null,
                     "airmass": 1.3, "moonlight_nl": 0.0 },
            "swamp_factor": 11.68, "read_noise_adds": 0.042,
            "highlight": { "peak_e_per_s": 129.0, "basis": "measured", "frames": 1,
                           "at_least": false, "measured_in": null, "well_fill": 0.18,
                           "clips_after": "2m 48s" },
            "stars": { "clipped_per_frame": 20, "basis": "measured", "frames": 12,
                       "clips_brighter_than_v": null, "brightest": null },
            "overhead": { "share_of_hour": 0.15, "frames_per_hour": 102.2 },
            "reasons": ["the lowest read noise"]
        });
        for (key, value) in changes.as_object().unwrap() {
            rec[key] = value.clone();
        }
        rec
    }

    fn answer(recommendations: &[Value]) -> Value {
        json!({
            "target": "m-31", "train_id": "main", "camera_id": "main-cam", "unique_id": "x",
            "total": "4h", "swamp_target": 10.0, "recommendations": recommendations,
            "published": true, "warnings": []
        })
    }

    fn markup(answer: Value, target: &Value) -> String {
        let suggestion: Suggestion = serde_json::from_value(answer).unwrap();
        suggestion_markup("m-31", &suggestion, target, false).into_string()
    }

    /// L's card with `changes`.
    fn card(changes: &Value) -> String {
        markup(answer(&[recommendation(changes)]), &target(&json!([])))
    }

    fn state(targets: MockTargetsClient, exposures: MockExposuresClient) -> AppState {
        AppState::with_rp_api(Arc::new(crate::rp_client::MockRpApi::new()))
            .with_targets_client(Arc::new(targets))
            .with_exposures_client(Arc::new(exposures))
    }

    async fn body_of(response: Response) -> String {
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    // --- the form ---

    #[test]
    fn a_wheel_with_broadband_filters_opens_on_them_alone() {
        assert_eq!(
            default_parts(&names(&["Lum", "Red", "G", "B", "Ha", "Dark"])),
            [Some(4), Some(1), Some(1), Some(1), None, None]
        );
    }

    #[test]
    fn a_narrowband_wheel_opens_on_a_part_each() {
        assert_eq!(
            default_parts(&names(&["Ha 3nm", "OIII", "Dark"])),
            [Some(1), Some(1), None]
        );
    }

    #[test]
    fn a_wheel_no_colour_names_opens_on_a_part_for_every_filter() {
        assert_eq!(
            default_parts(&names(&["Slot 1", "Slot 2"])),
            [Some(1), Some(1)]
        );
    }

    #[test]
    fn the_request_names_the_filters_given_a_part_in_the_forms_order() {
        let args = request(
            "m-31",
            &pairs(&[
                ("train_id", "main"),
                ("total", " 7h "),
                ("parts[L]", "4"),
                ("parts[R]", ""),
                ("parts[G]", "0"),
                ("parts[Ha]", " 3 "),
            ]),
        )
        .unwrap();
        assert_eq!(
            Value::Object(args),
            json!({
                "train_id": "main", "target": "m-31", "total": "7h",
                "ratio": [{ "filter": "L", "parts": 4 }, { "filter": "Ha", "parts": 3 }]
            })
        );
    }

    #[test]
    fn a_request_without_a_total_is_not_sent() {
        let message = request("m-31", &pairs(&[("total", " "), ("parts[L]", "1")])).unwrap_err();
        assert_eq!(message, "Give the total integration, such as 9h.");
    }

    #[test]
    fn parts_that_are_no_whole_number_are_not_sent() {
        let message = request("m-31", &pairs(&[("total", "7h"), ("parts[L]", "1.5")])).unwrap_err();
        assert_eq!(message, r#"The parts of L, "1.5", are not a whole number."#);
    }

    // --- the cards ---

    #[test]
    fn a_measured_sky_carries_no_estimate_mark() {
        let html = card(&json!({}));
        assert!(
            html.contains(
                r#"<dd class="suggestion-sky">0.66 e⁻ a second in a pixel · from 38 frames of the target · airmass 1.3</dd>"#
            ),
            "{html}"
        );
        assert!(!html.contains(r#"class="estimate""#), "{html}");
    }

    #[test]
    fn a_sky_measured_in_another_mode_is_an_estimate() {
        let html = card(&json!({
            "sky": { "e_per_s": 0.021, "basis": "target", "frames": 1, "measured_in": "1x1, gain 0",
                     "airmass": 1.0, "moonlight_nl": 12.0 }
        }));
        assert!(
            html.contains(
                r#"0.021 e⁻ a second in a pixel · from 1 frame of the target, measured in 1x1, gain 0 · airmass 1, moonlight 12 nL <span class="estimate">estimate</span>"#
            ),
            "{html}"
        );
    }

    #[test]
    fn the_read_noise_reads_against_the_factor_asked() {
        let html = card(&json!({}));
        assert!(
            html.contains("swamp factor 11.7, 10 asked · adds 4.2 % to a frame's noise"),
            "{html}"
        );
    }

    #[test]
    fn a_target_within_the_well_reads_its_margin() {
        let html = card(&json!({}));
        assert!(
            html.contains(
                r#"<dd class="suggestion-target">fills 18 % of the well in a sub · clips after 2m 48s · from 1 frame of it</dd>"#
            ),
            "{html}"
        );
    }

    #[test]
    fn a_target_past_the_well_is_a_warning() {
        let html = card(&json!({
            "highlight": { "peak_e_per_s": 900.0, "basis": "measured", "frames": 3,
                           "at_least": true, "measured_in": "1x1, gain 0", "well_fill": 1.4,
                           "clips_after": "21s" }
        }));
        assert!(
            html.contains(
                r#"<dd class="suggestion-target clips">clips: at least 140 % of the well in a sub · clips after 21s · from 3 frames of it, measured in 1x1, gain 0</dd>"#
            ),
            "{html}"
        );
    }

    #[test]
    fn a_target_judged_by_the_catalogue_is_an_estimate() {
        let html = card(&json!({
            "highlight": { "peak_e_per_s": 0.0, "basis": "catalogue", "measured_in": null,
                           "well_fill": 0.0, "clips_after": "never" }
        }));
        assert!(
            html.contains(
                r#"fills 0 % of the well in a sub · never clips · from the catalogue <span class="estimate">"#
            ),
            "{html}"
        );
    }

    #[test]
    fn what_nothing_says_reads_as_not_known() {
        let html = card(&json!({ "highlight": null, "stars": null }));
        assert!(
            html.contains("its brightness is not known, so it limits no sub"),
            "{html}"
        );
        assert!(html.contains("how many clip is not known"), "{html}");
    }

    #[test]
    fn stars_counted_on_the_targets_frames_are_measured() {
        let html = card(&json!({}));
        assert!(
            html.contains(
                r#"<dd class="suggestion-stars">20 clip in a sub · counted on 12 frames</dd>"#
            ),
            "{html}"
        );
    }

    #[test]
    fn stars_of_the_catalogue_name_the_brightest_and_are_an_estimate() {
        let html = card(&json!({
            "stars": { "clipped_per_frame": 1, "basis": "catalogue", "clips_brighter_than_v": 11.1,
                       "brightest": { "name": "HD 4727", "v": 4.51 } }
        }));
        assert!(
            html.contains(
                r#"1 clips in a sub · those brighter than V 11.1 · the brightest HD 4727, V 4.5 · from the catalogue <span class="estimate">"#
            ),
            "{html}"
        );
    }

    #[test]
    fn a_sub_that_clips_no_star_says_so() {
        let html = card(&json!({
            "stars": { "clipped_per_frame": 0, "basis": "measured", "frames": 1,
                       "clips_brighter_than_v": null, "brightest": null }
        }));
        assert!(
            html.contains("none clips in a sub · counted on 1 frame<"),
            "{html}"
        );
    }

    #[test]
    fn the_overhead_reads_as_a_share_and_a_rate() {
        let html = card(&json!({}));
        assert!(
            html.contains("15 % of the time · 102.2 frames an hour"),
            "{html}"
        );
    }

    #[test]
    fn warnings_and_a_failed_publication_are_said() {
        let mut answer = answer(&[recommendation(&json!({}))]);
        answer["published"] = json!(false);
        answer["warnings"] = json!(["rp could not be reached"]);
        let html = markup(answer, &target(&json!([])));
        assert!(html.contains("rp has not been given"), "{html}");
        assert!(html.contains("rp could not be reached"), "{html}");
    }

    #[test]
    fn with_no_goal_in_any_filter_there_is_nothing_to_apply() {
        let html = card(&json!({
            "goals": [], "sky": null, "swamp_factor": null, "read_noise_adds": null,
            "highlight": null, "stars": null, "overhead": null
        }));
        assert!(html.contains("yours to set in the goals editor"), "{html}");
        assert!(!html.contains("Apply these goals"), "{html}");
        assert!(!html.contains("<dl>"), "{html}");
    }

    // --- the goals the target has ---

    fn follow(changes: &Value, suggested: &Value) -> Follow {
        let mut held = time_goal("L");
        for (key, value) in changes.as_object().unwrap() {
            if value.is_null() {
                held.as_object_mut().unwrap().remove(key);
            } else {
                held[key] = value.clone();
            }
        }
        followed(&Goal::from_wire(&held), &Goal::from_wire(suggested))
    }

    #[test]
    fn frames_at_the_suggested_settings_all_count() {
        assert_eq!(follow(&json!({}), &time_goal("L")), Follow::Whole);
    }

    #[test]
    fn frames_of_a_goal_naming_no_gain_count_in_part() {
        assert_eq!(
            follow(&json!({ "gain": null }), &time_goal("L")),
            Follow::InPart
        );
    }

    #[test]
    fn frames_at_another_gain_binning_or_filter_do_not_count() {
        for (field, value) in [
            ("gain", json!(0)),
            ("binning", json!("2x2")),
            ("filter", json!("R")),
        ] {
            assert_eq!(
                follow(&json!({ field: value }), &time_goal("L")),
                Follow::Nowhere,
                "{field}"
            );
        }
    }

    #[test]
    fn a_setting_the_camera_does_not_have_tells_no_frames_apart() {
        let mut suggested = time_goal("L");
        suggested.as_object_mut().unwrap().remove("offset");
        assert_eq!(follow(&json!({}), &suggested), Follow::Whole);
    }

    #[test]
    fn a_star_core_counts_frames_of_its_own_exposure() {
        let cores = |exposure: &str| {
            json!({ "filter": "L", "binning": "1x1", "exposure_duration": exposure,
                    "desired_count": 36, "readout_mode": "HGM", "gain": 56, "offset": 30 })
        };
        assert_eq!(follow(&json!({}), &cores("100ms")), Follow::InPart);
        let held = Goal::from_wire(&cores("1000ms"));
        assert_eq!(
            followed(&held, &Goal::from_wire(&cores("1s"))),
            Follow::Whole
        );
        assert_eq!(
            followed(&held, &Goal::from_wire(&cores("100ms"))),
            Follow::Nowhere
        );
    }

    #[test]
    fn a_goal_reads_what_it_has_taken_only_once_it_has() {
        assert_eq!(taken(Good::Frames(0)), None);
        assert_eq!(taken(Good::Frames(1)).unwrap(), "1 frame taken");
        assert_eq!(taken(Good::Integration(std::time::Duration::ZERO)), None);
        assert_eq!(
            taken(Good::Integration(std::time::Duration::from_mins(80))).unwrap(),
            "1h 20m taken"
        );
    }

    // --- applying ---

    #[test]
    fn suggested_goals_take_their_filters_place_and_kept_goals_stay_as_they_are() {
        let held = [fixed_goal("Ha"), fixed_goal("L"), fixed_goal("R")];
        let mut again = fixed_goal("L");
        again["exposure_duration"] = json!("1m");
        let held = [held.as_slice(), std::slice::from_ref(&again)].concat();
        let suggested = [time_goal("OIII"), time_goal("L")];
        assert_eq!(
            merged(&held, &suggested, &HashSet::from([0, 3])),
            [fixed_goal("Ha"), time_goal("L"), again, time_goal("OIII")]
        );
    }

    fn applied(held: &Value) -> Vec<(String, String)> {
        pairs(&[
            ("suggested", &json!([time_goal("L")]).to_string()),
            ("held", &held.to_string()),
            ("without", "SII"),
            ("without", "Ha"),
            ("keep", "0"),
        ])
    }

    async fn apply(targets: MockTargetsClient, form: Vec<(String, String)>) -> Response {
        apply_exposures(
            State(state(targets, MockExposuresClient::new())),
            Path("m-31".to_string()),
            Form(form),
        )
        .await
    }

    #[tokio::test]
    async fn applying_writes_the_goals_and_draws_the_readout_again() {
        let held = json!([fixed_goal("Ha")]);
        let stored = target(&held);
        let written = Arc::new(Mutex::new(Vec::new()));
        let goals = Arc::clone(&written);
        let mut targets = MockTargetsClient::new();
        targets
            .expect_get_target()
            .returning(move |_| Ok(stored.clone()));
        targets
            .expect_set_goals()
            .withf(|slug, _| slug == "m-31")
            .return_once(move |_, set| {
                *goals.lock().unwrap() = set;
                Ok(())
            });
        let response = apply(targets, applied(&held)).await;
        assert_eq!(response.headers()["HX-Retarget"], "#exposures-answer");
        assert_eq!(response.headers()["HX-Trigger-After-Swap"], READOUT_AGAIN);
        let html = body_of(response).await;
        assert!(html.contains("Goals saved."), "{html}");
        assert!(html.contains("Still without a goal: SII."), "{html}");
        assert_eq!(*written.lock().unwrap(), [fixed_goal("Ha"), time_goal("L")]);
    }

    #[tokio::test]
    async fn goals_changed_since_are_not_written_over() {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_get_target()
            .returning(|_| Ok(target(&json!([fixed_goal("R")]))));
        targets.expect_set_goals().never();
        let html = body_of(apply(targets, applied(&json!([fixed_goal("Ha")]))).await).await;
        assert!(html.contains("goals have changed since"), "{html}");
    }

    #[tokio::test]
    async fn a_form_without_its_goals_writes_nothing() {
        let mut targets = MockTargetsClient::new();
        targets.expect_set_goals().never();
        let html = body_of(apply(targets, pairs(&[("suggested", "[]")])).await).await;
        assert!(html.contains("ask for it again"), "{html}");
    }

    #[tokio::test]
    async fn rps_refusal_stays_in_the_banner() {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_get_target()
            .returning(|_| Ok(target(&json!([]))));
        targets
            .expect_set_goals()
            .return_once(|_, _| Err(TargetsError::Tool("overlapping goals".to_string())));
        let response = apply(targets, applied(&json!([]))).await;
        assert!(response.headers().get("HX-Retarget").is_none());
        let html = body_of(response).await;
        assert!(
            html.contains("rp refused the goals: overlapping goals"),
            "{html}"
        );
    }

    #[tokio::test]
    async fn an_rp_that_does_not_answer_the_write_says_so() {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_get_target()
            .returning(|_| Ok(target(&json!([]))));
        targets
            .expect_set_goals()
            .return_once(|_, _| Err(TargetsError::Unavailable("refused".to_string())));
        let html = body_of(apply(targets, applied(&json!([]))).await).await;
        assert!(html.contains("unavailable: refused"), "{html}");
    }

    // --- asking ---

    async fn suggested(answer: Result<Value, ExposuresError>) -> String {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_get_target()
            .returning(|_| Ok(target(&json!([]))));
        targets.expect_set_goals().never();
        let mut exposures = MockExposuresClient::new();
        exposures.expect_recommend().return_once(|_| answer);
        let form = pairs(&[("train_id", "main"), ("total", "4h"), ("parts[L]", "1")]);
        body_of(
            suggest_exposures(
                State(state(targets, exposures)),
                Path("m-31".to_string()),
                Form(form),
            )
            .await,
        )
        .await
    }

    #[tokio::test]
    async fn a_provider_that_is_gone_is_said_to_be_missing() {
        let html = suggested(Err(ExposuresError::Unavailable("unknown tool".into()))).await;
        assert!(
            html.contains("not registered in rp's plugins or not running"),
            "{html}"
        );
        assert!(html.contains("unknown tool"), "{html}");
    }

    #[tokio::test]
    async fn an_unmeasured_camera_names_what_measures_it() {
        let message = "camera 'c' has no measured mode; run characterize_mode first";
        let html = suggested(Err(ExposuresError::Tool(message.into()))).await;
        assert!(html.contains(message), "{html}");
        assert!(html.contains("behind the closed cover"), "{html}");
    }

    #[tokio::test]
    async fn a_camera_without_a_ladder_names_where_it_is_listed() {
        let message = "camera 'c' lists no dark_exposures";
        let html = suggested(Err(ExposuresError::Tool(message.into()))).await;
        assert!(html.contains("setup page"), "{html}");
    }

    #[tokio::test]
    async fn any_other_refusal_is_the_providers_words() {
        let html = suggested(Err(ExposuresError::Tool("no target 'x'".into()))).await;
        assert!(html.contains("<span>no target 'x'</span>"), "{html}");
    }

    #[tokio::test]
    async fn an_answer_of_another_shape_is_said_to_be_unreadable() {
        let html = suggested(Ok(json!({ "target": "m-31" }))).await;
        assert!(html.contains("answer cannot be read"), "{html}");
    }

    // --- the panel and its button ---

    /// rp's reads of a rig whose imaging train is `main`, or of none.
    fn rig(train: bool, filters: Value) -> MockTargetsClient {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_get_target()
            .returning(|_| Ok(target(&json!([]))));
        let trains = if train {
            json!([{ "train_id": "main", "purpose": "imaging" }])
        } else {
            json!([])
        };
        targets
            .expect_target_context()
            .returning(move || Ok(json!({ "trains": trains })));
        targets
            .expect_train_info()
            .returning(move |_| Ok(json!({ "train_id": "main", "filters": filters })));
        targets
    }

    async fn panel_of(targets: MockTargetsClient) -> String {
        let state = state(targets, MockExposuresClient::new());
        body_of(exposures_panel(State(state), Path("m-31".to_string())).await).await
    }

    #[tokio::test]
    async fn a_train_without_a_wheel_has_no_ratio_to_give() {
        let html = panel_of(rig(true, Value::Null)).await;
        assert!(html.contains("no one filter wheel"), "{html}");
        assert!(!html.contains("<form"), "{html}");
    }

    #[tokio::test]
    async fn a_rig_without_an_imaging_train_has_nothing_to_suggest_for() {
        let html = panel_of(rig(false, json!(["L"]))).await;
        assert!(html.contains("no imaging train"), "{html}");
        assert!(!html.contains("<form"), "{html}");
    }

    #[tokio::test]
    async fn a_target_rp_does_not_hold_is_said_in_the_panel() {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_get_target()
            .returning(|_| Err(TargetsError::Tool("no target m-31".to_string())));
        let html = panel_of(targets).await;
        assert!(html.contains("no target m-31"), "{html}");
        assert!(html.contains("Close"), "{html}");
    }

    async fn view(train: bool, offered: Result<bool, ExposuresError>) -> String {
        let mut exposures = MockExposuresClient::new();
        exposures.expect_offered().return_once(|| offered);
        let state = state(rig(train, json!(["L"])), exposures);
        body_of(framing_view_fragment(State(state), Path("m-31".to_string())).await).await
    }

    #[tokio::test]
    async fn the_view_offers_the_button_where_the_tool_is() {
        let html = view(true, Ok(true)).await;
        assert!(html.contains("button class=\"framing-suggest\""), "{html}");
    }

    #[tokio::test]
    async fn the_view_offers_no_button_without_the_tool_a_catalog_or_a_train() {
        for (train, offered) in [
            (true, Ok(false)),
            (true, Err(ExposuresError::Unavailable("down".into()))),
            (false, Ok(true)),
        ] {
            let html = view(train, offered).await;
            assert!(html.contains("framing-stage"), "{html}");
            assert!(!html.contains("framing-suggest"), "{html}");
        }
    }
}
