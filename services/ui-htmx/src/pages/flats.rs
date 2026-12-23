//! The flat-training page (`docs/services/ui-htmx.md` "Flat training").
//!
//! What `calibrator-flats` has learned for each optical train with a cover
//! calibrator, its records grouped by binning and camera settings, each
//! judged against the train's camera, a delete for a record or a group of
//! them, and the training form ([`training`]).

mod training;

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use maud::{html, Html};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use super::{layout_with_nav, NavTab};
use crate::flats_client::{train_ids, FlatsClient, FlatsError};
use crate::flats_training::Status;
use crate::AppState;

pub(crate) use training::{cancel_training, train, train_form, training_card};

/// Page title for the flats routes.
const TITLE: &str = "rusty-photon · flats";

// --- the records, as get_flat_training answers them ------------------------

/// `get_flat_training`'s answer.
#[derive(Debug, Clone, Deserialize)]
struct Training {
    camera: Option<Camera>,
    camera_error: Option<String>,
    records: Vec<View>,
}

/// The train's camera as rp reports it.
#[derive(Debug, Clone, Deserialize)]
struct Camera {
    #[serde(rename = "camera_id")]
    id: String,
    max_adu: u32,
    gain: Option<i32>,
    offset: Option<i32>,
    readout_mode: Option<String>,
}

/// One record judged against the camera.
#[derive(Debug, Clone, Deserialize)]
struct View {
    record: Record,
    status: String,
    #[serde(default)]
    stale: Vec<String>,
}

/// One stored record: the timing and the settings it was trained at.
#[derive(Debug, Clone, Deserialize)]
struct Record {
    filter: Option<String>,
    duration: String,
    brightness: u32,
    median_adu: u32,
    bin_x: u8,
    bin_y: u8,
    gain: Option<i32>,
    offset: Option<i32>,
    readout_mode: Option<String>,
    trained_at: String,
}

impl Record {
    fn settings(&self) -> Settings {
        Settings {
            binning: format!("{}x{}", self.bin_x, self.bin_y),
            readout_mode: self.readout_mode.clone(),
            gain: self.gain,
            offset: self.offset,
        }
    }
}

/// The binning and settings a group's records were trained at, ordered
/// as the page lists the groups: by binning, then readout mode (none
/// first), gain and offset.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
struct Settings {
    binning: String,
    readout_mode: Option<String>,
    gain: Option<i32>,
    offset: Option<i32>,
}

/// `High Gain Mode 16BIT · gain 30 · no offset`: a readout mode, gain and
/// offset, one that is `None` named as absent.
fn camera_settings_label(
    readout_mode: Option<&str>,
    gain: Option<i32>,
    offset: Option<i32>,
) -> String {
    let optional = |name: &str, value: Option<i32>| {
        value.map_or_else(|| format!("no {name}"), |v| format!("{name} {v}"))
    };
    format!(
        "{} · {} · {}",
        readout_mode.unwrap_or("no readout mode"),
        optional("gain", gain),
        optional("offset", offset)
    )
}

impl Settings {
    /// `1x1 · no readout mode · gain 30 · offset 30`.
    fn label(&self) -> String {
        format!(
            "{} · {}",
            self.binning,
            camera_settings_label(self.readout_mode.as_deref(), self.gain, self.offset)
        )
    }

    /// The delete query for `train_id`'s records at these settings, and
    /// for one record's alone when `filter` names it — `""` for a
    /// filterless train's record: a setting the records do not name is
    /// left out, which the handler reads as `null`.
    fn delete_url(&self, train_id: &str, filter: Option<&str>) -> String {
        let mut pairs = vec![
            ("train_id", train_id.to_string()),
            ("binning", self.binning.clone()),
        ];
        if let Some(mode) = &self.readout_mode {
            pairs.push(("readout_mode", mode.clone()));
        }
        if let Some(gain) = self.gain {
            pairs.push(("gain", gain.to_string()));
        }
        if let Some(offset) = self.offset {
            pairs.push(("offset", offset.to_string()));
        }
        if let Some(filter) = filter {
            pairs.push(("filter", filter.to_string()));
        }
        let query: Vec<String> = pairs
            .iter()
            .map(|(key, value)| format!("{key}={}", percent_encode(value)))
            .collect();
        format!("/flats/delete?{}", query.join("&"))
    }
}

/// `value` with every byte but RFC 3986's unreserved characters as `%XX`.
fn percent_encode(value: &str) -> String {
    let hex = |nibble: u8| {
        char::from_digit(u32::from(nibble), 16).map_or('0', |digit| digit.to_ascii_uppercase())
    };
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(hex(byte >> 4));
            encoded.push(hex(byte & 0x0f));
        }
    }
    encoded
}

