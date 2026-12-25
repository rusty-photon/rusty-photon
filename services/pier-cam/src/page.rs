//! The page (docs/services/pier-cam.md § The page).
//!
//! The latest frame with its facts and the state, refreshed every
//! `capture.interval`; tonight's frames played as a flip-book at
//! `video.fps`; and each kept night's video, with a link to download it.
//! The page is rendered here, its stylesheet and its script inlined, so it
//! is one request and needs nothing from elsewhere: the rig may have no
//! Internet. The script, plain JavaScript with nothing built for the
//! browser, fetches the latest frame's panel again every interval, plays
//! the flip-book from the previews it fetches ahead of the play head and
//! holds in memory, and shows each time in the browser's time zone, where
//! the markup gives it in UTC. The panel names the night the clock holds
//! and the newest night with a video, so a page left open follows the
//! night: its flip-book moves to the clock's night, and a video made since
//! the page loaded joins the nights, in the markup of [`video_entry`], which
//! the page carries as a template. Every link is relative, so the page also
//! works behind a proxy that serves it under a path of its own.

use std::time::Duration;

use jiff::civil::Date;
use jiff::Timestamp;
use maud::{display, html, Html, DOCTYPE};

use crate::nights::NightSummary;
use crate::status::{State, Status};

/// The page's stylesheet.
const STYLESHEET: &str = include_str!("../assets/page.css");
/// The page's script: the latest frame's refresh, the flip-book, and the
/// nights' videos made while the page is open.
const SCRIPT: &str = include_str!("../assets/page.js");

/// The fragment the page fetches again every interval: the latest frame's
/// panel ([`latest_panel`]), relative to the page.
pub const LATEST_PANEL: &str = "page/latest";

/// The placeholders of the nights' template, which the script replaces
/// with a night's date and its video's size.
const NIGHT_PLACEHOLDER: &str = "{night}";
const SIZE_PLACEHOLDER: &str = "{size}";

/// What the page takes from the configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageSettings {
    /// `capture.interval`: how often the latest frame's panel and tonight's
    /// frames are fetched again.
    pub interval: Duration,
    /// `video.fps`: the flip-book's frames a second, the video's.
    pub fps: u32,
}

/// The page: the latest frame's panel, tonight's flip-book, and the nights'
/// videos. `latest` is the version of `latest.jpg`, when there is one.
#[must_use]
pub fn page(
    status: &Status,
    latest: Option<&str>,
    nights: &[NightSummary],
    settings: PageSettings,
) -> Html {
    let interval_ms = settings.interval.as_millis();
    let newest_video = nights
        .iter()
        .find(|night| night.video)
        .map(|night| night.night);
    html! {
        (DOCTYPE)
        html lang="en" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                title { "pier-cam" }
                style { (Html::from_already_escaped_const(STYLESHEET)) }
            }
            body {
                header {
                    span.title { "pier-cam" }
                    a href="setup" { "Setup" }
                }
                main {
                    section #latest data-src=(LATEST_PANEL) data-interval-ms=(interval_ms) {
                        (latest_panel(status, latest, newest_video))
                    }
                    (tonight(status, settings.fps))
                    (videos(nights))
                }
                script { (Html::from_already_escaped_const(SCRIPT)) }
            }
        }
    }
}

/// The latest frame's panel.
///
/// The state, the night, and the latest frame with its time, exposure,
/// gain and mean. `latest` is the version of `latest.jpg`, which names the
/// image so a browser fetches it again only once it has changed. Its root
/// names, for the script, the night the clock holds and `newest_video`, the
/// newest night with a video, each empty when there is none.
#[must_use]
pub fn latest_panel(status: &Status, latest: Option<&str>, newest_video: Option<Date>) -> Html {
    let night = status
        .window
        .map_or_else(String::new, |window| window.night.to_string());
    let newest_video = newest_video.map_or_else(String::new, |night| night.to_string());
    html! {
        div.panel data-night=(night) data-newest-video=(newest_video) {
            (panel_body(status, latest))
        }
    }
}

/// What the panel shows.
fn panel_body(status: &Status, latest: Option<&str>) -> Html {
    html! {
        h2 { "Latest frame" }
        p.state data-state=(state_name(status.state)) {
            strong { (state_text(status.state)) }
            @if let Some(night) = status.encoding {
                span.encoding { " · making the video of " (display(night)) }
            }
        }
        @if let Some(window) = status.window {
            p.dim {
                "Night of " (display(window.night)) ": dusk " (clock(window.dusk))
                ", dawn " (clock(window.dawn))
            }
        }
        @if let Some(on) = status.power {
            p.dim { "Camera power " (if on { "on" } else { "off" }) }
        }
        @if let Some(version) = latest {
            @let src = format!("api/latest.jpg?v={version}");
            a href=(src) { img.frame src=(src) alt="The latest frame"; }
        } @else {
            p.dim { "No frame yet." }
        }
        @if let Some(frame) = &status.last_frame {
            dl.facts {
                div { dt { "Time" } dd { (clock(frame.time)) } }
                div { dt { "Exposure" } dd { (exposure(frame.setting.exposure)) } }
                div { dt { "Gain" } dd { (gain(frame.setting.gain)) } }
                div { dt { "Mean, of full scale" } dd { (mean(frame.mean)) } }
            }
            @if frame.file.is_none() {
                p.dim.unwritten {
                    "This frame was measured and not written (below the free-disk floor, or its write failed): the image is the last frame written."
                }
            }
        }
    }
}

