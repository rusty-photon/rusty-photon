//! The sky, `GET /targets/{slug}/sky` (`docs/services/ui-htmx.md` § The
//! sky): an SVG of the survey image with the imaging train's frame drawn
//! on it, a compass and a 1° scale bar, which the review page loads as a
//! fragment.
//!
//! The frame is the first imaging train's, at the angle the train frames
//! the target at ([`frame_angle`]); a mosaic draws its panels, numbered,
//! with its own train's frame ([`panels_markup`]), where `rp-targets`'
//! `Mosaic::panels` places them. The survey image is a frame of the
//! configured `sky-survey-camera` instance ([`crate::survey_camera`]); when
//! none can be had, the frame is drawn on a plain field, captioned with the
//! reason. All geometry is [`crate::sky`]'s. The framing view
//! ([`super::framing`]) draws from the same facts ([`sky_facts`]) and with
//! the same pieces.

use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use maud::{html, Html};
use rusty_photon_preview::Levels;
use serde_json::Value;
use tracing::debug;

use super::{config_join, grid_text, parse_row, ConfigJoin, ImagingTrain, Row};
use crate::sky::{
    frame_corners, mosaic_panels, Bounds, Field, ImageProjection, Pixel, SkyPoint, ViewBox,
};
use crate::survey_camera::{FrameField, Planes, Survey, SurveyError, SurveyFrame};
use crate::targets_client::TargetsError;
use crate::AppState;

/// The widest PNG the survey image is rendered at: the review page shows a
/// thumbnail, and the SVG scales the bitmap to the image's own pixels.
const THUMBNAIL_PX: u32 = 800;

/// The lengths the scale bar takes, in arcminutes, longest first: a degree,
/// or on an image too narrow to hold one, the longest of the others that
/// fits.
const SCALE_BAR_ARCMIN: [(f64, &str); 5] = [
    (60.0, "1°"),
    (30.0, "30′"),
    (10.0, "10′"),
    (5.0, "5′"),
    (1.0, "1′"),
];

/// The angle the frame is drawn at (rp.md § Position angle).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum FrameAngle {
    /// The frame is at this angle, degrees east of north.
    At(f64),
    /// A train with no rotator whose camera's angle nobody has told rp: the
    /// frame is drawn north-up and dashed, since the camera's may be turned
    /// any amount from it.
    NotConfigured,
}

impl FrameAngle {
    /// The angle the frame is drawn at: north-up when it is not
    /// configured.
    pub(super) const fn drawn_deg(self) -> f64 {
        match self {
            Self::At(angle) => angle,
            Self::NotConfigured => 0.0,
        }
    }
}

/// The angle `train` frames a target whose own angle is `target_angle`
/// at: on a train with no rotator, the angle its camera is mounted at,
/// whatever the target's says, since nothing turns the camera; on a train
/// with a rotator, the target's effective angle (its own, else the
/// train's default, else north-up).
pub(super) fn frame_angle(train: &ImagingTrain, target_angle: Option<f64>) -> FrameAngle {
    match (&train.rotator, train.default_angle) {
        (None, Some(angle)) => FrameAngle::At(angle),
        (None, None) => FrameAngle::NotConfigured,
        (Some(_), default) => FrameAngle::At(target_angle.or(default).unwrap_or(0.0)),
    }
}

/// The review page's placeholder, which loads the sky once the page has
/// rendered, its loading animation turning meanwhile. A target's first
/// survey frame is a survey cutout the instance has not cached, which
/// takes up to two minutes. Its empty `sky-words` holds the place of the
/// sky's caption, so what is below stays put as the sky lands.
pub(super) fn placeholder(slug: &str) -> Html {
    html! {
        div #sky.sky.awaiting hx-get={ "/targets/" (slug) "/sky" } hx-trigger="load"
            hx-swap="outerHTML" {
            div.sky-loading {
                p.load-waiting {
                    (spinner())
                    "Drawing the sky… A target's first survey frame takes up to two minutes."
                }
                p.load-failed {
                    "The connection ended before the sky arrived. "
                    (retry(slug))
                }
            }
            div.sky-words {}
        }
    }
}

/// The loading animation of a placeholder that waits for a survey frame: a
/// ring the stylesheet turns, which says nothing a screen reader needs, as
/// the placeholder's words say it.
pub(super) const fn spinner() -> Html {
    html! { span.spinner aria-hidden="true" {} }
}

/// What is drawn of the imaging train.
#[derive(Debug, Clone)]
pub(super) enum TrainFrame {
    /// No imaging train: the image alone.
    NoTrain,
    /// The train's field is unknown: no frame, and why.
    FieldUnknown { train: String, why: Html },
    /// The frame.
    Drawn {
        train: String,
        field: Field,
        angle: FrameAngle,
        rotator: bool,
    },
}

impl TrainFrame {
    pub(super) const fn field(&self) -> Option<Field> {
        match self {
            Self::Drawn { field, .. } => Some(*field),
            Self::NoTrain | Self::FieldUnknown { .. } => None,
        }
    }
}

/// A survey frame and the PNG it renders as.
#[derive(Debug)]
pub(super) struct SurveyImage {
    pub(super) frame: SurveyFrame,
    pub(super) png: Vec<u8>,
    /// The levels a black and white frame's PNG is stretched between, which
    /// the framing view draws its wider survey image at; `None` for a colour
    /// one, drawn under the fixed gamma curve.
    pub(super) levels: Option<Levels>,
}

/// What the frame is drawn on.
#[derive(Debug)]
pub(super) enum Background {
    /// The survey image.
    Image(SurveyImage),
    /// A plain dark field, and why: the caption, and whether asking again
    /// can help.
    Plain(String, bool),
}

impl Background {
    /// The image's projection: the survey frame's, pointed at `centre`, or
    /// the plain field round it, sized by `field`.
    pub(super) fn projection(&self, centre: SkyPoint, field: Option<Field>) -> ImageProjection {
        match self {
            Self::Image(image) => image.frame.projection(centre),
            Self::Plain(..) => ImageProjection::plain(centre, field),
        }
    }
}

/// What the sky is drawn from: the target, its centre, the imaging train's
/// frame, the image, and how many frames the target has.
#[derive(Debug)]
pub(super) struct SkyFacts {
    pub(super) row: Row,
    pub(super) centre: SkyPoint,
    pub(super) train: TrainFrame,
    pub(super) background: Background,
    /// The frames rp counts against the target's goals (each goal's
    /// `total`, summed).
    pub(super) frames: u64,
}

/// `GET /targets/{slug}/sky`.
pub async fn sky_fragment(State(state): State<AppState>, Path(slug): Path<String>) -> Response {
    sky_state(&state, &slug).await.into_response()
}

async fn sky_state(state: &AppState, slug: &str) -> Html {
    match sky_facts(state, slug, THUMBNAIL_PX).await {
        Ok(facts) => {
            debug!(slug, train = ?facts.train, "drew the sky");
            sky_markup(slug, &facts)
        }
        Err(err) => unavailable(slug, &err.to_string()),
    }
}

/// Read the target and rp's facts for its sky, and take the survey image
/// pointed at its centre, rendered at most `png_px` wide; the target and
/// the context are rp's to give, so either failing fails the sky.
pub(super) async fn sky_facts(
    state: &AppState,
    slug: &str,
    png_px: u32,
) -> Result<SkyFacts, TargetsError> {
    let rp = state.rp();
    let target = rp.targets.get_target(slug).await?;
    let row = parse_row(&target);
    let centre = SkyPoint::from_hours(row.ra_hours, row.dec_degrees);
    let survey = async {
        match state.survey_camera() {
            Some(camera) => Some(camera.frame(centre, FrameField::Own).await),
            None => None,
        }
    };
    let (train, survey) = tokio::join!(imaging_frame(state, &row), survey);
    let train = train?;
    let background = match survey {
        None => Background::Plain(
            "No survey camera is configured (survey_camera), so the frame is drawn on a \
             plain field."
                .to_string(),
            false,
        ),
        Some(Ok(frame)) => rendered(frame, png_px),
        Some(Err(err)) => background_for(&err),
    };
    Ok(SkyFacts {
        row,
        centre,
        train,
        background,
        frames: frames_taken(&target),
    })
}

