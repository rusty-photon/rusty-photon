//! Thin DOM helpers over [`scraper`] for the `ui-htmx` BDD suite — Layer A
//! (`docs/services/ui-htmx.md` § Three obligations, three layers).
//!
//! Every function parses a borrowed HTML string, selects, extracts **owned**
//! data, and drops the parsed tree before returning. `scraper::Html` is `!Send`
//! (it holds `Rc`s), so it must never be stored in the `Send` [`crate::world::UiWorld`]
//! nor held across an `.await`. Keeping these helpers synchronous and
//! owned-returning is what enforces that discipline: an async caller can read a
//! value out of the DOM without the parsed tree ever living across a suspension
//! point, so the caller's future stays `Send`.
//!
//! Parsing, rather than `String::contains` substring checks, gets attribute
//! order, boolean attributes, and HTML entity decoding right.

use scraper::{Html, Selector};

/// Parse a CSS selector, panicking with the selector text on failure. Selectors
/// here are test-authored constants, so a parse failure is a test bug, not a
/// runtime condition.
fn selector(css: &str) -> Selector {
    Selector::parse(css).unwrap_or_else(|e| panic!("invalid CSS selector {css:?}: {e}"))
}

/// The decoded `value` (empty if the attribute is absent) of an `<input>` —
/// what the BDD assertions need about a single control, read as owned data so
/// the parsed tree can be dropped.
#[derive(Debug, Clone)]
pub struct InputState {
    pub value: String,
}

/// The `<input>` whose `name` attribute equals `name`, or `None` if there is no
/// such input. Matching the `name` by comparison (rather than building a dynamic
/// `input[name="…"]` selector) keeps dotted field paths like `rp.base_url` from
/// having to be escaped into a selector.
pub fn input(html: &str, name: &str) -> Option<InputState> {
    let doc = Html::parse_document(html);
    doc.select(&selector("input[name]"))
        .find(|el| el.value().attr("name") == Some(name))
        .map(|el| {
            let v = el.value();
            InputState {
                value: v.attr("value").unwrap_or_default().to_owned(),
            }
        })
}

/// A `<select>`'s options and its chosen one, read as owned data.
#[derive(Debug, Clone)]
pub struct SelectState {
    /// Each option's `value`, in document order.
    pub options: Vec<String>,
    /// Each option's text, in document order.
    pub labels: Vec<String>,
    /// The value a browser submits: the `selected` option's, else the
    /// first option's; `None` for a menu with no options.
    pub selected: Option<String>,
    /// The chosen option's text.
    pub selected_label: Option<String>,
    /// The menu's own `hx-get`, when it carries one.
    pub hx_get: Option<String>,
    /// The menu's own `hx-trigger`, when it carries one.
    pub hx_trigger: Option<String>,
}

/// The first `<select>` whose `name` attribute equals `name`, or `None` if
/// there is no such menu.
pub fn select(html: &str, name: &str) -> Option<SelectState> {
    let doc = Html::parse_document(html);
    doc.select(&selector("select[name]"))
        .find(|el| el.value().attr("name") == Some(name))
        .map(select_state)
}

fn select_state(el: scraper::ElementRef<'_>) -> SelectState {
    let options: Vec<(String, String, bool)> = el
        .select(&selector("option"))
        .map(|option| {
            let v = option.value();
            let label = option.text().collect::<String>();
            (
                v.attr("value").map_or_else(|| label.clone(), str::to_owned),
                label,
                v.attr("selected").is_some(),
            )
        })
        .collect();
    let chosen = options
        .iter()
        .find(|(_, _, chosen)| *chosen)
        .or_else(|| options.first());
    SelectState {
        selected: chosen.map(|(value, _, _)| value.clone()),
        selected_label: chosen.map(|(_, label, _)| label.clone()),
        options: options.iter().map(|(value, _, _)| value.clone()).collect(),
        labels: options.into_iter().map(|(_, label, _)| label).collect(),
        hx_get: el.value().attr("hx-get").map(str::to_owned),
        hx_trigger: el.value().attr("hx-trigger").map(str::to_owned),
    }
}

