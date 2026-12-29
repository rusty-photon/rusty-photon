//! The review page's goals editor (`docs/services/ui-htmx.md` § The
//! goals editor): each goal rests as a chip and opens in place as an
//! editor row, both rendered by the BFF from the same fields, and the
//! goals card says what a save would change against what rp held when
//! the page was read.
//!
//! A goal's fields are named by its key, `goal[<key>][<field>]`: a
//! stored goal's index, or a random key the BFF gives the row **Add
//! goal** appends. A chip sends its goal's fields as hidden inputs and a
//! row its controls, so a submission is grouped by key, in the order the
//! keys appear, never zipped by column. Within a goal, a `fill` value
//! from **Settings in use** stands for `readout_mode`, `gain` and
//! `offset`; without one the three fields are read.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::time::Duration;

use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use maud::{html, Html};
use serde_json::{json, Map, Value};
use tracing::debug;

use super::{config_join, form_value, ConfigJoin, BINNING_FLAG, GOAL_FLAG, MODE_FLAG};
use crate::AppState;

/// The sub length menus' **Other…**: the value that swaps the menu for a
/// typed duration. No humantime duration reads as it.
const OTHER_DURATION: &str = "other";

/// The **Goal** menu's values: the goal asks for frames, or for an
/// integration.
const FRAMES_FORM: &str = "frames";
const INTEGRATION_FORM: &str = "integration";

/// The label of a menu's blank entry: a goal that names nothing yet.
const BLANK_CHOICE: &str = "—";

/// The blank entry **Settings in use** rests on: no choice to fill the
/// camera settings with.
const FILL_PROMPT: &str = "choose to fill…";

/// What every control that asks for a goal's fragment includes: the whole
/// goals card, so the answer can say what the page changes.
const GOALS_CARD: &str = "#goals";

/// The element **Unsaved changes** is drawn in: every goal fragment fills
/// it out of band, and an open row's own request for it in place.
const UNSAVED_ID: &str = "goals-unsaved";

// --- the goal ---------------------------------------------------------------

/// One acquisition goal as the page holds it: the tool wire shape's
/// fields as the text an input carries, in the goal's own form. A camera
/// setting the goal leaves
/// unset (rp.md § Goal camera settings) is an empty string.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct Goal {
    pub(super) filter: String,
    pub(super) binning: String,
    pub(super) ask: Ask,
    pub(super) readout_mode: String,
    pub(super) gain: String,
    pub(super) offset: String,
}

/// What a goal asks for, and so its form (rp.md § Goal forms).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) enum Ask {
    /// A fixed goal: `count` frames of `exposure`.
    Frames { exposure: String, count: String },
    /// A time goal: an integration, in subs of `fallback_sub` while the
    /// planner knows no better length.
    Integration {
        integration: String,
        fallback_sub: String,
    },
}

impl Default for Ask {
    /// A blank goal opens on frames.
    fn default() -> Self {
        Self::Frames {
            exposure: String::new(),
            count: String::new(),
        }
    }
}

impl Ask {
    /// The form's value in the **Goal** menu.
    const fn form(&self) -> &'static str {
        match self {
            Self::Frames { .. } => FRAMES_FORM,
            Self::Integration { .. } => INTEGRATION_FORM,
        }
    }

    /// The form's own fields, named as rp's wire names them.
    fn fields(&self) -> [(&'static str, &str); 2] {
        match self {
            Self::Frames { exposure, count } => {
                [("exposure_duration", exposure), ("desired_count", count)]
            }
            Self::Integration {
                integration,
                fallback_sub,
            } => [("integration", integration), ("fallback_sub", fallback_sub)],
        }
    }

    /// The length of the goal's subs: the exposure, or the fallback sub.
    fn sub(&self) -> &str {
        match self {
            Self::Frames { exposure, .. } => exposure,
            Self::Integration { fallback_sub, .. } => fallback_sub,
        }
    }

    /// The integration a target's one panel asks for: a fixed goal's
    /// count times its exposure. `None` when a field does not read.
    fn asked(&self) -> Option<Duration> {
        match self {
            Self::Frames { exposure, count } => Some(
                humantime::parse_duration(exposure)
                    .ok()?
                    .saturating_mul(count.parse::<u32>().ok()?),
            ),
            Self::Integration { integration, .. } => humantime::parse_duration(integration).ok(),
        }
    }

    /// The same ask as an integration: frames become their count times
    /// their exposure, in subs of it. What does not read, or is zero,
    /// carries nothing over, and its field waits blank.
    fn into_integration(self) -> Self {
        let integration = self
            .asked()
            .filter(|asked| !asked.is_zero())
            .map_or_default(|asked| humantime::format_duration(asked).to_string());
        match self {
            Self::Frames { exposure, .. } => Self::Integration {
                integration,
                fallback_sub: exposure,
            },
            time_goal @ Self::Integration { .. } => time_goal,
        }
    }

    /// The same ask as frames: an integration becomes as many frames of
    /// its fallback sub as reach it, as [`Self::into_integration`] carries
    /// what reads.
    fn into_frames(self) -> Self {
        let asked = self.asked().filter(|asked| !asked.is_zero());
        match self {
            Self::Integration { fallback_sub, .. } => {
                let sub = humantime::parse_duration(&fallback_sub).ok();
                let count =
                    asked
                        .zip(sub.filter(|sub| !sub.is_zero()))
                        .map_or_default(|(asked, sub)| {
                            asked.as_nanos().div_ceil(sub.as_nanos()).to_string()
                        });
                Self::Frames {
                    exposure: fallback_sub,
                    count,
                }
            }
            fixed @ Self::Frames { .. } => fixed,
        }
    }
}

/// What rp counts of a goal's good frames, by the goal's form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
pub(super) enum Good {
    /// A fixed goal's good frames.
    Frames(u32),
    /// A time goal's good frames' summed exposure.
    Integration(Duration),
}

impl Good {
    /// One goal's entry of rp's progress list (rp.md § Progress
    /// derivation): a time goal's `good_integration`, a fixed goal's
    /// `good`. `None` for an entry of neither form.
    pub(super) fn from_wire(entry: &Value) -> Option<Self> {
        if let Some(integration) = entry.get("good_integration").and_then(Value::as_str) {
            return humantime::parse_duration(integration)
                .ok()
                .map(Self::Integration);
        }
        entry.get("desired_count")?;
        let good = entry.get("good").and_then(Value::as_u64)?;
        u32::try_from(good).ok().map(Self::Frames)
    }
}

/// What a goal's bar draws: what rp counts of it against what the page
/// asks, over the target's panels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Bar {
    Frames { good: u32, count: u32 },
    Integration { good: Duration, asked: Duration },
}

impl Bar {
    /// Whether the goal has what it asks for.
    pub(super) fn is_met(self) -> bool {
        match self {
            Self::Frames { good, count } => good >= count,
            Self::Integration { good, asked } => good >= asked,
        }
    }

    /// The `<progress>`'s value and maximum: frames, or whole seconds, the
    /// value never past the maximum.
    pub(super) fn value_and_max(self) -> (u64, u64) {
        match self {
            Self::Frames { good, count } => (u64::from(good.min(count)), u64::from(count)),
            Self::Integration { good, asked } => (good.min(asked).as_secs(), asked.as_secs()),
        }
    }
}

impl Goal {
    /// A goal object of rp's tool wire (`list_targets` / `get_target`
    /// output), which omits a camera setting the goal leaves unset.
    pub(super) fn from_wire(goal: &Value) -> Self {
        let text = |key: &str| {
            goal.get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let integer = |key: &str| {
            goal.get(key)
                .and_then(Value::as_i64)
                .map_or_default(|n| n.to_string())
        };
        Self {
            filter: text("filter"),
            binning: text("binning"),
            ask: if goal.get("integration").is_some() || goal.get("fallback_sub").is_some() {
                Ask::Integration {
                    integration: text("integration"),
                    fallback_sub: text("fallback_sub"),
                }
            } else {
                Ask::Frames {
                    exposure: text("exposure_duration"),
                    count: goal
                        .get("desired_count")
                        .and_then(Value::as_u64)
                        .unwrap_or_default()
                        .to_string(),
                }
            },
            readout_mode: text("readout_mode"),
            gain: integer("gain"),
            offset: integer("offset"),
        }
    }

    /// The inbox's one-line summary of the goal of a target of `panels`
    /// panels (1 for a single frame): `12 × 5m Ha 1x1`, or `6h 51m L 1x1 ·
    /// fallback sub 2m` for a time goal, then each camera setting the goal
    /// names — `· High Gain Mode 16BIT · gain 30 · offset 30`. A mosaic's
    /// asks times the panels, since every panel is to take what the goal
    /// asks (`24 × 5m Ha 1x1` for 12 a panel of two); a count or an
    /// integration that does not read reads as written.
    pub(super) fn summary(&self, panels: u16) -> String {
        let mut summary = match &self.ask {
            Ask::Frames { exposure, count } => format!(
                "{} × {exposure} {} {}",
                count_over(count, panels),
                self.filter,
                self.binning
            ),
            Ask::Integration {
                integration,
                fallback_sub,
            } => {
                let asked = match humantime::parse_duration(integration) {
                    Ok(asked) if panels > 1 => {
                        humantime::format_duration(asked.saturating_mul(u32::from(panels)))
                            .to_string()
                    }
                    Ok(_) | Err(_) => integration.clone(),
                };
                format!(
                    "{asked} {} {} · fallback sub {fallback_sub}",
                    self.filter, self.binning
                )
            }
        };
        let camera = self.camera();
        if !camera.is_unset() {
            summary.push_str(" · ");
            summary.push_str(&camera.label());
        }
        summary
    }

    /// Every field empty, whichever form is chosen: an unused blank row
    /// from "Add goal".
    pub(super) fn is_blank(&self) -> bool {
        self.filter.is_empty()
            && self.binning.is_empty()
            && self.ask.fields().iter().all(|(_, value)| value.is_empty())
            && self.readout_mode.is_empty()
            && self.gain.is_empty()
            && self.offset.is_empty()
    }

    /// The goal's three camera settings, as one choice of **Settings in
    /// use**.
    fn camera(&self) -> CameraSetting {
        CameraSetting {
            readout_mode: self.readout_mode.clone(),
            gain: self.gain.clone(),
            offset: self.offset.clone(),
        }
    }

    /// Whether rp counts this goal's frames and `other`'s alike: every
    /// field but what is asked is the same (rp.md § Goal camera settings)
    /// — a fixed goal's count, and a time goal's integration and its
    /// fallback sub, which counts no frame.
    /// A goal counted otherwise than the one rp holds shows no bar, since
    /// rp counts its frames afresh once it is saved.
    fn counted_as(&self, other: &Self) -> bool {
        self.filter == other.filter
            && self.binning == other.binning
            && match (&self.ask, &other.ask) {
                (Ask::Frames { exposure, .. }, Ask::Frames { exposure: held, .. }) => {
                    exposure == held
                }
                (Ask::Integration { .. }, Ask::Integration { .. }) => true,
                (Ask::Frames { .. }, Ask::Integration { .. })
                | (Ask::Integration { .. }, Ask::Frames { .. }) => false,
            }
            && self.camera() == other.camera()
    }

    /// The goal's own fields, in its form, named as a chip carries them.
    fn fields(&self) -> [(&'static str, &str); 8] {
        let [asked, sub] = self.ask.fields();
        [
            ("filter", &self.filter),
            ("binning", &self.binning),
            ("form", self.ask.form()),
            asked,
            sub,
            ("readout_mode", &self.readout_mode),
            ("gain", &self.gain),
            ("offset", &self.offset),
        ]
    }

    /// The goal's camera settings abbreviated as its chip reads them
    /// (`HGM g56`); `None` when it names none.
    pub(super) fn camera_abbreviation(&self) -> Option<String> {
        let camera = self.camera();
        (!camera.is_unset()).then(|| camera.abbreviation())
    }

    /// The chip's words: `L 100 × 1m`, or a time goal's integration asked
    /// and then the good integration its `bar` counts, `L 6h 51m · 2h 10m`,
    /// and the binning when it is not `1x1`, so two goals that differ only
    /// in binning read apart. A mosaic asks its integration of every panel,
    /// so its good integration names what they are asked between them, `L
    /// 2h 0m · 5h 10m of 8h 0m`.
    fn chip_label(&self, bar: Option<Bar>, panels: u16) -> String {
        let asks = match (&self.ask, bar) {
            (Ask::Frames { exposure, count }, _) => format!("{count} × {exposure}"),
            (Ask::Integration { integration, .. }, Some(Bar::Integration { good, asked })) => {
                let good = integration_span(good);
                let of = if panels > 1 {
                    format!(" of {}", integration_span(asked))
                } else {
                    String::new()
                };
                format!("{} · {good}{of}", span_text(integration, 1))
            }
            (Ask::Integration { integration, .. }, _) => span_text(integration, 1),
        };
        self.with_binning(format!("{} {asks}", self.filter))
            .trim()
            .to_string()
    }

    /// The goal's words in the list, after its filter, for a target of
    /// `panels` panels: `31/50 × 5m` with its `bar` and `50 × 5m` without,
    /// `6h 51m · 2h 10m` and `6h 51m` for a time goal, then the binning when
    /// it is not `1x1`.
    pub(super) fn line_words(&self, bar: Option<Bar>, panels: u16) -> String {
        self.with_binning(match (&self.ask, bar) {
            (Ask::Frames { exposure, .. }, Some(Bar::Frames { good, count })) => {
                format!("{good}/{count} × {exposure}")
            }
            (Ask::Frames { exposure, count }, _) => {
                format!("{} × {exposure}", count_over(count, panels))
            }
            (Ask::Integration { .. }, Some(Bar::Integration { good, asked })) => {
                format!("{} · {}", integration_span(asked), integration_span(good))
            }
            (Ask::Integration { integration, .. }, _) => span_text(integration, panels),
        })
    }

    /// `words` with the binning after them when it is not `1x1`.
    fn with_binning(&self, mut words: String) -> String {
        if !self.binning.is_empty() && self.binning != "1x1" {
            words.push(' ');
            words.push_str(&self.binning);
        }
        words
    }
}

/// A goal's frame count over `panels` panels; as written when it is not a
/// whole number.
fn count_over(count: &str, panels: u16) -> String {
    count.parse::<u32>().map_or_else(
        |_| count.to_string(),
        |count| count.saturating_mul(u32::from(panels)).to_string(),
    )
}

/// A goal's integration over `panels` panels as the page reads one
/// ([`integration_span`]); as written when it does not read.
fn span_text(integration: &str, panels: u16) -> String {
    humantime::parse_duration(integration).map_or_else(
        |_| integration.to_string(),
        |asked| integration_span(asked.saturating_mul(u32::from(panels))),
    )
}

/// A goal's three camera settings (rp.md § Goal camera settings): one
/// choice of **Settings in use**. A blank setting is one the goal leaves
/// unset.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct CameraSetting {
    readout_mode: String,
    gain: String,
    offset: String,
}

impl CameraSetting {
    /// All three unset: the camera's own settings.
    const fn is_unset(&self) -> bool {
        self.readout_mode.is_empty() && self.gain.is_empty() && self.offset.is_empty()
    }

    /// The quick fill's option value: gain, offset and then the mode,
    /// separated by `|`, so a mode name is whole after the second `|`
    /// whatever it holds.
    fn option_value(&self) -> String {
        format!("{}|{}|{}", self.gain, self.offset, self.readout_mode)
    }

    /// The setting a quick fill option's value names, each part trimmed;
    /// `None` for a value that names none, the menu's blank entry among
    /// them.
    fn from_option_value(value: &str) -> Option<Self> {
        let mut parts = value.splitn(3, '|');
        let gain = parts.next()?.trim().to_string();
        let offset = parts.next()?.trim().to_string();
        let readout_mode = parts.next()?.trim().to_string();
        Some(Self {
            readout_mode,
            gain,
            offset,
        })
    }