/// A record's filter as the page names it: `—` for a filterless train's.
fn filter_label(filter: Option<&str>) -> &str {
    filter.unwrap_or("—")
}

/// `2026-12-18T22:24:38Z` as `2026-12-18 22:24 UTC`, or as stored when it
/// is not shaped so.
fn trained_label(trained_at: &str) -> String {
    match (
        trained_at.get(..10),
        trained_at.get(10..11),
        trained_at.get(11..16),
    ) {
        (Some(date), Some("T"), Some(time)) => format!("{date} {time} UTC"),
        _ => trained_at.to_string(),
    }
}

// --- the page model --------------------------------------------------------

/// One listed train: its wheel's filter names (`None` without a wheel),
/// its camera's readout modes and the mode it is in while rp can read it,
/// and its records, or the tool error its `get_flat_training` answered.
#[derive(Debug, Clone)]
struct TrainSection {
    train_id: String,
    filters: Option<Vec<String>>,
    camera: Option<CameraModes>,
    training: Result<Training, String>,
}

/// A camera's readout modes and the one it is in, as `get_camera_info`
/// reports them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct CameraModes {
    modes: Vec<String>,
    current: Option<String>,
}

/// The modes of `train_info`'s camera, when rp can read it: a camera that
/// is off, or a train without one, answers `None`, and the form falls
/// back on the rig's.
async fn camera_modes(client: &dyn FlatsClient, train_info: &Value) -> Option<CameraModes> {
    let camera_id = train_info.get("camera_id").and_then(Value::as_str)?;
    match client.camera_info(camera_id).await {
        Ok(info) => Some(CameraModes {
            modes: info
                .get("readout_modes")
                .and_then(Value::as_array)
                .map_or_else(Vec::new, |modes| {
                    modes
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                }),
            current: info
                .get("readout_mode_name")
                .and_then(Value::as_str)
                .map(str::to_string),
        }),
        Err(e) => {
            tracing::debug!(camera_id, error = %e, "camera unreadable; the form offers the rig's readout modes");
            None
        }
    }
}

/// The training form's menus, from `get_target_context`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Menus {
    binnings: Vec<String>,
    readout_modes: Vec<String>,
}

impl Menus {
    fn from_context(context: &Value) -> Self {
        let strings = |key: &str| -> Vec<String> {
            context
                .get(key)
                .and_then(Value::as_array)
                .map_or_else(Vec::new, |items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
        };
        Self {
            binnings: strings("binnings"),
            readout_modes: strings("readout_modes"),
        }
    }
}

/// The page: the listed trains, the form's menus, and the settings the
/// active goals name with the filters they name at each.
#[derive(Debug, Clone)]
struct Page {
    sections: Vec<TrainSection>,
    menus: Menus,
    goal_settings: Vec<(Settings, Vec<String>)>,
}

/// A train's wheel filter names from its `get_train_info`, `None` for a
/// train without a sole wheel.
fn wheel_filters(info: &Value) -> Option<Vec<String>> {
    info.get("filters").and_then(Value::as_array).map(|names| {
        names
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect()
    })
}

/// Each binning and set of settings the active targets' goals name, in
/// settings order, with the filters named at it in the order first met.
/// A goal that leaves its readout mode, gain or offset unset names none.
fn goal_settings(targets: &[Value]) -> Vec<(Settings, Vec<String>)> {
    let mut found: Vec<(Settings, Vec<String>)> = Vec::new();
    let active = targets
        .iter()
        .filter(|target| target.get("active") == Some(&Value::Bool(true)));
    for goal in active.flat_map(|target| {
        target
            .get("goals")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    }) {
        let (Some(binning), Some(mode), Some(gain), Some(offset), Some(filter)) = (
            goal.get("binning").and_then(Value::as_str),
            goal.get("readout_mode").and_then(Value::as_str),
            goal.get("gain").and_then(Value::as_i64),
            goal.get("offset").and_then(Value::as_i64),
            goal.get("filter").and_then(Value::as_str),
        ) else {
            continue;
        };
        let (Ok(gain), Ok(offset)) = (i32::try_from(gain), i32::try_from(offset)) else {
            continue;
        };
        let settings = Settings {
            binning: binning.to_string(),
            readout_mode: Some(mode.to_string()),
            gain: Some(gain),
            offset: Some(offset),
        };
        match found.iter_mut().find(|(s, _)| *s == settings) {
            Some((_, filters)) => {
                if !filters.iter().any(|f| f == filter) {
                    filters.push(filter.to_string());
                }
            }
            None => found.push((settings, vec![filter.to_string()])),
        }
    }
    found.sort_by(|(a, _), (b, _)| a.cmp(b));
    found
}

/// The records of one train grouped by their settings, the groups in
/// settings order and each group's records in the order rp listed them.
fn groups(records: &[View]) -> Vec<(Settings, Vec<&View>)> {
    let mut groups: Vec<(Settings, Vec<&View>)> = Vec::new();
    for view in records {
        let settings = view.record.settings();
        match groups.iter_mut().find(|(s, _)| *s == settings) {
            Some((_, views)) => views.push(view),
            None => groups.push((settings, vec![view])),
        }
    }
    groups.sort_by(|(a, _), (b, _)| a.cmp(b));
    groups
}

/// What a delete answered, said above the trains.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Banner {
    Deleted(String),
    Refused(String),
}

