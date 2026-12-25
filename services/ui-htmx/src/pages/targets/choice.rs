//! What the targets list draws, as its controls choose
//! (`docs/services/ui-htmx.md` § The inbox page): the chip, the search and
//! the sort, which every request that draws the list carries, in its query
//! (`/targets?show=…&sort=…&q=…`) or, for a button's `POST`, in its body.

use maud::{html, Html};

use crate::pages::percent_encode;

/// The controls' values as a request carries them; a value the controls do
/// not offer reads as the default.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
pub struct ListQuery {
    #[serde(default)]
    show: String,
    #[serde(default)]
    sort: String,
    #[serde(default)]
    q: String,
}

/// The chips: which targets the list keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Show {
    All,
    Review,
    Tonight,
    Mosaics,
    Complete,
}

/// Each chip, its query value and its words, in the order the controls
/// draw them; the first is the default.
const CHIPS: [(Show, &str, &str); 5] = [
    (Show::All, "all", "All"),
    (Show::Review, "review", "To review"),
    (Show::Tonight, "tonight", "Up tonight"),
    (Show::Mosaics, "mosaics", "Mosaics"),
    (Show::Complete, "complete", "Complete"),
];

/// The sort: tonight's order, the default, or by name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Sort {
    Tonight,
    Name,
}

impl ListQuery {
    /// The values a button's form-encoded `POST` body carries
    /// (`hx-include` of the controls); an empty body reads as the defaults.
    pub(super) fn from_form(body: &str) -> Self {
        let mut query = Self::default();
        for pair in body.split('&').filter(|pair| !pair.is_empty()) {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            let value = form_decode(value);
            match form_decode(key).as_str() {
                "show" => query.show = value,
                "sort" => query.sort = value,
                "q" => query.q = value,
                _ => {}
            }
        }
        query
    }

    pub(super) fn show(&self) -> Show {
        CHIPS
            .iter()
            .find(|(_, value, _)| *value == self.show)
            .map_or(Show::All, |(show, _, _)| *show)
    }

    pub(super) fn sort(&self) -> Sort {
        if self.sort == "name" {
            Sort::Name
        } else {
            Sort::Tonight
        }
    }

    /// Whether one of `fields` holds the search's text, case aside; every
    /// target matches an empty search.
    pub(super) fn matches(&self, fields: &[&str]) -> bool {
        let search = self.q.trim().to_lowercase();
        search.is_empty()
            || fields
                .iter()
                .any(|field| field.to_lowercase().contains(&search))
    }

    /// `/targets` and the query of what the list draws, each default left
    /// out: the address the list's root names (`data-nav-address`).
    pub(super) fn address(&self) -> String {
        let mut pairs = Vec::new();
        let show = self.show();
        if show != Show::All {
            let value = CHIPS
                .iter()
                .find(|(chip, _, _)| *chip == show)
                .map_or("all", |(_, value, _)| *value);
            pairs.push(format!("show={value}"));
        }
        if self.sort() == Sort::Name {
            pairs.push("sort=name".to_string());
        }
        if !self.q.trim().is_empty() {
            pairs.push(format!("q={}", percent_encode(self.q.trim())));
        }
        if pairs.is_empty() {
            "/targets".to_string()
        } else {
            format!("/targets?{}", pairs.join("&"))
        }
    }
}

/// The controls above the list, outside what its answers swap: the chips,
/// the search and the sort, as `query` chose them. A chip or the sort asks
/// for the list at once, the search a moment after its last keystroke, and
/// every answer that draws the list shares the form's `hx-sync`, so the
/// newest asked is the one drawn.
pub(super) fn controls(query: &ListQuery) -> Html {
    let show = query.show();
    let sort = query.sort();
    html! {
        form #targets-controls.targets-controls action="/targets" method="get" role="search"
            hx-get="/targets" hx-target="#targets-page" hx-swap="outerHTML"
            hx-trigger="change[target.type!='search'], input[target.type=='search'] delay:300ms, submit"
            hx-sync="this:replace" {
            div.chips role="radiogroup" aria-label="Show" {
                @for (chip, value, words) in CHIPS {
                    label.chip {
                        input type="radio" name="show" value=(value) checked[chip == show];
                        span { (words) }
                    }
                }
            }
            input.search type="search" name="q" value=(query.q) placeholder="Search"
                aria-label="Search the targets" autocomplete="off";
            label.sort {
                "Sort "
                select name="sort" {
                    option value="tonight" selected[sort == Sort::Tonight] { "Tonight" }
                    option value="name" selected[sort == Sort::Name] { "Name" }
                }
            }
        }
    }
}

/// A form-encoded value decoded: `+` a space, `%XX` its byte, the bytes
/// read as UTF-8 with any that are not replaced.
fn form_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        let hex = bytes
            .get(index.saturating_add(1)..index.saturating_add(3))
            .and_then(|digits| std::str::from_utf8(digits).ok())
            .and_then(|digits| u8::from_str_radix(digits, 16).ok());
        match (byte, hex) {
            (b'%', Some(value)) => {
                decoded.push(value);
                index = index.saturating_add(3);
            }
            (b'+', _) => {
                decoded.push(b' ');
                index = index.saturating_add(1);
            }
            _ => {
                decoded.push(byte);
                index = index.saturating_add(1);
            }
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn query(show: &str, sort: &str, q: &str) -> ListQuery {
        ListQuery {
            show: show.to_string(),
            sort: sort.to_string(),
            q: q.to_string(),
        }
    }

    #[test]
    fn a_value_the_controls_do_not_offer_reads_as_the_default() {
        assert_eq!(query("upside", "random", "").show(), Show::All);
        assert_eq!(query("upside", "random", "").sort(), Sort::Tonight);
        assert_eq!(query("tonight", "name", "").show(), Show::Tonight);
        assert_eq!(query("tonight", "name", "").sort(), Sort::Name);
    }

    #[test]
    fn the_address_leaves_each_default_out() {
        assert_eq!(query("", "", "").address(), "/targets");
        assert_eq!(query("all", "tonight", "  ").address(), "/targets");
        assert_eq!(
            query("mosaics", "name", " North America ").address(),
            "/targets?show=mosaics&sort=name&q=North%20America"
        );
        assert_eq!(query("bogus", "", "m&31").address(), "/targets?q=m%2631");
    }

    #[test]
    fn a_buttons_body_carries_the_controls_values() {
        assert_eq!(
            ListQuery::from_form("show=review&sort=name&q=North+Am%C3%A9rica&other=1"),
            query("review", "name", "North América")
        );
        assert_eq!(ListQuery::from_form(""), ListQuery::default());
        // A stray `%` stays as written.
        assert_eq!(ListQuery::from_form("q=50%25%zz").q, "50%%zz");
    }

    #[test]
    fn the_search_matches_any_field_case_aside() {
        let search = query("", "", " PELICAN ");
        assert!(search.matches(&["North America and Pelican", "ngc-7000"]));
        assert!(!search.matches(&["Andromeda", "m-31"]));
        assert!(query("", "", "").matches(&[]));
    }

    #[test]
    fn the_controls_draw_the_choice() {
        let html = controls(&query("complete", "name", "m 31")).into_string();
        assert!(
            html.contains(r#"<input type="radio" name="show" value="complete" checked>"#),
            "{html}"
        );
        assert_eq!(html.matches(" checked").count(), 1, "{html}");
        assert!(html.contains(r#"<option value="name" selected>"#), "{html}");
        assert!(html.contains(r#"value="m 31""#), "{html}");
        assert!(html.contains(r#"hx-sync="this:replace""#), "{html}");
    }
}
