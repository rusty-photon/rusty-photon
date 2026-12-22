//! The framing view, `GET /targets/{slug}/frame` (`docs/services/ui-htmx.md`
//! § The framing view): a page of its own on which the operator drags the
//! target's frame, or its mosaic's panels, over the survey image and
//! applies the new centre.
//!
//! The page answers from rp's reads alone — the target's name and the
//! train in its bar, **Cancel**, an **Apply** not yet pressable — with a
//! placeholder that loads the view, `GET /targets/{slug}/frame/view`, once
//! it has rendered: the view takes a survey frame, and a target's first, a
//! `SkyView` cutout the instance has not cached, takes up to two minutes.
//! The view draws from the sky's facts ([`sky::sky_facts`]): the target,
//! the imaging train's frame (a mosaic's own train's) at the angle the train
//! frames it at, and the survey image pointed at the saved centre, or the
//! plain field. Its form carries what the drawing is in — the saved centre,
//! the image's projection round it, the frame and the saved mosaic's grid —
//! beside the move and the framing asked for (**Single | Mosaic**, the
//! grid, **Overlap**), so the readout and Apply place a drag on the sky
//! without another survey frame. The frame, or the mosaic's grid, carries a
//! **+** on each side and a **−** where a column or row can go, whose
//! presses the form carries in `handles`:
//!
//! - `GET /targets/{slug}/frame/readout` folds the drag (`dx`, `dy`, in the
//!   image's pixels) into the move (`east`, `north`, arcminutes on the
//!   saved centre's tangent plane) through the image's projection, then
//!   each press, which adds or takes away a column or row and moves the
//!   centre half a step so the panels kept keep their place, and answers
//!   the drawing for the framing asked for — the frame, or the mosaic's
//!   panels, numbered, at the new centre, with the handles, through the
//!   mode's `viewBox`, or the zoom of it the form carries in `zoom` — with
//!   the move, the share of the saved field the target's frames keep, and a
//!   mosaic's caption; after a press, the bar's mode and grid out of band,
//!   and the zoom when the press changes the mode. A change of mode or
//!   overlap asks for it as the end of a drag does, and so do a press and a
//!   zoom;
//! - `POST /targets/{slug}/frame` (**Apply**) sends `update_target` the
//!   centre the move reaches, any drag or press not yet folded in included,
//!   and, as the mode says, the `mosaic` block or `null`; a refusal whose
//!   way round is a new target offers **Save as a new target**;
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
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use maud::{html, Html, DOCTYPE};
use rp_targets::{Mosaic, PanelLayout, TargetSlug, MAX_PANELS_PER_SIDE};
use serde_json::{json, Map, Value};
use tracing::debug;

use super::goals::{integration_span, planned_integration, Goal};
use super::sky::{self, Background, FrameAngle, SkyFacts, TrainFrame};
use super::{grid_text, parse_row};
use crate::sky::{
    deproject, frame_corners, grid_angle, hours, mosaic_extent, mosaic_panels, project,
    shared_fraction, Field, ImageProjection, Pixel, Side, SkyPoint, Spacing, Tangent, ViewBox,
};
use crate::targets_client::TargetsError;
use crate::AppState;

/// The widest PNG the framing view renders the survey image at: the
/// image's own size for an instance up to this wide, since the view fills
/// the screen with it.
const FRAMING_PX: u32 = 2400;

/// The overlaps **Overlap** offers, in percent of a frame.
const OVERLAPS: [u8; 5] = [10, 15, 20, 25, 30];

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

/// The grid **Mosaic** draws for a target that is not a mosaic: 2 × 1 at
/// 15 %.
const DEFAULT_GRID: Grid = Grid {
    columns: 2,
    rows: 1,
    overlap_percent: 15,
};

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

/// A mosaic's grid, columns × rows along the frame's width and height, and
/// how much of a frame neighbouring panels share.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Grid {
    columns: u8,
    rows: u8,
    overlap_percent: u8,
}

impl Grid {
    const fn of(mosaic: &Mosaic) -> Self {
        Self {
            columns: mosaic.columns,
            rows: mosaic.rows,
            overlap_percent: mosaic.overlap_percent,
        }
    }

    /// The `mosaic` block of this grid of `train`'s frames.
    fn block(self, train: &str) -> Mosaic {
        Mosaic {
            train_id: train.to_string(),
            columns: self.columns,
            rows: self.rows,
            overlap_percent: self.overlap_percent,
        }
    }

    fn panel_count(self) -> u16 {
        u16::from(self.columns).saturating_mul(u16::from(self.rows))
    }

    /// Whether `other` numbers its panels at the same places: the same
    /// columns and rows.
    fn same_places(self, other: Self) -> bool {
        (self.columns, self.rows) == (other.columns, other.rows)
    }

    /// The panels along the axis `side` ends: the columns for the left or
    /// the right, the rows for the top or the bottom.
    const fn along(self, side: Side) -> u8 {
        if side.ends_width() {
            self.columns
        } else {
            self.rows
        }
    }

    /// The grid with `count` panels along the axis `side` ends.
    const fn with_along(self, side: Side, count: u8) -> Self {
        if side.ends_width() {
            Self {
                columns: count,
                ..self
            }
        } else {
            Self {
                rows: count,
                ..self
            }
        }
    }

    /// The grid with a column (left or right) or a row (top or bottom) more
    /// on `side`; `None` at rp's 8 along that axis.
    fn grown(self, side: Side) -> Option<Self> {
        let count = self.along(side);
        (count < MAX_PANELS_PER_SIDE).then(|| self.with_along(side, count.saturating_add(1)))
    }