/// The page, read through `client`: every train with a cover calibrator,
/// in configuration order, with its records, the form's menus, and the
/// settings the active goals name.
async fn load(client: &dyn FlatsClient) -> Result<Page, FlatsError> {
    let context = client.context().await?;
    let menus = Menus::from_context(&context);
    let mut sections = Vec::new();
    for train_id in train_ids(&context)? {
        let info = match client.train_info(&train_id).await {
            Ok(info) => info,
            Err(FlatsError::Tool(message)) => {
                sections.push(TrainSection {
                    train_id,
                    filters: None,
                    camera: None,
                    training: Err(message),
                });
                continue;
            }
            Err(other) => return Err(other),
        };
        if info.get("calibrator_id").is_none_or(Value::is_null) {
            continue;
        }
        let filters = wheel_filters(&info);
        let camera = camera_modes(client, &info).await;
        let training =
            match client.flat_training(&train_id).await {
                Ok(answer) => Ok(serde_json::from_value::<Training>(answer.clone()).map_err(
                    |e| FlatsError::Malformed(format!("get_flat_training answered {answer}: {e}")),
                )?),
                Err(FlatsError::Tool(message)) => Err(message),
                Err(other) => return Err(other),
            };
        sections.push(TrainSection {
            train_id,
            filters,
            camera,
            training,
        });
    }
    let goal_settings = match client.targets().await {
        Ok(targets) => goal_settings(&targets),
        Err(e) => {
            tracing::debug!(error = %e, "list_targets failed; the training form offers no goal picks");
            Vec::new()
        }
    };
    Ok(Page {
        sections,
        menus,
        goal_settings,
    })
}

// --- rendering -------------------------------------------------------------

/// The page's `#flats-page` fragment: the training's status card, the
/// banner, then the trains or the card that stands in for them.
async fn page_state(
    client: &dyn FlatsClient,
    banner: Option<&Banner>,
    status: Option<&Status>,
) -> Html {
    match load(client).await {
        Ok(page) => trains_markup(&page, banner, status),
        Err(err) => error_card(&err),
    }
}

fn banner_markup(banner: Option<&Banner>) -> Html {
    html! {
        @match banner {
            Some(Banner::Deleted(message)) => div class="banner ok" { span.dot {} span { (message) } },
            Some(Banner::Refused(message)) => div class="banner error" { span.dot {} span { (message) } },
            None => {}
        }
    }
}

fn trains_markup(page: &Page, banner: Option<&Banner>, status: Option<&Status>) -> Html {
    html! {
        div #flats-page {
            (training::card(status, None))
            (banner_markup(banner))
            @if page.sections.is_empty() {
                div.card.flats-empty {
                    p { "No optical train has a cover calibrator, so no train takes panel flats." }
                }
            }
            @for section in &page.sections {
                (train_markup(section, page))
            }
        }
    }
}

fn train_markup(section: &TrainSection, page: &Page) -> Html {
    let train_id = section.train_id.as_str();
    html! {
        section.card.flats-train data-train=(train_id) {
            h2 { "Train " (train_id) }
            @match &section.training {
                Err(message) => div class="banner error" { span.dot {} span { (message) } },
                Ok(training) => {
                    (camera_markup(training))
                    (training::picks(section, training, &page.goal_settings))
                    @let menus = training::menus_for(section.camera.as_ref(), &page.menus);
                    (training::form(
                        train_id,
                        section.filters.as_deref(),
                        &menus,
                        &training::Fill::fresh(
                            section.filters.as_deref(),
                            &menus,
                            training::preferred_mode(section.camera.as_ref(), training, &menus).as_deref(),
                            section.camera.is_some(),
                        ),
                    ))
                    @if training.records.is_empty() {
                        p.no-training {
                            "Train " (train_id) " has no flat training yet: train_flats records it."
                        }
                    }
                    @for (settings, views) in groups(&training.records) {
                        (group_markup(train_id, &settings, &views))
                    }
                }
            }
        }
    }
}

