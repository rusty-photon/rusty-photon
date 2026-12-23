//! The flat-training page's training form, its goal picks and **Retrain**,
//! and the status card (`docs/services/ui-htmx.md` "Training").

use std::time::Duration;

use axum::extract::{Form, Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use maud::{html, Html};
use serde_json::Value;

use super::{
    camera_modes, percent_encode, refuse_cross_site, CameraModes, Menus, Settings, TrainSection,
    Training, View,
};
use crate::flats_training::{Outcome, PoweredDown, Request, Status, Step};
use crate::AppState;

/// What a form is filled with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Fill {
    binning: String,
    readout_mode: Option<String>,
    gain: Option<i32>,
    offset: Option<i32>,
    /// The checked filters.
    filters: Vec<String>,
    /// Whether the readout mode is the operator's to choose: the camera
    /// cannot be read and the train's records name no mode the menu
    /// lists, so the rig's list may hold only other cameras' modes.
    choose_mode: bool,
    /// Whether the disclosure opens filled.
    open: bool,
}

/// The `readout_mode` a form names for "none", the `null` of a camera
/// without readout modes: a blank answer is a menu left at its
/// placeholder.
const NO_MODE: &str = "-";

impl Fill {
    /// A fresh form: the first binning (`1x1` while none is listed),
    /// `preferred` or else — for a camera rp reads — the first readout
    /// mode, no gain or offset, every filter checked. For a camera rp
    /// cannot read (`camera_known` false) with no `preferred`, the mode is
    /// the operator's to choose.
    pub(super) fn fresh(
        filters: Option<&[String]>,
        menus: &Menus,
        preferred: Option<&str>,
        camera_known: bool,
    ) -> Self {
        let readout_mode = preferred.map(str::to_string).or_else(|| {
            camera_known
                .then(|| menus.readout_modes.first().cloned())
                .flatten()
        });
        Self {
            binning: menus
                .binnings
                .first()
                .cloned()
                .unwrap_or_else(|| "1x1".to_string()),
            choose_mode: readout_mode.is_none() && !camera_known && !menus.readout_modes.is_empty(),
            readout_mode,
            gain: None,
            offset: None,
            filters: filters.map_or_else(Vec::new, <[String]>::to_vec),
            open: false,
        }
    }

    fn of(settings: &Settings, filters: Vec<String>) -> Self {
        Self {
            binning: settings.binning.clone(),
            readout_mode: settings.readout_mode.clone(),
            gain: settings.gain,
            offset: settings.offset,
            filters,
            choose_mode: false,
            open: true,
        }
    }
}

/// A train's form menus: the rig's binnings, and its camera's own readout
/// modes while rp can read the camera, the rig's otherwise.
pub(super) fn menus_for(camera: Option<&CameraModes>, rig: &Menus) -> Menus {
    camera.map_or_else(
        || rig.clone(),
        |camera| Menus {
            binnings: rig.binnings.clone(),
            readout_modes: camera.modes.clone(),
        },
    )
}

/// The readout mode a train's fresh form starts at: the mode its camera
/// is in, when rp reads it and it is listed; else the first listed mode
/// the train's records name, since the rig's list may hold other
/// cameras' modes; else none, which leaves the menu's first.
pub(super) fn preferred_mode(
    camera: Option<&CameraModes>,
    training: &Training,
    menus: &Menus,
) -> Option<String> {
    if let Some(current) = camera
        .and_then(|camera| camera.current.as_ref())
        .filter(|current| menus.readout_modes.contains(current))
    {
        return Some(current.clone());
    }
    menus
        .readout_modes
        .iter()
        .find(|mode| {
            training
                .records
                .iter()
                .any(|view| view.record.readout_mode.as_deref() == Some(mode.as_str()))
        })
        .cloned()
}

/// The disclosure's id: `train-box-` and the train id with every
/// character but letters, digits, `-` and `_` as `_`.
fn box_id(train_id: &str) -> String {
    let safe: String = train_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("train-box-{safe}")
}

