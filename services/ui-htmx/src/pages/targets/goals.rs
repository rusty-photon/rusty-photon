//! The review page's goals editor (`docs/services/ui-htmx.md` § The
//! goals editor): each goal rests as a chip and opens in place as an
//! editor row of menus, both rendered by the BFF from the same fields.
//!
//! A goal's fields are named by its key, `goal[<key>][<field>]`: a
//! stored goal's index, or a random key the BFF gives the row **Add
//! goal** appends. A chip sends its goal's fields as hidden inputs and a
//! row its menus, so a submission is grouped by key, in the order the
//! keys appear, never zipped by column. Within a goal, a `camera` value
//! from the camera menu stands for `readout_mode`, `gain` and `offset`;
//! without one the three fields are read.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::time::Duration;

use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use maud::{html, Html};
use serde_json::{json, Map, Value};
use tracing::debug;

use super::{config_join, ConfigJoin, BINNING_FLAG, GOAL_FLAG, MODE_FLAG};
use crate::AppState;

/// The exposure menu's **Other…**: the value that swaps the menu for a
/// typed duration. No humantime duration reads as it.
const OTHER_EXPOSURE: &str = "other";

/// The camera menu's **Custom…**: the value that swaps the menu for the
/// three settings. No camera-menu combination reads as it, since each
/// carries two `|`.
const CUSTOM_CAMERA: &str = "custom";

/// The label of a menu's blank entry: a goal that names nothing yet.
const BLANK_CHOICE: &str = "—";

// --- the goal ---------------------------------------------------------------

/// One acquisition goal as the page holds it: the tool wire shape's
/// fields as the text an input carries. A camera setting the goal leaves
/// unset (rp.md § Goal camera settings) is an empty string.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Goal {
    pub(super) filter: String,
    pub(super) binning: String,
    pub(super) exposure: String,
    pub(super) desired_count: String,
    pub(super) readout_mode: String,
    pub(super) gain: String,
    pub(super) offset: String,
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
            exposure: text("exposure_duration"),
            desired_count: goal
                .get("desired_count")
                .and_then(Value::as_u64)
                .unwrap_or_default()
                .to_string(),
            readout_mode: text("readout_mode"),
            gain: integer("gain"),
            offset: integer("offset"),
        }
    }

    /// The inbox's one-line summary of the goal of a target of `panels`
    /// panels (1 for a single frame): `12 × 5m Ha 1x1`, then each camera
    /// setting the goal names — `· High Gain Mode 16BIT · gain 30 ·
    /// offset 30`. A mosaic's counts its frames, the goal's count times
    /// the panels, since every panel is to take the goal's frames
    /// (`24 × 5m Ha 1x1` for 12 a panel of two); a count that is not a
    /// whole number reads as written.
    pub(super) fn summary(&self, panels: u16) -> String {
        let count = self.desired_count.parse::<u32>().map_or_else(
            |_| self.desired_count.clone(),
            |count| count.saturating_mul(u32::from(panels)).to_string(),
        );
        let mut summary = format!(
            "{} × {} {} {}",
            count, self.exposure, self.filter, self.binning
        );
        let camera = self.camera();
        if !camera.is_unset() {
            summary.push_str(" · ");
            summary.push_str(&camera.label());
        }
        summary
    }

    /// Every field empty: an unused blank row from "Add goal".
    pub(super) const fn is_blank(&self) -> bool {
        self.filter.is_empty()
            && self.binning.is_empty()
            && self.exposure.is_empty()
            && self.desired_count.is_empty()
            && self.readout_mode.is_empty()
            && self.gain.is_empty()
            && self.offset.is_empty()
    }

    /// The goal's three camera settings, as one choice of the camera menu.
    fn camera(&self) -> CameraSetting {
        CameraSetting {
            readout_mode: self.readout_mode.clone(),
            gain: self.gain.clone(),
            offset: self.offset.clone(),
        }
    }

    /// What rp counts the goal's frames by: everything but the count
    /// (rp.md § Goal camera settings). A goal whose identity differs from
    /// the one its progress was read for shows no bar, since rp counts
    /// its frames afresh once it is saved.
    fn identity(&self) -> String {
        json!([
            self.filter,
            self.binning,
            self.exposure,
            self.readout_mode,
            self.gain,
            self.offset
        ])
        .to_string()
    }

    /// The goal's own fields, named as a chip carries them.
    fn fields(&self) -> [(&'static str, &str); 7] {
        [
            ("filter", &self.filter),
            ("binning", &self.binning),
            ("exposure_duration", &self.exposure),
            ("desired_count", &self.desired_count),
            ("readout_mode", &self.readout_mode),
            ("gain", &self.gain),
            ("offset", &self.offset),
        ]
    }

    /// The chip's words: `L 100 × 1m`, and the binning when it is not
    /// `1x1`, so two goals that differ only in binning read apart.
    fn chip_label(&self) -> String {
        let mut label = format!("{} {} × {}", self.filter, self.desired_count, self.exposure);
        if !self.binning.is_empty() && self.binning != "1x1" {
            label.push(' ');
            label.push_str(&self.binning);
        }
        label.trim().to_string()
    }
}

