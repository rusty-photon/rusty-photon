//! The framing view, `GET /targets/{slug}/frame` (`docs/services/ui-htmx.md`
//! § The framing view): a page of its own on which the operator drags the
//! target's frame, or its mosaic's panels, over the survey image and
//! applies the new centre.
//!
//! The page answers from rp's reads alone — the target's name and the
//! train in its bar, **Cancel**, an **Apply** not yet pressable — with a
//! placeholder that loads the view, `GET /targets/{slug}/frame/view`, once
//! it has rendered: the view takes a survey frame, and a target's first, a
//! survey cutout the instance has not cached, takes up to two minutes.
//! The view draws from the sky's facts ([`sky::sky_facts`]): the target,
//! the imaging train's frame (a mosaic's own train's) at the angle the train
//! frames it at, and the survey image pointed at the saved centre, or the
//! plain field. Its form carries what the drawing is in — the saved centre,
//! the image's projection round it, the frame and the saved mosaic's grid —
//! beside the move and the framing asked for (the grid with its panels'
//! numbers and its anchor panel, blank for a single frame, and
//! **Overlap**), so the readout and Apply place a drag on the sky without
//! another survey frame. The frame, or the mosaic's grid, carries a **+**
//! on each side and a **−** where rp lets a column or row go, which alone
//! make and unmake a mosaic, and whose presses the form carries in
//! `handles`:
//!
//! - `GET /targets/{slug}/frame/readout` folds the drag (`dx`, `dy`, in the
//!   image's pixels) into the move (`east`, `north`, arcminutes on the
//!   saved centre's tangent plane) through the image's projection, then
//!   each press, which adds or takes away a column or row — round the
//!   anchor panel at the target's centre, which a **+** makes of a single
//!   frame, or, for a grid without one, with the centre moved half a step —
//!   so the panels kept keep their place and their numbers, and answers
//!   the drawing for the framing asked for — the frame, or the mosaic's
//!   panels, numbered, at the new centre, with the handles, through the
//!   framing's `viewBox`, or the zoom of it the form carries in `zoom` —
//!   with the move, the share of the saved field the target's frames keep,
//!   or where **Apply** moves them, and a mosaic's caption; after a press,
//!   the bar's grid out of band, and the zoom when the press makes a mosaic
//!   of a single frame or a single frame of a mosaic; and once per page,
//!   when the drawing first reaches past the survey image, the slot that
//!   asks for the wider survey image. A change of **Overlap** asks for the
//!   readout as the end of a drag does, and so do a press and a zoom;
//! - `GET /targets/{slug}/frame/wider` takes the wider survey image: a frame
//!   of the same instance at the saved centre at four times the survey
//!   image's field, rendered at the survey image's stretch and placed under
//!   it by a scale alone, in the survey image's pixels;
//! - `POST /targets/{slug}/frame` (**Apply**) sends `update_target` the
//!   centre the move reaches, any drag or press not yet folded in included,
//!   and, as the framing is a mosaic or a single frame, the `mosaic` block,
//!   always with its panels' `numbers`, or `null`; a refusal whose way round
//!   is a new target offers **Save as a new target**;
//! - `POST /targets/{slug}/frame/new` (**Save as a new target**) adds the
//!   framing as a new target beside the original, with its goals and
//!   settings, and pauses an active original.
//!
//! `framing.js` moves the drawing under the pointer and writes `dx` and
//! `dy`, zooms the drawing's `viewBox` and writes `zoom`, and adds a
//! handle's press to `handles`; every sky computation is here and in
//! [`crate::sky`], a mosaic's panels and their spacing `rp-targets`'
//! `Mosaic::panels`, the geometry rp images them by.

use std::collections::HashSet;

use axum::extract::{Form, Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use maud::{html, Html, DOCTYPE};
use rp_targets::{Mosaic, PanelLayout, TargetSlug, MAX_PANELS_PER_SIDE};
use serde_json::{json, Map, Value};
use tracing::debug;

use super::goals::{integration_span, planned_integration, Goal};
use base64::Engine as _;
use rusty_photon_preview::Levels;

use super::exposures;
use super::sky::{self, Background, FrameAngle, SkyFacts, SurveyImage, TrainFrame};
use super::{grid_text, parse_row};
use crate::pages::Navigation;
use crate::sky::{
    deproject, frame_corners, grid_angle, hours, mosaic_extent, mosaic_panels, project,
    shared_fraction, Bounds, Field, ImageProjection, Pixel, Side, SkyPoint, Spacing, Tangent,
    ViewBox, WIDER,
};
use crate::survey_camera::{FrameField, Survey, SurveyError, SurveyFrame};
use crate::targets_client::TargetsError;
use crate::AppState;

/// The widest PNG the framing view renders the survey image at: the
/// image's own size for an instance up to this wide, since the view fills
/// the screen with it.
const FRAMING_PX: u32 = 2400;

/// The overlaps **Overlap** offers, in percent of a frame.
const OVERLAPS: [u8; 5] = [10, 15, 20, 25, 30];

/// The overlap **Overlap** opens on for a target that is a single frame, in
/// percent of a frame.
const FIRST_OVERLAP: u8 = 15;

/// A mosaic's panel number is a third of its panel's height, and at most
/// this many times shorter than the height the drawing shows, so a zoomed
/// panel's number does not cover what is framed in it.
const PANEL_NUMBER_SHARE: f64 = 12.0;

/// A handle takes a press across this many times less than the height the
/// drawing shows, so it stays a fingertip wide at any zoom: 54 CSS pixels
/// of an iPad's landscape drawing 650 pixels high.
const HANDLE_SHARE: f64 = 12.0;

/// A handle's disc, as a share of the circle that takes its press.
const HANDLE_DISC: f64 = 0.6;

/// The margin round a framing that holds its handles, as a share of the
/// height of the view they are drawn in: a handle reaches 2.25
/// twenty-fourths of that height beyond its side (its press a
/// [`HANDLE_SHARE`]th of the height across, its centre a radius and a
/// quarter beyond the side's middle), within a tenth.
const HANDLES_MARGIN: f64 = 0.1;

/// The widest field `sky-survey-camera` takes along the sensor's width, in
/// degrees (sky-survey-camera.md § Custom HTTP Endpoints).
const MAX_FIELD_DEG: f64 = 180.0;

/// How far, in the survey image's pixels, the wider survey image's extent
/// may lie from [`WIDER`] times the survey image's on either axis.
const WIDER_EXTENT_TOLERANCE_PX: f64 = 1.0;

/// How near, in pixels, two views are the same view: the hundredth of a
/// pixel a `viewBox` is written to, so a zoom the form carries back, rounded
/// to it, is the view it was written from.
const SAME_VIEW_PX: f64 = 0.01;

/// What the wider survey image's answer asks htmx to do once it is swapped
/// in: the readout again, whose answer draws the readout's lines for it.
/// After the swap, not as the answer arrives (`HX-Trigger`), when the
/// readout would be sent the slot's `wider` still at `asked`.
pub(super) const READOUT_AGAIN: &str = r##"{"readout":{"target":"#framing-stage"}}"##;

/// What the framing view draws, as its form carries it: the saved centre,
/// the image's projection round it, the frame the camera takes, and how
/// the target is framed as rp stores it.
#[derive(Debug, Clone, PartialEq)]
struct View {
    /// The saved centre's right ascension as rp stores it, in hours.
    ra_hours: f64,
    /// The saved centre's declination, in degrees.
    dec_degrees: f64,
    /// The image the frame is drawn on, its tangent point the saved
    /// centre.
    projection: ImageProjection,
    /// The frame; `None` while the imaging train's field is unknown or the
    /// rig has no imaging train, when the centre is drawn as a cross.
    frame: Option<FrameShape>,
    /// The target as rp stores it: a single frame, or a mosaic, whose
    /// panels are drawn dashed under the ones to move.
    saved_layout: Layout,
}

/// The frame the imaging train's camera takes.
#[derive(Debug, Clone, PartialEq)]
struct FrameShape {
    train: String,
    field: Field,
    /// The angle the frame is at, degrees east of north; `None` when the
    /// angle the camera sits at is not configured, the frame then drawn
    /// north-up and dashed.
    angle: Option<f64>,
}

impl FrameShape {
    fn angle_deg(&self) -> f64 {
        self.angle.unwrap_or(0.0)
    }
}

/// A mosaic's grid: columns × rows along the frame's width and height, how
/// much of a frame neighbouring panels share, and which panel each cell is.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Grid {
    columns: u8,
    rows: u8,
    overlap_percent: u8,
    /// Each cell's panel number, along each row and then down the rows.
    /// Always held, never left to rp to count: a number names its panel's
    /// slug, and so its frames, and rp counts a block without numbers from
    /// the grid's top left, whichever panel is there.
    numbers: Vec<u16>,
    /// The number of the anchor panel, at the target's centre, round which
    /// the grid is laid out; `None` for a grid laid out round its own
    /// centre.
    anchor: Option<u16>,
}

impl Grid {
    /// A single frame as the anchor panel, numbered `number`, of the grid a
    /// **+** grows it into at `overlap_percent`.
    fn round_the_frame(number: u16, overlap_percent: u8) -> Self {
        Self {
            columns: 1,
            rows: 1,
            overlap_percent,
            numbers: vec![number],
            anchor: Some(number),
        }
    }

    fn of(mosaic: &Mosaic) -> Self {
        Self {
            columns: mosaic.columns,
            rows: mosaic.rows,
            overlap_percent: mosaic.overlap_percent,
            numbers: mosaic.numbers(),
            anchor: mosaic.anchor,
        }
    }

    /// The `mosaic` block of this grid of `train`'s frames, its panels'
    /// numbers always in it.
    fn block(&self, train: &str) -> Mosaic {
        Mosaic {
            train_id: train.to_string(),
            columns: self.columns,
            rows: self.rows,
            overlap_percent: self.overlap_percent,
            numbers: Some(self.numbers.clone()),
            anchor: self.anchor,
        }
    }

    fn panel_count(&self) -> u16 {
        u16::from(self.columns).saturating_mul(u16::from(self.rows))
    }

    /// Whether `other` has the same panels in the same cells.
    fn same_places(&self, other: &Self) -> bool {
        (self.columns, self.rows, &self.numbers) == (other.columns, other.rows, &other.numbers)
    }

    /// The panels along the axis `side` ends: the columns for the left or
    /// the right, the rows for the top or the bottom.
    const fn along(&self, side: Side) -> u8 {
        if side.ends_width() {
            self.columns
        } else {
            self.rows
        }
    }

    /// The panels' numbers, row by row.
    fn numbered_rows(&self) -> Vec<Vec<u16>> {
        self.numbers
            .chunks(usize::from(self.columns.max(1)))
            .map(<[u16]>::to_vec)
            .collect()
    }

    /// This grid with the panels of `numbered`, row by row, and `count` of
    /// them along the axis `side` ends.
    fn with_rows(&self, numbered: &[Vec<u16>], side: Side, count: u8) -> Self {
        let (columns, rows) = if side.ends_width() {
            (count, self.rows)
        } else {
            (self.columns, count)
        };
        Self {
            columns,
            rows,
            overlap_percent: self.overlap_percent,
            numbers: numbered.concat(),
            anchor: self.anchor,
        }
    }

    /// The grid with a column (left or right) or a row (top or bottom) more
    /// on `side`, its panels numbered above every number the grid holds,
    /// the others keeping theirs; `None` at rp's 8 along that axis, or past
    /// the largest number.
    fn grown(&self, side: Side) -> Option<Self> {
        let count = self.along(side);
        if count >= MAX_PANELS_PER_SIDE {
            return None;
        }
        let mut last = self.numbers.iter().max().copied()?;
        let mut fresh = || {
            last = last.checked_add(1)?;
            Some(last)
        };
        let mut numbered = self.numbered_rows();
        match side {
            Side::Left => {
                for row in &mut numbered {
                    row.insert(0, fresh()?);
                }
            }
            Side::Right => {
                for row in &mut numbered {
                    row.push(fresh()?);
                }
            }
            Side::Top | Side::Bottom => {
                let row = (0..self.columns)
                    .map(|_| fresh())
                    .collect::<Option<Vec<_>>>()?;
                if side == Side::Top {
                    numbered.insert(0, row);
                } else {
                    numbered.push(row);
                }
            }
        }
        Some(self.with_rows(&numbered, side, count.saturating_add(1)))
    }

    /// The grid without `side`'s column or row, the panels kept keeping
    /// their numbers; `None` with one along that axis, and for the column or
    /// row that holds the anchor panel, which stays at the target's centre.
    /// A 1 × 1 grid it leaves is a single frame.
    fn shrunk(&self, side: Side) -> Option<Self> {
        let count = self.along(side);
        if count <= 1 {
            return None;
        }
        let mut numbered = self.numbered_rows();
        match side {
            Side::Left => numbered.iter_mut().for_each(|row| {
                row.drain(..1);
            }),
            Side::Right => numbered.iter_mut().for_each(|row| {
                row.pop();
            }),
            Side::Top => {
                numbered.drain(..1);
            }
            Side::Bottom => {
                numbered.pop();
            }
        }
        let left = self.with_rows(&numbered, side, count.saturating_sub(1));
        left.anchor
            .is_none_or(|anchor| left.numbers.contains(&anchor))
            .then_some(left)
    }
}

/// The Light frames under the target's slug, or under each of its panels',
/// as rp counts them for its refusals: every one, whether or not a goal
/// counts it (rp.md § Mosaics, Writing the block).
#[derive(Debug, Clone, PartialEq, Eq)]
enum LightFrames {
    /// A single frame's.
    Single(u64),
    /// A mosaic's, by panel number, and the number of its anchor panel.
    Panels {
        frames: Vec<(u16, u64)>,
        anchor: Option<u16>,
    },
    /// They cannot be read, and why.
    Unread(String),
}

impl LightFrames {
    /// What `get_target`'s answer says of them.
    fn of(target: &Value, mosaic: Option<&Mosaic>) -> Self {
        let counted = |of: &Value| of.get("light_frames").and_then(Value::as_u64);
        let Some(mosaic) = mosaic else {
            return counted(target).map_or_else(
                || Self::Unread("rp's answer does not count them".to_string()),
                Self::Single,
            );
        };
        let Some(panels) = target.get("panels").and_then(Value::as_array) else {
            return Self::Unread(format!(
                "rp places no panels while the field of train {} is not known",
                mosaic.train_id
            ));
        };
        panels
            .iter()
            .map(|panel| {
                let number = panel.get("number").and_then(Value::as_u64)?;
                Some((u16::try_from(number).ok()?, counted(panel)?))
            })
            .collect::<Option<_>>()
            .map_or_else(
                || Self::Unread("rp's answer does not count each panel's".to_string()),
                |frames| Self::Panels {
                    frames,
                    anchor: mosaic.anchor,
                },
            )
    }
}

/// The panels a **−** leaves alone for their frames (§ The handles), as rp
/// refuses to let go of them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Held {
    /// The numbers of the panels that have Light frames.
    framed: Vec<u16>,
    /// The anchor panel of the mosaic rp holds: the one framed panel rp
    /// makes a single frame of, moving its frames back under the target.
    anchor: Option<u16>,
}

impl Held {
    /// The panels `light` says have frames, of a target saved as `saved`.
    /// While they cannot be read, every panel the target is saved with
    /// counts as having frames, so a **−** takes away only panels the page
    /// has added.
    fn of(light: &LightFrames, saved: &Layout) -> Self {
        match (light, saved) {
            (LightFrames::Panels { frames, anchor }, _) => Self {
                framed: frames
                    .iter()
                    .filter(|(_, frames)| *frames > 0)
                    .map(|(number, _)| *number)
                    .collect(),
                anchor: *anchor,
            },
            (LightFrames::Unread(_), Layout::Mosaic(grid)) => Self {
                framed: grid.numbers.clone(),
                anchor: grid.anchor,
            },
            (LightFrames::Single(_), _) | (LightFrames::Unread(_), Layout::Single) => {
                Self::default()
            }
        }
    }

    /// `grid` without `side`'s column or row, as rp takes it: `None` where
    /// [`Grid::shrunk`] has none, where the column or row holds a panel that
    /// has frames, and where it would leave one panel that has frames and is
    /// not the anchor panel.
    fn shrunk(&self, grid: &Grid, side: Side) -> Option<Grid> {
        let left = grid.shrunk(side)?;
        let framed = |number: &u16| self.framed.contains(number);
        let drops_frames = grid
            .numbers
            .iter()
            .any(|number| framed(number) && !left.numbers.contains(number));
        let strands_frames = matches!(
            left.numbers.as_slice(),
            [last] if framed(last) && self.anchor != Some(*last)
        );
        (!drops_frames && !strands_frames).then_some(left)
    }
}

/// A press of one of the handles on the frame's or the mosaic's sides
/// (`docs/services/ui-htmx.md` § The handles): a **+** adds a column (left,
/// right) or a row (top, bottom) on its side, a **−** takes that side's
/// away.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Press {
    Add(Side),
    Remove(Side),
}

impl Press {
    /// Every press, as `framing.js` writes them into `handles`.
    const ALL: [Self; 8] = [
        Self::Add(Side::Left),
        Self::Add(Side::Right),
        Self::Add(Side::Top),
        Self::Add(Side::Bottom),
        Self::Remove(Side::Left),
        Self::Remove(Side::Right),
        Self::Remove(Side::Top),
        Self::Remove(Side::Bottom),
    ];

    /// The press as the form names it: `add-right`, `remove-top`.
    const fn word(self) -> &'static str {
        match self {
            Self::Add(Side::Left) => "add-left",
            Self::Add(Side::Right) => "add-right",
            Self::Add(Side::Top) => "add-top",
            Self::Add(Side::Bottom) => "add-bottom",
            Self::Remove(Side::Left) => "remove-left",
            Self::Remove(Side::Right) => "remove-right",
            Self::Remove(Side::Top) => "remove-top",
            Self::Remove(Side::Bottom) => "remove-bottom",
        }
    }

    /// What the press does, the handle's name.
    const fn label(self) -> &'static str {
        match self {
            Self::Add(Side::Left) => "Add a column on the left",
            Self::Add(Side::Right) => "Add a column on the right",
            Self::Add(Side::Top) => "Add a row at the top",
            Self::Add(Side::Bottom) => "Add a row at the bottom",
            Self::Remove(Side::Left) => "Remove the left column",
            Self::Remove(Side::Right) => "Remove the right column",
            Self::Remove(Side::Top) => "Remove the top row",
            Self::Remove(Side::Bottom) => "Remove the bottom row",
        }
    }

    fn parse(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|press| press.word() == word)
    }
}

/// The presses `layout` offers on `side`: a **+** while the axis `side`
/// ends can grow (any side of a single frame), a **−** while it can shrink
/// and rp would take it, given the panels `held` for their frames.
fn offered(layout: &Layout, side: Side, held: &Held) -> Vec<Press> {
    let (add, remove) = match layout {
        Layout::Single => (true, false),
        Layout::Mosaic(grid) => (
            grid.grown(side).is_some(),
            held.shrunk(grid, side).is_some(),
        ),
    };
    let mut presses = Vec::with_capacity(2);
    if add {
        presses.push(Press::Add(side));
    }
    if remove {
        presses.push(Press::Remove(side));
    }
    presses
}

/// A framing as the readout folds the handles' presses into it.
#[derive(Debug, Clone, PartialEq)]
struct Framing {
    centre: SkyPoint,
    layout: Layout,
}

/// A grid as the form names it: `2x1`.
fn grid_value(columns: u8, rows: u8) -> String {
    format!("{columns}x{rows}")
}

/// How a target is framed: a single frame, or a mosaic.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Layout {
    Single,
    Mosaic(Grid),
}

/// The move from the saved centre: `east` and `north`, on the tangent
/// plane at the saved centre, in arcminutes; and `dx`, `dy`, a drag the
/// readout has not folded into them yet, in the image's pixels (right and
/// down).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Move {
    east: f64,
    north: f64,
    dx: f64,
    dy: f64,
}

impl Move {
    fn has_drag(&self) -> bool {
        self.dx != 0.0 || self.dy != 0.0
    }
}

/// A centre as the view draws it and as **Apply** stores it: on the sky,
/// and in rp's units.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Centre {
    sky: SkyPoint,
    ra_hours: f64,
    dec_degrees: f64,
}

/// Whether two views are the same view, to within [`SAME_VIEW_PX`].
fn same_view(a: ViewBox, b: ViewBox) -> bool {
    (a.x - b.x).abs() < SAME_VIEW_PX
        && (a.y - b.y).abs() < SAME_VIEW_PX
        && (a.width - b.width).abs() < SAME_VIEW_PX
        && (a.height - b.height).abs() < SAME_VIEW_PX
}

/// Where the view stands with its wider survey image: the form's `wider`,
/// in the slot `#framing-wider` (ui-htmx.md § The wider survey image).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wider {
    /// Not asked for yet: the view or the readout that first finds the
    /// drawing reaching past the survey image asks for it.
    Unasked,
    /// Never asked for: over the plain field, or a survey image whose
    /// instance's backend is not hips2fits, or could not be read.
    Never,
    /// Asked for, its request in the slot.
    Asked,
    /// Held in the slot, which defines it as `#framing-wider-image`.
    Held,
    /// It could not be had, and the slot says why.
    Failed,
}

impl Wider {
    const ALL: [Self; 5] = [
        Self::Unasked,
        Self::Never,
        Self::Asked,
        Self::Held,
        Self::Failed,
    ];

    /// The state as the form's `wider` names it.
    const fn word(self) -> &'static str {
        match self {
            Self::Unasked => "",
            Self::Never => "none",
            Self::Asked => "asked",
            Self::Held => "held",
            Self::Failed => "failed",
        }
    }

    fn parse(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|wider| wider.word() == word)
    }

    /// Where the view starts on `background`: over a survey image from an
    /// instance on hips2fits, not asked for yet; over anything else, never.
    fn starting_on(background: &Background) -> Self {
        match background {
            Background::Image(SurveyImage { frame, .. })
                if frame.survey.as_ref().is_some_and(Survey::from_hips2fits) =>
            {
                Self::Unasked
            }
            Background::Image(_) | Background::Plain(..) => Self::Never,
        }
    }
}

impl View {
    fn from_facts(facts: &SkyFacts) -> Self {
        let frame = match &facts.train {
            TrainFrame::Drawn {
                train,
                field,
                angle,
                ..
            } => Some(FrameShape {
                train: train.clone(),
                field: *field,
                angle: match angle {
                    FrameAngle::At(angle) => Some(*angle),
                    FrameAngle::NotConfigured => None,
                },
            }),
            TrainFrame::NoTrain | TrainFrame::FieldUnknown { .. } => None,
        };
        Self {
            ra_hours: facts.row.ra_hours,
            dec_degrees: facts.row.dec_degrees,
            projection: facts
                .background
                .projection(facts.centre, facts.train.field()),
            frame,
            saved_layout: facts
                .row
                .mosaic
                .as_ref()
                .map_or(Layout::Single, |mosaic| Layout::Mosaic(Grid::of(mosaic))),
        }
    }

    const fn saved(&self) -> SkyPoint {
        self.projection.centre
    }

    const fn saved_centre(&self) -> Centre {
        Centre {
            sky: self.projection.centre,
            ra_hours: self.ra_hours,
            dec_degrees: self.dec_degrees,
        }
    }

    /// `layout`'s own part of the image: three frame diagonals round the
    /// saved centre for a single frame, the whole image for a mosaic.
    fn view_box(&self, layout: &Layout) -> ViewBox {
        match layout {
            Layout::Single => self
                .projection
                .single_view(self.frame.as_ref().map(|frame| frame.field)),
            Layout::Mosaic(_) => self.projection.whole_view(),
        }
    }

    /// The widest view: the part of the drawing round the image's centre
    /// [`WIDER`] times its width and height, within which every view and
    /// zoom lies.
    fn widest(&self) -> ViewBox {
        self.projection.widest_view()
    }

    /// The narrowest zoom of `layout`: an eighth of its own part.
    fn narrowest(&self, layout: &Layout) -> f64 {
        self.view_box(layout).min_width()
    }

    /// `asked` made a zoom of `layout`: within the widest view, no narrower
    /// than an eighth of `layout`'s own part.
    fn zoom_of(&self, layout: &Layout, asked: ViewBox) -> ViewBox {
        self.widest().zoomed(asked, self.narrowest(layout))
    }

    /// The extent on the image of the framing `layout` places round
    /// `centre`, of every panel of a mosaic: its panels stand turned to the
    /// north at their own centres, so in a grid that reaches far to one side
    /// of its anchor panel an inner one's corner passes the outer four.
    /// `None` without a frame, or for a corner beyond the image's tangent
    /// plane.
    fn framing_bounds(&self, centre: Centre, layout: &Layout) -> Option<Bounds> {
        let Layout::Mosaic(grid) = layout else {
            return Bounds::of(&self.outer_corners(centre, layout)?);
        };
        let corners = self
            .panels(centre, grid)?
            .panels
            .iter()
            .flat_map(|panel| panel.corners)
            .map(|corner| self.projection.pixel(SkyPoint::from(corner)))
            .collect::<Option<Vec<_>>>()?;
        Bounds::of(&corners)
    }

    /// `layout`'s view, which **Fit** returns to: its own part, or where the
    /// framing round `centre` with its handles reaches past it — the
    /// framing with a margin of [`HANDLES_MARGIN`] of the view's height —
    /// the smallest view at the image's proportions holding both, at most
    /// the widest view.
    fn fit_view(&self, centre: Centre, layout: &Layout) -> ViewBox {
        let own = self.view_box(layout);
        let Some(framed) = self.framing_bounds(centre, layout) else {
            return own;
        };
        let held = own.holding(framed, HANDLES_MARGIN);
        if !(held.width.is_finite() && held.height.is_finite()) {
            return self.widest();
        }
        self.widest().zoomed(held, 0.0)
    }

    /// Whether the drawing `shown`, or the framing `layout` places round
    /// `centre` with its handles (a margin of [`HANDLES_MARGIN`] of the
    /// height shown), reaches past the image, as a framing whose corner
    /// lies beyond the image's tangent plane does.
    fn reaches_past(&self, shown: ViewBox, centre: Centre, layout: &Layout) -> bool {
        let image = self.projection.whole_view();
        if !image.holds(shown.bounds()) {
            return true;
        }
        if self.frame.is_none() {
            return false;
        }
        self.framing_bounds(centre, layout)
            .is_none_or(|framed| !image.holds(framed.grown(HANDLES_MARGIN * shown.height)))
    }

    /// The centre `mv` places the frame at: `east` and `north` taken from
    /// the saved centre's tangent plane to the sky, and a drag on from there
    /// through the image's projection; `None` for a centre the image
    /// cannot hold.
    fn centre(&self, mv: &Move) -> Option<SkyPoint> {
        let at = deproject(
            self.saved(),
            Tangent {
                east_deg: mv.east / 60.0,
                north_deg: mv.north / 60.0,
            },
        );
        if !mv.has_drag() {
            return Some(at);
        }
        let pixel = self.projection.pixel(at)?;
        Some(self.projection.sky(Pixel {
            x: pixel.x + mv.dx,
            y: pixel.y + mv.dy,
        }))
    }

    /// `mv` with its drag folded into `east` and `north`, `dx` and `dy` at
    /// zero, and the centre it places the frame at.
    fn fold(&self, mv: &Move) -> Option<(Move, SkyPoint)> {
        let centre = self.centre(mv)?;
        if !mv.has_drag() {
            return Some((*mv, centre));
        }
        let offset = project(self.saved(), centre)?;
        let folded = Move {
            east: offset.east_deg * 60.0,
            north: offset.north_deg * 60.0,
            dx: 0.0,
            dy: 0.0,
        };
        Some((folded, centre))
    }

    /// The centre `mv` reaches, on the sky and as **Apply** sends it to
    /// rp: right ascension in hours, `[0, 24)`, and declination in
    /// degrees; with no move, the saved centre as rp gave it.
    fn reached(&self, mv: &Move) -> Option<Centre> {
        if *mv == Move::default() {
            return Some(self.saved_centre());
        }
        let sky = self.centre(mv)?;
        Some(Centre {
            sky,
            ra_hours: hours(sky.ra_deg),
            dec_degrees: sky.dec_deg,
        })
    }

    /// The centre **Apply** sends rp for `mv`, in rp's units.
    fn stored_centre(&self, mv: &Move) -> Option<(f64, f64)> {
        self.reached(mv)
            .map(|centre| (centre.ra_hours, centre.dec_degrees))
    }

    /// The panels of `grid` round `centre`, as rp places them; `None`
    /// without a frame.
    fn panels(&self, centre: Centre, grid: &Grid) -> Option<PanelLayout> {
        let frame = self.frame.as_ref()?;
        mosaic_panels(
            &grid.block(&frame.train),
            centre.ra_hours,
            centre.dec_degrees,
            frame.field,
            frame.angle_deg(),
        )
    }

    /// The least share of its saved field a panel keeps, the saved
    /// mosaic's `saved` grid round the saved centre against `asked` round
    /// `centre`, panel by panel; `None` without a frame.
    fn least_panel_share(&self, saved: &Grid, asked: &Grid, centre: Centre) -> Option<f64> {
        let frame = self.frame.as_ref()?;
        let before = self.panels(self.saved_centre(), saved)?;
        let after = self.panels(centre, asked)?;
        before
            .panels
            .iter()
            .zip(&after.panels)
            .map(|(was, now)| {
                shared_fraction(
                    SkyPoint::from(was.centre),
                    SkyPoint::from(now.centre),
                    frame.field,
                    frame.angle_deg(),
                )
            })
            .reduce(f64::min)
    }

    /// The framing `press` leaves of `framing` (§ The handles), its panels
    /// kept at their places. A **+** on a single frame makes it the anchor
    /// panel of a 2 × 1 or 1 × 2 grid at `overlap_percent`, the bar's
    /// **Overlap**. A grid with an anchor panel is laid out round it, so a
    /// press moves no centre. In one without, the block of panels the press
    /// keeps keeps its centre: a **−** moves the centre half a step toward
    /// the side kept, to that block's centre, and a **+** to the point from
    /// which the old centre lies half a step toward the side kept, the half
    /// step taken back. A **−** that leaves one panel makes the framing a
    /// single frame where that panel is. `framing` itself for a press it
    /// cannot take: a **+** at 8 along its axis, a **−** of a single frame
    /// or one rp would refuse for the panels `held` for their frames, any
    /// press without a frame, and a **+** whose new centre the half step
    /// taken back cannot find.
    fn press(&self, framing: Framing, press: Press, overlap_percent: u8, held: &Held) -> Framing {
        let Some(frame) = &self.frame else {
            return framing;
        };
        let spacing = |grid: &Grid| Spacing {
            train: &frame.train,
            field: frame.field,
            overlap_percent: grid.overlap_percent,
            angle_deg: frame.angle_deg(),
        };
        let centre = framing.centre;
        let pressed = match (press, &framing.layout) {
            (Press::Add(side), Layout::Single) => {
                Grid::round_the_frame(self.frame_number(), overlap_percent)
                    .grown(side)
                    .map(|pair| Framing {
                        centre,
                        layout: Layout::Mosaic(pair),
                    })
            }
            (Press::Add(side), Layout::Mosaic(grid)) => grid.grown(side).and_then(|grown| {
                let centre = if grid.anchor.is_some() {
                    centre
                } else {
                    spacing(grid).half_step_back(centre, side.opposite())?
                };
                Some(Framing {
                    centre,
                    layout: Layout::Mosaic(grown),
                })
            }),
            (Press::Remove(_), Layout::Single) => None,
            (Press::Remove(side), Layout::Mosaic(grid)) => {
                held.shrunk(grid, side).and_then(|shrunk| {
                    let centre = if grid.anchor.is_some() {
                        centre
                    } else {
                        spacing(grid).half_step(centre, side.opposite())?
                    };
                    let layout = if shrunk.panel_count() > 1 {
                        Layout::Mosaic(shrunk)
                    } else {
                        Layout::Single
                    };
                    Some(Framing { centre, layout })
                })
            }
        };
        pressed.unwrap_or_else(|| {
            debug!(?press, ?framing.layout, ?held, "a press the framing cannot take");
            framing
        })
    }