    /// The menu's words for it: each setting named —
    /// `PhotoGraphic DSO 16BIT · gain 30 · offset 30` — or the camera's
    /// own settings when it names none.
    fn label(&self) -> String {
        let mut parts = Vec::new();
        if !self.readout_mode.is_empty() {
            parts.push(self.readout_mode.clone());
        }
        if !self.gain.is_empty() {
            parts.push(format!("gain {}", self.gain));
        }
        if !self.offset.is_empty() {
            parts.push(format!("offset {}", self.offset));
        }
        if parts.is_empty() {
            "camera's own settings".to_string()
        } else {
            parts.join(" · ")
        }
    }

    /// The chip's abbreviation: the mode's initials and the gain and
    /// offset as `g` and `o` — `HGM g56` for `High Gain Mode 16BIT` at
    /// gain 56. A word that starts with no letter (`16BIT`) adds no
    /// initial; a mode with no such word is written whole.
    fn abbreviation(&self) -> String {
        let mut parts = Vec::new();
        if !self.readout_mode.is_empty() {
            let initials: String = self
                .readout_mode
                .split_whitespace()
                .filter_map(|word| word.chars().next())
                .filter(|c| c.is_alphabetic())
                .flat_map(char::to_uppercase)
                .collect();
            parts.push(if initials.is_empty() {
                self.readout_mode.clone()
            } else {
                initials
            });
        }
        if !self.gain.is_empty() {
            parts.push(format!("g{}", self.gain));
        }
        if !self.offset.is_empty() {
            parts.push(format!("o{}", self.offset));
        }
        parts.join(" ")
    }

    /// The menu's order: by mode, then gain and offset by number.
    fn sort_key(&self) -> (String, Option<i64>, Option<i64>, String, String) {
        (
            self.readout_mode.clone(),
            self.gain.parse().ok(),
            self.offset.parse().ok(),
            self.gain.clone(),
            self.offset.clone(),
        )
    }
}

// --- what rp held -----------------------------------------------------------

/// What rp held for the target's goals when the page was read: the goals
/// card carries it in its `held` field, outside the goals, so every
/// fragment answer can tell what a save would change, a removed goal
/// included.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct Held {
    /// The target's panels (1 for a single frame): a goal's bar counts
    /// its count on every panel.
    panels: u16,
    /// Each stored goal under its key, in goal order.
    goals: Vec<HeldGoal>,
}

/// One stored goal as rp held it, and what rp counts of it — a mosaic's
/// summed over its panels, each panel's capped at what the goal asks.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct HeldGoal {
    key: String,
    goal: Goal,
    good: Option<Good>,
    /// What rp counts of a mosaic's goal on each panel, uncapped, in
    /// panel order; `None` for a single frame, or a mosaic whose panels
    /// rp reports none of (its field unknown, rp.md § Mosaics).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    panel_good: Option<Vec<Good>>,
}

/// What rp counts of a goal: over the whole target, or panel by panel.
enum Counted<T> {
    Whole(T),
    Panels(Vec<T>),
}

impl<T: Copy + Default + Ord> Counted<T> {
    /// The sum, each panel's capped at `cap`; what rp sums itself as it is.
    fn sum(self, cap: T, add: impl Fn(T, T) -> T) -> T {
        match self {
            Self::Whole(good) => good,
            Self::Panels(panels) => panels
                .into_iter()
                .fold(T::default(), |sum, good| add(sum, good.min(cap))),
        }
    }
}

impl HeldGoal {
    /// What rp counts of the goal, `read` from each figure in the goal's
    /// form: its panels' figures where rp reports them, else its own sum.
    /// That sum caps a mosaic's panels at what rp holds, so it stands only
    /// while the page asks the same (`as_held`). `None` when neither
    /// serves.
    fn counted<T>(
        &self,
        panels: u16,
        as_held: bool,
        read: impl Fn(Good) -> Option<T>,
    ) -> Option<Counted<T>> {
        match &self.panel_good {
            Some(goods) => goods
                .iter()
                .copied()
                .map(read)
                .collect::<Option<Vec<T>>>()
                .map(Counted::Panels),
            None if panels > 1 && !as_held => None,
            None => self.good.and_then(read).map(Counted::Whole),
        }
    }
}

impl Default for Held {
    /// Holding nothing, on a single frame.
    fn default() -> Self {
        Self {
            panels: 1,
            goals: Vec::new(),
        }
    }
}

impl Held {
    /// The goals rp holds for a target of `panels` panels, each under its
    /// index, with what rp counts of it in its entry of rp's progress
    /// (`progress` is index-aligned with `goals`).
    pub(super) fn stored(goals: &[Goal], progress: &[Option<Good>], panels: u16) -> Self {
        Self {
            panels,
            goals: goals
                .iter()
                .enumerate()
                .map(|(index, goal)| HeldGoal {
                    key: index.to_string(),
                    goal: goal.clone(),
                    good: progress.get(index).copied().flatten(),
                    panel_good: None,
                })
                .collect(),
        }
    }

    /// With a mosaic's panels' progress as rp reports it (`get_target`'s
    /// `panels`, each panel's per-goal list index-aligned with the
    /// goals): what rp counts of each goal on every panel. A goal some panel
    /// reports no entry for keeps none.
    pub(super) fn with_panel_progress(mut self, panels: &[Vec<Option<Good>>]) -> Self {
        if panels.is_empty() {
            return self;
        }
        for (index, held) in self.goals.iter_mut().enumerate() {
            held.panel_good = panels
                .iter()
                .map(|panel| panel.get(index).copied().flatten())
                .collect();
        }
        self
    }

    /// The `held` field a form or fragment request submits. One missing
    /// or unreadable holds nothing, so every goal reads as new.
    fn from_form(pairs: &[(String, String)]) -> Self {
        let Some(field) = form_value(pairs, "held") else {
            return Self::default();
        };
        serde_json::from_str(field).unwrap_or_else(|err| {
            debug!(error = %err, "the goals card's held field does not read; it holds nothing");
            Self::default()
        })
    }

    /// The `held` field's value.
    fn field(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// The goal rp held under `key`.
    fn goal(&self, key: &str) -> Option<&HeldGoal> {
        self.goals.iter().find(|held| held.key == key)
    }
}

/// How a goal on the page stands against what rp held under its key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Standing {
    /// rp holds the goal as the page has it.
    AsHeld,
    /// rp holds a goal under its key, which differs in some field.
    Changed,
    /// rp holds no goal under its key: **Add goal** appended it.
    New,
}

/// How the goals on the page differ from what rp held: the goals changed,
/// the goals added and the stored goals removed. A blank goal is none of
/// them, since a save drops it.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct Unsaved {
    changed: usize,
    added: usize,
    removed: usize,
}

impl Unsaved {
    /// How `goals`, the goals on the page, differ from `held`.
    pub(super) fn of(goals: &[GoalEntry], held: &Held) -> Self {
        let present: Vec<&GoalEntry> = goals
            .iter()
            .filter(|entry| !entry.goal.is_blank())
            .collect();
        let standing = |wanted: Standing| {
            present
                .iter()
                .filter(|entry| entry.standing(held) == wanted)
                .count()
        };
        Self {
            changed: standing(Standing::Changed),
            added: standing(Standing::New),
            removed: held
                .goals
                .iter()
                .filter(|stored| !present.iter().any(|entry| entry.key == stored.key))
                .count(),
        }
    }

    /// Whether a save would change anything.
    const fn any(self) -> bool {
        self.changed > 0 || self.added > 0 || self.removed > 0
    }

    /// The counts the banner names: `1 changed · 1 removed`.
    fn detail(self) -> String {
        [
            (self.changed, "changed"),
            (self.added, "new"),
            (self.removed, "removed"),
        ]
        .iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, word)| format!("{count} {word}"))
        .collect::<Vec<_>>()
        .join(" · ")
    }
}

/// Each stored goal's bar as its chip draws it ([`GoalEntry::bar`]): what
/// rp counts of it against what it asks, for a mosaic of `panels` panels
/// what it asks times the panels against the sum over them, each panel's
/// capped at what the goal asks; `None` for a goal rp reports no progress
/// for, or that asks for nothing above 0 the page can read. `progress` is
/// index-aligned with `goals`, and `panel_progress` lists a mosaic's
/// panels' progress, each index-aligned with `goals`.
pub(super) fn stored_bars(
    goals: &[Goal],
    progress: &[Option<Good>],
    panel_progress: &[Vec<Option<Good>>],
    panels: u16,
) -> Vec<Option<Bar>> {
    let held = Held::stored(goals, progress, panels).with_panel_progress(panel_progress);
    goals
        .iter()
        .enumerate()
        .map(|(index, goal)| GoalEntry::stored(index, goal.clone()).bar(&held))
        .collect()
}

// --- a goal on the page -----------------------------------------------------

/// How a goal is drawn: at rest as a chip, or open as its editor row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum GoalView {
    Chip,
    Row,
}

/// One goal of the editor: its key, its fields, and how it is drawn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct GoalEntry {
    pub(super) key: String,
    pub(super) goal: Goal,
    pub(super) view: GoalView,
    /// The row's sub length, its exposure or its fallback sub, is a typed
    /// duration: **Other…** was chosen.
    typed_sub: bool,
}

impl GoalEntry {
    /// The stored goal at `index`, resting as a chip.
    pub(super) fn stored(index: usize, goal: Goal) -> Self {
        Self {
            key: index.to_string(),
            goal,
            view: GoalView::Chip,
            typed_sub: false,
        }
    }

    /// The blank row **Add goal** appends, under a key of its own.
    fn blank() -> Self {
        Self {
            key: fresh_key(),
            goal: Goal::default(),
            view: GoalView::Row,
            typed_sub: false,
        }
    }

    /// How the goal stands against what rp held under its key.
    fn standing(&self, held: &Held) -> Standing {
        match held.goal(&self.key) {
            None => Standing::New,
            Some(stored) if stored.goal == self.goal => Standing::AsHeld,
            Some(_) => Standing::Changed,
        }
    }

    /// The goal's bar: what rp counts of it against what the page asks,
    /// times the target's panels, while rp counts the goal's frames as the
    /// page has it. A mosaic's caps each panel at what the page asks, as
    /// rp caps them at what it holds, so a changed count or integration
    /// reads what rp reads once it is saved; without its panels, only what
    /// rp holds has a bar. `None` for a goal rp holds no progress for, one
    /// counted otherwise, or one that asks for nothing above 0 the page
    /// can read.
    fn bar(&self, held: &Held) -> Option<Bar> {
        let stored = held.goal(&self.key)?;
        if !self.goal.counted_as(&stored.goal) {
            return None;
        }
        let panels = u32::from(held.panels);
        match (&self.goal.ask, &stored.goal.ask) {
            (Ask::Frames { count, .. }, Ask::Frames { count: rps, .. }) => {
                let count = count.parse::<u32>().ok().filter(|count| *count > 0)?;
                let as_held = rps.parse::<u32>().ok() == Some(count);
                let good = stored.counted(held.panels, as_held, |good| match good {
                    Good::Frames(good) => Some(good),
                    Good::Integration(_) => None,
                })?;
                Some(Bar::Frames {
                    good: good.sum(count, u32::saturating_add),
                    count: count.saturating_mul(panels),
                })
            }
            (
                Ask::Integration { integration, .. },
                Ask::Integration {
                    integration: rps, ..
                },
            ) => {
                let asked = humantime::parse_duration(integration)
                    .ok()
                    .filter(|asked| !asked.is_zero())?;
                let as_held = humantime::parse_duration(rps).ok() == Some(asked);
                let good = stored.counted(held.panels, as_held, |good| match good {
                    Good::Integration(good) => Some(good),
                    Good::Frames(_) => None,
                })?;
                Some(Bar::Integration {
                    good: good.sum(asked, Duration::saturating_add),
                    asked: asked.saturating_mul(panels),
                })
            }
            (Ask::Frames { .. }, Ask::Integration { .. })
            | (Ask::Integration { .. }, Ask::Frames { .. }) => None,
        }
    }

    /// Open the goal as its editor row.
    pub(super) const fn open(&mut self) {
        self.view = GoalView::Row;
    }
}

/// A key for a goal **Add goal** appends: a random token, so it never
/// meets a stored goal's index or another added row's key. std's
/// `RandomState` is seeded from the operating system's randomness, and
/// each one hashes with keys of its own.
fn fresh_key() -> String {
    format!("n{:016x}", RandomState::new().build_hasher().finish())
}

/// A goal field's name: `goal[<key>][<field>]`.
fn field_name(key: &str, field: &str) -> String {
    format!("goal[{key}][{field}]")
}

/// The key and field a `goal[<key>][<field>]` name carries. A key is
/// letters and digits, as the BFF gives them, so it rides a fragment's
/// URL as it is.
fn parse_field_name(name: &str) -> Option<(&str, &str)> {
    let rest = name.strip_prefix("goal[")?;
    let (key, rest) = rest.split_once("][")?;
    let field = rest.strip_suffix(']')?;
    let key_ok = !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric());
    (key_ok && !field.is_empty() && !field.contains(']')).then_some((key, field))
}

/// One goal's submitted fields, in submission order.
struct Submitted<'a> {
    key: &'a str,
    fields: Vec<(&'a str, &'a str)>,
}

impl Submitted<'_> {
    /// The field's value; the last one where a field came twice.
    fn get(&self, field: &str) -> Option<&str> {
        self.fields
            .iter()
            .rev()
            .find(|(name, _)| *name == field)
            .map(|(_, value)| *value)
    }

    fn text(&self, field: &str) -> String {
        self.get(field).unwrap_or_default().trim().to_string()
    }

    /// What the goal asks, in the form its **Goal** menu names, and
    /// whether its sub length is to be typed (**Other…** was chosen).
    ///
    /// The fields are the form's own; when a submission carries the other
    /// form's instead — the menu was just changed, and the row's answer has
    /// not landed — what those ask is carried over. A submission that names
    /// no form has the one whose fields it carries.
    fn ask(&self) -> (Ask, bool) {
        let carries_integration =
            self.get("integration").is_some() || self.get("fallback_sub").is_some();
        let carries_frames =
            self.get("exposure_duration").is_some() || self.get("desired_count").is_some();
        let wants_integration = self
            .get("form")
            .map_or(carries_integration, |form| form.trim() == INTEGRATION_FORM);
        let reads_integration = if wants_integration {
            carries_integration || !carries_frames
        } else {
            carries_integration && !carries_frames
        };
        let (sub_field, asked) = if reads_integration {
            ("fallback_sub", self.text("integration"))
        } else {
            ("exposure_duration", self.text("desired_count"))
        };
        let mut sub = self.text(sub_field);
        let typed_sub = sub == OTHER_DURATION;
        if typed_sub {
            sub.clear();
        }
        let ask = if reads_integration {
            Ask::Integration {
                integration: asked,
                fallback_sub: sub,
            }
        } else {
            Ask::Frames {
                exposure: sub,
                count: asked,
            }
        };
        let ask = if wants_integration {
            ask.into_integration()
        } else {
            ask.into_frames()
        };
        (ask, typed_sub)
    }

    fn entry(&self) -> GoalEntry {
        // The quick fill rests on its blank entry, so a value is the
        // choice just made.
        let fill = self.get("fill").and_then(CameraSetting::from_option_value);
        let CameraSetting {
            readout_mode,
            gain,
            offset,
        } = fill.unwrap_or_else(|| CameraSetting {
            readout_mode: self.text("readout_mode"),
            gain: self.text("gain"),
            offset: self.text("offset"),
        });
        let (ask, typed_sub) = self.ask();
        GoalEntry {
            key: self.key.to_string(),
            goal: Goal {
                filter: self.text("filter"),
                binning: self.text("binning"),
                ask,
                readout_mode,
                gain,
                offset,
            },
            view: if self.get("open").is_some() {
                GoalView::Row
            } else {
                GoalView::Chip
            },
            typed_sub,
        }
    }
}