/// What is drawn of the imaging train for the target `row`, from rp's
/// configuration: a mosaic's panels are frames of its own train, a single
/// frame is the first imaging train's. rp's facts alone, no survey frame,
/// so the framing view's page names the train while its view loads.
pub(super) async fn imaging_frame(state: &AppState, row: &Row) -> Result<TrainFrame, TargetsError> {
    let join = config_join(&state.rp().targets.target_context().await?);
    Ok(match &row.mosaic {
        Some(mosaic) => match join
            .imaging_trains
            .iter()
            .find(|train| train.id == mosaic.train_id)
        {
            Some(train) => train_frame(state, train, row).await,
            None => TrainFrame::FieldUnknown {
                train: mosaic.train_id.clone(),
                why: html! {
                    "the mosaic's train " code { (mosaic.train_id) }
                    " is not an imaging train of the rig"
                },
            },
        },
        None => match join.imaging_trains.first() {
            Some(train) => train_frame(state, train, row).await,
            None => TrainFrame::NoTrain,
        },
    })
}

/// What is drawn of `train` for the target `row`: its frame at the angle
/// it frames the target at, or why its field is unknown.
async fn train_frame(state: &AppState, train: &ImagingTrain, row: &Row) -> TrainFrame {
    match train.field {
        Some(field) => TrainFrame::Drawn {
            train: train.id.clone(),
            field,
            angle: frame_angle(train, row.position_angle_degrees),
            rotator: train.rotator.is_some(),
        },
        None => TrainFrame::FieldUnknown {
            train: train.id.clone(),
            why: field_unknown(state, &train.id).await,
        },
    }
}

/// The frames rp counts against `target`'s goals: each goal's `total`,
/// summed. rp refuses two goals that could count the same frame, so no
/// frame is counted twice.
pub(super) fn frames_taken(target: &Value) -> u64 {
    target
        .get("progress")
        .and_then(Value::as_array)
        .map_or(0, |progress| {
            progress
                .iter()
                .filter_map(|goal| goal.get("total").and_then(Value::as_u64))
                .fold(0, u64::saturating_add)
        })
}

/// `pixels`, `width` by `height` in each of `planes`, as a PNG at most
/// `png_px` wide: grayscale of one plane, stretched between `levels` when
/// given and between its own percentiles when not, and colour of three,
/// under the fixed gamma curve, which takes no levels.
fn png_of(
    planes: Planes,
    pixels: &[i32],
    (width, height): (u32, u32),
    png_px: u32,
    levels: Option<Levels>,
) -> Result<Vec<u8>, rusty_photon_preview::RenderError> {
    let size = |px: u32| usize::try_from(px).unwrap_or(usize::MAX);
    let (width, height) = (size(width), size(height));
    match (planes, levels) {
        (Planes::Grey, Some(levels)) => {
            rusty_photon_preview::render_png_with_levels(pixels, width, height, png_px, levels)
        }
        (Planes::Grey, None) => rusty_photon_preview::render_png(pixels, width, height, png_px),
        (Planes::Rgb, _) => rusty_photon_preview::render_rgb_png(pixels, width, height, png_px),
    }
}

/// `frame` as a PNG at most `png_px` wide, and the levels a black and white
/// frame's is stretched between.
fn stretched(
    frame: &SurveyFrame,
    png_px: u32,
) -> Result<(Vec<u8>, Option<Levels>), rusty_photon_preview::RenderError> {
    let size = |px: u32| usize::try_from(px).unwrap_or(usize::MAX);
    let levels = match frame.planes {
        Planes::Grey => Some(rusty_photon_preview::levels(
            &frame.pixels,
            size(frame.width_px),
            size(frame.height_px),
            png_px,
        )?),
        Planes::Rgb => None,
    };
    let png = png_of(
        frame.planes,
        &frame.pixels,
        (frame.width_px, frame.height_px),
        png_px,
        levels,
    )?;
    Ok((png, levels))
}

/// `frame` as a PNG at most `png_px` wide at another image's stretch:
/// between `levels` for a black and white frame, which a frame asked for
/// without them takes from its own percentiles, and under the fixed gamma
/// curve for a colour one (ui-htmx.md § The wider survey image, *One
/// stretch for both images*).
pub(super) fn png_at(
    frame: &SurveyFrame,
    png_px: u32,
    levels: Option<Levels>,
) -> Result<Vec<u8>, rusty_photon_preview::RenderError> {
    png_of(
        frame.planes,
        &frame.pixels,
        (frame.width_px, frame.height_px),
        png_px,
        levels,
    )
}

/// The survey frame as a PNG at most `png_px` wide, or the plain field
/// when it cannot be rendered.
fn rendered(frame: SurveyFrame, png_px: u32) -> Background {
    match stretched(&frame, png_px) {
        Ok((png, levels)) => Background::Image(SurveyImage { frame, png, levels }),
        Err(err) => background_for(&SurveyError::Frame(err.to_string())),
    }
}

fn background_for(err: &SurveyError) -> Background {
    debug!(error = %err, "no survey image");
    Background::Plain(
        format!("{err}, so the frame is drawn on a plain field."),
        err.retry_helps(),
    )
}

/// Why `train`'s field is unknown, from `get_train_info`: the train
/// configures no focal length, or its camera's geometry is not recorded
/// yet.
async fn field_unknown(state: &AppState, train: &str) -> Html {
    match state.rp().targets.train_info(train).await {
        Ok(info)
            if info
                .get("focal_length_mm")
                .is_none_or(serde_json::Value::is_null) =>
        {
            html! { code { (train) } " has no " code { "focal_length_mm" } }
        }
        Ok(_) => html! {
            "the field of " code { (train) } " is not known until its camera connects"
        },
        Err(err) => html! { "the field of " code { (train) } " is not known: " (err.to_string()) },
    }
}

/// The sky section when rp's facts for it cannot be read.
fn unavailable(slug: &str, detail: &str) -> Html {
    html! {
        div #sky.sky {
            p.sky-note.sky-problem { "The sky cannot be drawn: " (detail) }
            (retry(slug))
        }
    }
}

fn retry(slug: &str) -> Html {
    html! {
        button.link.sky-retry type="button" hx-get={ "/targets/" (slug) "/sky" }
            hx-target="#sky" hx-swap="outerHTML" { "Retry" }
    }
}

/// The image the frame is drawn over, in its own pixels: the survey image
/// as a PNG data URI stretched over them, or the plain field.
pub(super) fn background_markup(background: &Background, projection: &ImageProjection) -> Html {
    let (width, height) = (projection.width_px, projection.height_px);
    html! {
        @match background {
            Background::Image(SurveyImage { png, .. }) => image.survey-image
                href={ "data:image/png;base64,"
                    (base64::engine::general_purpose::STANDARD.encode(png)) }
                x="0" y="0" width=(width) height=(height)
                preserveAspectRatio="none" {},
            Background::Plain(..) => rect.plain-field x="0" y="0"
                width=(width) height=(height) fill="#050507" {},
        }
    }
}

/// The note under a frame whose camera's angle is not configured.
pub(super) fn not_configured_note(train: &str) -> Html {
    html! {
        "the angle " code { (train) } "'s camera sits at is not configured ("
        code { "default_position_angle_degrees" } "): the frame is drawn north-up"
    }
}

