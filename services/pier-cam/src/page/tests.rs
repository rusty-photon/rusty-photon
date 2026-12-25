//! The page's markup, read by CSS selector.

use scraper::{Html as Document, Selector};

use super::*;
use crate::exposure::Setting;
use crate::night::NightWindow;
use crate::status::LastFrame;

const SETTINGS: PageSettings = PageSettings {
    interval: Duration::from_secs(60),
    fps: 30,
};

/// The text of each element `selector` selects in `html`.
fn texts(html: &str, selector: &str) -> Vec<String> {
    let document = Document::parse_fragment(html);
    let selector = Selector::parse(selector).unwrap();
    document
        .select(&selector)
        .map(|element| element.text().collect::<String>())
        .collect()
}

/// The value of `attribute` on each element `selector` selects in `html`.
fn attributes(html: &str, selector: &str, attribute: &str) -> Vec<String> {
    let document = Document::parse_document(html);
    let selector = Selector::parse(selector).unwrap();
    document
        .select(&selector)
        .filter_map(|element| element.value().attr(attribute).map(str::to_owned))
        .collect()
}

fn window() -> NightWindow {
    NightWindow {
        night: "2026-12-15".parse().unwrap(),
        dusk: "2026-12-16T00:30:00Z".parse().unwrap(),
        dawn: "2026-12-16T12:45:00Z".parse().unwrap(),
    }
}

fn recording() -> Status {
    Status {
        state: State::Recording,
        window: Some(window()),
        last_frame: Some(LastFrame {
            time: "2026-12-16T03:00:00.25Z".parse().unwrap(),
            setting: Setting {
                exposure: Duration::from_millis(55_500),
                gain: Some(300),
            },
            mean: 0.4987,
            file: Some("20261216T030000Z.jpg".to_owned()),
        }),
        ..Status::default()
    }
}

fn night(night: &str, video_bytes: Option<u64>) -> NightSummary {
    NightSummary {
        night: night.parse().unwrap(),
        frames: 600,
        video: video_bytes.is_some(),
        video_bytes,
    }
}

#[test]
fn the_latest_frames_panel_shows_its_time_exposure_gain_and_mean_and_the_state() {
    let html = latest_panel(&recording(), Some("17"), None).into_string();
    assert_eq!(texts(&html, "p.state strong"), ["Recording"]);
    assert_eq!(
        attributes(&html, "p.state", "data-state"),
        ["recording"],
        "the state as GET /api/status names it"
    );
    assert_eq!(
        texts(&html, "dl.facts dd"),
        ["2026-12-16 03:00:00 UTC", "55.5 s", "300", "49.9%"]
    );
    assert_eq!(
        texts(&html, "dl.facts dt"),
        ["Time", "Exposure", "Gain", "Mean, of full scale"]
    );
    assert_eq!(
        attributes(&html, "img.frame", "src"),
        ["api/latest.jpg?v=17"],
        "the image is named by latest.jpg's version, relative to the page"
    );
    assert!(texts(&html, ".unwritten").is_empty(), "{html}");
}

#[test]
fn the_panel_names_the_night_with_its_dusk_and_dawn() {
    let html = latest_panel(&recording(), Some("17"), None).into_string();
    assert_eq!(
        texts(&html, "p.dim"),
        ["Night of 2026-12-15: dusk 2026-12-16 00:30:00 UTC, dawn 2026-12-16 12:45:00 UTC"]
    );
}

#[test]
fn each_time_names_its_instant_for_the_script_beside_its_utc_text() {
    let html = latest_panel(&recording(), Some("17"), None).into_string();
    assert_eq!(
        attributes(&html, "time", "datetime"),
        [
            "2026-12-16T00:30:00Z",
            "2026-12-16T12:45:00Z",
            "2026-12-16T03:00:00Z"
        ],
        "dusk, dawn and the frame's time, cut to the second as their text is"
    );
    assert_eq!(
        texts(&html, "time"),
        [
            "2026-12-16 00:30:00 UTC",
            "2026-12-16 12:45:00 UTC",
            "2026-12-16 03:00:00 UTC"
        ],
        "the text a browser without the script shows"
    );
}