/// A goal's three camera settings (rp.md § Goal camera settings): one
/// choice of the camera menu. A blank setting is one the goal leaves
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

    /// The camera menu option's value: gain, offset and then the mode,
    /// separated by `|`, so a mode name is whole after the second `|`
    /// whatever it holds.
    fn option_value(&self) -> String {
        format!("{}|{}|{}", self.gain, self.offset, self.readout_mode)
    }

    /// The setting a camera menu option's value names, each part
    /// trimmed; `None` for a value that names none (**Custom…**).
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

// --- a goal on the page -----------------------------------------------------

/// A goal's progress as `get_target` read it, carried beside the goal's
/// fields so a chip closed again shows its bar. `of` is the goal's
/// identity when it was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Progress {
    good: u32,
    desired_count: u32,
    of: String,
}

/// How a goal is drawn: at rest as a chip, or open as its editor row —
/// on the camera menu, or with **Custom…**'s three settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum GoalView {
    Chip,
    Row,
    Custom,
}

/// One goal of the editor: its key, its fields, the progress read for
/// it, and how it is drawn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct GoalEntry {
    pub(super) key: String,
    pub(super) goal: Goal,
    progress: Option<Progress>,
    pub(super) view: GoalView,
    /// The row's exposure is a typed duration: **Other…** was chosen.
    typed_exposure: bool,
}

impl GoalEntry {
    /// The stored goal at `index`, resting as a chip with the progress
    /// rp read for it (`good`, `desired_count`).
    pub(super) fn stored(index: usize, goal: Goal, progress: Option<(u32, u32)>) -> Self {
        let progress = progress.map(|(good, desired_count)| Progress {
            good,
            desired_count,
            of: goal.identity(),
        });
        Self {
            key: index.to_string(),
            goal,
            progress,
            view: GoalView::Chip,
            typed_exposure: false,
        }
    }

    /// The blank row **Add goal** appends, under a key of its own.
    fn blank() -> Self {
        Self {
            key: fresh_key(),
            goal: Goal::default(),
            progress: None,
            view: GoalView::Row,
            typed_exposure: false,
        }
    }

    /// The progress to draw: rp's, while the goal is the one it was read
    /// for.
    fn shown_progress(&self) -> Option<&Progress> {
        self.progress
            .as_ref()
            .filter(|progress| progress.of == self.goal.identity())
    }