fn sky_markup(slug: &str, facts: &SkyFacts) -> Html {
    let SkyFacts {
        row,
        centre,
        train,
        background,
        ..
    } = facts;
    let projection = background.projection(*centre, train.field());
    let (width, height) = (projection.width_px, projection.height_px);
    html! {
        div #sky.sky {
            svg.sky-view xmlns="http://www.w3.org/2000/svg"
                viewBox={ "0 0 " (width) " " (height) }
                role="img" aria-label={ "The sky around " (row.display_name) }
                data-arcsec-per-px=(format!("{:.3}", projection.arcsec_per_px_x)) {
                (background_markup(background, &projection))
                (frame_drawing(&projection, row, *centre, train))
                (compass(f64::from(width), f64::from(height)))
                (scale_bar(projection.degree_px(), f64::from(width), f64::from(height)))
            }
            div.sky-words {
                p.sky-caption { (caption(&projection, background, train, row.mosaic.as_ref())) }
                @if let TrainFrame::FieldUnknown { why, .. } = train {
                    p.sky-note { (why) }
                }
                @if let TrainFrame::Drawn { train, angle: FrameAngle::NotConfigured, .. } = train {
                    p.sky-note { (not_configured_note(train)) }
                }
                @if let Background::Plain(why, can_retry) = background {
                    p.sky-note.sky-problem { (why) }
                    @if *can_retry { (retry(slug)) }
                }
            }
        }
    }
}

/// The corners of the frame a camera of `field` at `angle_deg` takes
/// centred on `centre`, as an SVG `points` list in the image's pixels;
/// `None` when a corner lies beyond the image's tangent plane.
pub(super) fn frame_points(
    projection: &ImageProjection,
    centre: SkyPoint,
    field: Field,
    angle_deg: f64,
) -> Option<String> {
    corner_pixels(projection, frame_corners(centre, field, angle_deg)).map(|c| points_text(&c))
}

/// `corners` on the image; `None` when one lies beyond the image's tangent
/// plane.
fn corner_pixels(
    projection: &ImageProjection,
    corners: impl IntoIterator<Item = SkyPoint>,
) -> Option<Vec<Pixel>> {
    corners
        .into_iter()
        .map(|corner| projection.pixel(corner))
        .collect()
}

/// Pixels as an SVG `points` list, each to a hundredth of a pixel.
fn points_text(pixels: &[Pixel]) -> String {
    pixels
        .iter()
        .map(|pixel| format!("{},{}", fmt(pixel.x), fmt(pixel.y)))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The frame on the image, corners in its pixels; for a mosaic, its
/// panels, numbered.
fn frame_drawing(
    projection: &ImageProjection,
    row: &Row,
    centre: SkyPoint,
    train: &TrainFrame,
) -> Html {
    let TrainFrame::Drawn {
        train,
        field,
        angle,
        ..
    } = train
    else {
        return html! {};
    };
    let dashed = matches!(angle, FrameAngle::NotConfigured);
    let angle_deg = angle.drawn_deg();
    if let Some(mosaic) = &row.mosaic {
        return mosaic_panels(mosaic, row.ra_hours, row.dec_degrees, *field, angle_deg)
            .map_or_else(
                || html! {},
                |layout| {
                    let class = if dashed {
                        "frame panel dashed"
                    } else {
                        "frame panel"
                    };
                    panels_markup(projection, &layout, class, true, train, angle_deg, None)
                },
            );
    }
    let Some(points) = frame_points(projection, centre, *field, angle_deg) else {
        return html! {};
    };
    html! {
        polygon class={ "frame" @if dashed { " dashed" } } points=(points)
            data-train=(train) data-angle=(format!("{angle_deg:.1}"))
            vector-effect="non-scaling-stroke" {}
    }
}

/// A mosaic's panels on the image, in panel order: each the frame the
/// camera takes at the panel's centre, its corners in the image's pixels,
/// carrying its number and its centre in rp's units, and, when
/// `numbered`, its number at its centre, a third of the panel's height
/// and at most `largest_number` pixels. A panel with a corner beyond the
/// image's tangent plane is left out.
pub(super) fn panels_markup(
    projection: &ImageProjection,
    layout: &rp_targets::PanelLayout,
    class: &str,
    numbered: bool,
    train: &str,
    angle_deg: f64,
    largest_number: Option<f64>,
) -> Html {
    html! {
        @for panel in &layout.panels {
            @if let Some(corners) =
                corner_pixels(projection, panel.corners.map(SkyPoint::from)) {
                polygon class=(class) points=(points_text(&corners))
                    data-panel=(panel.number)
                    data-ra-hours=(format!("{:.7}", panel.centre.ra_hours()))
                    data-dec-degrees=(format!("{:.7}", panel.centre.dec_degrees()))
                    data-train=(train) data-angle=(format!("{angle_deg:.1}"))
                    vector-effect="non-scaling-stroke" {}
                @if numbered {
                    @if let Some(at) = projection.pixel(SkyPoint::from(panel.centre)) {
                        // A third of the panel's height on the image: its
                        // top-left corner to its bottom-left.
                        @let third = corners.first().zip(corners.get(3)).map_or(12.0, |(top, bottom)| {
                            (top.x - bottom.x).hypot(top.y - bottom.y) / 3.0
                        });
                        @let size = largest_number.map_or(third, |largest| third.min(largest));
                        text.panel-number data-panel=(panel.number) x=(fmt(at.x)) y=(fmt(at.y))
                            font-size=(fmt(size)) text-anchor="middle"
                            dominant-baseline="central" { (panel.number) }
                    }
                }
            }
        }
    }
}

/// How much wider and taller than the frame, or the mosaic, the targets
/// list's thumbnail shows round it.
const THUMBNAIL_MARGIN: f64 = 1.25;

/// The width of the PNG under a list thumbnail over the survey image: twice
/// the thumbnail's 132 CSS pixels, for a screen of two pixels a CSS pixel.
const LIST_THUMBNAIL_PX: u32 = 264;

/// How near a whole pixel a thumbnail's edge must lie to be taken as it.
///
/// The edges come through the projection's trigonometry, whose last bit
/// differs between platforms' maths libraries: an edge that is pixel 2 on
/// Linux reads 1.999… on macOS, and a floor or a ceiling would put the
/// crop, or the view's height, a whole pixel apart.
const WHOLE_PX_TOLERANCE: f64 = 1e-6;

/// `value`, or the whole pixel it lies within [`WHOLE_PX_TOLERANCE`] of.
fn whole_px(value: f64) -> f64 {
    let nearest = value.round();
    if (value - nearest).abs() < WHOLE_PX_TOLERANCE {
        nearest
    } else {
        value
    }
}

/// The train a row's thumbnail frames it with and the train's field: the
/// sky's, a mosaic's `train_id`, else the first imaging train; `None` for
/// a train whose field rp does not know, or no imaging train.
fn thumbnail_train<'a>(row: &Row, join: &'a ConfigJoin) -> Option<(&'a ImagingTrain, Field)> {
    let train = row.mosaic.as_ref().map_or_else(
        || join.imaging_trains.first(),
        |mosaic| {
            join.imaging_trains
                .iter()
                .find(|train| train.id == mosaic.train_id)
        },
    )?;
    Some((train, train.field?))
}

/// The frame of `train`, or `row`'s mosaic's panels, at the angle the train
/// frames the target at, on `projection`: their corners and their drawing;
/// `None` when none can be placed on it.
fn thumbnail_drawing(
    row: &Row,
    train: &ImagingTrain,
    field: Field,
    projection: &ImageProjection,
) -> Option<(Vec<Pixel>, Html)> {
    let centre = SkyPoint::from_hours(row.ra_hours, row.dec_degrees);
    let angle = frame_angle(train, row.position_angle_degrees);
    let angle_deg = angle.drawn_deg();
    let dashed = matches!(angle, FrameAngle::NotConfigured);
    let (corners, drawing) = if let Some(mosaic) = &row.mosaic {
        let layout = mosaic_panels(mosaic, row.ra_hours, row.dec_degrees, field, angle_deg)?;
        let corners = corner_pixels(
            projection,
            layout
                .panels
                .iter()
                .flat_map(|panel| panel.corners.map(SkyPoint::from)),
        );
        let class = if dashed {
            "frame panel dashed"
        } else {
            "frame panel"
        };
        let drawing = panels_markup(
            projection, &layout, class, false, &train.id, angle_deg, None,
        );
        (corners, drawing)
    } else {
        let corners = corner_pixels(projection, frame_corners(centre, field, angle_deg));
        let drawing = html! {
            @if let Some(corners) = &corners {
                polygon class={ "frame" @if dashed { " dashed" } } points=(points_text(corners))
                    data-train=(train.id) data-angle=(format!("{angle_deg:.1}"))
                    vector-effect="non-scaling-stroke" {}
            }
        };
        (corners, drawing)
    };
    corners
        .filter(|corners| !corners.is_empty())
        .map(|corners| (corners, drawing))
}

