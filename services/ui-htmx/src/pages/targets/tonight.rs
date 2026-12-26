//! The targets list's night (`docs/services/ui-htmx.md` § The inbox page):
//! `get_night`'s answer, read leniently (rp.md § The Night), each row's
//! Tonight cell, the Moon's marks on goal lines, and what tonight gives the
//! list's order and its **Up tonight** chip.
//!
//! Every time is drawn in UTC in a `<time>` element whose `datetime` carries
//! it, for `nav.js` to write the browser's time of day over.

use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use maud::{html, Html};
use serde_json::Value;

/// How far apart `get_night` samples the night: a span holds through its
/// last step, until the next.
const STEP: Duration = Duration::from_mins(5);

/// A span of the night, its ends the first and the last step it holds at,
/// as `get_night` reports them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Span {
    pub(super) from: SystemTime,
    pub(super) until: SystemTime,
}

impl Span {
    fn parse(value: &Value) -> Option<Self> {
        Some(Self {
            from: instant(value.get("from")?)?,
            until: instant(value.get("until")?)?,
        })
    }

    fn length(self) -> Duration {
        self.until.duration_since(self.from).unwrap_or_default()
    }
}

/// The night `get_night` answers: its sunset, darkness and sunrise, and
/// each target's night, by slug.
#[derive(Debug, Clone, Default)]
pub(super) struct Night {
    sunset: Option<SystemTime>,
    dark_from: Option<SystemTime>,
    dark_until: Option<SystemTime>,
    sunrise: Option<SystemTime>,
    targets: HashMap<String, TargetNight>,
}

/// One target's night.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct TargetNight {
    /// The spans it stands at or above its floor in the dark, in time order.
    pub(super) windows: Vec<Span>,
    /// The step it stands highest, and its altitude then.
    transit: Option<SystemTime>,
    /// Its least separation from the Moon while the Moon is up during its
    /// windows; `None` when the Moon is down throughout.
    moon_separation: Option<f64>,
    /// The spans the Moon holds back every goal it has left.
    moon_held: Vec<Span>,
    /// Each goal's held spans, index-aligned with its goals.
    goals: Vec<Vec<Span>>,
}

impl Night {
    /// `get_night`'s answer; a field that does not parse reads as absent.
    pub(super) fn parse(value: &Value) -> Self {
        let at = |field: &str| value.get(field).and_then(instant);
        let targets = value
            .get("targets")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|entry| {
                let slug = entry.get("slug")?.as_str()?.to_string();
                Some((slug, TargetNight::parse(entry)))
            })
            .collect();
        Self {
            sunset: at("sunset"),
            dark_from: at("dark_from"),
            dark_until: at("dark_until"),
            sunrise: at("sunrise"),
            targets,
        }
    }

    /// The night of the target `slug`, when `get_night` named it.
    pub(super) fn of(&self, slug: &str) -> Option<&TargetNight> {
        self.targets.get(slug)
    }

    /// What the bar spans: sunset to sunrise, or the dark where the Sun
    /// does not set or rise within the night.
    fn extent(&self) -> Option<Span> {
        let span = match (self.sunset, self.sunrise) {
            (Some(from), Some(until)) => Span { from, until },
            _ => Span {
                from: self.dark_from?,
                until: self.dark_until?,
            },
        };
        (span.until > span.from).then_some(span)
    }
}