/// The goals a form or a fragment request submits: the `goal[…]` fields
/// grouped by key, in the order the keys first appear, each field
/// trimmed. A chip sends its goal's fields as hidden inputs, a row its
/// controls and its `open` marker, so a goal is drawn again as it was
/// submitted.
pub(super) fn submitted_goals(pairs: &[(String, String)]) -> Vec<GoalEntry> {
    let mut goals: Vec<Submitted<'_>> = Vec::new();
    for (name, value) in pairs {
        let Some((key, field)) = parse_field_name(name) else {
            continue;
        };
        let entry = (field, value.as_str());
        if let Some(goal) = goals.iter_mut().find(|goal| goal.key == key) {
            goal.fields.push(entry);
        } else {
            goals.push(Submitted {
                key,
                fields: vec![entry],
            });
        }
    }
    goals.iter().map(Submitted::entry).collect()
}

// --- the goals `set_goals` takes --------------------------------------------

/// A goal's field errors: the camera settings whose integer-ness the BFF
/// checks itself.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct GoalRowErrors {
    gain: Option<String>,
    offset: Option<String>,
}

impl GoalRowErrors {
    pub(super) const fn any(&self) -> bool {
        self.gain.is_some() || self.offset.is_some()
    }
}

/// Why a submitted goal set cannot be sent to `set_goals`.
#[derive(Debug, Default)]
pub(super) struct GoalSetRejected {
    /// The first goal whose frame count is not a whole number, and the
    /// form's banner naming it.
    pub(super) count: Option<(usize, String)>,
    /// Each goal's field errors, index-aligned with the goals.
    pub(super) rows: Vec<GoalRowErrors>,
}

/// A goal's camera-setting field (`gain`, `offset`): blank leaves the
/// setting out of the goal, so the camera's own value stands; an integer
/// is sent as that integer. Only integer-ness is checked here — what the
/// camera takes is rp's to judge, surfaced from its own error.
pub(super) fn parse_setting(raw: &str) -> Result<Option<i64>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    trimmed.parse().map(Some).map_err(|_| {
        "not a whole number — an integer, or blank to leave the camera's own value".to_string()
    })
}

/// The goal objects `set_goals` takes, one per goal, in order. Strings
/// pass through untouched — binning, duration and readout-mode
/// validation is rp's (`GoalWire`'s per-field errors) — and a blank
/// camera setting is left out of its goal. The BFF checks numeric-ness
/// only: a frame count that is not a whole number, or a gain or offset
/// that is not an integer, rejects the set.
pub(super) fn wire_goals(goals: &[GoalEntry]) -> Result<Vec<Value>, GoalSetRejected> {
    let mut wire = Vec::with_capacity(goals.len());
    let mut rejected = GoalSetRejected::default();
    for (index, GoalEntry { goal, .. }) in goals.iter().enumerate() {
        let ask = match &goal.ask {
            Ask::Frames { exposure, count } => {
                if let Ok(number) = count.parse::<u32>() {
                    Some([
                        ("exposure_duration", json!(exposure)),
                        ("desired_count", json!(number)),
                    ])
                } else {
                    rejected.count.get_or_insert_with(|| {
                        (
                            index,
                            format!(
                                "goal {}: frame count {count:?} is not a whole number",
                                index.saturating_add(1)
                            ),
                        )
                    });
                    None
                }
            }
            Ask::Integration {
                integration,
                fallback_sub,
            } => Some([
                ("integration", json!(integration)),
                ("fallback_sub", json!(fallback_sub)),
            ]),
        };
        let gain = parse_setting(&goal.gain);
        let offset = parse_setting(&goal.offset);
        rejected.rows.push(GoalRowErrors {
            gain: gain.as_ref().err().cloned(),
            offset: offset.as_ref().err().cloned(),
        });
        if let (Some(ask), Ok(gain), Ok(offset)) = (ask, gain, offset) {
            let mut object = Map::new();
            object.insert("filter".to_string(), json!(goal.filter));
            object.insert("binning".to_string(), json!(goal.binning));
            object.extend(ask.map(|(field, value)| (field.to_string(), value)));
            if !goal.readout_mode.is_empty() {
                object.insert("readout_mode".to_string(), json!(goal.readout_mode));
            }
            if let Some(gain) = gain {
                object.insert("gain".to_string(), json!(gain));
            }
            if let Some(offset) = offset {
                object.insert("offset".to_string(), json!(offset));
            }
            wire.push(Value::Object(object));
        }
    }
    if rejected.count.is_some() || rejected.rows.iter().any(GoalRowErrors::any) {
        Err(rejected)
    } else {
        Ok(wire)
    }
}

/// The goal rp's `set_goals` refusal names — its message starts
/// `goals[<index>].<field>: …` (rp.md § Plan schema and validation).
/// `None` for a refusal of the set as a whole, such as an overlapping
/// pair.
pub(super) fn refused_goal(message: &str) -> Option<usize> {
    let (_, rest) = message.split_once("goals[")?;
    let (index, _) = rest.split_once(']')?;
    index.parse().ok()
}

// --- what the menus offer ---------------------------------------------------

/// What the store's goals use (`list_targets`), for the sub length menus
/// and **Settings in use**.
#[derive(Debug, Default)]
pub(super) struct StoreChoices {
    /// Each sub length, an exposure or a fallback sub, once, shortest
    /// first.
    exposures: Vec<String>,
    /// Each combination of camera settings that names one, in the menu's
    /// order.
    cameras: Vec<CameraSetting>,
}

impl StoreChoices {
    /// The choices `list_targets`' rows use.
    pub(super) fn from_targets(targets: &[Value]) -> Self {
        let mut choices = Self::default();
        let goals = targets
            .iter()
            .filter_map(|target| target.get("goals").and_then(Value::as_array))
            .flatten()
            .map(Goal::from_wire);
        for goal in goals {
            let sub = goal.ask.sub();
            if !sub.is_empty() && !choices.exposures.iter().any(|known| known == sub) {
                choices.exposures.push(sub.to_string());
            }
            let camera = goal.camera();
            if !camera.is_unset() && !choices.cameras.contains(&camera) {
                choices.cameras.push(camera);
            }
        }
        sort_durations(&mut choices.exposures);
        choices.cameras.sort_by_key(CameraSetting::sort_key);
        choices
    }
}

/// A sub length menu's durations: `offered`, with the goal's own among
/// them, shortest first.
fn durations_with(offered: &[String], own: &str) -> Vec<String> {
    let mut durations = offered.to_vec();
    if !own.is_empty() && !durations.iter().any(|offered| offered == own) {
        durations.push(own.to_string());
        sort_durations(&mut durations);
    }
    durations
}

/// Order humantime durations shortest first; one that does not parse
/// goes last, so a typed duration rp would refuse is still offered.
fn sort_durations(durations: &mut [String]) {
    durations.sort_by_cached_key(|text| {
        let parsed = humantime::parse_duration(text).ok();
        (parsed.is_none(), parsed, text.clone())
    });
}

/// A binning's two axes, `AxB`.
fn parse_binning(text: &str) -> Option<(u32, u32)> {
    let (x, y) = text.trim().split_once(['x', 'X'])?;
    Some((x.trim().parse().ok()?, y.trim().parse().ok()?))
}

/// Whether a goal's binning should carry the stale badge: rp names
/// binnings, and the goal's is larger on either axis than the largest of
/// them, which rp refuses (rp.md § Recorded Camera Geometry). rp names
/// the square binnings a camera takes on both axes, so on a camera whose
/// largest binning differs between its axes a binning only the wider
/// axis takes is badged too. An empty list flags nothing — rp's own
/// permissive rule.
pub(super) fn binning_flagged(binning: &str, binnings: &[String]) -> bool {
    let largest = binnings
        .iter()
        .filter_map(|binning| parse_binning(binning))
        .map(|(x, y)| x.min(y))
        .max();
    match (largest, parse_binning(binning)) {
        (Some(largest), Some((x, y))) => x > largest || y > largest,
        _ => false,
    }
}

/// Whether a goal's filter should carry the stale badge: the roster is
/// non-empty (rp's own permissive rule — no wheels, no validation) and
/// does not contain the filter.
pub(super) fn goal_flagged(filter: &str, roster: &[String]) -> bool {
    !filter.is_empty() && !roster.is_empty() && !roster.iter().any(|f| f == filter)
}

/// Whether a goal's readout mode should carry the stale badge, by rp's
/// rule: the goal names a mode, rp names readout modes, and none of them
/// is it.
pub(super) fn mode_flagged(mode: &str, modes: &[String]) -> bool {
    !mode.is_empty() && !modes.is_empty() && !modes.iter().any(|m| m == mode)
}

// --- the integration header -------------------------------------------------

/// The review header's integration taken against the integration
/// planned, summed over the goals: each goal's `good` up to its
/// `desired_count`, and its `desired_count`, times its exposure, a time
/// goal's `good_integration` up to its `integration`, and its
/// `integration`, and for a mosaic of `panels` panels what the goal asks
/// times the panels, since every panel is to take it and rp sums what it
/// counts over them — `4h 22m of 8h 53m taken`. `progress` is
/// index-aligned with `goals`; a goal whose fields do not parse adds
/// nothing. `None` for a target with
/// no goals.
pub(super) fn integration_line(
    goals: &[Goal],
    progress: &[Option<Good>],
    panels: u16,
) -> Option<String> {
    if goals.is_empty() {
        return None;
    }
    Some(format!(
        "{} of {} taken",
        integration_span(taken_integration(goals, progress, panels)),
        integration_span(planned_integration(goals, panels))
    ))
}

/// The integration `goals` have taken toward their plan for a target of
/// `panels` panels: each goal's `good` frames, as rp sums them over a
/// mosaic's panels, up to its count times the panels, times its exposure,
/// or a time goal's good integration up to what it asks times the panels,
/// so frames past one goal's count make up for none another lacks and the
/// taken never passes the planned. `progress` is index-aligned with
/// `goals`; a goal whose fields do not parse, or that rp
/// reports no progress for, adds nothing, as it adds nothing planned.
pub(super) fn taken_integration(
    goals: &[Goal],
    progress: &[Option<Good>],
    panels: u16,
) -> Duration {
    goals
        .iter()
        .enumerate()
        .filter_map(|(index, goal)| {
            let asked = goal.ask.asked()?.saturating_mul(u32::from(panels));
            let good = progress.get(index).copied().flatten()?;
            let taken = match (&goal.ask, good) {
                (Ask::Frames { exposure, .. }, Good::Frames(good)) => {
                    humantime::parse_duration(exposure)
                        .ok()?
                        .saturating_mul(good)
                }
                (Ask::Integration { .. }, Good::Integration(good)) => good,
                (Ask::Frames { .. }, Good::Integration(_))
                | (Ask::Integration { .. }, Good::Frames(_)) => return None,
            };
            Some(taken.min(asked))
        })
        .fold(Duration::ZERO, Duration::saturating_add)
}

/// The integration `goals` plan for a target of `panels` panels (1 for a
/// single frame): each goal's `desired_count` times its exposure, or its
/// `integration`, times the panels. A goal whose fields do not parse adds
/// nothing.
pub(super) fn planned_integration(goals: &[Goal], panels: u16) -> Duration {
    goals
        .iter()
        .filter_map(|goal| Some(goal.ask.asked()?.saturating_mul(u32::from(panels))))
        .fold(Duration::ZERO, Duration::saturating_add)
}

/// An integration as hours and minutes (`8h 53m`), minutes alone under
/// an hour (`22m`), and seconds alone under a minute (`45s`).
pub(super) fn integration_span(span: Duration) -> String {
    let seconds = span.as_secs();
    let hours = seconds / 3600;
    let minutes = seconds % 3600 / 60;
    if hours > 0 {
        format!("{hours}h {minutes}m")
    } else if minutes > 0 {
        format!("{minutes}m")
    } else {
        format!("{seconds}s")
    }
}

// --- rendering ---------------------------------------------------------------

/// The review form's goals card: each goal as a chip or an open row,
/// what rp held (`held`), **Unsaved changes** while the goals differ from
/// it, and **Add goal**. `errors` is index-aligned with `goals`. The
/// goals come right after the floated legend, which they clear.
pub(super) fn goals_card(
    goals: &[GoalEntry],
    errors: &[GoalRowErrors],
    held: &Held,
    (join, store): (&ConfigJoin, &StoreChoices),
) -> Html {
    html! {
        fieldset #goals {
            legend { "Acquisition goals" }
            div #goal-rows {
                @for (index, entry) in goals.iter().enumerate() {
                    (entry_markup(entry, errors.get(index), held, join, store))
                }
            }
            input type="hidden" name="held" value=(held.field());
            div id=(UNSAVED_ID) { (unsaved_markup(Unsaved::of(goals, held))) }
            button.add-goal type="button" hx-get="/targets/goal-row"
                hx-target="#goal-rows" hx-swap="beforeend" { "Add goal" }
        }
    }
}

/// **Unsaved changes**, naming how many goals are changed, new and
/// removed, beside a **Save** that submits the review form; nothing while
/// a save would change nothing.
fn unsaved_markup(unsaved: Unsaved) -> Html {
    html! {
        @if unsaved.any() {
            div.goals-unsaved {
                span.dot {}
                span.goals-unsaved-text {
                    "Unsaved changes"
                    span.goals-unsaved-detail { " · " (unsaved.detail()) }
                }
                button type="submit" { "Save" }
            }
        }
    }
}

/// **Unsaved changes** for `goals` as a goal fragment answers it: out of
/// band, into the goals card's element for it.
fn unsaved_oob(goals: &[GoalEntry], held: &Held) -> Html {
    html! {
        div id=(UNSAVED_ID) hx-swap-oob="innerHTML" { (unsaved_markup(Unsaved::of(goals, held))) }
    }
}

/// One goal as the page draws it: its chip, or its editor row with the
/// row's field errors.
fn entry_markup(
    entry: &GoalEntry,
    errors: Option<&GoalRowErrors>,
    held: &Held,
    join: &ConfigJoin,
    store: &StoreChoices,
) -> Html {
    match entry.view {
        GoalView::Chip => chip_markup(entry, held, join),
        GoalView::Row => row_markup(entry, errors, join, store),
    }
}

/// The badges of a goal whose filter, binning or readout mode the rig no
/// longer offers (§ The inbox page).
fn flags_markup(goal: &Goal, join: &ConfigJoin) -> Html {
    html! {
        @if goal_flagged(&goal.filter, &join.filter_roster) {
            span.goal-flag { (GOAL_FLAG) }
        }
        @if binning_flagged(&goal.binning, &join.binnings) {
            span.goal-flag { (BINNING_FLAG) }
        }
        @if mode_flagged(&goal.readout_mode, &join.readout_modes) {
            span.goal-flag { (MODE_FLAG) }
        }
    }
}

/// The URL of a goal's fragment `path`, naming the goal by its key.
fn fragment_url(path: &str, key: &str) -> String {
    format!("{path}?key={key}")
}