/// Tonight's flip-book: the night the clock holds, played by the script.
/// It is there with no night too, hidden, so the script can show it once
/// the clock holds one.
fn tonight(status: &Status, fps: u32) -> Html {
    let night = status
        .window
        .map_or_else(String::new, |window| window.night.to_string());
    html! {
        section #tonight {
            h2 { "Tonight" }
            div #flipbook hidden[night.is_empty()] data-night=(night) data-fps=(fps) {
                img.frame alt="Tonight's frames, played in order";
                div.controls {
                    button.play type="button" { "Play" }
                    button.pause type="button" { "Pause" }
                    input.position type="range" min="0" max="0" value="0"
                        aria-label="The frame shown";
                }
                p.dim { span.where {} " " span.loaded {} }
            }
            p #no-night .dim hidden[!night.is_empty()] {
                "No night in reach has both a sunset and a sunrise."
            }
        }
    }
}

/// Each kept night with a video, newest first, and the template the script
/// makes the entry of a video made since the page loaded from.
fn videos(nights: &[NightSummary]) -> Html {
    let made: Vec<(String, u64)> = nights
        .iter()
        .filter_map(|night| Some((night.night.to_string(), night.video_bytes?)))
        .collect();
    html! {
        section #nights {
            h2 { "Nights" }
            div.videos {
                @for (night, bytes) in &made {
                    (video_entry(night, &size(*bytes)))
                }
            }
            p.none.dim hidden[!made.is_empty()] {
                "No video yet: a night's video is made at its dawn."
            }
            template #night-video { (video_entry(NIGHT_PLACEHOLDER, SIZE_PLACEHOLDER)) }
        }
    }
}

/// A night's entry among the nights: its video, the video's size, and a
/// link to download it.
fn video_entry(night: &str, size: &str) -> Html {
    let src = format!("api/nights/{night}/video");
    html! {
        article.night data-night=(night) {
            h3 { (night) }
            video controls preload="none" playsinline src=(src) {}
            p.dim {
                a href=(src) download=(format!("pier-cam-{night}.mp4")) { "Download" }
                " · " span.size { (size) }
            }
        }
    }
}

/// The state's name, as `GET /api/status` reports it.
fn state_name(state: State) -> String {
    serde_json::to_value(state)
        .ok()
        .and_then(|name| name.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// The state, in words.
const fn state_text(state: State) -> &'static str {
    match state {
        State::Day => "Day",
        State::NoWindow => "No night in reach",
        State::WaitingForCamera => "Waiting for the camera",
        State::Recording => "Recording",
    }
}

/// `time` in UTC, to the second, in a `<time>` element whose `datetime`
/// the script reads to show it in the browser's time zone instead.
fn clock(time: Timestamp) -> Html {
    html! {
        time datetime=(time.strftime("%Y-%m-%dT%H:%M:%SZ")) {
            (time.strftime("%Y-%m-%d %H:%M:%S UTC"))
        }
    }
}

/// `exposure` in seconds, milliseconds or microseconds, to a tenth.
fn exposure(exposure: Duration) -> String {
    let micros = exposure.as_micros();
    if micros >= 1_000_000 {
        format!("{} s", tenths(exposure.as_secs_f64()))
    } else if micros >= 1_000 {
        format!("{} ms", tenths(exposure.as_secs_f64() * 1e3))
    } else {
        format!("{micros} µs")
    }
}

/// `value` to a tenth, without a trailing `.0`.
fn tenths(value: f64) -> String {
    let text = format!("{value:.1}");
    text.strip_suffix(".0")
        .map_or_else(|| text.clone(), str::to_owned)
}

/// The gain, or a dash for a camera with no gain range.
fn gain(gain: Option<i32>) -> String {
    gain.map_or_else(|| "—".to_owned(), |gain| gain.to_string())
}

/// The mean, a fraction of full scale, as a percentage to a tenth.
fn mean(mean: f64) -> String {
    format!("{:.1}%", mean * 100.0)
}

/// `bytes` in megabytes, or in kilobytes below one.
fn size(bytes: u64) -> String {
    let kilobytes = bytes.saturating_add(500) / 1_000;
    if kilobytes < 1_000 {
        format!("{kilobytes} kB")
    } else {
        format!("{} MB", bytes.saturating_add(500_000) / 1_000_000)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