    /// The panel number a single frame has as the anchor panel of the grid
    /// a **+** grows it into: the saved mosaic's anchor panel's, since that
    /// is the panel a **−** leaves of it, whose frames lie under its number
    /// until **Apply**; 1 for any other frame.
    fn frame_number(&self) -> u16 {
        match &self.saved_layout {
            Layout::Mosaic(grid) => grid.anchor.unwrap_or(1),
            Layout::Single => 1,
        }
    }

    /// `mv` with its drag and then `presses` folded in, and the framing
    /// they leave of `layout`, given the bar's `overlap_percent` and the
    /// panels `held` for their frames; with no press, `mv` as
    /// [`fold`](Self::fold) folds it. `None` for a centre the image's
    /// tangent plane cannot hold.
    fn settle(
        &self,
        mv: &Move,
        layout: Layout,
        presses: &[Press],
        overlap_percent: u8,
        held: &Held,
    ) -> Option<(Move, Framing)> {
        let (folded, centre) = self.fold(mv)?;
        let start = Framing { centre, layout };
        let framing = presses.iter().fold(start, |framing, press| {
            self.press(framing, *press, overlap_percent, held)
        });
        // The centre is one value from the fold on, moved only by a press
        // that moves it, so a move no press changes is as the drag left it.
        if framing.centre == centre {
            return Some((folded, framing));
        }
        let offset = project(self.saved(), framing.centre)?;
        let moved = Move {
            east: offset.east_deg * 60.0,
            north: offset.north_deg * 60.0,
            dx: 0.0,
            dy: 0.0,
        };
        Some((moved, framing))
    }

    /// The zoom that shows, once a press has made a mosaic of a single frame
    /// or a single frame of a mosaic, the part of the image the drawing
    /// showed: `zoom` made a zoom of `from`, or without one `from`'s view
    /// round `was`, that part made a zoom of `to` as any zoom is; `None` when
    /// it is `to`'s view round `now`.
    fn kept_zoom(
        &self,
        (from, was): (&Layout, Centre),
        (to, now): (&Layout, Centre),
        zoom: Option<ViewBox>,
    ) -> Option<ViewBox> {
        let shown = zoom.map_or_else(
            || self.fit_view(was, from),
            |asked| self.zoom_of(from, asked),
        );
        let kept = self.zoom_of(to, shown);
        (!same_view(kept, self.fit_view(now, to))).then_some(kept)
    }

    /// The corners of the framing `layout` places round `centre`, on the
    /// image, as the grid is drawn: its top-left, top-right, bottom-right
    /// and bottom-left; `None` without a frame, or for a corner beyond the
    /// image's tangent plane.
    fn outer_corners(&self, centre: Centre, layout: &Layout) -> Option<[Pixel; 4]> {
        let frame = self.frame.as_ref()?;
        let corners = match layout {
            Layout::Single => frame_corners(centre.sky, frame.field, grid_angle(frame.angle_deg())),
            Layout::Mosaic(grid) => {
                let panels = self.panels(centre, grid)?.panels;
                let (last_row, last_column) =
                    (grid.rows.saturating_sub(1), grid.columns.saturating_sub(1));
                let corner = |row: u8, column: u8, index: usize| {
                    panels
                        .iter()
                        .find(|panel| panel.row == row && panel.column == column)
                        .and_then(|panel| panel.corners.get(index))
                        .map(|corner| SkyPoint::from(*corner))
                };
                [
                    corner(0, 0, 0)?,
                    corner(0, last_column, 1)?,
                    corner(last_row, last_column, 2)?,
                    corner(last_row, 0, 3)?,
                ]
            }
        };
        let [top_left, top_right, bottom_right, bottom_left] =
            corners.map(|corner| self.projection.pixel(corner));
        Some([top_left?, top_right?, bottom_right?, bottom_left?])
    }
}

// --- the form ---------------------------------------------------------------

/// The last value the form gives `name`, trimmed.
fn value<'a>(pairs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    pairs
        .iter()
        .rev()
        .find(|(n, _)| n == name)
        .map(|(_, v)| v.trim())
}

/// `name` as a finite number; `None` when the form leaves it blank.
fn number(pairs: &[(String, String)], name: &str) -> Result<Option<f64>, String> {
    match value(pairs, name) {
        None | Some("") => Ok(None),
        Some(text) => text
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite())
            .map(Some)
            .ok_or_else(|| format!("{name} is not a number: {text:?}")),
    }
}

fn required(pairs: &[(String, String)], name: &str) -> Result<f64, String> {
    number(pairs, name)?.ok_or_else(|| format!("{name} is missing"))
}

fn positive(pairs: &[(String, String)], name: &str) -> Result<f64, String> {
    let n = required(pairs, name)?;
    if n > 0.0 {
        Ok(n)
    } else {
        Err(format!("{name} is not positive: {n}"))
    }
}

fn pixels(pairs: &[(String, String)], name: &str) -> Result<u32, String> {
    let text = value(pairs, name).ok_or_else(|| format!("{name} is missing"))?;
    text.parse::<u32>()
        .ok()
        .filter(|&n| n > 0)
        .ok_or_else(|| format!("{name} is not a whole number of pixels: {text:?}"))
}

fn percentage(pairs: &[(String, String)], name: &str) -> Result<u8, String> {
    let text = value(pairs, name).ok_or_else(|| format!("{name} is missing"))?;
    text.parse()
        .map_err(|_| format!("{name} is not a whole percentage: {text:?}"))
}

/// The form's fields that carry a grid between them.
struct GridFields {
    /// Its columns and rows: `3x1`.
    grid: &'static str,
    /// Its overlap in percent: `15`.
    overlap: &'static str,
    /// Its cells' panel numbers, along each row and then down the rows:
    /// `3 1 2`.
    numbers: &'static str,
    /// Its anchor panel's number, blank for a grid without one.
    anchor: &'static str,
}

/// The grid the bar holds: the framing asked for, a single frame when
/// `grid` is blank.
const ASKED_GRID: GridFields = GridFields {
    grid: "grid",
    overlap: "overlap",
    numbers: "numbers",
    anchor: "anchor",
};

/// The grid of the mosaic the target is saved as.
const SAVED_GRID: GridFields = GridFields {
    grid: "saved_grid",
    overlap: "saved_overlap",
    numbers: "saved_numbers",
    anchor: "saved_anchor",
};

/// The grid the form gives in `fields`; `None` when it leaves the columns
/// and rows blank. A grid without its numbers, or without saying whether it
/// has an anchor panel, is one the form does not carry whole: counted
/// afresh, its panels' frames could go to other places.
fn grid_field(pairs: &[(String, String)], fields: &GridFields) -> Result<Option<Grid>, String> {
    let given = |name: &str| value(pairs, name).ok_or_else(|| format!("{name} is missing"));
    let Some(text) = value(pairs, fields.grid).filter(|text| !text.is_empty()) else {
        return Ok(None);
    };
    let (columns, rows) = text
        .split_once('x')
        .and_then(|(columns, rows)| Some((columns.parse().ok()?, rows.parse().ok()?)))
        .ok_or_else(|| format!("{} is not columns x rows: {text:?}", fields.grid))?;
    let overlap_percent = percentage(pairs, fields.overlap)?;
    let text = given(fields.numbers)?;
    let numbers = text
        .split_whitespace()
        .map(str::parse)
        .collect::<Result<_, _>>()
        .map_err(|_| format!("{} is not panel numbers: {text:?}", fields.numbers))?;
    let anchor = match given(fields.anchor)? {
        "" => None,
        text => Some(
            text.parse()
                .map_err(|_| format!("{} is not a panel number: {text:?}", fields.anchor))?,
        ),
    };
    Ok(Some(Grid {
        columns,
        rows,
        overlap_percent,
        numbers,
        anchor,
    }))
}

/// `grid` as one rp takes of `frame`'s train: its columns, rows and overlap
/// within rp's ranges, a number for each cell, and its anchor panel among
/// them.
fn checked_grid(grid: Grid, frame: &FrameShape) -> Result<Grid, String> {
    grid.block(&frame.train)
        .validate()
        .map_err(|e| format!("the mosaic's {}: {e}", e.field()))?;
    Ok(grid)
}

/// The view and the move a framing form carries.
fn parse_form(pairs: &[(String, String)]) -> Result<(View, Move), String> {
    let ra_hours = required(pairs, "ra_hours")?;
    if !(0.0..24.0).contains(&ra_hours) {
        return Err(format!("ra_hours is outside [0, 24): {ra_hours}"));
    }
    let dec_degrees = required(pairs, "dec_degrees")?;
    if !(-90.0..=90.0).contains(&dec_degrees) {
        return Err(format!("dec_degrees is outside [-90, 90]: {dec_degrees}"));
    }
    let projection = ImageProjection {
        centre: SkyPoint::from_hours(ra_hours, dec_degrees),
        width_px: pixels(pairs, "width")?,
        height_px: pixels(pairs, "height")?,
        arcsec_per_px_x: positive(pairs, "scale_x")?,
        arcsec_per_px_y: positive(pairs, "scale_y")?,
    };
    let frame = match value(pairs, "train").filter(|train| !train.is_empty()) {
        None => None,
        Some(train) => Some(FrameShape {
            train: train.to_string(),
            field: Field {
                width_deg: positive(pairs, "field_width")?,
                height_deg: positive(pairs, "field_height")?,
            },
            angle: number(pairs, "angle")?,
        }),
    };
    let saved_layout = match (grid_field(pairs, &SAVED_GRID)?, &frame) {
        (None, _) => Layout::Single,
        (Some(grid), Some(frame)) => Layout::Mosaic(checked_grid(grid, frame)?),
        (Some(grid), None) => Layout::Mosaic(grid),
    };
    let mv = Move {
        east: number(pairs, "east")?.unwrap_or(0.0),
        north: number(pairs, "north")?.unwrap_or(0.0),
        dx: number(pairs, "dx")?.unwrap_or(0.0),
        dy: number(pairs, "dy")?.unwrap_or(0.0),
    };
    let view = View {
        ra_hours,
        dec_degrees,
        projection,
        frame,
        saved_layout,
    };
    Ok((view, mv))
}

/// The framing the form asks for: the mosaic of the bar's `grid` and
/// **Overlap**, within the ranges rp takes, or a single frame when `grid`
/// is blank; as the target is saved without a frame, when the bar holds no
/// grid. A form without its `grid` beside a frame is one it does not carry
/// whole: read as a single frame, it would let a mosaic's panels go.
fn parse_layout(pairs: &[(String, String)], view: &View) -> Result<Layout, String> {
    let Some(frame) = &view.frame else {
        return Ok(view.saved_layout.clone());
    };
    if value(pairs, ASKED_GRID.grid).is_none() {
        return Err(format!("{} is missing", ASKED_GRID.grid));
    }
    grid_field(pairs, &ASKED_GRID)?.map_or(Ok(Layout::Single), |grid| {
        Ok(Layout::Mosaic(checked_grid(grid, frame)?))
    })
}

/// The view, the move and the framing a form carries.
fn read_framing(pairs: &[(String, String)]) -> Result<(View, Move, Layout), String> {
    let (view, mv) = parse_form(pairs)?;
    let layout = parse_layout(pairs, &view)?;
    Ok((view, mv, layout))
}

/// The zoom the form carries in `zoom`, the part of the image the drawing
/// shows as a `viewBox` in the image's pixels (`500 300 200 133.33`);
/// `None` when the form leaves it blank, for the framing's own view.
fn parse_zoom(pairs: &[(String, String)]) -> Result<Option<ViewBox>, String> {
    let Some(text) = value(pairs, "zoom").filter(|text| !text.is_empty()) else {
        return Ok(None);
    };
    let numbers: Vec<f64> = text
        .split_whitespace()
        .map(|n| n.parse::<f64>().ok().filter(|n| n.is_finite()))
        .collect::<Option<_>>()
        .ok_or_else(|| format!("zoom is not a view of the image: {text:?}"))?;
    match numbers.as_slice() {
        &[x, y, width, height] if width > 0.0 && height > 0.0 => Ok(Some(ViewBox {
            x,
            y,
            width,
            height,
        })),
        _ => Err(format!("zoom is not a view of the image: {text:?}")),
    }
}

/// Where the view stands with its wider survey image, the form's `wider`:
/// not asked for yet when the form leaves it out.
fn parse_wider(pairs: &[(String, String)]) -> Result<Wider, String> {
    let text = value(pairs, "wider").unwrap_or_default();
    Wider::parse(text)
        .ok_or_else(|| format!("wider is none of blank, none, asked, held and failed: {text:?}"))
}

/// The stretch the survey image's PNG was rendered at, the form's `levels`
/// (`1834 9321`); `None` when the form leaves it blank, as it does for a
/// colour survey image.
fn parse_levels(pairs: &[(String, String)]) -> Result<Option<Levels>, String> {
    let Some(text) = value(pairs, "levels").filter(|text| !text.is_empty()) else {
        return Ok(None);
    };
    let values: Vec<i32> = text
        .split_whitespace()
        .map(|n| n.parse::<i32>().ok())
        .collect::<Option<_>>()
        .ok_or_else(|| format!("levels is not two whole values: {text:?}"))?;
    match values.as_slice() {
        &[low, high] => Ok(Some(Levels { low, high })),
        _ => Err(format!("levels is not two whole values: {text:?}")),
    }
}

/// The handles' presses the form carries in `handles`, in the order they
/// were made (`add-right remove-top`).
fn parse_presses(pairs: &[(String, String)]) -> Result<Vec<Press>, String> {
    value(pairs, "handles")
        .unwrap_or_default()
        .split_whitespace()
        .map(|word| {
            Press::parse(word)
                .ok_or_else(|| format!("handles names no press of a handle: {word:?}"))
        })
        .collect()
}

/// The bar's **Overlap**, at which a **+** grows a single frame;
/// [`FIRST_OVERLAP`] without a frame, when the bar has none and there is no
/// frame to grow.
fn parse_overlap(pairs: &[(String, String)], view: &View) -> Result<u8, String> {
    if view.frame.is_none() {
        return Ok(FIRST_OVERLAP);
    }
    percentage(pairs, ASKED_GRID.overlap)
}

/// The view's fields of the form: what the drawing is in, which the page
/// keeps for its life.
fn view_inputs(view: &View) -> Html {
    let projection = &view.projection;
    html! {
        input type="hidden" name="ra_hours" value=(view.ra_hours);
        input type="hidden" name="dec_degrees" value=(view.dec_degrees);
        input type="hidden" name="width" value=(projection.width_px);
        input type="hidden" name="height" value=(projection.height_px);
        input type="hidden" name="scale_x" value=(projection.arcsec_per_px_x);
        input type="hidden" name="scale_y" value=(projection.arcsec_per_px_y);
        @if let Some(frame) = &view.frame {
            input type="hidden" name="train" value=(frame.train);
            input type="hidden" name="field_width" value=(frame.field.width_deg);
            input type="hidden" name="field_height" value=(frame.field.height_deg);
            @if let Some(angle) = frame.angle {
                input type="hidden" name="angle" value=(angle);
            }
        }
        @if let Layout::Mosaic(grid) = &view.saved_layout {
            (grid_inputs(grid, &SAVED_GRID))
            input type="hidden" name=(SAVED_GRID.overlap) value=(grid.overlap_percent);
        }
    }
}

/// `grid`'s cells in `fields`: its columns and rows, each cell's panel
/// number, and its anchor panel's, blank for a grid without one.
fn grid_inputs(grid: &Grid, fields: &GridFields) -> Html {
    let numbers: Vec<String> = grid.numbers.iter().map(u16::to_string).collect();
    let anchor = grid.anchor.map_or_default(|anchor| anchor.to_string());
    html! {
        input type="hidden" name=(fields.grid) value=(grid_value(grid.columns, grid.rows));
        input type="hidden" name=(fields.numbers) value=(numbers.join(" "));
        input type="hidden" name=(fields.anchor) value=(anchor);
    }
}

/// The move's fields of the form, which the readout answers afresh, and
/// `handles`, the presses not yet folded, which it answers empty.
fn move_inputs(mv: &Move) -> Html {
    html! {
        input type="hidden" name="east" value=(mv.east);
        input type="hidden" name="north" value=(mv.north);
        input type="hidden" name="dx" value=(mv.dx);
        input type="hidden" name="dy" value=(mv.dy);
        input type="hidden" name="handles" value="";
    }
}

/// The bar's grid and **Overlap**, on the target as it is saved: the
/// overlaps offered hold the saved mosaic's own whatever it is, and a
/// single frame's opens on [`FIRST_OVERLAP`]. They show only while the
/// framing is a mosaic, which `app.css` reads from the blank `grid` of a
/// single frame, so a readout's answer leaves **Overlap** and the
/// operator's choice in it alone. A change of it asks for the readout (the
/// stage's `change from:#framing-mosaic-controls`); the handles on the
/// drawing shape the grid.
fn mosaic_controls(view: &View) -> Html {
    let saved = match &view.saved_layout {
        Layout::Mosaic(grid) => Some(grid),
        Layout::Single => None,
    };
    let chosen = saved.map_or(FIRST_OVERLAP, |grid| grid.overlap_percent);
    html! {
        div #framing-mosaic-controls.framing-mosaic-controls {
            div #framing-grid.framing-grid
                title="Columns × rows: the + and − on the frame's sides add and remove them" {
                (grid_shown(&view.saved_layout))
            }
            label {
                "Overlap "
                select name="overlap" {
                    @for overlap in overlap_options(saved) {
                        option value=(overlap) selected[overlap == chosen] { (overlap) " %" }
                    }
                }
            }
        }
    }
}

/// The grid the bar names, "3 × 2", and the fields that carry it: `grid`,
/// `3x2`, with its `numbers` and `anchor`, so one answer changes all three;
/// for a single frame a blank `grid` alone.
fn grid_shown(layout: &Layout) -> Html {
    match layout {
        Layout::Mosaic(grid) => html! {
            (grid_text(grid.columns, grid.rows))
            (grid_inputs(grid, &ASKED_GRID))
        },
        Layout::Single => html! { input type="hidden" name=(ASKED_GRID.grid) value=""; },
    }
}

/// `zoom`, the zoom `framing.js` writes for the readout to draw through:
/// blank for the framing's own view.
fn zoom_field(zoom: Option<ViewBox>) -> Html {
    html! {
        input type="hidden" name="zoom" value=(zoom.map_or_default(|zoom| zoom.to_string()));
    }
}

/// **−**, **+** and **Fit**, which `framing.js` zooms the drawing by, and
/// `zoom`, blank, the framing's own view, as the view opens. It lies outside
/// the drawing the readout answers, so only the readout of a press that
/// makes a mosaic of a single frame or a single frame of a mosaic answers it
/// ([`bar_answer`]).
fn zoom_controls() -> Html {
    html! {
        div.framing-zoom {
            button type="button" data-zoom="out" aria-label="Zoom out" title="Zoom out (−)" { "−" }
            button type="button" data-zoom="in" aria-label="Zoom in" title="Zoom in (+)" { "+" }
            button type="button" data-zoom="fit" title="The whole view" { "Fit" }
            div #framing-zoom-field hidden { (zoom_field(None)) }
        }
    }
}

/// The zoom the readout of a press answers in the bar.
#[derive(Debug, Clone, Copy, PartialEq)]
enum ZoomAnswer {
    /// The presses leave a single frame one, or a mosaic one: the bar keeps
    /// its zoom.
    Untouched,
    /// The presses make a mosaic of a single frame or a single frame of a
    /// mosaic: the zoom that keeps the part of the image shown, `None` for
    /// the new framing's own view.
    Kept(Option<ViewBox>),
}

/// What the readout of a press answers in the bar, outside the drawing it
/// swaps (`hx-swap-oob`): the grid of `layout`, the framing the presses
/// leave, and the zoom when they make a mosaic of a single frame or a single
/// frame of a mosaic.
fn bar_answer(layout: &Layout, zoom: ZoomAnswer) -> Html {
    html! {
        div #framing-grid hx-swap-oob="innerHTML" { (grid_shown(layout)) }
        @if let ZoomAnswer::Kept(zoom) = zoom {
            div #framing-zoom-field hx-swap-oob="innerHTML" { (zoom_field(zoom)) }
        }
    }
}

/// **Overlap**'s percentages: [`OVERLAPS`], with the saved mosaic's own
/// among them, smallest first.
fn overlap_options(saved: Option<&Grid>) -> Vec<u8> {
    let mut overlaps = OVERLAPS.to_vec();
    if let Some(grid) = saved {
        overlaps.push(grid.overlap_percent);
        overlaps.sort_unstable();
        overlaps.dedup();
    }
    overlaps
}

// --- the drawing --------------------------------------------------------------

/// Which framing an outline draws: the saved one, dashed, or the one to
/// move.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stroke {
    Saved,
    Moving,
}

/// The framing `layout` places round `centre` — the frame the camera takes
/// there, or the mosaic's panels, the ones to move numbered, each number at
/// most a [`PANEL_NUMBER_SHARE`]th of `shown`'s height — in the image's
/// pixels; with no frame, `centre` as a cross.
fn outline(view: &View, centre: Centre, layout: &Layout, stroke: Stroke, shown: ViewBox) -> Html {
    let saved = stroke == Stroke::Saved;
    let Some(frame) = &view.frame else {
        return cross(view, centre.sky, saved);
    };
    let class = if saved {
        "frame saved"
    } else if frame.angle.is_none() {
        "frame dashed"
    } else {
        "frame"
    };
    match layout {
        Layout::Single => {
            let Some(points) =
                sky::frame_points(&view.projection, centre.sky, frame.field, frame.angle_deg())
            else {
                return html! {};
            };
            html! {
                polygon class=(class) points=(points)
                    data-train=(frame.train) data-angle=(format!("{:.1}", frame.angle_deg()))
                    vector-effect="non-scaling-stroke" {}
            }
        }
        Layout::Mosaic(grid) => view.panels(centre, grid).map_or_else(
            || html! {},
            |panels| {
                sky::panels_markup(
                    &view.projection,
                    &panels,
                    &format!("{class} panel"),
                    !saved,
                    &frame.train,
                    frame.angle_deg(),
                    Some(shown.height / PANEL_NUMBER_SHARE),
                )
            },
        ),
    }
}

/// `centre` as a cross, its arms a fortieth of the image's shorter side.
fn cross(view: &View, centre: SkyPoint, saved: bool) -> Html {
    let Some(at) = view.projection.pixel(centre) else {
        return html! {};
    };
    let arm = f64::from(view.projection.width_px.min(view.projection.height_px)) / 40.0;
    html! {
        g class={ "centre-cross" @if saved { " saved" } }
            data-x=(sky::fmt(at.x)) data-y=(sky::fmt(at.y)) {
            line x1=(sky::fmt(at.x - arm)) y1=(sky::fmt(at.y))
                x2=(sky::fmt(at.x + arm)) y2=(sky::fmt(at.y))
                vector-effect="non-scaling-stroke" {}
            line x1=(sky::fmt(at.x)) y1=(sky::fmt(at.y - arm))
                x2=(sky::fmt(at.x)) y2=(sky::fmt(at.y + arm))
                vector-effect="non-scaling-stroke" {}
        }
    }
}

/// Where the handles go round a framing whose `corners` on the image are
/// its top-left, top-right, bottom-right and bottom-left, for a handle
/// `radius` pixels round: on each side the presses `layout` offers there
/// ([`offered`]), just outside the side's middle, side by side along it, the
/// **+** toward the top or the right.
fn handle_places(
    corners: [Pixel; 4],
    layout: &Layout,
    held: &Held,
    radius: f64,
) -> Vec<(Press, Pixel)> {
    let [top_left, top_right, bottom_right, bottom_left] = corners;
    let middle = Pixel {
        x: (top_left.x + top_right.x + bottom_right.x + bottom_left.x) / 4.0,
        y: (top_left.y + top_right.y + bottom_right.y + bottom_left.y) / 4.0,
    };
    let unit = |x: f64, y: f64| {
        let length = x.hypot(y);
        if length > 0.0 {
            (x / length, y / length)
        } else {
            (0.0, 0.0)
        }
    };
    let mut places = Vec::new();
    for side in Side::ALL {
        // The side's ends: up a left or right side, rightward along the
        // top or the bottom.
        let (from, to) = match side {
            Side::Left => (bottom_left, top_left),
            Side::Right => (bottom_right, top_right),
            Side::Top => (top_left, top_right),
            Side::Bottom => (bottom_left, bottom_right),
        };
        let mid = Pixel {
            x: f64::midpoint(from.x, to.x),
            y: f64::midpoint(from.y, to.y),
        };
        let along = unit(to.x - from.x, to.y - from.y);
        let out = unit(mid.x - middle.x, mid.y - middle.y);
        let base = Pixel {
            x: (radius * 1.25).mul_add(out.0, mid.x),
            y: (radius * 1.25).mul_add(out.1, mid.y),
        };
        let presses = offered(layout, side, held);
        let apart = if presses.len() > 1 {
            radius * 1.15
        } else {
            0.0
        };
        for press in presses {
            let way = match press {
                Press::Add(_) => apart,
                Press::Remove(_) => -apart,
            };
            places.push((
                press,
                Pixel {
                    x: way.mul_add(along.0, base.x),
                    y: way.mul_add(along.1, base.y),
                },
            ));
        }
    }
    places
}

/// The handles on the sides of the framing `layout` places round `centre`
/// (§ The handles), each a focusable button named for what it does, its
/// press taken across a [`HANDLE_SHARE`]th of `shown`'s height, and no **−**
/// rp would refuse for the panels `held` for their frames; none without a
/// frame.
fn handles(view: &View, centre: Centre, layout: &Layout, held: &Held, shown: ViewBox) -> Html {
    let Some(corners) = view.outer_corners(centre, layout) else {
        return html! {};
    };
    let radius = shown.height / HANDLE_SHARE / 2.0;
    let arm = sky::fmt(radius * 0.35);
    html! {
        g.handles {
            @for (press, at) in handle_places(corners, layout, held, radius) {
                g class={ "handle " @if matches!(press, Press::Add(_)) { "add" } @else { "remove" } }
                    data-handle=(press.word()) role="button" tabindex="0"
                    aria-label=(press.label())
                    transform=(format!("translate({} {})", sky::fmt(at.x), sky::fmt(at.y))) {
                    title { (press.label()) }
                    circle.handle-hit r=(sky::fmt(radius)) {}
                    circle.handle-disc r=(sky::fmt(radius * HANDLE_DISC))
                        vector-effect="non-scaling-stroke" {}
                    path.handle-glyph d=(match press {
                        Press::Add(_) => format!("M -{arm} 0 H {arm} M 0 -{arm} V {arm}"),
                        Press::Remove(_) => format!("M -{arm} 0 H {arm}"),
                    }) vector-effect="non-scaling-stroke" {}
                }
            }
        }
    }
}

/// The image the drawing is over, defined once on the page as
/// `#framing-image`, which each answer of the readout draws by reference,
/// so the image is sent once whatever part of it the drawing shows.
fn image_defs(view: &View, background: &Background) -> Html {
    html! {
        svg.framing-defs xmlns="http://www.w3.org/2000/svg" width="0" height="0"
            aria-hidden="true" {
            defs {
                g #framing-image { (sky::background_markup(background, &view.projection)) }
            }
        }
    }
}

/// The view's `levels`: the stretch of a black and white survey image's
/// PNG, which the wider survey image is rendered at; nothing for a colour
/// survey image or the plain field.
fn levels_input(background: &Background) -> Html {
    html! {
        @if let Background::Image(SurveyImage { levels: Some(levels), .. }) = background {
            input type="hidden" name="levels" value={ (levels.low) " " (levels.high) };
        }
    }
}

/// **Retry** of the wider survey image: its request again, in place of the
/// slot.
fn wider_retry(slug: &str) -> Html {
    html! {
        button.link.framing-retry type="button" hx-get={ "/targets/" (slug) "/frame/wider" }
            hx-target="#framing-wider" hx-swap="outerHTML" hx-include="closest form" { "Retry" }
    }
}

/// The slot `#framing-wider` at `wider`, outside the drawing the readout
/// answers: `wider` in the form, and at `asked` the request that takes the
/// wider survey image, `outerHTML` of the slot once the view has loaded,
/// with its loading animation, or the lost request's **Retry**; out of band
/// (`hx-swap-oob="outerHTML"`) when `oob`, as the readout answers it.
fn wider_slot(slug: &str, wider: Wider, oob: bool) -> Html {
    let oob = oob.then_some("outerHTML");
    html! {
        @if wider == Wider::Asked {
            div #framing-wider.framing-wider.awaiting hx-swap-oob=[oob]
                hx-get={ "/targets/" (slug) "/frame/wider" } hx-include="closest form"
                hx-trigger="load" hx-swap="outerHTML" {
                input type="hidden" name="wider" value=(wider.word());
                p.load-waiting { (sky::spinner()) "Taking a wider survey image…" }
                p.load-failed {
                    "The connection ended before the wider survey image arrived. "
                    (wider_retry(slug))
                }
            }
        } @else {
            div #framing-wider.framing-wider hx-swap-oob=[oob] {
                input type="hidden" name="wider" value=(wider.word());
            }
        }
    }
}

/// The slot holding the wider survey image: `wider` at `held`, and the image
/// as `#framing-wider-image`, its PNG placed at `place` in the survey
/// image's pixels, which every drawing draws by reference under the survey
/// image.
fn wider_held(place: ViewBox, png: &[u8]) -> Html {
    html! {
        div #framing-wider.framing-wider {
            input type="hidden" name="wider" value=(Wider::Held.word());
            svg.framing-defs xmlns="http://www.w3.org/2000/svg" width="0" height="0"
                aria-hidden="true" {
                defs {
                    g #framing-wider-image {
                        image.wider-image
                            href={ "data:image/png;base64,"
                                (base64::engine::general_purpose::STANDARD.encode(png)) }
                            x=(sky::fmt(place.x)) y=(sky::fmt(place.y))
                            width=(sky::fmt(place.width)) height=(sky::fmt(place.height))
                            preserveAspectRatio="none" {}
                    }
                }
            }
        }
    }
}

/// The slot saying why the wider survey image could not be had, with its
/// **Retry** where asking again can help.
fn wider_failed(slug: &str, why: &str, retry: bool) -> Html {
    html! {
        div #framing-wider.framing-wider {
            input type="hidden" name="wider" value=(Wider::Failed.word());
            p.sky-note.sky-problem {
                "The wider survey image could not be had: " (why)
                @if retry { " " (wider_retry(slug)) }
            }
        }
    }
}