/// A goal at rest: its fields as hidden inputs, a button that opens it in
/// place as its editor row, reading its filter, what it asks, the camera
/// setting it names, abbreviated, and its progress — a fixed goal's frames
/// beside the bar, a time goal's good integration in its words — and its mark
/// when it is not what rp holds.
fn chip_markup(entry: &GoalEntry, held: &Held, join: &ConfigJoin) -> Html {
    let goal = &entry.goal;
    let camera = goal.camera();
    let bar = entry.bar(held);
    html! {
        div.goal-chip data-key=(entry.key) {
            @for (field, value) in goal.fields() {
                input type="hidden" name=(field_name(&entry.key, field)) value=(value);
            }
            button.goal-chip-open type="button" title="Edit this goal"
                hx-get=(fragment_url("/targets/goal-row", &entry.key)) hx-include=(GOALS_CARD)
                hx-target="closest .goal-chip" hx-swap="outerHTML" {
                span.goal-chip-label { (goal.chip_label(bar, held.panels)) }
                @if !camera.is_unset() {
                    span.goal-chip-camera title=(camera.label()) { (camera.abbreviation()) }
                }
                @if let Some(bar) = bar {
                    @let (value, max) = bar.value_and_max();
                    span.goal-chip-progress {
                        progress value=(value) max=(max) {}
                        @if let Bar::Frames { good, count } = bar {
                            span.goal-chip-count { (good) "/" (count) }
                        }
                    }
                }
            }
            @match entry.standing(held) {
                Standing::AsHeld => {},
                Standing::Changed => span.goal-unsaved { "not saved" },
                Standing::New => span.goal-unsaved { "new, not saved" },
            }
            (flags_markup(goal, join))
        }
    }
}

/// The htmx attributes of a control that swaps its row for the fragment
/// the BFF renders from the goals card: the **Goal** menu, **Other…**,
/// **Settings in use**, **Done** and **Remove**.
const fn row_swap() -> (&'static str, &'static str, &'static str) {
    (GOALS_CARD, "closest .goal-row", "outerHTML")
}

/// A goal open as its editor row: every field of the goal, a menu
/// wherever rp names the choices, and **Settings in use**. A moment
/// after any of its fields changes (the `input` a typed character or a
/// menu's choice raises, which bubbles to the row) the row asks for
/// **Unsaved changes** again, so an edit shows before **Done**. Every
/// control in the row that asks for a fragment names its own target,
/// include and swap, so none inherits the row's; a row such a control
/// has swapped away by the time its pause ends asks for nothing, since
/// htmx issues no request from an element out of the page.
fn row_markup(
    entry: &GoalEntry,
    errors: Option<&GoalRowErrors>,
    join: &ConfigJoin,
    store: &StoreChoices,
) -> Html {
    let key = &entry.key;
    let goal = &entry.goal;
    let id = |field: &str| format!("goal-{key}-{field}");
    let (include, target, swap) = row_swap();
    html! {
        div.goal-row data-key=(key) hx-get="/targets/goals-unsaved" hx-trigger="input delay:300ms"
            hx-include=(GOALS_CARD) hx-target={ "#" (UNSAVED_ID) } hx-swap="innerHTML" {
            input type="hidden" name=(field_name(key, "open")) value="1";
            div.goal-field {
                label for=(id("filter")) { "Filter" }
                (choice_field(&field_name(key, "filter"), &id("filter"), &goal.filter,
                    &join.filter_roster, "filter"))
            }
            div.goal-field {
                label for=(id("form")) { "Goal" }
                (form_field(entry, &id("form")))
            }
            @match &goal.ask {
                Ask::Frames { count, .. } => {
                    div.goal-field {
                        label for=(id("exposure_duration")) { "Exposure" }
                        (sub_field(entry, "exposure_duration", &id("exposure_duration"),
                            &store.exposures))
                    }
                    div.goal-field {
                        label for=(id("desired_count")) { "Frames" }
                        input type="text" name=(field_name(key, "desired_count"))
                            id=(id("desired_count")) value=(count) placeholder="frames";
                    }
                },
                Ask::Integration { integration, .. } => {
                    div.goal-field {
                        label for=(id("integration")) { "Integration" }
                        input type="text" name=(field_name(key, "integration"))
                            id=(id("integration")) value=(integration) placeholder="6h 30m";
                    }
                    div.goal-field {
                        label for=(id("fallback_sub")) { "Fallback sub" }
                        (sub_field(entry, "fallback_sub", &id("fallback_sub"),
                            if join.dark_exposures.is_empty() {
                                &store.exposures
                            } else {
                                &join.dark_exposures
                            }))
                    }
                },
            }
            div.goal-field {
                label for=(id("binning")) { "Binning" }
                (choice_field(&field_name(key, "binning"), &id("binning"), &goal.binning,
                    &join.binnings, "1x1"))
            }
            div.goal-field {
                label for=(id("readout_mode")) { "Readout mode" }
                (readout_mode_field(&field_name(key, "readout_mode"), &id("readout_mode"),
                    &goal.readout_mode, &join.readout_modes))
            }
            div.goal-field {
                label for=(id("gain")) { "Gain" }
                (setting_input(&field_name(key, "gain"), &id("gain"), &goal.gain, "gain",
                    errors.and_then(|e| e.gain.as_deref())))
            }
            div.goal-field {
                label for=(id("offset")) { "Offset" }
                (setting_input(&field_name(key, "offset"), &id("offset"), &goal.offset,
                    "offset", errors.and_then(|e| e.offset.as_deref())))
            }
            div.goal-field {
                label for=(id("fill")) { "Settings in use" }
                (fill_field(key, &id("fill"), store))
            }
            (flags_markup(goal, join))
            div.goal-row-actions {
                button.goal-done type="button"
                    hx-get=(fragment_url("/targets/goal-chip", key))
                    hx-include=(include) hx-target=(target) hx-swap=(swap) { "Done" }
                button.remove-goal type="button"
                    hx-get={ (fragment_url("/targets/goal-row", key)) "&remove=1" }
                    hx-include=(include) hx-target=(target) hx-swap=(swap) { "Remove" }
            }
        }
    }
}

/// A menu of the choices rp names, `offered`, with the goal's own
/// choice among them: one outside them is one more option, chosen, so
/// the goal stays as it is until another is picked. A goal that names
/// none has a blank entry chosen. With nothing offered, a text input.
fn choice_field(name: &str, id: &str, chosen: &str, offered: &[String], placeholder: &str) -> Html {
    if offered.is_empty() {
        return html! {
            input type="text" name=(name) id=(id) value=(chosen) placeholder=(placeholder);
        };
    }
    html! {
        select name=(name) id=(id) {
            @if chosen.is_empty() {
                option value="" selected { (BLANK_CHOICE) }
            }
            @for choice in offered {
                option value=(choice) selected[choice == chosen] { (choice) }
            }
            @if !chosen.is_empty() && !offered.iter().any(|choice| choice == chosen) {
                option value=(chosen) selected { (chosen) }
            }
        }
    }
}

/// The **Goal** menu: whether the goal asks for frames or for an
/// integration. A choice draws the row again (a `<select>`'s `change`,
/// htmx's default trigger for it) in the form chosen, with what the goal
/// asks carried over.
fn form_field(entry: &GoalEntry, id: &str) -> Html {
    let (include, target, swap) = row_swap();
    let chosen = entry.goal.ask.form();
    html! {
        select name=(field_name(&entry.key, "form")) id=(id)
            hx-get=(fragment_url("/targets/goal-row", &entry.key))
            hx-include=(include) hx-target=(target) hx-swap=(swap) {
            @for (form, label) in [(FRAMES_FORM, "Frames"), (INTEGRATION_FORM, "Integration")] {
                option value=(form) selected[form == chosen] { (label) }
            }
        }
    }
}

/// The goal's sub length, a fixed goal's exposure or a time goal's
/// fallback sub, as its field `field`: a menu of the durations `offered`,
/// shortest first, with the goal's own among them, and **Other…**, which
/// swaps the menu for a typed duration of the same name. A typed duration
/// while there is none to offer.
fn sub_field(entry: &GoalEntry, field: &str, id: &str, offered: &[String]) -> Html {
    let name = field_name(&entry.key, field);
    let chosen = entry.goal.ask.sub();
    let offered = durations_with(offered, chosen);
    if entry.typed_sub || offered.is_empty() {
        return html! {
            input type="text" name=(name) id=(id) value=(chosen) placeholder="5m";
        };
    }
    let (include, target, swap) = row_swap();
    html! {
        select name=(name) id=(id) hx-get=(fragment_url("/targets/goal-row", &entry.key))
            hx-trigger={ "change[target.value=='" (OTHER_DURATION) "']" }
            hx-include=(include) hx-target=(target) hx-swap=(swap) {
            @if chosen.is_empty() {
                option value="" selected { (BLANK_CHOICE) }
            }
            @for duration in &offered {
                option value=(duration) selected[duration == chosen] { (duration) }
            }
            option value=(OTHER_DURATION) { "Other…" }
        }
    }
}

/// **Settings in use**: a quick fill of the three camera settings,
/// resting on its blank entry, then the camera's own settings and each
/// combination the store's goals use. A choice draws the row again (a
/// `<select>`'s `change`, htmx's default trigger for it) with the three
/// fields set to it and the menu back on its blank entry.
fn fill_field(key: &str, id: &str, store: &StoreChoices) -> Html {
    let (include, target, swap) = row_swap();
    let own = CameraSetting::default();
    html! {
        select name=(field_name(key, "fill")) id=(id)
            hx-get=(fragment_url("/targets/goal-row", key))
            hx-include=(include) hx-target=(target) hx-swap=(swap) {
            option value="" selected { (FILL_PROMPT) }
            option value=(own.option_value()) { (own.label()) }
            @for offered in &store.cameras {
                option value=(offered.option_value()) { (offered.label()) }
            }
        }
    }
}

/// The row's readout mode: a menu of the modes rp names (`modes`), after
/// a blank entry that leaves the camera's mode alone, so a name no camera
/// lists cannot be chosen. A stored mode outside them is one more option,
/// chosen, so the goal stays as it is until the operator picks another.
/// With no modes named, a text input.
pub(super) fn readout_mode_field(name: &str, id: &str, mode: &str, modes: &[String]) -> Html {
    if modes.is_empty() {
        return html! {
            input type="text" name=(name) id=(id) value=(mode) placeholder="readout mode";
        };
    }
    html! {
        select name=(name) id=(id) {
            option value="" selected[mode.is_empty()] { "camera's mode" }
            @for listed in modes {
                option value=(listed) selected[listed == mode] { (listed) }
            }
            @if mode_flagged(mode, modes) {
                option value=(mode) selected { (mode) }
            }
        }
    }
}

/// The row's gain or offset input. One the BFF rejected sits in an
/// invalid field carrying its error, the convention of the form's other
/// fields.
fn setting_input(
    name: &str,
    id: &str,
    value: &str,
    placeholder: &str,
    error: Option<&str>,
) -> Html {
    let input = html! {
        input type="text" name=(name) id=(id) value=(value) placeholder=(placeholder);
    };
    match error {
        Some(error) => html! {
            div class="field invalid" {
                (input)
                span.error { (error) }
            }
        },
        None => input,
    }
}

// --- the fragments -----------------------------------------------------------

/// The joins the editor row's menus read: rp's `get_target_context` and
/// the store's goals (`list_targets`). A read that fails leaves its menus
/// to text inputs, rp's own write-time checks standing behind them.
async fn editor_reads(state: &AppState) -> (ConfigJoin, StoreChoices) {
    let rp = state.rp();
    let join = match rp.targets.target_context().await {
        Ok(context) => config_join(&context),
        Err(err) => {
            debug!(error = ?err, "a goal row could not read the target context; its menus fall back to text inputs");
            ConfigJoin::default()
        }
    };
    let store = match rp.targets.list_targets().await {
        Ok(targets) => StoreChoices::from_targets(&targets),
        Err(err) => {
            debug!(error = ?err, "a goal row could not read the store's goals; its sub length menu offers only its own and Settings in use none");
            StoreChoices::default()
        }
    };
    (join, store)
}

/// The key of the goal a fragment request names.
fn named_key(query: &[(String, String)]) -> Option<&str> {
    form_value(query, "key")
}

/// `GET /targets/goal-row` — the editor row of the goal `key` names,
/// from the goals card's fields (`hx-include`): a chip opened, or a row
/// drawn again after **Other…** or **Settings in use**, with **Unsaved
/// changes** out of band. With `remove`, an empty body, which the row's
/// **Remove** swaps it for, and the banner without the goal. Naming no
/// goal, the blank row **Add goal** appends, alone, since a blank row
/// changes nothing a save writes.
pub async fn goal_row_fragment(
    State(state): State<AppState>,
    Query(query): Query<Vec<(String, String)>>,
) -> Response {
    let held = Held::from_form(&query);
    let mut goals = submitted_goals(&query);
    let named = named_key(&query);
    if query.iter().any(|(name, _)| name == "remove") {
        debug!(key = ?named, "a goal row is removed");
        goals.retain(|entry| Some(entry.key.as_str()) != named);
        return unsaved_oob(&goals, &held).into_response();
    }
    let (join, store) = editor_reads(&state).await;
    let Some(entry) = goals
        .iter_mut()
        .find(|entry| Some(entry.key.as_str()) == named)
    else {
        let blank = GoalEntry::blank();
        debug!(key = %blank.key, "rendering a blank goal row");
        return row_markup(&blank, None, &join, &store).into_response();
    };
    entry.open();
    debug!(key = %entry.key, "rendering a goal's editor row");
    let row = row_markup(entry, None, &join, &store);
    html! {
        (row)
        (unsaved_oob(&goals, &held))
    }
    .into_response()
}

/// `GET /targets/goals-unsaved` — **Unsaved changes** for the goals
/// card's fields, which an open row asks for when one of its fields
/// changes and swaps into the card's element for it.
pub async fn goals_unsaved_fragment(Query(query): Query<Vec<(String, String)>>) -> Html {
    let held = Held::from_form(&query);
    let goals = submitted_goals(&query);
    debug!(
        goals = goals.len(),
        "drawing the goals card's unsaved changes"
    );
    unsaved_markup(Unsaved::of(&goals, &held))
}