/// The targets list's thumbnail of `row`: the imaging train's frame, or
/// its mosaic's panels, at the angle the train frames the target at, on a
/// plain dark field (`docs/services/ui-htmx.md` § The inbox page). The
/// view holds the frame or the panels whole, centred, with a margin, at
/// 3 : 2; a train whose field rp does not know, or no imaging train,
/// leaves the field empty but for a mark at the target's centre. With a
/// survey camera (`survey`), a thumbnail with a frame asks for itself over
/// the survey image once its row comes into view ([`thumbnail_fragment`]),
/// one thumbnail at a time, queued in the page, so a camera taking its
/// frames one after another holds one of the browser's connections to the
/// BFF, not all of them.
pub(super) fn thumbnail(row: &Row, join: &ConfigJoin, survey: bool) -> Html {
    let centre = SkyPoint::from_hours(row.ra_hours, row.dec_degrees);
    let drawn = thumbnail_train(row, join).and_then(|(train, field)| {
        thumbnail_drawing(
            row,
            train,
            field,
            &ImageProjection::plain(centre, Some(field)),
        )
    });
    let Some((corners, drawing)) = drawn else {
        return html! { span.thumb-sky { (thumbnail_mark(centre)) } };
    };
    let svg = thumbnail_svg(&thumbnail_view(&corners), &drawing, None);
    html! {
        @if survey {
            span.thumb-sky hx-get={ "/targets/" (row.slug) "/thumbnail" }
                hx-trigger="intersect once" hx-swap="outerHTML"
                hx-sync="closest #targets-page:queue all" { (svg) }
        } @else {
            span.thumb-sky { (svg) }
        }
    }
}

/// `GET /targets/{slug}/thumbnail`: the targets list's thumbnail of the
/// target over the part of the survey image its view shows; nothing to
/// swap (`HX-Reswap: none`), so the row keeps its plain field, when the
/// image cannot be had or rp's facts cannot be read.
pub async fn thumbnail_fragment(
    State(state): State<AppState>,
    Path(slug): Path<String>,
) -> Response {
    thumbnail_over_survey(&state, &slug).await.map_or_else(
        || ([("HX-Reswap", "none")], "").into_response(),
        IntoResponse::into_response,
    )
}

async fn thumbnail_over_survey(state: &AppState, slug: &str) -> Option<Html> {
    let camera = state.survey_camera()?;
    let rp = state.rp();
    let (target, context) = tokio::join!(rp.targets.get_target(slug), rp.targets.target_context());
    let (target, context) = match (target, context) {
        (Ok(target), Ok(context)) => (target, context),
        (Err(err), _) | (_, Err(err)) => {
            debug!(slug, error = %err, "no thumbnail over the survey image: rp's facts");
            return None;
        }
    };
    let row = parse_row(&target);
    let join = config_join(&context);
    let (train, field) = thumbnail_train(&row, &join)?;
    let centre = SkyPoint::from_hours(row.ra_hours, row.dec_degrees);
    let frame = camera
        .frame(centre, FrameField::Own)
        .await
        .map_err(|err| debug!(slug, error = %err, "no thumbnail over the survey image"))
        .ok()?;
    let projection = frame.projection(centre);
    let (corners, drawing) = thumbnail_drawing(&row, train, field, &projection)?;
    let view = thumbnail_view(&corners);
    let image = cropped_png(&frame, view)?;
    Some(html! { span.thumb-sky { (thumbnail_svg(&view, &drawing, Some(&image))) } })
}

/// The part of the survey image a thumbnail's view shows: its rectangle in
/// the image's pixels and a PNG of it.
#[derive(Debug)]
struct SurveyPart {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    png: Vec<u8>,
}

/// The part of the survey image a thumbnail's view shows, as a PNG at most
/// [`LIST_THUMBNAIL_PX`] across, stretched over that part alone; `None`
/// when the view shows none of the image or it does not render.
fn cropped_png(
    frame: &SurveyFrame,
    (left, top, width, height): (f64, f64, f64, f64),
) -> Option<SurveyPart> {
    // The first pixel boundary at or past `value`, within the frame's
    // `end`: the crop's edges on the image, found without a cast.
    let boundary =
        |value: f64, end: u32| (0..=end).find(|&px| f64::from(px) >= value).unwrap_or(end);
    let (x0, y0) = (
        boundary(whole_px(left).floor(), frame.width_px),
        boundary(whole_px(top).floor(), frame.height_px),
    );
    let (x1, y1) = (
        boundary(whole_px(left + width).ceil(), frame.width_px),
        boundary(whole_px(top + height).ceil(), frame.height_px),
    );
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let index = |value: u32| usize::try_from(value).unwrap_or(usize::MAX);
    let row_px = index(frame.width_px);
    let rows = index(frame.height_px);
    let pixels: Vec<i32> = (0..frame.planes.count())
        .flat_map(|plane| {
            let first = plane.saturating_mul(rows);
            first.saturating_add(index(y0))..first.saturating_add(index(y1))
        })
        .flat_map(|row| {
            let start = row.saturating_mul(row_px).saturating_add(index(x0));
            let end = row.saturating_mul(row_px).saturating_add(index(x1));
            frame
                .pixels
                .get(start..end)
                .unwrap_or_default()
                .iter()
                .copied()
        })
        .collect();
    let (crop_w, crop_h) = (x1.saturating_sub(x0), y1.saturating_sub(y0));
    let png = png_of(
        frame.planes,
        &pixels,
        (crop_w, crop_h),
        LIST_THUMBNAIL_PX,
        None,
    )
    .map_err(|err| debug!(error = %err, "the thumbnail's part of the survey image"))
    .ok()?;
    Some(SurveyPart {
        x: x0,
        y: y0,
        width: crop_w,
        height: crop_h,
        png,
    })
}

/// The thumbnail's view round `corners`: their extent, [`THUMBNAIL_MARGIN`]
/// times as wide and tall, centred, then widened or heightened to 3 : 2
/// with a height of a whole, even number of pixels, so that the width is a
/// whole number too and the view is 3 : 2 exactly. `corners` is not empty.
fn thumbnail_view(corners: &[Pixel]) -> (f64, f64, f64, f64) {
    let (mut left, mut top, mut right, mut bottom) = (
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    );
    for corner in corners {
        left = left.min(corner.x);
        right = right.max(corner.x);
        top = top.min(corner.y);
        bottom = bottom.max(corner.y);
    }
    let wide = (right - left) * THUMBNAIL_MARGIN;
    let tall = (bottom - top) * THUMBNAIL_MARGIN;
    let height = (whole_px(tall.max(wide / 1.5) / 2.0).ceil() * 2.0).max(2.0);
    let width = height * 1.5;
    (
        (left + right - width) / 2.0,
        (top + bottom - height) / 2.0,
        width,
        height,
    )
}

/// The thumbnail with no frame to draw: the plain field round the target,
/// its centre marked.
fn thumbnail_mark(centre: SkyPoint) -> Html {
    let projection = ImageProjection::plain(centre, None);
    let (width, height) = (
        f64::from(projection.width_px),
        f64::from(projection.height_px),
    );
    let view = (0.0, 0.0, width, height);
    thumbnail_svg(
        &view,
        &html! {
            circle.target-mark cx=(fmt(width / 2.0)) cy=(fmt(height / 2.0)) r=(fmt(height / 40.0)) {}
        },
        None,
    )
}