/// The `GET /flats/train-form` URL that fills `train_id`'s form with
/// `settings` and `filters`.
fn fill_url(train_id: &str, settings: &Settings, filters: &[&str]) -> String {
    let mut pairs = vec![
        ("train_id", train_id.to_string()),
        ("binning", settings.binning.clone()),
    ];
    if let Some(mode) = &settings.readout_mode {
        pairs.push(("readout_mode", mode.clone()));
    }
    if let Some(gain) = settings.gain {
        pairs.push(("gain", gain.to_string()));
    }
    if let Some(offset) = settings.offset {
        pairs.push(("offset", offset.to_string()));
    }
    for filter in filters {
        pairs.push(("filter", (*filter).to_string()));
    }
    let query: Vec<String> = pairs
        .iter()
        .map(|(key, value)| format!("{key}={}", percent_encode(value)))
        .collect();
    format!("/flats/train-form?{}", query.join("&"))
}

/// A menu of `listed` with `chosen` selected, kept as an entry of its own
/// when the list lacks it.
fn options(listed: &[String], chosen: Option<&str>) -> Html {
    html! {
        @for value in listed {
            option value=(value) selected[chosen == Some(value.as_str())] { (value) }
        }
        @if let Some(chosen) = chosen.filter(|c| !listed.iter().any(|v| v == c)) {
            option value=(chosen) selected { (chosen) }
        }
    }
}

/// The training form of `train_id`, in its disclosure.
pub(super) fn form(train_id: &str, filters: Option<&[String]>, menus: &Menus, fill: &Fill) -> Html {
    let id = box_id(train_id);
    let optional = |value: Option<i32>| value.map_or_else(String::new, |v| v.to_string());
    let binnings = if menus.binnings.is_empty() {
        vec!["1x1".to_string()]
    } else {
        menus.binnings.clone()
    };
    html! {
        details.train-box id=(id) open[fill.open] {
            summary { "Train flats" }
            form.train-form data-train=(train_id) hx-post="/flats/train"
                hx-target="#flats-training" hx-swap="outerHTML" {
                input type="hidden" name="train_id" value=(train_id);
                @if filters.is_some() {
                    input type="hidden" name="wheel" value="1";
                }
                label { "Binning "
                    select name="binning" { (options(&binnings, Some(fill.binning.as_str()))) }
                }
                label { "Readout mode "
                    select name="readout_mode" required {
                        @if fill.choose_mode {
                            option value="" disabled selected { "choose a readout mode" }
                        }
                        option value=(NO_MODE) selected[!fill.choose_mode && fill.readout_mode.is_none()] { "none" }
                        (options(&menus.readout_modes, fill.readout_mode.as_deref()))
                    }
                }
                label { "Gain "
                    input type="text" name="gain" inputmode="numeric" placeholder="none"
                        value=(optional(fill.gain));
                }
                label { "Offset "
                    input type="text" name="offset" inputmode="numeric" placeholder="none"
                        value=(optional(fill.offset));
                }
                @if let Some(names) = filters {
                    fieldset.filters {
                        legend { "Filters" }
                        @for name in names {
                            label.filter {
                                input type="checkbox" name="filter" value=(name)
                                    checked[fill.filters.iter().any(|f| f == name)];
                                " " (name)
                            }
                        }
                    }
                }
                button.train type="submit" { "Train" }
            }
        }
    }
}

/// The goal picks of a train: each setting the active goals name, the
/// filters named at it that the train's wheel holds, and how many of them
/// are untrained: no record, or only a stale one, which `take_flats`
/// refuses as it refuses a missing one. A record the camera cannot judge
/// (`unknown`, the whole day on a rig with a power map) counts as trained.
/// A train without a wheel, or one whose wheel holds none of a setting's
/// filters, offers no pick for it.
pub(super) fn picks(
    section: &TrainSection,
    training: &Training,
    goal_settings: &[(Settings, Vec<String>)],
) -> Html {
    let train_id = section.train_id.as_str();
    let wheel = section.filters.as_deref().unwrap_or_default();
    let offered: Vec<(&Settings, Vec<String>)> = goal_settings
        .iter()
        .map(|(settings, filters)| {
            let held: Vec<String> = filters
                .iter()
                .filter(|filter| wheel.contains(filter))
                .cloned()
                .collect();
            (settings, held)
        })
        .filter(|(_, held)| !held.is_empty())
        .collect();
    let untrained = |settings: &Settings, filters: &[String]| {
        filters
            .iter()
            .filter(|filter| {
                !training.records.iter().any(|view| {
                    view.record.settings() == *settings
                        && view.record.filter.as_deref() == Some(filter.as_str())
                        && view.status != "stale"
                })
            })
            .count()
    };
    html! {
        @if !offered.is_empty() {
            div.goal-picks {
                span.picks-label { "Goals use " }
                @for (settings, filters) in &offered {
                    @let names: Vec<&str> = filters.iter().map(String::as_str).collect();
                    button.goal-pick type="button"
                        hx-get=(fill_url(train_id, settings, &names))
                        hx-target={ "#" (box_id(train_id)) } hx-swap="outerHTML" {
                        (settings.label()) ": " (names.join(", "))
                        " (" (untrained(settings, filters)) " of " (filters.len()) " untrained)"
                    }
                }
            }
        }
    }
}

