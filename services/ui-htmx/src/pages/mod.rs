//! Server-rendered pages and fragments (Maud + HTMX): the activity stream
//! ([`stream`]), the targets inbox ([`targets`]) and the flat-training page
//! ([`flats`]), in one shell.
//!
//! The shell's navigation also links rp's setup page, the BFF's own, and
//! pier-cam's page when the configuration names it.

pub mod flats;
pub mod stream;
pub mod targets;

use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use maud::{html, Html, DOCTYPE};
use serde_json::{Map, Value};

pub use rusty_photon_setup::form::canonical_json;
pub use rusty_photon_setup::schema::humanize;

/// Where an htmx answer sends the browser, as `nav.js` takes it
/// (docs/services/ui-htmx.md § Navigation and the browser's history).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Navigation {
    /// Up to the page the page was opened from: back one entry when the
    /// entry before is that page, in place of the page otherwise.
    Up,
    /// To another page, in place of the page.
    Replace,
}

impl Navigation {
    /// The `HX-Trigger` event `nav.js` listens for.
    const fn event(self) -> &'static str {
        match self {
            Self::Up => "nav-up",
            Self::Replace => "nav-replace",
        }
    }

    /// The answer that sends the browser to `address`: `HX-Trigger`
    /// naming the event, dispatched on the page's body, and the address,
    /// and `HX-Reswap: none`, so htmx swaps nothing into the page it
    /// leaves. A byte of the address beyond
    /// visible ASCII is percent-encoded, as a URL's may be, so the header
    /// carries any address; rp's slugs never need it.
    #[must_use]
    pub fn to(self, address: &str) -> Response {
        let address: String = address
            .bytes()
            .map(|byte| {
                if byte.is_ascii_graphic() {
                    char::from(byte).to_string()
                } else {
                    format!("%{byte:02X}")
                }
            })
            .collect();
        // Dispatched on the page's body, not on the element that asked,
        // which an answer swapped in meanwhile may have taken away: htmx
        // takes a `target` beside the event's `value` as where to
        // dispatch it.
        let mut event = Map::new();
        event.insert("target".to_string(), Value::String("body".to_string()));
        event.insert("value".to_string(), Value::String(address));
        let mut events = Map::new();
        events.insert(self.event().to_string(), Value::Object(event));
        // Visible ASCII throughout: the JSON escapes its quotes and
        // backslashes with visible ASCII too.
        let trigger = HeaderValue::from_str(&Value::Object(events).to_string())
            .unwrap_or(HeaderValue::from_static("{}"));
        let mut response = StatusCode::OK.into_response();
        let headers = response.headers_mut();
        headers.insert("HX-Trigger", trigger);
        headers.insert("HX-Reswap", HeaderValue::from_static("none"));
        response
    }
}

/// Which top-nav tab a page belongs to (highlighted as active in the shell).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavTab {
    /// The activity stream (`/stream`).
    Activity,
    /// The targets inbox (`/targets`).
    Targets,
    /// The flat-training page (`/flats`).
    Flats,
}

/// The full HTML shell with no navigation tabs: dark theme, embedded CSS +
/// HTMX, and the night-vision toggle. The test-only fixture pages use it.
#[must_use]
pub fn layout(title: &str, body: &Html) -> Html {
    shell(title, None, body)
}

/// The navigation's links to other servers' pages, as the browser that sent
/// the request follows them ([`crate::AppState::nav_links`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavLinks {
    /// rp's setup page: the equipment roster and rp's settings.
    pub rp_setup: String,
    /// pier-cam's page, when the configuration names it.
    pub pier_cam: Option<String>,
}

/// The full HTML shell with the navigation.
///
/// The three surface tabs, `active` highlighted; **Pier cam**, pier-cam's
/// page, when `links` carries it; **Setup**, rp's setup page; the BFF's own
/// setup page; and the mock's pure-CSS night-vision toggle (a page-level red
/// filter via `body:has(#night-vision:checked)`; no JavaScript).
#[must_use]
pub fn layout_with_nav(title: &str, active: NavTab, links: &NavLinks, body: &Html) -> Html {
    shell(title, Some((active, links)), body)
}