/// The thumbnail's drawing over the plain field that fills `view`, and
/// over the part of the survey image `image` holds, at its pixels'
/// rectangle.
fn thumbnail_svg(
    (left, top, width, height): &(f64, f64, f64, f64),
    drawing: &Html,
    image: Option<&SurveyPart>,
) -> Html {
    html! {
        svg.thumb-view xmlns="http://www.w3.org/2000/svg"
            viewBox={ (fmt(*left)) " " (fmt(*top)) " " (fmt(*width)) " " (fmt(*height)) }
            aria-hidden="true" focusable="false" {
            rect.thumb-field x=(fmt(*left)) y=(fmt(*top)) width=(fmt(*width)) height=(fmt(*height)) {}
            @if let Some(part) = image {
                image.survey-image
                    href={ "data:image/png;base64,"
                        (base64::engine::general_purpose::STANDARD.encode(&part.png)) }
                    x=(part.x) y=(part.y) width=(part.width) height=(part.height)
                    preserveAspectRatio="none" {}
            }
            (drawing)
        }
    }
}

/// Whether any of `layout`'s panels reaches beyond `within`, a part of the
/// image's drawing in its pixels (the image itself, or the widest view the
/// wider survey image covers): a corner off it, or beyond the image's
/// tangent plane.
pub(super) fn panels_beyond(
    projection: &ImageProjection,
    layout: &rp_targets::PanelLayout,
    within: ViewBox,
) -> bool {
    layout.panels.iter().any(|panel| {
        panel.corners.iter().any(|corner| {
            projection
                .pixel(SkyPoint::from(*corner))
                .and_then(|pixel| Bounds::of(&[pixel]))
                .is_none_or(|at| !within.holds(at))
        })
    })
}

/// North up, east left, in the top-right corner of an image `width` ×
/// `height` pixels.
pub(super) fn compass(width: f64, height: f64) -> Html {
    let arm = width.min(height) / 10.0;
    let margin = width.min(height) / 25.0;
    // The letters' size, and the room each takes beyond its arm.
    let text = arm * 0.4;
    let (gap, drop) = (text * 0.3, text * 0.35);
    let (x, y) = (width - margin - text, margin + arm + text);
    html! {
        g.compass {
            line x1=(fmt(x)) y1=(fmt(y)) x2=(fmt(x)) y2=(fmt(y - arm))
                vector-effect="non-scaling-stroke" {}
            line x1=(fmt(x)) y1=(fmt(y)) x2=(fmt(x - arm)) y2=(fmt(y))
                vector-effect="non-scaling-stroke" {}
            text x=(fmt(x)) y=(fmt(y - arm - gap)) font-size=(fmt(text))
                text-anchor="middle" { "N" }
            text x=(fmt(x - arm - gap)) y=(fmt(y + drop)) font-size=(fmt(text))
                text-anchor="end" { "E" }
        }
    }
}

/// A degree along the `x` axis of an image `width` × `height` pixels, a
/// degree `degree_px` long, in its bottom-left corner; on an image too
/// narrow to hold a degree, the longest of 30′, 10′, 5′ and 1′ that fits.
pub(super) fn scale_bar(degree_px: f64, width: f64, height: f64) -> Html {
    let margin = width.min(height) / 25.0;
    let room = width / 2.0;
    let (length, label) = SCALE_BAR_ARCMIN
        .iter()
        .map(|&(arcmin, label)| (degree_px * arcmin / 60.0, label))
        .find(|&(length, _)| length <= room)
        .unwrap_or((degree_px / 60.0, "1′"));
    let y = height - margin;
    let text = width.min(height) / 25.0;
    let lift = text / 2.0;
    html! {
        g.scale-bar data-length-px=(fmt(length)) {
            line x1=(fmt(margin)) y1=(fmt(y)) x2=(fmt(margin + length)) y2=(fmt(y))
                vector-effect="non-scaling-stroke" {}
            text x=(fmt(margin + length / 2.0)) y=(fmt(y - lift)) font-size=(fmt(text))
                text-anchor="middle" { (label) }
        }
    }
}

/// What the sky shows: the image's extent, the frame's train, field and
/// angle, and a mosaic's grid and overlap.
fn caption(
    projection: &ImageProjection,
    background: &Background,
    train: &TrainFrame,
    mosaic: Option<&rp_targets::Mosaic>,
) -> String {
    let caption = frame_caption(projection, background, train);
    match mosaic {
        Some(mosaic) => format!(
            "{caption} · {} mosaic, {} % overlap",
            grid_text(mosaic.columns, mosaic.rows),
            mosaic.overlap_percent
        ),
        None => caption,
    }
}

/// The survey and the service it came from, the image's extent, and the
/// frame's train, field and angle.
fn frame_caption(
    projection: &ImageProjection,
    background: &Background,
    train: &TrainFrame,
) -> String {
    let extent = format!(
        "{:.2}° × {:.2}°",
        f64::from(projection.width_px) * projection.arcsec_per_px_x / 3600.0,
        f64::from(projection.height_px) * projection.arcsec_per_px_y / 3600.0
    );
    let image = match background {
        Background::Image(SurveyImage { frame, .. }) => match &frame.survey {
            Some(Survey { name, credit, .. }) => {
                format!("Survey image, {name} from {credit}, {extent}")
            }
            None => format!("Survey image, {extent}"),
        },
        Background::Plain(..) => format!("Plain field, {extent}"),
    };
    match train {
        TrainFrame::Drawn {
            train,
            field,
            angle,
            rotator,
        } => {
            let size = format!("{:.2}° × {:.2}°", field.width_deg, field.height_deg);
            let at = match angle {
                FrameAngle::At(angle) => format!("at {angle:.1}°"),
                FrameAngle::NotConfigured => "drawn north-up".to_string(),
            };
            let rotator = if *rotator { "" } else { ", no rotator" };
            format!("{image} · {train} {size} {at}{rotator}")
        }
        TrainFrame::NoTrain | TrainFrame::FieldUnknown { .. } => image,
    }
}