fn camera_markup(training: &Training) -> Html {
    html! {
        p.camera-line {
            @if let Some(camera) = &training.camera {
                "Camera " (camera.id) " · max ADU " (camera.max_adu) " · now in "
                (camera_settings_label(camera.readout_mode.as_deref(), camera.gain, camera.offset))
            } @else {
                "The camera could not be read ("
                (training.camera_error.as_deref().unwrap_or("no reason given"))
                "), so every status reads unknown."
            }
        }
    }
}

fn group_markup(train_id: &str, settings: &Settings, views: &[&View]) -> Html {
    let label = settings.label();
    let filters: Vec<&str> = views
        .iter()
        .map(|v| filter_label(v.record.filter.as_deref()))
        .collect();
    let records = if views.len() == 1 {
        "record"
    } else {
        "records"
    };
    let confirm_all = format!(
        "Delete train {train_id}'s {} flat-training {records} at {label} ({})? take_flats \
         refuses these filters at these settings until train_flats runs for them again.",
        views.len(),
        filters.join(", ")
    );
    html! {
        div.flats-group {
            div.group-head {
                h3 { (label) }
                (training::retrain_button(train_id, settings, views))
                button.delete-group type="button"
                    hx-post=(settings.delete_url(train_id, None))
                    hx-target="#flats-page" hx-swap="outerHTML"
                    hx-confirm=(confirm_all) { "Delete all" }
            }
            table.flat-records {
                thead {
                    tr {
                        th { "Filter" } th { "Exposure" } th { "Panel brightness" }
                        th { "Median ADU" } th { "Trained" } th { "Status" } th {}
                    }
                }
                tbody {
                    @for view in views {
                        (record_markup(train_id, settings, &label, view))
                    }
                }
            }
        }
    }
}

fn record_markup(train_id: &str, settings: &Settings, label: &str, view: &View) -> Html {
    let record = &view.record;
    let filter = filter_label(record.filter.as_deref());
    let confirm = format!(
        "Delete train {train_id}'s {filter} record at {label}? take_flats refuses {filter} at \
         these settings until train_flats runs for it again."
    );
    html! {
        tr.flat-record data-filter=[record.filter.as_deref()] {
            td.filter { (filter) }
            td.exposure { (record.duration) }
            td.brightness { (record.brightness) }
            td.median { (record.median_adu) }
            td.trained { (trained_label(&record.trained_at)) }
            td.status {
                (view.status)
                @if !view.stale.is_empty() {
                    span.stale { ": " (view.stale.join("; ")) }
                }
            }
            td.actions {
                button.delete-record type="button"
                    hx-post=(settings.delete_url(train_id, Some(record.filter.as_deref().unwrap_or(""))))
                    hx-target="#flats-page" hx-swap="outerHTML"
                    hx-confirm=(confirm) { "Delete" }
            }
        }
    }
}

/// The card that stands in for the trains when rp or the provider cannot
/// answer: down or unreachable, no `calibrator-flats` registered, or a
/// refusal for safety — the detail says which.
fn error_card(err: &FlatsError) -> Html {
    let message = match err {
        FlatsError::Unavailable(detail) => format!(
            "rp's flat-training tools are unavailable: {detail}. rp may be down or \
             unreachable, it may have no calibrator-flats registered in its plugins, or it \
             refused the call for safety; the detail says which."
        ),
        other => other.to_string(),
    };
    html! {
        div #flats-page.card {
            div class="banner error flats-unavailable" { span.dot {} span { (message) } }
            p {
                button.link type="button" hx-get="/flats"
                    hx-target="#flats-page" hx-swap="outerHTML" { "Retry" }
            }
        }
    }
}

// --- handlers --------------------------------------------------------------

/// Wrap a `#flats-page` fragment in the full page unless htmx asked.
fn respond(state: &AppState, fragment: &Html, headers: &HeaderMap) -> Response {
    if headers.contains_key("HX-Request") {
        fragment.clone().into_response()
    } else {
        layout_with_nav(TITLE, NavTab::Flats, &state.nav_links(headers), fragment).into_response()
    }
}

/// `GET /flats` — the page.
pub(crate) async fn page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let rp = state.rp();
    let status = rp.trainer.status();
    let fragment = page_state(rp.flats.as_ref(), None, status.as_ref()).await;
    respond(&state, &fragment, &headers)
}

/// A post the page itself did not send: `403` with the origin check's
/// reason (`docs/services/ui-htmx.md` "Security").
fn refuse_cross_site(headers: &HeaderMap) -> Option<Response> {
    rusty_photon_setup::origin::check(headers).err().map(|refused| {
        tracing::debug!(reason = %refused, "refused a cross-site post to the flat-training page");
        (StatusCode::FORBIDDEN, refused.to_string()).into_response()
    })
}