impl TargetNight {
    fn parse(entry: &Value) -> Self {
        let spans = |value: Option<&Value>| -> Vec<Span> {
            value
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Span::parse)
                .collect()
        };
        Self {
            windows: spans(entry.get("windows")),
            transit: entry
                .get("transit")
                .and_then(|transit| transit.get("at"))
                .and_then(instant),
            moon_separation: entry.get("moon_separation_degrees").and_then(Value::as_f64),
            moon_held: spans(entry.get("moon_held")),
            goals: entry
                .get("goals")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|goal| spans(goal.get("moon_held")))
                .collect(),
        }
    }

    /// Where tonight's order puts the target, before its name: by when the
    /// window that counts opens, the one open at `now` or the next to open
    /// (`0`); then a target whose windows have all closed (`1`); then one
    /// with no window (`2`). A window is open through its last step, as its
    /// bar draws it. A complete target goes after them all, which the caller
    /// decides.
    pub(super) fn rank(&self, now: SystemTime) -> (u8, Option<SystemTime>) {
        if self.windows.is_empty() {
            return (2, None);
        }
        self.windows
            .iter()
            .find(|window| step_after(window.until) > now)
            .map_or((1, None), |window| (0, Some(window.from)))
    }

    /// How the Moon holds back the goal at `index` tonight, for its longest
    /// held span; `None` when it holds the goal at no step.
    pub(super) fn goal_held(&self, index: usize) -> Option<Held> {
        let held = self.goals.get(index)?;
        let longest = held.iter().copied().reduce(|longest, span| {
            if span.length() > longest.length() {
                span
            } else {
                longest
            }
        })?;
        if *held == self.windows {
            return Some(Held::Whole);
        }
        if self
            .windows
            .iter()
            .any(|window| window.from == longest.from)
        {
            Some(Held::To(longest.until))
        } else if self
            .windows
            .iter()
            .any(|window| window.until == longest.until)
        {
            Some(Held::From(longest.from))
        } else {
            Some(Held::Between(longest))
        }
    }
}

/// How the Moon holds back a goal, as its line says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Held {
    /// For the whole of the target's windows: "☾ held".
    Whole,
    /// From a window's opening to the time: "☾ held to 01:40".
    To(SystemTime),
    /// From the time to a window's close: "☾ held from 23:10".
    From(SystemTime),
    /// Between the span's ends: "☾ held 23:10–01:40".
    Between(Span),
}

/// The Moon's mark on a goal's line.
pub(super) fn held_mark(held: Held) -> Html {
    html! {
        span.goal-moon {
            "☾ held"
            @match held {
                Held::Whole => {},
                Held::To(until) => { " to " (clock(until)) },
                Held::From(from) => { " from " (clock(from)) },
                Held::Between(span) => { " " (clock(span.from)) "–" (clock(span.until)) },
            }
        }
    }
}

/// A row's Tonight cell: the bar of the night with the target's windows,
/// the Moon's holds, its transit and the time of the draw, and the windows'
/// times and the Moon under it. Empty without the night, or for a target
/// the night does not name.
pub(super) fn cell(night: Option<&Night>, slug: &str, now: SystemTime) -> Html {
    let Some((night, target)) = night.and_then(|night| Some((night, night.of(slug)?))) else {
        return html! { div.row-tonight {} };
    };
    html! {
        div.row-tonight {
            @if let Some(extent) = night.extent() {
                div.night-bar aria-hidden="true" {
                    @if let Some(dark_from) = night.dark_from {
                        (bar_span("twilight", extent, Span { from: extent.from, until: dark_from }))
                    }
                    @if let Some(dark_until) = night.dark_until {
                        (bar_span("twilight", extent, Span { from: step_after(dark_until), until: extent.until }))
                    }
                    @for window in &target.windows {
                        (bar_span("window", extent, through_step(*window)))
                    }
                    @for held in &target.moon_held {
                        (bar_span("held", extent, through_step(*held)))
                    }
                    @if let Some(transit) = target.transit.filter(|at| within(extent, *at)) {
                        (bar_mark("transit", extent, transit))
                    }
                    @if within(extent, now) {
                        (bar_mark("now", extent, now))
                    }
                }
            }
            div.night-text {
                @if target.windows.is_empty() {
                    "Not up tonight"
                } @else {
                    @for (index, window) in target.windows.iter().enumerate() {
                        @if index > 0 { ", " }
                        (clock(window.from)) "–" (clock(window.until))
                    }
                    " · "
                    @match target.moon_separation {
                        Some(separation) => { (format!("☾ {separation:.0}°")) },
                        None => "☾ down",
                    }
                }
            }
        }
    }
}