/// A coordinate or length in the SVG, to a hundredth of a pixel.
pub(super) fn fmt(value: f64) -> String {
    format!("{value:.2}")
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::sync::Arc;

    use serde_json::{json, Value};

    use super::*;
    use crate::survey_camera::MockSurveyCamera;
    use crate::targets_client::{MockTargetsClient, TargetsError};

    fn train(rotator: Option<&str>, default_angle: Option<f64>) -> ImagingTrain {
        ImagingTrain {
            id: "main".to_string(),
            default_angle,
            rotator: rotator.map(str::to_string),
            field: None,
        }
    }

    #[test]
    fn a_thumbnails_view_holds_its_corners_at_three_to_two_exactly() {
        for corners in [
            vec![Pixel { x: 10.0, y: 20.0 }, Pixel { x: 410.0, y: 120.0 }],
            vec![Pixel { x: -5.5, y: 3.0 }, Pixel { x: 4.5, y: 303.0 }],
            vec![Pixel { x: 7.0, y: 7.0 }],
        ] {
            let (left, top, width, height) = thumbnail_view(&corners);
            assert_eq!(width, height * 1.5, "{corners:?}");
            assert_eq!(height % 2.0, 0.0, "{corners:?}");
            for corner in &corners {
                assert!(
                    (left..=left + width).contains(&corner.x)
                        && (top..=top + height).contains(&corner.y),
                    "{corner:?} outside ({left}, {top}, {width}, {height})"
                );
            }
        }
    }

    #[test]
    fn a_thumbnail_draws_the_frame_at_the_trains_angle_or_marks_the_centre() {
        let row = Row {
            ra_hours: 0.7,
            dec_degrees: 41.25,
            ..Row::default()
        };
        let mut main = train(None, Some(351.5));
        main.field = Some(Field {
            width_deg: 3.89,
            height_deg: 2.59,
        });
        let join = ConfigJoin {
            imaging_trains: vec![main],
            ..ConfigJoin::default()
        };
        let html = thumbnail(&row, &join, false).into_string();
        assert!(
            html.contains(r#"data-train="main" data-angle="351.5""#),
            "{html}"
        );
        assert!(!html.contains("target-mark"), "{html}");
        let html = thumbnail(&row, &ConfigJoin::default(), false).into_string();
        assert!(
            html.contains(r#"<circle class="target-mark""#) && !html.contains("polygon"),
            "{html}"
        );
    }

    #[test]
    fn a_train_with_no_rotator_frames_at_its_cameras_angle_whatever_the_target_says() {
        assert_eq!(
            frame_angle(&train(None, Some(351.5)), Some(30.0)),
            FrameAngle::At(351.5)
        );
    }

    #[test]
    fn a_train_with_no_rotator_and_no_default_has_no_configured_angle() {
        assert_eq!(
            frame_angle(&train(None, None), Some(30.0)),
            FrameAngle::NotConfigured
        );
    }

    #[test]
    fn a_train_with_a_rotator_frames_at_the_targets_effective_angle() {
        let rotated = train(Some("falcon"), Some(351.5));
        assert_eq!(frame_angle(&rotated, Some(30.0)), FrameAngle::At(30.0));
        assert_eq!(frame_angle(&rotated, None), FrameAngle::At(351.5));
        assert_eq!(
            frame_angle(&train(Some("falcon"), None), None),
            FrameAngle::At(0.0)
        );
    }

    /// M 31, pending, at its own angle 30°.
    fn stored_target() -> Value {
        json!({
            "slug": "m-31",
            "display_name": "M 31",
            "active": false,
            "coord": { "ra_hours": 0.7, "dec_degrees": 41.25 },
            "position_angle_degrees": 30.0,
            "goals": []
        })
    }

    /// rig2's `main`: 3.89° × 2.59°, no rotator, its camera at 351.5°.
    fn context(field: Value, default_angle: Value, rotator: Value) -> Value {
        json!({
            "filters": [],
            "trains": [
                { "train_id": "guide", "purpose": "guiding",
                  "default_position_angle_degrees": 10.0, "rotator_id": null,
                  "field_of_view_degrees": { "width": 1.0, "height": 0.8 } },
                { "train_id": "main", "purpose": "imaging",
                  "default_position_angle_degrees": default_angle,
                  "rotator_id": rotator, "field_of_view_degrees": field }
            ]
        })
    }

    fn rig2_field() -> Value {
        json!({ "width": 3.8924, "height": 2.5949 })
    }

    fn targets(context: Value) -> MockTargetsClient {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_get_target()
            .returning(|_| Ok(stored_target()));
        targets
            .expect_target_context()
            .returning(move || Ok(context.clone()));
        targets
    }

    /// A 400 × 300 survey frame at 48″ a pixel.
    fn survey_frame() -> SurveyFrame {
        SurveyFrame {
            width_px: 400,
            height_px: 300,
            planes: Planes::Grey,
            pixels: (0..120_000).collect(),
            arcsec_per_px_x: 48.0,
            arcsec_per_px_y: 48.0,
            survey: None,
        }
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

    async fn sky(targets: MockTargetsClient, survey: Option<Arc<MockSurveyCamera>>) -> String {
        let mut state = AppState::with_rp_api(Arc::new(crate::rp_client::MockRpApi::new()))
            .with_targets_client(Arc::new(targets));
        if let Some(survey) = survey {
            state = state.with_survey_camera(survey);
        }
        let response = sky_fragment(State(state), Path("m-31".to_string())).await;
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    /// The `points` of the frame's polygon.
    fn polygon_points(html: &str) -> Vec<(f64, f64)> {
        let points = html
            .split(r#"points=""#)
            .nth(1)
            .and_then(|rest| rest.split('"').next())
            .unwrap_or_else(|| panic!("no polygon in {html}"));
        points
            .split(' ')
            .map(|pair| {
                let (x, y) = pair.split_once(',').unwrap();
                (x.parse().unwrap(), y.parse().unwrap())
            })
            .collect()
    }

    async fn list_thumbnail(
        targets: MockTargetsClient,
        survey: Arc<MockSurveyCamera>,
    ) -> (Option<String>, String) {
        let state = AppState::with_rp_api(Arc::new(crate::rp_client::MockRpApi::new()))
            .with_targets_client(Arc::new(targets))
            .with_survey_camera(survey);
        let response = thumbnail_fragment(State(state), Path("m-31".to_string())).await;
        let reswap = response
            .headers()
            .get("HX-Reswap")
            .map(|value| value.to_str().unwrap().to_string());
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (reswap, String::from_utf8(bytes.to_vec()).unwrap())
    }

    #[test]
    fn a_crop_edge_a_hair_off_a_whole_pixel_crops_at_that_pixel() {
        // The thumbnail of `the_list_thumbnail_draws_the_frame_over_its_part_of_the_survey_image`,
        // its top edge as macOS's maths library leaves it.
        for top in [2.0 - 1e-9, 2.0, 2.0 + 1e-9] {
            let part = cropped_png(&survey_frame(), (-22.0, top, 444.0, 296.0)).unwrap();
            assert_eq!(
                (part.x, part.y, part.width, part.height),
                (0, 2, 400, 296),
                "top {top}"
            );
        }
        let part = cropped_png(&survey_frame(), (-22.0, 2.4, 444.0, 296.0)).unwrap();
        assert_eq!((part.y, part.height), (2, 297));
    }

    #[test]
    fn a_view_whose_height_is_a_hair_over_a_whole_even_pixel_keeps_it() {
        // Corners 236.8 px tall: 296 px with the margin, and a hair more as
        // one platform's trigonometry may leave it.
        for tall in [236.8, 236.8 + 1e-9] {
            let corners = [Pixel { x: 0.0, y: 0.0 }, Pixel { x: 10.0, y: tall }];
            let (_, _, width, height) = thumbnail_view(&corners);
            assert_eq!((width, height), (444.0, 296.0), "tall {tall}");
        }
    }

    #[tokio::test]
    async fn the_list_thumbnail_draws_the_frame_over_its_part_of_the_survey_image() {
        let (reswap, html) = list_thumbnail(
            targets(context(rig2_field(), json!(351.5), Value::Null)),
            survey(Ok(survey_frame())),
        )
        .await;
        assert_eq!(reswap, None);
        assert!(
            html.starts_with(r#"<span class="thumb-sky"><svg class="thumb-view" "#),
            "{html}"
        );
        assert!(
            html.contains(r#"<image class="survey-image" href="data:image/png;base64,iVBOR"#),
            "{html}"
        );
        // The frame's view, from x -22 to 422, is wider than the 400 px
        // image, whose part reaches both its edges.
        assert!(
            html.contains(r#"viewBox="-22.00 2.00 444.00 296.00""#),
            "{html}"
        );
        assert!(html.contains(r#"x="0" y="2" width="400""#), "{html}");
        assert!(html.contains(r#"data-angle="351.5""#), "{html}");
        assert!(!html.contains("hx-get"), "{html}");
    }

    #[tokio::test]
    async fn a_list_thumbnail_the_survey_camera_cannot_take_swaps_nothing() {
        let (reswap, html) = list_thumbnail(
            targets(context(rig2_field(), json!(351.5), Value::Null)),
            survey(Err(SurveyError::Unreachable("down".to_string()))),
        )
        .await;
        assert_eq!((reswap.as_deref(), html.as_str()), (Some("none"), ""));
    }

    #[test]
    fn a_list_thumbnail_asks_for_the_survey_image_only_with_a_frame_and_a_camera() {
        let row = parse_row(&stored_target());
        let join = config_join(&context(rig2_field(), json!(351.5), Value::Null));
        let asks = concat!(
            r#"<span class="thumb-sky" hx-get="/targets/m-31/thumbnail" hx-trigger="intersect once" "#,
            r#"hx-swap="outerHTML" hx-sync="closest #targets-page:queue all">"#
        );
        assert!(thumbnail(&row, &join, true).into_string().starts_with(asks));
        assert!(!thumbnail(&row, &join, false)
            .into_string()
            .contains("hx-get"));
        let unknown = config_join(&context(Value::Null, json!(351.5), Value::Null));
        assert!(!thumbnail(&row, &unknown, true)
            .into_string()
            .contains("hx-get"));
    }

    #[test]
    fn a_thumbnails_part_of_the_survey_image_is_clamped_to_the_image() {
        let part = cropped_png(&survey_frame(), (100.4, -20.0, 360.0, 240.0)).unwrap();
        assert_eq!(
            (part.x, part.y, part.width, part.height),
            (100, 0, 300, 220)
        );
        assert!(part.png.starts_with(b"\x89PNG"));
        assert!(cropped_png(&survey_frame(), (500.0, 0.0, 30.0, 20.0)).is_none());
    }

    #[test]
    fn a_colour_thumbnail_is_cropped_from_each_plane_and_drawn_in_colour() {
        // 4 × 2 px; the view shows the middle two columns of the lower row.
        let frame = SurveyFrame {
            width_px: 4,
            height_px: 2,
            planes: Planes::Rgb,
            pixels: (0..24).map(|v| v * 10).collect(),
            ..survey_frame()
        };
        let part = cropped_png(&frame, (1.0, 1.0, 2.0, 1.0)).unwrap();
        let expected = rusty_photon_preview::render_rgb_png(
            &[50, 60, 130, 140, 210, 220],
            2,
            1,
            LIST_THUMBNAIL_PX,
        )
        .unwrap();
        assert_eq!((part.x, part.y, part.width, part.height), (1, 1, 2, 1));
        assert_eq!(part.png, expected);
    }

    #[tokio::test]
    async fn the_frame_is_drawn_on_the_survey_image_at_the_trains_angle() {
        let html = sky(
            targets(context(rig2_field(), json!(351.5), Value::Null)),
            Some(survey(Ok(survey_frame()))),
        )
        .await;
        assert!(html.contains(r#"viewBox="0 0 400 300""#), "{html}");
        assert!(
            html.contains(r#"<image class="survey-image" href="data:image/png;base64,iVBOR"#),
            "{html}"
        );
        assert!(html.contains(r#"width="400" height="300""#), "{html}");
        // The target's own 30° does not turn a camera no rotator turns.
        assert!(html.contains(r#"data-angle="351.5""#), "{html}");
        assert!(html.contains(r#"<polygon class="frame" "#), "{html}");
        let expected: Vec<(f64, f64)> = frame_corners(
            SkyPoint::from_hours(0.7, 41.25),
            Field {
                width_deg: 3.8924,
                height_deg: 2.5949,
            },
            351.5,
        )
        .into_iter()
        .map(|corner| {
            let pixel = survey_frame()
                .projection(SkyPoint::from_hours(0.7, 41.25))
                .pixel(corner)
                .unwrap();
            (pixel.x, pixel.y)
        })
        .collect();
        for ((x, y), (ex, ey)) in polygon_points(&html).into_iter().zip(expected) {
            assert!((x - ex).abs() < 0.01 && (y - ey).abs() < 0.01, "{html}");
        }
        assert!(
            html.contains("Survey image, 5.33° × 4.00° · main 3.89° × 2.59° at 351.5°, no rotator"),
            "{html}"
        );
        assert!(html.contains(r#"<g class="compass">"#), "{html}");
        // A degree at 48″ a pixel.
        assert!(html.contains(r#"data-length-px="75.00""#), "{html}");
        assert!(!html.contains("Retry"), "{html}");
    }

    #[tokio::test]
    async fn a_colour_frame_is_drawn_in_colour_and_its_survey_credited() {
        let frame = SurveyFrame {
            planes: Planes::Rgb,
            pixels: [200, 100, 50]
                .into_iter()
                .flat_map(|v| vec![v; 120_000])
                .collect(),
            survey: Some(Survey {
                name: "CDS/P/DSS2/color".to_string(),
                backend: "hips2fits".to_string(),
                credit: "CDS hips2fits".to_string(),
            }),
            ..survey_frame()
        };
        let png = rusty_photon_preview::render_rgb_png(&frame.pixels, 400, 300, 800).unwrap();
        let html = sky(
            targets(context(rig2_field(), json!(351.5), Value::Null)),
            Some(survey(Ok(frame))),
        )
        .await;
        let href = format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(png)
        );
        assert!(html.contains(&href), "the image is not the colour PNG");
        assert!(
            html.contains(
                "Survey image, CDS/P/DSS2/color from CDS hips2fits, 5.33° × 4.00° · main"
            ),
            "{html}"
        );
    }

    #[tokio::test]
    async fn a_train_with_a_rotator_draws_the_targets_angle() {
        let html = sky(
            targets(context(rig2_field(), json!(351.5), json!("falcon"))),
            Some(survey(Ok(survey_frame()))),
        )
        .await;
        assert!(html.contains(r#"data-angle="30.0""#), "{html}");
        assert!(html.contains("main 3.89° × 2.59° at 30.0°<"), "{html}");
    }

    #[tokio::test]
    async fn a_camera_whose_angle_is_not_configured_draws_a_dashed_north_up_frame() {
        let html = sky(
            targets(context(rig2_field(), Value::Null, Value::Null)),
            Some(survey(Ok(survey_frame()))),
        )
        .await;
        assert!(html.contains(r#"<polygon class="frame dashed" "#), "{html}");
        assert!(html.contains(r#"data-angle="0.0""#), "{html}");
        assert!(
            html.contains(
                "the angle <code>main</code>'s camera sits at is not configured \
                 (<code>default_position_angle_degrees</code>)"
            ),
            "{html}"
        );
    }

    #[tokio::test]
    async fn a_train_without_a_focal_length_draws_no_frame_and_says_so() {
        let mut targets = targets(context(Value::Null, json!(351.5), Value::Null));
        targets
            .expect_train_info()
            .withf(|train| train == "main")
            .returning(|_| Ok(json!({ "train_id": "main", "focal_length_mm": null })));
        let html = sky(targets, Some(survey(Ok(survey_frame())))).await;
        assert!(!html.contains("<polygon"), "{html}");
        assert!(
            html.contains("<code>main</code> has no <code>focal_length_mm</code>"),
            "{html}"
        );
        assert!(html.contains("<image"), "{html}");
    }

    #[tokio::test]
    async fn a_train_whose_camera_has_not_connected_draws_no_frame_and_says_so() {
        let mut targets = targets(context(Value::Null, json!(351.5), Value::Null));
        targets
            .expect_train_info()
            .returning(|_| Ok(json!({ "train_id": "main", "focal_length_mm": 530.0 })));
        let html = sky(targets, Some(survey(Ok(survey_frame())))).await;
        assert!(!html.contains("<polygon"), "{html}");
        assert!(
            html.contains("the field of <code>main</code> is not known until its camera connects"),
            "{html}"
        );
    }

    #[tokio::test]
    async fn a_rig_with_no_imaging_train_draws_the_image_alone() {
        let html = sky(
            targets(json!({ "filters": [], "trains": [] })),
            Some(survey(Ok(survey_frame()))),
        )
        .await;
        assert!(!html.contains("<polygon"), "{html}");
        assert!(html.contains("<image"), "{html}");
        assert!(html.contains(">Survey image, 5.33° × 4.00°<"), "{html}");
    }

    #[tokio::test]
    async fn no_survey_camera_draws_the_frame_on_a_plain_field_without_retry() {
        let html = sky(
            targets(context(rig2_field(), json!(351.5), Value::Null)),
            None,
        )
        .await;
        assert!(html.contains(r#"<rect class="plain-field""#), "{html}");
        assert!(html.contains(r#"viewBox="0 0 1200 800""#), "{html}");
        assert!(html.contains(r#"<polygon class="frame" "#), "{html}");
        assert!(html.contains("No survey camera is configured"), "{html}");
        assert!(!html.contains("Retry"), "{html}");
        // Three frame diagonals wide: 14.03° of 1200 px.
        assert!(html.contains("Plain field, 14.03° × 9.36°"), "{html}");
    }

    #[tokio::test]
    async fn a_failed_survey_frame_draws_the_plain_field_with_the_reason_and_retry() {
        for (error, caption) in [
            (
                SurveyError::Unreachable("connection refused".to_string()),
                "the survey camera is unreachable: connection refused",
            ),
            (
                SurveyError::Pointing("409 Conflict".to_string()),
                "the survey camera refused the pointing: 409 Conflict",
            ),
            (
                SurveyError::Failed("survey returned status 503".to_string()),
                "the survey camera's exposure failed: survey returned status 503",
            ),
            (
                SurveyError::Timeout(std::time::Duration::from_secs(30)),
                "the survey camera gave no frame within 30s",
            ),
        ] {
            let html = sky(
                targets(context(rig2_field(), json!(351.5), Value::Null)),
                Some(survey(Err(error))),
            )
            .await;
            assert!(html.contains(r#"<rect class="plain-field""#), "{html}");
            assert!(html.contains(r#"<polygon class="frame" "#), "{html}");
            assert!(html.contains(caption), "{caption}: {html}");
            assert!(
                html.contains(
                    r##"<button class="link sky-retry" type="button" hx-get="/targets/m-31/sky" hx-target="#sky" hx-swap="outerHTML">Retry</button>"##
                ),
                "{html}"
            );
        }
    }

    #[tokio::test]
    async fn a_camera_the_server_does_not_list_offers_no_retry() {
        let html = sky(
            targets(context(rig2_field(), json!(351.5), Value::Null)),
            Some(survey(Err(SurveyError::NotListed(2)))),
        )
        .await;
        assert!(
            html.contains("lists no camera at device number 2"),
            "{html}"
        );
        assert!(!html.contains("Retry"), "{html}");
    }

    #[tokio::test]
    async fn an_unreadable_target_says_so_with_retry() {
        let mut targets = MockTargetsClient::new();
        targets
            .expect_get_target()
            .returning(|_| Err(TargetsError::Unavailable("connection reset".to_string())));
        let html = sky(targets, None).await;
        assert!(html.contains("The sky cannot be drawn"), "{html}");
        assert!(html.contains("connection reset"), "{html}");
        assert!(html.contains(">Retry<"), "{html}");
    }

    /// M 31 as a 2 × 1 mosaic of `train` at 15 %.
    fn mosaic_target(train: &str) -> Value {
        let mut target = stored_target();
        target["mosaic"] = json!({ "train_id": train, "columns": 2, "rows": 1,
                                   "overlap_percent": 15 });
        target
    }

    fn mosaic_targets(train: &str, context: Value) -> MockTargetsClient {
        let target = mosaic_target(train);
        let mut targets = MockTargetsClient::new();
        targets
            .expect_get_target()
            .returning(move |_| Ok(target.clone()));
        targets
            .expect_target_context()
            .returning(move || Ok(context.clone()));
        targets
    }

    #[tokio::test]
    async fn a_mosaic_draws_its_panels_numbered_where_rp_places_them() {
        let html = sky(
            mosaic_targets("main", context(rig2_field(), json!(351.5), Value::Null)),
            Some(survey(Ok(survey_frame()))),
        )
        .await;
        let layout = mosaic_panels(
            &rp_targets::Mosaic {
                train_id: "main".to_string(),
                columns: 2,
                rows: 1,
                overlap_percent: 15,
                numbers: None,
                anchor: None,
            },
            0.7,
            41.25,
            Field {
                width_deg: 3.8924,
                height_deg: 2.5949,
            },
            351.5,
        )
        .unwrap();
        let projection = survey_frame().projection(SkyPoint::from_hours(0.7, 41.25));
        for panel in &layout.panels {
            let corners: Vec<Pixel> = panel
                .corners
                .iter()
                .map(|corner| projection.pixel(SkyPoint::from(*corner)).unwrap())
                .collect();
            assert!(
                html.contains(&format!(
                    r#"<polygon class="frame panel" points="{}" data-panel="{}" data-ra-hours="{:.7}" data-dec-degrees="{:.7}" data-train="main" data-angle="351.5""#,
                    points_text(&corners),
                    panel.number,
                    panel.centre.ra_hours(),
                    panel.centre.dec_degrees(),
                )),
                "panel {}: {html}",
                panel.number
            );
            assert!(
                html.contains(&format!(
                    r#"text-anchor="middle" dominant-baseline="central">{}</text>"#,
                    panel.number
                )),
                "{html}"
            );
        }
        assert_eq!(html.matches("<polygon").count(), 2, "{html}");
        assert!(
            html.contains(
                ">Survey image, 5.33° × 4.00° · main 3.89° × 2.59° at 351.5°, no rotator · 2 × 1 mosaic, 15 % overlap<"
            ),
            "{html}"
        );
    }

    #[tokio::test]
    async fn a_mosaic_is_drawn_with_its_own_trains_frame() {
        let context = json!({
            "filters": [],
            "trains": [
                { "train_id": "wide", "purpose": "imaging",
                  "default_position_angle_degrees": 0.0, "rotator_id": null,
                  "field_of_view_degrees": { "width": 8.0, "height": 6.0 } },
                { "train_id": "main", "purpose": "imaging",
                  "default_position_angle_degrees": 351.5, "rotator_id": null,
                  "field_of_view_degrees": rig2_field() }
            ]
        });
        let html = sky(
            mosaic_targets("main", context),
            Some(survey(Ok(survey_frame()))),
        )
        .await;
        assert_eq!(html.matches(r#"data-train="main""#).count(), 2, "{html}");
        assert!(!html.contains(r#"data-train="wide""#), "{html}");
    }

    #[tokio::test]
    async fn a_mosaic_whose_train_the_rig_does_not_image_with_draws_no_panels_and_says_so() {
        let html = sky(
            mosaic_targets("gone", context(rig2_field(), json!(351.5), Value::Null)),
            Some(survey(Ok(survey_frame()))),
        )
        .await;
        assert!(!html.contains("<polygon"), "{html}");
        assert!(
            html.contains(
                "the mosaic's train <code>gone</code> is not an imaging train of the rig"
            ),
            "{html}"
        );
        assert!(
            html.contains(">Survey image, 5.33° × 4.00° · 2 × 1 mosaic, 15 % overlap<"),
            "{html}"
        );
    }

    #[test]
    fn a_layout_reaches_beyond_the_image_when_a_corner_lies_off_it() {
        let projection = survey_frame().projection(SkyPoint::from_hours(0.7, 41.25));
        let panels = |columns| {
            mosaic_panels(
                &rp_targets::Mosaic {
                    train_id: "main".to_string(),
                    columns,
                    rows: 1,
                    overlap_percent: 15,
                    numbers: None,
                    anchor: None,
                },
                0.7,
                41.25,
                Field {
                    width_deg: 1.0,
                    height_deg: 0.8,
                },
                0.0,
            )
            .unwrap()
        };
        // The 5.33° × 4.00° image holds five 1° frames sharing 15 %, 4.4°
        // wide, and not seven, 6.1° wide.
        let image = projection.whole_view();
        assert!(!panels_beyond(&projection, &panels(5), image));
        assert!(panels_beyond(&projection, &panels(7), image));
        // The widest view round it holds the seven.
        assert!(!panels_beyond(
            &projection,
            &panels(7),
            projection.widest_view()
        ));
    }

    #[test]
    fn the_placeholder_loads_the_sky_on_load() {
        let html = placeholder("m-31").into_string();
        assert_eq!(
            html,
            r##"<div class="sky awaiting" id="sky" hx-get="/targets/m-31/sky" hx-trigger="load" hx-swap="outerHTML"><div class="sky-loading"><p class="load-waiting"><span class="spinner" aria-hidden="true"></span>Drawing the sky… A target's first survey frame takes up to two minutes.</p><p class="load-failed">The connection ended before the sky arrived. <button class="link sky-retry" type="button" hx-get="/targets/m-31/sky" hx-target="#sky" hx-swap="outerHTML">Retry</button></p></div><div class="sky-words"></div></div>"##
        );
    }

    #[test]
    fn a_scale_bar_on_an_image_narrower_than_two_degrees_is_shorter() {
        let narrow = ImageProjection {
            centre: SkyPoint {
                ra_deg: 0.0,
                dec_deg: 0.0,
            },
            width_px: 1200,
            height_px: 800,
            arcsec_per_px_x: 3.0,
            arcsec_per_px_y: 3.0,
        };
        let html = scale_bar(narrow.degree_px(), 1200.0, 800.0).into_string();
        // A degree is 1200 px here; 30′, 600 px, fills the half the bar
        // may take.
        assert!(html.contains(r#"data-length-px="600.00""#), "{html}");
        assert!(html.contains(">30′<"), "{html}");
    }
}