/// The delete query: the records' train and settings, a setting the
/// records do not name left out, and the one filter of a record's
/// **Delete**, empty for a filterless train's record.
#[derive(Debug, Deserialize)]
pub(crate) struct DeleteQuery {
    train_id: String,
    binning: String,
    readout_mode: Option<String>,
    gain: Option<i32>,
    offset: Option<i32>,
    filter: Option<String>,
}

impl DeleteQuery {
    fn settings(&self) -> Settings {
        Settings {
            binning: self.binning.clone(),
            readout_mode: self.readout_mode.clone(),
            gain: self.gain,
            offset: self.offset,
        }
    }

    /// `delete_flat_training`'s arguments: every setting named, `null`
    /// for one the query leaves out, and a record's filter as `filters`,
    /// `null` for a filterless train's record — a filter named `""` is
    /// none the store holds.
    fn args(&self) -> Map<String, Value> {
        let mut args = Map::new();
        args.insert("train_id".into(), json!(self.train_id));
        args.insert("binning".into(), json!(self.binning));
        args.insert("readout_mode".into(), json!(self.readout_mode));
        args.insert("gain".into(), json!(self.gain));
        args.insert("offset".into(), json!(self.offset));
        if let Some(filter) = &self.filter {
            let filter = (!filter.is_empty()).then_some(filter);
            args.insert("filters".into(), json!([filter]));
        }
        args
    }
}

/// The banner for a delete's answer: the train, the settings and each
/// filter whose record went.
fn deleted_banner(query: &DeleteQuery, answer: &Value) -> Banner {
    let filters: Vec<&str> =
        answer
            .get("deleted")
            .and_then(Value::as_array)
            .map_or_else(Vec::new, |deleted| {
                deleted
                    .iter()
                    .map(|record| filter_label(record.get("filter").and_then(Value::as_str)))
                    .collect()
            });
    Banner::Deleted(format!(
        "Deleted train {}'s flat training at {}: {}",
        query.train_id,
        query.settings().label(),
        filters.join(", ")
    ))
}