/// Where the wider survey image `frame` lies in the survey image's pixels
/// under `projection`: by a scale alone round the image's centre, as both
/// are gnomonic round the one tangent point, north up. Why not, when its
/// extent is not [`WIDER`] times the survey image's on each axis to within
/// [`WIDER_EXTENT_TOLERANCE_PX`]: the instance's optics changed since the
/// survey image was taken.
fn wider_place(projection: &ImageProjection, frame: &SurveyFrame) -> Result<ViewBox, String> {
    let (width, height) = (
        f64::from(projection.width_px),
        f64::from(projection.height_px),
    );
    let extent_x = f64::from(frame.width_px) * frame.arcsec_per_px_x / projection.arcsec_per_px_x;
    let extent_y = f64::from(frame.height_px) * frame.arcsec_per_px_y / projection.arcsec_per_px_y;
    if WIDER.mul_add(-width, extent_x).abs() > WIDER_EXTENT_TOLERANCE_PX
        || WIDER.mul_add(-height, extent_y).abs() > WIDER_EXTENT_TOLERANCE_PX
    {
        let degrees = |px: u32, arcsec: f64| f64::from(px) * arcsec / 3600.0;
        return Err(format!(
            "it is {:.2}° × {:.2}°, not four times the survey image's {:.2}° × {:.2}°",
            degrees(frame.width_px, frame.arcsec_per_px_x),
            degrees(frame.height_px, frame.arcsec_per_px_y),
            degrees(projection.width_px, projection.arcsec_per_px_x),
            degrees(projection.height_px, projection.arcsec_per_px_y),
        ));
    }
    Ok(ViewBox {
        x: (width - extent_x) / 2.0,
        y: (height - extent_y) / 2.0,
        width: extent_x,
        height: extent_y,
    })
}

/// What the readout knows of the target's frames.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Frames {
    /// The frames rp counts against the target's goals.
    Count(u64),
    /// rp could not be asked, and why.
    Unread(String),
}

/// What the view reads of the target `slug` as rp stores it: its frames as
/// its goals count them, every Light frame it or each of its panels has,
/// and its goals, which a mosaic's caption plans on every panel; `None`
/// when rp could not be asked.
#[derive(Debug, Clone)]
struct Stored {
    slug: String,
    frames: Frames,
    light: LightFrames,
    goals: Option<Vec<Goal>>,
}

impl Stored {
    /// What `get_target`'s answer says of the target `slug`.
    fn of(slug: &str, target: &Value) -> Self {
        let row = parse_row(target);
        Self {
            slug: slug.to_string(),
            frames: Frames::Count(sky::frames_taken(target)),
            light: LightFrames::of(target, row.mosaic.as_ref()),
            goals: Some(row.goals),
        }
    }

    /// What `get_target` says of the target `slug`, or why it says nothing.
    fn read(slug: &str, target: Result<Value, TargetsError>) -> Self {
        match target {
            Ok(target) => Self::of(slug, &target),
            Err(err) => Self {
                slug: slug.to_string(),
                frames: Frames::Unread(err.to_string()),
                light: LightFrames::Unread(err.to_string()),
                goals: None,
            },
        }
    }
}

/// The part of the image the drawing shows for `layout` at `centre`: the
/// zoom of `zoom`, or `layout`'s own view.
fn shown_view(view: &View, layout: &Layout, zoom: Option<ViewBox>, centre: Centre) -> ViewBox {
    zoom.map_or_else(
        || view.fit_view(centre, layout),
        |asked| view.zoom_of(layout, asked),
    )
}

/// The readout's line on a mosaic reaching beyond the imagery the view
/// holds: beyond the wider survey image once it is held, beyond the survey
/// image while it is not, and beyond the image over the plain field or a
/// survey image the view takes no wider image round; nothing for one the
/// imagery holds.
fn beyond_line(view: &View, panels: &PanelLayout, wider: Wider) -> Option<&'static str> {
    let (within, line) = match wider {
        Wider::Held => (
            view.widest(),
            "The mosaic reaches beyond the wider survey image, which shows it as far as it reaches.",
        ),
        Wider::Never => (
            view.projection.whole_view(),
            "The mosaic reaches beyond the image, which shows it as far as it reaches.",
        ),
        Wider::Unasked | Wider::Asked | Wider::Failed => (
            view.projection.whole_view(),
            "The mosaic reaches beyond the survey image, which shows it as far as it reaches.",
        ),
    };
    sky::panels_beyond(&view.projection, panels, within).then_some(line)
}

/// The live layer, which each readout answers afresh: the drawing through
/// `layout`'s view, or the zoom `zoom` asks for — the plain field over the
/// widest view, the wider survey image and the image by reference, the
/// saved framing, the compass and the scale bar in the corners of what it
/// shows, and the framing to move at the centre the move reaches, with the
/// handles the frames of `stored` leave it — the move's fields, and the
/// readout, its line on a mosaic beyond the imagery as `wider` stands. The
/// drawing carries `layout`'s own view (`data-fit`), the widest view
/// (`data-widest`) and the narrowest zoom (`data-min-width`), which
/// `framing.js` zooms within.
fn live_markup(
    view: &View,
    mv: &Move,
    layout: &Layout,
    zoom: Option<ViewBox>,
    centre: Centre,
    stored: &Stored,
    wider: Wider,
) -> Html {
    let held = Held::of(&stored.light, &view.saved_layout);
    let fit = view.fit_view(centre, layout);
    let view_box = shown_view(view, layout, zoom, centre);
    let widest = view.widest();
    let mosaic = match layout {
        Layout::Mosaic(grid) => view.panels(centre, grid).map(|panels| (grid, panels)),
        Layout::Single => None,
    };
    html! {
        div #framing-live.framing-live {
            svg #framing-drawing.framing-drawing xmlns="http://www.w3.org/2000/svg"
                viewBox=(view_box) data-fit=(fit) data-widest=(widest)
                data-min-width=(format!("{:.2}", view.narrowest(layout)))
                data-arcsec-per-px=(format!("{:.3}", view.projection.arcsec_per_px_x)) {
                rect.plain-field x=(sky::fmt(widest.x)) y=(sky::fmt(widest.y))
                    width=(sky::fmt(widest.width)) height=(sky::fmt(widest.height))
                    fill="#050507" {}
                use href="#framing-wider-image" {}
                use href="#framing-image" {}
                g.framing-saved {
                    (outline(view, view.saved_centre(), &view.saved_layout, Stroke::Saved, view_box))
                }
                g transform=(format!("translate({} {})", sky::fmt(view_box.x), sky::fmt(view_box.y))) {
                    (sky::compass(view_box.width, view_box.height))
                    (sky::scale_bar(view.projection.degree_px(), view_box.width, view_box.height))
                }
                g #frame-movable.frame-movable {
                    (outline(view, centre, layout, Stroke::Moving, view_box))
                    (handles(view, centre, layout, &held, view_box))
                }
            }
            (move_inputs(mv))
            div.framing-readout {
                p.framing-centre { (centre_line(centre.sky, mv)) }
                @if let Some(line) = frames_line(view, centre, layout, stored) {
                    p.framing-frames { (line) }
                }
                @if let Some((grid, panels)) = &mosaic {
                    @let (caption, warn) = mosaic_caption(view, grid, panels, stored.goals.as_deref());
                    p class={ "framing-mosaic" @if warn { " warn" } } { (caption) }
                    @if let Some(line) = beyond_line(view, panels, wider) {
                        p.framing-beyond { (line) }
                    }
                }
            }
        }
    }
}

/// The new centre and the move: "RA 0.7886 h · Dec +41.242° · moved 60.0′
/// east".
fn centre_line(centre: SkyPoint, mv: &Move) -> String {
    format!(
        "RA {:.4} h · Dec {:+.3}° · {}",
        hours(centre.ra_deg),
        centre.dec_deg,
        move_text(mv)
    )
}

/// The move from the saved centre, to a tenth of an arcminute.
fn move_text(mv: &Move) -> String {
    let part = |arcmin: f64, ahead: &str, behind: &str| {
        let shown = format!("{:.1}", arcmin.abs());
        (shown != "0.0").then(|| {
            let way = if arcmin > 0.0 { ahead } else { behind };
            format!("{shown}′ {way}")
        })
    };
    match (
        part(mv.east, "east", "west"),
        part(mv.north, "north", "south"),
    ) {
        (None, None) => "the saved centre".to_string(),
        (Some(one), None) | (None, Some(one)) => format!("moved {one}"),
        (Some(east), Some(north)) => format!("moved {east} and {north}"),
    }
}

/// "62 frames taken", "1 frame taken".
fn taken(count: u64) -> String {
    if count == 1 {
        "1 frame taken".to_string()
    } else {
        format!("{count} frames taken")
    }
}

/// Where **Apply** moves the target's Light frames as it stores `layout`: a
/// single frame's into the anchor panel it is grown into ("62 frames taken ·
/// Apply moves them to panel 1 (m-31--p1)"), and those of a mosaic made
/// single, whose anchor panel alone has frames, back under the target
/// ("62 frames taken · Apply moves them back to m-31"); `None` when it moves
/// none.
fn moved_frames(stored: &Stored, layout: &Layout) -> Option<String> {
    let (count, place) = match (&stored.light, layout) {
        (LightFrames::Single(count), Layout::Mosaic(grid)) => {
            let anchor = grid.anchor?;
            let panel = TargetSlug::new(&stored.slug).ok()?.panel(anchor);
            (*count, format!("to panel {anchor} ({})", panel.as_str()))
        }
        (
            LightFrames::Panels {
                frames,
                anchor: Some(anchor),
            },
            Layout::Single,
        ) => {
            let of = |wanted: bool| {
                frames
                    .iter()
                    .filter(move |(number, _)| (number == anchor) == wanted)
                    .map(|(_, frames)| *frames)
                    .fold(0, u64::saturating_add)
            };
            if of(false) > 0 {
                return None;
            }
            (of(true), format!("back to {}", stored.slug))
        }
        _ => return None,
    };
    let them = if count == 1 { "it" } else { "them" };
    (count > 0).then(|| format!("{} · Apply moves {them} {place}", taken(count)))
}

/// How many frames the target has, and what becomes of them: where
/// **Apply** moves them ([`moved_frames`]), or how much of its saved field
/// the framing at `centre` keeps, a single frame's new field, or, for a
/// mosaic whose panels keep their cells, the least any panel keeps of its
/// own; why, when they cannot be read, and nothing for a target without
/// frames.
fn frames_line(view: &View, centre: Centre, layout: &Layout, stored: &Stored) -> Option<String> {
    let unread = |why: &str| Some(format!("The target's frames cannot be read: {why}"));
    let count = match (&stored.frames, &stored.light) {
        (Frames::Unread(why), _) => return unread(why),
        // Without a frame there is no handle for the panels' frames to keep.
        (Frames::Count(_), LightFrames::Unread(why)) if view.frame.is_some() => {
            return unread(why);
        }
        (Frames::Count(count), _) => *count,
    };
    if let Some(line) = moved_frames(stored, layout) {
        return Some(line);
    }
    if count == 0 {
        return None;
    }
    let taken = taken(count);
    let kept = match (&view.frame, &view.saved_layout, layout) {
        (Some(frame), Layout::Single, Layout::Single) => {
            let share = shared_fraction(view.saved(), centre.sky, frame.field, frame.angle_deg());
            Some(format!(
                "the new field keeps {:.0} % of the saved one",
                share * 100.0
            ))
        }
        (Some(_), Layout::Mosaic(saved), Layout::Mosaic(asked)) if saved.same_places(asked) => {
            view.least_panel_share(saved, asked, centre).map(|share| {
                format!(
                    "each panel keeps at least {:.0} % of its saved field",
                    share * 100.0
                )
            })
        }
        _ => None,
    };
    Some(match kept {
        Some(kept) => format!("{taken} · {kept}"),
        None => taken,
    })
}

/// The mosaic's caption — its grid and extent, its total planned
/// integration (the goals' times the panels) and the smallest overlap
/// between neighbouring frames — and whether it warns: while that overlap
/// is below half the overlap asked for, or a gap opens.
fn mosaic_caption(
    view: &View,
    grid: &Grid,
    panels: &PanelLayout,
    goals: Option<&[Goal]>,
) -> (String, bool) {
    let mut parts = vec![format!("{} mosaic", grid_text(grid.columns, grid.rows))];
    if let Some(frame) = &view.frame {
        let extent = mosaic_extent(frame.field, grid.columns, grid.rows, grid.overlap_percent);
        parts.push(format!(
            "{:.2}° × {:.2}°",
            extent.width_deg, extent.height_deg
        ));
    }
    match goals {
        Some([]) => parts.push("no goals".to_string()),
        Some(goals) => parts.push(format!(
            "{} planned",
            integration_span(planned_integration(goals, grid.panel_count()))
        )),
        None => {}
    }
    let least = panels.min_overlap_percent;
    let (overlap, warn) = if least < 0.0 {
        (
            format!(
                "a gap of {:.1} % opens between neighbouring panels: widen the overlap",
                -least
            ),
            true,
        )
    } else if least < f64::from(grid.overlap_percent) / 2.0 {
        (
            format!(
                "overlap at least {least:.1} %, under half the {} % asked: widen the overlap",
                grid.overlap_percent
            ),
            true,
        )
    } else {
        (format!("overlap at least {least:.1} %"), false)
    };
    parts.push(overlap);
    (parts.join(" · "), warn)
}

/// The bar's line for the train: "main · 3.89° × 2.59° · 351.5° · no
/// rotator".
fn bar_text(train: &TrainFrame) -> String {
    match train {
        TrainFrame::Drawn {
            train,
            field,
            angle,
            rotator,
        } => {
            let angle = match angle {
                FrameAngle::At(angle) => format!("{angle:.1}°"),
                FrameAngle::NotConfigured => "angle not configured".to_string(),
            };
            let mut parts = vec![
                train.clone(),
                format!("{:.2}° × {:.2}°", field.width_deg, field.height_deg),
                angle,
            ];
            if !rotator {
                parts.push("no rotator".to_string());
            }
            parts.join(" · ")
        }
        TrainFrame::FieldUnknown { train, .. } => format!("{train} · field not known"),
        TrainFrame::NoTrain => "no imaging train".to_string(),
    }
}

/// What the view says under its bar: why there is no frame, an angle not
/// configured, and why the image is a plain field, with **Retry** where
/// asking again can help.
fn notes(slug: &str, facts: &SkyFacts) -> Html {
    html! {
        div.framing-notes {
            @match &facts.train {
                TrainFrame::FieldUnknown { why, .. } => p.sky-note {
                    (why) ": the target's centre is drawn as a cross"
                },
                TrainFrame::NoTrain => p.sky-note {
                    "No imaging train: the target's centre is drawn as a cross"
                },
                TrainFrame::Drawn { train, angle: FrameAngle::NotConfigured, .. } => p.sky-note {
                    (sky::not_configured_note(train))
                },
                TrainFrame::Drawn { .. } => {},
            }
            @if let Background::Plain(why, can_retry) = &facts.background {
                p.sky-note.sky-problem {
                    (why)
                    @if *can_retry { " " (retry(slug)) }
                }
            }
        }
    }
}

/// The framing view's page: no navigation, and `framing.js`.
fn shell(name: &str, body: &Html) -> Html {
    html! {
        (DOCTYPE)
        html lang="en" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                title { "rusty-photon · framing " (name) }
                link rel="stylesheet" href="/assets/app.css";
                script src="/assets/htmx.min.js" {}
                script src="/assets/nav.js" defer {}
                script src="/assets/framing.js" defer {}
            }
            body.framing-body { (body) }
        }
    }
}

/// **Retry**: the view asked for again (`GET /targets/{slug}/frame/view`)
/// in place of the one shown.
fn retry(slug: &str) -> Html {
    html! {
        button.link.framing-retry type="button" hx-get={ "/targets/" (slug) "/frame/view" }
            hx-target="#framing" hx-swap="outerHTML" { "Retry" }
    }
}

/// The framing view's page as it answers, before its view: the bar with
/// what rp's own reads say — the target's name, and the train's field and
/// angle when rp's configuration reads — **Cancel**, and an **Apply** that
/// cannot be pressed, as there is no view yet to apply; under it the
/// placeholder, which loads the view once the page has rendered, its
/// loading animation turning meanwhile. The view takes a survey frame, and
/// a target's first is a survey cutout the instance has not cached, which
/// takes up to two minutes.
fn waiting_page(slug: &str, name: &str, train: Option<&TrainFrame>) -> Html {
    shell(
        name,
        &html! {
            div #framing.framing-view.awaiting hx-get={ "/targets/" (slug) "/frame/view" }
                hx-trigger="load" hx-swap="outerHTML" {
                header.framing-bar {
                    span.framing-target { (name) }
                    @if let Some(train) = train {
                        span.framing-train { (bar_text(train)) }
                    }
                    div.framing-banner {}
                    div.framing-end {
                        a.framing-cancel href={ "/targets/" (slug) } data-up { "Cancel" }
                        button.framing-apply type="button" disabled { "Apply" }
                    }
                }
                div.framing-loading {
                    div.load-waiting {
                        (sky::spinner())
                        p {
                            "Taking the survey image… A target's first survey frame takes up \
                             to two minutes."
                        }
                    }
                    p.load-failed {
                        "The connection ended before the view arrived. "
                        (retry(slug))
                    }
                }
            }
        },
    )
}

/// The view the page loads in place of its placeholder: the bar with a
/// mosaic's grid and **Overlap**, **Cancel** and **Apply**, the notes, and
/// the form round the drawing.
fn view_markup(slug: &str, facts: &SkyFacts, suggests: bool) -> Html {
    let view = View::from_facts(facts);
    let layout = &view.saved_layout;
    let name = &facts.row.display_name;
    // Without a frame there is no mosaic to make, and no overlap to change.
    let trigger = if view.frame.is_some() {
        "readout, change from:#framing-mosaic-controls"
    } else {
        "readout"
    };
    let stored = Stored::of(slug, &facts.target);
    let centre = view.saved_centre();
    // The view asks for the wider survey image as it opens, as a readout
    // would, when it opens reaching past the survey image.
    let wider = match Wider::starting_on(&facts.background) {
        Wider::Unasked if view.reaches_past(view.fit_view(centre, layout), centre, layout) => {
            Wider::Asked
        }
        wider => wider,
    };
    html! {
        // The page answered with the slug when rp could not be read; htmx
        // takes a fragment's title for the page's.
        title { "rusty-photon · framing " (name) }
        div #framing.framing-view {
            // The form's own request is Apply's alone: the readouts, the
            // wider survey image and Save as a new target ask from elements
            // of their own, which disable nothing.
            form #framing-form.framing hx-post={ "/targets/" (slug) "/frame" }
                hx-target="#framing-banner" hx-swap="innerHTML"
                hx-disabled-elt="find button.framing-apply" hx-disinherit="hx-disabled-elt" {
                header.framing-bar {
                    span.framing-target { (name) }
                    span.framing-train { (bar_text(&facts.train)) }
                    @if view.frame.is_some() { (mosaic_controls(&view)) }
                    (zoom_controls())
                    @if suggests && !matches!(facts.train, TrainFrame::NoTrain) {
                        (exposures::button(slug))
                    }
                    div #framing-banner.framing-banner {}
                    div.framing-end {
                        a.framing-cancel href={ "/targets/" (slug) } data-up { "Cancel" }
                        button.framing-apply type="submit" { "Apply" }
                    }
                    p.framing-wait { (sky::spinner()) "Waiting for the frame in progress…" }
                }
                (notes(slug, facts))
                (view_inputs(&view))
                (levels_input(&facts.background))
                (wider_slot(slug, wider, false))
                div #framing-stage.framing-stage tabindex="0"
                    aria-label="Drag the frame, or move it with the arrow keys: 1′ a press, 5′ with Shift; pinch, or + and −, to zoom; the buttons on the frame's sides add and remove columns and rows"
                    hx-get={ "/targets/" (slug) "/frame/readout" } hx-trigger=(trigger)
                    hx-include="#framing-form" hx-target="#framing-live" hx-swap="outerHTML"
                    hx-sync="this:queue last" {
                    (image_defs(&view, &facts.background))
                    (live_markup(&view, &Move::default(), layout, None, centre, &stored, wider))
                }
            }
            (exposures::slot())
        }
    }
}

/// What the view says in its place when rp's facts for it cannot be read
/// (an unknown slug, rp down): why, **Retry**, and the way back to the
/// review page; no **Apply**.
fn problem(slug: &str, detail: &str) -> Html {
    html! {
        div #framing.framing-view {
            div.card.framing-problem {
                div class="banner error" {
                    span.dot {}
                    span { "The framing view cannot be drawn: " (detail) }
                }
                p {
                    (retry(slug))
                    " · "
                    a href={ "/targets/" (slug) } data-up { "Back to the review page" }
                }
            }
        }
    }
}

// --- Apply and a new target ------------------------------------------------------

/// The `mosaic` field **Apply** sends for `layout`: the block for a
/// mosaic, an explicit `null` for a single frame of a target that is a
/// mosaic, and none for a single frame of one that is not, or a view
/// without a frame, which makes and unmakes no mosaic.
fn mosaic_field(view: &View, layout: &Layout) -> Option<Value> {
    let frame = view.frame.as_ref()?;
    match layout {
        Layout::Mosaic(grid) => Some(json!(grid.block(&frame.train))),
        Layout::Single => matches!(view.saved_layout, Layout::Mosaic(_)).then_some(Value::Null),
    }
}

/// Whether rp's refusal is one **Save as a new target** is the way round:
/// a change of the mosaic that would strand frames or give a new panel
/// what is not its own, which rp refuses naming a new target beside the
/// original as the way round (rp.md § Mosaics, Writing the block).
fn offers_new_target(message: &str) -> bool {
    message.contains("a new target beside it")
}

/// How many names **Save as a new target** offers rp before it gives
/// up: rp passes over a name whose slug, or whose panels' slugs, hold a
/// deleted target's frames or name a target of its own.
const NAME_ATTEMPTS: usize = 8;