#[test]
fn the_panel_shows_encoding_beside_the_state_when_a_video_is_being_made() {
    let status = Status {
        state: State::Day,
        encoding: Some("2026-12-15".parse().unwrap()),
        ..Status::default()
    };
    let html = latest_panel(&status, None, None).into_string();
    assert_eq!(texts(&html, "p.state strong"), ["Day"]);
    assert_eq!(
        texts(&html, "p.state .encoding"),
        [" · making the video of 2026-12-15"]
    );
}

#[test]
fn the_panel_without_encoding_names_no_night_being_made() {
    let html = latest_panel(&recording(), Some("17"), None).into_string();
    assert!(texts(&html, ".encoding").is_empty(), "{html}");
}

#[test]
fn before_the_first_frame_the_panel_says_so_and_shows_no_image() {
    let status = Status {
        state: State::NoWindow,
        ..Status::default()
    };
    let html = latest_panel(&status, None, None).into_string();
    assert!(texts(&html, "img").is_empty(), "{html}");
    assert!(texts(&html, "dl.facts").is_empty(), "{html}");
    assert_eq!(texts(&html, "p.dim"), ["No frame yet."]);
}

#[test]
fn a_frame_measured_and_not_written_is_shown_with_a_note_that_the_image_is_older() {
    let mut status = recording();
    if let Some(frame) = status.last_frame.as_mut() {
        frame.file = None;
    }
    let html = latest_panel(&status, Some("17"), None).into_string();
    assert_eq!(texts(&html, ".unwritten").len(), 1, "{html}");
}

#[test]
fn a_camera_with_no_gain_range_shows_no_gain() {
    let mut status = recording();
    if let Some(frame) = status.last_frame.as_mut() {
        frame.setting.gain = None;
    }
    let html = latest_panel(&status, Some("17"), None).into_string();
    assert_eq!(texts(&html, "dl.facts dd")[2], "—");
}

#[test]
fn the_page_polls_the_latest_frames_panel_every_interval() {
    let html = page(&recording(), Some("17"), &[], SETTINGS).into_string();
    assert_eq!(
        attributes(&html, "section#latest", "data-src"),
        ["page/latest"]
    );
    assert_eq!(
        attributes(&html, "section#latest", "data-interval-ms"),
        ["60000"]
    );
    assert_eq!(texts(&html, "section#latest p.state strong"), ["Recording"]);
}

#[test]
fn the_panel_names_the_clocks_night_and_the_newest_night_with_a_video_for_the_script() {
    let html = latest_panel(
        &recording(),
        Some("17"),
        Some("2026-12-14".parse().unwrap()),
    )
    .into_string();
    assert_eq!(attributes(&html, "div.panel", "data-night"), ["2026-12-15"]);
    assert_eq!(
        attributes(&html, "div.panel", "data-newest-video"),
        ["2026-12-14"]
    );
    assert!(
        html.starts_with("<div class=\"panel\""),
        "the panel's root is its first element, which the script reads: {html}"
    );
}

#[test]
fn with_no_night_and_no_video_the_panel_names_neither() {
    let html = latest_panel(&Status::default(), None, None).into_string();
    assert_eq!(attributes(&html, "div.panel", "data-night"), [""]);
    assert_eq!(attributes(&html, "div.panel", "data-newest-video"), [""]);
}

#[test]
fn the_page_names_the_newest_night_with_a_video_in_its_panel() {
    let nights = [
        night("2026-12-15", None),
        night("2026-12-14", Some(84_000_000)),
        night("2026-12-13", Some(21_400_000)),
    ];
    let html = page(&recording(), None, &nights, SETTINGS).into_string();
    assert_eq!(
        attributes(&html, "#latest div.panel", "data-newest-video"),
        ["2026-12-14"]
    );
}