fn shell(title: &str, nav: Option<(NavTab, &NavLinks)>, body: &Html) -> Html {
    html! {
        (DOCTYPE)
        html lang="en" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                title { (title) }
                link rel="stylesheet" href="/assets/app.css";
                script src="/assets/htmx.min.js" {}
                script src="/assets/nav.js" defer {}
            }
            body {
                nav.topnav {
                    div.logo {}
                    span.title { "rusty-photon" }
                    @if let Some((active, links)) = nav {
                        div.nav-tabs {
                            a .active[active == NavTab::Activity] href="/stream" { "Activity" }
                            a .active[active == NavTab::Targets] href="/targets" { "Targets" }
                            a .active[active == NavTab::Flats] href="/flats" { "Flats" }
                            @if let Some(pier_cam) = &links.pier_cam {
                                a.pier-cam href=(pier_cam) title="pier-cam's page: the latest frame from the pier, tonight's frames and each night's time-lapse" {
                                    "Pier cam"
                                }
                            }
                            a.rp-setup href=(links.rp_setup) title="rp's setup page: the equipment roster and rp's settings" {
                                "Setup"
                            }
                        }
                    }
                    span.grow {}
                    @if nav.is_some() {
                        a.ui-setup href="/setup" title="This web UI's own settings" { "UI settings" }
                    }
                    label.night-toggle title="Toggle red night-vision mode" {
                        // Visually hidden, not `hidden`: the checkbox must stay
                        // focusable so the toggle works from the keyboard.
                        input type="checkbox" id="night-vision" class="visually-hidden";
                        span.nv-icon { "☾" }
                        span.nv-lbl { "Night vision" }
                        span.nv-dot {}
                    }
                }
                main.container { (body) }
            }
        }
    }
}

/// `value` with every byte but RFC 3986's unreserved characters as `%XX`.
pub(crate) fn percent_encode(value: &str) -> String {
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

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn links(pier_cam: Option<&str>) -> NavLinks {
        NavLinks {
            rp_setup: "https://rig.local:11115/setup".to_string(),
            pier_cam: pier_cam.map(str::to_string),
        }
    }

    #[test]
    fn the_nav_links_every_surface_rps_setup_page_and_the_uis_own() {
        let page = layout_with_nav("t", NavTab::Targets, &links(None), &html! {}).into_string();
        assert!(page.contains(r#"href="/stream">Activity</a>"#), "{page}");
        assert!(page.contains(r#"href="/flats">Flats</a>"#), "{page}");
        assert!(
            page.contains(r#"<a class="active" href="/targets">Targets</a>"#),
            "{page}"
        );
        assert!(
            page.contains(r#"class="rp-setup" href="https://rig.local:11115/setup""#),
            "{page}"
        );
        assert!(page.contains(r#"class="ui-setup" href="/setup""#), "{page}");
    }

    #[test]
    fn the_nav_links_pier_cams_page_when_it_is_named() {
        let page = layout_with_nav(
            "t",
            NavTab::Activity,
            &links(Some("https://rig.local:11134/")),
            &html! {},
        )
        .into_string();
        assert!(
            page.contains(r#"class="pier-cam" href="https://rig.local:11134/""#),
            "{page}"
        );
        assert!(page.contains(">Pier cam</a>"), "{page}");
    }

    #[test]
    fn the_nav_has_no_pier_cam_link_when_none_is_named() {
        let page = layout_with_nav("t", NavTab::Activity, &links(None), &html! {}).into_string();
        assert!(!page.contains("pier-cam"), "{page}");
        assert!(!page.contains("Pier cam"), "{page}");
    }

    #[test]
    fn the_bare_shell_has_no_navigation_links() {
        let page = layout("t", &html! {}).into_string();
        assert!(!page.contains("nav-tabs"), "{page}");
        assert!(!page.contains("ui-setup"), "{page}");
        assert!(!page.contains("pier-cam"), "{page}");
    }

    #[test]
    fn every_shell_loads_the_navigation_script() {
        let script = r#"<script src="/assets/nav.js" defer></script>"#;
        let bare = layout("t", &html! {}).into_string();
        assert!(bare.contains(script), "{bare}");
        let page = layout_with_nav("t", NavTab::Targets, &links(None), &html! {}).into_string();
        assert!(page.contains(script), "{page}");
    }

    #[test]
    fn an_answer_up_names_the_address_and_swaps_nothing() {
        let response = Navigation::Up.to("/targets/m-31");
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()["HX-Trigger"],
            r#"{"nav-up":{"target":"body","value":"/targets/m-31"}}"#
        );
        assert_eq!(response.headers()["HX-Reswap"], "none");
        let replace = Navigation::Replace.to("/targets/m-31-mosaic?framing=new&paused=m-31");
        assert_eq!(
            replace.headers()["HX-Trigger"],
            r#"{"nav-replace":{"target":"body","value":"/targets/m-31-mosaic?framing=new&paused=m-31"}}"#
        );
    }

    #[test]
    fn an_address_beyond_visible_ascii_is_percent_encoded() {
        let response = Navigation::Up.to("/targets/m 31\u{e9}\"");
        assert_eq!(
            response.headers()["HX-Trigger"],
            r#"{"nav-up":{"target":"body","value":"/targets/m%2031%C3%A9\""}}"#
        );
    }
}
