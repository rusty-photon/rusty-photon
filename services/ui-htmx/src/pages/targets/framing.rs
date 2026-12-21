//! The framing view, `GET /targets/{slug}/frame` (`docs/services/ui-htmx.md`
//! § The framing view): a page of its own on which the operator drags the
//! target's frame over the survey image and applies the new centre.
//!
//! The view draws from the sky's facts ([`sky::sky_facts`]): the target,
//! the first imaging train's frame at the angle the train frames it at, and
//! the survey image pointed at the saved centre, or the plain field. Its
//! form carries what the drawing is in — the saved centre, the image's
//! projection round it and the frame — beside the move, so the readout and
//! Apply place a drag on the sky without another survey frame:
//!
//! - `GET /targets/{slug}/frame/readout` folds the drag (`dx`, `dy`, in the
//!   image's pixels) into the move (`east`, `north`, arcminutes on the
//!   saved centre's tangent plane) through the image's projection, and
//!   answers the frame at the new centre, the move, and the share of the
//!   saved field the target's frames keep;
//! - `POST /targets/{slug}/frame` (**Apply**) sends `update_target` the
//!   centre the move reaches, any drag not yet folded in included.
//!
//! `framing.js` moves the drawing under the pointer and writes `dx` and
//! `dy`; every sky computation is here and in [`crate::sky`].

use axum::extract::{Form, Path, Query, State};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use maud::{html, Html, DOCTYPE};
use serde_json::{Map, Value};
use tracing::debug;

use super::sky::{self, Background, FrameAngle, SkyFacts, TrainFrame};
use crate::sky::{
    deproject, project, shared_fraction, Field, ImageProjection, Pixel, SkyPoint, Tangent, ViewBox,
};
use crate::targets_client::TargetsError;
use crate::AppState;

/// The widest PNG the framing view renders the survey image at: the
/// image's own size for an instance up to this wide, since the view fills
/// the screen with it.
const FRAMING_PX: u32 = 2400;

/// What the framing view draws, as its form carries it: the saved centre,
/// the image's projection round it, and the frame the camera takes.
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
        }
    }

    const fn saved(&self) -> SkyPoint {
        self.projection.centre
    }

    fn view_box(&self) -> ViewBox {
        self.projection
            .single_view(self.frame.as_ref().map(|frame| frame.field))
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

    /// The centre **Apply** sends rp for `mv`, in rp's units: right
    /// ascension in hours, `[0, 24)`, and declination in degrees. With no
    /// move, the saved centre as rp gave it.
    fn stored_centre(&self, mv: &Move) -> Option<(f64, f64)> {
        if *mv == Move::default() {
            return Some((self.ra_hours, self.dec_degrees));
        }
        let centre = self.centre(mv)?;
        Some((hours(centre.ra_deg), centre.dec_deg))
    }
}

/// Right ascension in hours, `[0, 24)`, from degrees.
fn hours(ra_deg: f64) -> f64 {
    let hours = ra_deg.rem_euclid(360.0) / 15.0;
    // `rem_euclid` can round a tiny negative angle up to 360 itself.
    if hours < 24.0 {
        hours
    } else {
        0.0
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
    };
    Ok((view, mv))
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
    }
}

/// The move's fields of the form, which the readout answers afresh.
fn move_inputs(mv: &Move) -> Html {
    html! {
        input type="hidden" name="east" value=(mv.east);
        input type="hidden" name="north" value=(mv.north);
        input type="hidden" name="dx" value=(mv.dx);
        input type="hidden" name="dy" value=(mv.dy);
    }
}

// --- the drawing --------------------------------------------------------------