/// A form control by name: a `<select>` with its options, or an
/// `<input>` with its type and value.
#[derive(Debug, Clone)]
pub enum Control {
    Select(SelectState),
    Input { kind: String, value: String },
}

impl Control {
    /// The value a browser submits for the control.
    pub fn value(&self) -> Option<String> {
        match self {
            Self::Select(select) => select.selected.clone(),
            Self::Input { value, .. } => Some(value.clone()),
        }
    }
}

/// The first `<input>` or `<select>` whose `name` attribute equals `name`.
pub fn control(html: &str, name: &str) -> Option<Control> {
    let doc = Html::parse_document(html);
    doc.select(&selector("input[name], select[name]"))
        .find(|el| el.value().attr("name") == Some(name))
        .map(|el| {
            if el.value().name() == "select" {
                Control::Select(select_state(el))
            } else {
                Control::Input {
                    kind: el.value().attr("type").unwrap_or("text").to_owned(),
                    value: el.value().attr("value").unwrap_or_default().to_owned(),
                }
            }
        })
}

/// One goal of the review page's goals editor: its key and whether it is
/// open as its editor row (else it rests as a chip).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoalElement {
    pub key: String,
    pub open: bool,
}

/// The goals of `#goal-rows`, in document order.
pub fn goals(html: &str) -> Vec<GoalElement> {
    let doc = Html::parse_document(html);
    doc.select(&selector("#goal-rows > .goal-chip, #goal-rows > .goal-row"))
        .map(|el| GoalElement {
            key: el.value().attr("data-key").unwrap_or_default().to_owned(),
            open: el.value().classes().any(|class| class == "goal-row"),
        })
        .collect()
}

/// The byte range of the `<div>` element starting at `start` in the
/// server's own markup, its nested `<div>`s balanced. The goals editor's
/// chips and rows are `<div>`s, and maud writes every tag literally, so
/// counting `<div` and `</div>` finds the element's end.
fn div_span(html: &str, start: usize) -> std::ops::Range<usize> {
    let mut depth = 0_usize;
    let mut at = start;
    loop {
        let rest = html.get(at..).expect("a char boundary");
        let close = rest.find("</div>").expect("an unclosed <div>");
        match rest.find("<div") {
            Some(open) if open < close => {
                depth += 1;
                at += open + "<div".len();
            }
            _ => {
                depth -= 1;
                at += close + "</div>".len();
                if depth == 0 {
                    return start..at;
                }
            }
        }
    }
}