/// A group's **Retrain**: its train's form filled with the group's
/// settings and filters.
pub(super) fn retrain_button(train_id: &str, settings: &Settings, views: &[&View]) -> Html {
    let filters: Vec<&str> = views
        .iter()
        .filter_map(|view| view.record.filter.as_deref())
        .collect();
    html! {
        button.retrain type="button" hx-get=(fill_url(train_id, settings, &filters))
            hx-target={ "#" (box_id(train_id)) } hx-swap="outerHTML" { "Retrain" }
    }
}

// --- the status card -------------------------------------------------------

/// `42 s` or `3 min 5 s`.
fn elapsed_label(elapsed: Duration) -> String {
    let secs = elapsed.as_secs();
    let (min, sec) = (secs / 60, secs % 60);
    if min == 0 {
        format!("{sec} s")
    } else {
        format!("{min} min {sec} s")
    }
}

const fn step_label(step: Step) -> &'static str {
    match step {
        Step::Lease => "Taking the train's lease",
        Step::PowerUp => "Powering the train up",
        Step::Training => "Training",
        Step::PowerDown => "Powering back down",
        Step::Finished => "Finished",
    }
}

fn request_label(request: &Request) -> String {
    let settings = Settings {
        binning: request.binning.clone(),
        readout_mode: request.readout_mode.clone(),
        gain: request.gain,
        offset: request.offset,
    };
    let filters = request
        .filters
        .as_ref()
        .map_or_else(|| "no filter wheel".to_string(), |f| f.join(", "));
    format!(
        "train {} at {} ({filters})",
        request.train_id,
        settings.label()
    )
}

/// `{filter}: {text}` for each entry of `result[key]`.
fn outcome_lines(result: &Value, key: &str, line: impl Fn(&Value) -> String) -> Vec<String> {
    result
        .get(key)
        .and_then(Value::as_array)
        .map_or_else(Vec::new, |items| items.iter().map(line).collect())
}

fn field<'a>(item: &'a Value, key: &str) -> &'a str {
    item.get(key).and_then(Value::as_str).unwrap_or("—")
}

fn number(item: &Value, key: &str) -> String {
    item.get(key)
        .map_or_else(|| "?".to_string(), ToString::to_string)
}

fn outcome_markup(outcome: &Outcome) -> Html {
    match outcome {
        Outcome::Trained(result) => {
            let trained = outcome_lines(result, "trained", |r| {
                format!(
                    "{}: {} at brightness {}, median {} ADU",
                    field(r, "filter"),
                    field(r, "duration"),
                    number(r, "brightness"),
                    number(r, "median_adu")
                )
            });
            let unconverged = outcome_lines(result, "unconverged", |u| {
                format!(
                    "{}: best {}, median {} ADU",
                    field(u, "filter"),
                    field(u, "best_duration"),
                    number(u, "median_adu")
                )
            });
            let warnings = outcome_lines(result, "warnings", |w| {
                w.as_str().unwrap_or_default().to_string()
            });
            html! {
                @if !trained.is_empty() {
                    p { "Trained:" }
                    ul.trained { @for line in &trained { li { (line) } } }
                }
                @if !unconverged.is_empty() {
                    p { "Did not converge, nothing written:" }
                    ul.unconverged { @for line in &unconverged { li { (line) } } }
                }
                @for warning in &warnings {
                    div class="banner warn" { span.dot {} span { (warning) } }
                }
            }
        }
        Outcome::Failed(message) => html! {
            div class="banner error training-failure" { span.dot {} span { (message) } }
        },
        Outcome::Cancelled => html! {
            p.cancelled { "Cancelled. calibrator-flats puts the cover and the panel back as its run ends." }
        },
    }
}