/// `span` as the bar draws it: through its last step, until the next.
fn through_step(span: Span) -> Span {
    Span {
        from: span.from,
        until: step_after(span.until),
    }
}

/// The step after the one at `at`.
fn step_after(at: SystemTime) -> SystemTime {
    at.checked_add(STEP).unwrap_or(at)
}

/// A span of the bar, placed by its share of the night.
fn bar_span(class: &str, extent: Span, span: Span) -> Html {
    let left = share(extent, span.from);
    let width = (share(extent, span.until) - left).max(0.0);
    html! {
        span class=(class) style=(format!("left: {left:.2}%; width: {width:.2}%")) {}
    }
}

/// A mark on the bar at `at`.
fn bar_mark(class: &str, extent: Span, at: SystemTime) -> Html {
    html! {
        span class=(class) style=(format!("left: {:.2}%", share(extent, at))) {}
    }
}

/// Where `at` falls in `extent`, in percent, held to the bar.
fn share(extent: Span, at: SystemTime) -> f64 {
    let whole = extent.length().as_secs_f64();
    let into = at
        .duration_since(extent.from)
        .map_or(0.0, |into| into.as_secs_f64());
    (into / whole * 100.0).clamp(0.0, 100.0)
}

fn within(extent: Span, at: SystemTime) -> bool {
    extent.from <= at && at <= extent.until
}

/// `at` as a `<time>` element: its `datetime` the instant in UTC, its text
/// the UTC time of day (`01:40`), which `nav.js` writes the browser's over.
pub(super) fn clock(at: SystemTime) -> Html {
    let seconds = at.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    html! {
        time datetime=(humantime::format_rfc3339_seconds(at)) {
            (format!("{:02}:{:02}", seconds / 3600 % 24, seconds / 60 % 60))
        }
    }
}