/// `html` with the goal whose `data-key` is `key` replaced by `fragment`
/// — htmx's `outerHTML` swap of a chip or a row.
pub fn replace_element(html: &str, key: &str, fragment: &str) -> String {
    let attribute = format!(r#" data-key="{key}""#);
    let at = html
        .find(&attribute)
        .unwrap_or_else(|| panic!("no goal {key:?} in:\n{html}"));
    let start = html
        .get(..at)
        .and_then(|before| before.rfind("<div"))
        .expect("the goal's <div>");
    let span = div_span(html, start);
    let mut swapped = html.to_owned();
    swapped.replace_range(span, fragment);
    swapped
}

/// `html` with the `<div>` whose `id` is `id` replaced by `fragment` —
/// htmx's `outerHTML` swap of the framing view's live layer.
pub fn replace_div_by_id(html: &str, id: &str, fragment: &str) -> String {
    let attribute = format!(r#" id="{id}""#);
    let at = html
        .find(&attribute)
        .unwrap_or_else(|| panic!("no #{id} in:\n{html}"));
    let start = html
        .get(..at)
        .and_then(|before| before.rfind("<div"))
        .expect("the element's <div>");
    let span = div_span(html, start);
    let mut swapped = html.to_owned();
    swapped.replace_range(span, fragment);
    swapped
}

/// `html` with the content of the `<div>` whose `id` is `id` replaced by
/// `fragment` — htmx's `innerHTML` swap of the framing view's banner.
pub fn fill_div_by_id(html: &str, id: &str, fragment: &str) -> String {
    let attribute = format!(r#" id="{id}""#);
    let at = html
        .find(&attribute)
        .unwrap_or_else(|| panic!("no #{id} in:\n{html}"));
    let start = html
        .get(..at)
        .and_then(|before| before.rfind("<div"))
        .expect("the element's <div>");
    let span = div_span(html, start);
    let inner_start = at
        + html
            .get(at..)
            .and_then(|rest| rest.find('>'))
            .expect("the <div>'s end")
        + 1;
    let inner_end = span.end - "</div>".len();
    let mut swapped = html.to_owned();
    swapped.replace_range(inner_start..inner_end, fragment);
    swapped
}

/// `fragment` without the `<div>`s it answers out of band in place of the
/// element of their `id` (`hx-swap-oob="outerHTML"`), and each of those as
/// its `id` and the element htmx puts in that one's place, without the
/// attribute htmx drops.
pub fn split_oob_outer(fragment: &str) -> (String, Vec<(String, String)>) {
    const OOB: &str = r#" hx-swap-oob="outerHTML""#;
    let mut rest = fragment.to_owned();
    let mut answered = Vec::new();
    while let Some(at) = rest.find(OOB) {
        let start = rest
            .get(..at)
            .and_then(|before| before.rfind("<div"))
            .expect("an out-of-band <div>");
        let span = div_span(&rest, start);
        let open = rest.get(start..at).expect("the <div>'s attributes");
        let (id, _) = open
            .split_once(r#" id=""#)
            .and_then(|(_, id)| id.split_once('"'))
            .unwrap_or_else(|| panic!("an out-of-band <div> without an id: {open}"));
        let id = id.to_owned();
        let element = rest
            .get(span.clone())
            .expect("the <div>")
            .replacen(OOB, "", 1);
        answered.push((id, element));
        rest.replace_range(span, "");
    }
    (rest, answered)
}

/// `fragment` without the `<div>`s it answers out of band
/// (`hx-swap-oob="innerHTML"`), and each of those as its `id` and its
/// content — what htmx fills each element of that `id` with, its own swap
/// taking the rest.
pub fn split_oob(fragment: &str) -> (String, Vec<(String, String)>) {
    const OOB: &str = r#" hx-swap-oob="innerHTML">"#;
    let mut rest = fragment.to_owned();
    let mut answered = Vec::new();
    while let Some(at) = rest.find(OOB) {
        let start = rest
            .get(..at)
            .and_then(|before| before.rfind("<div"))
            .expect("an out-of-band <div>");
        let span = div_span(&rest, start);
        let open = rest.get(start..at).expect("the <div>'s attributes");
        let (id, _) = open
            .split_once(r#" id=""#)
            .and_then(|(_, id)| id.split_once('"'))
            .unwrap_or_else(|| panic!("an out-of-band <div> without an id: {open}"));
        let id = id.to_owned();
        let inner = rest
            .get(at + OOB.len()..span.end - "</div>".len())
            .expect("the <div>'s content")
            .to_owned();
        answered.push((id, inner));
        rest.replace_range(span, "");
    }
    (rest, answered)
}

/// Every attribute of each element matching `css`, in document order.
pub fn elements(html: &str, css: &str) -> Vec<std::collections::HashMap<String, String>> {
    let doc = Html::parse_document(html);
    doc.select(&selector(css))
        .map(|el| {
            el.value()
                .attrs()
                .map(|(name, value)| (name.to_owned(), value.to_owned()))
                .collect()
        })
        .collect()
}

/// `html` with `fragment` appended inside `#goal-rows` — htmx's
/// `beforeend` swap of **Add goal**.
pub fn append_to_goal_rows(html: &str, fragment: &str) -> String {
    let start = html
        .find(r#"<div id="goal-rows">"#)
        .unwrap_or_else(|| panic!("no #goal-rows in:\n{html}"));
    let end = div_span(html, start).end - "</div>".len();
    let mut swapped = html.to_owned();
    swapped.insert_str(end, fragment);
    swapped
}

/// The controls a browser submits from inside the first element matching
/// `css` — what `hx-include` of that element sends — in document order.
pub fn controls_within(html: &str, css: &str) -> Vec<(String, String)> {
    let doc = Html::parse_document(html);
    doc.select(&selector(css))
        .next()
        .map_or_else(Vec::new, |el| successful_controls(&el.html()))
}

/// How many elements match `css` — e.g. the inbox's pending-target rows.
pub fn count(html: &str, css: &str) -> usize {
    let doc = Html::parse_document(html);
    doc.select(&selector(css)).count()
}

/// Whether any element matches `css`.
pub fn matches(html: &str, css: &str) -> bool {
    let doc = Html::parse_document(html);
    doc.select(&selector(css)).next().is_some()
}

/// The value of `attr` on the first element matching `css`, if present.
pub fn attr(html: &str, css: &str, attr: &str) -> Option<String> {
    let doc = Html::parse_document(html);
    doc.select(&selector(css))
        .next()
        .and_then(|el| el.value().attr(attr).map(str::to_owned))
}

/// Whether any element matching `css` has text content containing `needle`.
/// Scopes a text assertion to a specific element (e.g. a `.hint` or a
/// `.banner.ok`) rather than the whole page, so an incidental occurrence of the
/// phrase elsewhere can't satisfy it.
pub fn text_contains(html: &str, css: &str, needle: &str) -> bool {
    let doc = Html::parse_document(html);
    doc.select(&selector(css))
        .any(|el| el.text().collect::<String>().contains(needle))
}

/// The trimmed text content of every element matching `css`, in document
/// order — for an assertion on the whole text rather than a substring.
pub fn texts(html: &str, css: &str) -> Vec<String> {
    let doc = Html::parse_document(html);
    doc.select(&selector(css))
        .map(|el| el.text().collect::<String>().trim().to_owned())
        .collect()
}

/// Whether a `div.field` flagged `invalid` that contains `input[name=field]`
/// shows an error (`.error`) whose text contains `message`. This ties the
/// `invalid` styling, the offending field, and the message together — the
/// contract the substring check could only approximate.
pub fn field_error(html: &str, field: &str, message: &str) -> bool {
    let doc = Html::parse_document(html);
    let field_sel = selector("div.field.invalid");
    let input_sel = selector("input[name]");
    let error_sel = selector(".error");
    doc.select(&field_sel).any(|fld| {
        let is_target = fld
            .select(&input_sel)
            .any(|el| el.value().attr("name") == Some(field));
        is_target
            && fld
                .select(&error_sel)
                .any(|e| e.text().collect::<String>().contains(message))
    })
}

/// The form's `hx-post` URL — the target a browser+htmx would POST the rendered
/// form to.
pub fn form_post_url(html: &str) -> Option<String> {
    attr(html, "form[hx-post]", "hx-post")
}

/// Every form control the browser would submit, as `(name, value)`, in
/// document order: each non-`disabled` `input` and `select` with a `name`.
/// Text/number/hidden inputs contribute their decoded `value`; a checkbox
/// or radio button contributes only when `checked` (its `value`, or `"on"`
/// by default); a menu contributes its chosen option's value. Disabled
/// controls are omitted, exactly as a browser omits them.
pub fn successful_controls(html: &str) -> Vec<(String, String)> {
    let doc = Html::parse_document(html);
    let mut out = Vec::new();
    for el in doc.select(&selector("input[name], select[name]")) {
        let v = el.value();
        if v.attr("disabled").is_some() {
            continue;
        }
        let Some(name) = v.attr("name") else { continue };
        if v.name() == "select" {
            if let Some(value) = select_state(el).selected {
                out.push((name.to_owned(), value));
            }
        } else if matches!(v.attr("type"), Some("checkbox" | "radio")) {
            if v.attr("checked").is_some() {
                out.push((name.to_owned(), v.attr("value").unwrap_or("on").to_owned()));
            }
        } else {
            out.push((
                name.to_owned(),
                v.attr("value").unwrap_or_default().to_owned(),
            ));
        }
    }
    out
}