    /// The grid without `side`'s column or row; `None` with one along that
    /// axis. A 1 × 1 grid it leaves is a single frame.
    fn shrunk(self, side: Side) -> Option<Self> {
        let count = self.along(side);
        (count > 1).then(|| self.with_along(side, count.saturating_sub(1)))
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
/// ends can grow (any side of a single frame), a **−** while it can shrink.
fn offered(layout: Layout, side: Side) -> Vec<Press> {
    let (add, remove) = match layout {
        Layout::Single => (true, false),
        Layout::Mosaic(grid) => (grid.grown(side).is_some(), grid.shrunk(side).is_some()),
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

/// A framing as the readout folds the handles' presses into it: the
/// centre, the layout, and the grid the bar holds, which **Mosaic** draws
/// and a single frame keeps.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Framing {
    centre: SkyPoint,
    layout: Layout,
    grid: Grid,
}

/// A grid as the form names it: `2x1`.
fn grid_value(columns: u8, rows: u8) -> String {
    format!("{columns}x{rows}")
}

/// How a target is framed: a single frame, or a mosaic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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

    /// The part of the image the drawing shows for `layout`: three frame
    /// diagonals round the saved centre for a single frame, the whole image
    /// for a mosaic.
    fn view_box(&self, layout: Layout) -> ViewBox {
        match layout {
            Layout::Single => self
                .projection
                .single_view(self.frame.as_ref().map(|frame| frame.field)),
            Layout::Mosaic(_) => self.projection.whole_view(),
        }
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
    fn panels(&self, centre: Centre, grid: Grid) -> Option<PanelLayout> {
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
    fn least_panel_share(&self, saved: Grid, asked: Grid, centre: Centre) -> Option<f64> {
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

    /// The framing `press` leaves of `framing` (§ The handles). The block
    /// of panels the press keeps keeps its centre: a **−** moves the centre
    /// half a step toward the side kept, to that block's centre; a **+**
    /// moves it to the point from which the old centre lies half a step
    /// toward the side kept, the half step taken back. A **+** on a single
    /// frame makes it 2 × 1 or 1 × 2 at the bar's overlap; a **−** that
    /// leaves one panel makes it single, keeping the grid for **Mosaic**.
    /// `framing` itself for a press it cannot take: a **+** at 8 along its
    /// axis, a **−** of a single frame, any press without a frame, and a
    /// **+** whose new centre the half step taken back cannot find.
    fn press(&self, framing: Framing, press: Press) -> Framing {
        let Some(frame) = &self.frame else {
            return framing;
        };
        let spacing = Spacing {
            train: &frame.train,
            field: frame.field,
            overlap_percent: framing.grid.overlap_percent,
            angle_deg: frame.angle_deg(),
        };
        let pressed = match (press, framing.layout) {
            (Press::Add(side), Layout::Single) => {
                let pair = Grid {
                    columns: 1,
                    rows: 1,
                    ..framing.grid
                }
                .with_along(side, 2);
                spacing
                    .half_step_back(framing.centre, side.opposite())
                    .map(|centre| Framing {
                        centre,
                        layout: Layout::Mosaic(pair),
                        grid: pair,
                    })
            }
            (Press::Add(side), Layout::Mosaic(grid)) => grid.grown(side).and_then(|grown| {
                spacing
                    .half_step_back(framing.centre, side.opposite())
                    .map(|centre| Framing {
                        centre,
                        layout: Layout::Mosaic(grown),
                        grid: grown,
                    })
            }),
            (Press::Remove(_), Layout::Single) => None,
            (Press::Remove(side), Layout::Mosaic(grid)) => grid.shrunk(side).and_then(|shrunk| {
                let centre = spacing.half_step(framing.centre, side.opposite())?;
                Some(if shrunk.panel_count() > 1 {
                    Framing {
                        centre,
                        layout: Layout::Mosaic(shrunk),
                        grid: shrunk,
                    }
                } else {
                    Framing {
                        centre,
                        layout: Layout::Single,
                        grid,
                    }
                })
            }),
        };
        pressed.unwrap_or_else(|| {
            debug!(?press, ?framing.layout, "a press the framing cannot take");
            framing
        })
    }

    /// `mv` with its drag and then `presses` folded in, and the framing
    /// they leave of `layout` with the bar's `grid`; with no press, `mv`
    /// as [`fold`](Self::fold) folds it. `None` for a centre the image's
    /// tangent plane cannot hold.
    fn settle(
        &self,
        mv: &Move,
        layout: Layout,
        grid: Grid,
        presses: &[Press],
    ) -> Option<(Move, Framing)> {
        let (folded, centre) = self.fold(mv)?;
        let start = Framing {
            centre,
            layout,
            grid,
        };
        if presses.is_empty() {
            return Some((folded, start));
        }
        let framing = presses
            .iter()
            .fold(start, |framing, press| self.press(framing, *press));
        let offset = project(self.saved(), framing.centre)?;
        let moved = Move {
            east: offset.east_deg * 60.0,
            north: offset.north_deg * 60.0,
            dx: 0.0,
            dy: 0.0,
        };
        Some((moved, framing))
    }

    /// The zoom that shows in `to`'s view the part of the image `from`'s
    /// drawing showed through `zoom`, or through its whole view: that part
    /// made a zoom of `to`'s view, as any zoom is; `None` when it is `to`'s
    /// whole view.
    fn kept_zoom(&self, from: Layout, to: Layout, zoom: Option<ViewBox>) -> Option<ViewBox> {
        let was = self.view_box(from);
        let shown = zoom.map_or(was, |asked| was.zoomed(asked));
        let fit = self.view_box(to);
        let kept = fit.zoomed(shown);
        (kept.width < fit.width).then_some(kept)
    }

    /// The corners of the framing `layout` places round `centre`, on the
    /// image, as the grid is drawn: its top-left, top-right, bottom-right
    /// and bottom-left; `None` without a frame, or for a corner beyond the
    /// image's tangent plane.
    fn outer_corners(&self, centre: Centre, layout: Layout) -> Option<[Pixel; 4]> {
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

/// The grid the form gives in `grid` (`2x1`) and `overlap` (`15`); `None`
/// when it leaves `grid` blank.
fn grid_field(
    pairs: &[(String, String)],
    grid: &str,
    overlap: &str,
) -> Result<Option<Grid>, String> {
    let Some(text) = value(pairs, grid).filter(|text| !text.is_empty()) else {
        return Ok(None);
    };
    let (columns, rows) = text
        .split_once('x')
        .and_then(|(columns, rows)| Some((columns.parse().ok()?, rows.parse().ok()?)))
        .ok_or_else(|| format!("{grid} is not columns x rows: {text:?}"))?;
    let percent = value(pairs, overlap).ok_or_else(|| format!("{overlap} is missing"))?;
    let overlap_percent = percent
        .parse()
        .map_err(|_| format!("{overlap} is not a whole percentage: {percent:?}"))?;
    Ok(Some(Grid {
        columns,
        rows,
        overlap_percent,
    }))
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
    let saved_layout =
        grid_field(pairs, "saved_grid", "saved_overlap")?.map_or(Layout::Single, Layout::Mosaic);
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

/// The framing the form asks for: **Single**, or **Mosaic** with its
/// grid and **Overlap**, within the ranges rp takes; as the target is
/// saved when the form has no mode, as the view offers none without a
/// frame.
fn parse_layout(pairs: &[(String, String)], view: &View) -> Result<Layout, String> {
    match value(pairs, "mode") {
        None | Some("") => Ok(view.saved_layout),
        Some("single") => Ok(Layout::Single),
        Some("mosaic") => {
            let frame = view
                .frame
                .as_ref()
                .ok_or("a mosaic needs a train whose field rp knows")?;
            let grid = grid_field(pairs, "grid", "overlap")?.ok_or("grid is missing")?;
            grid.block(&frame.train)
                .validate()
                .map_err(|e| format!("the mosaic's {}: {e}", e.field()))?;
            Ok(Layout::Mosaic(grid))
        }
        Some(other) => Err(format!("mode is neither single nor mosaic: {other:?}")),
    }
}

/// The view, the move and the framing a form carries.
fn read_framing(pairs: &[(String, String)]) -> Result<(View, Move, Layout), String> {
    let (view, mv) = parse_form(pairs)?;
    let layout = parse_layout(pairs, &view)?;
    Ok((view, mv, layout))
}

/// The zoom the form carries in `zoom`, the part of the image the drawing
/// shows as a `viewBox` in the image's pixels (`500 300 200 133.33`);
/// `None` when the form leaves it blank, for the mode's whole view.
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

/// The handles' presses the form carries in `handles`, in the order they
/// were made (`add-right remove-top`), and the grid the bar holds for them
/// to shape: the mosaic's in mosaic mode, and in single mode the grid
/// **Mosaic** draws, whose overlap spaces the panels a **+** makes.
fn read_presses(pairs: &[(String, String)], layout: Layout) -> Result<(Vec<Press>, Grid), String> {
    let presses = value(pairs, "handles")
        .unwrap_or_default()
        .split_whitespace()
        .map(|word| {
            Press::parse(word)
                .ok_or_else(|| format!("handles names no press of a handle: {word:?}"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let grid = match layout {
        Layout::Mosaic(grid) => grid,
        Layout::Single if presses.is_empty() => DEFAULT_GRID,
        Layout::Single => grid_field(pairs, "grid", "overlap")?.unwrap_or(DEFAULT_GRID),
    };
    Ok((presses, grid))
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
        @if let Layout::Mosaic(grid) = view.saved_layout {
            input type="hidden" name="saved_grid" value=(grid_value(grid.columns, grid.rows));
            input type="hidden" name="saved_overlap" value=(grid.overlap_percent);
        }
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

/// **Single | Mosaic**, the grid and **Overlap**, on `layout`: the grid
/// and overlap a mosaic has, the overlap offered whatever it is, and for a
/// target that is not one 2 × 1 at 15 %. The handles on the drawing shape
/// the grid; a change of mode or overlap asks for the readout (the stage's
/// `change from:#framing-mode`).
fn mode_controls(view: &View, layout: Layout) -> Html {
    let saved = match view.saved_layout {
        Layout::Mosaic(grid) => Some(grid),
        Layout::Single => None,
    };
    let shown = match layout {
        Layout::Mosaic(grid) => grid,
        Layout::Single => saved.unwrap_or(DEFAULT_GRID),
    };
    html! {
        div #framing-mode.framing-mode {
            div #framing-modes.framing-modes { (mode_radios(layout)) }
            div.framing-mosaic-controls {
                div #framing-grid.framing-grid
                    title="Columns × rows: the + and − on the frame's sides add and remove them" {
                    (grid_shown(shown))
                }
                label {
                    "Overlap "
                    select name="overlap" {
                        @for overlap in overlap_options(saved) {
                            option value=(overlap) selected[overlap == shown.overlap_percent] {
                                (overlap) " %"
                            }
                        }
                    }
                }
            }
        }
    }
}

/// **Single | Mosaic**, on `layout`'s mode.
fn mode_radios(layout: Layout) -> Html {
    html! {
        label {
            input type="radio" name="mode" value="single" checked[layout == Layout::Single];
            " Single"
        }
        label {
            input type="radio" name="mode" value="mosaic" checked[layout != Layout::Single];
            " Mosaic"
        }
    }
}

/// The grid the bar names, "3 × 2", and its `grid` field, `3x2`.
fn grid_shown(grid: Grid) -> Html {
    html! {
        (grid_text(grid.columns, grid.rows))
        input type="hidden" name="grid" value=(grid_value(grid.columns, grid.rows));
    }
}

/// `zoom`, the zoom `framing.js` writes for the readout to draw through:
/// blank for the mode's whole view.
fn zoom_field(zoom: Option<ViewBox>) -> Html {
    html! {
        input type="hidden" name="zoom" value=(zoom.map_or_default(|zoom| zoom.to_string()));
    }
}

/// **−**, **+** and **Fit**, which `framing.js` zooms the drawing by, and
/// `zoom`, blank, the mode's whole view, as the view opens. It lies outside
/// the drawing the readout answers, so only the readout of a press that
/// changes the mode answers it ([`bar_answer`]).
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
    /// The presses leave the mode as it was: the bar keeps its zoom.
    Untouched,
    /// The presses change the mode: the zoom that keeps the part of the
    /// image shown, `None` for the new mode's whole view.
    Kept(Option<ViewBox>),
}

/// What the readout of a press answers in the bar, outside the drawing it
/// swaps (`hx-swap-oob`): the mode the presses leave of `layout`, the
/// bar's `grid`, and the zoom when the presses change the mode.
fn bar_answer(layout: Layout, grid: Grid, zoom: ZoomAnswer) -> Html {
    html! {
        div #framing-modes hx-swap-oob="innerHTML" { (mode_radios(layout)) }
        div #framing-grid hx-swap-oob="innerHTML" { (grid_shown(grid)) }
        @if let ZoomAnswer::Kept(zoom) = zoom {
            div #framing-zoom-field hx-swap-oob="innerHTML" { (zoom_field(zoom)) }
        }
    }
}

/// **Overlap**'s percentages: [`OVERLAPS`], with the saved mosaic's own
/// among them, smallest first.
fn overlap_options(saved: Option<Grid>) -> Vec<u8> {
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
fn outline(view: &View, centre: Centre, layout: Layout, stroke: Stroke, shown: ViewBox) -> Html {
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
/// `radius` pixels round: on each side the presses `layout` offers there,
/// just outside the side's middle, side by side along it, the **+** toward
/// the top or the right.
fn handle_places(corners: [Pixel; 4], layout: Layout, radius: f64) -> Vec<(Press, Pixel)> {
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
        let presses = offered(layout, side);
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
/// press taken across a [`HANDLE_SHARE`]th of `shown`'s height; none
/// without a frame.
fn handles(view: &View, centre: Centre, layout: Layout, shown: ViewBox) -> Html {
    let Some(corners) = view.outer_corners(centre, layout) else {
        return html! {};
    };
    let radius = shown.height / HANDLE_SHARE / 2.0;
    let arm = sky::fmt(radius * 0.35);
    html! {
        g.handles {
            @for (press, at) in handle_places(corners, layout, radius) {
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
/// so the image is sent once whatever part of it the mode shows.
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

/// What the readout knows of the target's frames.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Frames {
    /// The frames rp counts against the target's goals.
    Count(u64),
    /// rp could not be asked, and why.
    Unread(String),
}

/// What the readout reads of the target as rp stores it: its frames, and
/// its goals, which a mosaic's caption plans on every panel; `None` when
/// rp could not be asked.
#[derive(Debug, Clone)]
struct Stored {
    frames: Frames,
    goals: Option<Vec<Goal>>,
}

impl Stored {
    /// What `get_target`'s answer says, or why there is none.
    fn read(target: Result<Value, TargetsError>) -> Self {
        match target {
            Ok(target) => Self {
                frames: Frames::Count(sky::frames_taken(&target)),
                goals: Some(parse_row(&target).goals),
            },
            Err(err) => Self {
                frames: Frames::Unread(err.to_string()),
                goals: None,
            },
        }
    }
}

/// The live layer, which each readout answers afresh: the drawing through
/// `layout`'s `viewBox`, or the zoom of it `zoom` asks for — the image, the
/// saved framing, the compass and the scale bar in the corners of what it
/// shows, and the framing to move at the centre the move reaches, with its
/// handles — the move's fields, and the readout. The drawing carries the mode's view
/// (`data-fit`) and the narrowest zoom of it (`data-min-width`), which
/// `framing.js` zooms within.
fn live_markup(
    view: &View,
    mv: &Move,
    layout: Layout,
    zoom: Option<ViewBox>,
    centre: Centre,
    stored: &Stored,
) -> Html {
    let fit = view.view_box(layout);
    let view_box = zoom.map_or(fit, |asked| fit.zoomed(asked));
    let mosaic = match layout {
        Layout::Mosaic(grid) => view.panels(centre, grid).map(|panels| (grid, panels)),
        Layout::Single => None,
    };
    html! {
        div #framing-live.framing-live {
            svg #framing-drawing.framing-drawing xmlns="http://www.w3.org/2000/svg"
                viewBox=(view_box) data-fit=(fit)
                data-min-width=(format!("{:.2}", fit.min_width()))
                data-arcsec-per-px=(format!("{:.3}", view.projection.arcsec_per_px_x)) {
                use href="#framing-image" {}
                g.framing-saved {
                    (outline(view, view.saved_centre(), view.saved_layout, Stroke::Saved, view_box))
                }
                g transform=(format!("translate({} {})", sky::fmt(view_box.x), sky::fmt(view_box.y))) {
                    (sky::compass(view_box.width, view_box.height))
                    (sky::scale_bar(view.projection.degree_px(), view_box.width, view_box.height))
                }
                g #frame-movable.frame-movable {
                    (outline(view, centre, layout, Stroke::Moving, view_box))
                    (handles(view, centre, layout, view_box))
                }
            }
            (move_inputs(mv))
            div.framing-readout {
                p.framing-centre { (centre_line(centre.sky, mv)) }
                @if let Some(line) = frames_line(view, centre, layout, &stored.frames) {
                    p.framing-frames { (line) }
                }
                @if let Some((grid, panels)) = &mosaic {
                    @let (caption, warn) = mosaic_caption(view, *grid, panels, stored.goals.as_deref());
                    p class={ "framing-mosaic" @if warn { " warn" } } { (caption) }
                    @if sky::panels_beyond(&view.projection, panels) {
                        p.framing-beyond {
                            "The mosaic reaches beyond the image, which shows it as far as it reaches."
                        }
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

/// How many frames the target has, and how much of its saved field the
/// framing at `centre` keeps: a single frame's new field, or, for a mosaic
/// whose panels keep their places, the least any panel keeps of its own;
/// nothing for a target without frames.
fn frames_line(view: &View, centre: Centre, layout: Layout, frames: &Frames) -> Option<String> {
    let count = match frames {
        Frames::Count(0) => return None,
        Frames::Count(count) => *count,
        Frames::Unread(why) => return Some(format!("The target's frames cannot be read: {why}")),
    };
    let taken = if count == 1 {
        "1 frame taken".to_string()
    } else {
        format!("{count} frames taken")
    };
    let kept = match (&view.frame, view.saved_layout, layout) {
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
    grid: Grid,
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
/// a target's first is a `SkyView` cutout the instance has not cached, which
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
                    a.framing-cancel href={ "/targets/" (slug) } { "Cancel" }
                    button.framing-apply type="button" disabled { "Apply" }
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

/// The view the page loads in place of its placeholder: the bar with its
/// mode controls, **Cancel** and **Apply**, the notes, and the form round
/// the drawing.
fn view_markup(slug: &str, facts: &SkyFacts) -> Html {
    let view = View::from_facts(facts);
    let layout = view.saved_layout;
    let name = &facts.row.display_name;
    // Without a frame there is no mosaic to make, and no mode to change.
    let trigger = if view.frame.is_some() {
        "readout, change from:#framing-mode"
    } else {
        "readout"
    };
    let stored = Stored {
        frames: Frames::Count(facts.frames),
        goals: Some(facts.row.goals.clone()),
    };
    html! {
        // The page answered with the slug when rp could not be read; htmx
        // takes a fragment's title for the page's.
        title { "rusty-photon · framing " (name) }
        div #framing.framing-view {
            form #framing-form.framing hx-post={ "/targets/" (slug) "/frame" }
                hx-target="#framing-banner" hx-swap="innerHTML" {
                header.framing-bar {
                    span.framing-target { (name) }
                    span.framing-train { (bar_text(&facts.train)) }
                    @if view.frame.is_some() { (mode_controls(&view, layout)) }
                    (zoom_controls())
                    div #framing-banner.framing-banner {}
                    a.framing-cancel href={ "/targets/" (slug) } { "Cancel" }
                    button.framing-apply type="submit" { "Apply" }
                }
                (notes(slug, facts))
                (view_inputs(&view))
                div #framing-stage.framing-stage tabindex="0"
                    aria-label="Drag the frame, or move it with the arrow keys: 1′ a press, 5′ with Shift; pinch, or + and −, to zoom; the buttons on the frame's sides add and remove columns and rows"
                    hx-get={ "/targets/" (slug) "/frame/readout" } hx-trigger=(trigger)
                    hx-include="#framing-form" hx-target="#framing-live" hx-swap="outerHTML"
                    hx-sync="this:queue last" {
                    (image_defs(&view, &facts.background))
                    (live_markup(&view, &Move::default(), layout, None, view.saved_centre(), &stored))
                }
            }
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
                    a href={ "/targets/" (slug) } { "Back to the review page" }
                }
            }
        }
    }
}

// --- Apply and a new target ------------------------------------------------------

/// The `mosaic` field **Apply** sends for `layout`: the block for a
/// mosaic, an explicit `null` for a single frame of a target that is a
/// mosaic, and none for a single frame of one that is not, or a view
/// without a frame, which offers no mode.
fn mosaic_field(view: &View, layout: Layout) -> Option<Value> {
    let frame = view.frame.as_ref()?;
    match layout {
        Layout::Mosaic(grid) => Some(mosaic_value(&grid.block(&frame.train))),
        Layout::Single => matches!(view.saved_layout, Layout::Mosaic(_)).then_some(Value::Null),
    }
}

/// A `mosaic` block as `add_target` and `update_target` take it.
fn mosaic_value(mosaic: &Mosaic) -> Value {
    json!({
        "train_id": mosaic.train_id,
        "columns": mosaic.columns,
        "rows": mosaic.rows,
        "overlap_percent": mosaic.overlap_percent,
    })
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
fn new_target_name(original: &str, layout: Layout, taken: &HashSet<String>) -> Option<String> {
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
/// `grading` and `active`, and the `mosaic` block as the mode says. Its
/// catalog fields stay behind, since the coordinate form takes none.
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
        fields.insert("mosaic".to_string(), mosaic_value(mosaic));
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
    match sky::sky_facts(&state, &slug, FRAMING_PX).await {
        Ok(facts) => {
            debug!(slug, train = ?facts.train, "drew the framing view");
            view_markup(&slug, &facts).into_response()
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
/// press, the bar's mode and grid, and the zoom when the press changed the
/// mode, out of band. A form the readout cannot read is answered `400`,
/// which htmx swaps nowhere, so the frame stays where it was dragged.
pub async fn framing_readout(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    Query(pairs): Query<Vec<(String, String)>>,
) -> Response {
    let read = read_framing(&pairs).and_then(|(view, mv, layout)| {
        let zoom = parse_zoom(&pairs)?;
        let (presses, grid) = read_presses(&pairs, layout)?;
        Ok((view, mv, layout, zoom, presses, grid))
    });
    let (view, mv, asked, zoom, presses, grid) = match read {
        Ok(read) => read,
        Err(message) => {
            debug!(slug, message, "a framing readout the BFF cannot read");
            return (StatusCode::BAD_REQUEST, message).into_response();
        }
    };
    let Some((folded, framing, centre)) =
        view.settle(&mv, asked, grid, &presses)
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
    let layout = framing.layout;
    // A press that changes the mode keeps the part of the image shown.
    let kept = if matches!(asked, Layout::Single) == matches!(layout, Layout::Single) {
        ZoomAnswer::Untouched
    } else {
        ZoomAnswer::Kept(view.kept_zoom(asked, layout, zoom))
    };
    let drawn_zoom = match kept {
        ZoomAnswer::Kept(zoom) => zoom,
        ZoomAnswer::Untouched => zoom,
    };
    let stored = Stored::read(state.rp().targets.get_target(&slug).await);
    debug!(
        slug,
        east = folded.east,
        north = folded.north,
        presses = presses.len(),
        ?layout,
        zoom = ?drawn_zoom,
        "answered a framing readout"
    );
    html! {
        (live_markup(&view, &folded, layout, drawn_zoom, centre, &stored))
        @if !presses.is_empty() { (bar_answer(layout, framing.grid, kept)) }
    }
    .into_response()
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

/// `HX-Redirect` to `location`, a review page; for a location no header can
/// carry, which rp's slug rule never makes, `said` in the banner in place.
fn redirect(location: &str, said: &str) -> Response {
    HeaderValue::from_str(location).map_or_else(
        |_| html! { div class="banner ok" { span.dot {} span { (said) } } }.into_response(),
        |review| {
            let mut response = StatusCode::OK.into_response();
            response.headers_mut().insert("HX-Redirect", review);
            response
        },
    )
}

/// The view, the move and the framing a form posted to **Apply** or **Save
/// as a new target** reaches: its drag and the handles' presses not yet
/// read out folded in, as the readout would fold them; why, when the
/// framing cannot be read or the move leaves the image's tangent plane.
fn settled_framing(pairs: &[(String, String)]) -> Result<(View, Move, Layout), String> {
    let (view, mv, layout) =
        read_framing(pairs).map_err(|message| format!("The framing cannot be read: {message}"))?;
    let (presses, grid) = read_presses(pairs, layout)
        .map_err(|message| format!("The framing cannot be read: {message}"))?;
    let (folded, framing) = view
        .settle(&mv, layout, grid, &presses)
        .ok_or("The move leaves the image's tangent plane.")?;
    Ok((view, folded, framing.layout))
}

/// `POST /targets/{slug}/frame` — **Apply**: `update_target` with the
/// centre the move reaches and, as the mode says, the `mosaic` block or
/// `null`, then back to the review page, which says "Framing saved".
pub async fn apply_framing(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let (view, mv, layout) = match settled_framing(&pairs) {
        Ok(read) => read,
        Err(message) => return refusal(&message),
    };
    let Some((ra_hours, dec_degrees)) = view.stored_centre(&mv) else {
        return refusal("The move leaves the image's tangent plane.");
    };
    let mut fields = Map::new();
    fields.insert("ra_hours".to_string(), Value::from(ra_hours));
    fields.insert("dec_degrees".to_string(), Value::from(dec_degrees));
    if let Some(mosaic) = mosaic_field(&view, layout) {
        fields.insert("mosaic".to_string(), mosaic);
    }
    match state.rp().targets.update_target(&slug, fields).await {
        Ok(()) => {
            debug!(slug, ra_hours, dec_degrees, ?layout, "framing applied");
            redirect(&format!("/targets/{slug}?framing=saved"), "Framing saved.")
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
    let (view, mv, layout) = match settled_framing(&pairs) {
        Ok(read) => read,
        Err(message) => return refusal(&message),
    };
    let Some(centre) = view.stored_centre(&mv) else {
        return refusal("The move leaves the image's tangent plane.");
    };
    let mosaic = match (layout, &view.frame) {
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
        let Some(name) = new_target_name(display_name, layout, &taken) else {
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
        return redirect(
            &format!("/targets/{new_slug}?framing=new"),
            "Framing saved as a new target.",
        );
    }
    let mut pause = Map::new();
    pause.insert("active".to_string(), Value::Bool(false));
    match rp.targets.update_target(&slug, pause).await {
        Ok(()) => redirect(
            &format!("/targets/{new_slug}?framing=new&paused={slug}"),
            "Framing saved as a new target.",
        ),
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
    use crate::survey_camera::{MockSurveyCamera, SurveyError, SurveyFrame};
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
        let single = Layout::Single;
        assert_eq!(frames_line(&view, saved, single, &Frames::Count(0)), None);
        assert_eq!(
            frames_line(&view, saved, single, &Frames::Count(1)).unwrap(),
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
            frames_line(&view, moved, single, &Frames::Count(62)).unwrap(),
            "62 frames taken · the new field keeps 70 % of the saved one"
        );
        assert_eq!(
            frames_line(&view, moved, single, &Frames::Unread("refused".to_string())).unwrap(),
            "The target's frames cannot be read: refused"
        );
        let no_frame = View {
            frame: None,
            ..view
        };
        assert_eq!(
            frames_line(&no_frame, moved, single, &Frames::Count(62)).unwrap(),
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
                           "desired_count": 100, "good": 60, "total": 62 }]
        })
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
            .withf(|centre| *centre == SkyPoint::from_hours(0.7, 41.25))
            .return_once(move |_| result);
        Arc::new(camera)
    }

    fn survey_frame() -> SurveyFrame {
        SurveyFrame {
            width_px: 1200,
            height_px: 800,
            pixels: (0..960_000).collect(),
            arcsec_per_px_x: 48.0,
            arcsec_per_px_y: 48.0,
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
            html.contains(r#"<a class="framing-cancel" href="/targets/m-31">Cancel</a>"#),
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
                r##"<title>rusty-photon · framing M 31</title><div class="framing-view" id="framing"><form class="framing" id="framing-form" hx-post="/targets/m-31/frame" hx-target="#framing-banner" hx-swap="innerHTML">"##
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
            html.contains(r#"<a class="framing-cancel" href="/targets/m-31">Cancel</a>"#),
            "{html}"
        );
        assert!(
            html.contains(r#"<button class="framing-apply" type="submit">Apply</button>"#),
            "{html}"
        );
        // A drag, a nudge, a press of a handle, or a change of mode or
        // overlap asks for the readout.
        assert!(
            html.contains(
                r##"hx-get="/targets/m-31/frame/readout" hx-trigger="readout, change from:#framing-mode" hx-include="#framing-form" hx-target="#framing-live" hx-swap="outerHTML" hx-sync="this:queue last""##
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
        // A single target opens single, with 2 × 1 at 15 % for Mosaic.
        assert!(
            html.contains(r#"<input type="radio" name="mode" value="single" checked>"#),
            "{html}"
        );
        assert!(
            html.contains(r#"2 × 1<input type="hidden" name="grid" value="2x1"></div>"#),
            "{html}"
        );
        assert!(
            html.contains(r#"<option value="15" selected>15 %</option>"#),
            "{html}"
        );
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
            html.contains(r#"<a href="/targets/m-31">Back to the review page</a>"#),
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
        let form = pairs(
            &view(),
            &Move {
                dx: -75.0,
                ..Move::default()
            },
        );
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
        let form = pairs(
            &view(),
            &Move {
                dy: 75.0,
                ..Move::default()
            },
        );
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
        // The drawing opens on single mode's view, the view Fit returns to,
        // and zooms to an eighth of it.
        assert!(
            live.contains(
                r#"viewBox="73.72 49.15 1052.56 701.71" data-fit="73.72 49.15 1052.56 701.71" data-min-width="131.57""#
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
                r#"viewBox="500.00 300.00 200.00 133.33" data-fit="73.72 49.15 1052.56 701.71" data-min-width="131.57""#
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
    async fn a_readout_without_a_zoom_draws_the_modes_view() {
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
    async fn a_zoom_made_in_single_mode_stays_in_mosaic_mode() {
        let html = readout_of(with(&[
            ("mode", "mosaic"),
            ("grid", "2x2"),
            ("overlap", "20"),
            ("zoom", "500 300 200 133.33"),
        ]))
        .await;
        assert!(
            html.contains(
                r#"viewBox="500.00 300.00 200.00 133.33" data-fit="0.00 0.00 1200.00 800.00" data-min-width="150.00""#
            ),
            "{html}"
        );
    }

    #[tokio::test]
    async fn a_zoom_beyond_single_modes_view_is_moved_inside_it() {
        let html = readout_of(with(&[("mode", "single"), ("zoom", "1050 720 200 133.33")])).await;
        let single = view().view_box(Layout::Single);
        let inside = ViewBox {
            x: single.x + single.width - 200.0,
            y: single.y + single.height - 200.0 * single.height / single.width,
            width: 200.0,
            height: 200.0 * single.height / single.width,
        };
        assert!(
            html.contains(&format!(r#"viewBox="{inside}" data-fit="{single}""#)),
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
        // The view as rendered, no drag: the form Apply posts.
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
        let response = apply(targets, hidden_inputs(&page)).await;
        assert_eq!(
            response.headers().get("HX-Redirect").unwrap(),
            "/targets/m-31?framing=saved"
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
        let response = apply(targets, pairs(&view(), &dragged)).await;
        assert_eq!(
            response.headers().get("HX-Redirect").unwrap(),
            "/targets/m-31?framing=saved"
        );
    }

    #[tokio::test]
    async fn a_saved_framing_whose_slug_no_header_carries_says_so_in_place() {
        let mut targets = MockTargetsClient::new();
        targets.expect_update_target().returning(|_, _| Ok(()));
        let response = apply_framing(
            State(state(targets, None)),
            Path("m-31\u{e9}".to_string()),
            Form(pairs(&view(), &Move::default())),
        )
        .await;
        assert!(response.headers().get("HX-Redirect").is_none());
        assert!(body_of(response).await.contains("Framing saved."));
    }

    #[tokio::test]
    async fn a_refused_apply_answers_rps_message_and_returns_nowhere() {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_update_target()
            .returning(|_, _| Err(TargetsError::Tool("dec_degrees out of range".to_string())));
        let response = apply(
            targets,
            pairs(
                &view(),
                &Move {
                    north: 30.0,
                    ..Move::default()
                },
            ),
        )
        .await;
        assert!(response.headers().get("HX-Redirect").is_none());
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
        let html = body_of(apply(targets, pairs(&view(), &Move::default())).await).await;
        assert!(
            html.contains("rp's target tools are unavailable: connection refused"),
            "{html}"
        );
    }

    #[tokio::test]
    async fn an_apply_of_a_form_the_bff_cannot_read_writes_nothing() {
        // No expect_update_target: a write would panic the mock.
        let mut form = pairs(&view(), &Move::default());
        form.push(("dy".to_string(), "down".to_string()));
        let html = body_of(apply(MockTargetsClient::new(), form).await).await;
        assert!(
            html.contains("The framing cannot be read: dy is not a number: &quot;down&quot;"),
            "{html}"
        );
    }

    // --- mosaic mode -----------------------------------------------------------

    fn grid(columns: u8, rows: u8, overlap_percent: u8) -> Grid {
        Grid {
            columns,
            rows,
            overlap_percent,
        }
    }

    /// `view()` as a 2 × 2 mosaic at 15 % is saved.
    fn mosaic_view() -> View {
        View {
            saved_layout: Layout::Mosaic(grid(2, 2, 15)),
            ..view()
        }
    }

    /// The single view's form, with `fields`.
    fn with(fields: &[(&str, &str)]) -> Vec<(String, String)> {
        let mut form = pairs(&view(), &Move::default());
        form.extend(
            fields
                .iter()
                .map(|(name, value)| ((*name).to_string(), (*value).to_string())),
        );
        form
    }

    #[test]
    fn the_form_carries_a_saved_mosaic_back_unchanged() {
        let form = pairs(&mosaic_view(), &Move::default());
        assert!(form.contains(&("saved_grid".to_string(), "2x2".to_string())));
        assert!(form.contains(&("saved_overlap".to_string(), "15".to_string())));
        assert_eq!(parse_form(&form).unwrap().0, mosaic_view());
    }

    #[test]
    fn a_form_without_a_mode_asks_for_the_framing_as_saved() {
        let mosaic = mosaic_view();
        let form = pairs(&mosaic, &Move::default());
        assert_eq!(
            parse_layout(&form, &mosaic).unwrap(),
            Layout::Mosaic(grid(2, 2, 15))
        );
        assert_eq!(parse_layout(&form, &view()).unwrap(), Layout::Single);
    }

    #[test]
    fn the_mode_asks_for_a_single_frame_or_a_mosaics_grid_and_overlap() {
        let view = view();
        let single = with(&[("mode", "single"), ("grid", "3x2"), ("overlap", "20")]);
        assert_eq!(parse_layout(&single, &view).unwrap(), Layout::Single);
        let mosaic = with(&[("mode", "mosaic"), ("grid", "3x2"), ("overlap", "20")]);
        assert_eq!(
            parse_layout(&mosaic, &view).unwrap(),
            Layout::Mosaic(grid(3, 2, 20))
        );
    }

    #[test]
    fn a_mosaic_the_form_garbles_or_rp_would_refuse_names_its_field() {
        let view = view();
        let refused = |pairs: &[(&str, &str)]| parse_layout(&with(pairs), &view).unwrap_err();
        assert_eq!(
            refused(&[("mode", "mosaic"), ("grid", "three"), ("overlap", "15")]),
            r#"grid is not columns x rows: "three""#
        );
        assert_eq!(
            refused(&[("mode", "mosaic"), ("grid", "2x2"), ("overlap", "a lot")]),
            r#"overlap is not a whole percentage: "a lot""#
        );
        assert_eq!(
            refused(&[("mode", "mosaic"), ("overlap", "15")]),
            "grid is missing"
        );
        assert!(
            refused(&[("mode", "mosaic"), ("grid", "9x1"), ("overlap", "15")])
                .starts_with("the mosaic's columns: ")
        );
        assert!(
            refused(&[("mode", "mosaic"), ("grid", "1x1"), ("overlap", "15")])
                .starts_with("the mosaic's rows: a 1 × 1 grid is a single frame")
        );
        assert!(
            refused(&[("mode", "mosaic"), ("grid", "2x2"), ("overlap", "60")])
                .starts_with("the mosaic's overlap_percent: ")
        );
        assert_eq!(
            refused(&[("mode", "panorama")]),
            r#"mode is neither single nor mosaic: "panorama""#
        );
    }

    #[test]
    fn a_view_without_a_frame_makes_no_mosaic() {
        let no_frame = View {
            frame: None,
            ..view()
        };
        let form = with(&[("mode", "mosaic"), ("grid", "2x2"), ("overlap", "15")]);
        assert_eq!(
            parse_layout(&form, &no_frame).unwrap_err(),
            "a mosaic needs a train whose field rp knows"
        );
    }

    #[test]
    fn a_mosaic_opens_in_mosaic_mode_on_its_own_grid_and_overlap_whatever_they_are() {
        let view = View {
            saved_layout: Layout::Mosaic(grid(4, 3, 12)),
            ..view()
        };
        let html = mode_controls(&view, view.saved_layout).into_string();
        assert!(
            html.contains(r#"<input type="radio" name="mode" value="mosaic" checked>"#),
            "{html}"
        );
        assert!(!html.contains(r#"value="single" checked"#), "{html}");
        // The bar names the grid, which the handles shape: no menu of grids.
        assert!(!html.contains(r#"<select name="grid">"#), "{html}");
        assert!(
            html.contains(
                r#"<div class="framing-grid" id="framing-grid" title="Columns × rows: the + and − on the frame's sides add and remove them">4 × 3<input type="hidden" name="grid" value="4x3"></div>"#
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

    #[test]
    fn single_mode_on_a_mosaic_keeps_its_grid_in_the_bar() {
        let view = mosaic_view();
        let html = mode_controls(&view, Layout::Single).into_string();
        assert!(html.contains(r#"value="single" checked"#), "{html}");
        assert!(
            html.contains(r#"2 × 2<input type="hidden" name="grid" value="2x2">"#),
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
    fn mosaic_mode_draws_rps_panels_numbered_from_the_top_left_at_351_5() {
        let view = view();
        let layout = Layout::Mosaic(grid(2, 2, 15));
        let stored = Stored {
            frames: Frames::Count(0),
            goals: Some(Vec::new()),
        };
        let html = live_markup(
            &view,
            &Move::default(),
            layout,
            None,
            view.saved_centre(),
            &stored,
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
            frames: Frames::Count(0),
            goals: Some(Vec::new()),
        };
        let drawn = |zoom| {
            live_markup(
                &view,
                &Move::default(),
                layout,
                zoom,
                view.saved_centre(),
                &stored,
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
        let stored = Stored {
            frames: Frames::Count(0),
            goals: None,
        };
        let html = live_markup(
            &view,
            &Move::default(),
            view.saved_layout,
            None,
            view.saved_centre(),
            &stored,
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
            exposure: "1m".to_string(),
            desired_count: "100".to_string(),
            ..Goal::default()
        }];
        let layout = PanelLayout {
            panels: Vec::new(),
            min_overlap_percent: 14.62,
        };
        let (caption, warn) = mosaic_caption(&view, grid(3, 2, 15), &layout, Some(&goals));
        // 3.8924° × (1 + 2 × 0.85) by 2.5949° × (1 + 0.85); 6 panels of
        // 100 × 1m.
        assert_eq!(
            caption,
            "3 × 2 mosaic · 10.51° × 4.80° · 10h 0m planned · overlap at least 14.6 %"
        );
        assert!(!warn);
        let (caption, _) = mosaic_caption(&view, grid(3, 2, 15), &layout, Some(&[]));
        assert!(caption.contains(" · no goals · "), "{caption}");
        let (caption, _) = mosaic_caption(&view, grid(3, 2, 15), &layout, None);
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
        let (caption, warn) = mosaic_caption(&view, grid(2, 2, 15), &least(7.5), None);
        assert!(!warn, "{caption}");
        let (caption, warn) = mosaic_caption(&view, grid(2, 2, 15), &least(7.49), None);
        assert!(warn);
        assert!(
            caption
                .ends_with("overlap at least 7.5 %, under half the 15 % asked: widen the overlap"),
            "{caption}"
        );
        let (caption, warn) = mosaic_caption(&view, grid(2, 2, 15), &least(-1.3), None);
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
        let wide = view.panels(centre, grid(3, 1, 15)).unwrap();
        assert!(wide.min_overlap_percent < 12.0, "{wide:?}");
        let (_, warn) = mosaic_caption(&view, grid(3, 1, 15), &wide, None);
        assert!(!warn, "under 12 % is not under half of 15 %");
        let narrow = view.panels(centre, grid(3, 1, 0)).unwrap();
        let (caption, warn) = mosaic_caption(&view, grid(3, 1, 0), &narrow, None);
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
        let stored = Stored {
            frames: Frames::Count(0),
            goals: None,
        };
        let beyond = "The mosaic reaches beyond the image";
        let html = live_markup(
            &small,
            &Move::default(),
            Layout::Mosaic(grid(3, 3, 10)),
            None,
            small.saved_centre(),
            &stored,
        )
        .into_string();
        assert!(html.contains(beyond), "{html}");
        let html = live_markup(
            &view(),
            &Move::default(),
            Layout::Mosaic(grid(2, 2, 15)),
            None,
            view().saved_centre(),
            &stored,
        )
        .into_string();
        assert!(!html.contains(beyond), "{html}");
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
        let line = |layout| frames_line(&view, moved, layout, &Frames::Count(62)).unwrap();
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
    }

    #[test]
    fn a_single_targets_frames_line_in_mosaic_mode_counts_its_frames() {
        let view = view();
        assert_eq!(
            frames_line(
                &view,
                view.saved_centre(),
                Layout::Mosaic(grid(2, 1, 15)),
                &Frames::Count(62)
            )
            .unwrap(),
            "62 frames taken"
        );
    }

    #[test]
    fn apply_sends_a_mosaic_block_in_mosaic_mode_and_null_for_a_mosaic_made_single() {
        let block = json!({ "train_id": "main", "columns": 3, "rows": 2, "overlap_percent": 20 });
        assert_eq!(
            mosaic_field(&view(), Layout::Mosaic(grid(3, 2, 20))),
            Some(block.clone())
        );
        assert_eq!(
            mosaic_field(&mosaic_view(), Layout::Mosaic(grid(3, 2, 20))),
            Some(block)
        );
        assert_eq!(
            mosaic_field(&mosaic_view(), Layout::Single),
            Some(Value::Null)
        );
        assert_eq!(mosaic_field(&view(), Layout::Single), None);
        let no_frame = View {
            frame: None,
            ..mosaic_view()
        };
        assert_eq!(mosaic_field(&no_frame, no_frame.saved_layout), None);
    }

    #[tokio::test]
    async fn apply_in_mosaic_mode_sends_the_centre_and_the_block() {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_update_target()
            .withf(|slug, fields| {
                slug == "m-31"
                    && fields.len() == 3
                    && fields.get("ra_hours") == Some(&json!(0.7))
                    && fields.get("mosaic")
                        == Some(&json!({ "train_id": "main", "columns": 2, "rows": 1,
                                         "overlap_percent": 15 }))
            })
            .times(1)
            .returning(|_, _| Ok(()));
        let form = with(&[("mode", "mosaic"), ("grid", "2x1"), ("overlap", "15")]);
        let response = apply(targets, form).await;
        assert_eq!(
            response.headers().get("HX-Redirect").unwrap(),
            "/targets/m-31?framing=saved"
        );
    }

    #[tokio::test]
    async fn apply_in_single_mode_on_a_mosaic_sends_an_explicit_null() {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_update_target()
            .withf(|_, fields| fields.get("mosaic") == Some(&Value::Null) && fields.len() == 3)
            .times(1)
            .returning(|_, _| Ok(()));
        let mut form = pairs(&mosaic_view(), &Move::default());
        form.push(("mode".to_string(), "single".to_string()));
        let response = apply(targets, form).await;
        assert!(response.headers().get("HX-Redirect").is_some());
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
        let form = with(&[("mode", "mosaic"), ("grid", "2x1"), ("overlap", "15")]);
        let response = apply(targets, form).await;
        assert!(response.headers().get("HX-Redirect").is_none());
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
            new_target_name("M 31", mosaic, &taken(&["m-31"])).as_deref(),
            Some("M 31 mosaic")
        );
        assert_eq!(
            new_target_name("M 31", Layout::Single, &taken(&["m-31"])).as_deref(),
            Some("M 31 single")
        );
    }

    #[test]
    fn a_new_targets_name_counts_on_until_its_slug_names_no_target() {
        let mosaic = Layout::Mosaic(grid(2, 2, 15));
        assert_eq!(
            new_target_name("M 31", mosaic, &taken(&["m-31", "m-31-mosaic"])).as_deref(),
            Some("M 31 mosaic 2")
        );
        assert_eq!(
            new_target_name(
                "M 31",
                mosaic,
                &taken(&["m-31", "m-31-mosaic", "m-31-mosaic-2", "m-31-mosaic-3"])
            )
            .as_deref(),
            Some("M 31 mosaic 4")
        );
        // The slug the name derives is the one compared: an apostrophe
        // drops, a word break becomes a hyphen.
        assert_eq!(
            new_target_name("Barnard's Loop", mosaic, &taken(&["barnards-loop-mosaic"])).as_deref(),
            Some("Barnard's Loop mosaic 2")
        );
    }

    /// A new target saved from one keeps the same root: its own
    /// ` mosaic` or ` single`, and its number, are left off first.
    #[test]
    fn a_new_target_saved_from_a_saved_framing_is_named_from_the_same_root() {
        let none = taken(&[]);
        assert_eq!(
            new_target_name("M 31 mosaic 2", Layout::Single, &none).as_deref(),
            Some("M 31 single")
        );
        assert_eq!(
            new_target_name(
                "M 31 mosaic",
                Layout::Mosaic(grid(2, 2, 15)),
                &taken(&["m-31-mosaic"])
            )
            .as_deref(),
            Some("M 31 mosaic 2")
        );
        // A number that is the name's own stays.
        assert_eq!(
            new_target_name("NGC 7000", Layout::Single, &none).as_deref(),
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
                         "max_eccentricity": null, "min_snr": null },
            "mosaic": null,
            "progress": [],
            "created_by": "operator",
            "updated_by": "operator"
        })
    }

    #[test]
    fn a_new_target_carries_the_originals_goals_angle_notes_overrides_and_active_state() {
        let original = original();
        let block = grid(2, 1, 15).block("main");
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
                "mosaic": { "train_id": "main", "columns": 2, "rows": 1, "overlap_percent": 15 }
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
        with(&[("mode", "mosaic"), ("grid", "2x1"), ("overlap", "15")])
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
                                   "overlap_percent": 15 })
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
            response.headers().get("HX-Redirect").unwrap(),
            "/targets/m-31-mosaic-2?framing=new&paused=m-31"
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
            response.headers().get("HX-Redirect").unwrap(),
            "/targets/m-31-mosaic-2?framing=new&paused=m-31"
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
        form.push(("mode".to_string(), "single".to_string()));
        let response = save_as_new(targets, form).await;
        assert_eq!(
            response.headers().get("HX-Redirect").unwrap(),
            "/targets/m-31-single?framing=new"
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
        assert!(response.headers().get("HX-Redirect").is_none());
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
    async fn the_readout_in_mosaic_mode_redraws_the_panels_at_the_new_centre_with_its_caption() {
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
        form.extend(
            [("mode", "mosaic"), ("grid", "2x2"), ("overlap", "15")]
                .map(|(name, value)| (name.to_string(), value.to_string())),
        );
        let html = body_of(readout(targets, form).await).await;
        let mut answered = pairs(&view(), &Move::default());
        answered.extend(hidden_inputs(&html));
        let (view, mv) = parse_form(&answered).unwrap();
        assert_eq!((mv.dx, mv.dy), (0.0, 0.0));
        let centre = view.reached(&mv).unwrap();
        let expected = view.panels(centre, grid(2, 2, 15)).unwrap();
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
    fn panel_centres(view: &View, centre: SkyPoint, grid: Grid) -> Vec<((u8, u8), SkyPoint)> {
        view.panels(centre_of(centre), grid)
            .unwrap()
            .panels
            .iter()
            .map(|panel| ((panel.row, panel.column), SkyPoint::from(panel.centre)))
            .collect()
    }

    fn framing(view: &View, layout: Layout, grid: Grid) -> Framing {
        Framing {
            centre: view.saved(),
            layout,
            grid,
        }
    }

    #[test]
    fn the_presses_read_from_handles_in_order_and_a_word_that_is_none_is_refused() {
        let read = |handles: &str| read_presses(&with(&[("handles", handles)]), Layout::Single);
        assert_eq!(read("").unwrap().0, []);
        assert_eq!(
            read(" add-right  remove-top add-left ").unwrap().0,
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
        // The grid the presses shape: the mosaic's, or in single mode the
        // bar's, whose overlap spaces the panels a + makes.
        let single = with(&[("handles", "add-right"), ("grid", "3x2"), ("overlap", "20")]);
        assert_eq!(
            read_presses(&single, Layout::Single).unwrap().1,
            grid(3, 2, 20)
        );
        assert_eq!(
            read_presses(&single, Layout::Mosaic(grid(2, 2, 10)))
                .unwrap()
                .1,
            grid(2, 2, 10)
        );
    }

    #[test]
    fn a_plus_on_a_single_frame_makes_a_pair_whose_panel_on_the_far_side_is_the_frame() {
        for angle in [351.5, 0.0] {
            let view = view_at(41.25, angle);
            let start = framing(&view, Layout::Single, grid(3, 2, 20));
            for (side, pair, kept) in [
                (Side::Right, grid(2, 1, 20), (0, 0)),
                (Side::Left, grid(2, 1, 20), (0, 1)),
                (Side::Bottom, grid(1, 2, 20), (0, 0)),
                (Side::Top, grid(1, 2, 20), (1, 0)),
            ] {
                let pressed = view.press(start, Press::Add(side));
                assert_eq!(pressed.layout, Layout::Mosaic(pair), "{angle} {side:?}");
                assert_eq!(pressed.grid, pair);
                let (_, frame) = panel_centres(&view, pressed.centre, pair)
                    .into_iter()
                    .find(|(at, _)| *at == kept)
                    .unwrap();
                assert!(
                    apart(view.saved(), frame) < 0.01,
                    "{angle} {side:?}: the frame moved {}″",
                    apart(view.saved(), frame)
                );
                // Half a step toward the +: 3.11° for 3.89° at 20 %.
                let moved = apart(view.saved(), pressed.centre) / 3600.0;
                let half = if side.ends_width() {
                    field().width_deg * 0.4
                } else {
                    field().height_deg * 0.4
                };
                assert!(close(moved, half, 0.01), "{angle} {side:?}: {moved}°");
            }
        }
    }

    /// The panels of `before` round `from` that `after` round `to` keeps,
    /// paired with the panels they are in `after`: each kept panel shifted
    /// `shift` columns and rows.
    fn kept_moves(
        view: &View,
        (from, before): (SkyPoint, Grid),
        (to, after): (SkyPoint, Grid),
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
                let pressed = view.press(
                    framing(&view, Layout::Mosaic(before), before),
                    Press::Add(side),
                );
                assert_eq!(pressed.layout, Layout::Mosaic(after), "{angle} {side:?}");
                let moves = kept_moves(
                    &view,
                    (view.saved(), before),
                    (pressed.centre, after),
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
                let pressed = view.press(
                    framing(&view, Layout::Mosaic(before), before),
                    Press::Remove(side),
                );
                assert_eq!(pressed.layout, Layout::Mosaic(after), "{angle} {side:?}");
                // The kept panels, seen from the new grid: shifted back.
                let now = panel_centres(&view, pressed.centre, after);
                let was = panel_centres(&view, view.saved(), before);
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
        let pressed = view.press(
            framing(&view, Layout::Mosaic(before), before),
            Press::Add(Side::Right),
        );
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
            (view.saved(), before),
            (pressed.centre, grid(3, 1, 15)),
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
                    framing(&view, Layout::Single, DEFAULT_GRID),
                    framing(&view, Layout::Mosaic(grid(2, 2, 20)), grid(2, 2, 20)),
                ] {
                    let grown = view.press(start, Press::Add(side));
                    let back = view.press(grown, Press::Remove(side));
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
            let pressed = view.press(
                framing(&view, Layout::Mosaic(pair), pair),
                Press::Remove(side),
            );
            assert_eq!(pressed.layout, Layout::Single, "{side:?}");
            // The grid stays the bar's, for Mosaic to draw again.
            assert_eq!(pressed.grid, pair);
            let (_, panel) = panel_centres(&view, view.saved(), pair)
                .into_iter()
                .find(|(at, _)| *at == kept)
                .unwrap();
            assert!(apart(panel, pressed.centre) < 1e-6, "{side:?}");
        }
    }

    #[test]
    fn a_press_the_framing_cannot_take_changes_nothing() {
        let view = view();
        for (layout, press) in [
            (Layout::Mosaic(grid(8, 1, 15)), Press::Add(Side::Right)),
            (Layout::Mosaic(grid(8, 1, 15)), Press::Add(Side::Left)),
            (Layout::Mosaic(grid(1, 8, 15)), Press::Add(Side::Bottom)),
            (Layout::Mosaic(grid(2, 1, 15)), Press::Remove(Side::Top)),
            (Layout::Single, Press::Remove(Side::Left)),
        ] {
            let start = framing(&view, layout, grid(8, 1, 15));
            assert_eq!(view.press(start, press), start, "{layout:?} {press:?}");
        }
        // One short of the limits, the press is taken.
        let seven = framing(&view, Layout::Mosaic(grid(7, 1, 15)), grid(7, 1, 15));
        assert_eq!(
            view.press(seven, Press::Add(Side::Right)).layout,
            Layout::Mosaic(grid(8, 1, 15))
        );
        let no_frame = View {
            frame: None,
            ..view
        };
        let start = framing(&no_frame, Layout::Single, DEFAULT_GRID);
        assert_eq!(no_frame.press(start, Press::Add(Side::Right)), start);
    }

    #[test]
    fn a_plus_shows_below_8_on_its_axis_and_a_minus_above_1() {
        use Press::{Add, Remove};
        let on = |layout: Layout| Side::ALL.map(|side| offered(layout, side));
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

    fn live(view: &View, layout: Layout, zoom: Option<ViewBox>) -> String {
        let stored = Stored {
            frames: Frames::Count(0),
            goals: None,
        };
        live_markup(
            view,
            &Move::default(),
            layout,
            zoom,
            view.saved_centre(),
            &stored,
        )
        .into_string()
    }

    #[test]
    fn the_handles_lie_just_outside_each_sides_middle_a_twelfth_of_the_height_shown_across() {
        let view = view();
        let shown = view.view_box(Layout::Single);
        let html = live(&view, Layout::Single, None);
        let handles = drawn_handles(&html);
        assert_eq!(
            handles.iter().map(|h| h.0.as_str()).collect::<Vec<_>>(),
            ["add-left", "add-right", "add-top", "add-bottom"]
        );
        let corners = view
            .outer_corners(view.saved_centre(), Layout::Single)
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
        let zoomed = live(&view, Layout::Single, Some(zoom));
        let shown = shown.zoomed(zoom);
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
        let html = live(&view, Layout::Mosaic(grid(2, 1, 15)), None);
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
        assert!(!live(&no_frame, Layout::Single, None).contains(r#"<g class="handle"#));
    }

    #[tokio::test]
    async fn the_readout_of_a_plus_answers_the_pair_the_bar_and_the_view_shown() {
        let html = readout_of(with(&[
            ("mode", "single"),
            ("grid", "2x1"),
            ("overlap", "15"),
            ("handles", "add-right"),
        ]))
        .await;
        let (live, bar) = html.split_once(r#"<div id="framing-modes""#).unwrap();
        // The bar out of band: mosaic mode, the grid 2 × 1, and single
        // mode's view as the zoom, which the drawing still shows.
        let single = view().view_box(Layout::Single);
        assert!(
            bar.starts_with(
                r#" hx-swap-oob="innerHTML"><label><input type="radio" name="mode" value="single"> Single</label><label><input type="radio" name="mode" value="mosaic" checked> Mosaic</label></div>"#
            ),
            "{html}"
        );
        assert!(
            bar.contains(r#"<div id="framing-grid" hx-swap-oob="innerHTML">2 × 1<input type="hidden" name="grid" value="2x1"></div>"#),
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
        // Panel 1 is the frame, where the saved frame lies.
        let saved = sky::frame_points(&view().projection, view().saved(), field(), 351.5).unwrap();
        let panels = panel_polygons(live, "frame panel");
        assert_eq!(panels[0], ("1".to_string(), saved), "{html}");
        // Half a step west and a little south, as the frame's axis lies at
        // 351.5°, less the turn of north between the two centres.
        assert!(live.contains("moved 98.5′ west and 12.2′ south"), "{html}");
    }

    #[tokio::test]
    async fn a_press_that_keeps_the_mode_answers_the_grid_and_leaves_the_zoom() {
        let html = readout_of(with(&[
            ("mode", "mosaic"),
            ("grid", "2x1"),
            ("overlap", "15"),
            ("zoom", "500 300 200 133.33"),
            ("handles", "add-right add-bottom"),
        ]))
        .await;
        assert!(html.contains(r#"<div id="framing-grid" hx-swap-oob="innerHTML">3 × 2<input type="hidden" name="grid" value="3x2"></div>"#), "{html}");
        assert!(!html.contains("framing-zoom-field"), "{html}");
        assert!(
            html.contains(r#"viewBox="500.00 300.00 200.00 133.33""#),
            "{html}"
        );
        assert_eq!(panel_polygons(&html, "frame panel").len(), 6, "{html}");
    }

    #[tokio::test]
    async fn a_minus_to_one_panel_answers_single_mode_and_its_whole_view() {
        let html = readout_of(with(&[
            ("mode", "mosaic"),
            ("grid", "2x1"),
            ("overlap", "15"),
            ("handles", "remove-right"),
        ]))
        .await;
        assert!(
            html.contains(r#"<input type="radio" name="mode" value="single" checked> Single"#),
            "{html}"
        );
        // The grid kept for Mosaic, and single mode's whole view.
        assert!(
            html.contains(r#"2 × 1<input type="hidden" name="grid" value="2x1">"#),
            "{html}"
        );
        assert!(
            html.contains(r#"<div id="framing-zoom-field" hx-swap-oob="innerHTML"><input type="hidden" name="zoom" value=""></div>"#),
            "{html}"
        );
        let single = view().view_box(Layout::Single);
        assert!(
            html.contains(&format!(r#"viewBox="{single}" data-fit="{single}""#)),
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
        let html = readout_of(with(&[
            ("mode", "mosaic"),
            ("grid", "2x1"),
            ("overlap", "15"),
        ]))
        .await;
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
        let view = view();
        let pressed = view.press(
            framing(&view, Layout::Single, DEFAULT_GRID),
            Press::Add(Side::Right),
        );
        let (ra, dec) = (hours(pressed.centre.ra_deg), pressed.centre.dec_deg);
        let mut targets = MockTargetsClient::new();
        targets
            .expect_update_target()
            .withf(move |_, fields| {
                let at = |name: &str| fields.get(name).and_then(Value::as_f64).unwrap();
                close(at("ra_hours"), ra, 1e-9)
                    && close(at("dec_degrees"), dec, 1e-9)
                    && fields.get("mosaic")
                        == Some(&json!({ "train_id": "main", "columns": 2, "rows": 1,
                                         "overlap_percent": 15 }))
            })
            .times(1)
            .returning(|_, _| Ok(()));
        let form = with(&[
            ("mode", "single"),
            ("grid", "2x1"),
            ("overlap", "15"),
            ("handles", "add-right"),
        ]);
        let response = apply(targets, form).await;
        assert!(response.headers().get("HX-Redirect").is_some());
    }
}