/// `GET /targets/goal-chip` — the chip of the goal `key` names, from the
/// goals card's fields: the row's **Done**, with **Unsaved changes** out
/// of band. A row whose every field is empty answers an empty body, so
/// **Done** removes it, as a save drops it.
pub async fn goal_chip_fragment(
    State(state): State<AppState>,
    Query(query): Query<Vec<(String, String)>>,
) -> Response {
    let held = Held::from_form(&query);
    let mut goals = submitted_goals(&query);
    let named = named_key(&query);
    let Some(entry) = goals
        .iter_mut()
        .find(|entry| Some(entry.key.as_str()) == named)
    else {
        return ().into_response();
    };
    if entry.goal.is_blank() {
        debug!(key = %entry.key, "a blank goal row closed; it is removed");
        return unsaved_oob(&goals, &held).into_response();
    }
    entry.view = GoalView::Chip;
    let join = match state.rp().targets.target_context().await {
        Ok(context) => config_join(&context),
        Err(err) => {
            debug!(error = ?err, "a goal chip could not read the target context; it carries no stale badges");
            ConfigJoin::default()
        }
    };
    let chip = chip_markup(entry, &held, &join);
    html! {
        (chip)
        (unsaved_oob(&goals, &held))
    }
    .into_response()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::sync::Arc;

    use scraper::{Html as Dom, Selector};

    use super::*;
    use crate::targets_client::{MockTargetsClient, TargetsError};

    /// A submitted form's `(name, value)` pairs.
    fn pairs(fields: &[(&str, &str)]) -> Vec<(String, String)> {
        fields
            .iter()
            .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
            .collect()
    }

    /// The controls a browser submits from rendered markup, in document
    /// order: each input's value and each menu's chosen option (else its
    /// first).
    fn controls(markup: &str) -> Vec<(String, String)> {
        let dom = Dom::parse_fragment(markup);
        let selector = Selector::parse("input[name], select[name]").unwrap();
        let option = Selector::parse("option").unwrap();
        dom.select(&selector)
            .map(|element| {
                let name = element.value().attr("name").unwrap().to_string();
                let value = if element.value().name() == "select" {
                    let options: Vec<_> = element.select(&option).collect();
                    options
                        .iter()
                        .find(|o| o.value().attr("selected").is_some())
                        .or_else(|| options.first())
                        .and_then(|o| o.value().attr("value"))
                        .unwrap_or_default()
                        .to_string()
                } else {
                    element
                        .value()
                        .attr("value")
                        .unwrap_or_default()
                        .to_string()
                };
                (name, value)
            })
            .collect()
    }

    /// The value a browser submits for the control `name` in `markup`.
    fn control(markup: &str, name: &str) -> String {
        controls(markup)
            .into_iter()
            .find(|(control, _)| control == name)
            .unwrap_or_else(|| panic!("no {name} in {markup}"))
            .1
    }

    /// The tag of the control `name` in `markup`, with its `type` for an
    /// input: `select`, `input text`.
    fn control_kind(markup: &str, name: &str) -> String {
        let dom = Dom::parse_fragment(markup);
        let selector = Selector::parse("input[name], select[name]").unwrap();
        let element = dom
            .select(&selector)
            .find(|element| element.value().attr("name") == Some(name))
            .unwrap_or_else(|| panic!("no {name} in {markup}"));
        let tag = element.value().name().to_string();
        element
            .value()
            .attr("type")
            .map_or_else(|| tag.clone(), |kind| format!("{tag} {kind}"))
    }

    /// One menu's `(value, label)` options, in order.
    fn options(markup: &str, name: &str) -> Vec<(String, String)> {
        let dom = Dom::parse_fragment(markup);
        let selector = Selector::parse(&format!(r#"select[name="{name}"] option"#)).unwrap();
        dom.select(&selector)
            .map(|o| {
                (
                    o.value().attr("value").unwrap().to_string(),
                    o.text().collect::<String>(),
                )
            })
            .collect()
    }

    fn goal(filter: &str, binning: &str, exposure: &str, count: &str) -> Goal {
        Goal {
            filter: filter.to_string(),
            binning: binning.to_string(),
            ask: Ask::Frames {
                exposure: exposure.to_string(),
                count: count.to_string(),
            },
            ..Goal::default()
        }
    }

    /// A time goal at `1x1`.
    fn time_goal(filter: &str, integration: &str, fallback_sub: &str) -> Goal {
        Goal {
            filter: filter.to_string(),
            binning: "1x1".to_string(),
            ask: Ask::Integration {
                integration: integration.to_string(),
                fallback_sub: fallback_sub.to_string(),
            },
            ..Goal::default()
        }
    }

    /// `goal` asking for `count` frames of the exposure it names.
    fn recount(goal: &mut Goal, count: &str) {
        goal.ask = Ask::Frames {
            exposure: goal.ask.sub().to_string(),
            count: count.to_string(),
        };
    }

    /// `goal`'s frames at `exposure`.
    fn reexpose(goal: &mut Goal, exposure: &str) {
        goal.ask = Ask::Frames {
            exposure: exposure.to_string(),
            count: goal.ask.fields()[1].1.to_string(),
        };
    }

    const fn frames(good: u32, count: u32) -> Bar {
        Bar::Frames { good, count }
    }

    fn camera(readout_mode: &str, gain: &str, offset: &str) -> CameraSetting {
        CameraSetting {
            readout_mode: readout_mode.to_string(),
            gain: gain.to_string(),
            offset: offset.to_string(),
        }
    }

    fn hgm(goal: Goal) -> Goal {
        Goal {
            readout_mode: "High Gain Mode 16BIT".to_string(),
            gain: "56".to_string(),
            ..goal
        }
    }

    fn join() -> ConfigJoin {
        ConfigJoin {
            filter_roster: ["L", "Ha", "OIII"].map(str::to_string).to_vec(),
            readout_modes: ["PhotoGraphic DSO 16BIT", "High Gain Mode 16BIT"]
                .map(str::to_string)
                .to_vec(),
            binnings: ["1x1", "2x2"].map(str::to_string).to_vec(),
            ..ConfigJoin::default()
        }
    }

    fn store() -> StoreChoices {
        StoreChoices::from_targets(&[json!({
            "goals": [
                { "filter": "L", "binning": "1x1", "exposure_duration": "10m", "desired_count": 5 },
                { "filter": "Ha", "binning": "1x1", "exposure_duration": "1m", "desired_count": 5,
                  "readout_mode": "PhotoGraphic DSO 16BIT", "gain": 30, "offset": 30 },
                { "filter": "OIII", "binning": "1x1", "exposure_duration": "5m", "desired_count": 5,
                  "readout_mode": "High Gain Mode 16BIT", "gain": 56 }
            ]
        })])
    }

    /// What rp holds for a single frame's `goals`, with `good` frames each.
    fn held(goals: &[(Goal, Option<u32>)]) -> Held {
        let (goals, progress): (Vec<Goal>, Vec<Option<Good>>) = goals
            .iter()
            .map(|(goal, good)| (goal.clone(), good.map(Good::Frames)))
            .unzip();
        Held::stored(&goals, &progress, 1)
    }

    /// The stored goals as the page draws them first: chips under their
    /// indices.
    fn entries(goals: &[Goal]) -> Vec<GoalEntry> {
        goals
            .iter()
            .enumerate()
            .map(|(index, goal)| GoalEntry::stored(index, goal.clone()))
            .collect()
    }

    fn row(entry: GoalEntry) -> GoalEntry {
        GoalEntry {
            view: GoalView::Row,
            ..entry
        }
    }

    // --- grouping by key ----------------------------------------------------

    #[test]
    fn chips_and_rows_group_by_key_in_the_order_the_keys_appear() {
        let form = pairs(&[
            ("display_name", "M 82"),
            // A resting chip: its goal's fields as hidden inputs.
            ("goal[0][filter]", "L"),
            ("goal[0][binning]", "1x1"),
            ("goal[0][exposure_duration]", "1m"),
            ("goal[0][desired_count]", "100"),
            ("goal[0][readout_mode]", ""),
            ("goal[0][gain]", ""),
            ("goal[0][offset]", ""),
            // A row whose Settings in use was just chosen: the choice
            // stands for the three settings, over the typed ones.
            ("goal[1][open]", "1"),
            ("goal[1][filter]", "Ha"),
            ("goal[1][exposure_duration]", "5m"),
            ("goal[1][desired_count]", "20"),
            ("goal[1][binning]", "1x1"),
            ("goal[1][readout_mode]", "High Gain Mode 16BIT"),
            ("goal[1][gain]", "56"),
            ("goal[1][offset]", ""),
            ("goal[1][fill]", "30|30|PhotoGraphic DSO 16BIT"),
            // A row on its typed settings, and no column of the earlier
            // goals leaks into it.
            ("goal[nabc][open]", "1"),
            ("goal[nabc][filter]", "OIII"),
            ("goal[nabc][exposure_duration]", "3m"),
            ("goal[nabc][desired_count]", "15"),
            ("goal[nabc][binning]", "2x2"),
            ("goal[nabc][readout_mode]", "High Gain Mode 16BIT"),
            ("goal[nabc][gain]", " 56 "),
            ("goal[nabc][offset]", ""),
            ("goal[nabc][fill]", ""),
            ("held", "{}"),
            ("notes", ""),
        ]);
        let goals = submitted_goals(&form);
        let summary: Vec<(&str, GoalView, &Goal)> = goals
            .iter()
            .map(|entry| (entry.key.as_str(), entry.view, &entry.goal))
            .collect();
        assert_eq!(
            summary,
            [
                ("0", GoalView::Chip, &goal("L", "1x1", "1m", "100")),
                (
                    "1",
                    GoalView::Row,
                    &Goal {
                        readout_mode: "PhotoGraphic DSO 16BIT".to_string(),
                        gain: "30".to_string(),
                        offset: "30".to_string(),
                        ..goal("Ha", "1x1", "5m", "20")
                    }
                ),
                ("nabc", GoalView::Row, &hgm(goal("OIII", "2x2", "3m", "15"))),
            ]
        );
    }

    #[test]
    fn a_name_outside_the_goal_shape_is_not_a_goal_field() {
        let goals = submitted_goals(&pairs(&[
            ("goal_filter", "Ha"),
            ("goal[][filter]", "Ha"),
            ("goal[0]", "Ha"),
            ("goal[0][filter", "Ha"),
            // A key is letters and digits, as the BFF gives them.
            ("goal[a&b][filter]", "Ha"),
            ("goal[a b][filter]", "Ha"),
        ]));
        assert_eq!(goals, []);
    }

    #[test]
    fn goal_fields_trim_their_values() {
        let goals = submitted_goals(&pairs(&[
            ("goal[0][filter]", " Ha "),
            ("goal[0][desired_count]", " 5 "),
        ]));
        assert_eq!(goals[0].goal.filter, "Ha");
        assert_eq!(
            goals[0].goal.ask,
            Ask::Frames {
                exposure: String::new(),
                count: "5".to_string()
            }
        );
    }

    #[test]
    fn settings_in_use_on_its_blank_entry_leaves_the_typed_settings() {
        let goals = submitted_goals(&pairs(&[
            ("goal[1][open]", "1"),
            ("goal[1][readout_mode]", "High Gain Mode 16BIT"),
            ("goal[1][gain]", "60"),
            ("goal[1][offset]", "10"),
            ("goal[1][fill]", ""),
        ]));
        assert_eq!(
            goals[0].goal.camera(),
            camera("High Gain Mode 16BIT", "60", "10")
        );
    }

    #[test]
    fn other_on_the_exposure_menu_opens_a_blank_typed_duration() {
        let goals = submitted_goals(&pairs(&[
            ("goal[1][open]", "1"),
            ("goal[1][exposure_duration]", "other"),
        ]));
        assert!(goals[0].typed_sub);
        assert_eq!(goals[0].goal.ask.sub(), "");
    }

    // --- the camera settings ------------------------------------------------

    #[test]
    fn a_camera_option_value_round_trips_a_mode_that_holds_a_bar() {
        let setting = camera("Bin2|2 Mode (hardware)", "30", "-5");
        let value = setting.option_value();
        assert_eq!(value, "30|-5|Bin2|2 Mode (hardware)");
        assert_eq!(CameraSetting::from_option_value(&value), Some(setting));
    }

    #[test]
    fn the_cameras_own_settings_name_no_setting_and_the_blank_entry_none_at_all() {
        let own = CameraSetting::default();
        assert_eq!(own.option_value(), "||");
        assert_eq!(CameraSetting::from_option_value("||"), Some(own));
        assert_eq!(CameraSetting::from_option_value(""), None);
    }

    #[test]
    fn a_camera_setting_is_labelled_by_what_it_names() {
        assert_eq!(
            camera("PhotoGraphic DSO 16BIT", "30", "30").label(),
            "PhotoGraphic DSO 16BIT · gain 30 · offset 30"
        );
        assert_eq!(camera("", "", "30").label(), "offset 30");
        assert_eq!(CameraSetting::default().label(), "camera's own settings");
    }

    #[test]
    fn a_chip_abbreviates_the_camera_setting() {
        assert_eq!(
            camera("High Gain Mode 16BIT", "56", "").abbreviation(),
            "HGM g56"
        );
        assert_eq!(
            camera("PhotoGraphic DSO 16BIT", "30", "30").abbreviation(),
            "PD g30 o30"
        );
        assert_eq!(camera("16BIT", "", "").abbreviation(), "16BIT");
    }

    #[test]
    fn the_row_shows_a_stored_goals_readout_mode_gain_and_offset() {
        let entry = row(GoalEntry::stored(0, hgm(goal("Ha", "1x1", "5m", "20"))));
        let markup = row_markup(&entry, None, &join(), &store()).into_string();
        assert_eq!(control_kind(&markup, "goal[0][readout_mode]"), "select");
        assert_eq!(
            control(&markup, "goal[0][readout_mode]"),
            "High Gain Mode 16BIT"
        );
        assert_eq!(control_kind(&markup, "goal[0][gain]"), "input text");
        assert_eq!(control(&markup, "goal[0][gain]"), "56");
        assert_eq!(control_kind(&markup, "goal[0][offset]"), "input text");
        assert_eq!(control(&markup, "goal[0][offset]"), "");
    }

    #[test]
    fn a_blank_rows_camera_settings_are_blank() {
        let entry = GoalEntry::blank();
        let markup = row_markup(&entry, None, &join(), &store()).into_string();
        for field in ["readout_mode", "gain", "offset"] {
            assert_eq!(
                control(&markup, &field_name(&entry.key, field)),
                "",
                "{field}: {markup}"
            );
        }
    }

    #[test]
    fn a_rejected_gain_or_offset_sits_in_its_invalid_field_in_the_row() {
        let entry = row(GoalEntry::stored(0, goal("Ha", "1x1", "5m", "20")));
        let errors = GoalRowErrors {
            gain: Some("not a whole number".to_string()),
            offset: None,
        };
        let markup = row_markup(&entry, Some(&errors), &join(), &store()).into_string();
        assert!(
            markup.contains(concat!(
                r#"<div class="field invalid"><input type="text" name="goal[0][gain]" id="goal-0-gain" value="" placeholder="gain">"#,
                r#"<span class="error">not a whole number</span></div>"#
            )),
            "{markup}"
        );
        assert!(
            markup.contains(r#"<input type="text" name="goal[0][offset]" id="goal-0-offset""#),
            "{markup}"
        );
    }

    #[test]
    fn settings_in_use_offers_the_cameras_own_and_the_stores_combinations_on_its_blank_entry() {
        let entry = row(GoalEntry::stored(0, hgm(goal("Ha", "1x1", "5m", "5"))));
        let markup = row_markup(&entry, None, &join(), &store()).into_string();
        assert_eq!(
            options(&markup, "goal[0][fill]"),
            [
                (String::new(), "choose to fill…".to_string()),
                ("||".to_string(), "camera's own settings".to_string()),
                (
                    "56||High Gain Mode 16BIT".to_string(),
                    "High Gain Mode 16BIT · gain 56".to_string()
                ),
                (
                    "30|30|PhotoGraphic DSO 16BIT".to_string(),
                    "PhotoGraphic DSO 16BIT · gain 30 · offset 30".to_string()
                ),
            ]
        );
        assert_eq!(control(&markup, "goal[0][fill]"), "");
    }

    #[test]
    fn a_choice_in_settings_in_use_fills_the_three_settings() {
        let entry = row(GoalEntry::stored(0, hgm(goal("Ha", "1x1", "5m", "5"))));
        let mut submitted = controls(&row_markup(&entry, None, &join(), &store()).into_string());
        for (name, value) in &mut submitted {
            if name == "goal[0][fill]" {
                *value = "30|30|PhotoGraphic DSO 16BIT".to_string();
            }
        }
        let filled = submitted_goals(&submitted).remove(0);
        let markup = row_markup(&filled, None, &join(), &store()).into_string();
        assert_eq!(
            control(&markup, "goal[0][readout_mode]"),
            "PhotoGraphic DSO 16BIT"
        );
        assert_eq!(control(&markup, "goal[0][gain]"), "30");
        assert_eq!(control(&markup, "goal[0][offset]"), "30");
        // The menu is back on its blank entry, so it fills nothing more.
        assert_eq!(control(&markup, "goal[0][fill]"), "");
    }

    // --- the exposure menu ------------------------------------------------------

    #[test]
    fn the_exposure_menu_offers_the_stores_durations_shortest_first() {
        let entry = row(GoalEntry::stored(0, goal("L", "1x1", "5m", "5")));
        let markup = row_markup(&entry, None, &join(), &store()).into_string();
        let values: Vec<String> = options(&markup, "goal[0][exposure_duration]")
            .into_iter()
            .map(|(value, _)| value)
            .collect();
        assert_eq!(values, ["1m", "5m", "10m", "other"]);
        assert!(
            markup.contains(r#"<option value="5m" selected>"#),
            "{markup}"
        );
    }

    #[test]
    fn a_stored_duration_the_store_does_not_use_is_among_the_options() {
        let entry = row(GoalEntry::stored(0, goal("L", "1x1", "120s", "5")));
        let markup = row_markup(&entry, None, &join(), &store()).into_string();
        let values: Vec<String> = options(&markup, "goal[0][exposure_duration]")
            .into_iter()
            .map(|(value, _)| value)
            .collect();
        assert_eq!(values, ["1m", "120s", "5m", "10m", "other"]);
        assert!(
            markup.contains(r#"<option value="120s" selected>"#),
            "{markup}"
        );
    }

    #[test]
    fn a_typed_duration_rp_cannot_read_is_offered_last() {
        let mut durations = ["10m", "five minutes", "1m"].map(str::to_string).to_vec();
        sort_durations(&mut durations);
        assert_eq!(durations, ["1m", "10m", "five minutes"]);
    }

    #[test]
    fn other_swaps_the_exposure_menu_for_a_typed_duration() {
        let mut entry = submitted_goals(&pairs(&[
            ("goal[0][open]", "1"),
            ("goal[0][exposure_duration]", "other"),
        ]))
        .remove(0);
        entry.open();
        let markup = row_markup(&entry, None, &join(), &store()).into_string();
        assert!(
            markup.contains(r#"<input type="text" name="goal[0][exposure_duration]""#),
            "{markup}"
        );
    }

    // --- the two forms ----------------------------------------------------------

    const fn mins(minutes: u64) -> Good {
        Good::Integration(Duration::from_mins(minutes))
    }

    /// What `entry` asks once its **Goal** menu names `form`, its row's
    /// other controls as they were.
    fn reformed(entry: &GoalEntry, form: &str) -> Ask {
        let mut submitted = controls(&row_markup(entry, None, &join(), &store()).into_string());
        for (name, value) in &mut submitted {
            if name == "goal[0][form]" {
                *value = form.to_string();
            }
        }
        submitted_goals(&submitted).remove(0).goal.ask
    }

    #[test]
    fn a_time_goal_round_trips_rps_wire_through_its_chip_and_its_row() {
        let wire = json!({
            "filter": "L", "binning": "1x1", "integration": "6h 51m", "fallback_sub": "2m",
            "readout_mode": "High Gain Mode 16BIT", "gain": 56
        });
        let entry = GoalEntry::stored(0, Goal::from_wire(&wire));
        let chip = chip_markup(&entry, &Held::default(), &join()).into_string();
        assert_eq!(
            wire_goals(&submitted_goals(&controls(&chip))).unwrap(),
            std::slice::from_ref(&wire)
        );
        let row = row_markup(&row(entry), None, &join(), &store()).into_string();
        assert_eq!(
            wire_goals(&submitted_goals(&controls(&row))).unwrap(),
            [wire]
        );
    }

    #[test]
    fn a_time_goal_held_by_the_page_is_no_unsaved_change() {
        let goals = [time_goal("L", "6h 51m", "2m")];
        let held = Held::stored(&goals, &[Some(mins(130))], 1);
        let read = Held::from_form(&pairs(&[("held", &held.field())]));
        assert_eq!(read, held);
        assert!(!Unsaved::of(&entries(&goals), &read).any());
    }

    #[test]
    fn a_time_goals_chip_reads_the_integration_asked_and_the_good() {
        let goals = [time_goal("L", "6h 51m", "2m")];
        let held = Held::stored(&goals, &[Some(mins(130))], 1);
        let chip = chip_markup(&entries(&goals)[0], &held, &join()).into_string();
        assert!(
            chip.contains(concat!(
                r#"<span class="goal-chip-label">L 6h 51m · 2h 10m</span>"#,
                r#"<span class="goal-chip-progress"><progress value="7800" max="24660"></progress></span>"#
            )),
            "{chip}"
        );
    }

    #[test]
    fn a_time_goals_words_without_progress_are_what_it_asks() {
        assert_eq!(
            time_goal("L", "6h 51m", "2m").chip_label(None, 1),
            "L 6h 51m"
        );
        let binned = Goal {
            binning: "2x2".to_string(),
            ..time_goal("L", "a while", "2m")
        };
        assert_eq!(binned.chip_label(None, 1), "L a while 2x2");
        assert_eq!(time_goal("L", "2h", "2m").line_words(None, 4), "8h 0m");
    }

    #[test]
    fn a_mosaics_time_goal_caps_each_panel_and_names_what_they_are_asked_between_them() {
        let goals = [time_goal("L", "2h", "2m")];
        let held = Held::stored(&goals, &[Some(mins(150))], 2)
            .with_panel_progress(&[vec![Some(mins(180))], vec![Some(mins(30))]]);
        let mut entry = GoalEntry::stored(0, goals[0].clone());
        let bar = entry.bar(&held);
        assert_eq!(
            bar,
            Some(Bar::Integration {
                good: Duration::from_mins(150),
                asked: Duration::from_hours(4)
            })
        );
        assert_eq!(entry.goal.chip_label(bar, 2), "L 2h 0m · 2h 30m of 4h 0m");
        assert_eq!(entry.goal.line_words(bar, 2), "4h 0m · 2h 30m");
        // Raised, the first panel's time past 2 h counts.
        entry.goal = time_goal("L", "3h", "2m");
        assert_eq!(
            entry.bar(&held),
            Some(Bar::Integration {
                good: Duration::from_mins(210),
                asked: Duration::from_hours(6)
            })
        );
    }

    #[test]
    fn a_time_goal_keeps_its_bar_when_its_integration_or_fallback_sub_changes() {
        let held = Held::stored(&[time_goal("L", "2h", "2m")], &[Some(mins(30))], 1);
        let bar = |goal: Goal| GoalEntry::stored(0, goal).bar(&held);
        assert!(bar(time_goal("L", "3h", "5m")).is_some());
        assert_eq!(bar(time_goal("Ha", "2h", "2m")), None);
        assert_eq!(bar(time_goal("L", "0s", "2m")), None);
        assert_eq!(bar(time_goal("L", "a while", "2m")), None);
        assert_eq!(bar(goal("L", "1x1", "2m", "60")), None, "another form");
    }

    #[test]
    fn a_bar_is_met_once_the_good_reaches_what_is_asked() {
        let bar = |good| Bar::Integration {
            good: Duration::from_millis(good),
            asked: Duration::from_secs(60),
        };
        assert!(!bar(59_900).is_met());
        assert_eq!(bar(59_900).value_and_max(), (59, 60));
        assert!(bar(61_000).is_met());
        assert_eq!(bar(61_000).value_and_max(), (60, 60));
    }

    #[test]
    fn a_time_goals_summary_names_its_fallback_sub_and_a_mosaics_its_panels_time() {
        let goal = hgm(time_goal("L", "6h 51m", "2m"));
        assert_eq!(
            goal.summary(1),
            "6h 51m L 1x1 · fallback sub 2m · High Gain Mode 16BIT · gain 56"
        );
        assert_eq!(
            time_goal("L", "2h", "2m").summary(4),
            "8h L 1x1 · fallback sub 2m"
        );
    }

    #[test]
    fn the_header_sums_a_time_goals_good_integration_up_to_what_it_asks() {
        let goals = [time_goal("L", "2h", "2m"), goal("Ha", "1x1", "5m", "12")];
        assert_eq!(
            integration_line(&goals, &[Some(mins(150)), Some(Good::Frames(6))], 1).as_deref(),
            Some("2h 30m of 3h 0m taken")
        );
    }

    #[test]
    fn frames_become_their_integration_in_subs_of_their_exposure() {
        let entry = row(GoalEntry::stored(0, goal("L", "1x1", "1m", "100")));
        assert_eq!(
            reformed(&entry, "integration"),
            time_goal("L", "1h 40m", "1m").ask
        );
        let unread = row(GoalEntry::stored(0, goal("L", "1x1", "1m", "a dozen")));
        assert_eq!(
            reformed(&unread, "integration"),
            time_goal("L", "", "1m").ask
        );
    }

    #[test]
    fn an_integration_becomes_as_many_frames_of_its_fallback_sub_as_reach_it() {
        let entry = row(GoalEntry::stored(0, time_goal("L", "31m", "3m")));
        assert_eq!(reformed(&entry, "frames"), goal("L", "1x1", "3m", "11").ask);
        let unread = row(GoalEntry::stored(0, time_goal("L", "31m", "0s")));
        assert_eq!(reformed(&unread, "frames"), goal("L", "1x1", "0s", "").ask);
    }

    #[test]
    fn a_submission_that_names_no_form_has_the_one_whose_fields_it_carries() {
        let goals = submitted_goals(&pairs(&[
            ("goal[0][integration]", "2h"),
            ("goal[0][fallback_sub]", "2m"),
            ("goal[1][exposure_duration]", "2m"),
            ("goal[1][desired_count]", "4"),
        ]));
        assert_eq!(goals[0].goal.ask, time_goal("L", "2h", "2m").ask);
        assert_eq!(goals[1].goal.ask, goal("L", "1x1", "2m", "4").ask);
    }

    #[test]
    fn a_blank_row_in_either_form_is_blank() {
        for form in ["frames", "integration"] {
            let mut entry = GoalEntry::blank();
            entry.key = "0".to_string();
            entry.goal.ask = reformed(&entry, form);
            assert_eq!(entry.goal.ask.form(), form);
            assert!(entry.goal.is_blank(), "{form}");
        }
    }

    #[test]
    fn the_fallback_sub_menu_offers_the_dark_exposures_with_the_goals_own() {
        let entry = row(GoalEntry::stored(0, time_goal("L", "2h", "3m")));
        let values = |join: &ConfigJoin| -> Vec<String> {
            options(
                &row_markup(&entry, None, join, &store()).into_string(),
                "goal[0][fallback_sub]",
            )
            .into_iter()
            .map(|(value, _)| value)
            .collect()
        };
        let laddered = ConfigJoin {
            dark_exposures: ["30s", "2m"].map(str::to_string).to_vec(),
            ..join()
        };
        assert_eq!(values(&laddered), ["30s", "2m", "3m", "other"]);
        // No ladder: the sub lengths the store's goals use.
        assert_eq!(values(&join()), ["1m", "3m", "5m", "10m", "other"]);
    }

    #[test]
    fn other_swaps_the_fallback_sub_menu_for_a_typed_duration() {
        let entry = submitted_goals(&pairs(&[
            ("goal[0][open]", "1"),
            ("goal[0][form]", "integration"),
            ("goal[0][integration]", "2h"),
            ("goal[0][fallback_sub]", "other"),
        ]))
        .remove(0);
        let markup = row_markup(&entry, None, &join(), &store()).into_string();
        assert_eq!(control_kind(&markup, "goal[0][fallback_sub]"), "input text");
        assert_eq!(control(&markup, "goal[0][integration]"), "2h");
    }

    #[test]
    fn rps_progress_entry_is_read_by_the_goals_form() {
        assert_eq!(
            Good::from_wire(&json!({
                "integration": "2h", "good": 9, "total": 9, "good_integration": "1h 30m"
            })),
            Some(mins(90))
        );
        assert_eq!(
            Good::from_wire(&json!({ "desired_count": 5, "good": 3, "total": 4 })),
            Some(Good::Frames(3))
        );
        assert_eq!(Good::from_wire(&json!({ "good": 3 })), None);
    }

    // --- the binning menu -------------------------------------------------------

    #[test]
    fn a_stale_binning_is_kept_as_a_chosen_option_and_badged() {
        let entry = row(GoalEntry::stored(0, goal("L", "4x4", "5m", "5")));
        let markup = row_markup(&entry, None, &join(), &store()).into_string();
        assert_eq!(
            options(&markup, "goal[0][binning]"),
            [
                ("1x1".to_string(), "1x1".to_string()),
                ("2x2".to_string(), "2x2".to_string()),
                ("4x4".to_string(), "4x4".to_string()),
            ]
        );
        assert!(
            markup.contains(r#"<option value="4x4" selected>"#),
            "{markup}"
        );
        assert!(
            markup.contains(&format!(r#"<span class="goal-flag">{BINNING_FLAG}</span>"#)),
            "{markup}"
        );
    }

    #[test]
    fn binnings_flag_only_when_larger_than_the_largest_rp_names() {
        let binnings = ["1x1", "2x2"].map(str::to_string);
        assert!(binning_flagged("4x4", &binnings));
        assert!(binning_flagged("1x3", &binnings));
        assert!(!binning_flagged("2x2", &binnings));
        // Inside the camera's binnings though not one rp lists.
        assert!(!binning_flagged("1x2", &binnings));
        // rp's permissive rule: no binnings known, no flags.
        assert!(!binning_flagged("4x4", &[]));
        assert!(!binning_flagged("", &binnings));
    }

    #[test]
    fn with_no_binnings_named_the_binning_is_typed() {
        let entry = row(GoalEntry::stored(0, goal("L", "4x4", "5m", "5")));
        let markup = row_markup(&entry, None, &ConfigJoin::default(), &store()).into_string();
        assert!(
            markup.contains(
                r#"<input type="text" name="goal[0][binning]" id="goal-0-binning" value="4x4""#
            ),
            "{markup}"
        );
    }

    // --- the filter menu --------------------------------------------------------

    #[test]
    fn a_filter_outside_the_roster_is_kept_as_a_chosen_option() {
        let entry = row(GoalEntry::stored(0, goal("SII", "1x1", "5m", "5")));
        let markup = row_markup(&entry, None, &join(), &store()).into_string();
        let values: Vec<String> = options(&markup, "goal[0][filter]")
            .into_iter()
            .map(|(value, _)| value)
            .collect();
        assert_eq!(values, ["L", "Ha", "OIII", "SII"]);
        assert!(
            markup.contains(r#"<option value="SII" selected>"#),
            "{markup}"
        );
        assert!(markup.contains(GOAL_FLAG), "{markup}");
    }

    #[test]
    fn a_blank_row_chooses_a_blank_entry_of_each_menu() {
        let markup = row_markup(&GoalEntry::blank(), None, &join(), &store()).into_string();
        let submitted = submitted_goals(&controls(&markup));
        assert_eq!(submitted.len(), 1);
        assert!(submitted[0].goal.is_blank(), "{submitted:?}");
    }

    #[test]
    fn added_rows_take_keys_of_their_own() {
        let first = GoalEntry::blank().key;
        let second = GoalEntry::blank().key;
        assert_ne!(first, second);
        assert!(first.starts_with('n'), "{first}");
        assert!(first.parse::<usize>().is_err(), "{first}");
        // A key the BFF gives is one it reads back.
        let name = field_name(&first, "filter");
        assert_eq!(parse_field_name(&name), Some((first.as_str(), "filter")));
    }

    // --- chip and row -------------------------------------------------------

    #[test]
    fn a_chip_opened_and_closed_again_keeps_its_fields() {
        let stored = hgm(goal("Ha", "1x1", "5m", "20"));
        let held = held(&[
            (goal("L", "1x1", "1m", "100"), None),
            (stored.clone(), Some(3)),
        ]);
        let chip = chip_markup(&GoalEntry::stored(1, stored), &held, &join()).into_string();
        assert!(chip.contains(">3/20<"), "{chip}");

        // The chip's request opens it as its row ...
        let mut opened = submitted_goals(&controls(&chip)).remove(0);
        opened.open();
        let row = row_markup(&opened, None, &join(), &store()).into_string();
        // ... and the row's Done closes it back into the same chip.
        let mut closed = submitted_goals(&controls(&row)).remove(0);
        closed.view = GoalView::Chip;
        assert_eq!(chip_markup(&closed, &held, &join()).into_string(), chip);
    }

    #[test]
    fn the_bar_counts_rps_good_frames_against_the_count_on_the_page() {
        // rp holds 25 and has taken 26.
        let held = held(&[(goal("Ha", "1x1", "5m", "25"), Some(26))]);
        let entry = GoalEntry::stored(0, goal("Ha", "1x1", "5m", "25"));
        assert_eq!(entry.bar(&held), Some(frames(26, 25)));
        let mut recounted = entry;
        recount(&mut recounted.goal, "26");
        assert_eq!(recounted.bar(&held), Some(frames(26, 26)));
        let chip = chip_markup(&recounted, &held, &join()).into_string();
        assert!(
            chip.contains(r#"<progress value="26" max="26"></progress><span class="goal-chip-count">26/26</span>"#),
            "{chip}"
        );
    }

    #[test]
    fn a_mosaics_bar_caps_each_panels_frames_at_the_count_on_the_page() {
        // A 2 × 2 mosaic holding 100 of L with panels at 130, 20, 0 and 0
        // frames: rp caps the first at 100.
        let stored = goal("L", "1x1", "1m", "100");
        let panel = |good: u32| vec![Some(Good::Frames(good))];
        let held = Held::stored(std::slice::from_ref(&stored), &[Some(Good::Frames(120))], 4)
            .with_panel_progress(&[panel(130), panel(20), panel(0), panel(0)]);
        let mut entry = GoalEntry::stored(0, stored);
        assert_eq!(entry.bar(&held), Some(frames(120, 400)));
        // Raised, the first panel's frames past 100 count; lowered, the
        // second's past the new count do not.
        recount(&mut entry.goal, "120");
        assert_eq!(entry.bar(&held), Some(frames(140, 480)));
        recount(&mut entry.goal, "10");
        assert_eq!(entry.bar(&held), Some(frames(20, 40)));
    }

    #[test]
    fn a_mosaic_whose_panels_rp_reports_none_of_has_a_bar_at_rps_count_alone() {
        let stored = goal("L", "1x1", "1m", "100");
        let held = Held::stored(std::slice::from_ref(&stored), &[Some(Good::Frames(150))], 4)
            .with_panel_progress(&[]);
        let mut entry = GoalEntry::stored(0, stored);
        assert_eq!(entry.bar(&held), Some(frames(150, 400)));
        recount(&mut entry.goal, "120");
        assert_eq!(entry.bar(&held), None);
    }

    #[test]
    fn a_goal_some_panel_reports_no_entry_for_holds_no_panel_frames() {
        let goals = [goal("L", "1x1", "1m", "100"), goal("Ha", "1x1", "5m", "20")];
        let held = Held::stored(&goals, &[Some(Good::Frames(30)), Some(Good::Frames(5))], 2)
            .with_panel_progress(&[
                vec![Some(Good::Frames(30)), Some(Good::Frames(5))],
                vec![Some(Good::Frames(0))],
            ]);
        assert_eq!(
            held.goal("0").and_then(|goal| goal.panel_good.clone()),
            Some(vec![Good::Frames(30), Good::Frames(0)])
        );
        assert_eq!(
            held.goal("1").and_then(|goal| goal.panel_good.clone()),
            None
        );
    }

    #[test]
    fn a_goal_counted_otherwise_or_without_a_count_shows_no_bar() {
        let stored = hgm(goal("Ha", "1x1", "5m", "20"));
        let held = held(&[(stored.clone(), Some(3))]);
        let entry = GoalEntry::stored(0, stored.clone());
        let changed = |change: fn(&mut Goal)| {
            let mut changed = entry.clone();
            change(&mut changed.goal);
            changed.bar(&held)
        };
        assert_eq!(changed(|goal| goal.filter = "OIII".to_string()), None);
        assert_eq!(changed(|goal| goal.binning = "2x2".to_string()), None);
        assert_eq!(changed(|goal| reexpose(goal, "10m")), None);
        assert_eq!(changed(|goal| goal.readout_mode.clear()), None);
        assert_eq!(changed(|goal| goal.gain = "60".to_string()), None);
        assert_eq!(changed(|goal| goal.offset = "10".to_string()), None);
        assert_eq!(changed(|goal| recount(goal, "a dozen")), None);
        assert_eq!(changed(|goal| recount(goal, "0")), None);
        // No progress rp holds for the goal, and no goal rp holds.
        assert_eq!(entry.bar(&held_without_progress(&stored)), None);
        assert_eq!(entry.bar(&Held::default()), None);
        let chip = chip_markup(
            &GoalEntry {
                goal: Goal {
                    ask: Ask::Frames {
                        exposure: "10m".to_string(),
                        count: "20".to_string(),
                    },
                    ..stored
                },
                ..entry
            },
            &held,
            &join(),
        )
        .into_string();
        assert!(!chip.contains("<progress"), "{chip}");
    }

    fn held_without_progress(goal: &Goal) -> Held {
        held(&[(goal.clone(), None)])
    }

    #[test]
    fn a_chip_that_differs_from_what_rp_holds_is_marked_not_saved() {
        let stored = goal("Ha", "1x1", "5m", "25");
        let held = held(&[(stored.clone(), Some(3))]);
        let entry = GoalEntry::stored(0, stored);
        let as_held = chip_markup(&entry, &held, &join()).into_string();
        assert!(!as_held.contains("goal-unsaved"), "{as_held}");
        let mut recounted = entry;
        recount(&mut recounted.goal, "26");
        let chip = chip_markup(&recounted, &held, &join()).into_string();
        assert!(
            chip.contains(r#"<span class="goal-unsaved">not saved</span>"#),
            "{chip}"
        );
    }

    #[test]
    fn a_chip_of_a_goal_rp_holds_none_of_is_marked_new() {
        let held = held(&[(goal("Ha", "1x1", "5m", "25"), Some(3))]);
        let added = GoalEntry {
            key: "n1".to_string(),
            ..GoalEntry::stored(0, goal("OIII", "1x1", "3m", "10"))
        };
        let chip = chip_markup(&added, &held, &join()).into_string();
        assert!(
            chip.contains(r#"<span class="goal-unsaved">new, not saved</span>"#),
            "{chip}"
        );
        assert!(!chip.contains("<progress"), "{chip}");
    }

    // --- what rp held ---------------------------------------------------------

    #[test]
    fn the_held_field_round_trips_what_rp_holds() {
        let held = Held::stored(
            &[
                goal("L", "1x1", "1m", "100"),
                hgm(goal("Ha", "1x1", "5m", "20")),
            ],
            &[Some(Good::Frames(150)), None],
            4,
        );
        let form = pairs(&[("goal[0][filter]", "L"), ("held", &held.field())]);
        assert_eq!(Held::from_form(&form), held);
        assert_eq!(
            held.goal("0").and_then(|goal| goal.good),
            Some(Good::Frames(150))
        );
        assert_eq!(held.goal("1").and_then(|goal| goal.good), None);
        // A mosaic's panels' frames ride it too.
        let panels = held.with_panel_progress(&[
            vec![Some(Good::Frames(100)), Some(Good::Frames(0))],
            vec![Some(Good::Frames(50)), Some(Good::Frames(0))],
        ]);
        let form = pairs(&[("held", &panels.field())]);
        assert_eq!(Held::from_form(&form), panels);
        assert_eq!(
            panels.goal("0").and_then(|goal| goal.panel_good.clone()),
            Some(vec![Good::Frames(100), Good::Frames(50)])
        );
    }

    #[test]
    fn a_missing_or_unreadable_held_field_holds_nothing() {
        assert_eq!(Held::from_form(&[]), Held::default());
        assert_eq!(Held::from_form(&pairs(&[("held", "{")])), Held::default());
    }

    // --- unsaved changes ------------------------------------------------------

    fn two_stored() -> (Vec<Goal>, Held) {
        let goals = vec![
            goal("L", "1x1", "1m", "100"),
            hgm(goal("Ha", "1x1", "5m", "20")),
        ];
        let held = held(&[(goals[0].clone(), Some(3)), (goals[1].clone(), Some(0))]);
        (goals, held)
    }

    #[test]
    fn nothing_is_unsaved_while_the_pages_goals_are_rps() {
        let (goals, held) = two_stored();
        let mut page = entries(&goals);
        // An opened row is no change, nor a blank row Add goal appended.
        page[1].open();
        page.push(GoalEntry::blank());
        let unsaved = Unsaved::of(&page, &held);
        assert_eq!(unsaved, Unsaved::default());
        assert_eq!(unsaved_markup(unsaved).into_string(), "");
    }

    #[test]
    fn an_edited_goal_is_an_unsaved_change() {
        let (goals, held) = two_stored();
        let mut page = entries(&goals);
        recount(&mut page[0].goal, "101");
        let unsaved = Unsaved::of(&page, &held);
        assert_eq!(
            unsaved,
            Unsaved {
                changed: 1,
                ..Unsaved::default()
            }
        );
        assert_eq!(
            unsaved_markup(unsaved).into_string(),
            concat!(
                r#"<div class="goals-unsaved"><span class="dot"></span>"#,
                r#"<span class="goals-unsaved-text">Unsaved changes"#,
                r#"<span class="goals-unsaved-detail"> · 1 changed</span></span>"#,
                r#"<button type="submit">Save</button></div>"#
            )
        );
    }

    #[test]
    fn an_added_goal_is_an_unsaved_change() {
        let (goals, held) = two_stored();
        let mut page = entries(&goals);
        page.push(GoalEntry {
            goal: goal("OIII", "1x1", "3m", "10"),
            ..GoalEntry::blank()
        });
        assert_eq!(
            Unsaved::of(&page, &held),
            Unsaved {
                added: 1,
                ..Unsaved::default()
            }
        );
    }

    #[test]
    fn a_removed_goal_is_an_unsaved_change() {
        let (goals, held) = two_stored();
        let mut page = entries(&goals);
        page.remove(1);
        assert_eq!(
            Unsaved::of(&page, &held),
            Unsaved {
                removed: 1,
                ..Unsaved::default()
            }
        );
        // A stored goal whose every field was emptied is dropped on save.
        let mut emptied = entries(&goals);
        emptied[0].goal = Goal::default();
        assert_eq!(
            Unsaved::of(&emptied, &held),
            Unsaved {
                removed: 1,
                ..Unsaved::default()
            }
        );
    }

    #[test]
    fn the_banner_names_each_count() {
        let unsaved = Unsaved {
            changed: 2,
            added: 1,
            removed: 1,
        };
        assert_eq!(unsaved.detail(), "2 changed · 1 new · 1 removed");
        assert_eq!(
            Unsaved {
                removed: 3,
                ..Unsaved::default()
            }
            .detail(),
            "3 removed"
        );
    }

    #[test]
    fn the_goals_card_carries_what_rp_held_and_the_banner_after_the_goals() {
        let (goals, held) = two_stored();
        let mut page = entries(&goals);
        recount(&mut page[0].goal, "101");
        let card = goals_card(&page, &[], &held, (&join(), &store())).into_string();
        assert!(
            card.starts_with(concat!(
                r#"<fieldset id="goals"><legend>Acquisition goals</legend>"#,
                r#"<div id="goal-rows"><div class="goal-chip" data-key="0">"#
            )),
            "{card}"
        );
        assert_eq!(Held::from_form(&controls(&card)), held);
        let banner = card.find(r#"<div id="goals-unsaved"><div class="goals-unsaved">"#);
        let add = card.find(r#"<button class="add-goal""#);
        assert!(banner.is_some() && banner < add, "{card}");
    }

    // --- the goals set_goals takes --------------------------------------------

    #[test]
    fn blank_camera_settings_are_left_out_of_the_goal() {
        let goals = wire_goals(&entries(&[goal("Ha", "1x1", "5m", "5")])).unwrap();
        assert_eq!(
            goals,
            [
                json!({"filter": "Ha", "binning": "1x1", "exposure_duration": "5m", "desired_count": 5})
            ]
        );
    }

    #[test]
    fn named_camera_settings_are_sent_with_the_goal() {
        let goals = wire_goals(&entries(&[Goal {
            readout_mode: "High Gain Mode 16BIT".to_string(),
            gain: "30".to_string(),
            offset: "-5".to_string(),
            ..goal("Ha", "1x1", "5m", "5")
        }]))
        .unwrap();
        assert_eq!(
            goals,
            [json!({
                "filter": "Ha", "binning": "1x1", "exposure_duration": "5m", "desired_count": 5,
                "readout_mode": "High Gain Mode 16BIT", "gain": 30, "offset": -5
            })]
        );
    }

    #[test]
    fn a_bad_frame_count_names_the_goal() {
        let rejected = wire_goals(&entries(&[
            goal("Ha", "1x1", "5m", "5"),
            goal("L", "1x1", "5m", "a dozen"),
        ]))
        .unwrap_err();
        let (index, banner) = rejected.count.unwrap();
        assert_eq!(index, 1);
        assert!(banner.contains("goal 2"), "{banner}");
        assert!(banner.contains("a dozen"), "{banner}");
    }

    #[test]
    fn a_non_integer_gain_or_offset_is_its_goals_field_error() {
        let rejected = wire_goals(&entries(&[
            Goal {
                gain: "30".to_string(),
                ..goal("Ha", "1x1", "5m", "5")
            },
            Goal {
                gain: "high".to_string(),
                offset: "1.5".to_string(),
                ..goal("L", "1x1", "5m", "5")
            },
        ]))
        .unwrap_err();
        assert_eq!(rejected.count, None);
        assert_eq!(rejected.rows[0], GoalRowErrors::default());
        assert!(rejected.rows[1]
            .gain
            .as_deref()
            .unwrap()
            .contains("not a whole number"));
        assert!(rejected.rows[1]
            .offset
            .as_deref()
            .unwrap()
            .contains("not a whole number"));
    }

    #[test]
    fn blank_setting_is_unset() {
        assert_eq!(parse_setting("").unwrap(), None);
        assert_eq!(parse_setting("  ").unwrap(), None);
    }

    #[test]
    fn integer_setting_parses_as_typed() {
        assert_eq!(parse_setting("30").unwrap(), Some(30));
        assert_eq!(parse_setting(" 0 ").unwrap(), Some(0));
        assert_eq!(parse_setting("-5").unwrap(), Some(-5));
    }

    #[test]
    fn non_integer_setting_is_an_error() {
        assert!(parse_setting("high")
            .unwrap_err()
            .contains("not a whole number"));
        assert!(parse_setting("1.5")
            .unwrap_err()
            .contains("not a whole number"));
    }

    #[test]
    fn rps_refusal_names_the_goal_to_open() {
        assert_eq!(
            refused_goal("goals[1].binning: 4x4 is larger than every imaging camera takes"),
            Some(1)
        );
        assert_eq!(
            refused_goal("goals[0].gain: the file naming pattern carries no {gain}"),
            Some(0)
        );
        assert_eq!(refused_goal("goals: two goals are overlapping"), None);
    }

    // --- reading goals from rp's wire ---------------------------------------------

    #[test]
    fn a_wire_goal_reads_its_camera_settings() {
        let goal = Goal::from_wire(&json!({
            "filter": "Ha", "binning": "1x1", "exposure_duration": "5m", "desired_count": 5,
            "readout_mode": "High Gain Mode 16BIT", "gain": 30, "offset": -5
        }));
        assert_eq!(goal.camera(), camera("High Gain Mode 16BIT", "30", "-5"));
    }

    #[test]
    fn a_wire_goal_without_camera_settings_reads_them_blank() {
        let wire = json!({
            "filter": "Ha", "binning": "1x1", "exposure_duration": "5m", "desired_count": 12
        });
        assert_eq!(Goal::from_wire(&wire), goal("Ha", "1x1", "5m", "12"));
    }

    #[test]
    fn a_goal_summary_without_camera_settings_is_count_exposure_filter_binning() {
        assert_eq!(goal("Ha", "1x1", "5m", "12").summary(1), "12 × 5m Ha 1x1");
    }

    #[test]
    fn a_goal_summary_appends_every_camera_setting_the_goal_names() {
        let goal = Goal {
            readout_mode: "High Gain Mode 16BIT".to_string(),
            gain: "30".to_string(),
            offset: "30".to_string(),
            ..goal("Ha", "1x1", "5m", "5")
        };
        assert_eq!(
            goal.summary(1),
            "5 × 5m Ha 1x1 · High Gain Mode 16BIT · gain 30 · offset 30"
        );
    }

    #[test]
    fn a_goal_summary_appends_only_the_camera_settings_the_goal_names() {
        let goal = Goal {
            offset: "30".to_string(),
            ..goal("Ha", "1x1", "5m", "5")
        };
        assert_eq!(goal.summary(1), "5 × 5m Ha 1x1 · offset 30");
    }

    #[test]
    fn a_mosaics_goal_summary_counts_the_goals_frames_times_its_panels() {
        let with_gain = Goal {
            gain: "56".to_string(),
            ..goal("Ha", "1x1", "5m", "12")
        };
        assert_eq!(with_gain.summary(2), "24 × 5m Ha 1x1 · gain 56");
        assert_eq!(with_gain.summary(1), "12 × 5m Ha 1x1 · gain 56");
        let unread = goal("Ha", "1x1", "5m", "a dozen");
        assert_eq!(unread.summary(4), "a dozen × 5m Ha 1x1");
    }

    #[test]
    fn the_store_choices_collect_each_duration_and_combination_once() {
        let choices = StoreChoices::from_targets(&[
            json!({ "goals": [
                { "filter": "L", "binning": "1x1", "exposure_duration": "5m", "desired_count": 5 },
                { "filter": "Ha", "binning": "1x1", "exposure_duration": "5m", "desired_count": 5,
                  "gain": 100 }
            ]}),
            json!({ "goals": [
                { "filter": "L", "binning": "1x1", "exposure_duration": "30s", "desired_count": 5,
                  "gain": 100 },
                { "filter": "L", "binning": "1x1", "exposure_duration": "2m", "desired_count": 5,
                  "gain": 30 }
            ]}),
        ]);
        assert_eq!(choices.exposures, ["30s", "2m", "5m"]);
        assert_eq!(
            choices.cameras,
            [camera("", "30", ""), camera("", "100", "")]
        );
    }

    // --- stale-goal flags ----------------------------------------------------

    #[test]
    fn goals_flag_only_when_the_roster_knows_better() {
        let roster = ["Ha", "OIII"].map(str::to_string);
        assert!(goal_flagged("SII", &roster));
        assert!(!goal_flagged("Ha", &roster));
        // rp's permissive rule: no filter wheels, no validation, no flags.
        assert!(!goal_flagged("SII", &[]));
        assert!(!goal_flagged("", &roster));
    }

    #[test]
    fn modes_flag_only_when_rp_names_modes_and_none_is_the_goals() {
        let modes = ["Normal", "High Gain"].map(str::to_string);
        assert!(mode_flagged("Old Mode", &modes));
        assert!(!mode_flagged("Normal", &modes));
        assert!(!mode_flagged("High gain", &[]));
        assert!(!mode_flagged("", &modes));
    }

    // --- the readout-mode field ---------------------------------------------

    fn two_modes() -> Vec<String> {
        vec!["Normal".to_string(), "High Gain".to_string()]
    }

    #[test]
    fn with_no_modes_named_the_readout_mode_is_typed() {
        let html = readout_mode_field("m", "i", "High Gain", &[]).into_string();
        assert_eq!(
            html,
            r#"<input type="text" name="m" id="i" value="High Gain" placeholder="readout mode">"#
        );
    }

    #[test]
    fn a_goal_naming_no_mode_has_the_blank_entry_chosen() {
        let html = readout_mode_field("m", "i", "", &two_modes()).into_string();
        assert_eq!(
            html,
            concat!(
                r#"<select name="m" id="i">"#,
                r#"<option value="" selected>camera's mode</option>"#,
                r#"<option value="Normal">Normal</option>"#,
                r#"<option value="High Gain">High Gain</option>"#,
                "</select>"
            )
        );
    }

    #[test]
    fn a_goals_mode_no_camera_lists_is_one_more_option_chosen() {
        let html = readout_mode_field("m", "i", "Old Mode", &two_modes()).into_string();
        assert!(
            html.ends_with(r#"<option value="Old Mode" selected>Old Mode</option></select>"#),
            "{html}"
        );
    }

    // --- the integration header ---------------------------------------------

    #[test]
    fn the_header_sums_integration_taken_and_planned_over_the_goals() {
        let goals = [goal("L", "1x1", "1m", "100"), goal("Ha", "1x1", "5m", "80")];
        // 62 × 1m + 40 × 5m taken; 100 × 1m + 80 × 5m planned.
        assert_eq!(
            integration_line(&goals, &[Some(Good::Frames(62)), Some(Good::Frames(40))], 1)
                .as_deref(),
            Some("4h 22m of 8h 20m taken")
        );
    }

    #[test]
    fn a_mosaics_header_plans_each_goal_on_every_panel() {
        let goals = [goal("L", "1x1", "1m", "100"), goal("Ha", "1x1", "5m", "80")];
        // rp sums good over the four panels; 4 × (100 × 1m + 80 × 5m)
        // planned.
        assert_eq!(
            integration_line(
                &goals,
                &[Some(Good::Frames(250)), Some(Good::Frames(40))],
                4
            )
            .as_deref(),
            Some("7h 30m of 33h 20m taken")
        );
    }

    #[test]
    fn frames_past_a_goals_count_count_toward_no_other_goal() {
        let goals = [
            goal("L", "1x1", "1m", "10"),
            goal("OIII", "1x1", "1m", "10"),
        ];
        // L 30 of 10 counts 10; OIII 5 of 10 counts 5: 15m of 20m, never
        // past the plan.
        assert_eq!(
            integration_line(&goals, &[Some(Good::Frames(30)), Some(Good::Frames(5))], 1)
                .as_deref(),
            Some("15m of 20m taken")
        );
        // A mosaic of 2 counts each goal to its count on both panels.
        assert_eq!(
            taken_integration(&goals, &[Some(Good::Frames(30)), Some(Good::Frames(5))], 2),
            Duration::from_mins(25)
        );
    }

    #[test]
    fn the_integration_planned_is_each_goals_count_and_exposure_times_the_panels() {
        let goals = [
            goal("L", "1x1", "1m", "100"),
            goal("Ha", "1x1", "5m", "80"),
            goal("O", "1x1", "a while", "80"),
            goal("S", "1x1", "5m", "many"),
        ];
        assert_eq!(planned_integration(&goals, 1), Duration::from_mins(500));
        assert_eq!(planned_integration(&goals, 6), Duration::from_hours(50));
        assert_eq!(planned_integration(&[], 6), Duration::ZERO);
    }

    #[test]
    fn the_header_counts_a_goal_without_progress_as_untaken() {
        let goals = [goal("L", "1x1", "30s", "10")];
        assert_eq!(
            integration_line(&goals, &[None], 1).as_deref(),
            Some("0s of 5m taken")
        );
    }

    #[test]
    fn a_target_without_goals_has_no_integration_line() {
        assert_eq!(integration_line(&[], &[], 1), None);
    }

    #[test]
    fn integration_spans_read_as_hours_minutes_or_seconds() {
        assert_eq!(integration_span(Duration::from_mins(533)), "8h 53m");
        assert_eq!(integration_span(Duration::from_hours(1)), "1h 0m");
        assert_eq!(integration_span(Duration::from_mins(22)), "22m");
        assert_eq!(integration_span(Duration::from_secs(45)), "45s");
    }

    // --- the fragments --------------------------------------------------------

    fn state(targets: MockTargetsClient) -> AppState {
        AppState::with_rp_api(Arc::new(crate::rp_client::MockRpApi::new()))
            .with_targets_client(Arc::new(targets))
    }

    fn reads(mut targets: MockTargetsClient) -> MockTargetsClient {
        targets.expect_target_context().returning(|| {
            Ok(json!({
                "filters": ["L", "Ha"],
                "readout_modes": ["Normal", "High Gain"],
                "binnings": ["1x1", "2x2"],
                "trains": []
            }))
        });
        targets.expect_list_targets().returning(|| Ok(Vec::new()));
        targets
    }

    async fn body_of(response: Response) -> String {
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    /// The goals card a fragment control sends: the two stored goals as
    /// chips, the first's count changed to 101, and what rp held.
    fn sent_card() -> Vec<(String, String)> {
        let (goals, held) = two_stored();
        let mut page = entries(&goals);
        recount(&mut page[0].goal, "101");
        let mut sent = controls(&goals_card(&page, &[], &held, (&join(), &store())).into_string());
        sent.push(("key".to_string(), "1".to_string()));
        sent
    }

    const OOB: &str = r#"<div id="goals-unsaved" hx-swap-oob="innerHTML">"#;

    #[tokio::test]
    async fn the_goal_row_fragment_serves_a_blank_row_alone() {
        let state = state(reads(MockTargetsClient::new()));
        let added = body_of(goal_row_fragment(State(state), Query(Vec::new())).await).await;
        let key = Dom::parse_fragment(&added)
            .select(&Selector::parse(".goal-row").unwrap())
            .next()
            .and_then(|row| row.value().attr("data-key").map(str::to_string))
            .unwrap();
        for field in [
            "filter",
            "exposure_duration",
            "desired_count",
            "binning",
            "readout_mode",
            "gain",
            "offset",
            "fill",
        ] {
            assert!(
                added.contains(&format!(r#"name="goal[{key}][{field}]""#)),
                "{field}: {added}"
            );
        }
        assert!(!added.contains("hx-swap-oob"), "{added}");
    }

    #[tokio::test]
    async fn the_goal_row_fragment_opens_the_goal_its_key_names_with_the_banner() {
        let state = state(reads(MockTargetsClient::new()));
        let answer = body_of(goal_row_fragment(State(state), Query(sent_card())).await).await;
        assert!(
            answer.starts_with(r#"<div class="goal-row" data-key="1" "#),
            "{answer}"
        );
        assert_eq!(control(&answer, "goal[1][gain]"), "56");
        let (_, banner) = answer.split_once(OOB).unwrap();
        assert!(banner.contains("Unsaved changes"), "{answer}");
        assert!(banner.contains(" · 1 changed"), "{answer}");
    }

    #[tokio::test]
    async fn remove_answers_the_banner_without_the_goal_alone() {
        let state = state(MockTargetsClient::new());
        let mut sent = sent_card();
        sent.push(("remove".to_string(), "1".to_string()));
        let answer = body_of(goal_row_fragment(State(state), Query(sent)).await).await;
        assert!(answer.starts_with(OOB), "{answer}");
        assert!(answer.contains(" · 1 changed · 1 removed"), "{answer}");
        assert!(!answer.contains("goal-row"), "{answer}");
    }

    #[test]
    fn an_open_row_asks_for_the_banner_a_moment_after_a_field_changes() {
        let markup = row_markup(
            &row(GoalEntry::stored(0, goal("Ha", "1x1", "5m", "20"))),
            None,
            &join(),
            &store(),
        )
        .into_string();
        let dom = Dom::parse_fragment(&markup);
        let row = dom
            .select(&Selector::parse(".goal-row").unwrap())
            .next()
            .unwrap();
        let attr = |name: &str| row.value().attr(name);
        assert_eq!(attr("hx-get"), Some("/targets/goals-unsaved"));
        assert_eq!(attr("hx-trigger"), Some("input delay:300ms"));
        assert_eq!(attr("hx-include"), Some("#goals"));
        assert_eq!(attr("hx-target"), Some("#goals-unsaved"));
        assert_eq!(attr("hx-swap"), Some("innerHTML"));
        // No control of the row inherits the row's target, include or swap.
        let controls: Vec<_> = row.select(&Selector::parse("[hx-get]").unwrap()).collect();
        assert!(!controls.is_empty(), "{markup}");
        for control in controls {
            for name in ["hx-target", "hx-include", "hx-swap"] {
                assert!(
                    control.value().attr(name).is_some(),
                    "{name} on {:?}",
                    control.value()
                );
            }
        }
    }

    #[tokio::test]
    async fn the_banner_fragment_answers_unsaved_changes_in_place() {
        let answer = goals_unsaved_fragment(Query(sent_card()))
            .await
            .into_string();
        assert!(
            answer.starts_with(r#"<div class="goals-unsaved">"#),
            "{answer}"
        );
        assert!(answer.contains(" · 1 changed"), "{answer}");
        assert!(!answer.contains("hx-swap-oob"), "{answer}");
        // The card as rp holds it: nothing to say.
        let (goals, held) = two_stored();
        let unchanged =
            controls(&goals_card(&entries(&goals), &[], &held, (&join(), &store())).into_string());
        let answer = goals_unsaved_fragment(Query(unchanged)).await.into_string();
        assert_eq!(answer, "");
    }

    #[tokio::test]
    async fn a_choice_in_settings_in_use_draws_the_row_with_the_three_settings() {
        let state = state(reads(MockTargetsClient::new()));
        let answer = body_of(
            goal_row_fragment(
                State(state),
                Query(pairs(&[
                    ("goal[n1][open]", "1"),
                    ("goal[n1][readout_mode]", ""),
                    ("goal[n1][gain]", ""),
                    ("goal[n1][offset]", ""),
                    ("goal[n1][fill]", "30|5|High Gain"),
                    ("key", "n1"),
                ])),
            )
            .await,
        )
        .await;
        assert_eq!(control(&answer, "goal[n1][readout_mode]"), "High Gain");
        assert_eq!(control(&answer, "goal[n1][gain]"), "30");
        assert_eq!(control(&answer, "goal[n1][offset]"), "5");
    }

    #[tokio::test]
    async fn a_goal_row_whose_reads_fail_takes_typed_fields() {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_target_context()
            .returning(|| Err(TargetsError::Unavailable("connection reset".to_string())));
        targets
            .expect_list_targets()
            .returning(|| Err(TargetsError::Unavailable("connection reset".to_string())));
        let row = body_of(
            goal_row_fragment(
                State(state(targets)),
                Query(pairs(&[("goal[n1][open]", "1"), ("key", "n1")])),
            )
            .await,
        )
        .await;
        for field in ["filter", "exposure_duration", "binning", "readout_mode"] {
            assert!(
                row.contains(&format!(r#"<input type="text" name="goal[n1][{field}]""#)),
                "{field}: {row}"
            );
        }
    }

    #[tokio::test]
    async fn the_goal_chip_fragment_closes_the_goal_its_key_names_with_the_banner() {
        let state = state(reads(MockTargetsClient::new()));
        let mut sent = sent_card();
        sent.retain(|(name, _)| name != "key");
        sent.push(("key".to_string(), "0".to_string()));
        let answer = body_of(goal_chip_fragment(State(state), Query(sent)).await).await;
        assert!(
            answer.starts_with(r#"<div class="goal-chip" data-key="0">"#),
            "{answer}"
        );
        assert!(answer.contains("L 101 × 1m"), "{answer}");
        assert!(answer.contains(">3/101<"), "{answer}");
        assert!(
            answer.contains(r#"<span class="goal-unsaved">not saved</span>"#),
            "{answer}"
        );
        assert!(
            answer.contains(&format!("{OOB}<div class=\"goals-unsaved\">")),
            "{answer}"
        );
    }

    #[tokio::test]
    async fn the_goal_chip_fragment_removes_a_blank_row_and_names_no_other_goal() {
        let state = state(reads(MockTargetsClient::new()));
        let blank = body_of(
            goal_chip_fragment(
                State(state.clone()),
                Query(pairs(&[
                    ("goal[n1][open]", "1"),
                    ("goal[n1][fill]", ""),
                    ("key", "n1"),
                ])),
            )
            .await,
        )
        .await;
        assert_eq!(blank, format!("{OOB}</div>"));
        let unnamed =
            goal_chip_fragment(State(state), Query(pairs(&[("goal[0][filter]", "Ha")]))).await;
        assert_eq!(body_of(unnamed).await, "");
    }
}