/// The frame the camera takes centred on `centre` — or, with no frame,
/// `centre` as a cross — in the image's pixels; `saved` draws the saved
/// one, which the moved one is drawn over.
fn outline(view: &View, centre: SkyPoint, saved: bool) -> Html {
    let Some(frame) = &view.frame else {
        return cross(view, centre, saved);
    };
    let Some(points) = sky::frame_points(&view.projection, centre, frame.field, frame.angle_deg())
    else {
        return html! {};
    };
    let class = if saved {
        "frame saved"
    } else if frame.angle.is_none() {
        "frame dashed"
    } else {
        "frame"
    };
    html! {
        polygon class=(class) points=(points)
            data-train=(frame.train) data-angle=(format!("{:.1}", frame.angle_deg()))
            vector-effect="non-scaling-stroke" {}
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

/// The image layer, which stays for the view's life: the image, the saved
/// frame, the compass and the scale bar, through the single view's
/// `viewBox`.
fn image_layer(view: &View, background: &Background) -> Html {
    let view_box = view.view_box();
    html! {
        svg.framing-sky xmlns="http://www.w3.org/2000/svg" viewBox=(view_box)
            aria-hidden="true" {
            (sky::background_markup(background, &view.projection))
            (outline(view, view.saved(), true))
            g transform=(format!("translate({} {})", sky::fmt(view_box.x), sky::fmt(view_box.y))) {
                (sky::compass(view_box.width, view_box.height))
                (sky::scale_bar(view.projection.degree_px(), view_box.width, view_box.height))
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

/// The live layer, which each readout answers afresh: the frame to move,
/// drawn at the centre the move reaches, the move's fields, and the
/// readout.
fn live_markup(view: &View, mv: &Move, centre: SkyPoint, frames: &Frames) -> Html {
    html! {
        div #framing-live.framing-live {
            svg #framing-drawing.framing-drawing xmlns="http://www.w3.org/2000/svg"
                viewBox=(view.view_box())
                data-arcsec-per-px=(format!("{:.3}", view.projection.arcsec_per_px_x)) {
                g #frame-movable.frame-movable { (outline(view, centre, false)) }
            }
            (move_inputs(mv))
            div.framing-readout {
                p.framing-centre { (centre_line(centre, mv)) }
                @if let Some(line) = frames_line(view, centre, frames) {
                    p.framing-frames { (line) }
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

/// How many frames the target has and how much of the new field keeps of
/// the saved one; nothing for a target without frames.
fn frames_line(view: &View, centre: SkyPoint, frames: &Frames) -> Option<String> {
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
    Some(match &view.frame {
        Some(frame) => {
            let share = shared_fraction(view.saved(), centre, frame.field, frame.angle_deg());
            format!(
                "{taken} · the new field keeps {:.0} % of the saved one",
                share * 100.0
            )
        }
        None => taken,
    })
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
                    @if *can_retry {
                        " " a.framing-retry href={ "/targets/" (slug) "/frame" } { "Retry" }
                    }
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

fn framing_page(slug: &str, facts: &SkyFacts) -> Html {
    let view = View::from_facts(facts);
    let name = &facts.row.display_name;
    shell(
        name,
        &html! {
            form #framing-form.framing hx-post={ "/targets/" (slug) "/frame" }
                hx-target="#framing-banner" hx-swap="innerHTML" {
                header.framing-bar {
                    span.framing-target { (name) }
                    span.framing-train { (bar_text(&facts.train)) }
                    div #framing-banner.framing-banner {}
                    a.framing-cancel href={ "/targets/" (slug) } { "Cancel" }
                    button.framing-apply type="submit" { "Apply" }
                }
                (notes(slug, facts))
                (view_inputs(&view))
                div #framing-stage.framing-stage tabindex="0"
                    aria-label="Drag the frame, or move it with the arrow keys: 1′ a press, 5′ with Shift"
                    hx-get={ "/targets/" (slug) "/frame/readout" } hx-trigger="readout"
                    hx-include="#framing-form" hx-target="#framing-live" hx-swap="outerHTML"
                    hx-sync="this:queue last" {
                    (image_layer(&view, &facts.background))
                    (live_markup(&view, &Move::default(), view.saved(), &Frames::Count(facts.frames)))
                }
            }
        },
    )
}

/// The page when rp's facts for the view cannot be read.
fn problem_page(slug: &str, detail: &str) -> Html {
    shell(
        slug,
        &html! {
            div.card.framing-problem {
                div class="banner error" {
                    span.dot {}
                    span { "The framing view cannot be drawn: " (detail) }
                }
                p {
                    a href={ "/targets/" (slug) "/frame" } { "Retry" }
                    " · "
                    a href={ "/targets/" (slug) } { "Back to the review page" }
                }
            }
        },
    )
}

// --- handlers -------------------------------------------------------------------

/// `GET /targets/{slug}/frame` — the framing view.
pub async fn framing_view(State(state): State<AppState>, Path(slug): Path<String>) -> Response {
    match sky::sky_facts(&state, &slug, FRAMING_PX).await {
        Ok(facts) => {
            debug!(slug, train = ?facts.train, "drew the framing view");
            framing_page(&slug, &facts).into_response()
        }
        Err(err) => {
            debug!(slug, error = %err, "the framing view cannot be drawn");
            problem_page(&slug, &err.to_string()).into_response()
        }
    }
}

/// `GET /targets/{slug}/frame/readout` — the move with its drag folded
/// in, the frame at the centre it reaches, and the readout. A form the
/// readout cannot read is answered `400`, which htmx swaps nowhere, so the
/// frame stays where it was dragged.
pub async fn framing_readout(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    Query(pairs): Query<Vec<(String, String)>>,
) -> Response {
    let (view, mv) = match parse_form(&pairs) {
        Ok(parsed) => parsed,
        Err(message) => {
            debug!(slug, message, "a framing readout the BFF cannot read");
            return (StatusCode::BAD_REQUEST, message).into_response();
        }
    };
    let Some((folded, centre)) = view.fold(&mv) else {
        return (
            StatusCode::BAD_REQUEST,
            "the move leaves the image's tangent plane",
        )
            .into_response();
    };
    let frames = match state.rp().targets.get_target(&slug).await {
        Ok(target) => Frames::Count(sky::frames_taken(&target)),
        Err(err) => Frames::Unread(err.to_string()),
    };
    debug!(
        slug,
        east = folded.east,
        north = folded.north,
        "answered a framing readout"
    );
    live_markup(&view, &folded, centre, &frames).into_response()
}

/// The banner Apply answers a refusal with, the frame left where the
/// operator left it.
fn refusal(message: &str) -> Response {
    html! { div class="banner error" { span.dot {} span { (message) } } }.into_response()
}

/// `POST /targets/{slug}/frame` — **Apply**: `update_target` with the
/// centre the move reaches, then back to the review page, which says
/// "Framing saved".
pub async fn apply_framing(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let (view, mv) = match parse_form(&pairs) {
        Ok(parsed) => parsed,
        Err(message) => return refusal(&format!("The framing cannot be read: {message}")),
    };
    let Some((ra_hours, dec_degrees)) = view.stored_centre(&mv) else {
        return refusal("The move leaves the image's tangent plane.");
    };
    let mut fields = Map::new();
    fields.insert("ra_hours".to_string(), Value::from(ra_hours));
    fields.insert("dec_degrees".to_string(), Value::from(dec_degrees));
    match state.rp().targets.update_target(&slug, fields).await {
        Ok(()) => {
            debug!(slug, ra_hours, dec_degrees, "framing applied");
            // The review page, which says so; for a slug no header can
            // carry, which rp's slug rule never makes, the banner says so
            // in place.
            HeaderValue::from_str(&format!("/targets/{slug}?framing=saved")).map_or_else(
                |_| {
                    html! { div class="banner ok" { span.dot {} span { "Framing saved." } } }
                        .into_response()
                },
                |review| {
                    let mut response = StatusCode::OK.into_response();
                    response.headers_mut().insert("HX-Redirect", review);
                    response
                },
            )
        }
        Err(TargetsError::Tool(message)) => {
            debug!(slug, message, "rp refused the framing");
            refusal(&format!("rp refused the framing: {message}"))
        }
        Err(err) => refusal(&err.to_string()),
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
        let saved = view.saved();
        assert_eq!(frames_line(&view, saved, &Frames::Count(0)), None);
        assert_eq!(
            frames_line(&view, saved, &Frames::Count(1)).unwrap(),
            "1 frame taken · the new field keeps 100 % of the saved one"
        );
        let (_, moved) = view
            .fold(&Move {
                dx: -75.0,
                ..Move::default()
            })
            .unwrap();
        assert_eq!(
            frames_line(&view, moved, &Frames::Count(62)).unwrap(),
            "62 frames taken · the new field keeps 70 % of the saved one"
        );
        let no_frame = View {
            frame: None,
            ..view
        };
        assert_eq!(
            frames_line(&no_frame, moved, &Frames::Count(62)).unwrap(),
            "62 frames taken"
        );
        assert_eq!(
            frames_line(&view, moved, &Frames::Unread("refused".to_string())).unwrap(),
            "The target's frames cannot be read: refused"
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

    async fn page(targets: MockTargetsClient, survey: Option<Arc<MockSurveyCamera>>) -> String {
        body_of(framing_view(State(state(targets, survey)), Path("m-31".to_string())).await).await
    }

    #[tokio::test]
    async fn the_framing_view_is_a_page_of_its_own_with_the_frame_on_the_survey_image() {
        let html = page(
            reads(context(rig2_field(), json!(351.5))),
            Some(survey(Ok(survey_frame()))),
        )
        .await;
        assert!(!html.contains("nav-tabs"), "{html}");
        assert!(
            html.contains(r#"<script src="/assets/framing.js" defer></script>"#),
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
        assert!(
            html.contains(
                r##"<form class="framing" id="framing-form" hx-post="/targets/m-31/frame" hx-target="#framing-banner" hx-swap="innerHTML">"##
            ),
            "{html}"
        );
        assert!(
            html.contains(
                r##"hx-get="/targets/m-31/frame/readout" hx-trigger="readout" hx-include="#framing-form" hx-target="#framing-live" hx-swap="outerHTML" hx-sync="this:queue last""##
            ),
            "{html}"
        );
        // Three diagonals of the 3.8924° × 2.5949° frame on the 16° × 10.7°
        // image.
        let view_box = r#"viewBox="73.72 49.15 1052.56 701.71""#;
        assert_eq!(html.matches(view_box).count(), 2, "{html}");
        assert!(
            html.contains(r#"<image class="survey-image" href="data:image/png;base64,iVBOR"#),
            "{html}"
        );
        assert!(html.contains(r#"<polygon class="frame saved" "#), "{html}");
        assert!(html.contains(r#"<polygon class="frame" "#), "{html}");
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
        let html = page(reads(context(rig2_field(), json!(351.5))), None).await;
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
        let html = page(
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
        assert!(
            html.contains(r#"<a class="framing-retry" href="/targets/m-31/frame">Retry</a>"#),
            "{html}"
        );
    }

    #[tokio::test]
    async fn a_train_whose_field_is_unknown_frames_the_centre_as_a_cross() {
        let mut targets = reads(context(Value::Null, json!(351.5)));
        targets
            .expect_train_info()
            .returning(|_| Ok(json!({ "train_id": "main", "focal_length_mm": 530.0 })));
        let html = page(targets, Some(survey(Ok(survey_frame())))).await;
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
        let html = page(
            reads(context(rig2_field(), Value::Null)),
            Some(survey(Ok(survey_frame()))),
        )
        .await;
        assert!(html.contains(r#"<polygon class="frame dashed" "#), "{html}");
        assert!(html.contains(r#"data-angle="0.0""#), "{html}");
        assert!(!html.contains(r#"name="angle""#), "{html}");
        assert!(html.contains("angle not configured"), "{html}");
    }

    #[tokio::test]
    async fn an_unreadable_target_says_so_with_retry_and_no_apply() {
        let mut targets = MockTargetsClient::new();
        targets.expect_get_target().returning(|_| {
            Err(TargetsError::Tool(
                "no target with slug \"m-31\"".to_string(),
            ))
        });
        let html = page(targets, None).await;
        assert!(
            html.contains("The framing view cannot be drawn: no target with slug"),
            "{html}"
        );
        assert!(
            html.contains(r#"<a href="/targets/m-31/frame">Retry</a>"#),
            "{html}"
        );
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
        // The page as rendered, no drag: the form Apply posts.
        let page = page(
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
}