/// The training's status card: running (asking for itself again every
/// 2 s), finished, or empty before the first training. `notice` is said
/// above it.
pub(super) fn card(status: Option<&Status>, notice: Option<&str>) -> Html {
    let Some(status) = status else {
        return html! {
            div #flats-training {
                @if let Some(notice) = notice {
                    div class="banner error" { span.dot {} span { (notice) } }
                }
            }
        };
    };
    let state = match &status.outcome {
        None => "running",
        Some(Outcome::Trained(_)) => "done",
        Some(Outcome::Failed(_)) => "failed",
        Some(Outcome::Cancelled) => "cancelled",
    };
    let running = status.running();
    html! {
        div #flats-training.card.training-card data-state=(state)
            hx-get=[running.then_some("/flats/training")]
            hx-trigger=[running.then_some("every 2s")]
            hx-swap=[running.then_some("outerHTML")] {
            @if let Some(notice) = notice {
                div class="banner error" { span.dot {} span { (notice) } }
            }
            h3 { "Training flats: " (request_label(&status.request)) }
            p.step {
                (step_label(status.step)) " · "
                @if let Some(finished) = status.finished {
                    "took " (elapsed_label(finished.duration_since(status.started)))
                } @else {
                    (elapsed_label(status.started.elapsed())) " since it started"
                }
            }
            @if let Some(progress) = &status.progress {
                p.progress { (progress) }
            }
            @if let Some(outcome) = &status.outcome {
                (outcome_markup(outcome))
            }
            @if !status.powered.is_empty() {
                @let outputs = status.powered.join(", ");
                @match &status.powered_down {
                    PoweredDown::Pending => p.powered { "Powered up for the training: " (outputs) },
                    PoweredDown::Done => p.powered { "Powered up and back down: " (outputs) },
                    PoweredDown::Failed(error) => div class="banner error powered" {
                        span.dot {} span { "Still on, powering them back down failed (" (error) "): " (outputs) }
                    },
                    PoweredDown::LeftOn => p.powered {
                        "Left on, so calibrator-flats can finish putting the cover and the panel back: " (outputs)
                    },
                }
            }
            @if running {
                button.cancel type="button" hx-post="/flats/training/cancel"
                    hx-target="#flats-training" hx-swap="outerHTML"
                    hx-confirm="Cancel the training? The cover and the panel are put back." { "Cancel" }
            } @else {
                button.link type="button" hx-get="/flats" hx-target="#flats-page"
                    hx-swap="outerHTML" { "Show the records" }
            }
        }
    }
}

// --- the request -----------------------------------------------------------

/// The value of `key` among `pairs`, trimmed; `None` when absent or blank.
fn value<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    pairs
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.trim())
        .filter(|v| !v.is_empty())
}

fn whole_number(pairs: &[(String, String)], key: &str) -> Result<Option<i32>, String> {
    value(pairs, key)
        .map(|v| {
            v.parse::<i32>()
                .map_err(|_| format!("The {key} must be a whole number, not {v:?}."))
        })
        .transpose()
}

/// A training request from the form's fields, or why it cannot start.
fn parse_request(pairs: &[(String, String)]) -> Result<Request, String> {
    let train_id = value(pairs, "train_id").ok_or("The form names no train.")?;
    let binning = value(pairs, "binning").unwrap_or("1x1");
    let filters: Vec<String> = pairs
        .iter()
        .filter(|(k, v)| k == "filter" && !v.trim().is_empty())
        .map(|(_, v)| v.trim().to_string())
        .collect();
    let wheel = value(pairs, "wheel").is_some();
    if wheel && filters.is_empty() {
        return Err("Check at least one filter to train.".to_string());
    }
    let readout_mode = match value(pairs, "readout_mode") {
        None => {
            return Err(
                "Choose a readout mode, or none for a camera without readout modes.".to_string(),
            );
        }
        Some(NO_MODE) => None,
        Some(mode) => Some(mode.to_string()),
    };
    Ok(Request {
        train_id: train_id.to_string(),
        binning: binning.to_string(),
        readout_mode,
        gain: whole_number(pairs, "gain")?,
        offset: whole_number(pairs, "offset")?,
        filters: wheel.then_some(filters),
    })
}

// --- handlers --------------------------------------------------------------

