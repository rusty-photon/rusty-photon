# `rp-targets` Crate Design

A [`redb`](https://crates.io/crates/redb)-backed store for the imaging
**plan**: the operator's target list, the per-sub-spec acquisition
quotas, and the per-target overrides for grading thresholds and
scheduling constraints. Pure storage behind one trait — no
filesystem scanning, no ephemeris, no policy.

This is a workspace library, not a service. The `rp` orchestrator
consumes it directly. The store holds the *plan*; the *actuals*
(how many frames exist, which are good) are derived by `rp` from the
filesystem and the per-frame sidecars — they are deliberately **not**
in this crate. See [`docs/services/rp.md`](../services/rp.md) for how the
planner and MCP tools project this store onto the external surface and
compute progress; this doc covers the crate's own design.

## Scope

In scope — the crate is a typed CRUD repository over a single `redb`
file:

- **Targets** — a named pointing with denormalized coordinates, an
  active flag, and optional per-target overrides.
- **Acquisition goals** — the integration asked per
  `(filter, binning)`, or the desired frame count per
  `(filter, binning, exposure_duration)` sub-spec, optionally in a named
  readout mode, gain and offset, owned by a target.
- **Override storage** — per-target grading thresholds and scheduling
  constraints (the global defaults live in `rp` config; this crate
  stores only the deltas).
- **Lookups** — get/list/delete by slug; the planner scans the small
  set and orders in Rust.
- **Schema migration** — a `schema_version` key plus serde-tolerant
  value structs, so the on-disk format can evolve.

Out of scope — owned elsewhere, called out so the boundary is explicit
(see [Crate boundary](#crate-boundary-pure-plan-repository)):

- **Progress derivation** (filename scan + sidecar grading) — `rp`'s
  planner. The crate never touches `data_directory`.
- **The file-naming template engine** (render + parse) — `rp` session
  layer. See [rp Integration](#rp-integration-outside-this-crate).
- **Ephemeris evaluation** (is the target up / is the moon too close) —
  [`rp-ephemeris`](rp-ephemeris.md), driven by `rp`'s planner. The
  Moon is judged per filter, by rules in `rp`'s config
  ([rp.md § Moon Avoidance](../services/rp.md#moon-avoidance)), so a
  target stores no Moon limit, only whether it opts out of those rules
  (`avoid_moon`).
- **The grader** that measures per-frame metrics, and the verdict on
  them, which `rp` gives; this crate only stores the *thresholds* the
  verdict is computed against.
- **The catalog** — [`rp-catalog`](../../crates/rp-catalog) stays the
  embedded read-only source of truth. Targets **denormalize** the
  resolved coordinates; no catalog rows are stored here.
- **Frames, sidecars, and the event log** — FITS + sidecar JSON files
  and the in-RAM event ring buffer.

## Crate boundary (pure plan repository)

`rp-targets` follows the workspace convention that crates are
single-purpose: `rp-ephemeris` is pure math, `rp-catalog` is pure
lookup, `rp-fits` is pure I/O. `rp-targets` is pure plan storage.

The division of labour with the consumer:

```
                    ┌──────────────────────── rp (services/rp) ───────────────────────┐
                    │  planner/decision.rs                                            │
   rp-catalog ──────┼─►  resolve name → coords (at add-time)                          │
                    │       │                                                         │
                    │       ▼                                                         │
  ┌─ rp-targets ─┐  │   TargetStore  (this crate: stored plan)                        │
  │ TargetStore  │◄─┼───  upsert / get / list / delete / set-goals                    │
  │ Redb impl    │  │       │                                                         │
  └──────────────┘  │       ▼                                                         │
                    │   compose with:                                                 │
   rp-ephemeris ────┼─►   alt/az, moon separation, meridian  (eligibility)            │
   filesystem ──────┼─►   scan <data_directory> → total; read sidecars → good/rejected│
                    │       │                                                         │
                    │       ▼   "pick next target" / "progress for target X"          │
                    └─────────────────────────────────────────────────────────────────┘
```

The crate is testable in isolation (no filesystem, no clock, no
network).

## Data Model

Three small types. Acquisition goals are **embedded** in the target
value rather than living in a second table: a target and its handful of
goals are always read and written together, the set is bounded
(single-digit rows per target), and embedding makes "load a target with
its quotas" a single atomic value read. The whole store is a few tens of
targets, so there are no secondary indexes — listing scans and sorts in
Rust.

```rust
/// A planned pointing plus its acquisition goals.
pub struct Target {
    /// Immutable identity and on-disk/filename token (e.g. "m33",
    /// "ngc7000-east", "comet-12p"). Lower-cased, filename-safe.
    pub slug: TargetSlug,
    /// Operator-facing name; freely editable without breaking the
    /// identity or existing on-disk frames (e.g. "M33 — Triangulum").
    pub display_name: String,

    // --- Pointing (denormalized; validated IcrsCoord, see note below) ---
    // Serialized as a nested `coord` object
    // {ra_hours, dec_degrees}; not `#[serde(flatten)]`.
    pub coord: IcrsCoord,

    // --- Catalog provenance (None for non-catalog targets) ---
    /// Canonical catalog name this was resolved from, e.g. "NGC 224".
    pub catalog_ref: Option<String>,
    /// Denormalized at add-time from `rp_catalog::ResolvedTarget`.
    pub object_type: Option<String>,
    pub magnitude: Option<f64>,
    pub size_arcmin: Option<f64>,

    // --- Framing ---
    /// Sky position angle to frame this target at, in degrees east of
    /// north (rp.md § Target Store → Position angle). None ⇒ inherit
    /// the imaging train's configured default angle, then 0.0
    /// north-up — resolved by rp at read time, never written back.
    /// `#[serde(default)]`, so a row written without the field
    /// deserializes as None — no schema-version bump, like the
    /// writer-identity fields.
    pub position_angle_degrees: Option<f64>,
    /// The target as a mosaic of panels (rp.md § Target Store →
    /// Mosaics). None ⇒ a single frame. `#[serde(default)]`, so a row
    /// written without the field deserializes as None — no
    /// schema-version bump.
    pub mosaic: Option<Mosaic>,

    // --- Planning ---
    pub active: bool,
    pub goals: Vec<AcquisitionGoal>,

    // --- Per-target overrides (None ⇒ use rp-config global default) ---
    pub scheduling: Option<SchedulingConstraints>,
    pub grading: Option<GradingThresholds>,

    pub notes: Option<String>,
    /// RFC3339; set by rp at the call boundary (the crate takes the
    /// timestamp as a parameter — it does not read the clock).
    pub created_at: String,
    pub updated_at: String,
    /// Writer identity (rp.md § Target Store → Writer identity):
    /// "operator" for the operator MCP tools, an import's `source.kind`
    /// otherwise. `created_by` is preserved across upserts like
    /// `created_at`; `updated_by` is stamped on every write. Both
    /// `#[serde(default = "operator")]`, so a row written without them
    /// deserializes as operator-owned — no schema-version bump (see
    /// Schema migration below).
    pub created_by: String,
    pub updated_by: String,
}

/// What a target is to gather through one filter: an integration, or
/// frames of one exposure. The filter, the binning, the camera settings
/// the goal names and, for frames, the exposure are the quota key from
/// the filename scheme (frame type
/// is always Light for goals). A setting the goal leaves unset matches
/// a frame taken at any value of it.
pub struct AcquisitionGoal {
    pub filter: String,          // "Ha", "L", "R", ...
    pub binning: Binning,        // rp_vocabulary::Binning, serde = "1x1"
    /// The goal's form, its fields flat beside the others in the JSON.
    pub quota: GoalQuota,
    /// The camera's readout mode, by its `ReadoutModes` name
    /// ("High Gain Mode 16BIT"). The three settings are
    /// `#[serde(default, skip_serializing_if = "Option::is_none")]`: a
    /// row written without them reads as unset, with no schema-version
    /// step, and a goal that leaves one unset omits it on the wire.
    pub readout_mode: Option<String>,
    /// The camera's `Gain` and `Offset`, as the driver takes them.
    pub gain: Option<i32>,
    pub offset: Option<i32>,
}

/// The two forms of a goal (rp.md § Goal forms). A goal's JSON carries
/// the fields of exactly one; both, neither, or half of one fails to
/// deserialize, naming the field.
pub enum GoalQuota {
    /// `exposure_duration` (humantime) and `desired_count`.
    Frames { exposure_duration: Duration, desired_count: u32 },
    /// `integration` and `fallback_sub`, both humantime.
    Integration { integration: Duration, fallback_sub: Duration },
}

/// A grid of panels around the target's centre, each a frame of one
/// optical train. The store keeps the grid; rp derives each panel's
/// centre when it reads the target, from the target's centre and the
/// train's field and angle as they are then (rp.md § Mosaics), through
/// `Mosaic::panels` (below), which ui-htmx calls too, so it draws the
/// panels rp images. `upsert_target` refuses a block out of range
/// (`Mosaic::validate`).
pub struct Mosaic {
    /// The optical train whose field sizes the panels.
    pub train_id: String,
    /// Panels along the frame's width, the sensor's x axis: 1–8.
    pub columns: u8,
    /// Panels along the frame's height: 1–8. `columns × rows` is at
    /// least 2; a 1 × 1 grid is a single frame and is refused.
    pub rows: u8,
    /// How much of a frame two neighbouring panels share, in percent:
    /// 0–50.
    pub overlap_percent: u8,
    /// Each cell's panel number, along each row and then down the rows,
    /// from 1 and each a different one, with gaps where panels have gone.
    /// `None` numbers the cells 1, 2, … in that order. A panel keeps its number as the grid grows
    /// round it, and a new panel takes one above every number the grid
    /// holds. This and `anchor` are
    /// `#[serde(default, skip_serializing_if = "Option::is_none")]`: a
    /// block written without them reads as unset, with no schema-version
    /// step, and one that leaves them unset omits them on the wire.
    pub numbers: Option<Vec<u16>>,
    /// The anchor panel, one of the numbers: the panel at the target's
    /// centre, round which the grid is laid out, as a single frame grown
    /// into a mosaic keeps its frame. `None` for a mosaic without one,
    /// laid out round its own centre.
    pub anchor: Option<u16>,
}

impl Mosaic {
    /// The ranges above, the first broken as a `MosaicError` whose
    /// `field()` names the field at fault.
    pub fn validate(&self) -> Result<(), MosaicError>;
    /// `columns × rows`, known whatever the train's field.
    pub fn panel_count(&self) -> u16;
    /// Each cell's panel number, in the order the cells run.
    pub fn numbers(&self) -> Vec<u16>;
    /// Whether `other`, a block written over this one, keeps the panels
    /// `numbers` at their places: the same train, each of them among its
    /// numbers, and each the same columns and rows from every other as
    /// here. rp refuses a write that does not keep the panels that have
    /// Light frames (rp.md § Mosaics).
    pub fn kept(&self, other: &Mosaic, numbers: &[u16]) -> bool;
    /// Whether a grid whose camera turns from one angle to the other runs
    /// its cells from another corner: the angle, taken within a half-turn
    /// of north, crosses from one side of that half-turn to the other, so
    /// each number changes to the opposite cell's place. rp refuses such a
    /// turn while a panel has Light frames.
    pub fn runs_from_another_corner(before_degrees: f64, after_degrees: f64) -> bool;
    /// The panels around `centre` for a train of `field` whose camera
    /// frames the target at `angle_degrees` (the position angle of the
    /// sensor's y axis east of north): the anchor panel at `centre`,
    /// or, without one, the grid's centre there. `None` for a block out of
    /// range, a field that is not a positive finite size, or an angle
    /// that is not finite.
    pub fn panels(&self, centre: IcrsCoord, field: FieldOfView, angle_degrees: f64)
        -> Option<PanelLayout>;
}

/// A train's field in degrees on the tangent plane: the width along the
/// sensor's x axis and the height along its y axis, each
/// `pixel_size × sensor_size / focal_length`.
pub struct FieldOfView { pub width_degrees: f64, pub height_degrees: f64 }

pub struct PanelLayout {
    /// Every panel, in the order the cells run.
    pub panels: Vec<Panel>,
    /// The smallest overlap between neighbouring frames, in percent of
    /// a frame along the axis they neighbour on; negative where a gap
    /// opens.
    pub min_overlap_percent: f64,
}

pub struct Panel {
    /// The cell's number (`Mosaic::numbers`): without `numbers`, from 1
    /// at the top-left panel as the grid is drawn north up and east left,
    /// then along each row, then down the rows.
    pub number: u16,
    /// Whether the panel is the anchor panel, at the target's centre.
    pub anchor: bool,
    /// From 0 at the top, and from 0 at the left.
    pub row: u8,
    pub column: u8,
    /// Where the camera points for the panel.
    pub centre: IcrsCoord,
    /// The frame the camera takes there, at the angle about north at
    /// the panel's centre: top-left, top-right, bottom-right and
    /// bottom-left as the grid is drawn.
    pub corners: [IcrsCoord; 4],
}

// Binning and IcrsCoord are the shared plan value types from
// `rp-vocabulary`, re-exported here as `rp_targets::{Binning,
// IcrsCoord}`. `Binning { pub x: u8, pub y: u8 }` serializes as its
// canonical `"AxB"` string; `IcrsCoord` is a validated newtype (private
// fields, `try_new`).

/// Per-target scheduling constraints. Each `None` field falls back to
/// the rp-config global default. *Stored here; rp's planner evaluates
/// `min_altitude_degrees` via rp-ephemeris and honours `avoid_moon`
/// (§ Constraint evaluation).*
pub struct SchedulingConstraints {
    pub min_altitude_degrees: Option<f64>,
    /// `Some(false)` opts the target out of rp's per-filter Moon rules
    /// (rp.md § Moon Avoidance → A target that opts out).
    pub avoid_moon: Option<bool>,
    /// Max |hour angle| from the meridian, in hours, the target may be
    /// imaged at (e.g. 2.0 ⇒ within ±2 h of transit). None ⇒ no window.
    pub meridian_window_hours: Option<f64>,
}

/// Per-target grading thresholds. Each `None` falls back to the rp-config
/// global default, and past it the last four to a default of rp's own. Each
/// is `#[serde(default)]`, so a row written without one reads as unset, with
/// no schema-version step. *Stored here; rp's progress derivation applies them to
/// the metrics in each frame's sidecar (§ Progress derivation).*
pub struct GradingThresholds {
    pub max_hfr_pixels: Option<f64>,
    pub min_star_count: Option<u32>,
    pub max_eccentricity: Option<f64>,
    pub min_snr: Option<f64>,
    pub min_transparency: Option<f64>,
    pub max_background_rise: Option<f64>,
    pub max_hfr_ratio: Option<f64>,
    pub min_star_count_ratio: Option<f64>,
}
```

### Identity: the slug

`TargetSlug` is a parse-don't-validate newtype (see
[development-workflow.md](../skills/development-workflow.md#parse-dont-validate-for-config)).
It has **two constructors and exactly one derivation**:

- `TargetSlug::from_display_name(&str)` is the only way a human-readable
  name becomes a slug:
  1. The name folds to ASCII by `rp_vocabulary::fold_to_ascii`
     ([rp-vocabulary.md § The ASCII form of a name](rp-vocabulary.md#the-ascii-form-of-a-name)),
     the fold rp writes FITS cards with. Accented letters lose their
     accents (`é` → `e`, `ñ` → `n`), typographic dashes and quotes become
     `-` and `'`, and invisible copy-paste characters drop. So an
     editor's en dash or a pasted zero-width space derives what the
     plain spelling does.
  2. Apostrophes are dropped, so a possessive stays one word.
  3. A `+` directly before a digit, a declination's sign as in
     `"J2059+4432"` or `"BD+60 2522"`, becomes `p`. A minus cannot do
     the same, because `-` is the slug's own separator, kept as written.
  4. Every run of whitespace or of any other character outside
     `[A-Za-z0-9-]` is a word break, and that includes a letter that has
     no ASCII decomposition, such as `ß`, `ø` or a non-Latin letter.
  5. The words are lower-cased and joined with a single `-`.

  | Name | Slug |
  |---|---|
  | `"NGC 7000"` | `ngc-7000` |
  | `"Comet Test"` | `comet-test` |
  | `"Pleiades (M45)"` | `pleiades-m45` |
  | `"Barnard's Loop"` | `barnards-loop` |
  | `"NGC 2264 / Cone"` | `ngc-2264-cone` |
  | `"Sh2-155 (Cave)"` | `sh2-155-cave` |
  | `"Hélix"` | `helix` |
  | `"J2059+4432"` | `j2059p4432` |
  | `"J0530-0045"` | `j0530-0045` |

  It is idempotent: a valid slug is a single word of `[a-z0-9-]`, so
  re-deriving one is a no-op. That is also why a hyphen in the name is
  kept as written, never collapsed or trimmed. A name that leaves
  nothing to join, with no ASCII letter, digit or hyphen after folding,
  such as `"(?)"` or a name written wholly in a non-Latin script, has no
  slug to derive and is refused. `TargetSlugError::NothingToDerive`
  names the name. The display name itself keeps every character. Only
  the slug is derived from it.
- `TargetSlug::new(&str)` parses an already-canonical token. It
  lower-cases and validates, but **rejects whitespace and every other
  character outside `[a-z0-9-]`** rather than normalizing it. The error
  names the slug `from_display_name` derives from the same input, so a
  caller who passed a display name to a `slug` parameter, such as
  `"Pleiades (M45)"`, is told to use `pleiades-m45`.

Splitting them this way is deliberate. Two constructors that each
accepted a name and answered *differently* — one stripping whitespace,
one hyphenating it — would make a target stored under one spelling
invisible to any lookup that used the other, with a silent `progress:
null` rather than an error as the symptom. One lossy step, in one place,
is what keeps the stored spelling and the looked-up spelling in
agreement.

The slug is **immutable** once created — it is the
on-disk acquisition identity (the `{target}` token in every frame's path
and name), so changing it would orphan existing frames. Renames change
`display_name`, never the slug. Slug collisions on add are the caller's
(`rp`'s) responsibility to resolve before `upsert` (see
[Slug allocation](#slug-allocation-add-time) — e.g. `ngc-7000` →
`ngc-7000-2`); `upsert` of an existing slug is an in-place update, never
a silent second row.

This mirrors `rp-catalog`, which already keys objects by a normalized
name rather than a surrogate id. UUIDs in this codebase identify
*transient operational artifacts* (exposure documents, operations,
events); a target is a durable plan entity, so it is name-keyed.

**Panel slugs.** A mosaic's panel is named by its target's slug, `--p`
and the panel's number from 1: `andromeda-m31--p1`
([rp.md § Mosaics](../services/rp.md#mosaics)).
`TargetSlug::panel(n)` builds it and `TargetSlug::as_panel()` splits it
back into the target's slug and the number, for exactly the slugs
`panel` builds (a number of 0, one with a leading zero, or nothing
before the marker split into nothing). A panel has no row of its own;
its slug is its `{target}` on disk, so each panel's frames are its own.
The shape is reserved for panels: `TargetSlug::is_panel_shaped()` is
true of any slug ending in `--p` and digits, and slug allocation treats
such a base as taken and suffixes it, as it does any taken base
(`"M31--p1"` derives `m31--p1` and is stored as `m31--p1-2`), so no
target's slug is ever a panel's.

### Coordinates: validated `IcrsCoord`, nested `coord` object

The pointing is `coord: IcrsCoord` — the validated plan value type from
[`rp-vocabulary`](rp-vocabulary.md), re-exported as
`rp_targets::IcrsCoord`. It is a private-field newtype constructed
through `IcrsCoord::try_new` (`ra_hours ∈ [0,24)`,
`dec_degrees ∈ [-90,90]`), so a `Target` cannot hold an out-of-range
pointing: no write path (`add_target`, `update_target`, an import) can
build one without passing the check. The coordinate is **not**
`#[serde(flatten)]`ed — it
serializes as a nested `coord` object,
`"coord": { "ra_hours": <f64>, "dec_degrees": <f64> }`, one canonical
coordinate shape shared by the on-disk redb store and the MCP wire (the
`target_to_json` output of `get_target`/`list_targets`/`add_target`); read
sites use `coord.ra_hours()` / `coord.dec_degrees()`.

`rp_catalog::ResolvedTarget` holds the same type, so catalog → store →
planner is one `IcrsCoord` type. `rp_ephemeris::IcrsCoord` is a
*separate* computed, `NaN`-capable type (a false cognate), bridged by
`From`/`TryFrom` at the planner boundary
([rp-vocabulary.md § Not this crate](rp-vocabulary.md#not-this-crate-false-cognates)).
Both are distinct from the Star Adventurer GTi driver's
**mount-local** `MechHa`/`Ra`/`Dec` typed quantities, which model
frame/unit mix-ups in pointing math and are not plan data.

## The `TargetStore` trait (the seam)

One async trait — the single seam between the plan store and `rp`.
`redb` is a synchronous engine; the shipped impl does each operation's
work on the Tokio blocking pool (`spawn_blocking`), exactly as
`rp-fits`/`persistence::document` already wrap blocking sidecar I/O. The
async surface keeps the consumer ergonomic inside `rp`'s async planner.

```text
upsert_target(target)            -> Result<(), TargetStoreError>
get_target(slug)                 -> Result<Option<Target>, TargetStoreError>
list_targets()                   -> Result<Vec<Target>, TargetStoreError>
delete_target(slug)              -> Result<bool, TargetStoreError>   // false = absent
set_goals(slug, Vec<AcquisitionGoal>, WriteStamp) -> Result<(), TargetStoreError> // replace the set
```

`WriteStamp {updated_at, updated_by}` carries the last-write
attribution for `set_goals` — the store never reads the clock, so rp
supplies both at the call boundary, exactly as it does for the
`Target` fields on `upsert_target`.

`list_targets` returns every row; the planner filters (`active`, the
altitude floor) and orders (nearest transit; with the Moon below the
horizon, the next exposure that needs the darkest sky among the
targets transiting together and those near the zenith; then least
progress; then the filter in the wheel — rp.md § Decision Logic) in
Rust — the row
count is tens, so a scan-and-sort is cheaper and simpler than
maintaining an index.
There is intentionally **no** `record_exposure`/counter-mutation method:
actuals are derived from the filesystem, never written here
(see [rp Integration](#rp-integration-outside-this-crate)).

**Return contract.** `get_target` and `list_targets` return
fully-populated `Target` values *including* their embedded `goals`, so a
single `list_targets` call answers all-target progress with no N+1 fetch.
`list_targets` is sorted by slug (deterministic; the planner re-sorts by
its own policy). `delete_target` returns `false` for an absent slug;
`set_goals` on an absent slug returns `TargetStoreError::NotFound`, and
rejects a goal set that contains two overlapping goals or a zero
`desired_count`, `exposure_duration`, `integration` or `fallback_sub`;
`upsert_target` also rejects a
`mosaic` block out of range (`TargetStoreError::InvalidMosaic`). Two
goals of a form overlap when one frame
could count toward both: they share `(filter, binning)`, and
`exposure_duration` between two fixed goals, and each of `readout_mode`,
`gain` and `offset` is
the same in both or unset in at least one (readout modes compared in
their filename form, § File-naming template). A time goal and a fixed
goal of the same frames stand together, each frame counting for the
fixed goal when it has its exposure and for the time goal otherwise, and
overlap only when the time goal's `fallback_sub` is the fixed goal's
`exposure_duration`, since its own subs would then count for the other. A `readout_mode` with no
filename form is rejected too.

**Upsert precedence.** `upsert_target` writes the whole value (including
`goals`) atomically. On upsert of an existing slug the stored
`created_at` **and** `created_by` are preserved (the impl reads the
prior row and keeps both, so creation attribution survives later
edits); `updated_at`, `updated_by`, `display_name`, coordinates,
overrides, and `goals` take the supplied values. `set_goals` is the
goals-only fast path (it applies its `WriteStamp` to
`updated_at`/`updated_by` and leaves the rest of the row untouched);
`upsert_target` and `set_goals` are the only writers of `goals`.

Errors are a `thiserror` enum:

```rust
pub enum TargetStoreError {
    Open(redb::DatabaseError),
    Txn(redb::TransactionError),
    Table(redb::TableError),
    Storage(redb::StorageError),
    Commit(redb::CommitError),
    Encode(serde_json::Error),
    /// The redb file-format generation is older than this build's redb;
    /// run the documented one-time `Database::upgrade()`.
    RedbUpgradeRequired,
    /// On-disk schema_version is newer than this build understands.
    UnsupportedSchemaVersion { found: u32, supported: u32 },
    /// A goals-only operation referenced a slug with no stored target.
    NotFound { slug: String },
    /// A goal set (upsert or set_goals) holds two overlapping goals or
    /// a goal that asks for nothing.
    InvalidGoals { reason: String },
    /// An upserted target's `mosaic` block is out of range.
    InvalidMosaic(MosaicError),
    /// The blocking task running a redb operation panicked or was cancelled.
    Join(String),
    /// The meta table holds a value this crate never writes (hand-edited
    /// or corrupt file).
    Corrupt(String),
}
```

## `RedbTargetStore` (raw-redb implementation)

### On-disk layout

Two tables in one `redb` database file:

```text
targets : TableDefinition<&str, &[u8]>   // slug → serde_json(Target)
meta    : TableDefinition<&str, &[u8]>   // "schema_version" → u32 (LE bytes)
```

Values are encoded with `serde_json`. JSON (vs a compact binary codec
like `postcard`) is deliberate: it is already a workspace dependency, the
data volume is trivial, and the values stay dumpable/inspectable — a
`rp targets export` style tool is a plain read + `to_writer`. The tiny
size cost is irrelevant at tens of targets.

A single `redb::Database` is opened once at `rp` startup, wrapped in an
`Arc`, and shared. Each trait method clones the `Arc` into a
`spawn_blocking` closure that runs one `redb` transaction:

- **Reads** (`get`/`list`) use `begin_read()` → `open_table` → `get`/range.
- **Writes** (`upsert`/`delete`/`set_goals`) use `begin_write()` →
  `open_table` → `insert`/`remove` → `commit()`.

`redb` is fully ACID — a write is durably committed (with `fsync`) or not
at all, and a crash mid-commit leaves the previous committed state
intact. This **matches the crash-safety bar** the rest of the system
holds via atomic-write-by-rename + `fsync` (the `rp-fits` atomic helper
and rp's `persistence::document` sidecar writes), so the plan store needs
no extra durability machinery of its own.

`redb` guarantees backward compatibility *within* an on-disk file-format
generation, but the generation has changed across major releases
(v1→v2→v3): opening an older file with a newer `redb` returns
`DatabaseError::UpgradeRequired` and needs a one-time
`Database::upgrade()`. This is **distinct from** the crate's own
`schema_version` (which versions the *value* shape, not redb's file
layout). `redb` is therefore pinned to a known major in the workspace
`Cargo.toml`, and `RedbTargetStore::open` surfaces a
redb-format bump as a dedicated `TargetStoreError::RedbUpgradeRequired`
rather than burying it in the opaque `Open` variant — so a format upgrade
is an explicit, logged step, not a silent failure.

### Schema migration

On open, read `meta["schema_version"]`:

- **absent** → fresh database; write `CURRENT_SCHEMA_VERSION`.
- **== current** → proceed.
- **< current** → run the ordered migration steps `vN → vN+1` inside a
  single write transaction, then bump the version. Additive,
  non-breaking field changes need no step at all: value structs
  `#[serde(default)]` their new fields and tolerate unknown ones, so an
  old value deserializes into the new `Target` directly. A migration
  step is only authored for a breaking re-shape (rename, split, type
  change), as a `Target_vN → Target` transform. Removing a field an
  older build requires needs no step either, but bumps the version, so
  that the older build refuses the database at open instead of failing
  on each row a newer build has written. `CURRENT_SCHEMA_VERSION` is 3:
  a time goal has no `exposure_duration` and no `desired_count`, which
  version 2 builds require of every goal, and a row a version 2 build
  writes has no `priority`, which version 1
  builds require, while an upgraded version 1 database keeps each row's
  `priority` until the row is rewritten. No step exists: a fixed goal's
  JSON is the same in every version, so an older
  database is stamped current on open and its rows read as they are.
- **> current** → `UnsupportedSchemaVersion` (refuse to run against a
  database written by a newer build, rather than silently dropping
  fields). rp opens the store at startup and does not start against a
  refused one, so rolling rp back past a version bump needs the store
  file as it was before the upgrade.

### File location

Configurable via `target_store.db_path`, defaulting to
`<session.data_directory>/targets.redb` so the plan travels with the
frames it describes and a single directory copy backs up both. Backup is
"copy the one file" — `redb` is a single-file store.

## rp Integration (outside this crate)

Everything in this section lives in `services/rp`, not in `rp-targets`.
It is documented here because it is the context that makes the crate
useful. [rp.md § Target Store](../services/rp.md#target-store) is the
authoritative home of the target contracts and this is their summary;
§ File-naming template below is itself the home of the naming-token
contract, which rp.md § Persistence points to.

### Slug allocation (add-time)

`rp` derives and resolves the slug before calling `upsert_target`:

1. Base = `TargetSlug::from_display_name(catalog_ref.unwrap_or(display_name))`
   — the same derivation for every form, so a catalog add bases on
   `"NGC 7000"` → `ngc-7000` and a custom add on the operator's name,
   `"Comet Test"` → `comet-test`.
2. Probe `get_target(base)`. **Absent** → use `base`.
3. **Present and the same object** (coordinates within 10′ of each
   other; `catalog_ref` is not compared) → treat as an in-place edit: reuse the slug
   and `upsert` (the rename / re-add path).
4. **Present and a different object** → allocate the lowest unused
   `"{base}-{n}"` for `n` from 2 (`ngc-7000-2`, `ngc-7000-3`, …), taking
   the first free suffix. By the pigeonhole principle a free suffix is
   guaranteed within `list_targets().len() + 1` probes, so the search
   always terminates — no arbitrary cap or exhaustion error is needed.

A base shaped like a mosaic's panel slug (`TargetSlug::is_panel_shaped`)
is taken whatever the store holds and goes to step 4, for every form,
the import form included.

Contract: adding NGC 7000 twice with different framing yields `ngc-7000`
and `ngc-7000-2`; re-adding the same object updates it in place. This is
rp policy — the crate only enforces that `upsert` of an existing slug is
an in-place overwrite, never a duplicate row.

`add_target`'s `source` import form (rp.md § Target Store → Import
form) deviates deliberately: identity is proximity-only dedup against
`target_store.import.dedup_arcsec` rather than the 10′ same-object
window (two framings of one object are two targets), an
import only ever upserts a row that is still pending and import-owned
(`!active && updated_by == source.kind`), and a base-slug collision
always suffix-allocates.

### File-naming template (render + parse)

`rp::config::naming_template` validates both patterns at config load
against the token contract below and compiles each into a
`CompiledTemplate` — `compile`/`render`/`parse`, regex-backed,
unit-tested including a `parse(render(x)) == x` round trip against the
documented example below. `capture`'s `target`/`frame_type` parameters
drive both patterns: `capture` renders the full path (replacing
`<doc_uuid_8>.fits`) whenever `frame_type` is supplied and
`session.file_naming_pattern` is configured, and calls
`parse` to derive each new frame's `{frame_number}` by scanning its
target directory. The same two compiled templates drive the multi-night
frame scan behind target *progress* derivation
(`get_target`/`list_targets`/`get_session_progress`/`get_target_status`
and the planner itself) — see rp.md § Progress derivation.

**Calibration frames (`Dark`/`Flat`/`Bias`) and the `{target}` token.**
These frames don't image a sky object, so `capture` uses a **reserved
slug equal to the lowercased frame type** (`"dark"`/`"flat"`/`"bias"`)
for `{target}` when no explicit `target` is supplied — a single shared
bucket per calibration type. An explicit `target` is accepted too
(resolved against the store like a `Light` frame) and files the frame
under that target's own slug: the shared bucket assumes one set of
flats serves every target in a night (adequate rotator repeatability),
and a rig whose rotator cannot reliably return to the same position
needs flats taken right after each target finishes, tied to that
target. See rp.md § Capture Tool Details for the full resolution
rules, including the `"NA"`/`0` fallback `{filter}`/`{filter_position}`
render when no filter wheel is present (or, for `Dark`/`Bias`, always),
and the `"NA"` `{sensor_temp}` renders for a camera with no temperature
sensor or a read that gave no reading.

**Diagnostic captures are not filed by target.** A focus sweep's
captures and `center_on_target`'s internal diagnostic captures call
`capture` with `frame_type` omitted and land as flat files. They can
run several times against one target in a night, which
`{night_date}`-granularity directories cannot tell apart, and the shape
table below has no `{time}` token; how to file them is an open design
question (rp.md § Capture Tool Details).

`session.file_naming_pattern` (rp.md § Persistence) and
`session.directory_pattern` are **round-trippable** templates. Tokens
use the `{token}` brace syntax; an unrecognized token is rejected at
config load (§ Config-load validation below). `file_naming_pattern`
has no default — unset, `capture` writes flat `<doc_uuid_8>.fits`
files — and `directory_pattern` defaults to the first line below
whenever `file_naming_pattern` is set. Together the two lines spell
out the scheme the [Configuration](#configuration) example sets:

```
directory_pattern    = "{target}/{night_date}/{frame_type}"
file_naming_pattern  = "{target}_{filter}_{binning}_{frame_number}_{exposure_duration}_fpos_{filter_position}_{sensor_temp}"
```

Target rendering example (note the lowercase `{target}` slug — the
renderer emits the slug verbatim and the parser's `[a-z0-9-]+` shape
requires it):
`m33/2026-06-02/Light/m33_Ha_1x1_0002_2m_fpos_680_-20C_a1b2c3d4.fits`

The trailing `_a1b2c3d4` is **not** rendered from the pattern: `rp`
appends every frame's UUID-8 (the first 8 hex characters of its
exposure-document id) after the rendered `file_naming_pattern`, so the
on-disk name is always `<rendered pattern>_<uuid8>.fits`. The suffix is
the disk-fallback resolver's reverse-lookup key (rp.md § Document
Resolution), which is why it is fixed rather than a token an operator
could omit or move — a pattern containing `{uuid8}` is rejected at
config load. The compiled file template parses the suffix back too, so
`parse(render(x)) == x` holds including the document id.

Each token has a **typed shape** so the template compiles to an anchored
regex with named captures — never a naive `split('_')`, which the
`fpos_{filter_position}` literal-plus-value segment would break:

| Token | Shape (regex) | Source |
|---|---|---|
| `{target}` | `[a-z0-9-]+` | target slug |
| `{filter}` | `[A-Za-z0-9]+` | filter name |
| `{binning}` | `\d+x\d+` | `Binning` |
| `{frame_number}` | `\d+` | per-spec sequence, rendered zero-padded to width 4 (`0002`) |
| `{exposure_duration}` | `(?:\d+(?:ns\|us\|ms\|s\|m\|h\|d))+` | `Duration` as space-free humantime (`2m`, `5m`, `32us`) |
| `{filter_position}` | `\d+` | wheel slot |
| `{sensor_temp}` | `-?\d+C\|NA` | measured at capture; `NA` when unknown — a camera with no temperature sensor, or a read that gave no reading |
| `{night_date}` | `\d{4}-\d{2}-\d{2}` | observing-night date |
| `{frame_type}` | `Light\|Dark\|Flat\|Bias` | capture intent |
| `{readout_mode}` | `[A-Za-z0-9]+` | the readout mode's name in its filename form (`HighGainMode16BIT`); `NA` when unknown |
| `{gain}` | `-?\d+\|NA` | `Gain` read at capture; `NA` when unknown |
| `{offset}` | `-?\d+\|NA` | `Offset` read at capture; `NA` when unknown |

(The `_<uuid8>` suffix, shape `[0-9a-f]{8}`, is appended to every
rendered `file_naming_pattern` and is not in this table on purpose:
it has no token spelling.)

`{exposure_duration}` uses the **same** humantime encoding as the goal
wire and the `humantime_serde` store value — `humantime::format_duration`
(so 300 s is `5m`, 120 s is `2m`), with humantime's inter-unit spaces
stripped (`1s 500ms` → `1s500ms`) so it stays a single filename token;
`humantime::parse_duration` reads the space-free form back unchanged. A
whole-second form would truncate a sub-second calibration exposure (a
32 µs bias) to `0s`; humantime carries `32us`/`500ms` faithfully. `{frame_number}`
renders zero-padded to width 4. `{frame_type}` names all capture intents,
but only `FrameType=Light` frames bucket against `AcquisitionGoal` quotas
(Dark/Flat/Bias live under their own dirs).

`{readout_mode}`, `{gain}` and `{offset}` carry a frame's camera
settings, so a goal that names one can find its frames (rp.md § Goal
camera settings). They are optional tokens: a pattern without them
names frames as before, and only a goal naming a setting needs its
token. A readout mode's **filename form** is its name folded to ASCII
(`rp_vocabulary::fold_to_ascii`) with every character but an ASCII
letter or digit removed (`High Gain Mode 16BIT` → `HighGainMode16BIT`);
`rp_targets::readout_mode_filename_form` is the one implementation, which
`capture`'s render, the progress scan and `validate_goals` all call. A
name with no letter or digit has none. A value that is not known renders
`NA` and matches no goal that names that setting.

**Config-load validation (parse-don't-validate)**
(`rp::config::naming_template`). Both patterns are parsed and checked
at startup; a bad pattern fails the load, not a session.
`file_naming_pattern`'s rejection rules: the pattern must contain every
token needed to derive the quota key (`{target}`, `{filter}`,
`{binning}`, `{exposure_duration}`), and must not contain `{uuid8}` —
per-frame uniqueness comes from the suffix `rp` appends, never from the
pattern, so `{frame_number}` is optional. Both patterns are also
refused when empty, when a `{` is never closed, or when their text is
path syntax or illegal in a filename on a supported platform (a `/` in
`file_naming_pattern`, a `directory_pattern` that is not a canonical
relative path, `\`, `:`, Windows' illegal characters); rp.md
§ Persistence gives those rules and their reasons. `validate_plan`'s
`naming_pattern` entity applies the same checks without loading a
config. `directory_pattern` skips the
quota requirement (its documented default,
`"{target}/{night_date}/{frame_type}"`, has none of those tokens) but is
checked against everything below. Both must compile to an
unambiguous anchored regex, one that splits every name one way only.
Two tokens directly adjacent with no literal between them are always
rejected (e.g. `{frame_number}{exposure_duration}`, or `{target}`
immediately before `{night_date}`, whose hyphens and digits the
`[a-z0-9-]+` slug would swallow). A literal between two tokens places
their boundary from one of its ends, judged against each token's
**alphabet** — every character its shape in the table above admits
anywhere in a value (`[A-Za-z0-9]` for `{readout_mode}`; `-`, digits,
`N` and `A` for `{gain}` and `{offset}`):

- **from its first character**, when the token before it cannot
  contain that character: that token ends at the first one;
- **from its last character**, when the token after it cannot contain
  that character: that token starts just after the last one.

A literal placed from neither end is rejected: `0` between `{filter}`
and `{gain}` reads `a001` as `a`/`01` and as `a0`/`1`. Reading the
pattern left to right, the literals must be placed from their first
character up to some point and from their last after it, so a literal
placed only from its first character may not follow, anywhere later, one
placed only from its last: in `{readout_mode}g{gain}x{filter}`,
`{readout_mode}` can contain `g` and `{filter}` can contain `x`, and
`ag1xg2xb` reads as `a`/`1`/`g2xb` and as `ag1x`/`2`/`b`. The anchors fix
where the first token starts and where the last one ends (the UUID-8
suffix is fixed-width), so under this rule the tokens before that point
are fixed left to right, the ones after it right to left, and the token
at the point from both sides. `_` appears in no alphabet, so it places a
boundary from either end; that is why the default pattern is
unambiguous and never falls back to `split('_')`, and why
`…_{readout_mode}_g{gain}_o{offset}_…` is accepted: each `_g`/`_o` is
placed by its `_`. The rule looks at alphabets only, not at where in a
value a character may sit, so it also rejects a few patterns a token's
fixed width or structure would keep unambiguous, such as
`{night_date}-{night_date}`. Unknown tokens are rejected with the
offending token named.

### Progress derivation (the "actuals")

`rp` computes progress on demand; nothing is stored:

1. **Total per sub-spec** — walk the night directories under the
   target's slug (the layout `directory_pattern` defines, e.g.
   `<data_directory>/<slug>/<night>/Light/`), parse each filename via
   the template, bucket by `(filter, binning, exposure_duration)` and
   the `{readout_mode}` / `{gain}` / `{offset}` values the pattern
   carries. Cheap: `readdir` + regex, no file
   opens. Filenames that don't match the compiled template are skipped
   (`debug!`-logged with the path) — they count toward neither total nor
   any sub-spec and never fail the scan. An absent or empty slug
   directory yields `total = 0` for every sub-spec, so each goal reports
   `0/desired_count` — an uncaptured filter is 0 %, not an error. A
   frame `rp` has downloaded and is still writing is counted by the
   name it will be written under (rp.md § Progress derivation).
2. **Good vs rejected** — for each frame, read its sidecar's `grading`
   section (the metrics a grader stored through `record_grading`, rp.md
   § Recording a grade), apply the **effective** thresholds
   (`target.grading` field-wise over the config default, and for
   `min_transparency`, `max_background_rise`, `max_hfr_ratio` and
   `min_star_count_ratio` over `rp`'s own), and classify. A frame is
   rejected only on evidence: with no
   sidecar, no grading section, or no value for the metric a threshold
   judges, it counts as good, so progress advances on a rig with no
   grader. Those four always have a value, so the sidecar of every
   counted frame is read. The verdict is dynamic: changing a threshold
   re-partitions good/rejected with nothing renamed or moved, and no
   verdict is stored on disk.
3. **Progress** — per goal, compare a fixed goal's good count to its
   `desired_count`, and a time goal's good integration, its good frames'
   summed exposure, to its `integration`. A fixed goal takes every bucket
   with its triple, a time goal every one with its filter and binning
   that no fixed goal of the target takes, whose camera
   settings match the ones it names (a setting it leaves unset matches
   any value, `NA` and an absent token included; one it names matches
   only an equal value). No bucket matches two goals: `validate_goals`
   rejects a goal set with two overlapping goals, so no two goals can
   claim the same frames. The planner judges
   a goal met on `good`, not `total`, so rejected frames keep a target
   in the rotation instead of retiring it.

A mosaic's panels are scanned under their own slugs, each panel's
frames counting toward that panel's progress against the mosaic's
goals; the mosaic's progress sums its panels' (rp.md § Mosaics). One
walk of the data directory scans every slug a read needs. The planner
also reads each frame's night (`{night_date}`, from either template)
to tell tonight's frames from earlier nights' (rp.md § Mosaic Blocks);
a frame whose names carry no night date counts as an earlier night's.

Step 1 takes each frame's target and sub-spec from its file and
directory names, not from its sidecar, which is the frame's record.
That is deliberate ([rp.md § Ground rules](../services/rp.md#ground-rules)):
a frame renamed by hand, or named under a pattern since edited, is the
operator's own act, so a frame whose name the current patterns no longer
parse is not counted.

**Night-date rollover.** `{night_date}` is the date the *observing night*
began — it rolls at local noon, so a frame captured at 01:30 belongs to
the night that started the previous evening. `rp` computes
`night_date = (local_civil_datetime − 12h).date()`, where
`local_civil_datetime` is the capture UTC instant converted through the
site's IANA timezone (DST-aware) — the same `rp_ephemeris::Site` the
planner already holds resolves that timezone from lat/long via `tzf-rs`.
The crate is not involved.

**Rejected-frame representation.** None on disk. Frames are never moved
or renamed for rejection (the verdict is reversible). `rp` has no
PixInsight hand-off: materializing the *current* good set (a generated
list, or a copy/symlink folder) is not implemented, and PixInsight's own
SubframeSelector can cull instead.

### `record_exposure` and progress tools

Because actuals are filesystem-derived, `record_exposure(target, filter)`
(rp.md § Planner Tools) does not increment a stored counter — capture
already wrote the frame. It serves as the orchestrator's per-frame
progress readback; the filter-batching tie-break reads the filter in
the imaging train's wheel, not a recorded one. `get_session_progress` and
`get_target_status.progress` are computed from the store (goals) + the
derivation above (actuals).

**Progress is keyed by the full sub-spec.** Progress keyed by filter
alone (`{"Luminance": {completed, goal}}`) would collapse two goals
that share a filter (e.g. Ha@2m and Ha@5m). Because an
`AcquisitionGoal` is keyed by the full sub-spec — the
`(filter, binning, exposure_duration)` triple and the camera settings it
names — the progress shape on every progress surface is, per target, a
list of `{filter, binning, exposure_duration, desired_count, good, total}`,
or `{filter, binning, integration, fallback_sub, good, total,
good_integration, total_integration}` for a time goal, which is keyed
without the exposure, each
carrying the goal's `readout_mode` / `gain` / `offset` where it names
them (the JSON key is `exposure_duration` on the wire; rp.md § Progress
derivation).

### Constraint evaluation

The planner gates selection on two fields of `target.scheduling`. A
target is eligible while its `alt_az` altitude (from `rp-ephemeris`) is
at least `min_altitude_degrees` — the target's own, falling back to
`target_store.default_scheduling`'s and then to the planner-wide
`planner.min_altitude_degrees` — both at the call's time and at the end
of its next frame
([rp.md § Decision Logic](../services/rp.md#decision-logic-inside-get_next_target)). `meridian_window_hours` is stored and
validated, but no selection enforces it; enforcing it needs no schema
change. The other is `avoid_moon`. The Moon is judged per filter, by
rules in `rp`'s own config
([rp.md § Moon Avoidance](../services/rp.md#moon-avoidance)), so a
target stores no Moon limit: `avoid_moon: Some(false)` opts it out of
those rules, falling back to `default_scheduling`'s and then to `true`
([rp.md § A target that opts out](../services/rp.md#a-target-that-opts-out)).
A row written without it reads as unset, with no schema-version step.

## Configuration

The `rp` config this integration reads (durations are humantime
strings per the
[workspace Duration convention](../workspace.md#duration-units); angles
are bare decimal degrees):

```jsonc
{
  "session": {
    "data_directory": "/data/lights",
    "directory_pattern": "{target}/{night_date}/{frame_type}",
    "file_naming_pattern": "{target}_{filter}_{binning}_{frame_number}_{exposure_duration}_fpos_{filter_position}_{sensor_temp}"
  },
  "target_store": {
    "db_path": "/data/lights/targets.redb",      // default: <data_directory>/targets.redb
    "default_goals": [                           // applied by add_target when a target supplies no goals[]
      { "filter": "L", "binning": "1x1", "integration": "2h", "fallback_sub": "2m" }
    ],
    "default_scheduling": {
      "min_altitude_degrees": 20.0
      // meridian_window_hours omitted ⇒ no meridian window
    },
    "default_grading": {                         // optional
      "min_star_count": 20,
      "max_eccentricity": 0.6
      // max_hfr_pixels and min_snr omitted ⇒ neither metric is judged;
      // the four ratios omitted ⇒ each judged by rp's own default
    }
  }
}
```

`target_store.default_*` are the global defaults a `Target`'s `None`
override fields fall back to: `default_goals` (the `add_target`
no-goals fallback), `default_scheduling`, and `default_grading`. All
three are optional. With no threshold set in `default_grading` or on the
target, a frame is judged by the defaults of the four ratios alone, and
one nobody graded counts as good — see rp.md § Progress derivation for
why an ungraded frame counts as good rather than as not-good.

## MVP scope

**This crate:** the `Target` + `AcquisitionGoal` model, the
`TargetSlug` newtype with its panel slugs, the `Mosaic` block and its
panel geometry (`Mosaic::panels`), the `TargetStore` trait,
`RedbTargetStore` (two-table layout, transaction-per-op, ACID), the
`schema_version` migration scaffold, and override storage for
scheduling + grading.

**rp-side:** target CRUD MCP tools (resolve via
`rp-catalog` → derive slug → `upsert`), the round-trippable naming
template with config-load validation, progress derivation (total from
filenames, good/rejected from sidecar metrics + effective thresholds),
`get_session_progress` / `get_target_status.progress`, least-progress
ordering (rp.md's planner bullet 3, which needs only progress
derivation), and altitude gating: `get_next_target` reads a
store-backed target's `scheduling.min_altitude_degrees`, falling back
to `target_store.default_scheduling.min_altitude_degrees`
([rp.md § Target Store](../services/rp.md#target-store)); mosaics
([rp.md § Mosaics](../services/rp.md#mosaics)): the `mosaic` block on
`add_target`/`update_target` with its refusals, the journalled move of a
target's frames into its anchor panel's slug and back, panel slugs on
`capture`, `record_exposure` and the progress tools, per-panel progress
and the planner's mosaic blocks
([rp.md § Mosaic Blocks](../services/rp.md#mosaic-blocks)).

**Not implemented:** meridian-window gating (the field is stored, so
gating on it needs no schema change); seasonal/date scheduling
windows; seeding the
catalog into the DB for indexed type/magnitude/cone-search browse;
naming grammars beyond the validated `{token}` brace form; the
PixInsight good-set hand-off; multi-site /
multi-`rp` plans; and durable event history (events live in the
in-RAM ring buffer).

## Behavioral contracts

Happy path:

- **Add catalog target** — `rp` resolves the name via
  `rp_catalog::Catalog::resolve`, denormalizes
  `name/object_type/ra/dec/magnitude/size` onto a `Target`, derives a
  slug, sets `catalog_ref`, and `upsert`s. `get_target(slug)` returns it
  with the goals it was written with.
- **Add non-catalog target** — caller supplies raw `ra_hours/dec_degrees`
  (comet, custom framing, mosaic panel); `catalog_ref`/`object_type`/…
  are `None`. Accepted identically.
- **Set goals** — `set_goals(slug, goals)` replaces the goal set
  atomically.
- **Rename** — `upsert` with the same slug and a new `display_name`
  updates in place; the slug and on-disk frames are untouched.
- **Mosaic** — a target with a `mosaic` block round-trips it; a row
  stored without one reads as a single frame, and a block stored
  without `numbers` or `anchor` reads with its cells numbered in order
  and no anchor panel. `Mosaic::panels` places the panels around the
  target's centre at the train's field and angle, the anchor panel at
  the centre when there is one, numbering the cells by `numbers`, or
  panel 1 the top-left as drawn north up and east left, along each row
  and then down; `TargetSlug::panel(n)` names each one.
- **List / delete** — `list_targets` returns all rows for the planner to
  filter/order; `delete_target` returns `false` for an absent slug.
  Deleting a target removes only its plan row; slug-keyed frames already
  on disk are intentionally left untouched, so re-adding the same slug
  later silently re-adopts them. `rp` does not check for frames before a
  delete; `active = false` retires a target without orphaning them.
- **Reopen after upgrade** — opening a `schema_version < current`
  database migrates it forward within one transaction.

Errors:

- **Invalid slug** — `TargetSlug::new` rejects empty, whitespace, or
  out-of-charset input, naming the slug `from_display_name` derives
  from it; `from_display_name` refuses a name that leaves nothing to
  derive a slug from (both caller-side, before `upsert`).
- **Newer on-disk schema** — `UnsupportedSchemaVersion` rather than
  lossy load.
- **Mosaic out of range** — `upsert_target` refuses a block with no
  train, a grid of more than 8 panels a side or of a single panel, an
  overlap above 50 %, `numbers` that are not a different number from 1
  for each cell, or an `anchor` that is not one of them, as
  `InvalidMosaic`, naming the field.
- **Encode/storage faults** — surfaced as the corresponding
  `TargetStoreError` variant; no `.unwrap`/`.expect` in production code
  (workspace lint).
- **(rp-side) bad naming pattern** — rejected at config load with the
  offending token/ambiguity named.
- **(rp-side) missing sidecar for a frame** — that frame counts toward
  `total` and, with no evidence against it, as good
  (§ Progress derivation).

Concurrency: `rp` is the sole owner. The database is opened once;
writes are serialized by `redb`'s single-writer transaction model.
External consumers (UI, orchestrator) read/write targets through `rp`'s
API, never the file directly. `redb` takes an exclusive OS file lock on
open, so a stray second opener fails fast with an `Open` error rather
than corrupting the file; a crash mid-migration leaves either the
pre-migration committed state or the fully-migrated state, never a
partial one (the migration runs in a single write transaction).

## Module Layout

```
crates/rp-targets/src/
├── lib.rs        # crate root: TargetStore trait + re-exports (incl.
│                 #   rp_vocabulary::{Binning, IcrsCoord})
├── model.rs      # Target, AcquisitionGoal and its GoalQuota, SchedulingConstraints,
│                 #   GradingThresholds, TargetSlug (Binning/IcrsCoord
│                 #   come from rp-vocabulary)
├── mosaic.rs     # Mosaic, its validation and Mosaic::panels: the
│                 #   panels' centres and frames on the sky
├── error.rs      # TargetStoreError (thiserror)
├── redb_store.rs # RedbTargetStore: tables, transaction-per-op, spawn_blocking
└── migrate.rs    # schema_version constant + ordered migration steps
```

Crate-root attributes match the sibling crates:
`#![cfg_attr(coverage_nightly, feature(coverage_attribute))]` and
`#![deny(unsafe_code)]`.

## Testing

- **Unit (in-crate):** `Target`/`AcquisitionGoal` serde round-trip in
  both goal forms, a fixed goal's JSON key for key, and the mixed,
  partial and empty forms refused naming the field; the overlap rules
  within and between the forms;
  `TargetSlug` derivation, normalization and rejection, with property
  tests of the derivation; panel slugs built, split back and their shape
  recognised; the `Mosaic` block's ranges, its `numbers` and `anchor`
  among them, its round trip through the
  store and a row written without one; the panels a new block keeps at
  their places and the angles that run the cells from another corner; the
  anchor panel at the target's centre, and neither it nor the panels kept
  round it moved as the grid grows on any side; `Mosaic::panels`' centres at 0°
  and at rig2's 351.5°, the overlap's step, the numbering of a 1 × 2, a
  2 × 1 and a 3 × 3 grid, a half-turn numbering alike, each frame the
  train's field, and the turn of a frame far from the equator that
  narrows the least overlap; `upsert` overwrites rather than
  duplicates; `delete` of present vs absent; `set_goals` replaces;
  reopening preserves data; the schema-version check passes the current
  and an older version and refuses a newer one, and `open` refuses a
  database a newer build wrote. Tests use `.unwrap()` per
  [testing.md](../skills/testing.md), which the workspace `clippy.toml`
  allows in test scope.
- **No test double:** the crate's tests and `rp`'s use
  `RedbTargetStore` over a temporary directory.
- **BDD (rp-side):** target CRUD via MCP; progress derivation
  over a fixture `data_directory` (total from filenames, good/rejected
  from fixture sidecars + thresholds); naming-pattern validation
  rejections; altitude-gated selection; mosaics written, read back with
  their panels and refused (`target_mosaics.feature`), grown round the
  panels that have frames, a target's own frames moved into its anchor
  panel and back, and a move cut short settled as `rp` starts
  (`target_mosaic_growth.feature`), captured under a
  panel's slug (`capture_mosaic_panels.feature`) and given their blocks
  by the planner (`planner_mosaic_blocks.feature`). Feature files are the contract
  per [development-workflow.md](../skills/development-workflow.md).

## Dependencies

| Crate | Purpose |
|---|---|
| `redb` | embedded ACID key-value store (the file format) |
| `rp-vocabulary` | shared plan value types `Binning` / `IcrsCoord`, and `fold_to_ascii`, the fold a slug is derived from; `schema` feature off, so the store stays schemars-free |
| `serde` / `serde_json` | value encoding inside `redb` |
| `humantime-serde` | the goals' `Duration`s, config/value encoding |
| `derive_more` | `Display` derive for `TargetSlug` |
| `thiserror` | `TargetStoreError` derive |
| `async-trait` | the `TargetStore` async seam |

`redb` is MIT-OR-Apache-2.0 and pure Rust with no `build.rs` C
compile, so it adds no system library or C toolchain and builds on all
four target platforms, the Raspberry Pi 5 included. It is a workspace
dependency, shared with the stores of `calibrator-flats` and
`focus-model`, which follow this crate's conventions.
The crate does **not** depend on `rp-catalog` or `rp-ephemeris`: catalog
resolution and ephemeris evaluation happen in `rp`, which passes already
-resolved coordinates into `upsert_target`, keeping the store pure.

## Decision Rationale (alternatives considered)

- **redb over SQLite / a structured file / native_db.** SQLite is C
  (against the pure-Rust lean; its SQL strengths go unused since the hard
  selection queries — altitude, moon, progress — run app-side anyway). A
  plain JSON/TOML file needs no dependency and is defensible at this
  scale, but gives no transactional partial update and no growth room.
  `native_db` would hand us indexes + migrations but its API is
  explicitly unstable and it pins the on-disk encoding. `redb` is the
  pure-Rust, permissive, ACID middle: a real database with a stable
  *within-generation* file format (a major redb upgrade may need a
  one-time `Database::upgrade()`) and a minimal dependency footprint that
  fits the Pi and the workspace's conservative dependency posture.
- **Slug identity, not UUID.** A human, immutable slug *is* the filename
  token, so frame→target matching is trivial; it matches `rp-catalog`'s
  name-keying; UUIDs stay on transient operational artifacts.
- **Actuals derived from files, not stored.** The filesystem is the
  source of truth (cull in PixInsight and counts update); the grading
  verdict is computed from per-frame sidecar metrics + dynamic
  thresholds, so it is reversible and never baked into disk layout.
- **Pure plan repository, not a progress/selection engine.** Keeps the
  crate clock-free and filesystem-free, consistent with the
  `rp-ephemeris` / `rp-catalog` / `rp-fits` split.
- **Targets denormalize catalog coordinates.** Self-contained rows that
  also represent non-catalog targets (comets, custom framings, mosaic
  panels); the catalog stays embedded and read-only.