/// `POST /flats/delete` — `delete_flat_training`, then the refreshed page
/// saying what went or the provider's refusal.
pub(crate) async fn delete(
    State(state): State<AppState>,
    Query(query): Query<DeleteQuery>,
    headers: HeaderMap,
) -> Response {
    if let Some(refused) = refuse_cross_site(&headers) {
        return refused;
    }
    let rp = state.rp();
    let client = rp.flats.as_ref();
    let status = rp.trainer.status();
    let fragment = match client.delete_flat_training(query.args()).await {
        Ok(answer) => {
            page_state(
                client,
                Some(&deleted_banner(&query, &answer)),
                status.as_ref(),
            )
            .await
        }
        Err(FlatsError::Tool(message)) => {
            page_state(client, Some(&Banner::Refused(message)), status.as_ref()).await
        }
        Err(err) => error_card(&err),
    };
    respond(&state, &fragment, &headers)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::flats_client::MockFlatsClient;

    fn settings(mode: Option<&str>, gain: Option<i32>) -> Settings {
        Settings {
            binning: "1x1".into(),
            readout_mode: mode.map(str::to_owned),
            gain,
            offset: Some(30),
        }
    }

    #[test]
    fn a_label_names_every_setting_and_a_null_one_as_none() {
        assert_eq!(
            settings(None, Some(30)).label(),
            "1x1 · no readout mode · gain 30 · offset 30"
        );
        assert_eq!(
            settings(Some("High Gain Mode 16BIT"), None).label(),
            "1x1 · High Gain Mode 16BIT · no gain · offset 30"
        );
    }

    #[test]
    fn a_delete_url_leaves_out_a_null_setting_and_encodes_the_rest() {
        assert_eq!(
            settings(Some("High Gain Mode 16BIT"), None).delete_url("main", Some("H&a")),
            "/flats/delete?train_id=main&binning=1x1&readout_mode=High%20Gain%20Mode%2016BIT\
             &offset=30&filter=H%26a"
        );
        assert_eq!(
            settings(None, Some(30)).delete_url("main", None),
            "/flats/delete?train_id=main&binning=1x1&gain=30&offset=30"
        );
        assert_eq!(
            settings(None, Some(30)).delete_url("main", Some("")),
            "/flats/delete?train_id=main&binning=1x1&gain=30&offset=30&filter="
        );
    }

    #[test]
    fn an_empty_filter_asks_for_the_filterless_record_and_none_for_every_filter() {
        let query = |filter: Option<&str>| DeleteQuery {
            train_id: "main".into(),
            binning: "1x1".into(),
            readout_mode: None,
            gain: Some(30),
            offset: Some(30),
            filter: filter.map(str::to_owned),
        };
        assert_eq!(query(Some("")).args()["filters"], json!([null]));
        assert!(!query(None).args().contains_key("filters"));
    }

    #[test]
    fn the_groups_go_by_binning_then_settings_with_no_readout_mode_first() {
        let no_mode = settings(None, Some(30));
        let dso_0 = settings(Some("DSO"), Some(0));
        let dso_30 = settings(Some("DSO"), Some(30));
        let mut binned = settings(None, Some(30));
        binned.binning = "2x2".into();
        let mut sorted = vec![
            binned.clone(),
            dso_30.clone(),
            no_mode.clone(),
            dso_0.clone(),
        ];
        sorted.sort();
        assert_eq!(sorted, [no_mode, dso_0, dso_30, binned]);
    }

    #[test]
    fn a_trained_time_reads_to_the_minute_in_utc() {
        assert_eq!(
            trained_label("2026-12-18T22:24:38Z"),
            "2026-12-18 22:24 UTC"
        );
        assert_eq!(trained_label("yesterday"), "yesterday");
    }

    #[test]
    fn a_delete_query_names_every_setting_and_null_for_one_left_out() {
        let query: DeleteQuery =
            serde_json::from_value(json!({ "train_id": "main", "binning": "1x1", "gain": 30,
                                           "offset": 30, "filter": "B" }))
            .unwrap();
        assert_eq!(
            Value::Object(query.args()),
            json!({ "train_id": "main", "binning": "1x1", "readout_mode": null,
                    "gain": 30, "offset": 30, "filters": ["B"] })
        );
    }

    fn training(records: Value) -> Value {
        json!({ "train_id": "main", "camera": null,
                "camera_error": "get_camera_info: camera not connected: main-cam",
                "records": records })
    }

    fn view(filter: &str, mode: Option<&str>, status: &str, stale: &[&str]) -> Value {
        json!({ "record": { "train_id": "main", "filter": filter, "duration": "2s 381ms",
                            "brightness": 4096, "median_adu": 32768, "bin_x": 1, "bin_y": 1,
                            "gain": 30, "offset": 30, "readout_mode": mode, "max_adu": 65535,
                            "camera_id": "main-cam", "trained_at": "2026-12-18T22:24:38Z" },
                "status": status, "stale": stale, "reason": null })
    }

    /// A client whose rp lists `main` (with a cover calibrator) and `guide`
    /// (without), `main`'s training answered by `answer`.
    fn client(answer: Result<Value, String>) -> MockFlatsClient {
        let mut client = MockFlatsClient::new();
        client.expect_context().returning(|| {
            Ok(
                json!({ "trains": [{ "train_id": "main" }, { "train_id": "guide" }],
                       "binnings": ["1x1", "2x2"], "readout_modes": ["DSO", "HGM"] }),
            )
        });
        client.expect_train_info().returning(|train| {
            Ok(if train == "main" {
                json!({ "calibrator_id": "flat-panel", "filters": ["B", "G", "R", "L"] })
            } else {
                json!({ "calibrator_id": null, "filters": null })
            })
        });
        client
            .expect_flat_training()
            .returning(move |_| answer.clone().map_err(FlatsError::Tool));
        client.expect_targets().returning(|| Ok(Vec::new()));
        client
    }

    async fn render(client: MockFlatsClient) -> String {
        page_state(&client, None, None).await.into_string()
    }

    #[tokio::test]
    async fn a_train_without_a_cover_calibrator_is_not_listed() {
        let page = render(client(Ok(training(json!([]))))).await;
        assert!(page.contains(r#"data-train="main""#), "{page}");
        assert!(!page.contains(r#"data-train="guide""#), "{page}");
        assert!(
            page.contains("Train main has no flat training yet"),
            "{page}"
        );
    }

    #[tokio::test]
    async fn a_stale_record_names_each_changed_field() {
        let mut answer = training(json!([view(
            "B",
            Some("DSO"),
            "stale",
            &["max_adu changed from 65535 to 4095"]
        )]));
        answer["camera"] = json!({ "camera_id": "main-cam", "max_adu": 4095, "gain": 30,
                                   "offset": 30, "readout_mode": "DSO" });
        let page = render(client(Ok(answer))).await;
        assert!(
            page.contains(r#"<td class="status">stale<span class="stale">: max_adu changed from 65535 to 4095</span></td>"#),
            "{page}"
        );
        assert!(
            page.contains("Camera main-cam · max ADU 4095 · now in DSO · gain 30 · offset 30"),
            "{page}"
        );
    }

    #[tokio::test]
    async fn a_train_whose_training_is_refused_shows_the_refusal_in_its_section() {
        let page = render(client(Err("train 'main' has no camera".into()))).await;
        assert!(page.contains("train 'main' has no camera"), "{page}");
        assert!(!page.contains("flats-unavailable"), "{page}");
    }

    #[tokio::test]
    async fn an_unreachable_rp_renders_the_unavailable_card() {
        let mut client = MockFlatsClient::new();
        client
            .expect_context()
            .returning(|| Err(FlatsError::Unavailable("connection refused".into())));
        let page = render(client).await;
        assert!(page.contains("flats-unavailable"), "{page}");
        assert!(page.contains("connection refused"), "{page}");
        assert!(page.contains("no calibrator-flats registered"), "{page}");
    }

    #[tokio::test]
    async fn a_malformed_training_answer_renders_the_error_card() {
        let page = render(client(Ok(json!({ "records": "none" })))).await;
        assert!(page.contains("malformed rp response"), "{page}");
    }

    #[tokio::test]
    async fn a_delete_answers_the_refreshed_page_with_the_filters_that_went() {
        let mut client = client(Ok(training(json!([view(
            "G",
            Some("DSO"),
            "unknown",
            &[]
        )]))));
        client
            .expect_delete_flat_training()
            .withf(|args| args["filters"] == json!(["B"]) && args["readout_mode"] == json!("DSO"))
            .returning(|_| Ok(json!({ "deleted": [{ "filter": "B" }] })));
        let state = AppState::with_rp_api(Arc::new(crate::rp_client::MockRpApi::new()))
            .with_flats_client(Arc::new(client));
        let query = DeleteQuery {
            train_id: "main".into(),
            binning: "1x1".into(),
            readout_mode: Some("DSO".into()),
            gain: Some(30),
            offset: Some(30),
            filter: Some("B".into()),
        };
        let mut headers = HeaderMap::new();
        headers.insert("HX-Request", axum::http::HeaderValue::from_static("true"));
        headers.insert(
            "Sec-Fetch-Site",
            axum::http::HeaderValue::from_static("same-origin"),
        );
        let response = delete(State(state), Query(query), headers).await;
        // The page swaps its new state in under its own address.
        assert!(response.headers().get("HX-Push-Url").is_none());
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let page = String::from_utf8(body.to_vec()).unwrap();
        assert!(
            page.contains(
                "Deleted train main's flat training at 1x1 · DSO · gain 30 · offset 30: B"
            ),
            "{page}"
        );
        assert!(page.contains(r#"data-filter="G""#), "{page}");
    }

    #[tokio::test]
    async fn a_delete_from_another_site_is_refused_and_deletes_nothing() {
        // No delete expectation: a call would panic the mock.
        let state = AppState::with_rp_api(Arc::new(crate::rp_client::MockRpApi::new()))
            .with_flats_client(Arc::new(MockFlatsClient::new()));
        let query = DeleteQuery {
            train_id: "main".into(),
            binning: "1x1".into(),
            readout_mode: None,
            gain: None,
            offset: None,
            filter: None,
        };
        let mut headers = HeaderMap::new();
        headers.insert(
            "Sec-Fetch-Site",
            axum::http::HeaderValue::from_static("cross-site"),
        );
        let response = delete(State(state), Query(query), headers).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    fn target(active: bool, goals: Value) -> Value {
        json!({ "slug": "m-31", "active": active, "goals": goals })
    }

    #[test]
    fn goal_settings_gather_each_named_setting_and_its_filters() {
        let goal = |filter: &str, mode: &str, gain: i64| {
            json!({ "filter": filter, "binning": "1x1", "readout_mode": mode,
                    "gain": gain, "offset": 30, "exposure_duration": "1m", "desired_count": 10 })
        };
        let targets = [
            target(
                true,
                json!([
                    goal("L", "HGM", 56),
                    goal("R", "HGM", 56),
                    goal("L", "DSO", 30)
                ]),
            ),
            target(true, json!([goal("R", "HGM", 56), goal("B", "HGM", 56)])),
            // Unset settings name nothing to train at; paused targets are left out.
            target(
                true,
                json!([{ "filter": "H", "binning": "1x1", "readout_mode": null,
                                   "gain": null, "offset": null }]),
            ),
            target(false, json!([goal("S", "HGM", 0)])),
        ];
        let found = goal_settings(&targets);
        let labels: Vec<(String, Vec<String>)> = found
            .iter()
            .map(|(settings, filters)| (settings.label(), filters.clone()))
            .collect();
        assert_eq!(
            labels,
            [
                (
                    "1x1 · DSO · gain 30 · offset 30".to_string(),
                    vec!["L".to_string()]
                ),
                (
                    "1x1 · HGM · gain 56 · offset 30".to_string(),
                    vec!["L".to_string(), "R".to_string(), "B".to_string()]
                ),
            ]
        );
    }

    #[tokio::test]
    async fn a_pick_counts_the_filters_the_train_has_no_record_of() {
        let mut client = MockFlatsClient::new();
        client.expect_context().returning(|| {
            Ok(
                json!({ "trains": [{ "train_id": "main" }], "binnings": ["1x1"],
                       "readout_modes": ["DSO"] }),
            )
        });
        client
            .expect_train_info()
            .returning(|_| Ok(json!({ "calibrator_id": "flat-panel", "filters": ["L", "R"] })));
        client
            .expect_flat_training()
            .returning(|_| Ok(training(json!([view("L", Some("DSO"), "unknown", &[])]))));
        client.expect_targets().returning(|| {
            Ok(vec![target(true, json!([
                { "filter": "L", "binning": "1x1", "readout_mode": "DSO", "gain": 30, "offset": 30 },
                { "filter": "R", "binning": "1x1", "readout_mode": "DSO", "gain": 30, "offset": 30 }
            ]))])
        });
        let page = render(client).await;
        assert!(
            page.contains("1x1 · DSO · gain 30 · offset 30: L, R (1 of 2 untrained)"),
            "{page}"
        );
    }

    #[tokio::test]
    async fn a_pick_counts_a_filter_whose_record_is_stale_as_untrained() {
        let mut client = MockFlatsClient::new();
        client.expect_context().returning(|| {
            Ok(
                json!({ "trains": [{ "train_id": "main" }], "binnings": ["1x1"],
                       "readout_modes": ["DSO"] }),
            )
        });
        client
            .expect_train_info()
            .returning(|_| Ok(json!({ "calibrator_id": "flat-panel", "filters": ["L", "R"] })));
        client.expect_flat_training().returning(|_| {
            Ok(training(json!([
                view("L", Some("DSO"), "trained", &[]),
                view(
                    "R",
                    Some("DSO"),
                    "stale",
                    &["max_adu changed from 65535 to 4095"]
                )
            ])))
        });
        client.expect_targets().returning(|| {
            Ok(vec![target(true, json!([
                { "filter": "L", "binning": "1x1", "readout_mode": "DSO", "gain": 30, "offset": 30 },
                { "filter": "R", "binning": "1x1", "readout_mode": "DSO", "gain": 30, "offset": 30 }
            ]))])
        });
        let page = render(client).await;
        assert!(
            page.contains("1x1 · DSO · gain 30 · offset 30: L, R (1 of 2 untrained)"),
            "{page}"
        );
    }

    #[tokio::test]
    async fn a_readable_cameras_form_offers_its_own_modes_at_the_one_it_is_in() {
        let mut client = MockFlatsClient::new();
        client.expect_context().returning(|| {
            Ok(
                json!({ "trains": [{ "train_id": "main" }], "binnings": ["1x1"],
                       "readout_modes": ["DSO", "HGM"] }),
            )
        });
        client.expect_train_info().returning(|_| {
            Ok(json!({ "calibrator_id": "flat-panel", "camera_id": "main-cam", "filters": ["L"] }))
        });
        client
            .expect_camera_info()
            .withf(|camera| camera == "main-cam")
            .returning(|_| {
                Ok(json!({ "readout_modes": ["Default", "Fast"], "readout_mode_name": "Fast" }))
            });
        client
            .expect_flat_training()
            .returning(|_| Ok(training(json!([]))));
        client.expect_targets().returning(|| Ok(Vec::new()));
        let page = render(client).await;
        assert!(
            page.contains(r#"<option value="Fast" selected>Fast</option>"#),
            "{page}"
        );
        assert!(!page.contains(r#"value="DSO""#), "{page}");
    }

    #[tokio::test]
    async fn a_pick_names_only_the_filters_the_trains_wheel_holds() {
        let mut client = MockFlatsClient::new();
        client.expect_context().returning(|| {
            Ok(
                json!({ "trains": [{ "train_id": "main" }], "binnings": ["1x1"],
                       "readout_modes": ["DSO"] }),
            )
        });
        client
            .expect_train_info()
            .returning(|_| Ok(json!({ "calibrator_id": "flat-panel", "filters": ["L"] })));
        client
            .expect_flat_training()
            .returning(|_| Ok(training(json!([]))));
        client.expect_targets().returning(|| {
            Ok(vec![target(true, json!([
                { "filter": "L", "binning": "1x1", "readout_mode": "DSO", "gain": 30, "offset": 30 },
                { "filter": "R", "binning": "1x1", "readout_mode": "DSO", "gain": 30, "offset": 30 },
                { "filter": "B", "binning": "1x1", "readout_mode": "HGM", "gain": 56, "offset": 30 }
            ]))])
        });
        let page = render(client).await;
        assert!(
            page.contains("1x1 · DSO · gain 30 · offset 30: L (1 of 1 untrained)"),
            "{page}"
        );
        assert!(!page.contains("HGM · gain 56"), "{page}");
    }
}