/// `GET /flats/train-form` — the query's train's form, filled with its
/// settings and filters, open.
pub async fn train_form(
    State(state): State<AppState>,
    Query(pairs): Query<Vec<(String, String)>>,
) -> Response {
    let client = state.rp().flats.as_ref();
    let Some(train_id) = value(&pairs, "train_id") else {
        return (axum::http::StatusCode::BAD_REQUEST, "no train_id").into_response();
    };
    // A failed read answers the disclosure under its own id, saying why,
    // so a later Retrain or pick still has its target.
    let unreadable = |e: &crate::flats_client::FlatsError| {
        html! {
            details.train-box id=(box_id(train_id)) open {
                summary { "Train flats" }
                div class="banner error" { span.dot {} span { (e.to_string()) } }
            }
        }
        .into_response()
    };
    let rig = match client.context().await {
        Ok(context) => Menus::from_context(&context),
        Err(e) => return unreadable(&e),
    };
    let info = match client.train_info(train_id).await {
        Ok(info) => info,
        Err(e) => return unreadable(&e),
    };
    let filters = super::wheel_filters(&info);
    let menus = menus_for(camera_modes(client, &info).await.as_ref(), &rig);
    let settings = Settings {
        binning: value(&pairs, "binning").unwrap_or("1x1").to_string(),
        readout_mode: value(&pairs, "readout_mode").map(str::to_string),
        gain: whole_number(&pairs, "gain").ok().flatten(),
        offset: whole_number(&pairs, "offset").ok().flatten(),
    };
    let checked: Vec<String> = pairs
        .iter()
        .filter(|(k, _)| k == "filter")
        .map(|(_, v)| v.clone())
        .collect();
    form(
        train_id,
        filters.as_deref(),
        &menus,
        &Fill::of(&settings, checked),
    )
    .into_response()
}

/// `POST /flats/train` — start a training; answers its status card.
pub async fn train(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    if let Some(refused) = refuse_cross_site(&headers) {
        return refused;
    }
    let rp = state.rp();
    let request = match parse_request(&pairs) {
        Ok(request) => request,
        Err(reason) => {
            return card(rp.trainer.status().as_ref(), Some(&reason)).into_response();
        }
    };
    tracing::debug!(request = ?request, "starting a training from the flat-training page");
    match rp.trainer.start(std::sync::Arc::clone(&rp.flats), request) {
        Ok(status) => card(Some(&status), None).into_response(),
        Err(running) => card(
            Some(running.as_ref()),
            Some("Another training is running; this one did not start."),
        )
        .into_response(),
    }
}

/// `GET /flats/training` — the status card.
pub async fn training_card(State(state): State<AppState>) -> Response {
    card(state.rp().trainer.status().as_ref(), None).into_response()
}