/// An RFC 3339 instant.
fn instant(value: &Value) -> Option<SystemTime> {
    humantime::parse_rfc3339_weak(value.as_str()?).ok()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use serde_json::json;

    use super::*;

    fn at(text: &str) -> SystemTime {
        humantime::parse_rfc3339(text).unwrap()
    }

    fn span(from: &str, until: &str) -> Span {
        Span {
            from: at(from),
            until: at(until),
        }
    }

    fn night() -> Night {
        Night::parse(&json!({
            "night": "2026-12-24",
            "sunset": "2026-12-25T00:00:00Z",
            "dark_from": "2026-12-25T01:00:00Z",
            "dark_until": "2026-12-25T11:00:00Z",
            "sunrise": "2026-12-25T12:00:00Z",
            "moon": {"illumination_fraction": 0.99, "up": []},
            "targets": [
                {
                    "slug": "m-31", "active": true, "floor_degrees": 30.0,
                    "windows": [{"from": "2026-12-25T01:00:00Z", "until": "2026-12-25T06:00:00Z"}],
                    "transit": {"at": "2026-12-25T03:00:00Z", "altitude_degrees": 80.0},
                    "moon_separation_degrees": 29.4,
                    "moon_held": [{"from": "2026-12-25T01:00:00Z", "until": "2026-12-25T02:00:00Z"}],
                    "goals": [{"moon_held": []}]
                },
                {
                    "slug": "low", "active": false, "floor_degrees": 30.0,
                    "windows": [], "transit": {"at": "2026-12-24T20:00:00Z", "altitude_degrees": 10.0},
                    "moon_separation_degrees": null, "moon_held": [], "goals": []
                }
            ]
        }))
    }

    #[test]
    fn the_cell_draws_the_windows_times_and_the_moon() {
        let html = cell(Some(&night()), "m-31", at("2026-12-25T02:00:00Z")).into_string();
        assert!(
            html.contains(r#"<time datetime="2026-12-25T01:00:00Z">01:00</time>–<time datetime="2026-12-25T06:00:00Z">06:00</time> · ☾ 29°"#),
            "{html}"
        );
        // The window from 1/12 of the night through its last step at
        // 6/12, its first hour held through its last step, the transit at
        // 3/12 and the draw at 2/12.
        assert!(
            html.contains(r#"class="window" style="left: 8.33%; width: 42.36%""#),
            "{html}"
        );
        assert!(
            html.contains(r#"class="held" style="left: 8.33%; width: 9.03%""#),
            "{html}"
        );
        // The dark ends with its last step at 11/12.
        assert!(
            html.contains(r#"class="twilight" style="left: 92.36%; width: 7.64%""#),
            "{html}"
        );
        assert!(
            html.contains(r#"class="transit" style="left: 25.00%""#),
            "{html}"
        );
        assert!(
            html.contains(r#"class="now" style="left: 16.67%""#),
            "{html}"
        );
        assert_eq!(html.matches(r#"class="twilight""#).count(), 2, "{html}");
    }

    #[test]
    fn a_target_with_no_window_is_not_up_tonight_and_its_daylight_transit_is_not_drawn() {
        let html = cell(Some(&night()), "low", at("2026-12-25T13:00:00Z")).into_string();
        assert!(html.contains("Not up tonight"), "{html}");
        assert!(!html.contains("transit"), "{html}");
        // The draw after sunrise falls outside the bar.
        assert!(!html.contains(r#"class="now""#), "{html}");
    }

    #[test]
    fn the_moon_down_throughout_reads_down() {
        let mut night = night();
        night.targets.get_mut("m-31").unwrap().moon_separation = None;
        let html = cell(Some(&night), "m-31", at("2026-12-25T02:00:00Z")).into_string();
        assert!(html.contains(" · ☾ down"), "{html}");
    }

    #[test]
    fn without_the_night_or_the_target_the_cell_is_empty() {
        assert_eq!(
            cell(None, "m-31", at("2026-12-25T02:00:00Z")).into_string(),
            r#"<div class="row-tonight"></div>"#
        );
        assert_eq!(
            cell(Some(&night()), "unknown", at("2026-12-25T02:00:00Z")).into_string(),
            r#"<div class="row-tonight"></div>"#
        );
    }

    #[test]
    fn two_windows_are_listed_in_time_order() {
        let mut night = night();
        night.targets.get_mut("m-31").unwrap().windows = vec![
            span("2026-12-25T01:00:00Z", "2026-12-25T02:00:00Z"),
            span("2026-12-25T08:00:00Z", "2026-12-25T11:00:00Z"),
        ];
        let html = cell(Some(&night), "m-31", at("2026-12-25T02:00:00Z")).into_string();
        assert!(html.contains(">02:00</time>, <time"), "{html}");
    }

    #[test]
    fn a_goal_held_says_for_which_part_of_the_windows() {
        let windows = vec![
            span("2026-12-25T01:00:00Z", "2026-12-25T04:00:00Z"),
            span("2026-12-25T07:00:00Z", "2026-12-25T10:00:00Z"),
        ];
        let target = |held: Vec<Span>| TargetNight {
            windows: windows.clone(),
            goals: vec![held],
            ..TargetNight::default()
        };
        assert_eq!(target(vec![]).goal_held(0), None);
        assert_eq!(target(windows.clone()).goal_held(0), Some(Held::Whole));
        assert_eq!(
            target(vec![span("2026-12-25T01:00:00Z", "2026-12-25T02:00:00Z")]).goal_held(0),
            Some(Held::To(at("2026-12-25T02:00:00Z")))
        );
        assert_eq!(
            target(vec![span("2026-12-25T09:00:00Z", "2026-12-25T10:00:00Z")]).goal_held(0),
            Some(Held::From(at("2026-12-25T09:00:00Z")))
        );
        // The longest span speaks, the first of two that tie: two hours
        // to the first window's close.
        assert_eq!(
            target(vec![
                span("2026-12-25T02:00:00Z", "2026-12-25T04:00:00Z"),
                span("2026-12-25T07:30:00Z", "2026-12-25T09:30:00Z"),
                span("2026-12-25T09:45:00Z", "2026-12-25T10:00:00Z"),
            ])
            .goal_held(0),
            Some(Held::From(at("2026-12-25T02:00:00Z")))
        );
        assert_eq!(
            target(vec![span("2026-12-25T07:30:00Z", "2026-12-25T09:30:00Z")]).goal_held(0),
            Some(Held::Between(span(
                "2026-12-25T07:30:00Z",
                "2026-12-25T09:30:00Z"
            )))
        );
        assert_eq!(target(vec![]).goal_held(3), None);
    }

    #[test]
    fn the_held_mark_writes_its_times_for_the_browser() {
        assert_eq!(
            held_mark(Held::Whole).into_string(),
            r#"<span class="goal-moon">☾ held</span>"#
        );
        assert_eq!(
            held_mark(Held::To(at("2026-12-25T01:40:00Z"))).into_string(),
            r#"<span class="goal-moon">☾ held to <time datetime="2026-12-25T01:40:00Z">01:40</time></span>"#
        );
        assert!(held_mark(Held::From(at("2026-12-25T23:10:00Z")))
            .into_string()
            .contains("☾ held from <time"));
        assert!(held_mark(Held::Between(span(
            "2026-12-25T23:10:00Z",
            "2026-12-26T01:40:00Z"
        )))
        .into_string()
        .contains(">23:10</time>–<time"));
    }

    #[test]
    fn tonights_rank_puts_the_window_that_counts_first() {
        let target = TargetNight {
            windows: vec![
                span("2026-12-25T01:00:00Z", "2026-12-25T03:00:00Z"),
                span("2026-12-25T07:00:00Z", "2026-12-25T10:00:00Z"),
            ],
            ..TargetNight::default()
        };
        // Open at the draw: its own opening.
        assert_eq!(
            target.rank(at("2026-12-25T02:00:00Z")),
            (0, Some(at("2026-12-25T01:00:00Z")))
        );
        // Between the windows: the next to open.
        assert_eq!(
            target.rank(at("2026-12-25T05:00:00Z")),
            (0, Some(at("2026-12-25T07:00:00Z")))
        );
        // Within the first window's last step, which its bar still draws.
        assert_eq!(
            target.rank(at("2026-12-25T03:03:00Z")),
            (0, Some(at("2026-12-25T01:00:00Z")))
        );
        // Past it, the next to open.
        assert_eq!(
            target.rank(at("2026-12-25T03:05:00Z")),
            (0, Some(at("2026-12-25T07:00:00Z")))
        );
        // After both.
        assert_eq!(target.rank(at("2026-12-25T11:00:00Z")), (1, None));
        assert_eq!(
            TargetNight::default().rank(at("2026-12-25T02:00:00Z")),
            (2, None)
        );
    }

    #[test]
    fn a_field_that_does_not_parse_reads_as_absent() {
        let night = Night::parse(&json!({
            "sunset": "not a time", "sunrise": null,
            "dark_from": "2026-12-25T01:00:00Z", "dark_until": "2026-12-25T11:00:00Z",
            "targets": [{"slug": "m-31", "windows": [{"from": "x"}], "transit": null}, {"windows": []}]
        }));
        assert_eq!(night.sunset, None);
        // The bar spans the dark where the Sun does not set within the night.
        assert_eq!(
            night.extent(),
            Some(span("2026-12-25T01:00:00Z", "2026-12-25T11:00:00Z"))
        );
        assert_eq!(night.of("m-31"), Some(&TargetNight::default()));
        assert_eq!(night.targets.len(), 1);
    }
}
