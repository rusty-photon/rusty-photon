//! Server-rendered pages and fragments (Maud + HTMX): the activity stream
//! ([`stream`]), the targets inbox ([`targets`]) and the flat-training page
//! ([`flats`]), in one shell.
//!
//! The shell's navigation also links rp's setup page, the BFF's own, and
//! pier-cam's page when the configuration names it.

pub mod flats;
pub mod stream;
pub mod targets;

use maud::{html, Html, DOCTYPE};

pub use rusty_photon_setup::form::canonical_json;
pub use rusty_photon_setup::schema::humanize;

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
}