/// `POST /flats/training/cancel` — cancel the running training; answers
/// its status card.
pub async fn cancel_training(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(refused) = refuse_cross_site(&headers) {
        return refused;
    }
    let status = state.rp().trainer.cancel();
    tracing::debug!(
        had_training = status.is_some(),
        "cancel from the flat-training page"
    );
    card(status.as_ref(), None).into_response()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
        items
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    }

    fn menus() -> Menus {
        Menus {
            binnings: vec!["1x1".into(), "2x2".into()],
            readout_modes: vec!["DSO".into(), "HGM".into()],
        }
    }

    #[test]
    fn a_form_request_reads_blank_settings_as_none_and_the_checked_filters() {
        let request = parse_request(&pairs(&[
            ("train_id", "main"),
            ("wheel", "1"),
            ("binning", "2x2"),
            ("readout_mode", "-"),
            ("gain", " 26 "),
            ("offset", ""),
            ("filter", "L"),
            ("filter", "R"),
        ]))
        .unwrap();
        assert_eq!(
            request,
            Request {
                train_id: "main".into(),
                binning: "2x2".into(),
                readout_mode: None,
                gain: Some(26),
                offset: None,
                filters: Some(vec!["L".into(), "R".into()]),
            }
        );
    }

    #[test]
    fn a_filterless_train_trains_without_filters() {
        let request = parse_request(&pairs(&[
            ("train_id", "osc"),
            ("binning", "1x1"),
            ("readout_mode", "-"),
        ]))
        .unwrap();
        assert_eq!(request.filters, None);
    }

    #[test]
    fn a_readout_mode_left_at_its_placeholder_is_refused() {
        let err = parse_request(&pairs(&[("train_id", "main"), ("readout_mode", "")])).unwrap_err();
        assert_eq!(
            err,
            "Choose a readout mode, or none for a camera without readout modes."
        );
    }

    #[test]
    fn a_wheel_train_with_no_filter_checked_is_refused() {
        let err = parse_request(&pairs(&[("train_id", "main"), ("wheel", "1")])).unwrap_err();
        assert_eq!(err, "Check at least one filter to train.");
    }

    #[test]
    fn a_gain_that_is_not_a_whole_number_is_refused() {
        let err = parse_request(&pairs(&[
            ("train_id", "main"),
            ("readout_mode", "DSO"),
            ("gain", "26.5"),
        ]))
        .unwrap_err();
        assert_eq!(err, "The gain must be a whole number, not \"26.5\".");
    }

    #[test]
    fn a_menu_keeps_a_filled_value_it_does_not_list() {
        let page = options(&menus().readout_modes, Some("Old Mode")).into_string();
        assert!(
            page.contains(r#"<option value="Old Mode" selected>Old Mode</option>"#),
            "{page}"
        );
        let listed = options(&menus().readout_modes, Some("HGM")).into_string();
        assert!(
            listed.contains(r#"<option value="HGM" selected>HGM</option>"#),
            "{listed}"
        );
        assert_eq!(listed.matches("<option").count(), 2, "{listed}");
    }

    #[test]
    fn a_fresh_form_checks_every_filter_and_takes_the_first_of_each_menu() {
        let names = vec!["L".to_string(), "R".to_string()];
        let fill = Fill::fresh(Some(&names), &menus(), None, true);
        assert_eq!(fill.binning, "1x1");
        assert_eq!(fill.readout_mode.as_deref(), Some("DSO"));
        assert_eq!(fill.filters, names);
        assert!(!fill.open);
        assert!(!fill.choose_mode);
        let preferred = Fill::fresh(Some(&names), &menus(), Some("HGM"), false);
        assert_eq!(preferred.readout_mode.as_deref(), Some("HGM"));
        assert!(!preferred.choose_mode);
        let bare = Fill::fresh(None, &Menus::default(), None, true);
        assert_eq!(bare.binning, "1x1");
        assert_eq!(bare.readout_mode, None);
    }

    #[test]
    fn an_unreadable_camera_with_no_mode_on_record_leaves_the_mode_to_the_operator() {
        let fill = Fill::fresh(None, &menus(), None, false);
        assert!(fill.choose_mode);
        assert_eq!(fill.readout_mode, None);
        let page = form("main", None, &menus(), &fill).into_string();
        assert!(
            page.contains(r#"<option value="" disabled selected>choose a readout mode</option>"#),
            "{page}"
        );
        assert!(
            page.contains(r#"<select name="readout_mode" required>"#),
            "{page}"
        );
        assert!(
            page.contains(r#"<option value="-">none</option>"#),
            "{page}"
        );
    }

    fn training_in(modes: &[&str]) -> Training {
        let records: Vec<serde_json::Value> = modes
            .iter()
            .map(|mode| {
                serde_json::json!({ "record": { "filter": "L", "duration": "1s", "brightness": 1,
                    "median_adu": 1, "bin_x": 1, "bin_y": 1, "gain": 30, "offset": 30,
                    "readout_mode": mode, "trained_at": "2026-12-22T00:00:00Z" },
                    "status": "unknown" })
            })
            .collect();
        serde_json::from_value(serde_json::json!({
            "camera": null, "camera_error": null, "records": records
        }))
        .unwrap()
    }

    #[test]
    fn a_readable_camera_gives_its_own_modes_and_starts_at_the_one_it_is_in() {
        let camera = CameraModes {
            modes: vec!["Default".into(), "Fast".into()],
            current: Some("Fast".into()),
        };
        let own = menus_for(Some(&camera), &menus());
        assert_eq!(own.readout_modes, ["Default", "Fast"]);
        assert_eq!(own.binnings, menus().binnings);
        assert_eq!(
            preferred_mode(Some(&camera), &training_in(&[]), &own).as_deref(),
            Some("Fast")
        );
    }

    #[test]
    fn an_unreadable_camera_starts_at_a_mode_its_records_name() {
        let rig = menus();
        assert_eq!(menus_for(None, &rig), rig);
        assert_eq!(
            preferred_mode(None, &training_in(&["HGM", "Other"]), &rig).as_deref(),
            Some("HGM")
        );
        assert_eq!(preferred_mode(None, &training_in(&[]), &rig), None);
    }

    #[test]
    fn a_fill_url_names_the_settings_and_each_filter() {
        let settings = Settings {
            binning: "1x1".into(),
            readout_mode: Some("2CMS-0".into()),
            gain: Some(26),
            offset: Some(30),
        };
        assert_eq!(
            fill_url("main", &settings, &["L", "R"]),
            "/flats/train-form?train_id=main&binning=1x1&readout_mode=2CMS-0&gain=26&offset=30&filter=L&filter=R"
        );
    }

    #[test]
    fn a_box_id_keeps_only_safe_characters() {
        assert_eq!(box_id("main"), "train-box-main");
        assert_eq!(box_id("side scope/2"), "train-box-side_scope_2");
    }

    #[test]
    fn the_elapsed_time_reads_in_minutes_and_seconds() {
        assert_eq!(elapsed_label(Duration::from_secs(42)), "42 s");
        assert_eq!(elapsed_label(Duration::from_secs(185)), "3 min 5 s");
    }

    fn status(outcome: Option<Outcome>) -> Status {
        let mut status = Status::new(Request {
            train_id: "main".into(),
            binning: "1x1".into(),
            readout_mode: Some("2CMS-0".into()),
            gain: Some(26),
            offset: Some(30),
            filters: Some(vec!["L".into()]),
        });
        status.outcome = outcome;
        status
    }

    #[test]
    fn a_running_card_polls_and_offers_cancel() {
        let page = card(Some(&status(None)), None).into_string();
        assert!(page.contains(r#"data-state="running""#), "{page}");
        assert!(page.contains(r#"hx-trigger="every 2s""#), "{page}");
        assert!(
            page.contains(r#"hx-post="/flats/training/cancel""#),
            "{page}"
        );
    }

    #[test]
    fn a_finished_card_stops_polling_and_names_what_was_trained() {
        let trained = Outcome::Trained(serde_json::json!({
            "trained": [{ "filter": "L", "duration": "184ms", "brightness": 256, "median_adu": 32640 }],
            "unconverged": [{ "filter": "S", "best_duration": "30s", "median_adu": 9000 }],
            "warnings": ["the panel refused level 4096"]
        }));
        let page = card(Some(&status(Some(trained))), None).into_string();
        assert!(page.contains(r#"data-state="done""#), "{page}");
        assert!(!page.contains("hx-trigger"), "{page}");
        assert!(
            page.contains("L: 184ms at brightness 256, median 32640 ADU"),
            "{page}"
        );
        assert!(page.contains("S: best 30s, median 9000 ADU"), "{page}");
        assert!(page.contains("the panel refused level 4096"), "{page}");
    }

    #[test]
    fn a_failed_card_shows_the_failure() {
        let page = card(
            Some(&status(Some(Outcome::Failed(
                "taking the train's lease: held".into(),
            )))),
            None,
        )
        .into_string();
        assert!(page.contains(r#"data-state="failed""#), "{page}");
        assert!(page.contains("taking the train's lease: held"), "{page}");
    }

    #[test]
    fn a_finished_card_says_how_long_it_took() {
        let mut done = status(Some(Outcome::Cancelled));
        done.finished = done.started.checked_add(Duration::from_secs(185));
        let page = card(Some(&done), None).into_string();
        assert!(page.contains("took 3 min 5 s"), "{page}");
        assert!(!page.contains("since it started"), "{page}");
        assert!(
            page.contains("calibrator-flats puts the cover and the panel back"),
            "{page}"
        );
    }

    #[test]
    fn the_power_line_says_what_became_of_the_outputs() {
        let line = |powered_down: PoweredDown| {
            let mut done = status(Some(Outcome::Cancelled));
            done.powered = vec!["upbv2 QHY600".into()];
            done.powered_down = powered_down;
            card(Some(&done), None).into_string()
        };
        assert!(line(PoweredDown::Done).contains("Powered up and back down: upbv2 QHY600"));
        assert!(line(PoweredDown::LeftOn).contains(
            "Left on, so calibrator-flats can finish putting the cover and the panel back: upbv2 QHY600"
        ));
        let failed = line(PoweredDown::Failed("held by night-1".into()));
        assert!(
            failed.contains(
                "Still on, powering them back down failed (held by night-1): upbv2 QHY600"
            ),
            "{failed}"
        );
    }

    #[test]
    fn no_training_yet_is_an_empty_card() {
        let page = card(None, None).into_string();
        assert_eq!(page, r#"<div id="flats-training"></div>"#);
    }
}