#[test]
fn tonights_flip_book_plays_the_nights_frames_at_the_videos_rate() {
    let html = page(&recording(), None, &[], SETTINGS).into_string();
    assert_eq!(attributes(&html, "#flipbook", "data-night"), ["2026-12-15"]);
    assert_eq!(attributes(&html, "#flipbook", "data-fps"), ["30"]);
    assert!(
        attributes(&html, "#flipbook", "hidden").is_empty(),
        "{html}"
    );
    assert_eq!(
        attributes(&html, "#no-night", "hidden"),
        [""],
        "with a night, the note that there is none is hidden"
    );
    assert_eq!(texts(&html, "#flipbook button.play"), ["Play"]);
    assert_eq!(texts(&html, "#flipbook button.pause"), ["Pause"]);
    assert_eq!(
        attributes(&html, "#flipbook input.position", "type"),
        ["range"]
    );
}

#[test]
fn with_no_night_known_the_flip_book_is_there_hidden_for_the_script_to_show() {
    let html = page(&Status::default(), None, &[], SETTINGS).into_string();
    assert_eq!(attributes(&html, "#flipbook", "hidden"), [""]);
    assert_eq!(attributes(&html, "#flipbook", "data-night"), [""]);
    assert_eq!(attributes(&html, "#flipbook", "data-fps"), ["30"]);
    assert!(
        attributes(&html, "#no-night", "hidden").is_empty(),
        "{html}"
    );
    assert_eq!(
        texts(&html, "#tonight #no-night"),
        ["No night in reach has both a sunset and a sunrise."]
    );
}

#[test]
fn each_night_with_a_video_is_played_in_a_video_element_with_a_link_to_download_it() {
    let nights = [
        night("2026-12-15", None),
        night("2026-12-14", Some(84_000_000)),
        night("2026-12-13", Some(21_400_000)),
    ];
    let html = page(&recording(), None, &nights, SETTINGS).into_string();
    assert_eq!(
        texts(&html, "#nights .videos h3"),
        ["2026-12-14", "2026-12-13"]
    );
    assert_eq!(
        attributes(&html, "#nights .videos article", "data-night"),
        ["2026-12-14", "2026-12-13"]
    );
    assert_eq!(
        attributes(&html, "#nights .videos video", "src"),
        ["api/nights/2026-12-14/video", "api/nights/2026-12-13/video"]
    );
    assert_eq!(
        attributes(&html, "#nights .videos video", "preload"),
        ["none", "none"],
        "a night's video is fetched once it is played"
    );
    assert_eq!(
        attributes(&html, "#nights .videos a[download]", "href"),
        ["api/nights/2026-12-14/video", "api/nights/2026-12-13/video"]
    );
    assert_eq!(
        attributes(&html, "#nights .videos a[download]", "download"),
        ["pier-cam-2026-12-14.mp4", "pier-cam-2026-12-13.mp4"]
    );
    assert_eq!(
        texts(&html, "#nights .videos p.dim"),
        ["Download · 84 MB", "Download · 21 MB"]
    );
    assert_eq!(attributes(&html, "#nights p.none", "hidden"), [""]);
}

#[test]
fn with_no_video_made_the_nights_say_when_one_is() {
    let html = page(&recording(), None, &[night("2026-12-15", None)], SETTINGS).into_string();
    assert!(
        attributes(&html, "#nights .videos video", "src").is_empty(),
        "{html}"
    );
    assert!(
        attributes(&html, "#nights p.none", "hidden").is_empty(),
        "{html}"
    );
    assert_eq!(
        texts(&html, "#nights p.none"),
        ["No video yet: a night's video is made at its dawn."]
    );
}