    /// Open the goal as its editor row, with **Custom…**'s three
    /// settings when `custom` — where an error on one of them is shown.
    pub(super) fn open(&mut self, custom: bool) {
        if custom {
            self.view = GoalView::Custom;
        } else if self.view == GoalView::Chip {
            self.view = GoalView::Row;
        }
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

/// The key and field a `goal[<key>][<field>]` name carries.
fn parse_field_name(name: &str) -> Option<(&str, &str)> {
    let rest = name.strip_prefix("goal[")?;
    let (key, rest) = rest.split_once("][")?;
    let field = rest.strip_suffix(']')?;
    (!key.is_empty() && !field.is_empty() && !field.contains(']')).then_some((key, field))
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

    fn entry(&self) -> GoalEntry {
        let camera = self.get("camera");
        let setting = camera.and_then(CameraSetting::from_option_value);
        let CameraSetting {
            readout_mode,
            gain,
            offset,
        } = setting.unwrap_or_else(|| CameraSetting {
            readout_mode: self.text("readout_mode"),
            gain: self.text("gain"),
            offset: self.text("offset"),
        });
        let mut exposure = self.text("exposure_duration");
        let typed_exposure = exposure == OTHER_EXPOSURE;
        if typed_exposure {
            exposure.clear();
        }
        let progress = self
            .text("progress_good")
            .parse()
            .ok()
            .zip(self.text("progress_desired_count").parse().ok())
            .map(|(good, desired_count)| Progress {
                good,
                desired_count,
                of: self.text("progress_of"),
            });
        let view = if self.get("open").is_none() {
            GoalView::Chip
        } else if camera.is_none_or(|value| value.trim() == CUSTOM_CAMERA) {
            GoalView::Custom
        } else {
            GoalView::Row
        };
        GoalEntry {
            key: self.key.to_string(),
            goal: Goal {
                filter: self.text("filter"),
                binning: self.text("binning"),
                exposure,
                desired_count: self.text("desired_count"),
                readout_mode,
                gain,
                offset,
            },
            progress,
            view,
            typed_exposure,
        }
    }
}

/// The goals a form or a fragment request submits: the `goal[…]` fields
/// grouped by key, in the order the keys first appear, each field
/// trimmed. A chip sends its goal's fields as hidden inputs, a row its
/// menus and its `open` marker, so a goal is drawn again as it was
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
/// pass through untouched — binning, exposure and readout-mode
/// validation is rp's (`GoalWire`'s per-field errors) — and a blank
/// camera setting is left out of its goal. The BFF checks numeric-ness
/// only: a frame count that is not a whole number, or a gain or offset
/// that is not an integer, rejects the set.
pub(super) fn wire_goals(goals: &[GoalEntry]) -> Result<Vec<Value>, GoalSetRejected> {
    let mut wire = Vec::with_capacity(goals.len());
    let mut rejected = GoalSetRejected::default();
    for (index, GoalEntry { goal, .. }) in goals.iter().enumerate() {
        let count = goal.desired_count.parse::<u32>();
        if count.is_err() && rejected.count.is_none() {
            rejected.count = Some((
                index,
                format!(
                    "goal {}: frame count {:?} is not a whole number",
                    index.saturating_add(1),
                    goal.desired_count
                ),
            ));
        }
        let gain = parse_setting(&goal.gain);
        let offset = parse_setting(&goal.offset);
        rejected.rows.push(GoalRowErrors {
            gain: gain.as_ref().err().cloned(),
            offset: offset.as_ref().err().cloned(),
        });
        if let (Ok(count), Ok(gain), Ok(offset)) = (count, gain, offset) {
            let mut object = Map::new();
            object.insert("filter".to_string(), json!(goal.filter));
            object.insert("binning".to_string(), json!(goal.binning));
            object.insert("exposure_duration".to_string(), json!(goal.exposure));
            object.insert("desired_count".to_string(), json!(count));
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
/// `goals[<index>].<field>: …` (rp.md § Plan schema and validation) —
/// and whether the field is a camera setting, which **Custom…** shows.
/// `None` for a refusal of the set as a whole, such as an overlapping
/// pair.
pub(super) fn refused_goal(message: &str) -> Option<(usize, bool)> {
    let (_, rest) = message.split_once("goals[")?;
    let (index, rest) = rest.split_once(']')?;
    let field = rest
        .strip_prefix('.')
        .and_then(|rest| rest.split(':').next())
        .unwrap_or_default();
    let camera = matches!(field, "readout_mode" | "gain" | "offset");
    Some((index.parse().ok()?, camera))
}

// --- what the menus offer ---------------------------------------------------

/// What the store's goals use (`list_targets`), for the exposure and
/// camera menus.
#[derive(Debug, Default)]
pub(super) struct StoreChoices {
    /// Each duration once, shortest first.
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
            if !goal.exposure.is_empty() && !choices.exposures.contains(&goal.exposure) {
                choices.exposures.push(goal.exposure.clone());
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

    /// The exposure menu's durations: the store's, with the goal's own
    /// among them, shortest first.
    fn exposures_with(&self, own: &str) -> Vec<String> {
        let mut offered = self.exposures.clone();
        if !own.is_empty() && !offered.iter().any(|offered| offered == own) {
            offered.push(own.to_string());
            sort_durations(&mut offered);
        }
        offered
    }

    /// The camera menu's combinations: the store's, with the goal's own
    /// among them.
    fn cameras_with(&self, own: &CameraSetting) -> Vec<CameraSetting> {
        let mut offered = self.cameras.clone();
        if !own.is_unset() && !offered.contains(own) {
            offered.push(own.clone());
            offered.sort_by_key(CameraSetting::sort_key);
        }
        offered
    }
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
/// planned, summed over the goals: each goal's `good` and its
/// `desired_count` times its exposure, and for a mosaic of `panels`
/// panels its `desired_count` times the panels, since every panel is to
/// take the goal's frames and rp sums `good` over them — `4h 22m of
/// 8h 53m taken`. `progress` is index-aligned with `goals`; a goal whose
/// exposure or count does not parse adds nothing. `None` for a target with
/// no goals.
pub(super) fn integration_line(
    goals: &[Goal],
    progress: &[Option<(u32, u32)>],
    panels: u16,
) -> Option<String> {
    if goals.is_empty() {
        return None;
    }
    let mut taken = Duration::ZERO;
    for (index, goal) in goals.iter().enumerate() {
        let Ok(exposure) = humantime::parse_duration(&goal.exposure) else {
            continue;
        };
        let good = progress
            .get(index)
            .copied()
            .flatten()
            .map_or(0, |(good, _)| good);
        taken = taken.saturating_add(exposure.saturating_mul(good));
    }
    Some(format!(
        "{} of {} taken",
        integration_span(taken),
        integration_span(planned_integration(goals, panels))
    ))
}

/// The integration `goals` plan for a target of `panels` panels (1 for a
/// single frame): each goal's `desired_count` times its exposure, times
/// the panels. A goal whose exposure or count does not parse adds nothing.
pub(super) fn planned_integration(goals: &[Goal], panels: u16) -> Duration {
    goals
        .iter()
        .filter_map(|goal| {
            let exposure = humantime::parse_duration(&goal.exposure).ok()?;
            let count = goal.desired_count.parse::<u32>().ok()?;
            Some(exposure.saturating_mul(count.saturating_mul(u32::from(panels))))
        })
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

/// One goal as the page draws it: its chip, or its editor row with the
/// row's field errors.
pub(super) fn entry_markup(
    entry: &GoalEntry,
    errors: Option<&GoalRowErrors>,
    join: &ConfigJoin,
    store: &StoreChoices,
) -> Html {
    match entry.view {
        GoalView::Chip => chip_markup(entry, join),
        GoalView::Row | GoalView::Custom => row_markup(entry, errors, join, store),
    }
}

/// The hidden fields carrying the progress read for the goal, named
/// apart from the goal's own `desired_count`.
fn progress_fields(entry: &GoalEntry) -> Html {
    html! {
        @if let Some(progress) = &entry.progress {
            input type="hidden" name=(field_name(&entry.key, "progress_good"))
                value=(progress.good);
            input type="hidden" name=(field_name(&entry.key, "progress_desired_count"))
                value=(progress.desired_count);
            input type="hidden" name=(field_name(&entry.key, "progress_of"))
                value=(progress.of);
        }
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

/// A goal at rest: its fields as hidden inputs, and a button that opens
/// it in place as its editor row, reading its filter, count and
/// exposure, the camera setting it names, abbreviated, and its progress.
fn chip_markup(entry: &GoalEntry, join: &ConfigJoin) -> Html {
    let goal = &entry.goal;
    let camera = goal.camera();
    html! {
        div.goal-chip data-key=(entry.key) {
            @for (field, value) in goal.fields() {
                input type="hidden" name=(field_name(&entry.key, field)) value=(value);
            }
            (progress_fields(entry))
            button.goal-chip-open type="button" title="Edit this goal"
                hx-get="/targets/goal-row" hx-include="closest .goal-chip"
                hx-target="closest .goal-chip" hx-swap="outerHTML" {
                span.goal-chip-label { (goal.chip_label()) }
                @if !camera.is_unset() {
                    span.goal-chip-camera title=(camera.label()) { (camera.abbreviation()) }
                }
                @if let Some(progress) = entry.shown_progress() {
                    span.goal-chip-progress {
                        progress value=(progress.good.min(progress.desired_count))
                            max=(progress.desired_count) {}
                        span.goal-chip-count {
                            (progress.good) "/" (progress.desired_count)
                        }
                    }
                }
            }
            (flags_markup(goal, join))
        }
    }
}

/// The htmx attributes of a control that swaps its row for the row the
/// BFF renders from the row's fields: the menus' **Other…** and
/// **Custom…**, and **Done**'s chip.
const fn row_swap() -> (&'static str, &'static str, &'static str) {
    ("closest .goal-row", "closest .goal-row", "outerHTML")
}

/// A goal open as its editor row: a menu wherever rp names the choices.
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
        div.goal-row data-key=(key) {
            input type="hidden" name=(field_name(key, "open")) value="1";
            (progress_fields(entry))
            div.goal-field {
                label for=(id("filter")) { "Filter" }
                (choice_field(&field_name(key, "filter"), &id("filter"), &goal.filter,
                    &join.filter_roster, "filter"))
            }
            div.goal-field {
                label for=(id("exposure_duration")) { "Exposure" }
                (exposure_field(entry, &id("exposure_duration"), store))
            }
            div.goal-field {
                label for=(id("desired_count")) { "Frames" }
                input type="text" name=(field_name(key, "desired_count"))
                    id=(id("desired_count")) value=(goal.desired_count) placeholder="frames";
            }
            div.goal-field {
                label for=(id("binning")) { "Binning" }
                (choice_field(&field_name(key, "binning"), &id("binning"), &goal.binning,
                    &join.binnings, "1x1"))
            }
            @if entry.view == GoalView::Custom {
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
            } @else {
                // The settings the menu was drawn on, which Custom… opens
                // the three fields with; the menu's own value stands for
                // them otherwise.
                input type="hidden" name=(field_name(key, "readout_mode"))
                    value=(goal.readout_mode);
                input type="hidden" name=(field_name(key, "gain")) value=(goal.gain);
                input type="hidden" name=(field_name(key, "offset")) value=(goal.offset);
                div.goal-field {
                    label for=(id("camera")) { "Camera" }
                    select name=(field_name(key, "camera")) id=(id("camera"))
                        hx-get="/targets/goal-row"
                        hx-trigger={ "change[target.value=='" (CUSTOM_CAMERA) "']" }
                        hx-include=(include) hx-target=(target) hx-swap=(swap) {
                        @let own = goal.camera();
                        option value=(CameraSetting::default().option_value())
                            selected[own.is_unset()] { (CameraSetting::default().label()) }
                        @for offered in store.cameras_with(&own) {
                            option value=(offered.option_value()) selected[offered == own] {
                                (offered.label())
                            }
                        }
                        option value=(CUSTOM_CAMERA) { "Custom…" }
                    }
                }
            }
            (flags_markup(goal, join))
            div.goal-row-actions {
                button.goal-done type="button" hx-get="/targets/goal-chip"
                    hx-include=(include) hx-target=(target) hx-swap=(swap) { "Done" }
                button.remove-goal type="button" hx-get="/targets/goal-row?remove=1"
                    hx-target=(target) hx-swap=(swap) { "Remove" }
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

/// The exposure: a menu of the durations the store's goals use, shortest
/// first, with the goal's own among them, and **Other…**, which swaps the
/// menu for a typed duration of the same name. A typed duration while
/// there is none to offer.
fn exposure_field(entry: &GoalEntry, id: &str, store: &StoreChoices) -> Html {
    let name = field_name(&entry.key, "exposure_duration");
    let chosen = &entry.goal.exposure;
    let offered = store.exposures_with(chosen);
    if entry.typed_exposure || offered.is_empty() {
        return html! {
            input type="text" name=(name) id=(id) value=(chosen) placeholder="5m";
        };
    }
    let (include, target, swap) = row_swap();
    html! {
        select name=(name) id=(id) hx-get="/targets/goal-row"
            hx-trigger={ "change[target.value=='" (OTHER_EXPOSURE) "']" }
            hx-include=(include) hx-target=(target) hx-swap=(swap) {
            @if chosen.is_empty() {
                option value="" selected { (BLANK_CHOICE) }
            }
            @for duration in &offered {
                option value=(duration) selected[duration == chosen] { (duration) }
            }
            option value=(OTHER_EXPOSURE) { "Other…" }
        }
    }
}

/// **Custom…**'s readout mode: a menu of the modes rp names (`modes`),
/// after a blank entry that leaves the camera's mode alone, so a name no
/// camera lists cannot be chosen. A stored mode outside them is one more
/// option, chosen, so the goal stays as it is until the operator picks
/// another. With no modes named, a text input.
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

/// **Custom…**'s gain or offset input. One the BFF rejected sits in an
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
            debug!(error = ?err, "a goal row could not read the store's goals; its exposure and camera menus offer only its own");
            StoreChoices::default()
        }
    };
    (join, store)
}

/// `GET /targets/goal-row` — a goal's editor row from the fields its chip
/// or row sends (`hx-include`): a chip opened, or a row drawn again after
/// **Other…** or **Custom…**. With no goal fields, the blank row **Add
/// goal** appends; with `remove`, an empty body, which the row's
/// **Remove** swaps it for.
pub async fn goal_row_fragment(
    State(state): State<AppState>,
    Query(query): Query<Vec<(String, String)>>,
) -> Response {
    if query.iter().any(|(name, _)| name == "remove") {
        return ().into_response();
    }
    let mut entry = submitted_goals(&query)
        .into_iter()
        .next()
        .unwrap_or_else(GoalEntry::blank);
    entry.open(false);
    debug!(key = %entry.key, view = ?entry.view, "rendering a goal's editor row");
    let (join, store) = editor_reads(&state).await;
    row_markup(&entry, None, &join, &store).into_response()
}

/// `GET /targets/goal-chip` — a goal's chip from the fields its editor
/// row sends: the row's **Done**. A row whose every field is empty
/// answers an empty body, so **Done** removes it, as a save drops it.
pub async fn goal_chip_fragment(
    State(state): State<AppState>,
    Query(query): Query<Vec<(String, String)>>,
) -> Response {
    let Some(mut entry) = submitted_goals(&query).into_iter().next() else {
        return ().into_response();
    };
    if entry.goal.is_blank() {
        debug!(key = %entry.key, "a blank goal row closed; it is removed");
        return ().into_response();
    }
    entry.view = GoalView::Chip;
    let join = match state.rp().targets.target_context().await {
        Ok(context) => config_join(&context),
        Err(err) => {
            debug!(error = ?err, "a goal chip could not read the target context; it carries no stale badges");
            ConfigJoin::default()
        }
    };
    chip_markup(&entry, &join).into_response()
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
            exposure: exposure.to_string(),
            desired_count: count.to_string(),
            ..Goal::default()
        }
    }

    fn camera(readout_mode: &str, gain: &str, offset: &str) -> CameraSetting {
        CameraSetting {
            readout_mode: readout_mode.to_string(),
            gain: gain.to_string(),
            offset: offset.to_string(),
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
            // A row on the camera menu: the menu's value stands for the
            // three settings, over the hidden ones it was drawn on.
            ("goal[1][open]", "1"),
            ("goal[1][readout_mode]", "High Gain Mode 16BIT"),
            ("goal[1][gain]", "56"),
            ("goal[1][offset]", ""),
            ("goal[1][filter]", "Ha"),
            ("goal[1][exposure_duration]", "5m"),
            ("goal[1][desired_count]", "20"),
            ("goal[1][binning]", "1x1"),
            ("goal[1][camera]", "30|30|PhotoGraphic DSO 16BIT"),
            // A row in Custom…: the three settings themselves, and no
            // column of the earlier goals leaks into it.
            ("goal[nabc][open]", "1"),
            ("goal[nabc][filter]", "OIII"),
            ("goal[nabc][exposure_duration]", "3m"),
            ("goal[nabc][desired_count]", "15"),
            ("goal[nabc][binning]", "2x2"),
            ("goal[nabc][readout_mode]", "High Gain Mode 16BIT"),
            ("goal[nabc][gain]", " 56 "),
            ("goal[nabc][offset]", ""),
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
                (
                    "nabc",
                    GoalView::Custom,
                    &Goal {
                        readout_mode: "High Gain Mode 16BIT".to_string(),
                        gain: "56".to_string(),
                        ..goal("OIII", "2x2", "3m", "15")
                    }
                ),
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
        assert_eq!(goals[0].goal.desired_count, "5");
    }

    #[test]
    fn custom_on_the_camera_menu_reads_the_settings_the_menu_was_drawn_on() {
        let goals = submitted_goals(&pairs(&[
            ("goal[1][open]", "1"),
            ("goal[1][readout_mode]", "High Gain Mode 16BIT"),
            ("goal[1][gain]", "56"),
            ("goal[1][offset]", ""),
            ("goal[1][camera]", "custom"),
        ]));
        assert_eq!(goals[0].view, GoalView::Custom);
        assert_eq!(
            goals[0].goal.camera(),
            camera("High Gain Mode 16BIT", "56", "")
        );
    }

    #[test]
    fn a_row_on_the_camera_menu_opens_custom_on_its_settings() {
        let mut row = GoalEntry::stored(
            0,
            Goal {
                readout_mode: "High Gain Mode 16BIT".to_string(),
                gain: "56".to_string(),
                ..goal("Ha", "1x1", "5m", "20")
            },
            None,
        );
        row.open(false);
        let mut submitted = controls(&row_markup(&row, None, &join(), &store()).into_string());
        for (name, value) in &mut submitted {
            if name == "goal[0][camera]" {
                *value = CUSTOM_CAMERA.to_string();
            }
        }
        let custom = submitted_goals(&submitted).remove(0);
        assert_eq!(custom.view, GoalView::Custom);
        assert_eq!(custom.goal, row.goal);
    }

    #[test]
    fn other_on_the_exposure_menu_opens_a_blank_typed_duration() {
        let goals = submitted_goals(&pairs(&[
            ("goal[1][open]", "1"),
            ("goal[1][exposure_duration]", "other"),
        ]));
        assert!(goals[0].typed_exposure);
        assert_eq!(goals[0].goal.exposure, "");
    }

    // --- the camera menu ------------------------------------------------------

    #[test]
    fn a_camera_option_value_round_trips_a_mode_that_holds_a_bar() {
        let setting = camera("Bin2|2 Mode (hardware)", "30", "-5");
        let value = setting.option_value();
        assert_eq!(value, "30|-5|Bin2|2 Mode (hardware)");
        assert_eq!(CameraSetting::from_option_value(&value), Some(setting));
    }

    #[test]
    fn the_camera_menus_own_settings_name_no_setting() {
        let own = CameraSetting::default();
        assert_eq!(own.option_value(), "||");
        assert_eq!(CameraSetting::from_option_value("||"), Some(own));
        assert_eq!(CameraSetting::from_option_value(CUSTOM_CAMERA), None);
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
    fn the_camera_menu_offers_the_stores_combinations_and_opens_on_the_goals_own() {
        let mut row = GoalEntry::stored(0, goal("Ha", "1x1", "5m", "5"), None);
        row.goal.readout_mode = "Old Mode".to_string();
        row.open(false);
        let markup = row_markup(&row, None, &join(), &store()).into_string();
        let offered = options(&markup, "goal[0][camera]");
        assert_eq!(
            offered,
            [
                ("||".to_string(), "camera's own settings".to_string()),
                (
                    "56||High Gain Mode 16BIT".to_string(),
                    "High Gain Mode 16BIT · gain 56".to_string()
                ),
                ("||Old Mode".to_string(), "Old Mode".to_string()),
                (
                    "30|30|PhotoGraphic DSO 16BIT".to_string(),
                    "PhotoGraphic DSO 16BIT · gain 30 · offset 30".to_string()
                ),
                ("custom".to_string(), "Custom…".to_string()),
            ]
        );
        assert!(
            markup.contains(r#"<option value="||Old Mode" selected>"#),
            "{markup}"
        );
    }

    // --- the exposure menu ------------------------------------------------------

    #[test]
    fn the_exposure_menu_offers_the_stores_durations_shortest_first() {
        let row = GoalEntry::stored(0, goal("L", "1x1", "5m", "5"), None);
        let markup = row_markup(
            &GoalEntry {
                view: GoalView::Row,
                ..row
            },
            None,
            &join(),
            &store(),
        )
        .into_string();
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
        let row = GoalEntry {
            view: GoalView::Row,
            ..GoalEntry::stored(0, goal("L", "1x1", "120s", "5"), None)
        };
        let markup = row_markup(&row, None, &join(), &store()).into_string();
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
        let mut row = submitted_goals(&pairs(&[
            ("goal[0][open]", "1"),
            ("goal[0][exposure_duration]", "other"),
        ]))
        .remove(0);
        row.open(false);
        let markup = row_markup(&row, None, &join(), &store()).into_string();
        assert!(
            markup.contains(r#"<input type="text" name="goal[0][exposure_duration]""#),
            "{markup}"
        );
    }

    // --- the binning menu -------------------------------------------------------

    #[test]
    fn a_stale_binning_is_kept_as_a_chosen_option_and_badged() {
        let row = GoalEntry {
            view: GoalView::Row,
            ..GoalEntry::stored(0, goal("L", "4x4", "5m", "5"), None)
        };
        let markup = row_markup(&row, None, &join(), &store()).into_string();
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
        let row = GoalEntry {
            view: GoalView::Row,
            ..GoalEntry::stored(0, goal("L", "4x4", "5m", "5"), None)
        };
        let markup = row_markup(&row, None, &ConfigJoin::default(), &store()).into_string();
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
        let row = GoalEntry {
            view: GoalView::Row,
            ..GoalEntry::stored(0, goal("SII", "1x1", "5m", "5"), None)
        };
        let markup = row_markup(&row, None, &join(), &store()).into_string();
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
    }

    // --- chip and row -------------------------------------------------------

    #[test]
    fn a_chip_opened_and_closed_again_keeps_its_fields_and_progress() {
        let stored = Goal {
            readout_mode: "High Gain Mode 16BIT".to_string(),
            gain: "56".to_string(),
            ..goal("Ha", "1x1", "5m", "20")
        };
        let chip = chip_markup(&GoalEntry::stored(1, stored, Some((3, 20))), &join()).into_string();
        assert!(chip.contains(">3/20<"), "{chip}");

        // The chip's request opens it as its row ...
        let mut opened = submitted_goals(&controls(&chip)).remove(0);
        opened.open(false);
        let row = row_markup(&opened, None, &join(), &store()).into_string();
        // ... and the row's Done closes it back into the same chip.
        let mut closed = submitted_goals(&controls(&row)).remove(0);
        closed.view = GoalView::Chip;
        assert_eq!(chip_markup(&closed, &join()).into_string(), chip);
    }

    #[test]
    fn a_goal_changed_since_its_progress_was_read_shows_no_bar() {
        let entry = GoalEntry::stored(0, goal("Ha", "1x1", "5m", "20"), Some((3, 20)));
        let mut changed = entry.clone();
        changed.goal.exposure = "10m".to_string();
        assert!(chip_markup(&changed, &join())
            .into_string()
            .contains("progress_good"));
        assert!(!chip_markup(&changed, &join())
            .into_string()
            .contains("<progress"));

        // A count is not what rp counts frames by, so the bar stays.
        let mut recounted = entry;
        recounted.goal.desired_count = "40".to_string();
        assert!(chip_markup(&recounted, &join())
            .into_string()
            .contains(">3/20<"));
    }

    #[test]
    fn a_chip_names_the_binning_only_when_it_is_not_one_by_one() {
        assert_eq!(goal("L", "1x1", "1m", "100").chip_label(), "L 100 × 1m");
        assert_eq!(
            goal("OIII", "2x2", "3m", "15").chip_label(),
            "OIII 15 × 3m 2x2"
        );
    }

    // --- the goals set_goals takes --------------------------------------------

    fn entries(goals: &[Goal]) -> Vec<GoalEntry> {
        goals
            .iter()
            .enumerate()
            .map(|(index, goal)| GoalEntry::stored(index, goal.clone(), None))
            .collect()
    }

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
            Some((1, false))
        );
        assert_eq!(
            refused_goal("goals[0].gain: the file naming pattern carries no {gain}"),
            Some((0, true))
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
            integration_line(&goals, &[Some((62, 100)), Some((40, 80))], 1).as_deref(),
            Some("4h 22m of 8h 20m taken")
        );
    }

    #[test]
    fn a_mosaics_header_plans_each_goal_on_every_panel() {
        let goals = [goal("L", "1x1", "1m", "100"), goal("Ha", "1x1", "5m", "80")];
        // rp sums good over the four panels; 4 × (100 × 1m + 80 × 5m)
        // planned.
        assert_eq!(
            integration_line(&goals, &[Some((250, 400)), Some((40, 320))], 4).as_deref(),
            Some("7h 30m of 33h 20m taken")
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

    #[tokio::test]
    async fn the_goal_row_fragment_serves_a_blank_row_or_nothing() {
        let state = state(reads(MockTargetsClient::new()));
        let added = body_of(goal_row_fragment(State(state.clone()), Query(Vec::new())).await).await;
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
            "camera",
        ] {
            assert!(
                added.contains(&format!(r#"name="goal[{key}][{field}]""#)),
                "{field}: {added}"
            );
        }
        let removed = goal_row_fragment(State(state), Query(pairs(&[("remove", "1")]))).await;
        assert_eq!(body_of(removed).await, "");
    }

    #[tokio::test]
    async fn custom_opens_the_readout_mode_menu_of_rps_modes() {
        let state = state(reads(MockTargetsClient::new()));
        let row = body_of(
            goal_row_fragment(
                State(state),
                Query(pairs(&[
                    ("goal[n1][open]", "1"),
                    ("goal[n1][camera]", "custom"),
                ])),
            )
            .await,
        )
        .await;
        assert_eq!(
            options(&row, "goal[n1][readout_mode]"),
            [
                (String::new(), "camera's mode".to_string()),
                ("Normal".to_string(), "Normal".to_string()),
                ("High Gain".to_string(), "High Gain".to_string()),
            ]
        );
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
                Query(pairs(&[
                    ("goal[n1][open]", "1"),
                    ("goal[n1][camera]", "custom"),
                ])),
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
    async fn the_goal_chip_fragment_closes_a_row_or_removes_a_blank_one() {
        let state = state(reads(MockTargetsClient::new()));
        let chip = body_of(
            goal_chip_fragment(
                State(state.clone()),
                Query(pairs(&[
                    ("goal[0][open]", "1"),
                    ("goal[0][filter]", "Ha"),
                    ("goal[0][exposure_duration]", "5m"),
                    ("goal[0][desired_count]", "20"),
                    ("goal[0][binning]", "1x1"),
                    ("goal[0][camera]", "||"),
                ])),
            )
            .await,
        )
        .await;
        assert!(
            chip.starts_with(r#"<div class="goal-chip" data-key="0">"#),
            "{chip}"
        );
        assert!(chip.contains("Ha 20 × 5m"), "{chip}");

        let blank = goal_chip_fragment(
            State(state),
            Query(pairs(&[
                ("goal[n1][open]", "1"),
                ("goal[n1][camera]", "||"),
            ])),
        )
        .await;
        assert_eq!(body_of(blank).await, "");
    }
}