/// `original` without the ` mosaic` or ` single`, and the number after
/// it, that a framing saved as a new target ends its name with, so a
/// new target saved from one is named from the same root.
fn framing_root(original: &str) -> &str {
    let unnumbered = match original.rsplit_once(' ') {
        Some((head, n)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => head,
        _ => original,
    };
    unnumbered
        .strip_suffix(" mosaic")
        .or_else(|| unnumbered.strip_suffix(" single"))
        .filter(|root| !root.trim().is_empty())
        .unwrap_or(original)
}

/// The display name of the framing saved as a new target beside
/// `original`: the original's, its own ` mosaic` or ` single` and number
/// left off ([`framing_root`]), with ` mosaic` (` single` for a single
/// frame), then ` 2`, ` 3` and on, the first whose slug names no target
/// in `taken`, so the add creates a target and never edits one in place.
/// Each name's slug is the first's with its number, so one of the first
/// `taken.len() + 1` is free; `None` only for a name no slug derives from.
fn new_target_name(original: &str, layout: &Layout, taken: &HashSet<String>) -> Option<String> {
    let original = framing_root(original);
    let base = match layout {
        Layout::Single => format!("{original} single"),
        Layout::Mosaic(_) => format!("{original} mosaic"),
    };
    (1..=taken.len().saturating_add(1))
        .map(|n| {
            if n == 1 {
                base.clone()
            } else {
                format!("{base} {n}")
            }
        })
        .find(|name| {
            TargetSlug::from_display_name(name).is_ok_and(|slug| !taken.contains(slug.as_str()))
        })
}

/// The original's fields a new target carries, each where the original
/// holds one: its goals, its own angle, its notes and its overrides.
const CARRIED: [&str; 5] = [
    "goals",
    "position_angle_degrees",
    "notes",
    "scheduling",
    "grading",
];

/// `add_target`'s fields for the framing saved as `name` at `centre`
/// beside `original`: the original's goals, angle, notes, `scheduling`,
/// `grading` and `active`, and the `mosaic` block when the framing is one.
/// Its catalog fields stay behind, since the coordinate form takes none.
fn new_target_fields(
    original: &Value,
    name: &str,
    centre: (f64, f64),
    mosaic: Option<&Mosaic>,
) -> Map<String, Value> {
    let mut fields = Map::new();
    fields.insert("display_name".to_string(), Value::from(name));
    fields.insert("ra_hours".to_string(), Value::from(centre.0));
    fields.insert("dec_degrees".to_string(), Value::from(centre.1));
    fields.insert(
        "active".to_string(),
        Value::Bool(
            original
                .get("active")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        ),
    );
    for field in CARRIED {
        if let Some(value) = original.get(field).filter(|value| !value.is_null()) {
            fields.insert(field.to_string(), value.clone());
        }
    }
    if let Some(mosaic) = mosaic {
        fields.insert("mosaic".to_string(), json!(mosaic));
    }
    fields
}

// --- handlers -------------------------------------------------------------------

/// `GET /targets/{slug}/frame` — the framing view's page, from rp's reads
/// alone and without a survey frame: the bar, and the placeholder that
/// loads the view. A target rp cannot read is said so in the view's place.
pub async fn framing_view(State(state): State<AppState>, Path(slug): Path<String>) -> Response {
    let target = match state.rp().targets.get_target(&slug).await {
        Ok(target) => target,
        Err(err) => {
            debug!(slug, error = %err, "the framing view cannot be drawn");
            return shell(&slug, &problem(&slug, &err.to_string())).into_response();
        }
    };
    let row = parse_row(&target);
    // The bar names the train when rp's configuration reads; when it does
    // not, the view says why once it loads.
    let train = match sky::imaging_frame(&state, &row).await {
        Ok(train) => Some(train),
        Err(err) => {
            debug!(slug, error = %err, "the framing bar names no train");
            None
        }
    };
    debug!(slug, "answered the framing view's page");
    waiting_page(&slug, &row.display_name, train.as_ref()).into_response()
}

/// `GET /targets/{slug}/frame/view` — the framing view the page loads: the
/// survey image taken at the saved centre, or the plain field, with the
/// frame on it, the form and the bar's controls; why, with **Retry**, when
/// rp's facts for it cannot be read.
pub async fn framing_view_fragment(
    State(state): State<AppState>,
    Path(slug): Path<String>,
) -> Response {
    // rp's catalog is read beside the survey frame, so it adds no wait.
    let (facts, suggests) = tokio::join!(
        sky::sky_facts(&state, &slug, FRAMING_PX),
        exposures::offered(&state)
    );
    match facts {
        Ok(facts) => {
            debug!(slug, train = ?facts.train, suggests, "drew the framing view");
            view_markup(&slug, &facts, suggests).into_response()
        }
        Err(err) => {
            debug!(slug, error = %err, "the framing view cannot be drawn");
            problem(&slug, &err.to_string()).into_response()
        }
    }
}

/// `GET /targets/{slug}/frame/readout` — the move with its drag and the
/// handles' presses folded in, the framing they leave drawn at the centre
/// it reaches through the zoom the form carries, and the readout; after a
/// press, the bar's grid, and the zoom when the press made a mosaic of a
/// single frame or a single frame of a mosaic, out of band. A form the
/// readout cannot read is answered `400`, which htmx swaps nowhere, so the
/// frame stays where it was dragged.
pub async fn framing_readout(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    Query(pairs): Query<Vec<(String, String)>>,
) -> Response {
    let read = read_framing(&pairs).and_then(|(view, mv, layout)| {
        let zoom = parse_zoom(&pairs)?;
        let presses = parse_presses(&pairs)?;
        let overlap = parse_overlap(&pairs, &view)?;
        let wider = parse_wider(&pairs)?;
        Ok((view, mv, layout, zoom, presses, overlap, wider))
    });
    let (view, mv, asked, zoom, presses, overlap, wider) = match read {
        Ok(read) => read,
        Err(message) => {
            debug!(slug, message, "a framing readout the BFF cannot read");
            return (StatusCode::BAD_REQUEST, message).into_response();
        }
    };
    let stored = Stored::read(&slug, state.rp().targets.get_target(&slug).await);
    let held = Held::of(&stored.light, &view.saved_layout);
    let Some((folded, framing, centre)) = view
        .settle(&mv, asked.clone(), &presses, overlap, &held)
        .and_then(|(folded, framing)| {
            view.reached(&folded)
                .map(|centre| (folded, framing, centre))
        })
    else {
        return (
            StatusCode::BAD_REQUEST,
            "the move leaves the image's tangent plane",
        )
            .into_response();
    };
    let layout = &framing.layout;
    // A press that makes a mosaic of a single frame, or a single frame of a
    // mosaic, keeps the part of the image shown: the drawing showed the view
    // round the centre the form's move names, before any drag.
    let kept = if matches!(asked, Layout::Single) == matches!(layout, Layout::Single) {
        ZoomAnswer::Untouched
    } else {
        let shown_at = view
            .reached(&Move {
                dx: 0.0,
                dy: 0.0,
                ..mv
            })
            .unwrap_or(centre);
        ZoomAnswer::Kept(view.kept_zoom((&asked, shown_at), (layout, centre), zoom))
    };
    let drawn_zoom = match kept {
        ZoomAnswer::Kept(zoom) => zoom,
        ZoomAnswer::Untouched => zoom,
    };
    // Once per page: the first readout that finds the drawing, or the framing
    // with its handles, reaching past the survey image asks for the wider one.
    let asks = wider == Wider::Unasked
        && view.reaches_past(
            shown_view(&view, layout, drawn_zoom, centre),
            centre,
            layout,
        );
    debug!(
        slug,
        east = folded.east,
        north = folded.north,
        presses = presses.len(),
        ?layout,
        zoom = ?drawn_zoom,
        asks,
        "answered a framing readout"
    );
    html! {
        (live_markup(&view, &folded, layout, drawn_zoom, centre, &stored, wider))
        @if !presses.is_empty() { (bar_answer(layout, kept)) }
        @if asks { (wider_slot(&slug, Wider::Asked, true)) }
    }
    .into_response()
}

/// The wider survey image for `view`: a frame of the survey camera at the
/// saved centre at [`WIDER`] times the survey image's width (at most
/// [`MAX_FIELD_DEG`]), rendered at most [`FRAMING_PX`] wide at the survey
/// image's `levels`, and the place it lies in the survey image's pixels; why
/// not, and whether asking again can help, when it cannot be had.
async fn wider_image(
    state: &AppState,
    view: &View,
    levels: Option<Levels>,
) -> Result<(ViewBox, Vec<u8>), (String, bool)> {
    let Some(camera) = state.survey_camera() else {
        return Err((
            "no survey camera is configured (survey_camera)".to_string(),
            false,
        ));
    };
    let projection = &view.projection;
    let width_deg = (WIDER * f64::from(projection.width_px) * projection.arcsec_per_px_x / 3600.0)
        .min(MAX_FIELD_DEG);
    let frame = camera
        .frame(projection.centre, FrameField::Width(width_deg))
        .await
        .map_err(|err| (err.to_string(), err.retry_helps()))?;
    let cannot_draw = |why: String| {
        let err = SurveyError::Frame(why);
        (err.to_string(), err.retry_helps())
    };
    let place = wider_place(projection, &frame).map_err(cannot_draw)?;
    let png =
        sky::png_at(&frame, FRAMING_PX, levels).map_err(|err| cannot_draw(err.to_string()))?;
    Ok((place, png))
}

/// `GET /targets/{slug}/frame/wider` — the wider survey image for the
/// form's view fields, answered as the slot `#framing-wider` holding it,
/// with the readout asked for again once it is swapped in
/// (`HX-Trigger-After-Swap`); or the slot saying why it cannot be had, with
/// **Retry** where asking again can help. A form it cannot read is answered
/// `400`.
pub async fn framing_wider(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    Query(pairs): Query<Vec<(String, String)>>,
) -> Response {
    let read = parse_form(&pairs).and_then(|(view, _)| Ok((view, parse_levels(&pairs)?)));
    let (view, levels) = match read {
        Ok(read) => read,
        Err(message) => {
            debug!(slug, message, "a wider survey image the BFF cannot read");
            return (StatusCode::BAD_REQUEST, message).into_response();
        }
    };
    match wider_image(&state, &view, levels).await {
        Ok((place, png)) => {
            debug!(slug, place = %place, "took the wider survey image");
            (
                [("HX-Trigger-After-Swap", READOUT_AGAIN)],
                wider_held(place, &png),
            )
                .into_response()
        }
        Err((why, retry)) => {
            debug!(slug, why, "no wider survey image");
            wider_failed(&slug, &why, retry).into_response()
        }
    }
}

/// A banner in the bar, the frame left where the operator left it.
fn refusal(message: &str) -> Response {
    html! { div class="banner error" { span.dot {} span { (message) } } }.into_response()
}

/// A refusal whose way round is a new target: the banner, and **Save as a
/// new target**, which posts the form to `/targets/{slug}/frame/new`.
fn refusal_offering_new(slug: &str, message: &str) -> Response {
    html! {
        div class="banner error" {
            span.dot {}
            span { (message) }
            button.framing-new type="button" hx-post={ "/targets/" (slug) "/frame/new" }
                hx-target="#framing-banner" hx-swap="innerHTML" { "Save as a new target" }
        }
    }
    .into_response()
}

/// The view, the move and the framing a form posted to **Apply** or **Save
/// as a new target** reaches: its drag and the handles' presses not yet
/// read out folded in, as the readout would fold them, a **−** by the
/// frames rp counts now; why, when the framing or those frames cannot be
/// read, or the move leaves the image's tangent plane.
async fn settled_framing(
    state: &AppState,
    slug: &str,
    pairs: &[(String, String)],
) -> Result<(View, Move, Layout), String> {
    let (view, mv, layout) =
        read_framing(pairs).map_err(|message| format!("The framing cannot be read: {message}"))?;
    let (presses, overlap) = parse_presses(pairs)
        .and_then(|presses| Ok((presses, parse_overlap(pairs, &view)?)))
        .map_err(|message| format!("The framing cannot be read: {message}"))?;
    let takes_away = |press: &Press| matches!(press, Press::Remove(_));
    let held = if presses.iter().any(takes_away) {
        let target = state
            .rp()
            .targets
            .get_target(slug)
            .await
            .map_err(|err| format!("The target cannot be read: {err}"))?;
        Held::of(&Stored::of(slug, &target).light, &view.saved_layout)
    } else {
        Held::default()
    };
    let (folded, framing) = view
        .settle(&mv, layout, &presses, overlap, &held)
        .ok_or("The move leaves the image's tangent plane.")?;
    Ok((view, folded, framing.layout))
}

/// Whether the framing form in `pairs` holds a framing rp does not: a move
/// of a tenth of an arcminute or more, as far as the readout tells one from
/// the saved centre, or another grid. A form without the view says no.
pub(super) async fn unsaved_framing(
    state: &AppState,
    slug: &str,
    pairs: &[(String, String)],
) -> bool {
    settled_framing(state, slug, pairs)
        .await
        .is_ok_and(|(view, mv, layout)| {
            layout != view.saved_layout || mv.east.abs() >= 0.05 || mv.north.abs() >= 0.05
        })
}

/// `POST /targets/{slug}/frame` — **Apply**: `update_target` with the
/// centre the move reaches and, as [`mosaic_field`] has it, the `mosaic`
/// block or `null`, then back to the review page, which says "Framing
/// saved".
pub async fn apply_framing(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let (view, mv, layout) = match settled_framing(&state, &slug, &pairs).await {
        Ok(read) => read,
        Err(message) => return refusal(&message),
    };
    let Some((ra_hours, dec_degrees)) = view.stored_centre(&mv) else {
        return refusal("The move leaves the image's tangent plane.");
    };
    let mut fields = Map::new();
    fields.insert("ra_hours".to_string(), Value::from(ra_hours));
    fields.insert("dec_degrees".to_string(), Value::from(dec_degrees));
    if let Some(mosaic) = mosaic_field(&view, &layout) {
        fields.insert("mosaic".to_string(), mosaic);
    }
    match state.rp().targets.update_target(&slug, fields).await {
        Ok(()) => {
            debug!(slug, ra_hours, dec_degrees, ?layout, "framing applied");
            Navigation::Up.to(&format!("/targets/{slug}"))
        }
        Err(TargetsError::Tool(message)) => {
            debug!(slug, message, "rp refused the framing");
            let said = format!("rp refused the framing: {message}");
            if offers_new_target(&message) {
                refusal_offering_new(&slug, &said)
            } else {
                refusal(&said)
            }
        }
        Err(err) => refusal(&err.to_string()),
    }
}

/// `POST /targets/{slug}/frame/new` — **Save as a new target**: the
/// framing added beside the original as a new target (`add_target`) with
/// the original's goals and settings, then an active original paused
/// (`update_target {active: false}`), then the new target's review page.
pub async fn save_framing_as_new_target(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let (view, mv, layout) = match settled_framing(&state, &slug, &pairs).await {
        Ok(read) => read,
        Err(message) => return refusal(&message),
    };
    let Some(centre) = view.stored_centre(&mv) else {
        return refusal("The move leaves the image's tangent plane.");
    };
    let mosaic = match (&layout, &view.frame) {
        (Layout::Single, _) => None,
        (Layout::Mosaic(grid), Some(frame)) => Some(grid.block(&frame.train)),
        (Layout::Mosaic(_), None) => {
            return refusal("A mosaic needs a train whose field rp knows.");
        }
    };
    let rp = state.rp();
    let original = match rp.targets.get_target(&slug).await {
        Ok(original) => original,
        Err(err) => return refusal(&format!("The target cannot be read: {err}")),
    };
    let mut taken: HashSet<String> = match rp.targets.list_targets().await {
        Ok(rows) => rows
            .iter()
            .filter_map(|row| row.get("slug").and_then(Value::as_str).map(str::to_string))
            .collect(),
        Err(err) => return refusal(&format!("rp's targets cannot be listed: {err}")),
    };
    let display_name = original
        .get("display_name")
        .and_then(Value::as_str)
        .unwrap_or(&slug);
    let mut attempts: usize = 0;
    let added = loop {
        let Some(name) = new_target_name(display_name, &layout, &taken) else {
            return refusal(&format!(
                "No new target's slug derives from {display_name:?}."
            ));
        };
        let fields = new_target_fields(&original, &name, centre, mosaic.as_ref());
        match rp.targets.add_target(fields).await {
            Ok(added) => break added,
            // A name whose slug, or whose panels' slugs, hold a deleted
            // target's frames or name a target of its own: rp names a new
            // target as the way round, and the next name is one.
            Err(TargetsError::Tool(message))
                if offers_new_target(&message) && attempts.saturating_add(1) < NAME_ATTEMPTS =>
            {
                debug!(slug, name, message, "rp passed over the new target's name");
                attempts = attempts.saturating_add(1);
                if let Ok(refused) = TargetSlug::from_display_name(&name) {
                    taken.insert(refused.as_str().to_string());
                }
            }
            Err(TargetsError::Tool(message)) => {
                debug!(slug, name, message, "rp refused the new target");
                return refusal(&format!("rp refused the new target: {message}"));
            }
            Err(err) => return refusal(&err.to_string()),
        }
    };
    let Some(new_slug) = added.get("slug").and_then(Value::as_str) else {
        return refusal(&format!("rp's add_target answered no slug: {added}"));
    };
    if added.get("created") != Some(&Value::Bool(true)) {
        return refusal(&format!(
            "rp did not create a new target: add_target edited {new_slug} in place."
        ));
    }
    debug!(slug, new_slug, ?layout, "framing saved as a new target");
    if !original
        .get("active")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return Navigation::Replace.to(&format!("/targets/{new_slug}?framing=new"));
    }
    let mut pause = Map::new();
    pause.insert("active".to_string(), Value::Bool(false));
    match rp.targets.update_target(&slug, pause).await {
        Ok(()) => Navigation::Replace.to(&format!("/targets/{new_slug}?framing=new&paused={slug}")),
        Err(err) => {
            debug!(slug, new_slug, error = %err, "the original could not be paused");
            html! {
                div class="banner error" {
                    span.dot {}
                    span {
                        "Saved as the new target "
                        a href={ "/targets/" (new_slug) } { (new_slug) }
                        ", but rp did not pause " (slug) ": " (err.to_string())
                        ". The original is still active."
                    }
                }
            }
            .into_response()
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::sync::Arc;

    use serde_json::json;

    use super::*;
    use crate::pages::targets::goals::Ask;
    use crate::survey_camera::{MockSurveyCamera, Planes, SurveyError, SurveyFrame};
    use crate::targets_client::MockTargetsClient;

    /// rig2's `main`.
    fn field() -> Field {
        Field {
            width_deg: 3.8924,
            height_deg: 2.5949,
        }
    }

    /// M 31's saved centre on a 1200 × 800 image at 48″ a pixel, the frame
    /// at 351.5°.
    fn view() -> View {
        View {
            ra_hours: 0.7,
            dec_degrees: 41.25,
            projection: ImageProjection {
                centre: SkyPoint::from_hours(0.7, 41.25),
                width_px: 1200,
                height_px: 800,
                arcsec_per_px_x: 48.0,
                arcsec_per_px_y: 48.0,
            },
            frame: Some(FrameShape {
                train: "main".to_string(),
                field: field(),
                angle: Some(351.5),
            }),
            saved_layout: Layout::Single,
        }
    }

    fn close(a: f64, b: f64, within: f64) -> bool {
        (a - b).abs() <= within
    }

    /// The plane's arcminutes a drag of `px` pixels at 48″ a pixel spans.
    fn arcmin(px: f64) -> f64 {
        (px * 48.0 / 206_264.806_247_096_36).to_degrees() * 60.0
    }

    // --- the fold ------------------------------------------------------------

    #[test]
    fn a_drag_to_the_right_folds_into_a_move_west() {
        let (folded, _) = view()
            .fold(&Move {
                dx: 75.0,
                ..Move::default()
            })
            .unwrap();
        assert!(close(folded.east, -arcmin(75.0), 1e-9), "{folded:?}");
        assert!(close(folded.north, 0.0, 1e-9), "{folded:?}");
        assert_eq!((folded.dx, folded.dy), (0.0, 0.0));
    }

    #[test]
    fn a_drag_down_folds_into_a_move_south() {
        let (folded, _) = view()
            .fold(&Move {
                dy: 40.0,
                ..Move::default()
            })
            .unwrap();
        assert!(close(folded.east, 0.0, 1e-9), "{folded:?}");
        assert!(close(folded.north, -arcmin(40.0), 1e-9), "{folded:?}");
    }

    #[test]
    fn a_drag_folds_onto_the_move_already_made() {
        let (folded, _) = view()
            .fold(&Move {
                east: 30.0,
                north: -12.0,
                dx: -75.0,
                dy: 0.0,
            })
            .unwrap();
        assert!(close(folded.east, 30.0 + arcmin(75.0), 1e-6), "{folded:?}");
        assert!(close(folded.north, -12.0, 1e-6), "{folded:?}");
    }

    #[test]
    fn a_move_without_a_drag_folds_to_itself() {
        let mv = Move {
            east: 7.5,
            north: -3.25,
            ..Move::default()
        };
        assert_eq!(view().fold(&mv).unwrap().0, mv);
    }

    #[test]
    fn the_folded_centre_is_the_pixel_the_drag_reached() {
        let view = view();
        let (_, centre) = view
            .fold(&Move {
                dx: -75.0,
                dy: 40.0,
                ..Move::default()
            })
            .unwrap();
        let pixel = view.projection.pixel(centre).unwrap();
        assert!(close(pixel.x, 525.0, 1e-6), "{pixel:?}");
        assert!(close(pixel.y, 440.0, 1e-6), "{pixel:?}");
    }

    // --- Apply's centre ----------------------------------------------------

    #[test]
    fn no_move_stores_the_saved_centre_as_rp_gave_it() {
        // 2.25263 h taken to degrees and back is 2.2526300000000004 h.
        let at = View {
            ra_hours: 2.252_63,
            projection: ImageProjection {
                centre: SkyPoint::from_hours(2.252_63, 41.25),
                ..view().projection
            },
            ..view()
        };
        assert_eq!(
            at.stored_centre(&Move::default()).unwrap(),
            (2.252_63, 41.25)
        );
    }

    #[test]
    fn a_move_east_stores_the_centre_the_plane_takes_it_to() {
        let (ra_hours, dec_degrees) = view()
            .stored_centre(&Move {
                east: 60.0,
                ..Move::default()
            })
            .unwrap();
        let expected = deproject(
            SkyPoint::from_hours(0.7, 41.25),
            Tangent {
                east_deg: 1.0,
                north_deg: 0.0,
            },
        );
        assert!(close(ra_hours, expected.ra_deg / 15.0, 1e-12), "{ra_hours}");
        assert!(close(dec_degrees, expected.dec_deg, 1e-12), "{dec_degrees}");
        assert!(ra_hours > 0.7, "east is a greater right ascension");
    }

    #[test]
    fn a_drag_not_yet_folded_in_is_stored_as_the_readout_would_fold_it() {
        let view = view();
        let dragged = Move {
            east: 12.0,
            north: 5.0,
            dx: -75.0,
            dy: 40.0,
        };
        let (folded, _) = view.fold(&dragged).unwrap();
        let stored = view.stored_centre(&dragged).unwrap();
        let via_readout = view.stored_centre(&folded).unwrap();
        assert!(
            close(stored.0, via_readout.0, 1e-12),
            "{stored:?} {via_readout:?}"
        );
        assert!(
            close(stored.1, via_readout.1, 1e-12),
            "{stored:?} {via_readout:?}"
        );
        // And the drag counted: it is not the centre the move alone reaches.
        let unfolded = view
            .stored_centre(&Move {
                dx: 0.0,
                dy: 0.0,
                ..dragged
            })
            .unwrap();
        assert!(
            (stored.0 - unfolded.0).abs() > 1e-3,
            "{stored:?} {unfolded:?}"
        );
    }

    #[test]
    fn right_ascension_a_hair_below_zero_is_stored_as_zero_hours() {
        assert_eq!(hours(-1e-20), 0.0);
        assert!(close(hours(-15.0), 23.0, 1e-12));
        assert!(close(hours(375.0), 1.0, 1e-12));
    }

    // --- the form --------------------------------------------------------------

    fn pairs(view: &View, mv: &Move) -> Vec<(String, String)> {
        let html = html! { (view_inputs(view)) (move_inputs(mv)) }.into_string();
        hidden_inputs(&html)
    }

    /// The hidden inputs of rendered markup, in order.
    fn hidden_inputs(html: &str) -> Vec<(String, String)> {
        html.split(r#"<input type="hidden" name=""#)
            .skip(1)
            .map(|rest| {
                let (name, rest) = rest.split_once('"').unwrap();
                let value = rest
                    .split_once(r#"value=""#)
                    .and_then(|(_, rest)| rest.split_once('"'))
                    .map_or("", |(value, _)| value);
                (name.to_string(), value.to_string())
            })
            .collect()
    }

    #[test]
    fn the_form_carries_the_view_and_the_move_back_unchanged() {
        let mv = Move {
            east: 59.960_712_345_678_9,
            north: -0.25,
            dx: 3.5,
            dy: -1.0,
        };
        assert_eq!(parse_form(&pairs(&view(), &mv)).unwrap(), (view(), mv));
    }

    #[test]
    fn a_view_without_a_frame_or_an_angle_reads_back_as_such() {
        let mut no_angle = view();
        if let Some(frame) = no_angle.frame.as_mut() {
            frame.angle = None;
        }
        let parsed = parse_form(&pairs(&no_angle, &Move::default())).unwrap().0;
        assert_eq!(parsed.frame.unwrap().angle, None);
        let no_frame = View {
            frame: None,
            ..view()
        };
        assert_eq!(
            parse_form(&pairs(&no_frame, &Move::default()))
                .unwrap()
                .0
                .frame,
            None
        );
    }

    #[test]
    fn a_form_without_a_move_moves_nothing() {
        let mut form = pairs(&view(), &Move::default());
        form.retain(|(name, _)| !["east", "north", "dx", "dy"].contains(&name.as_str()));
        assert_eq!(parse_form(&form).unwrap().1, Move::default());
    }

    #[test]
    fn a_form_missing_or_garbling_a_field_names_it() {
        let mut form = pairs(&view(), &Move::default());
        form.retain(|(name, _)| name != "scale_x");
        assert_eq!(parse_form(&form).unwrap_err(), "scale_x is missing");
        let mut form = pairs(&view(), &Move::default());
        form.push(("dx".to_string(), "left".to_string()));
        assert_eq!(
            parse_form(&form).unwrap_err(),
            r#"dx is not a number: "left""#
        );
        let mut form = pairs(&view(), &Move::default());
        form.push(("east".to_string(), "NaN".to_string()));
        assert!(parse_form(&form)
            .unwrap_err()
            .starts_with("east is not a number"));
        let mut form = pairs(&view(), &Move::default());
        form.push(("width".to_string(), "0".to_string()));
        assert!(parse_form(&form)
            .unwrap_err()
            .starts_with("width is not a whole number"));
        let mut form = pairs(&view(), &Move::default());
        form.push(("ra_hours".to_string(), "24".to_string()));
        assert!(parse_form(&form)
            .unwrap_err()
            .starts_with("ra_hours is outside"));
    }

    // --- the words ---------------------------------------------------------------

    #[test]
    fn the_bar_names_the_train_its_field_and_angle() {
        let drawn = |angle, rotator| TrainFrame::Drawn {
            train: "main".to_string(),
            field: field(),
            angle,
            rotator,
        };
        assert_eq!(
            bar_text(&drawn(FrameAngle::At(351.5), false)),
            "main · 3.89° × 2.59° · 351.5° · no rotator"
        );
        assert_eq!(
            bar_text(&drawn(FrameAngle::At(30.0), true)),
            "main · 3.89° × 2.59° · 30.0°"
        );
        assert_eq!(
            bar_text(&drawn(FrameAngle::NotConfigured, false)),
            "main · 3.89° × 2.59° · angle not configured · no rotator"
        );
        assert_eq!(
            bar_text(&TrainFrame::FieldUnknown {
                train: "main".to_string(),
                why: html! {},
            }),
            "main · field not known"
        );
        assert_eq!(bar_text(&TrainFrame::NoTrain), "no imaging train");
    }

    #[test]
    fn the_move_reads_in_arcminutes_each_way() {
        let text = |east, north| {
            move_text(&Move {
                east,
                north,
                ..Move::default()
            })
        };
        assert_eq!(text(0.0, 0.0), "the saved centre");
        assert_eq!(text(0.04, -0.04), "the saved centre");
        assert_eq!(text(59.9607, 0.0), "moved 60.0′ east");
        assert_eq!(text(-3.0, -4.5), "moved 3.0′ west and 4.5′ south");
        assert_eq!(text(0.0, 12.25), "moved 12.2′ north");
    }

    #[test]
    fn the_frames_line_counts_the_frames_and_the_field_they_keep() {
        let view = view();
        let saved = view.saved_centre();
        let line = |centre, stored: &Stored| frames_line(&view, centre, &Layout::Single, stored);
        assert_eq!(line(saved, &single(0)), None);
        assert_eq!(
            line(saved, &single(1)).unwrap(),
            "1 frame taken · the new field keeps 100 % of the saved one"
        );
        let (folded, _) = view
            .fold(&Move {
                dx: -75.0,
                ..Move::default()
            })
            .unwrap();
        let moved = view.reached(&folded).unwrap();
        assert_eq!(
            line(moved, &single(62)).unwrap(),
            "62 frames taken · the new field keeps 70 % of the saved one"
        );
        let refused = Stored::read("m-31", Err(TargetsError::Tool("refused".to_string())));
        assert_eq!(
            line(moved, &refused).unwrap(),
            "The target's frames cannot be read: refused"
        );
        let no_frame = View {
            frame: None,
            ..view.clone()
        };
        assert_eq!(
            frames_line(&no_frame, moved, &Layout::Single, &single(62)).unwrap(),
            "62 frames taken"
        );
    }

    // --- the handlers --------------------------------------------------------------

    /// M 31 at RA 0.7 h, Dec 41.25°, with 62 frames counted against one
    /// goal.
    fn stored_target() -> Value {
        json!({
            "slug": "m-31",
            "display_name": "M 31",
            "active": false,
            "coord": { "ra_hours": 0.7, "dec_degrees": 41.25 },
            "goals": [{ "filter": "L", "binning": "1x1", "exposure_duration": "1m",
                        "desired_count": 100 }],
            "progress": [{ "filter": "L", "binning": "1x1", "exposure_duration": "1m",
                           "desired_count": 100, "good": 60, "total": 62 }],
            "light_frames": 62
        })
    }

    /// M 31 as rp stores it: its goals counting `counted` frames, and
    /// `light` under its slug or its panels'.
    fn stored(counted: u64, light: LightFrames) -> Stored {
        Stored {
            slug: "m-31".to_string(),
            frames: Frames::Count(counted),
            light,
            goals: None,
        }
    }

    /// M 31 a single frame with `count` Light frames, its goals counting
    /// each.
    fn single(count: u64) -> Stored {
        stored(count, LightFrames::Single(count))
    }

    /// M 31 a mosaic whose panels have `frames`, by number, its goals
    /// counting each.
    fn mosaic_of(anchor: Option<u16>, frames: &[(u16, u64)]) -> Stored {
        stored(
            frames.iter().map(|(_, count)| count).sum(),
            LightFrames::Panels {
                frames: frames.to_vec(),
                anchor,
            },
        )
    }

    /// [`stored_target`] as the mosaic `grid`, each panel of `framed` with
    /// its Light frames and the others with none.
    fn stored_mosaic(grid: &Grid, framed: &[(u16, u64)]) -> Value {
        let mut target = stored_target();
        target["mosaic"] = json!(grid.block("main"));
        target["panels"] = grid
            .numbers
            .iter()
            .map(|number| {
                let frames = framed.iter().find(|(n, _)| n == number).map_or(0, |f| f.1);
                json!({ "number": number, "light_frames": frames, "progress": [] })
            })
            .collect();
        target.as_object_mut().unwrap().remove("light_frames");
        target
    }

    fn context(field: Value, default_angle: Value) -> Value {
        json!({
            "filters": [],
            "trains": [
                { "train_id": "main", "purpose": "imaging",
                  "default_position_angle_degrees": default_angle,
                  "rotator_id": null, "field_of_view_degrees": field }
            ]
        })
    }

    fn rig2_field() -> Value {
        json!({ "width": 3.8924, "height": 2.5949 })
    }

    fn reads(context: Value) -> MockTargetsClient {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_get_target()
            .returning(|_| Ok(stored_target()));
        targets
            .expect_target_context()
            .returning(move || Ok(context.clone()));
        targets
    }

    fn survey(result: Result<SurveyFrame, SurveyError>) -> Arc<MockSurveyCamera> {
        let mut camera = MockSurveyCamera::new();
        camera
            .expect_frame()
            .withf(|centre, field| {
                *centre == SkyPoint::from_hours(0.7, 41.25) && *field == FrameField::Own
            })
            .return_once(move |_, _| result);
        Arc::new(camera)
    }

    fn survey_frame() -> SurveyFrame {
        SurveyFrame {
            width_px: 1200,
            height_px: 800,
            planes: Planes::Grey,
            pixels: (0..960_000).collect(),
            arcsec_per_px_x: 48.0,
            arcsec_per_px_y: 48.0,
            survey: None,
        }
    }

    fn state(targets: MockTargetsClient, survey: Option<Arc<MockSurveyCamera>>) -> AppState {
        let mut state = AppState::with_rp_api(Arc::new(crate::rp_client::MockRpApi::new()))
            .with_targets_client(Arc::new(targets));
        if let Some(survey) = survey {
            state = state.with_survey_camera(survey);
        }
        state
    }

    async fn body_of(response: Response) -> String {
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    /// The framing view's page.
    async fn page(targets: MockTargetsClient, survey: Option<Arc<MockSurveyCamera>>) -> String {
        body_of(framing_view(State(state(targets, survey)), Path("m-31".to_string())).await).await
    }

    /// The view the page loads.
    async fn drawn(targets: MockTargetsClient, survey: Option<Arc<MockSurveyCamera>>) -> String {
        body_of(
            framing_view_fragment(State(state(targets, survey)), Path("m-31".to_string())).await,
        )
        .await
    }

    /// A survey camera any frame asked of fails the test.
    fn untouched_survey() -> Arc<MockSurveyCamera> {
        let mut camera = MockSurveyCamera::new();
        camera.expect_frame().never();
        Arc::new(camera)
    }

    /// The Retry that asks for the view again in place of the one shown.
    const RETRY: &str = r##"<button class="link framing-retry" type="button" hx-get="/targets/m-31/frame/view" hx-target="#framing" hx-swap="outerHTML">Retry</button>"##;

    #[tokio::test]
    async fn the_framing_views_page_answers_without_a_survey_frame_and_loads_its_view() {
        let html = page(
            reads(context(rig2_field(), json!(351.5))),
            Some(untouched_survey()),
        )
        .await;
        assert!(!html.contains("nav-tabs"), "{html}");
        assert!(
            html.contains(r#"<script src="/assets/framing.js" defer></script>"#),
            "{html}"
        );
        assert!(
            html.contains("<title>rusty-photon · framing M 31</title>"),
            "{html}"
        );
        assert!(
            html.contains(
                r#"<div class="framing-view awaiting" id="framing" hx-get="/targets/m-31/frame/view" hx-trigger="load" hx-swap="outerHTML">"#
            ),
            "{html}"
        );
        // A request the connection loses leaves the placeholder showing why,
        // with Retry (the stylesheet shows it once no request is out).
        assert!(
            html.contains(
                r##"<p class="load-failed">The connection ended before the view arrived. <button class="link framing-retry" type="button" hx-get="/targets/m-31/frame/view" hx-target="#framing" hx-swap="outerHTML">Retry</button></p>"##
            ),
            "{html}"
        );
        assert!(
            html.contains(r#"<span class="framing-target">M 31</span>"#),
            "{html}"
        );
        assert!(
            html.contains(
                r#"<span class="framing-train">main · 3.89° × 2.59° · 351.5° · no rotator</span>"#
            ),
            "{html}"
        );
        assert!(
            html.contains(r#"<a class="framing-cancel" href="/targets/m-31" data-up>Cancel</a>"#),
            "{html}"
        );
        // There is no view to apply yet.
        assert!(
            html.contains(r#"<button class="framing-apply" type="button" disabled>Apply</button>"#),
            "{html}"
        );
        assert!(!html.contains("<form"), "{html}");
        assert!(!html.contains("framing-stage"), "{html}");
        assert!(
            html.contains(
                r#"<div class="framing-loading"><div class="load-waiting"><span class="spinner" aria-hidden="true"></span><p>Taking the survey image… A target's first survey frame takes up to two minutes.</p></div>"#
            ),
            "{html}"
        );
    }

    #[tokio::test]
    async fn the_framing_views_page_names_no_train_while_rps_configuration_does_not_read() {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_get_target()
            .returning(|_| Ok(stored_target()));
        targets
            .expect_target_context()
            .returning(|| Err(TargetsError::Unavailable("connection reset".to_string())));
        let html = page(targets, Some(untouched_survey())).await;
        assert!(
            html.contains(r#"<span class="framing-target">M 31</span>"#),
            "{html}"
        );
        assert!(!html.contains("framing-train"), "{html}");
        assert!(
            html.contains(r#"hx-get="/targets/m-31/frame/view" hx-trigger="load""#),
            "{html}"
        );
    }

    #[tokio::test]
    async fn the_framing_view_draws_the_frame_on_the_survey_image() {
        let html = drawn(
            reads(context(rig2_field(), json!(351.5))),
            Some(survey(Ok(survey_frame()))),
        )
        .await;
        // The view, in the placeholder's place, and loading nothing more.
        assert!(
            html.starts_with(
                r##"<title>rusty-photon · framing M 31</title><div class="framing-view" id="framing"><form class="framing" id="framing-form" hx-post="/targets/m-31/frame" hx-target="#framing-banner" hx-swap="innerHTML" hx-disabled-elt="find button.framing-apply" hx-disinherit="hx-disabled-elt">"##
            ),
            "{html}"
        );
        assert!(!html.contains(r#"hx-trigger="load""#), "{html}");
        assert!(
            html.contains(r#"<span class="framing-target">M 31</span>"#),
            "{html}"
        );
        assert!(
            html.contains(
                r#"<span class="framing-train">main · 3.89° × 2.59° · 351.5° · no rotator</span>"#
            ),
            "{html}"
        );
        assert!(
            html.contains(r#"<a class="framing-cancel" href="/targets/m-31" data-up>Cancel</a>"#),
            "{html}"
        );
        assert!(
            html.contains(
                r#"<button class="framing-apply" type="submit">Apply</button></div><p class="framing-wait"><span class="spinner" aria-hidden="true"></span>Waiting for the frame in progress…</p></header>"#
            ),
            "{html}"
        );
        // A drag, a nudge, a press of a handle, or a change of the overlap
        // asks for the readout.
        assert!(
            html.contains(
                r##"hx-get="/targets/m-31/frame/readout" hx-trigger="readout, change from:#framing-mosaic-controls" hx-include="#framing-form" hx-target="#framing-live" hx-swap="outerHTML" hx-sync="this:queue last""##
            ),
            "{html}"
        );
        // Three diagonals of the 3.8924° × 2.5949° frame on the 16° × 10.7°
        // image, the image defined once and drawn by reference.
        let view_box = r#"viewBox="73.72 49.15 1052.56 701.71""#;
        assert_eq!(html.matches(view_box).count(), 1, "{html}");
        assert!(
            html.contains(
                r#"<defs><g id="framing-image"><image class="survey-image" href="data:image/png;base64,iVBOR"#
            ),
            "{html}"
        );
        assert!(
            html.contains(r##"<use href="#framing-image"></use>"##),
            "{html}"
        );
        assert!(
            html.contains(r#"<g class="framing-saved"><polygon class="frame saved" "#),
            "{html}"
        );
        assert!(html.contains(r#"<polygon class="frame" "#), "{html}");
        // A single frame's grid is blank, and its overlap, which a + grows it
        // at, 15 %; no choice in the bar makes it a mosaic.
        assert!(
            html.contains(
                r#"<div class="framing-mosaic-controls" id="framing-mosaic-controls"><div class="framing-grid" id="framing-grid" title="Columns × rows: the + and − on the frame's sides add and remove them"><input type="hidden" name="grid" value=""></div><label>Overlap <select name="overlap">"#
            ),
            "{html}"
        );
        assert!(
            html.contains(r#"<option value="15" selected>15 %</option>"#),
            "{html}"
        );
        assert!(!html.contains(r#"type="radio""#), "{html}");
        // The frame carries its handles: a + on each side.
        assert_eq!(
            html.matches(r#"<g class="handle add""#).count(),
            4,
            "{html}"
        );
        assert!(!html.contains(r#"<g class="handle remove""#), "{html}");
        assert!(!html.contains("saved_grid"), "{html}");
        assert!(html.contains(r#"data-arcsec-per-px="48.000""#), "{html}");
        assert!(
            html.contains("RA 0.7000 h · Dec +41.250° · the saved centre"),
            "{html}"
        );
        assert!(
            html.contains("62 frames taken · the new field keeps 100 % of the saved one"),
            "{html}"
        );
        let form = hidden_inputs(&html);
        assert_eq!(parse_form(&form).unwrap(), (view(), Move::default()));
    }

    #[tokio::test]
    async fn without_a_survey_camera_the_view_frames_on_the_plain_field() {
        let html = drawn(reads(context(rig2_field(), json!(351.5))), None).await;
        assert!(html.contains(r#"<rect class="plain-field""#), "{html}");
        // The plain field is three frame diagonals wide: the whole of it.
        assert!(
            html.contains(r#"viewBox="0.00 0.00 1200.00 800.00""#),
            "{html}"
        );
        assert!(html.contains("No survey camera is configured"), "{html}");
        assert!(!html.contains("framing-retry"), "{html}");
        assert!(html.contains(r#"<polygon class="frame" "#), "{html}");
    }

    #[tokio::test]
    async fn a_failed_survey_frame_frames_on_the_plain_field_with_retry() {
        let html = drawn(
            reads(context(rig2_field(), json!(351.5))),
            Some(survey(Err(SurveyError::Unreachable(
                "connection refused".to_string(),
            )))),
        )
        .await;
        assert!(html.contains(r#"<rect class="plain-field""#), "{html}");
        assert!(
            html.contains("the survey camera is unreachable: connection refused"),
            "{html}"
        );
        assert!(html.contains(RETRY), "{html}");
    }

    #[tokio::test]
    async fn a_train_whose_field_is_unknown_frames_the_centre_as_a_cross() {
        let mut targets = reads(context(Value::Null, json!(351.5)));
        targets
            .expect_train_info()
            .returning(|_| Ok(json!({ "train_id": "main", "focal_length_mm": 530.0 })));
        let html = drawn(targets, Some(survey(Ok(survey_frame())))).await;
        assert!(!html.contains("<polygon"), "{html}");
        assert!(html.contains(r#"<g class="centre-cross saved""#), "{html}");
        assert!(
            html.contains(r#"<g class="centre-cross" data-x="600.00" data-y="400.00">"#),
            "{html}"
        );
        assert!(html.contains("main · field not known"), "{html}");
        assert!(
            html.contains(": the target's centre is drawn as a cross"),
            "{html}"
        );
        // Three diagonals of no frame: the whole image.
        assert!(
            html.contains(r#"viewBox="0.00 0.00 1200.00 800.00""#),
            "{html}"
        );
        assert!(html.contains(">62 frames taken<"), "{html}");
    }

    #[tokio::test]
    async fn a_view_without_a_frame_has_no_grid_or_overlap_in_its_bar() {
        let mut targets = reads(context(Value::Null, json!(351.5)));
        targets
            .expect_train_info()
            .returning(|_| Ok(json!({ "train_id": "main", "focal_length_mm": 530.0 })));
        let html = drawn(targets, Some(survey(Ok(survey_frame())))).await;
        assert!(html.contains(r#"hx-trigger="readout""#), "{html}");
        assert!(!html.contains("framing-mosaic-controls"), "{html}");
        assert!(!html.contains(r#"name="grid""#), "{html}");
        assert!(!html.contains(r#"name="overlap""#), "{html}");
    }

    #[tokio::test]
    async fn a_camera_whose_angle_is_not_configured_moves_a_dashed_north_up_frame() {
        let html = drawn(
            reads(context(rig2_field(), Value::Null)),
            Some(survey(Ok(survey_frame()))),
        )
        .await;
        assert!(html.contains(r#"<polygon class="frame dashed" "#), "{html}");
        assert!(html.contains(r#"data-angle="0.0""#), "{html}");
        assert!(!html.contains(r#"name="angle""#), "{html}");
        assert!(html.contains("angle not configured"), "{html}");
    }

    fn unknown_target() -> MockTargetsClient {
        let mut targets = MockTargetsClient::new();
        targets.expect_get_target().returning(|_| {
            Err(TargetsError::Tool(
                "no target with slug \"m-31\"".to_string(),
            ))
        });
        targets
    }

    /// What the view says in its place when rp's facts cannot be read.
    const PROBLEM: &str = r#"<div class="framing-view" id="framing"><div class="card framing-problem"><div class="banner error"><span class="dot"></span><span>The framing view cannot be drawn: no target with slug &quot;m-31&quot;</span></div><p>"#;

    #[tokio::test]
    async fn the_page_of_an_unreadable_target_says_so_with_retry_and_no_apply() {
        let html = page(unknown_target(), Some(untouched_survey())).await;
        assert!(
            html.contains(r#"<script src="/assets/framing.js" defer></script>"#),
            "{html}"
        );
        assert!(html.contains(PROBLEM), "{html}");
        assert!(html.contains(RETRY), "{html}");
        assert!(
            html.contains(r#"<a href="/targets/m-31" data-up>Back to the review page</a>"#),
            "{html}"
        );
        assert!(!html.contains("Apply"), "{html}");
        assert!(!html.contains(r#"hx-trigger="load""#), "{html}");
    }

    #[tokio::test]
    async fn the_view_of_an_unreadable_target_says_so_in_its_place_with_retry() {
        let html = drawn(unknown_target(), Some(untouched_survey())).await;
        assert!(html.starts_with(PROBLEM), "{html}");
        assert!(html.contains(RETRY), "{html}");
        assert!(!html.contains("Apply"), "{html}");
    }

    async fn readout(targets: MockTargetsClient, form: Vec<(String, String)>) -> Response {
        framing_readout(
            State(state(targets, None)),
            Path("m-31".to_string()),
            Query(form),
        )
        .await
    }

    #[tokio::test]
    async fn the_readout_folds_the_drag_and_redraws_the_frame_at_the_new_centre() {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_get_target()
            .returning(|_| Ok(stored_target()));
        let form = one_frame(&Move {
            dx: -75.0,
            ..Move::default()
        });
        let html = body_of(readout(targets, form).await).await;
        assert!(
            html.starts_with(r#"<div class="framing-live" id="framing-live">"#),
            "{html}"
        );
        // The answer's move, read with the view the page keeps.
        let mut form = pairs(&view(), &Move::default());
        form.extend(hidden_inputs(&html));
        let (view, mv) = parse_form(&form).unwrap();
        assert!(close(mv.east, arcmin(75.0), 1e-9), "{mv:?}");
        assert!(close(mv.north, 0.0, 1e-9), "{mv:?}");
        assert_eq!((mv.dx, mv.dy), (0.0, 0.0));
        let centre = view.centre(&mv).unwrap();
        assert!(
            html.contains(&format!(
                "RA {:.4} h · Dec {:+.3}° · moved 60.0′ east",
                centre.ra_deg / 15.0,
                centre.dec_deg
            )),
            "{html}"
        );
        assert!(
            html.contains("62 frames taken · the new field keeps 70 % of the saved one"),
            "{html}"
        );
        let points = sky::frame_points(&view.projection, centre, field(), 351.5).unwrap();
        assert!(html.contains(&format!(r#"points="{points}""#)), "{html}");
    }

    #[tokio::test]
    async fn a_readout_whose_frames_cannot_be_read_still_answers_the_move() {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_get_target()
            .returning(|_| Err(TargetsError::Unavailable("connection reset".to_string())));
        let form = one_frame(&Move {
            dy: 75.0,
            ..Move::default()
        });
        let html = body_of(readout(targets, form).await).await;
        assert!(html.contains("moved 60.0′ south"), "{html}");
        assert!(
            html.contains("The target's frames cannot be read: rp's target tools are unavailable: connection reset"),
            "{html}"
        );
    }

    #[tokio::test]
    async fn a_readout_of_a_form_the_bff_cannot_read_is_a_bad_request() {
        let mut form = pairs(&view(), &Move::default());
        form.retain(|(name, _)| name != "ra_hours");
        let response = readout(MockTargetsClient::new(), form).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(body_of(response).await, "ra_hours is missing");
    }

    // --- the zoom -----------------------------------------------------------------

    #[tokio::test]
    async fn the_view_offers_the_zoom_beside_an_empty_zoom_outside_the_drawing() {
        let html = drawn(
            reads(context(rig2_field(), json!(351.5))),
            Some(survey(Ok(survey_frame()))),
        )
        .await;
        let (bar, live) = html
            .split_once(r#"<div class="framing-live" id="framing-live">"#)
            .unwrap();
        assert!(
            bar.contains(
                r#"<div class="framing-zoom"><button type="button" data-zoom="out" aria-label="Zoom out" title="Zoom out (−)">−</button><button type="button" data-zoom="in" aria-label="Zoom in" title="Zoom in (+)">+</button><button type="button" data-zoom="fit" title="The whole view">Fit</button><div id="framing-zoom-field" hidden><input type="hidden" name="zoom" value=""></div></div>"#
            ),
            "{html}"
        );
        assert!(!live.contains(r#"name="zoom""#), "{html}");
        // The drawing opens on the single frame's view, which Fit returns to,
        // and zooms to an eighth of it.
        assert!(
            live.contains(
                r#"viewBox="73.72 49.15 1052.56 701.71" data-fit="73.72 49.15 1052.56 701.71" data-widest="-1800.00 -1200.00 4800.00 3200.00" data-min-width="131.57""#
            ),
            "{html}"
        );
    }

    #[test]
    fn a_zoom_reads_as_the_view_it_names_and_blank_as_none() {
        assert_eq!(parse_zoom(&with(&[])).unwrap(), None);
        assert_eq!(parse_zoom(&with(&[("zoom", " ")])).unwrap(), None);
        assert_eq!(
            parse_zoom(&with(&[("zoom", "500 300.5 200 133.33")])).unwrap(),
            Some(ViewBox {
                x: 500.0,
                y: 300.5,
                width: 200.0,
                height: 133.33,
            })
        );
        for garbled in [
            "wide",
            "1 2 3",
            "1 2 3 4 5",
            "1 2 0 4",
            "1 2 3 -4",
            "1 NaN 3 4",
        ] {
            assert_eq!(
                parse_zoom(&with(&[("zoom", garbled)])).unwrap_err(),
                format!("zoom is not a view of the image: {garbled:?}")
            );
        }
    }

    /// The readout of `form`, with nothing to count.
    async fn readout_of(form: Vec<(String, String)>) -> String {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_get_target()
            .returning(|_| Ok(stored_target()));
        body_of(readout(targets, form).await).await
    }

    #[tokio::test]
    async fn the_readout_draws_through_the_zoom_the_form_carries() {
        let mut form = with(&[("zoom", "500 300 200 133.33")]);
        form.push(("dx".to_string(), "-30".to_string()));
        let html = readout_of(form).await;
        assert!(
            html.contains(
                r#"viewBox="500.00 300.00 200.00 133.33" data-fit="73.72 49.15 1052.56 701.71" data-widest="-1800.00 -1200.00 4800.00 3200.00" data-min-width="131.57""#
            ),
            "{html}"
        );
        // The compass and the scale bar in the zoom's corners, sized to it:
        // a degree is 75 of its 200 pixels.
        assert!(
            html.contains(r#"<g transform="translate(500.00 300.00)"><g class="compass">"#),
            "{html}"
        );
        assert!(
            html.contains(r#"<g class="scale-bar" data-length-px="75.00">"#),
            "{html}"
        );
        // The drag is folded as at any zoom: 30 pixels at 48″.
        assert!(html.contains("moved 24.0′ east"), "{html}");
        // The zoom stays the form's: the answer carries none.
        assert!(!html.contains(r#"name="zoom""#), "{html}");
    }

    #[tokio::test]
    async fn a_readout_without_a_zoom_draws_the_framings_own_view() {
        let html = readout_of(with(&[("zoom", "")])).await;
        assert!(
            html.contains(
                r#"viewBox="73.72 49.15 1052.56 701.71" data-fit="73.72 49.15 1052.56 701.71""#
            ),
            "{html}"
        );
        assert!(
            html.contains(r#"<g transform="translate(73.72 49.15)"><g class="compass">"#),
            "{html}"
        );
    }

    #[tokio::test]
    async fn a_zoom_within_a_single_frames_view_is_drawn_as_asked_in_a_mosaics() {
        let html = readout_of(with(&[
            ("grid", "2x2"),
            ("overlap", "20"),
            ("zoom", "500 300 200 133.33"),
        ]))
        .await;
        assert!(
            html.contains(
                r#"viewBox="500.00 300.00 200.00 133.33" data-fit="0.00 0.00 1200.00 800.00" data-widest="-1800.00 -1200.00 4800.00 3200.00" data-min-width="150.00""#
            ),
            "{html}"
        );
    }

    #[tokio::test]
    async fn a_zoom_past_the_image_within_the_widest_view_is_drawn_as_asked() {
        let html = readout_of(with(&[("zoom", "1050 720 200 133.33")])).await;
        let single = view().view_box(&Layout::Single);
        assert!(
            html.contains(&format!(
                r#"viewBox="1050.00 720.00 200.00 133.33" data-fit="{single}""#
            )),
            "{html}"
        );
        let html = readout_of(with(&[("zoom", "-600 -400 2400 1600")])).await;
        assert!(
            html.contains(r#"viewBox="-600.00 -400.00 2400.00 1600.00""#),
            "{html}"
        );
    }

    #[tokio::test]
    async fn a_zoom_beyond_the_widest_view_is_moved_inside_it() {
        let html = readout_of(with(&[("zoom", "2900 1950 200 133.33")])).await;
        let height = 200.0 * 800.0 / 1200.0;
        let inside = ViewBox {
            x: 3000.0 - 200.0,
            y: 2000.0 - height,
            width: 200.0,
            height,
        };
        assert!(html.contains(&format!(r#"viewBox="{inside}""#)), "{html}");
        // And none wider than it.
        let html = readout_of(with(&[("zoom", "-5000 -4000 9600 6400")])).await;
        assert!(
            html.contains(r#"viewBox="-1800.00 -1200.00 4800.00 3200.00""#),
            "{html}"
        );
    }

    #[tokio::test]
    async fn a_readout_of_a_zoom_it_cannot_read_is_a_bad_request() {
        let response = readout(MockTargetsClient::new(), with(&[("zoom", "500 300 wide")])).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            body_of(response).await,
            r#"zoom is not a view of the image: "500 300 wide""#
        );
    }

    async fn apply(targets: MockTargetsClient, form: Vec<(String, String)>) -> Response {
        apply_framing(
            State(state(targets, None)),
            Path("m-31".to_string()),
            Form(form),
        )
        .await
    }

    #[tokio::test]
    async fn apply_without_the_script_saves_the_saved_centre_unchanged() {
        // The view as rendered, no drag: the form Apply posts, Overlap's
        // choice among it.
        let page = drawn(
            reads(context(rig2_field(), json!(351.5))),
            Some(survey(Ok(survey_frame()))),
        )
        .await;
        let mut targets = MockTargetsClient::new();
        targets
            .expect_update_target()
            .withf(|slug, fields| {
                slug == "m-31"
                    && fields.len() == 2
                    && fields.get("ra_hours") == Some(&json!(0.7))
                    && fields.get("dec_degrees") == Some(&json!(41.25))
            })
            .times(1)
            .returning(|_, _| Ok(()));
        let mut form = hidden_inputs(&page);
        form.push(("overlap".to_string(), "15".to_string()));
        let response = apply(targets, form).await;
        assert_eq!(
            response.headers().get("HX-Trigger").unwrap(),
            r#"{"nav-up":{"target":"body","value":"/targets/m-31"}}"#
        );
    }

    #[tokio::test]
    async fn apply_sends_the_centre_the_drag_reached_and_nothing_else() {
        let dragged = Move {
            east: 12.0,
            north: 0.0,
            dx: -75.0,
            dy: 40.0,
        };
        // The centre the readout would fold the drag into.
        let (folded, _) = view().fold(&dragged).unwrap();
        let (ra_hours, dec_degrees) = view().stored_centre(&folded).unwrap();
        let mut targets = MockTargetsClient::new();
        targets
            .expect_update_target()
            .withf(move |slug, fields| {
                let mut keys: Vec<&str> = fields.keys().map(String::as_str).collect();
                keys.sort_unstable();
                let near = |name: &str, expected: f64| {
                    fields
                        .get(name)
                        .and_then(Value::as_f64)
                        .is_some_and(|sent| (sent - expected).abs() < 1e-12)
                };
                slug == "m-31"
                    && keys == ["dec_degrees", "ra_hours"]
                    && near("ra_hours", ra_hours)
                    && near("dec_degrees", dec_degrees)
            })
            .times(1)
            .returning(|_, _| Ok(()));
        let response = apply(targets, one_frame(&dragged)).await;
        assert_eq!(
            response.headers().get("HX-Trigger").unwrap(),
            r#"{"nav-up":{"target":"body","value":"/targets/m-31"}}"#
        );
    }

    #[tokio::test]
    async fn a_saved_framings_address_beyond_ascii_rides_the_header_percent_encoded() {
        let mut targets = MockTargetsClient::new();
        targets.expect_update_target().returning(|_, _| Ok(()));
        let response = apply_framing(
            State(state(targets, None)),
            Path("m-31\u{e9}".to_string()),
            Form(one_frame(&Move::default())),
        )
        .await;
        assert_eq!(
            response.headers()["HX-Trigger"],
            r#"{"nav-up":{"target":"body","value":"/targets/m-31%C3%A9"}}"#
        );
        assert_eq!(response.headers()["HX-Reswap"], "none");
    }

    #[tokio::test]
    async fn a_refused_apply_answers_rps_message_and_returns_nowhere() {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_update_target()
            .returning(|_, _| Err(TargetsError::Tool("dec_degrees out of range".to_string())));
        let response = apply(
            targets,
            one_frame(&Move {
                north: 30.0,
                ..Move::default()
            }),
        )
        .await;
        assert!(response.headers().get("HX-Trigger").is_none());
        let html = body_of(response).await;
        assert_eq!(
            html,
            r#"<div class="banner error"><span class="dot"></span><span>rp refused the framing: dec_degrees out of range</span></div>"#
        );
    }

    #[tokio::test]
    async fn an_apply_rp_cannot_take_says_why() {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_update_target()
            .returning(|_, _| Err(TargetsError::Unavailable("connection refused".to_string())));
        let html = body_of(apply(targets, one_frame(&Move::default())).await).await;
        assert!(
            html.contains("rp's target tools are unavailable: connection refused"),
            "{html}"
        );
    }

    #[tokio::test]
    async fn an_apply_of_a_form_the_bff_cannot_read_writes_nothing() {
        // No expect_update_target: a write would panic the mock.
        let mut form = one_frame(&Move::default());
        form.push(("dy".to_string(), "down".to_string()));
        let html = body_of(apply(MockTargetsClient::new(), form).await).await;
        assert!(
            html.contains("The framing cannot be read: dy is not a number: &quot;down&quot;"),
            "{html}"
        );
    }

    // --- a mosaic ----------------------------------------------------------------

    /// A grid without an anchor panel, its cells numbered 1, 2, … .
    fn grid(columns: u8, rows: u8, overlap_percent: u8) -> Grid {
        Grid::of(&Mosaic {
            train_id: "main".to_string(),
            columns,
            rows,
            overlap_percent,
            numbers: None,
            anchor: None,
        })
    }

    /// A grid at 15 % round the anchor panel `anchor`, its cells numbered
    /// `numbers`.
    fn round(anchor: u16, (columns, rows): (u8, u8), numbers: &[u16]) -> Grid {
        Grid {
            numbers: numbers.to_vec(),
            anchor: Some(anchor),
            ..grid(columns, rows, 15)
        }
    }

    /// `view()` as a 2 × 2 mosaic at 15 % is saved.
    fn mosaic_view() -> View {
        View {
            saved_layout: Layout::Mosaic(grid(2, 2, 15)),
            ..view()
        }
    }

    /// `view()`'s form asking for a single frame after `mv`.
    fn one_frame(mv: &Move) -> Vec<(String, String)> {
        let mut form = pairs(&view(), mv);
        form.extend(asking_for_one_frame());
        form
    }

    /// `view()`'s form, asking for a single frame, with `fields`. A `grid`
    /// among them is one without an anchor panel, its cells numbered 1, 2, …,
    /// unless `fields` say otherwise.
    fn with(fields: &[(&str, &str)]) -> Vec<(String, String)> {
        let mut form = one_frame(&Move::default());
        let sides = fields.iter().find(|(name, _)| *name == "grid");
        if let Some((columns, rows)) = sides.and_then(|(_, sides)| sides.split_once('x')) {
            let grid = grid(columns.parse().unwrap(), rows.parse().unwrap(), 15);
            let numbers: Vec<String> = grid.numbers.iter().map(u16::to_string).collect();
            form.push(("numbers".to_string(), numbers.join(" ")));
            form.push(("anchor".to_string(), String::new()));
        }
        form.extend(
            fields
                .iter()
                .map(|(name, value)| ((*name).to_string(), (*value).to_string())),
        );
        form
    }

    /// The fields that ask for the mosaic of `grid`, as the bar carries them.
    fn asking_for(grid: &Grid) -> Vec<(String, String)> {
        let mut fields = hidden_inputs(&grid_inputs(grid, &ASKED_GRID).into_string());
        fields.push(("overlap".to_string(), grid.overlap_percent.to_string()));
        fields
    }

    /// The fields that ask for a single frame, as the bar carries them:
    /// a blank `grid`, and **Overlap** at 15 %.
    fn asking_for_one_frame() -> [(String, String); 2] {
        [("grid", ""), ("overlap", "15")].map(|(name, value)| (name.to_string(), value.to_string()))
    }

    #[test]
    fn the_form_carries_a_saved_mosaic_back_unchanged() {
        let form = pairs(&mosaic_view(), &Move::default());
        assert!(form.contains(&("saved_grid".to_string(), "2x2".to_string())));
        assert!(form.contains(&("saved_overlap".to_string(), "15".to_string())));
        assert!(form.contains(&("saved_numbers".to_string(), "1 2 3 4".to_string())));
        assert!(form.contains(&("saved_anchor".to_string(), String::new())));
        assert_eq!(parse_form(&form).unwrap().0, mosaic_view());
        // Its panels' numbers and its anchor panel among it.
        let grown = View {
            saved_layout: Layout::Mosaic(round(1, (3, 1), &[3, 1, 2])),
            ..view()
        };
        let form = pairs(&grown, &Move::default());
        assert!(form.contains(&("saved_numbers".to_string(), "3 1 2".to_string())));
        assert!(form.contains(&("saved_anchor".to_string(), "1".to_string())));
        assert_eq!(parse_form(&form).unwrap().0, grown);
    }

    #[test]
    fn the_bar_carries_a_grids_numbers_and_anchor_panel_back_unchanged() {
        for asked in [grid(3, 2, 20), round(1, (3, 1), &[3, 1, 2])] {
            let mut form = pairs(&view(), &Move::default());
            form.extend(asking_for(&asked));
            assert_eq!(parse_layout(&form, &view()).unwrap(), Layout::Mosaic(asked));
        }
    }

    /// Counted afresh, a grid's panels could take each other's frames, so a
    /// form that does not carry its numbers whole is refused, never filled
    /// in.
    #[test]
    fn a_grid_the_form_does_not_carry_whole_names_what_is_missing_or_wrong() {
        let refused = |changed: Option<(&str, &str)>, left_out: &str| {
            let mut form = pairs(&view(), &Move::default());
            form.extend(asking_for(&round(1, (2, 1), &[1, 2])));
            form.retain(|(name, _)| name != left_out);
            form.extend(changed.map(|(name, value)| (name.to_string(), value.to_string())));
            parse_layout(&form, &view()).unwrap_err()
        };
        assert_eq!(refused(None, "numbers"), "numbers is missing");
        assert_eq!(refused(None, "anchor"), "anchor is missing");
        assert_eq!(
            refused(Some(("numbers", "1 two")), ""),
            r#"numbers is not panel numbers: "1 two""#
        );
        assert_eq!(
            refused(Some(("anchor", "first")), ""),
            r#"anchor is not a panel number: "first""#
        );
        for (numbers, why) in [
            ("1", "got 1"),
            ("1 1", "1 is there twice"),
            ("0 1", "got 0"),
        ] {
            let message = refused(Some(("numbers", numbers)), "");
            assert!(message.starts_with("the mosaic's numbers: "), "{message}");
            assert!(message.ends_with(why), "{message}");
        }
        assert!(refused(Some(("anchor", "3")), "").starts_with("the mosaic's anchor: "));
        // So is the grid the target is saved as.
        let mut form = pairs(&mosaic_view(), &Move::default());
        form.retain(|(name, _)| name != "saved_numbers");
        assert_eq!(parse_form(&form).unwrap_err(), "saved_numbers is missing");
        let mut form = pairs(&mosaic_view(), &Move::default());
        form.push(("saved_numbers".to_string(), "1 2".to_string()));
        assert!(parse_form(&form)
            .unwrap_err()
            .starts_with("the mosaic's numbers: "));
    }

    #[test]
    fn a_blank_grid_asks_for_a_single_frame_and_a_grid_for_its_mosaic() {
        for view in [view(), mosaic_view()] {
            assert_eq!(
                parse_layout(&with(&[]), &view).unwrap(),
                Layout::Single,
                "{view:?}"
            );
            let mosaic = with(&[("grid", "3x2"), ("overlap", "20")]);
            assert_eq!(
                parse_layout(&mosaic, &view).unwrap(),
                Layout::Mosaic(grid(3, 2, 20)),
                "{view:?}"
            );
        }
    }

    /// Read as a single frame, a form that lost its grid would let a mosaic's
    /// panels go.
    #[test]
    fn a_form_without_its_grid_beside_a_frame_is_refused() {
        for view in [view(), mosaic_view()] {
            let form = pairs(&view, &Move::default());
            assert_eq!(
                parse_layout(&form, &view).unwrap_err(),
                "grid is missing",
                "{view:?}"
            );
        }
    }

    #[test]
    fn a_mosaic_the_form_garbles_or_rp_would_refuse_names_its_field() {
        let view = view();
        let refused = |pairs: &[(&str, &str)]| parse_layout(&with(pairs), &view).unwrap_err();
        assert_eq!(
            refused(&[("grid", "three"), ("overlap", "15")]),
            r#"grid is not columns x rows: "three""#
        );
        assert_eq!(
            refused(&[("grid", "2x2"), ("overlap", "a lot")]),
            r#"overlap is not a whole percentage: "a lot""#
        );
        assert!(
            refused(&[("grid", "9x1"), ("overlap", "15")]).starts_with("the mosaic's columns: ")
        );
        assert!(refused(&[("grid", "1x1"), ("overlap", "15")])
            .starts_with("the mosaic's rows: a 1 × 1 grid is a single frame"));
        assert!(refused(&[("grid", "2x2"), ("overlap", "60")])
            .starts_with("the mosaic's overlap_percent: "));
    }

    #[test]
    fn without_a_frame_the_target_stays_framed_as_it_is_saved() {
        for saved in [view(), mosaic_view()] {
            let no_frame = View {
                frame: None,
                ..saved
            };
            let form = pairs(&no_frame, &Move::default());
            assert_eq!(
                parse_layout(&form, &no_frame).unwrap(),
                no_frame.saved_layout
            );
        }
    }

    #[test]
    fn a_mosaics_bar_opens_on_its_own_grid_and_overlap_whatever_they_are() {
        let view = View {
            saved_layout: Layout::Mosaic(grid(4, 3, 12)),
            ..view()
        };
        let html = mosaic_controls(&view).into_string();
        // The bar names the grid, which the handles shape: no menu of grids.
        assert!(!html.contains(r#"<select name="grid">"#), "{html}");
        assert!(
            html.contains(
                r#"<div class="framing-grid" id="framing-grid" title="Columns × rows: the + and − on the frame's sides add and remove them">4 × 3<input type="hidden" name="grid" value="4x3"><input type="hidden" name="numbers" value="1 2 3 4 5 6 7 8 9 10 11 12"><input type="hidden" name="anchor" value=""></div>"#
            ),
            "{html}"
        );
        let overlaps: Vec<String> = html
            .split(r#"<select name="overlap">"#)
            .nth(1)
            .and_then(|rest| rest.split("</select>").next())
            .unwrap()
            .split("<option value=\"")
            .skip(1)
            .map(|option| option.split('"').next().unwrap().to_string())
            .collect();
        assert_eq!(overlaps, ["10", "12", "15", "20", "25", "30"]);
        assert!(
            html.contains(r#"<option value="12" selected>12 %</option>"#),
            "{html}"
        );
    }

    /// The `points` of each polygon in `html` whose class is `class`, with
    /// its `data-panel`.
    fn panel_polygons(html: &str, class: &str) -> Vec<(String, String)> {
        html.split(&format!(r#"<polygon class="{class}" points=""#))
            .skip(1)
            .map(|rest| {
                let points = rest.split('"').next().unwrap().to_string();
                let panel = rest
                    .split_once(r#"data-panel=""#)
                    .and_then(|(_, rest)| rest.split('"').next())
                    .unwrap()
                    .to_string();
                (panel, points)
            })
            .collect()
    }

    fn pixel_of(view: &View, coord: rp_targets::IcrsCoord) -> Pixel {
        view.projection.pixel(SkyPoint::from(coord)).unwrap()
    }

    #[test]
    fn a_mosaic_is_drawn_as_rps_panels_numbered_from_the_top_left_at_351_5() {
        let view = view();
        let layout = Layout::Mosaic(grid(2, 2, 15));
        let stored = Stored {
            goals: Some(Vec::new()),
            ..single(0)
        };
        let html = live_markup(
            &view,
            &Move::default(),
            &layout,
            None,
            view.saved_centre(),
            &stored,
            Wider::Unasked,
        )
        .into_string();
        // The whole image.
        assert!(
            html.contains(r#"viewBox="0.00 0.00 1200.00 800.00""#),
            "{html}"
        );
        let expected =
            mosaic_panels(&grid(2, 2, 15).block("main"), 0.7, 41.25, field(), 351.5).unwrap();
        let drawn = panel_polygons(&html, "frame panel");
        assert_eq!(drawn.len(), 4, "{html}");
        for ((number, points), panel) in drawn.iter().zip(&expected.panels) {
            assert_eq!(number, &panel.number.to_string());
            let corners: Vec<Pixel> = panel.corners.iter().map(|c| pixel_of(&view, *c)).collect();
            let want: Vec<String> = corners
                .iter()
                .map(|p| format!("{},{}", sky::fmt(p.x), sky::fmt(p.y)))
                .collect();
            assert_eq!(points, &want.join(" "), "panel {number}");
            let centre = pixel_of(&view, panel.centre);
            assert!(
                html.contains(&format!(
                    r#"<text class="panel-number" data-panel="{number}" x="{}" y="{}""#,
                    sky::fmt(centre.x),
                    sky::fmt(centre.y)
                )),
                "panel {number}: {html}"
            );
        }
        // North up, east left: panel 1 is the top-left, panel 2 right of
        // it, panel 3 under it.
        let centre = |n: usize| pixel_of(&view, expected.panels[n - 1].centre);
        assert!(centre(1).x < centre(2).x && centre(1).y < centre(3).y);
        assert!(centre(3).x < centre(4).x && centre(2).y < centre(4).y);
        // The frames drawn stand at the train's angle: at 351.5° each
        // panel's top edge, its long side, rises 8.5° to the left, the
        // panels east of the centre turned one way and those west of it the
        // other, by their difference in right ascension.
        let slopes: Vec<f64> = drawn
            .iter()
            .map(|(_, points)| {
                let corner = |at: usize| -> (f64, f64) {
                    let (x, y) = points.split(' ').nth(at).unwrap().split_once(',').unwrap();
                    (x.parse().unwrap(), y.parse().unwrap())
                };
                let ((x0, y0), (x1, y1)) = (corner(0), corner(1));
                (y1 - y0).atan2(x1 - x0).to_degrees()
            })
            .collect();
        let mean = slopes.iter().sum::<f64>() / 4.0;
        assert!(close(mean, 8.5, 0.1), "{slopes:?}");
    }

    /// The sizes of the panel numbers drawn, in the image's pixels.
    fn number_sizes(html: &str) -> Vec<f64> {
        html.split(r#"<text class="panel-number""#)
            .skip(1)
            .map(|rest| {
                let (_, size) = rest.split_once(r#"font-size=""#).unwrap();
                size.split('"').next().unwrap().parse().unwrap()
            })
            .collect()
    }

    #[test]
    fn a_mosaics_panel_numbers_are_a_third_of_a_panel_and_at_most_a_twelfth_of_the_height_shown() {
        let view = view();
        let layout = Layout::Mosaic(grid(2, 2, 15));
        let stored = Stored {
            goals: Some(Vec::new()),
            ..single(0)
        };
        let drawn = |zoom| {
            live_markup(
                &view,
                &Move::default(),
                &layout,
                zoom,
                view.saved_centre(),
                &stored,
                Wider::Unasked,
            )
            .into_string()
        };
        // The whole image: a third of a panel 2.59° tall, 195 of its 800
        // pixels, is under a twelfth of them.
        let whole = number_sizes(&drawn(None));
        assert_eq!(whole.len(), 4);
        for size in whole {
            assert!(close(size, 2.5949 * 75.0 / 3.0, 0.5), "{size}");
        }
        // Zoomed to the narrowest, 100 pixels tall: a twelfth of them.
        let zoomed = number_sizes(&drawn(Some(ViewBox {
            x: 525.0,
            y: 350.0,
            width: 150.0,
            height: 100.0,
        })));
        assert_eq!(zoomed.len(), 4);
        for size in zoomed {
            assert!(close(size, 100.0 / 12.0, 0.01), "{size}");
        }
    }

    #[test]
    fn the_saved_mosaic_is_drawn_dashed_under_the_panels_to_move() {
        let view = mosaic_view();
        let stored = single(0);
        let html = live_markup(
            &view,
            &Move::default(),
            &view.saved_layout,
            None,
            view.saved_centre(),
            &stored,
            Wider::Unasked,
        )
        .into_string();
        let saved = panel_polygons(&html, "frame saved panel");
        let moving = panel_polygons(&html, "frame panel");
        assert_eq!(saved.len(), 4, "{html}");
        assert_eq!(saved, moving);
        // Only the panels to move are numbered.
        assert_eq!(html.matches(r#"class="panel-number""#).count(), 4, "{html}");
    }

    #[test]
    fn a_mosaics_caption_names_its_extent_its_integration_and_its_least_overlap() {
        let view = view();
        let goals = [Goal {
            filter: "L".to_string(),
            binning: "1x1".to_string(),
            ask: Ask::Frames {
                exposure: "1m".to_string(),
                count: "100".to_string(),
            },
            ..Goal::default()
        }];
        let layout = PanelLayout {
            panels: Vec::new(),
            min_overlap_percent: 14.62,
        };
        let (caption, warn) = mosaic_caption(&view, &grid(3, 2, 15), &layout, Some(&goals));
        // 3.8924° × (1 + 2 × 0.85) by 2.5949° × (1 + 0.85); 6 panels of
        // 100 × 1m.
        assert_eq!(
            caption,
            "3 × 2 mosaic · 10.51° × 4.80° · 10h 0m planned · overlap at least 14.6 %"
        );
        assert!(!warn);
        let (caption, _) = mosaic_caption(&view, &grid(3, 2, 15), &layout, Some(&[]));
        assert!(caption.contains(" · no goals · "), "{caption}");
        let (caption, _) = mosaic_caption(&view, &grid(3, 2, 15), &layout, None);
        assert_eq!(
            caption,
            "3 × 2 mosaic · 10.51° × 4.80° · overlap at least 14.6 %"
        );
    }

    #[test]
    fn a_mosaics_caption_warns_below_half_the_overlap_asked_for() {
        let view = view();
        let least = |min_overlap_percent| PanelLayout {
            panels: Vec::new(),
            min_overlap_percent,
        };
        let (caption, warn) = mosaic_caption(&view, &grid(2, 2, 15), &least(7.5), None);
        assert!(!warn, "{caption}");
        let (caption, warn) = mosaic_caption(&view, &grid(2, 2, 15), &least(7.49), None);
        assert!(warn);
        assert!(
            caption
                .ends_with("overlap at least 7.5 %, under half the 15 % asked: widen the overlap"),
            "{caption}"
        );
        let (caption, warn) = mosaic_caption(&view, &grid(2, 2, 15), &least(-1.3), None);
        assert!(warn);
        assert!(
            caption
                .ends_with("a gap of 1.3 % opens between neighbouring panels: widen the overlap"),
            "{caption}"
        );
    }

    #[test]
    fn a_mosaic_at_high_declination_warns_where_its_panels_turn_apart() {
        // rp.md § Mosaics: at Dec +70° the outer panels of a 3 × 1 row turn
        // about 9° against the grid, and 15 % asked for leaves under 12 %.
        let view = View {
            ra_hours: 0.7,
            dec_degrees: 70.0,
            projection: ImageProjection {
                centre: SkyPoint::from_hours(0.7, 70.0),
                ..view().projection
            },
            ..view()
        };
        let centre = view.saved_centre();
        let wide = view.panels(centre, &grid(3, 1, 15)).unwrap();
        assert!(wide.min_overlap_percent < 12.0, "{wide:?}");
        let (_, warn) = mosaic_caption(&view, &grid(3, 1, 15), &wide, None);
        assert!(!warn, "under 12 % is not under half of 15 %");
        let narrow = view.panels(centre, &grid(3, 1, 0)).unwrap();
        let (caption, warn) = mosaic_caption(&view, &grid(3, 1, 0), &narrow, None);
        assert!(warn, "{caption}");
        assert!(caption.contains("a gap of "), "{caption}");
    }

    #[test]
    fn a_mosaic_wider_than_the_image_is_drawn_as_far_as_the_image_reaches_and_says_so() {
        let small = View {
            projection: ImageProjection {
                width_px: 400,
                height_px: 300,
                ..view().projection
            },
            ..view()
        };
        let stored = single(0);
        let drawn = |view: &View, layout: &Layout, wider: Wider| {
            live_markup(
                view,
                &Move::default(),
                layout,
                None,
                view.saved_centre(),
                &stored,
                wider,
            )
            .into_string()
        };
        let line = |html: &str| -> Option<String> {
            let (_, rest) = html.split_once(r#"<p class="framing-beyond">"#)?;
            Some(rest.split_once("</p>")?.0.to_string())
        };
        let survey =
            "The mosaic reaches beyond the survey image, which shows it as far as it reaches.";
        let three = &Layout::Mosaic(grid(3, 3, 10));
        // While the view has no wider image, the line names the survey image.
        for wider in [Wider::Unasked, Wider::Asked, Wider::Failed] {
            let html = drawn(&small, three, wider);
            assert_eq!(line(&html).as_deref(), Some(survey), "{html}");
        }
        // Over the plain field, or a survey image the view takes no wider
        // image round, the image.
        assert_eq!(
            line(&drawn(&small, three, Wider::Never)).as_deref(),
            Some("The mosaic reaches beyond the image, which shows it as far as it reaches.")
        );
        // The wider image holds what the survey image does not.
        assert_eq!(line(&drawn(&small, three, Wider::Held)), None);
        // A mosaic the image holds needs no line.
        assert_eq!(
            line(&drawn(
                &view(),
                &Layout::Mosaic(grid(2, 2, 15)),
                Wider::Unasked
            )),
            None
        );
        // One beyond the widest view, once the wider image is held, names it.
        let tiny = View {
            projection: ImageProjection {
                width_px: 100,
                height_px: 75,
                ..view().projection
            },
            ..view()
        };
        assert_eq!(
            line(&drawn(&tiny, three, Wider::Held)).as_deref(),
            Some(
                "The mosaic reaches beyond the wider survey image, which shows it as far as it reaches."
            )
        );
    }

    #[test]
    fn a_moved_mosaics_frames_line_says_the_least_any_panel_keeps() {
        let view = mosaic_view();
        let (folded, _) = view
            .fold(&Move {
                dx: -75.0,
                ..Move::default()
            })
            .unwrap();
        let moved = view.reached(&folded).unwrap();
        let frames = mosaic_of(None, &[(1, 30), (2, 32), (3, 0), (4, 0)]);
        let line = |layout: Layout| frames_line(&view, moved, &layout, &frames).unwrap();
        // A slide of a quarter of the frame's width along it; the panels
        // turn a little off the equator, so each keeps about 70 %.
        assert_eq!(
            line(Layout::Mosaic(grid(2, 2, 15))),
            "62 frames taken · each panel keeps at least 70 % of its saved field"
        );
        // A new overlap moves the panels apart, and each keeps less.
        let wider = line(Layout::Mosaic(grid(2, 2, 30)));
        assert!(
            wider.starts_with("62 frames taken · each panel keeps at least "),
            "{wider}"
        );
        assert_ne!(wider, line(Layout::Mosaic(grid(2, 2, 15))));
        // Another grid numbers its panels elsewhere, and a single frame is
        // none of them: the frames are counted, not shared.
        assert_eq!(line(Layout::Mosaic(grid(3, 2, 15))), "62 frames taken");
        assert_eq!(line(Layout::Single), "62 frames taken");
        // So does the same grid with its panels in other cells.
        let swapped = Grid {
            numbers: vec![2, 1, 3, 4],
            ..grid(2, 2, 15)
        };
        assert_eq!(line(Layout::Mosaic(swapped)), "62 frames taken");
    }

    #[test]
    fn a_single_targets_frames_line_round_no_anchor_panel_counts_its_frames() {
        let view = view();
        assert_eq!(
            frames_line(
                &view,
                view.saved_centre(),
                &Layout::Mosaic(grid(2, 1, 15)),
                &single(62)
            )
            .unwrap(),
            "62 frames taken"
        );
    }

    #[test]
    fn the_frames_line_says_apply_moves_a_grown_frames_frames_into_its_anchor_panel() {
        let line = |stored: &Stored| {
            let pair = Layout::Mosaic(round(1, (2, 1), &[2, 1]));
            frames_line(&view(), view().saved_centre(), &pair, stored)
        };
        assert_eq!(
            line(&single(62)).unwrap(),
            "62 frames taken · Apply moves them to panel 1 (m-31--p1)"
        );
        assert_eq!(
            line(&single(1)).unwrap(),
            "1 frame taken · Apply moves it to panel 1 (m-31--p1)"
        );
        assert_eq!(line(&single(0)), None);
        // The frames that move are every Light frame, whatever the goals
        // count.
        assert_eq!(
            line(&stored(0, LightFrames::Single(5))).unwrap(),
            "5 frames taken · Apply moves them to panel 1 (m-31--p1)"
        );
    }

    #[test]
    fn the_frames_line_says_apply_moves_the_anchor_panels_frames_back_to_the_target() {
        let view = View {
            saved_layout: Layout::Mosaic(round(3, (2, 1), &[3, 4])),
            ..view()
        };
        let line =
            |stored: &Stored| frames_line(&view, view.saved_centre(), &Layout::Single, stored);
        assert_eq!(
            line(&mosaic_of(Some(3), &[(3, 62), (4, 0)])).unwrap(),
            "62 frames taken · Apply moves them back to m-31"
        );
        assert_eq!(line(&mosaic_of(Some(3), &[(3, 0), (4, 0)])), None);
        // rp refuses the mosaic made single while another panel has frames,
        // or none is its anchor panel, and moves nothing.
        for refused in [
            mosaic_of(Some(3), &[(3, 60), (4, 2)]),
            mosaic_of(None, &[(3, 62), (4, 0)]),
        ] {
            assert_eq!(line(&refused).unwrap(), "62 frames taken");
        }
    }

    #[test]
    fn the_frames_line_says_why_the_panels_frames_cannot_be_read() {
        let mut target = stored_mosaic(&grid(2, 1, 15), &[]);
        target["panels"] = Value::Null;
        let stored = Stored::of("m-31", &target);
        let view = mosaic_view();
        let line = |view: &View| {
            frames_line(view, view.saved_centre(), &view.saved_layout, &stored).unwrap()
        };
        assert_eq!(
            line(&view),
            "The target's frames cannot be read: rp places no panels while the field of train \
             main is not known"
        );
        // A view without a frame offers no handle for them to keep, and
        // counts the target's.
        let no_frame = View {
            frame: None,
            ..view
        };
        assert_eq!(line(&no_frame), "62 frames taken");
    }

    #[test]
    fn the_light_frames_are_a_single_frames_own_or_each_panels_by_number() {
        let read = |target: &Value| Stored::of("m-31", target).light;
        assert_eq!(read(&stored_target()), LightFrames::Single(62));
        let grown = round(1, (3, 1), &[3, 1, 2]);
        assert_eq!(
            read(&stored_mosaic(&grown, &[(1, 62)])),
            LightFrames::Panels {
                frames: vec![(3, 0), (1, 62), (2, 0)],
                anchor: Some(1),
            }
        );
        let unread = |target: &Value| match read(target) {
            LightFrames::Unread(why) => why,
            other => panic!("{other:?} was read"),
        };
        let mut uncounted = stored_target();
        uncounted.as_object_mut().unwrap().remove("light_frames");
        assert_eq!(unread(&uncounted), "rp's answer does not count them");
        let mut uncounted = stored_mosaic(&grown, &[]);
        uncounted["panels"][1]["light_frames"] = Value::Null;
        assert_eq!(
            unread(&uncounted),
            "rp's answer does not count each panel's"
        );
    }

    #[test]
    fn apply_sends_a_mosaics_block_and_null_for_a_mosaic_made_a_single_frame() {
        let block = json!({ "train_id": "main", "columns": 3, "rows": 2, "overlap_percent": 20,
                            "numbers": [1, 2, 3, 4, 5, 6] });
        let asked = Layout::Mosaic(grid(3, 2, 20));
        assert_eq!(mosaic_field(&view(), &asked), Some(block.clone()));
        assert_eq!(mosaic_field(&mosaic_view(), &asked), Some(block));
        assert_eq!(
            mosaic_field(&mosaic_view(), &Layout::Single),
            Some(Value::Null)
        );
        assert_eq!(mosaic_field(&view(), &Layout::Single), None);
        let no_frame = View {
            frame: None,
            ..mosaic_view()
        };
        assert_eq!(mosaic_field(&no_frame, &no_frame.saved_layout), None);
    }

    #[test]
    fn the_block_carries_each_cells_number_and_the_anchor_panel() {
        let grown = Layout::Mosaic(round(1, (3, 1), &[3, 1, 2]));
        assert_eq!(
            mosaic_field(&view(), &grown).unwrap(),
            json!({ "train_id": "main", "columns": 3, "rows": 1, "overlap_percent": 15,
                    "numbers": [3, 1, 2], "anchor": 1 })
        );
    }

    #[tokio::test]
    async fn apply_of_a_mosaic_sends_the_centre_and_the_block() {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_update_target()
            .withf(|slug, fields| {
                slug == "m-31"
                    && fields.len() == 3
                    && fields.get("ra_hours") == Some(&json!(0.7))
                    && fields.get("mosaic")
                        == Some(&json!({ "train_id": "main", "columns": 2, "rows": 1,
                                         "overlap_percent": 15, "numbers": [1, 2] }))
            })
            .times(1)
            .returning(|_, _| Ok(()));
        let form = with(&[("grid", "2x1"), ("overlap", "15")]);
        let response = apply(targets, form).await;
        assert_eq!(
            response.headers().get("HX-Trigger").unwrap(),
            r#"{"nav-up":{"target":"body","value":"/targets/m-31"}}"#
        );
    }

    /// A stored mosaic's numbers ride every write of it, a drag that leaves
    /// its grid as it is among them: a block without them would count the
    /// cells afresh, and give one framed panel's frames another place.
    #[tokio::test]
    async fn apply_of_a_drag_sends_a_stored_mosaics_numbers_and_anchor_panel_back() {
        for (saved, block) in [
            (
                Grid {
                    numbers: vec![2, 1],
                    ..grid(2, 1, 15)
                },
                json!({ "train_id": "main", "columns": 2, "rows": 1, "overlap_percent": 15,
                        "numbers": [2, 1] }),
            ),
            (
                round(1, (2, 1), &[2, 1]),
                json!({ "train_id": "main", "columns": 2, "rows": 1, "overlap_percent": 15,
                        "numbers": [2, 1], "anchor": 1 }),
            ),
        ] {
            let view = View {
                saved_layout: Layout::Mosaic(saved.clone()),
                ..view()
            };
            let mut targets = MockTargetsClient::new();
            targets
                .expect_update_target()
                .withf(move |_, fields| fields.get("mosaic") == Some(&block))
                .times(1)
                .returning(|_, _| Ok(()));
            let mut form = pairs(
                &view,
                &Move {
                    dx: -75.0,
                    ..Move::default()
                },
            );
            form.extend(asking_for(&saved));
            let response = apply(targets, form).await;
            assert!(response.headers().get("HX-Trigger").is_some(), "{saved:?}");
        }
    }

    #[tokio::test]
    async fn apply_of_a_mosaic_made_a_single_frame_sends_an_explicit_null() {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_update_target()
            .withf(|_, fields| fields.get("mosaic") == Some(&Value::Null) && fields.len() == 3)
            .times(1)
            .returning(|_, _| Ok(()));
        let mut form = pairs(&mosaic_view(), &Move::default());
        form.extend(asking_for_one_frame());
        let response = apply(targets, form).await;
        assert!(response.headers().get("HX-Trigger").is_some());
    }

    /// rp's refusal of a target with frames made a mosaic (rp.md
    /// § Mosaics, Writing the block).
    const STRANDED: &str = "mosaic: `m-31` has 62 Light frames under its own slug, which no \
                            panel of a mosaic counts; make the mosaic a new target beside it";

    #[tokio::test]
    async fn a_refusal_whose_way_round_is_a_new_target_offers_save_as_a_new_target() {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_update_target()
            .returning(|_, _| Err(TargetsError::Tool(STRANDED.to_string())));
        let form = with(&[("grid", "2x1"), ("overlap", "15")]);
        let response = apply(targets, form).await;
        assert!(response.headers().get("HX-Trigger").is_none());
        let html = body_of(response).await;
        assert!(
            html.contains(&format!("<span>rp refused the framing: {STRANDED}</span>")),
            "{html}"
        );
        assert!(
            html.contains(
                r##"<button class="framing-new" type="button" hx-post="/targets/m-31/frame/new" hx-target="#framing-banner" hx-swap="innerHTML">Save as a new target</button>"##
            ),
            "{html}"
        );
    }

    #[test]
    fn rps_refusals_of_a_change_that_would_strand_frames_offer_a_new_target() {
        for message in [
            STRANDED,
            "mosaic: the panels of `m-31` have Light frames (m-31--p1: 3); a single frame \
             counts no panel's frames; keep the grid, or make the new framing a new target \
             beside it",
            "mosaic: `m-31--p2` is the slug of a target of its own, which a panel of `m-31` \
             would share; make the mosaic a new target beside it",
            "mosaic: the slugs of `m-31`'s panels already hold Light frames (m-31--p1: 2), \
             taken where another grid put its panels, which these panels would count; make \
             the mosaic a new target beside it",
        ] {
            assert!(offers_new_target(message), "{message}");
        }
        assert!(!offers_new_target("dec_degrees out of range"));
        assert!(!offers_new_target(
            "mosaic: the target store cannot tell whether `m-31--p1` is a target's slug: io"
        ));
    }

    // --- a new target ------------------------------------------------------------

    fn taken(slugs: &[&str]) -> HashSet<String> {
        slugs.iter().map(|slug| (*slug).to_string()).collect()
    }

    #[test]
    fn a_new_target_is_named_after_the_original_and_its_framing() {
        let mosaic = Layout::Mosaic(grid(2, 2, 15));
        assert_eq!(
            new_target_name("M 31", &mosaic, &taken(&["m-31"])).as_deref(),
            Some("M 31 mosaic")
        );
        assert_eq!(
            new_target_name("M 31", &Layout::Single, &taken(&["m-31"])).as_deref(),
            Some("M 31 single")
        );
    }

    #[test]
    fn a_new_targets_name_counts_on_until_its_slug_names_no_target() {
        let mosaic = Layout::Mosaic(grid(2, 2, 15));
        assert_eq!(
            new_target_name("M 31", &mosaic, &taken(&["m-31", "m-31-mosaic"])).as_deref(),
            Some("M 31 mosaic 2")
        );
        assert_eq!(
            new_target_name(
                "M 31",
                &mosaic,
                &taken(&["m-31", "m-31-mosaic", "m-31-mosaic-2", "m-31-mosaic-3"])
            )
            .as_deref(),
            Some("M 31 mosaic 4")
        );
        // The slug the name derives is the one compared: an apostrophe
        // drops, a word break becomes a hyphen.
        assert_eq!(
            new_target_name("Barnard's Loop", &mosaic, &taken(&["barnards-loop-mosaic"]))
                .as_deref(),
            Some("Barnard's Loop mosaic 2")
        );
    }

    /// A new target saved from one keeps the same root: its own
    /// ` mosaic` or ` single`, and its number, are left off first.
    #[test]
    fn a_new_target_saved_from_a_saved_framing_is_named_from_the_same_root() {
        let none = taken(&[]);
        assert_eq!(
            new_target_name("M 31 mosaic 2", &Layout::Single, &none).as_deref(),
            Some("M 31 single")
        );
        assert_eq!(
            new_target_name(
                "M 31 mosaic",
                &Layout::Mosaic(grid(2, 2, 15)),
                &taken(&["m-31-mosaic"])
            )
            .as_deref(),
            Some("M 31 mosaic 2")
        );
        // A number that is the name's own stays.
        assert_eq!(
            new_target_name("NGC 7000", &Layout::Single, &none).as_deref(),
            Some("NGC 7000 single")
        );
    }

    /// M 31, active, with every setting a new target carries.
    fn original() -> Value {
        json!({
            "slug": "m-31",
            "display_name": "M 31",
            "active": true,
            "coord": { "ra_hours": 0.7, "dec_degrees": 41.25 },
            "catalog_ref": "NGC 224",
            "object_type": "Galaxy",
            "position_angle_degrees": 30.0,
            "notes": "Andromeda, framed wide",
            "goals": [{ "filter": "L", "binning": "1x1", "exposure_duration": "1m",
                        "desired_count": 100, "gain": 56 }],
            "scheduling": { "min_altitude_degrees": 35.0, "meridian_window_hours": null },
            "grading": { "max_hfr_pixels": 3.5, "min_star_count": null,
                         "max_eccentricity": null, "min_snr": null,
                         "min_transparency": 0.8, "max_background_rise": null,
                         "max_hfr_ratio": 1000.0, "min_star_count_ratio": null },
            "mosaic": null,
            "progress": [],
            "light_frames": 62,
            "created_by": "operator",
            "updated_by": "operator"
        })
    }

    #[test]
    fn a_new_target_carries_the_originals_goals_angle_notes_overrides_and_active_state() {
        let original = original();
        let block = round(1, (2, 1), &[2, 1]).block("main");
        let fields = new_target_fields(&original, "M 31 mosaic", (0.75, 41.5), Some(&block));
        assert_eq!(
            Value::Object(fields),
            json!({
                "display_name": "M 31 mosaic",
                "ra_hours": 0.75,
                "dec_degrees": 41.5,
                "active": true,
                "goals": original["goals"],
                "position_angle_degrees": 30.0,
                "notes": "Andromeda, framed wide",
                "scheduling": original["scheduling"],
                "grading": original["grading"],
                "mosaic": { "train_id": "main", "columns": 2, "rows": 1, "overlap_percent": 15,
                            "numbers": [2, 1], "anchor": 1 }
            })
        );
    }

    #[test]
    fn a_new_single_target_of_a_pending_original_without_overrides_carries_only_what_it_has() {
        let mut pending = original();
        pending["active"] = json!(false);
        pending["position_angle_degrees"] = Value::Null;
        pending["notes"] = Value::Null;
        pending["scheduling"] = Value::Null;
        pending["grading"] = Value::Null;
        let fields = new_target_fields(&pending, "M 31 single", (0.7, 41.25), None);
        let mut keys: Vec<&str> = fields.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            ["active", "dec_degrees", "display_name", "goals", "ra_hours"]
        );
        assert_eq!(fields["active"], json!(false));
    }

    async fn save_as_new(targets: MockTargetsClient, form: Vec<(String, String)>) -> Response {
        save_framing_as_new_target(
            State(state(targets, None)),
            Path("m-31".to_string()),
            Form(form),
        )
        .await
    }

    /// The store `list_targets` reports: the original, and `others`.
    fn listed(targets: &mut MockTargetsClient, others: &'static [&'static str]) {
        targets.expect_list_targets().returning(move || {
            let mut rows = vec![json!({ "slug": "m-31" })];
            rows.extend(others.iter().map(|slug| json!({ "slug": slug })));
            Ok(rows)
        });
    }

    fn mosaic_form() -> Vec<(String, String)> {
        with(&[("grid", "2x1"), ("overlap", "15")])
    }

    #[tokio::test]
    async fn save_as_a_new_target_adds_the_framing_and_pauses_an_active_original() {
        let mut targets = MockTargetsClient::new();
        targets.expect_get_target().returning(|_| Ok(original()));
        listed(&mut targets, &["m-31-mosaic"]);
        let mut sequence = mockall::Sequence::new();
        targets
            .expect_add_target()
            .withf(|fields| {
                fields["display_name"] == json!("M 31 mosaic 2")
                    && fields["ra_hours"] == json!(0.7)
                    && fields["active"] == json!(true)
                    && fields["goals"] == original()["goals"]
                    && fields["mosaic"]
                        == json!({ "train_id": "main", "columns": 2, "rows": 1,
                                   "overlap_percent": 15, "numbers": [1, 2] })
            })
            .times(1)
            .in_sequence(&mut sequence)
            .returning(|_| Ok(json!({ "slug": "m-31-mosaic-2", "created": true, "target": {} })));
        targets
            .expect_update_target()
            .withf(|slug, fields| {
                slug == "m-31" && Value::Object(fields.clone()) == json!({ "active": false })
            })
            .times(1)
            .in_sequence(&mut sequence)
            .returning(|_, _| Ok(()));
        let response = save_as_new(targets, mosaic_form()).await;
        assert_eq!(
            response.headers().get("HX-Trigger").unwrap(),
            r#"{"nav-replace":{"target":"body","value":"/targets/m-31-mosaic-2?framing=new&paused=m-31"}}"#
        );
    }

    /// A name rp passes over, its panels' slugs holding a deleted
    /// mosaic's frames, gives way to the next.
    #[tokio::test]
    async fn save_as_a_new_target_takes_the_next_name_when_rp_passes_one_over() {
        let mut targets = MockTargetsClient::new();
        targets.expect_get_target().returning(|_| Ok(original()));
        listed(&mut targets, &[]);
        let mut sequence = mockall::Sequence::new();
        targets
            .expect_add_target()
            .withf(|fields| fields["display_name"] == json!("M 31 mosaic"))
            .times(1)
            .in_sequence(&mut sequence)
            .returning(|_| {
                Err(TargetsError::Tool(
                    "mosaic: the slugs of `m-31-mosaic`'s panels already hold Light frames \
                     (m-31-mosaic--p1: 3), taken where another grid put its panels, which \
                     these panels would count; make the mosaic a new target beside it"
                        .to_string(),
                ))
            });
        targets
            .expect_add_target()
            .withf(|fields| fields["display_name"] == json!("M 31 mosaic 2"))
            .times(1)
            .in_sequence(&mut sequence)
            .returning(|_| Ok(json!({ "slug": "m-31-mosaic-2", "created": true, "target": {} })));
        targets.expect_update_target().returning(|_, _| Ok(()));
        let response = save_as_new(targets, mosaic_form()).await;
        assert_eq!(
            response.headers().get("HX-Trigger").unwrap(),
            r#"{"nav-replace":{"target":"body","value":"/targets/m-31-mosaic-2?framing=new&paused=m-31"}}"#
        );
    }

    /// rp passing over every name gives up after a bounded number, with
    /// rp's message.
    #[tokio::test]
    async fn save_as_a_new_target_gives_up_after_its_names() {
        let mut targets = MockTargetsClient::new();
        targets.expect_get_target().returning(|_| Ok(original()));
        listed(&mut targets, &[]);
        targets
            .expect_add_target()
            .times(NAME_ATTEMPTS)
            .returning(|_| {
                Err(TargetsError::Tool(
                    "mosaic: `x` is the slug of a target of its own, which a panel of `y` \
                     would share; make the mosaic a new target beside it"
                        .to_string(),
                ))
            });
        let body = body_of(save_as_new(targets, mosaic_form()).await).await;
        assert!(body.contains("rp refused the new target"), "{body}");
    }

    #[tokio::test]
    async fn save_as_a_new_target_of_a_pending_original_pauses_nothing() {
        let mut targets = MockTargetsClient::new();
        targets.expect_get_target().returning(|_| {
            let mut pending = original();
            pending["active"] = json!(false);
            Ok(pending)
        });
        listed(&mut targets, &[]);
        targets
            .expect_add_target()
            .withf(|fields| {
                fields["display_name"] == json!("M 31 single")
                    && fields["active"] == json!(false)
                    && !fields.contains_key("mosaic")
            })
            .times(1)
            .returning(|_| Ok(json!({ "slug": "m-31-single", "created": true })));
        // No expect_update_target: a pause would panic the mock.
        let mut form = pairs(&mosaic_view(), &Move::default());
        form.extend(asking_for_one_frame());
        let response = save_as_new(targets, form).await;
        assert_eq!(
            response.headers().get("HX-Trigger").unwrap(),
            r#"{"nav-replace":{"target":"body","value":"/targets/m-31-single?framing=new"}}"#
        );
    }

    #[tokio::test]
    async fn a_pause_that_fails_says_the_new_target_exists_and_the_original_is_still_active() {
        let mut targets = MockTargetsClient::new();
        targets.expect_get_target().returning(|_| Ok(original()));
        listed(&mut targets, &[]);
        targets
            .expect_add_target()
            .returning(|_| Ok(json!({ "slug": "m-31-mosaic", "created": true })));
        targets
            .expect_update_target()
            .returning(|_, _| Err(TargetsError::Unavailable("connection reset".to_string())));
        let response = save_as_new(targets, mosaic_form()).await;
        assert!(response.headers().get("HX-Trigger").is_none());
        let html = body_of(response).await;
        assert_eq!(
            html,
            r#"<div class="banner error"><span class="dot"></span><span>Saved as the new target <a href="/targets/m-31-mosaic">m-31-mosaic</a>, but rp did not pause m-31: rp's target tools are unavailable: connection reset. The original is still active.</span></div>"#
        );
    }

    #[tokio::test]
    async fn an_add_that_edits_a_target_in_place_is_an_error() {
        let mut targets = MockTargetsClient::new();
        targets.expect_get_target().returning(|_| Ok(original()));
        listed(&mut targets, &[]);
        targets
            .expect_add_target()
            .returning(|_| Ok(json!({ "slug": "m-31-mosaic", "created": false })));
        let html = body_of(save_as_new(targets, mosaic_form()).await).await;
        assert!(
            html.contains(
                "rp did not create a new target: add_target edited m-31-mosaic in place."
            ),
            "{html}"
        );
    }

    #[tokio::test]
    async fn a_new_target_rp_refuses_says_why_and_pauses_nothing() {
        let mut targets = MockTargetsClient::new();
        targets.expect_get_target().returning(|_| Ok(original()));
        listed(&mut targets, &[]);
        targets.expect_add_target().returning(|_| {
            Err(TargetsError::Tool(
                "goals[0].filter: \"L\" is not in the filter roster".to_string(),
            ))
        });
        let html = body_of(save_as_new(targets, mosaic_form()).await).await;
        assert!(
            html.contains("rp refused the new target: goals[0].filter"),
            "{html}"
        );
    }

    #[tokio::test]
    async fn a_new_target_of_an_unreadable_original_adds_nothing() {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_get_target()
            .returning(|_| Err(TargetsError::Unavailable("connection refused".to_string())));
        let html = body_of(save_as_new(targets, mosaic_form()).await).await;
        assert!(
            html.contains("The target cannot be read: rp's target tools are unavailable"),
            "{html}"
        );
    }

    #[tokio::test]
    async fn the_readout_of_a_mosaic_redraws_the_panels_at_the_new_centre_with_its_caption() {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_get_target()
            .returning(|_| Ok(stored_target()));
        let mut form = pairs(
            &view(),
            &Move {
                dx: -75.0,
                ..Move::default()
            },
        );
        form.extend(asking_for(&grid(2, 2, 15)));
        let html = body_of(readout(targets, form).await).await;
        let mut answered = pairs(&view(), &Move::default());
        answered.extend(hidden_inputs(&html));
        let (view, mv) = parse_form(&answered).unwrap();
        assert_eq!((mv.dx, mv.dy), (0.0, 0.0));
        let centre = view.reached(&mv).unwrap();
        let expected = view.panels(centre, &grid(2, 2, 15)).unwrap();
        let drawn = panel_polygons(&html, "frame panel");
        assert_eq!(drawn.len(), 4, "{html}");
        let first: Vec<String> = expected.panels[0]
            .corners
            .iter()
            .map(|c| {
                let p = pixel_of(&view, *c);
                format!("{},{}", sky::fmt(p.x), sky::fmt(p.y))
            })
            .collect();
        assert_eq!(drawn[0].1, first.join(" "));
        assert!(
            html.contains(r#"viewBox="0.00 0.00 1200.00 800.00""#),
            "{html}"
        );
        // 4 panels of 100 × 1m.
        assert!(
            html.contains(r#"<p class="framing-mosaic">2 × 2 mosaic · 7.20° × 4.80° · 6h 40m planned · overlap at least "#),
            "{html}"
        );
        // A single target's frames under its own slug: counted, not shared.
        assert!(html.contains(">62 frames taken<"), "{html}");
    }

    // --- the handles ---------------------------------------------------------------

    /// `view()` with its saved centre at `dec_degrees` and its frame at
    /// `angle`.
    fn view_at(dec_degrees: f64, angle: f64) -> View {
        let mut at = View {
            dec_degrees,
            projection: ImageProjection {
                centre: SkyPoint::from_hours(0.7, dec_degrees),
                ..view().projection
            },
            ..view()
        };
        if let Some(frame) = at.frame.as_mut() {
            frame.angle = Some(angle);
        }
        at
    }

    fn centre_of(sky: SkyPoint) -> Centre {
        Centre {
            sky,
            ra_hours: hours(sky.ra_deg),
            dec_degrees: sky.dec_deg,
        }
    }

    /// How far apart two points of the sky are, in arcseconds.
    fn apart(a: SkyPoint, b: SkyPoint) -> f64 {
        let offset = project(a, b).unwrap();
        offset.east_deg.hypot(offset.north_deg) * 3600.0
    }

    /// The centres of `grid`'s panels round `centre`, by row and column.
    fn panel_centres(view: &View, centre: SkyPoint, grid: &Grid) -> Vec<((u8, u8), SkyPoint)> {
        view.panels(centre_of(centre), grid)
            .unwrap()
            .panels
            .iter()
            .map(|panel| ((panel.row, panel.column), SkyPoint::from(panel.centre)))
            .collect()
    }

    /// The single frame at the saved centre.
    fn single_frame(view: &View) -> Framing {
        Framing {
            centre: view.saved(),
            layout: Layout::Single,
        }
    }

    /// The mosaic `grid` at the saved centre.
    fn mosaic(view: &View, grid: &Grid) -> Framing {
        Framing {
            centre: view.saved(),
            layout: Layout::Mosaic(grid.clone()),
        }
    }

    /// `press` of `framing` at an **Overlap** of 15 % while no panel has
    /// frames.
    fn pressed(view: &View, framing: &Framing, press: Press) -> Framing {
        view.press(framing.clone(), press, 15, &Held::default())
    }

    /// The grid of the mosaic `framing` is.
    fn grid_of(framing: &Framing) -> &Grid {
        match &framing.layout {
            Layout::Mosaic(grid) => grid,
            Layout::Single => panic!("a single frame has no grid: {framing:?}"),
        }
    }

    #[test]
    fn the_presses_read_from_handles_in_order_and_a_word_that_is_none_is_refused() {
        let read = |handles: &str| parse_presses(&with(&[("handles", handles)]));
        assert_eq!(read("").unwrap(), []);
        assert_eq!(
            read(" add-right  remove-top add-left ").unwrap(),
            [
                Press::Add(Side::Right),
                Press::Remove(Side::Top),
                Press::Add(Side::Left)
            ]
        );
        for press in Press::ALL {
            assert_eq!(Press::parse(press.word()), Some(press));
        }
        assert_eq!(
            read("add-right widen").unwrap_err(),
            r#"handles names no press of a handle: "widen""#
        );
    }

    #[test]
    fn overlap_is_read_beside_a_frame_and_a_missing_or_garbled_one_refused() {
        let overlap = |text: &str| parse_overlap(&with(&[("overlap", text)]), &view());
        assert_eq!(overlap("20").unwrap(), 20);
        assert_eq!(
            overlap("a lot").unwrap_err(),
            r#"overlap is not a whole percentage: "a lot""#
        );
        let form = pairs(&view(), &Move::default());
        assert_eq!(
            parse_overlap(&form, &view()).unwrap_err(),
            "overlap is missing"
        );
        // Without a frame the bar has no overlap to give.
        let no_frame = View {
            frame: None,
            ..view()
        };
        parse_overlap(&form, &no_frame).unwrap();
    }

    #[test]
    fn a_plus_on_a_single_frame_makes_it_the_anchor_panel_of_a_pair_and_moves_no_centre() {
        let view = view();
        let start = single_frame(&view);
        for (side, sides, numbers) in [
            (Side::Right, (2, 1), [1, 2]),
            (Side::Left, (2, 1), [2, 1]),
            (Side::Bottom, (1, 2), [1, 2]),
            (Side::Top, (1, 2), [2, 1]),
        ] {
            let pressed = view.press(start.clone(), Press::Add(side), 20, &Held::default());
            let pair = Grid {
                overlap_percent: 20,
                ..round(1, sides, &numbers)
            };
            assert_eq!(pressed, mosaic(&view, &pair), "{side:?}");
            let panels = view.panels(view.saved_centre(), &pair).unwrap().panels;
            let frame = panels.iter().find(|panel| panel.number == 1).unwrap();
            assert_eq!(SkyPoint::from(frame.centre), view.saved(), "{side:?}");
        }
    }

    /// The frame a mosaic shrunk to its anchor panel leaves is that panel,
    /// whose frames lie under its number until **Apply**, whichever it is.
    #[test]
    fn a_plus_on_a_frame_shrunk_to_its_anchor_panel_keeps_the_panels_number() {
        let stored = round(3, (2, 1), &[3, 5]);
        let view = View {
            saved_layout: Layout::Mosaic(stored.clone()),
            ..view()
        };
        let shrunk = pressed(&view, &mosaic(&view, &stored), Press::Remove(Side::Right));
        assert_eq!(shrunk, single_frame(&view));
        let grown = pressed(&view, &shrunk, Press::Add(Side::Left));
        assert_eq!(grown, mosaic(&view, &round(3, (2, 1), &[4, 3])));
    }

    /// The panel left of a mosaic without an anchor panel has no frames,
    /// or rp would not let the others go.
    #[test]
    fn a_plus_on_a_frame_no_anchor_panel_leaves_numbers_it_1() {
        for saved in [Layout::Single, Layout::Mosaic(grid(2, 1, 15))] {
            let view = View {
                saved_layout: saved,
                ..view()
            };
            let grown = pressed(&view, &single_frame(&view), Press::Add(Side::Left));
            assert_eq!(grown, mosaic(&view, &round(1, (2, 1), &[2, 1])));
        }
    }

    #[test]
    fn a_new_columns_panels_and_a_new_rows_are_numbered_above_every_one_the_grid_holds() {
        let start = round(1, (2, 2), &[1, 7, 2, 4]);
        for (side, sides, numbers) in [
            (Side::Left, (3, 2), [8, 1, 7, 9, 2, 4]),
            (Side::Right, (3, 2), [1, 7, 8, 2, 4, 9]),
            (Side::Top, (2, 3), [8, 9, 1, 7, 2, 4]),
            (Side::Bottom, (2, 3), [1, 7, 2, 4, 8, 9]),
        ] {
            assert_eq!(start.grown(side), Some(round(1, sides, &numbers)));
        }
        // None past the largest number a slug takes.
        let last = round(1, (2, 1), &[1, u16::MAX]);
        assert_eq!(last.grown(Side::Right), None);
    }

    #[test]
    fn a_minus_takes_its_sides_cells_and_the_panels_kept_keep_their_numbers() {
        let start = Grid {
            numbers: vec![4, 3, 5, 1, 6, 2],
            ..grid(2, 3, 15)
        };
        for (side, sides, numbers) in [
            (Side::Left, (1, 3), &[3, 1, 2][..]),
            (Side::Right, (1, 3), &[4, 5, 6][..]),
            (Side::Top, (2, 2), &[5, 1, 6, 2][..]),
            (Side::Bottom, (2, 2), &[4, 3, 5, 1][..]),
        ] {
            assert_eq!(
                start.shrunk(side),
                Some(Grid {
                    numbers: numbers.to_vec(),
                    ..grid(sides.0, sides.1, 15)
                }),
                "{side:?}"
            );
        }
        // Round an anchor panel, the side that holds it stays.
        let anchored = Grid {
            anchor: Some(1),
            ..start
        };
        assert_eq!(anchored.shrunk(Side::Right), None);
        assert!(anchored.shrunk(Side::Left).is_some());
    }

    #[test]
    fn a_press_round_an_anchor_panel_moves_neither_the_centre_nor_any_panel_kept() {
        for (dec_degrees, angle) in [(41.25, 351.5), (0.0, 0.0), (70.0, 351.5)] {
            let view = view_at(dec_degrees, angle);
            let start = round(1, (2, 2), &[3, 4, 1, 2]);
            let was = view.panels(view.saved_centre(), &start).unwrap().panels;
            for press in [
                Press::Add(Side::Left),
                Press::Add(Side::Right),
                Press::Add(Side::Top),
                Press::Add(Side::Bottom),
                Press::Remove(Side::Right),
                Press::Remove(Side::Top),
            ] {
                let pressed = pressed(&view, &mosaic(&view, &start), press);
                assert_ne!(grid_of(&pressed), &start, "{press:?}");
                assert_eq!(pressed.centre, view.saved(), "{press:?}");
                let now = view.panels(view.saved_centre(), grid_of(&pressed)).unwrap();
                let mut kept = 0;
                for panel in &now.panels {
                    if let Some(before) = was.iter().find(|p| p.number == panel.number) {
                        assert_eq!(before.centre, panel.centre, "{press:?}");
                        kept += 1;
                    }
                }
                assert_eq!(kept, now.panels.len().min(was.len()), "{press:?}");
            }
        }
    }

    /// The panels of `before` round `from` that `after` round `to` keeps,
    /// paired with the panels they are in `after`: each kept panel shifted
    /// `shift` columns and rows.
    fn kept_moves(
        view: &View,
        (from, before): (SkyPoint, &Grid),
        (to, after): (SkyPoint, &Grid),
        shift: (u8, u8),
    ) -> Vec<f64> {
        let now = panel_centres(view, to, after);
        panel_centres(view, from, before)
            .into_iter()
            .filter_map(|((row, column), was)| {
                let at = (row.checked_add(shift.0)?, column.checked_add(shift.1)?);
                now.iter()
                    .find(|(place, _)| *place == at)
                    .map(|(_, centre)| apart(was, *centre))
            })
            .collect()
    }

    #[test]
    fn at_the_equator_a_plus_grows_its_axis_and_the_panels_already_placed_keep_their_centres() {
        // rp's panels lie a fixed step apart on the plane at the moving
        // centre, which stretches the steps by under 10″ on rig2's field.
        for angle in [351.5, 0.0] {
            let view = view_at(0.0, angle);
            for (before, side, after, shift) in [
                (grid(2, 1, 15), Side::Right, grid(3, 1, 15), (0, 0)),
                (grid(2, 1, 15), Side::Left, grid(3, 1, 15), (0, 1)),
                (grid(1, 2, 15), Side::Bottom, grid(1, 3, 15), (0, 0)),
                (grid(2, 2, 15), Side::Top, grid(2, 3, 15), (1, 0)),
            ] {
                let pressed = pressed(&view, &mosaic(&view, &before), Press::Add(side));
                let grid = grid_of(&pressed);
                assert_eq!(
                    (grid.columns, grid.rows, grid.anchor),
                    (after.columns, after.rows, None),
                    "{angle} {side:?}"
                );
                let moves = kept_moves(
                    &view,
                    (view.saved(), &before),
                    (pressed.centre, grid),
                    shift,
                );
                assert_eq!(moves.len(), usize::from(before.panel_count()));
                for moved in moves {
                    assert!(moved < 10.0, "{angle} {side:?}: a panel moved {moved}″");
                }
            }
        }
    }

    #[test]
    fn at_the_equator_a_minus_takes_its_sides_column_away_and_the_panels_kept_keep_their_centres() {
        for angle in [351.5, 0.0] {
            let view = view_at(0.0, angle);
            for (before, side, after, shift) in [
                (grid(3, 1, 15), Side::Right, grid(2, 1, 15), (0, 0)),
                (grid(3, 2, 15), Side::Top, grid(3, 1, 15), (0, 0)),
            ] {
                let pressed = pressed(&view, &mosaic(&view, &before), Press::Remove(side));
                let grid = grid_of(&pressed);
                assert_eq!(
                    (grid.columns, grid.rows, grid.anchor),
                    (after.columns, after.rows, None),
                    "{angle} {side:?}"
                );
                // The kept panels, seen from the new grid: shifted back.
                let now = panel_centres(&view, pressed.centre, grid);
                let was = panel_centres(&view, view.saved(), &before);
                let skip = u8::from(matches!(side, Side::Top));
                for ((row, column), centre) in now {
                    let (_, old) = was
                        .iter()
                        .find(|(at, _)| *at == (row + skip, column + shift.1))
                        .unwrap();
                    let moved = apart(*old, centre);
                    assert!(moved < 10.0, "{angle} {side:?}: a panel moved {moved}″");
                }
            }
        }
    }

    #[test]
    fn away_from_the_equator_a_plus_keeps_the_kept_blocks_centre_and_turns_its_panels_with_north() {
        // At +41° the half step west turns north by about 1.5°, so the grid
        // at the new centre stands turned that much: the kept block keeps
        // its centre, and each of its two panels moves about 2.5′.
        let view = view_at(41.25, 351.5);
        let before = grid(2, 1, 15);
        let pressed = pressed(&view, &mosaic(&view, &before), Press::Add(Side::Right));
        let frame = view.frame.as_ref().unwrap();
        let spacing = Spacing {
            train: &frame.train,
            field: frame.field,
            overlap_percent: 15,
            angle_deg: 351.5,
        };
        let block = spacing.half_step(pressed.centre, Side::Left).unwrap();
        assert!(apart(view.saved(), block) < 0.001);
        for moved in kept_moves(
            &view,
            (view.saved(), &before),
            (pressed.centre, &grid(3, 1, 15)),
            (0, 0),
        ) {
            assert!((120.0..180.0).contains(&moved), "a panel moved {moved}″");
        }
    }

    #[test]
    fn a_plus_and_a_minus_on_one_side_undo_each_other() {
        for (dec_degrees, angle) in [(41.25, 351.5), (0.0, 0.0), (70.0, 351.5)] {
            let view = view_at(dec_degrees, angle);
            for side in Side::ALL {
                for start in [
                    single_frame(&view),
                    mosaic(&view, &grid(2, 2, 20)),
                    mosaic(&view, &round(1, (2, 2), &[1, 2, 3, 4])),
                ] {
                    let grown = pressed(&view, &start, Press::Add(side));
                    let back = pressed(&view, &grown, Press::Remove(side));
                    assert_eq!(back.layout, start.layout, "{dec_degrees} {side:?}");
                    assert!(
                        apart(start.centre, back.centre) < 0.001,
                        "{dec_degrees} {angle} {side:?}: {}″",
                        apart(start.centre, back.centre)
                    );
                }
            }
        }
    }

    #[test]
    fn a_minus_that_leaves_one_panel_makes_a_single_frame_at_that_panels_centre() {
        let view = view();
        for (pair, side, kept) in [
            (grid(2, 1, 15), Side::Right, (0, 0)),
            (grid(2, 1, 15), Side::Left, (0, 1)),
            (grid(1, 2, 30), Side::Top, (1, 0)),
        ] {
            let pressed = pressed(&view, &mosaic(&view, &pair), Press::Remove(side));
            assert_eq!(pressed.layout, Layout::Single, "{side:?}");
            let (_, panel) = panel_centres(&view, view.saved(), &pair)
                .into_iter()
                .find(|(at, _)| *at == kept)
                .unwrap();
            assert!(apart(panel, pressed.centre) < 1e-6, "{side:?}");
        }
    }

    #[test]
    fn a_press_the_framing_cannot_take_changes_nothing() {
        let view = view();
        for (grid, press) in [
            (grid(8, 1, 15), Press::Add(Side::Right)),
            (grid(8, 1, 15), Press::Add(Side::Left)),
            (grid(1, 8, 15), Press::Add(Side::Bottom)),
            (grid(2, 1, 15), Press::Remove(Side::Top)),
            (round(1, (2, 1), &[2, 1]), Press::Remove(Side::Right)),
        ] {
            let start = mosaic(&view, &grid);
            assert_eq!(pressed(&view, &start, press), start, "{grid:?} {press:?}");
        }
        let start = single_frame(&view);
        assert_eq!(pressed(&view, &start, Press::Remove(Side::Left)), start);
        // One short of the limits, the press is taken.
        let seven = mosaic(&view, &grid(7, 1, 15));
        assert_eq!(
            pressed(&view, &seven, Press::Add(Side::Right)).layout,
            Layout::Mosaic(grid(8, 1, 15))
        );
        let no_frame = View {
            frame: None,
            ..view
        };
        let start = single_frame(&no_frame);
        assert_eq!(pressed(&no_frame, &start, Press::Add(Side::Right)), start);
    }

    #[test]
    fn a_plus_shows_below_8_on_its_axis_and_a_minus_above_1() {
        use Press::{Add, Remove};
        let on = |layout: Layout| Side::ALL.map(|side| offered(&layout, side, &Held::default()));
        assert_eq!(on(Layout::Single), Side::ALL.map(|side| vec![Add(side)]));
        assert_eq!(
            on(Layout::Mosaic(grid(2, 1, 15))),
            [
                vec![Add(Side::Left), Remove(Side::Left)],
                vec![Add(Side::Right), Remove(Side::Right)],
                vec![Add(Side::Top)],
                vec![Add(Side::Bottom)],
            ]
        );
        assert_eq!(
            on(Layout::Mosaic(grid(8, 1, 15))),
            [
                vec![Remove(Side::Left)],
                vec![Remove(Side::Right)],
                vec![Add(Side::Top)],
                vec![Add(Side::Bottom)],
            ]
        );
        assert_eq!(
            on(Layout::Mosaic(grid(1, 8, 15))),
            [
                vec![Add(Side::Left)],
                vec![Add(Side::Right)],
                vec![Remove(Side::Top)],
                vec![Remove(Side::Bottom)],
            ]
        );
    }

    /// The sides `grid` offers a **−** on, of a target stored as `stored`
    /// and saved as `saved`.
    fn minuses(grid: &Grid, stored: &Stored, saved: &Layout) -> Vec<Side> {
        let held = Held::of(&stored.light, saved);
        let layout = Layout::Mosaic(grid.clone());
        Side::ALL
            .into_iter()
            .filter(|side| offered(&layout, *side, &held).contains(&Press::Remove(*side)))
            .collect()
    }

    #[test]
    fn no_minus_on_a_side_that_holds_a_panel_with_frames() {
        let nine = grid(3, 3, 15);
        let saved = Layout::Mosaic(nine.clone());
        let on = |framed: &[(u16, u64)]| minuses(&nine, &mosaic_of(None, framed), &saved);
        assert_eq!(on(&[(5, 40), (1, 0)]), Side::ALL);
        // Panel 4 lies in the left column, 9 in the right one and the bottom
        // row.
        assert_eq!(on(&[(4, 1)]), [Side::Right, Side::Top, Side::Bottom]);
        assert_eq!(on(&[(4, 1), (9, 1)]), [Side::Top]);
    }

    #[test]
    fn no_minus_that_would_leave_one_framed_panel_that_is_not_the_stored_anchor() {
        let pair = grid(2, 1, 15);
        let saved = Layout::Mosaic(pair.clone());
        // Unframed, either panel can go; with frames on panel 1, the right −
        // would make a single frame of a panel whose frames rp cannot move.
        assert_eq!(
            minuses(&pair, &mosaic_of(None, &[(1, 0), (2, 0)]), &saved),
            [Side::Left, Side::Right]
        );
        assert_eq!(
            minuses(&pair, &mosaic_of(None, &[(1, 62), (2, 0)]), &saved),
            []
        );
        // As the anchor panel rp stores, its frames move back.
        let anchored = round(1, (2, 1), &[1, 2]);
        let saved = Layout::Mosaic(anchored.clone());
        assert_eq!(
            minuses(&anchored, &mosaic_of(Some(1), &[(1, 62), (2, 0)]), &saved),
            [Side::Right]
        );
        // Not as an anchor the page alone has given it.
        assert_eq!(
            minuses(&anchored, &mosaic_of(None, &[(1, 62), (2, 0)]), &saved),
            []
        );
    }

    #[test]
    fn no_minus_on_the_side_that_holds_the_anchor_panel_frames_or_none() {
        let grown = round(1, (3, 2), &[1, 2, 5, 3, 4, 6]);
        assert_eq!(
            minuses(&grown, &single(0), &Layout::Single),
            [Side::Right, Side::Bottom]
        );
    }

    #[test]
    fn while_the_frames_cannot_be_read_a_minus_takes_only_panels_the_page_added() {
        let unread = Stored::read("m-31", Err(TargetsError::Tool("refused".to_string())));
        let saved = round(1, (2, 1), &[1, 2]);
        let saved_layout = Layout::Mosaic(saved.clone());
        assert_eq!(minuses(&saved, &unread, &saved_layout), []);
        let grown = saved.grown(Side::Right).unwrap();
        assert_eq!(minuses(&grown, &unread, &saved_layout), [Side::Right]);
        // A target saved as a single frame has no panels: whatever the page
        // shows of them it added.
        assert_eq!(minuses(&saved, &unread, &Layout::Single), [Side::Right]);
    }

    /// Presses queue while a readout is out, so a fold keeps to what the
    /// drawing offers.
    #[test]
    fn a_minus_rp_would_refuse_changes_nothing_when_folded() {
        let view = view();
        let start = mosaic(&view, &round(1, (3, 1), &[1, 2, 3]));
        let stored = mosaic_of(Some(1), &[(1, 62), (2, 5), (3, 0)]);
        let held = Held::of(&stored.light, &start.layout);
        let once = view.press(start, Press::Remove(Side::Right), 15, &held);
        assert_eq!(once, mosaic(&view, &round(1, (2, 1), &[1, 2])));
        let twice = view.press(once.clone(), Press::Remove(Side::Right), 15, &held);
        assert_eq!(twice, once);
    }

    /// Each handle drawn in `html`: its press, and its place and the
    /// radius of the circle that takes its press, in the image's pixels.
    fn drawn_handles(html: &str) -> Vec<(String, f64, f64, f64)> {
        html.split(r#"<g class="handle "#)
            .skip(1)
            .map(|rest| {
                let attr = |name: &str| {
                    rest.split_once(&format!(r#"{name}=""#))
                        .and_then(|(_, rest)| rest.split('"').next())
                        .unwrap()
                        .to_string()
                };
                let place = attr("transform");
                let (x, y) = place
                    .strip_prefix("translate(")
                    .and_then(|rest| rest.strip_suffix(')'))
                    .and_then(|rest| rest.split_once(' '))
                    .unwrap();
                let radius = rest
                    .split_once(r#"<circle class="handle-hit" r=""#)
                    .and_then(|(_, rest)| rest.split('"').next())
                    .unwrap();
                (
                    attr("data-handle"),
                    x.parse().unwrap(),
                    y.parse().unwrap(),
                    radius.parse().unwrap(),
                )
            })
            .collect()
    }

    fn live(view: &View, layout: &Layout, zoom: Option<ViewBox>) -> String {
        let stored = single(0);
        live_markup(
            view,
            &Move::default(),
            layout,
            zoom,
            view.saved_centre(),
            &stored,
            Wider::Unasked,
        )
        .into_string()
    }

    #[test]
    fn the_handles_lie_just_outside_each_sides_middle_a_twelfth_of_the_height_shown_across() {
        let view = view();
        let shown = view.view_box(&Layout::Single);
        let html = live(&view, &Layout::Single, None);
        let handles = drawn_handles(&html);
        assert_eq!(
            handles.iter().map(|h| h.0.as_str()).collect::<Vec<_>>(),
            ["add-left", "add-right", "add-top", "add-bottom"]
        );
        let corners = view
            .outer_corners(view.saved_centre(), &Layout::Single)
            .unwrap();
        let [top_left, top_right, bottom_right, bottom_left] = corners;
        let middle = |a: Pixel, b: Pixel| (f64::midpoint(a.x, b.x), f64::midpoint(a.y, b.y));
        let mids = [
            middle(top_left, bottom_left),
            middle(top_right, bottom_right),
            middle(top_left, top_right),
            middle(bottom_left, bottom_right),
        ];
        let centre = view.projection.pixel(view.saved()).unwrap();
        for ((press, x, y, radius), (mx, my)) in handles.iter().zip(mids) {
            assert!(
                close(*radius, shown.height / 24.0, 0.01),
                "{press}: {radius}"
            );
            // A radius and a quarter beyond the side's middle, away from the
            // frame's centre.
            let beyond = (x - mx).hypot(y - my);
            assert!(close(beyond, radius * 1.25, 0.02), "{press}: {beyond}");
            let out = (mx - centre.x).hypot(my - centre.y);
            assert!(
                (x - centre.x).hypot(y - centre.y) > out,
                "{press} lies inside the frame"
            );
        }
        // Zoomed to the narrowest, the handles stay a twelfth of the height
        // shown.
        let zoom = ViewBox {
            x: 525.0,
            y: 350.0,
            width: 150.0,
            height: 100.0,
        };
        let zoomed = live(&view, &Layout::Single, Some(zoom));
        let shown = view.zoom_of(&Layout::Single, zoom);
        for (press, _, _, radius) in drawn_handles(&zoomed) {
            assert!(
                close(radius, shown.height / 24.0, 0.01),
                "{press}: {radius}"
            );
        }
        // Each a focusable button, named for what it does.
        assert!(
            html.contains(
                r#"<g class="handle add" data-handle="add-right" role="button" tabindex="0" aria-label="Add a column on the right" transform="#
            ),
            "{html}"
        );
        assert!(
            html.contains("<title>Add a column on the right</title>"),
            "{html}"
        );
        // In the group the drag moves, after the frame.
        let movable = html
            .split(r#"<g class="frame-movable" id="frame-movable">"#)
            .nth(1)
            .unwrap();
        assert!(
            movable.find("<polygon").unwrap() < movable.find(r#"<g class="handles">"#).unwrap()
        );
    }

    #[test]
    fn a_mosaics_handles_are_side_by_side_on_the_sides_that_can_shrink() {
        let view = view();
        let html = live(&view, &Layout::Mosaic(grid(2, 1, 15)), None);
        let handles = drawn_handles(&html);
        assert_eq!(
            handles.iter().map(|h| h.0.as_str()).collect::<Vec<_>>(),
            [
                "add-left",
                "remove-left",
                "add-right",
                "remove-right",
                "add-top",
                "add-bottom"
            ]
        );
        // On the right, the + above the −, a radius and a bit apart from the
        // side's middle each way; neither covers the other.
        let (_, ax, ay, radius) = handles[2].clone();
        let (_, rx, ry, _) = handles[3].clone();
        assert!(ay < ry, "the + is above the −");
        assert!(close((ax - rx).hypot(ay - ry), radius * 2.3, 0.02));
        assert!(html.contains(r#"<g class="handle remove" data-handle="remove-right""#));
        assert!(html.contains(r#"<path class="handle-glyph" d="M -"#));
        // Without a frame, the cross has no handles.
        let no_frame = View {
            frame: None,
            ..view
        };
        assert!(!live(&no_frame, &Layout::Single, None).contains(r#"<g class="handle"#));
    }

    #[tokio::test]
    async fn the_readout_of_a_plus_answers_the_pair_the_bar_and_the_view_shown() {
        let html = readout_of(with(&[("overlap", "20"), ("handles", "add-right")])).await;
        let (live, bar) = html.split_once(r#"<div id="framing-grid""#).unwrap();
        // The bar out of band: the grid 2 × 1 round panel 1, and the single
        // frame's view as the zoom, which the drawing still shows. Not
        // Overlap, whose choice stays the operator's.
        let single = view().view_box(&Layout::Single);
        assert!(!bar.contains(r#"name="overlap""#), "{html}");
        assert!(
            bar.starts_with(r#" hx-swap-oob="innerHTML">2 × 1<input type="hidden" name="grid" value="2x1"><input type="hidden" name="numbers" value="1 2"><input type="hidden" name="anchor" value="1"></div>"#),
            "{html}"
        );
        assert!(
            bar.contains(&format!(
                r#"<div id="framing-zoom-field" hx-swap-oob="innerHTML"><input type="hidden" name="zoom" value="{single}"></div>"#
            )),
            "{html}"
        );
        assert!(
            live.contains(&format!(
                r#"viewBox="{single}" data-fit="0.00 0.00 1200.00 800.00""#
            )),
            "{html}"
        );
        assert!(live.contains(r#"<input type="hidden" name="handles" value="">"#));
        // Panel 1 is the frame, where the saved frame lies, and panel 2 the
        // bar's overlap from it.
        let points = |centre: SkyPoint| {
            sky::frame_points(&view().projection, centre, field(), 351.5).unwrap()
        };
        let pair = Grid {
            overlap_percent: 20,
            ..round(1, (2, 1), &[1, 2])
        };
        let placed = view().panels(view().saved_centre(), &pair).unwrap().panels;
        assert_eq!(
            panel_polygons(live, "frame panel"),
            [
                ("1".to_string(), points(view().saved())),
                ("2".to_string(), points(SkyPoint::from(placed[1].centre)))
            ],
            "{html}"
        );
        // At the target's centre, which the press leaves where it is.
        assert!(
            live.contains("RA 0.7000 h · Dec +41.250° · the saved centre"),
            "{html}"
        );
        // And the frames Apply moves into it.
        assert!(
            live.contains("62 frames taken · Apply moves them to panel 1 (m-31--p1)"),
            "{html}"
        );
    }

    #[tokio::test]
    async fn a_press_that_leaves_a_mosaic_one_answers_the_grid_and_leaves_the_zoom() {
        let html = readout_of(with(&[
            ("grid", "2x1"),
            ("overlap", "15"),
            ("zoom", "500 300 200 133.33"),
            ("handles", "add-right add-bottom"),
        ]))
        .await;
        assert!(html.contains(r#"<div id="framing-grid" hx-swap-oob="innerHTML">3 × 2<input type="hidden" name="grid" value="3x2"><input type="hidden" name="numbers" value="1 2 3 4 5 6"><input type="hidden" name="anchor" value=""></div>"#), "{html}");
        assert!(!html.contains("framing-zoom-field"), "{html}");
        assert!(
            html.contains(r#"viewBox="500.00 300.00 200.00 133.33""#),
            "{html}"
        );
        assert_eq!(panel_polygons(&html, "frame panel").len(), 6, "{html}");
    }

    /// The readout of `form` for a target rp stores as `target`.
    async fn readout_for(target: Value, form: Vec<(String, String)>) -> String {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_get_target()
            .returning(move |_| Ok(target.clone()));
        body_of(readout(targets, form).await).await
    }

    /// Readout by readout, the bar's answer is what the next form carries.
    #[tokio::test]
    async fn a_grids_numbers_and_anchor_panel_go_from_readout_to_readout() {
        let mut form = with(&[]);
        for (handles, grown) in [
            ("add-left", round(1, (2, 1), &[2, 1])),
            (
                "add-right add-bottom",
                round(1, (3, 2), &[2, 1, 3, 4, 5, 6]),
            ),
            ("remove-left", round(1, (2, 2), &[1, 3, 5, 6])),
            ("", round(1, (2, 2), &[1, 3, 5, 6])),
        ] {
            let answered = {
                let mut asked = form.clone();
                asked.push(("handles".to_string(), handles.to_string()));
                asked.push(("dx".to_string(), "10".to_string()));
                readout_for(stored_target(), asked).await
            };
            let numbers: Vec<u16> = panel_polygons(&answered, "frame panel")
                .iter()
                .map(|(number, _)| number.parse().unwrap())
                .collect();
            assert_eq!(numbers, grown.numbers, "{handles}");
            form.extend(hidden_inputs(&answered));
            assert_eq!(
                parse_layout(&form, &view()).unwrap(),
                Layout::Mosaic(grown),
                "{handles}"
            );
        }
    }

    #[tokio::test]
    async fn the_readout_draws_no_minus_for_the_panels_rp_counts_frames_of() {
        let grown = round(1, (3, 1), &[3, 1, 2]);
        let saved = View {
            saved_layout: Layout::Mosaic(grown.clone()),
            ..view()
        };
        let handles = async |framed: &[(u16, u64)], presses: &str| {
            let mut form = pairs(&saved, &Move::default());
            form.extend(asking_for(&grown));
            form.push(("handles".to_string(), presses.to_string()));
            let html = readout_for(stored_mosaic(&grown, framed), form).await;
            drawn_handles(&html)
                .into_iter()
                .map(|(press, ..)| press)
                .filter(|press| press.starts_with("remove"))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            handles(&[(1, 62)], "").await,
            ["remove-left", "remove-right"]
        );
        assert_eq!(handles(&[(1, 62), (3, 1)], "").await, ["remove-right"]);
        // A − pressed as the panel took its first frame takes nothing away.
        assert_eq!(
            handles(&[(1, 62), (3, 1)], "remove-left").await,
            ["remove-right"]
        );
    }

    #[tokio::test]
    async fn a_minus_to_one_panel_answers_a_blank_grid_keeping_the_view_shown() {
        let html = readout_of(with(&[
            ("grid", "2x1"),
            ("overlap", "15"),
            ("handles", "remove-right"),
        ]))
        .await;
        assert!(
            html.contains(
                r#"<div id="framing-grid" hx-swap-oob="innerHTML"><input type="hidden" name="grid" value=""></div>"#
            ),
            "{html}"
        );
        // The whole image the mosaic showed, kept as the zoom of the single
        // frame, whose view the drawing carries.
        assert!(
            html.contains(r#"<div id="framing-zoom-field" hx-swap-oob="innerHTML"><input type="hidden" name="zoom" value="0.00 0.00 1200.00 800.00"></div>"#),
            "{html}"
        );
        let single = view().view_box(&Layout::Single);
        assert!(
            html.contains(&format!(
                r#"viewBox="0.00 0.00 1200.00 800.00" data-fit="{single}""#
            )),
            "{html}"
        );
        // Zoomed to the single frame's own view, the minus answers it blank.
        let html = readout_of(with(&[
            ("grid", "2x1"),
            ("overlap", "15"),
            ("zoom", &single.to_string()),
            ("handles", "remove-right"),
        ]))
        .await;
        assert!(
            html.contains(r#"<div id="framing-zoom-field" hx-swap-oob="innerHTML"><input type="hidden" name="zoom" value=""></div>"#),
            "{html}"
        );
        // The frame where panel 1 was.
        let pair =
            mosaic_panels(&grid(2, 1, 15).block("main"), 0.7, 41.25, field(), 351.5).unwrap();
        let frame = sky::frame_points(
            &view().projection,
            SkyPoint::from(pair.panels[0].centre),
            field(),
            351.5,
        )
        .unwrap();
        assert!(
            html.contains(&format!(r#"<polygon class="frame" points="{frame}""#)),
            "{html}"
        );
    }

    #[tokio::test]
    async fn a_readout_without_a_press_answers_nothing_in_the_bar() {
        let html = readout_of(with(&[("grid", "2x1"), ("overlap", "15")])).await;
        assert!(!html.contains("hx-swap-oob"), "{html}");
    }

    #[tokio::test]
    async fn a_readout_of_handles_it_cannot_read_is_a_bad_request() {
        let response = readout(MockTargetsClient::new(), with(&[("handles", "add-middle")])).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            body_of(response).await,
            r#"handles names no press of a handle: "add-middle""#
        );
    }

    #[tokio::test]
    async fn apply_folds_a_press_not_yet_read_out() {
        let mut targets = MockTargetsClient::new();
        // The saved centre exactly as rp gave it: a + on a single frame
        // moves none.
        targets
            .expect_update_target()
            .withf(|_, fields| {
                fields.get("ra_hours") == Some(&json!(0.7))
                    && fields.get("dec_degrees") == Some(&json!(41.25))
                    && fields.get("mosaic")
                        == Some(&json!({ "train_id": "main", "columns": 2, "rows": 1,
                                         "overlap_percent": 15, "numbers": [1, 2],
                                         "anchor": 1 }))
            })
            .times(1)
            .returning(|_, _| Ok(()));
        let form = with(&[("handles", "add-right")]);
        let response = apply(targets, form).await;
        assert!(response.headers().get("HX-Trigger").is_some());
    }

    #[tokio::test]
    async fn apply_folds_a_minus_by_the_frames_rp_counts_as_it_is_pressed() {
        let grown = round(1, (3, 1), &[3, 1, 2]);
        let saved = View {
            saved_layout: Layout::Mosaic(grown.clone()),
            ..view()
        };
        for (framed, kept) in [
            (&[(1, 62)][..], round(1, (2, 1), &[1, 2])),
            (&[(1, 62), (3, 1)][..], grown.clone()),
        ] {
            let target = stored_mosaic(&grown, framed);
            let mut targets = MockTargetsClient::new();
            targets
                .expect_get_target()
                .times(1)
                .returning(move |_| Ok(target.clone()));
            let block = json!(kept.block("main"));
            targets
                .expect_update_target()
                .withf(move |_, fields| fields.get("mosaic") == Some(&block))
                .times(1)
                .returning(|_, _| Ok(()));
            let mut form = pairs(&saved, &Move::default());
            form.extend(asking_for(&grown));
            form.push(("handles".to_string(), "remove-left".to_string()));
            let response = apply(targets, form).await;
            assert!(response.headers().get("HX-Trigger").is_some(), "{framed:?}");
        }
    }

    #[tokio::test]
    async fn an_apply_of_a_minus_whose_frames_cannot_be_read_writes_nothing() {
        // No expect_update_target: a write would panic the mock.
        let mut targets = MockTargetsClient::new();
        targets
            .expect_get_target()
            .returning(|_| Err(TargetsError::Unavailable("connection refused".to_string())));
        let mut form = pairs(&mosaic_view(), &Move::default());
        form.extend(asking_for(&grid(2, 2, 15)));
        form.push(("handles".to_string(), "remove-left".to_string()));
        let html = body_of(apply(targets, form).await).await;
        assert!(
            html.contains(
                "The target cannot be read: rp's target tools are unavailable: connection refused"
            ),
            "{html}"
        );
    }

    /// Without them the new target's panels would lie round the middle of
    /// its grid, not where the drawing showed them.
    #[tokio::test]
    async fn save_as_a_new_target_sends_a_grown_grids_numbers_and_anchor_panel() {
        let mut targets = MockTargetsClient::new();
        targets.expect_get_target().returning(|_| Ok(original()));
        listed(&mut targets, &[]);
        targets
            .expect_add_target()
            .withf(|fields| {
                fields["ra_hours"] == json!(0.7)
                    && fields["dec_degrees"] == json!(41.25)
                    && fields["mosaic"]
                        == json!({ "train_id": "main", "columns": 3, "rows": 1,
                                   "overlap_percent": 15, "numbers": [3, 1, 2], "anchor": 1 })
            })
            .times(1)
            .returning(|_| Ok(json!({ "slug": "m-31-mosaic", "created": true })));
        targets.expect_update_target().returning(|_, _| Ok(()));
        let mut form = pairs(&view(), &Move::default());
        form.extend(asking_for(&round(1, (2, 1), &[1, 2])));
        form.push(("handles".to_string(), "add-left".to_string()));
        let response = save_as_new(targets, form).await;
        assert!(response.headers().get("HX-Trigger").is_some());
    }

    // --- the widest view and the wider survey image ------------------------------

    /// rig2's 1200 × 800 survey image four times round its centre.
    const WIDEST: &str = "-1800.00 -1200.00 4800.00 3200.00";

    #[test]
    fn the_widest_view_is_four_times_the_image_round_its_centre() {
        assert_eq!(view().widest().to_string(), WIDEST);
    }

    /// The centre `east` arcminutes east of the saved one.
    fn east_by(view: &View, east: f64) -> Centre {
        view.reached(&Move {
            east,
            ..Move::default()
        })
        .unwrap()
    }

    /// A single frame whose handles alone pass its own part of the image
    /// widens its view to hold them, though the frame itself lies within the
    /// part.
    #[test]
    fn a_single_frame_whose_handles_pass_its_own_part_widens_its_view_to_hold_them() {
        let view = view();
        let own = view.view_box(&Layout::Single);
        // 280′ east puts the frame's left end about 17 pixels inside the
        // part, its + beyond it.
        let centre = east_by(&view, 280.0);
        let framed = view.framing_bounds(centre, &Layout::Single).unwrap();
        assert!(own.holds(framed), "{framed:?} {own:?}");
        assert!(
            !own.holds(framed.grown(own.height * 2.25 / 24.0)),
            "the + lies within the part: {framed:?}"
        );
        let fit = view.fit_view(centre, &Layout::Single);
        assert!(fit.width > own.width, "{fit:?}");
        assert!(fit.holds(own.bounds()), "{fit:?}");
        assert!(
            fit.holds(framed.grown(HANDLES_MARGIN * fit.height)),
            "{fit:?}"
        );
        // The frame in its own part, handles and all, keeps the part.
        let home = view.saved_centre();
        assert!(same_view(view.fit_view(home, &Layout::Single), own));
    }

    /// And every handle the drawing draws in that view lies within it.
    #[test]
    fn the_handles_of_a_frame_dragged_off_centre_lie_within_the_view_fit_returns_to() {
        let view = view();
        let centre = east_by(&view, 280.0);
        let fit = view.fit_view(centre, &Layout::Single);
        let stored = single(0);
        let html = live_markup(
            &view,
            &Move {
                east: 280.0,
                ..Move::default()
            },
            &Layout::Single,
            None,
            centre,
            &stored,
            Wider::Unasked,
        )
        .into_string();
        let handles = drawn_handles(&html);
        assert_eq!(handles.len(), 4, "{html}");
        for (press, x, y, radius) in handles {
            let reach = Bounds {
                left: x - radius,
                top: y - radius,
                right: x + radius,
                bottom: y + radius,
            };
            assert!(fit.holds(reach), "{press} at {x}, {y} outside {fit:?}");
        }
    }

    #[test]
    fn a_mosaic_wider_than_the_image_carries_a_view_wider_than_it_that_holds_its_handles() {
        let view = view();
        let five = &Layout::Mosaic(grid(5, 1, 15));
        let centre = view.saved_centre();
        let fit = view.fit_view(centre, five);
        assert!(fit.width > 1200.0, "{fit:?}");
        let framed = view.framing_bounds(centre, five).unwrap();
        assert!(
            fit.holds(framed.grown(HANDLES_MARGIN * fit.height)),
            "{fit:?}"
        );
        assert!(view.widest().holds(fit.bounds()), "{fit:?}");
    }

    /// A grid laid out round an anchor panel at its corner or its edge lies
    /// to one side of the target, and its panels turn with north, so at a
    /// high declination an inner panel's corner reaches past the outer four.
    #[test]
    fn a_grid_round_an_anchor_panel_lies_with_its_handles_within_the_view_fit_returns_to() {
        for (dec_degrees, angle) in [(0.0, 0.0), (41.25, 351.5), (41.25, 30.0), (80.0, 45.0)] {
            let view = view_at(dec_degrees, angle);
            let centre = view.saved_centre();
            for (columns, rows) in [(2, 1), (1, 2), (3, 2), (2, 4), (4, 1), (4, 4)] {
                let cells = u16::from(columns) * u16::from(rows);
                for anchor in 1..=cells {
                    let grid = Grid {
                        anchor: Some(anchor),
                        ..grid(columns, rows, 15)
                    };
                    let layout = Layout::Mosaic(grid.clone());
                    let fit = view.fit_view(centre, &layout);
                    let case = format!("{grid:?} at {dec_degrees}°, {angle}°: {fit:?}");
                    assert!(fit.width < view.widest().width, "{case}");
                    let corners: Vec<Pixel> = view
                        .panels(centre, &grid)
                        .unwrap()
                        .panels
                        .iter()
                        .flat_map(|panel| panel.corners)
                        .map(|corner| pixel_of(&view, corner))
                        .collect();
                    let framed = Bounds::of(&corners).unwrap();
                    assert!(fit.holds(framed), "{framed:?} outside {case}");
                    for (press, x, y, radius) in drawn_handles(&live(&view, &layout, None)) {
                        let reach = Bounds {
                            left: x - radius,
                            top: y - radius,
                            right: x + radius,
                            bottom: y + radius,
                        };
                        assert!(fit.holds(reach), "{press} at {x}, {y} outside {case}");
                    }
                    // And the readout asks for the wider image once a corner
                    // passes the survey image.
                    let image = view.projection.whole_view();
                    assert!(
                        image.holds(framed) || view.reaches_past(image, centre, &layout),
                        "{framed:?}: {case}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_framings_view_is_never_wider_than_the_widest_view() {
        let small = View {
            projection: ImageProjection {
                width_px: 100,
                height_px: 75,
                ..view().projection
            },
            ..view()
        };
        let fit = small.fit_view(small.saved_centre(), &Layout::Mosaic(grid(8, 8, 10)));
        assert!(same_view(fit, small.widest()), "{fit:?}");
    }

    #[test]
    fn the_drawing_draws_the_plain_field_over_the_widest_view_under_both_images() {
        let html = live(&view(), &Layout::Single, None);
        assert!(
            html.contains(
                r##"<rect class="plain-field" x="-1800.00" y="-1200.00" width="4800.00" height="3200.00" fill="#050507"></rect><use href="#framing-wider-image"></use><use href="#framing-image"></use>"##
            ),
            "{html}"
        );
        assert!(
            html.contains(&format!(r#"data-widest="{WIDEST}""#)),
            "{html}"
        );
    }

    #[test]
    fn wider_reads_as_the_state_it_names_and_refuses_any_other() {
        assert_eq!(parse_wider(&with(&[])).unwrap(), Wider::Unasked);
        for wider in Wider::ALL {
            assert_eq!(
                parse_wider(&with(&[("wider", wider.word())])).unwrap(),
                wider
            );
        }
        assert_eq!(
            parse_wider(&with(&[("wider", "pending")])).unwrap_err(),
            r#"wider is none of blank, none, asked, held and failed: "pending""#
        );
    }

    #[tokio::test]
    async fn a_readout_of_a_wider_it_cannot_read_is_a_bad_request() {
        let response = readout(MockTargetsClient::new(), with(&[("wider", "soon")])).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn levels_read_as_two_whole_values_and_blank_as_none() {
        assert_eq!(parse_levels(&with(&[])).unwrap(), None);
        assert_eq!(parse_levels(&with(&[("levels", "")])).unwrap(), None);
        assert_eq!(
            parse_levels(&with(&[("levels", "1834 9321")])).unwrap(),
            Some(Levels {
                low: 1834,
                high: 9321
            })
        );
        for garbled in ["1834", "1834 9321 2", "low high", "1.5 9"] {
            assert_eq!(
                parse_levels(&with(&[("levels", garbled)])).unwrap_err(),
                format!("levels is not two whole values: {garbled:?}")
            );
        }
    }

    fn survey_named(backend: &str) -> Survey {
        Survey {
            name: "CDS/P/DSS2/color".to_string(),
            backend: backend.to_string(),
            credit: "CDS hips2fits".to_string(),
        }
    }

    fn image_of(survey: Option<Survey>) -> Background {
        Background::Image(SurveyImage {
            frame: SurveyFrame {
                survey,
                ..survey_frame()
            },
            png: Vec::new(),
            levels: None,
        })
    }

    #[test]
    fn the_view_takes_a_wider_image_only_round_a_survey_image_from_hips2fits() {
        assert_eq!(
            Wider::starting_on(&image_of(Some(survey_named("hips2fits")))),
            Wider::Unasked
        );
        assert_eq!(
            Wider::starting_on(&image_of(Some(survey_named("skyview")))),
            Wider::Never
        );
        assert_eq!(Wider::starting_on(&image_of(None)), Wider::Never);
        assert_eq!(
            Wider::starting_on(&Background::Plain("no camera".to_string(), false)),
            Wider::Never
        );
    }

    #[test]
    fn a_drawing_reaches_past_the_image_by_its_view_or_by_the_framings_handles() {
        let view = view();
        let home = view.saved_centre();
        let single = view.view_box(&Layout::Single);
        assert!(!view.reaches_past(single, home, &Layout::Single));
        let wide = ViewBox {
            x: -10.0,
            ..view.projection.whole_view()
        };
        assert!(view.reaches_past(wide, home, &Layout::Single));
        // A frame whose handles pass the image's edge, the view within it.
        let edge = east_by(&view, 400.0);
        assert!(view.reaches_past(single, edge, &Layout::Single));
        // No frame, no handles: the view alone.
        let crossed = View {
            frame: None,
            ..view
        };
        assert!(!crossed.reaches_past(single, edge, &Layout::Single));
    }

    /// The readout of `form` with `wider` at `state`.
    async fn readout_with_wider(fields: &[(&str, &str)], wider: Wider) -> String {
        let mut form = with(fields);
        form.push(("wider".to_string(), wider.word().to_string()));
        readout_of(form).await
    }

    const ASKS: &str = r#"<div class="framing-wider awaiting" id="framing-wider" hx-swap-oob="outerHTML" hx-get="/targets/m-31/frame/wider" hx-include="closest form" hx-trigger="load" hx-swap="outerHTML"><input type="hidden" name="wider" value="asked"><p class="load-waiting"><span class="spinner" aria-hidden="true"></span>Taking a wider survey image…</p>"#;

    #[tokio::test]
    async fn the_readout_past_the_image_asks_for_the_wider_image_only_while_it_is_unasked() {
        let past = [("zoom", "-600 -400 2400 1600")];
        let html = readout_with_wider(&past, Wider::Unasked).await;
        assert!(html.contains(ASKS), "{html}");
        for wider in [Wider::Never, Wider::Asked, Wider::Held, Wider::Failed] {
            let html = readout_with_wider(&past, wider).await;
            assert!(!html.contains(r#"id="framing-wider""#), "{wider:?}: {html}");
        }
        // Within the image, nothing asks.
        let html = readout_with_wider(&[("zoom", "500 300 200 133.33")], Wider::Unasked).await;
        assert!(!html.contains(r#"id="framing-wider""#), "{html}");
        // A framing whose handles pass it does, the view within it.
        let html = readout_with_wider(
            &[
                ("grid", "5x1"),
                ("overlap", "15"),
                ("zoom", "500 300 200 133.33"),
            ],
            Wider::Unasked,
        )
        .await;
        assert!(html.contains(ASKS), "{html}");
    }

    fn hips2fits_frame() -> SurveyFrame {
        SurveyFrame {
            survey: Some(survey_named("hips2fits")),
            ..survey_frame()
        }
    }

    #[tokio::test]
    async fn the_view_starts_the_slot_unasked_over_hips2fits_and_at_none_otherwise() {
        let slot = |wider: &str| {
            format!(
                r#"<div class="framing-wider" id="framing-wider"><input type="hidden" name="wider" value="{wider}"></div>"#
            )
        };
        let html = drawn(
            reads(context(rig2_field(), json!(351.5))),
            Some(survey(Ok(hips2fits_frame()))),
        )
        .await;
        assert!(html.contains(&slot("")), "{html}");
        let html = drawn(
            reads(context(rig2_field(), json!(351.5))),
            Some(survey(Ok(survey_frame()))),
        )
        .await;
        assert!(html.contains(&slot("none")), "{html}");
        let html = drawn(reads(context(rig2_field(), json!(351.5))), None).await;
        assert!(html.contains(&slot("none")), "{html}");
    }

    #[tokio::test]
    async fn a_view_opening_on_a_mosaic_wider_than_the_image_asks_for_the_wider_image() {
        let mut targets = MockTargetsClient::new();
        targets.expect_get_target().returning(|_| {
            let mut target = stored_target();
            target["mosaic"] = json!({"train_id": "main", "columns": 5, "rows": 1,
                                      "overlap_percent": 15});
            Ok(target)
        });
        targets
            .expect_target_context()
            .returning(|| Ok(context(rig2_field(), json!(351.5))));
        let html = drawn(targets, Some(survey(Ok(hips2fits_frame())))).await;
        assert!(
            html.contains(r#"<div class="framing-wider awaiting" id="framing-wider" hx-get="/targets/m-31/frame/wider""#),
            "{html}"
        );
    }

    #[tokio::test]
    async fn a_black_and_white_survey_image_writes_its_levels_and_a_colour_one_none() {
        let html = drawn(
            reads(context(rig2_field(), json!(351.5))),
            Some(survey(Ok(survey_frame()))),
        )
        .await;
        let levels =
            rusty_photon_preview::levels(&survey_frame().pixels, 1200, 800, FRAMING_PX).unwrap();
        assert!(
            html.contains(&format!(
                r#"<input type="hidden" name="levels" value="{} {}">"#,
                levels.low, levels.high
            )),
            "{html}"
        );
        let colour = SurveyFrame {
            planes: Planes::Rgb,
            pixels: vec![100; 960_000 * 3],
            ..survey_frame()
        };
        let html = drawn(
            reads(context(rig2_field(), json!(351.5))),
            Some(survey(Ok(colour))),
        )
        .await;
        assert!(!html.contains(r#"name="levels""#), "{html}");
    }

    /// The wider image's answer to `form` from `camera`.
    async fn wider_of(
        camera: Option<Arc<MockSurveyCamera>>,
        form: Vec<(String, String)>,
    ) -> Response {
        framing_wider(
            State(state(MockTargetsClient::new(), camera)),
            Path("m-31".to_string()),
            Query(form),
        )
        .await
    }

    /// A camera answering the wider field of `view()`, four times its
    /// 16° width, with `result`.
    fn wider_survey(result: Result<SurveyFrame, SurveyError>) -> Arc<MockSurveyCamera> {
        let mut camera = MockSurveyCamera::new();
        camera
            .expect_frame()
            .withf(|centre, field| {
                *centre == SkyPoint::from_hours(0.7, 41.25)
                    && *field == FrameField::Width(4.0 * 1200.0 * 48.0 / 3600.0)
            })
            .return_once(move |_, _| result);
        Arc::new(camera)
    }

    /// The survey frame scaled up four times: the same pixels at 192″.
    fn wider_frame() -> SurveyFrame {
        SurveyFrame {
            arcsec_per_px_x: 192.0,
            arcsec_per_px_y: 192.0,
            pixels: (0..1_920_000).step_by(2).collect(),
            ..survey_frame()
        }
    }

    #[tokio::test]
    async fn the_wider_image_lies_four_times_the_image_round_its_centre_and_asks_for_the_readout() {
        let response = wider_of(Some(wider_survey(Ok(wider_frame()))), with(&[])).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get("HX-Trigger-After-Swap").unwrap(),
            r##"{"readout":{"target":"#framing-stage"}}"##
        );
        assert!(response.headers().get("HX-Trigger").is_none());
        let html = body_of(response).await;
        assert!(
            html.starts_with(r#"<div class="framing-wider" id="framing-wider"><input type="hidden" name="wider" value="held"><svg class="framing-defs""#),
            "{html}"
        );
        assert!(
            html.contains(r#"preserveAspectRatio="none""#)
                && html.contains(r#"x="-1800.00" y="-1200.00" width="4800.00" height="3200.00""#),
            "{html}"
        );
        assert!(html.contains(r#"<g id="framing-wider-image">"#), "{html}");
    }

    /// The wider image is stretched between the survey image's
    /// levels, so the same survey value is the same grey in both.
    #[tokio::test]
    async fn the_wider_image_is_rendered_at_the_survey_images_levels() {
        let levels = Levels {
            low: 1000,
            high: 50_000,
        };
        let html = body_of(
            wider_of(
                Some(wider_survey(Ok(wider_frame()))),
                with(&[("levels", "1000 50000")]),
            )
            .await,
        )
        .await;
        let png = rusty_photon_preview::render_png_with_levels(
            &wider_frame().pixels,
            1200,
            800,
            FRAMING_PX,
            levels,
        )
        .unwrap();
        let own =
            rusty_photon_preview::render_png(&wider_frame().pixels, 1200, 800, FRAMING_PX).unwrap();
        assert_ne!(png, own, "the levels must differ from the frame's own");
        let encoded = base64::engine::general_purpose::STANDARD.encode(&png);
        assert!(
            html.contains(&encoded),
            "not drawn at the survey image's levels"
        );
        // Without levels, its own percentiles.
        let html = body_of(wider_of(Some(wider_survey(Ok(wider_frame()))), with(&[])).await).await;
        let encoded = base64::engine::general_purpose::STANDARD.encode(&own);
        assert!(html.contains(&encoded), "not drawn at its own percentiles");
    }

    #[tokio::test]
    async fn a_wider_image_not_four_times_the_image_is_refused_without_retry() {
        let html = body_of(
            wider_of(
                Some(wider_survey(Ok(SurveyFrame {
                    arcsec_per_px_x: 150.0,
                    arcsec_per_px_y: 150.0,
                    ..wider_frame()
                }))),
                with(&[]),
            )
            .await,
        )
        .await;
        assert_eq!(
            html,
            r#"<div class="framing-wider" id="framing-wider"><input type="hidden" name="wider" value="failed"><p class="sky-note sky-problem">The wider survey image could not be had: the survey camera's frame cannot be drawn on: it is 50.00° × 33.33°, not four times the survey image's 16.00° × 10.67°</p></div>"#
        );
    }

    #[tokio::test]
    async fn a_wider_image_the_camera_cannot_give_says_why_with_retry() {
        let html = body_of(
            wider_of(
                Some(wider_survey(Err(SurveyError::Failed(
                    "survey refused the request (status 400): too wide".to_string(),
                )))),
                with(&[]),
            )
            .await,
        )
        .await;
        assert!(
            html.starts_with(r##"<div class="framing-wider" id="framing-wider"><input type="hidden" name="wider" value="failed"><p class="sky-note sky-problem">The wider survey image could not be had: the survey camera's exposure failed: survey refused the request (status 400): too wide <button class="link framing-retry" type="button" hx-get="/targets/m-31/frame/wider" hx-target="#framing-wider" hx-swap="outerHTML" hx-include="closest form">Retry</button>"##),
            "{html}"
        );
    }

    #[tokio::test]
    async fn a_wider_image_without_a_survey_camera_says_so_without_retry() {
        let html = body_of(wider_of(None, with(&[])).await).await;
        assert!(
            html.contains("could not be had: no survey camera is configured (survey_camera)</p>"),
            "{html}"
        );
        assert!(!html.contains("Retry"), "{html}");
    }

    #[tokio::test]
    async fn a_wider_image_of_a_form_it_cannot_read_is_a_bad_request() {
        let response = wider_of(Some(untouched_survey()), with(&[("levels", "dark")])).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let response = wider_of(
            Some(untouched_survey()),
            vec![("width".to_string(), "1200".to_string())],
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
}