#[test]
fn the_nights_template_is_the_servers_entry_with_placeholders_for_the_script() {
    let nights = [night("2026-12-14", Some(84_000_000))];
    let html = page(&recording(), None, &nights, SETTINGS).into_string();
    let template = video_entry(NIGHT_PLACEHOLDER, SIZE_PLACEHOLDER).into_string();
    assert!(
        html.contains(&format!(
            r#"<template id="night-video">{template}</template>"#
        )),
        "{html}"
    );
    // The script fills the template by replacing its placeholders: what it
    // inserts is what the server renders for the same night.
    let entry = video_entry("2026-12-14", "84 MB").into_string();
    assert_eq!(
        template
            .replace(NIGHT_PLACEHOLDER, "2026-12-14")
            .replace(SIZE_PLACEHOLDER, "84 MB"),
        entry
    );
    assert!(
        html.contains(&format!(r#"<div class="videos">{entry}</div>"#)),
        "{html}"
    );
}

#[test]
fn the_script_fills_the_template_by_its_placeholders() {
    for placeholder in [NIGHT_PLACEHOLDER, SIZE_PLACEHOLDER] {
        assert!(
            SCRIPT.contains(&format!(".replaceAll(\"{placeholder}\", ")),
            "{placeholder}"
        );
    }
    assert!(SCRIPT.contains("getElementById(\"night-video\")"));
}

#[test]
fn the_script_finds_the_times_it_shows_by_their_datetime() {
    assert!(SCRIPT.contains("querySelectorAll(\"time[datetime]\")"));
}

#[test]
fn the_page_fits_a_phone_and_inlines_its_stylesheet_and_script() {
    let html = page(&recording(), None, &[], SETTINGS).into_string();
    assert_eq!(
        attributes(&html, "meta[name=viewport]", "content"),
        ["width=device-width, initial-scale=1"]
    );
    assert!(attributes(&html, "script", "src").is_empty(), "{html}");
    assert!(attributes(&html, "link", "href").is_empty(), "{html}");
    assert_eq!(texts(&html, "style"), [STYLESHEET]);
    assert_eq!(texts(&html, "script"), [SCRIPT]);
}

#[test]
fn the_inlined_stylesheet_and_script_cannot_close_their_elements() {
    assert!(!STYLESHEET.to_ascii_lowercase().contains("</style"));
    assert!(!SCRIPT.to_ascii_lowercase().contains("</script"));
}

#[test]
fn the_script_fetches_what_the_page_names_relative_to_it() {
    for url in [
        "`api/nights/${night}/frames`",
        "`api/nights/${book.dataset.night}/previews/${frames[i].file}`",
        "fetch(\"api/nights\"",
    ] {
        assert!(SCRIPT.contains(url), "{url}");
    }
    assert!(
        !SCRIPT.contains("\"/api"),
        "a URL rooted at / breaks behind a proxy"
    );
}

#[test]
fn each_state_is_named_as_get_api_status_names_it() {
    for (state, name) in [
        (State::Day, "day"),
        (State::NoWindow, "no_window"),
        (State::WaitingForCamera, "waiting_for_camera"),
        (State::Recording, "recording"),
    ] {
        assert_eq!(state_name(state), name);
    }
}

#[test]
fn an_exposure_reads_in_the_unit_that_suits_it() {
    for (exposure_us, text) in [
        (55_000_000, "55 s"),
        (1_500_000, "1.5 s"),
        (1_000_000, "1 s"),
        (999_500, "999.5 ms"),
        (1_000, "1 ms"),
        (250, "250 µs"),
    ] {
        assert_eq!(exposure(Duration::from_micros(exposure_us)), text);
    }
}

#[test]
fn a_size_reads_in_megabytes_or_below_one_in_kilobytes() {
    assert_eq!(size(84_499_999), "84 MB");
    assert_eq!(size(84_500_000), "85 MB");
    assert_eq!(size(1_000_000), "1 MB");
    assert_eq!(size(999_999), "1 MB");
    assert_eq!(size(999_499), "999 kB");
    assert_eq!(size(1_499), "1 kB");
}

#[test]
fn the_panel_says_whether_the_cameras_output_is_on_and_nothing_without_one() {
    let text = |power: Option<bool>| {
        let status = Status {
            power,
            ..Status::default()
        };
        latest_panel(&status, None, None).into_string()
    };
    assert!(text(Some(true)).contains("Camera power on"));
    assert!(text(Some(false)).contains("Camera power off"));
    assert!(!text(None).contains("Camera power"));
}
