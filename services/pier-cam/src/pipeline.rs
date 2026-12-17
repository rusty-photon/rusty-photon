//! The frame pipeline (docs/services/pier-cam.md § Frames): a raw frame to
//! an 8-bit sRGB JPEG of the camera's full frame, and its preview.
//!
//! A colour frame is debayered bilinearly, balanced gray-world, red and
//! blue against green, each above its channel's black point, and stretched:
//! black at the frame's 0.5th luminance percentile, and the median above it
//! at 17.8% of display brightness in linear light, then a contrast curve
//! through the median and the sRGB curve. A monochrome frame is stretched
//! alone. Every step is a pure function of the
//! frame, and the white balance of the averages before it too, so a change
//! of exposure or gain, which scales the signal above the camera's fixed
//! offset by one factor, renders the same frame.

use ascom_alpaca::api::camera::ImageArray;
use jpeg_encoder::{ColorType, Encoder};
use num_traits::ToPrimitive;
use serde::{Deserialize, Serialize};

use crate::camera::Rendering;

/// The percentile of the black points: the stretch's, of the frame's
/// luminance, and each channel's, above which the white balance is taken.
pub const BLACK_PERCENTILE: f64 = 0.005;

/// Where the stretch puts the median above the black point.
///
/// It is 17.8% of display brightness, in linear light, before the sRGB curve,
/// which encodes it as 117 of 255. The camera is there to watch the mount and
/// the pier, so the frame is stretched bright enough to show them in detail
/// against the sky, rather than to keep the sky dark.
pub const MEDIAN_BRIGHTNESS: f32 = 0.178;

/// The contrast curve's slope at the median.
///
/// The slope is in brightness as the sRGB curve encodes it: the darks below
/// the median go darker and the lights above it lighter, so the mount and the
/// pier stand out against the sky, and the median stays where the stretch put
/// it. A steeper slope shows the sky's noise as grain.
pub const CONTRAST: f32 = 1.5;

/// The preview's width in pixels.
pub const PREVIEW_WIDTH: usize = 640;

/// The weights of red, green and blue in a pixel's luminance (Rec. 709).
const LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];

/// One plane of a frame: `width` × `height` values, row by row.
#[derive(Debug, Clone, PartialEq)]
pub struct Plane {
    pub width: usize,
    pub height: usize,
    pub values: Vec<f32>,
}

impl Plane {
    /// The value at column `x` of row `y`; `None` outside the plane.
    #[must_use]
    pub fn at(&self, x: usize, y: usize) -> Option<f32> {
        if x >= self.width {
            return None;
        }
        let index = y.checked_mul(self.width)?.checked_add(x)?;
        self.values.get(index).copied()
    }
}

/// Row `y` of `values`, a plane `width` wide; `None` outside it.
fn row(values: &[f32], width: usize, y: usize) -> Option<&[f32]> {
    let start = y.checked_mul(width)?;
    values.get(start..start.checked_add(width)?)
}

/// The raw frame's first plane, row by row, with an odd last column or row
/// dropped, since the video's 4:2:0 chroma needs even dimensions.
#[must_use]
pub fn raw_plane(image: &ImageArray) -> Plane {
    let (columns, rows, _) = image.dim();
    let width = even(columns);
    let height = even(rows);
    let mut values = Vec::with_capacity(width.saturating_mul(height));
    for y in 0..height {
        for x in 0..width {
            let value = image.get((x, y, 0)).copied().unwrap_or(0);
            values.push(value.to_f32().unwrap_or(0.0));
        }
    }
    Plane {
        width,
        height,
        values,
    }
}

/// `n` less one when it is odd.
const fn even(n: usize) -> usize {
    n & !1
}

/// The colour a site of a mosaic samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Colour {
    Red,
    Green,
    Blue,
}

/// The colour the site at column `x` of row `y` samples, in an RGGB mosaic
/// whose red pixel is at the Bayer offsets `(offset_x, offset_y)`, each 0
/// or 1: a red row of red and green, then a row of green and blue.
#[must_use]
pub fn site(x: usize, y: usize, (offset_x, offset_y): (u8, u8)) -> Colour {
    // The offsets are 0 or 1; only their parity counts.
    let column = (x ^ usize::from(offset_x)) & 1;
    let row = (y ^ usize::from(offset_y)) & 1;
    match (column, row) {
        (0, 0) => Colour::Red,
        (1, 1) => Colour::Blue,
        _ => Colour::Green,
    }
}

/// A running sum of one colour's values.
#[derive(Debug, Clone, Copy, Default)]
struct Tally {
    sum: f32,
    count: f32,
}

impl Tally {
    fn add(&mut self, value: f32) {
        self.sum += value;
        self.count += 1.0;
    }

    fn mean(self) -> f32 {
        if self.count > 0.0 {
            self.sum / self.count
        } else {
            0.0
        }
    }
}

/// The values of each colour in a window of the mosaic.
#[derive(Debug, Clone, Copy, Default)]
struct Window {
    red: Tally,
    green: Tally,
    blue: Tally,
}

impl Window {
    const fn tally(&mut self, colour: Colour) -> &mut Tally {
        match colour {
            Colour::Red => &mut self.red,
            Colour::Green => &mut self.green,
            Colour::Blue => &mut self.blue,
        }
    }
}

/// The red, green and blue planes of an RGGB mosaic, debayered bilinearly.
///
/// The mosaic's red pixel is at `offset`. Each colour at each pixel is the
/// pixel's own value when it samples that colour, and otherwise the mean of
/// the pixels of that colour in the 3 × 3 window around it. Inside the frame
/// that is the mean of the two or four nearest pixels of the colour; at its
/// edges, of those the frame holds.
#[must_use]
pub fn debayer(raw: &Plane, offset: (u8, u8)) -> [Plane; 3] {
    let count = raw.values.len();
    let mut red = Vec::with_capacity(count);
    let mut green = Vec::with_capacity(count);
    let mut blue = Vec::with_capacity(count);
    for y in 0..raw.height {
        for x in 0..raw.width {
            let mut window = Window::default();
            for near_y in y.saturating_sub(1)..=y.saturating_add(1) {
                for near_x in x.saturating_sub(1)..=x.saturating_add(1) {
                    if let Some(value) = raw.at(near_x, near_y) {
                        window.tally(site(near_x, near_y, offset)).add(value);
                    }
                }
            }
            let own = raw.at(x, y).unwrap_or(0.0);
            let value = |colour: Colour, tally: Tally| {
                if site(x, y, offset) == colour {
                    own
                } else {
                    tally.mean()
                }
            };
            red.push(value(Colour::Red, window.red));
            green.push(value(Colour::Green, window.green));
            blue.push(value(Colour::Blue, window.blue));
        }
    }
    let plane = |values| Plane {
        width: raw.width,
        height: raw.height,
        values,
    };
    [plane(red), plane(green), plane(blue)]
}

/// The value `fraction` of the way through `values` in order, by nearest
/// rank; `None` for no values.
#[must_use]
pub fn percentile(values: &[f32], fraction: f64) -> Option<f32> {
    let last = values.len().checked_sub(1)?;
    let rank = (fraction.clamp(0.0, 1.0) * last.to_f64()?)
        .round()
        .to_usize()?
        .min(last);
    let mut ordered = values.to_vec();
    let (_, value, _) = ordered.select_nth_unstable_by(rank, f32::total_cmp);
    Some(*value)
}

/// The mean of `values`; `None` for no values.
fn mean(values: &[f32]) -> Option<f64> {
    let count = values.len().to_f64().filter(|count| *count > 0.0)?;
    Some(values.iter().map(|value| f64::from(*value)).sum::<f64>() / count)
}

/// A channel's black point, and the mean of its signal above it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Level {
    pub black: f32,
    pub signal: f64,
}

/// `values`' black point, at [`BLACK_PERCENTILE`], and their mean above it.
#[must_use]
pub fn level(values: &[f32]) -> Option<Level> {
    let black = percentile(values, BLACK_PERCENTILE)?;
    Some(Level {
        black,
        signal: mean(values)? - f64::from(black),
    })
}

/// The white balance's gains of red and blue against green.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Gains {
    pub red: f64,
    pub blue: f64,
}

/// The gray-world gains of a frame whose channels have these levels.
///
/// Each is green's signal above its black point over red's, and over
/// blue's. `None` when a channel has no signal above its black point, as in
/// a frame of one value.
#[must_use]
pub fn gray_world(red: Level, green: Level, blue: Level) -> Option<Gains> {
    let gain = |signal: f64| {
        let gain = green.signal / signal;
        (signal > 0.0 && gain.is_finite() && gain > 0.0).then_some(gain)
    };
    Some(Gains {
        red: gain(red.signal)?,
        blue: gain(blue.signal)?,
    })
}

/// The white balance's moving averages after a frame whose gains are
/// `measured`.
///
/// They are `weight` of the frame's gains and the rest of the averages
/// before it. The first frame's gains start the averages, and a frame whose
/// gains are not measured leaves them as they were.
#[must_use]
pub fn smooth(previous: Option<Gains>, measured: Option<Gains>, weight: f64) -> Option<Gains> {
    match (previous, measured) {
        (Some(previous), Some(measured)) => {
            let average = |old: f64, new: f64| weight.mul_add(new - old, old);
            Some(Gains {
                red: average(previous.red, measured.red),
                blue: average(previous.blue, measured.blue),
            })
        }
        (previous, None) => previous,
        (None, measured) => measured,
    }
}

/// The stretch: the black point, and the scale above it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stretch {
    pub black: f32,
    pub scale: f32,
}

impl Stretch {
    /// The stretch of a frame whose luminance is `luminance`: black at its
    /// [`BLACK_PERCENTILE`], and the median above it at
    /// [`MEDIAN_BRIGHTNESS`]. A frame whose median is at its black point is
    /// scaled so its brightest pixel is white, and a frame of one value is
    /// black.
    #[must_use]
    pub fn of(luminance: &[f32]) -> Self {
        let black = percentile(luminance, BLACK_PERCENTILE).unwrap_or(0.0);
        let median = percentile(luminance, 0.5).unwrap_or(black);
        let brightest = luminance.iter().copied().fold(black, f32::max);
        let scale = if median > black {
            MEDIAN_BRIGHTNESS / (median - black)
        } else if brightest > black {
            1.0 / (brightest - black)
        } else {
            0.0
        };
        Self { black, scale }
    }

    /// `value` stretched to display brightness in linear light, 0 to 1.
    #[must_use]
    pub fn apply(self, value: f32) -> f32 {
        ((value - self.black) * self.scale).clamp(0.0, 1.0)
    }

    /// `value` as the frame shows it: stretched, then through the
    /// [`contrast`] curve, in linear light, 0 to 1.
    #[must_use]
    pub fn shown(self, value: f32) -> f32 {
        contrast(self.apply(value))
    }
}

/// `linear`, a display brightness in linear light, through the contrast
/// curve.
///
/// The curve is an S-curve in the brightness the sRGB curve encodes, through
/// black, white and the median's brightness, with the slope [`CONTRAST`] at
/// the median. It is a fixed curve of the stretched value, so a frame the
/// stretch renders the same, it renders the same.
#[must_use]
pub fn contrast(linear: f32) -> f32 {
    let pivot = encode(MEDIAN_BRIGHTNESS);
    let value = encode(linear);
    let curved = if value < pivot {
        pivot * (value / pivot).powf(CONTRAST)
    } else {
        (1.0 - pivot).mul_add(-((1.0 - value) / (1.0 - pivot)).powf(CONTRAST), 1.0)
    };
    decode(curved)
}

/// `linear`, a display brightness from 0 to 1, through the sRGB curve.
fn encode(linear: f32) -> f32 {
    let value = linear.clamp(0.0, 1.0);
    if value <= 0.003_130_8 {
        value * 12.92
    } else {
        1.055_f32.mul_add(value.powf(1.0 / 2.4), -0.055)
    }
}

/// `encoded`, a brightness the sRGB curve encodes from 0 to 1, back to
/// linear light.
fn decode(encoded: f32) -> f32 {
    let value = encoded.clamp(0.0, 1.0);
    if value <= 0.040_45 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

/// A frame's pixels for display, each in linear light from 0 to 1.
#[derive(Debug, Clone, PartialEq)]
pub enum Pixels {
    Grey(Vec<f32>),
    Rgb {
        red: Vec<f32>,
        green: Vec<f32>,
        blue: Vec<f32>,
    },
}

/// A frame for display.
#[derive(Debug, Clone, PartialEq)]
pub struct Display {
    pub width: usize,
    pub height: usize,
    pub pixels: Pixels,
}

/// `raw` for display, rendered as `rendering` says.
///
/// A colour frame is debayered, balanced and stretched, the balance the
/// white balance's moving averages after it, from `previous` with its own
/// gains weighted by `smoothing`, which it returns. A monochrome frame is
/// stretched, and has none.
#[must_use]
pub fn display(
    raw: &Plane,
    rendering: Rendering,
    previous: Option<Gains>,
    smoothing: f64,
) -> (Display, Option<Gains>) {
    let (width, height) = (raw.width, raw.height);
    match rendering {
        Rendering::Monochrome => {
            let stretch = Stretch::of(&raw.values);
            let grey = raw
                .values
                .iter()
                .map(|value| stretch.shown(*value))
                .collect();
            let display = Display {
                width,
                height,
                pixels: Pixels::Grey(grey),
            };
            (display, None)
        }
        Rendering::Rggb { x, y } => {
            let [red, green, blue] = debayer(raw, (x, y));
            let none = Level {
                black: 0.0,
                signal: 0.0,
            };
            let levels = [&red, &green, &blue].map(|plane| level(&plane.values).unwrap_or(none));
            let [red_level, green_level, blue_level] = levels;
            let gains = smooth(
                previous,
                gray_world(red_level, green_level, blue_level),
                smoothing,
            );
            let (red_gain, blue_gain) = gains.map_or((1.0, 1.0), |gains| {
                (
                    gains.red.to_f32().unwrap_or(1.0),
                    gains.blue.to_f32().unwrap_or(1.0),
                )
            });
            let balanced = |plane: Plane, level: Level, gain: f32| -> Vec<f32> {
                plane
                    .values
                    .into_iter()
                    .map(|value| (value - level.black) * gain)
                    .collect()
            };
            let red = balanced(red, red_level, red_gain);
            let green = balanced(green, green_level, 1.0);
            let blue = balanced(blue, blue_level, blue_gain);
            let luminance: Vec<f32> = red
                .iter()
                .zip(&green)
                .zip(&blue)
                .map(|((r, g), b)| luminance(*r, *g, *b))
                .collect();
            let stretch = Stretch::of(&luminance);
            let stretched = |values: Vec<f32>| {
                values
                    .into_iter()
                    .map(|value| stretch.shown(value))
                    .collect()
            };
            let display = Display {
                width,
                height,
                pixels: Pixels::Rgb {
                    red: stretched(red),
                    green: stretched(green),
                    blue: stretched(blue),
                },
            };
            (display, gains)
        }
    }
}

/// A pixel's luminance.
fn luminance(red: f32, green: f32, blue: f32) -> f32 {
    let [r, g, b] = LUMA;
    r.mul_add(red, g.mul_add(green, b * blue))
}

/// The source pixels `[start, end)` an output pixel at `index` of `out`
/// covers in a dimension of `from` pixels: at least one, inside the frame.
fn span(index: usize, from: usize, out: usize) -> Option<(usize, usize)> {
    let start = index.checked_mul(from)?.checked_div(out)?;
    let end = index
        .checked_add(1)?
        .checked_mul(from)?
        .div_ceil(out)
        .max(start.checked_add(1)?)
        .min(from);
    (start < end).then_some((start, end))
}

/// `values`, a plane of `width` × `height`, scaled to `out_width` ×
/// `out_height` by the mean of the pixels each output pixel covers.
fn scaled(
    values: &[f32],
    (width, height): (usize, usize),
    (out_width, out_height): (usize, usize),
) -> Vec<f32> {
    let mut out = Vec::with_capacity(out_width.saturating_mul(out_height));
    for out_y in 0..out_height {
        for out_x in 0..out_width {
            let mean = span(out_x, width, out_width)
                .zip(span(out_y, height, out_height))
                .and_then(|((x0, x1), (y0, y1))| {
                    let mut tally = Tally::default();
                    for y in y0..y1 {
                        for value in row(values, width, y)?.get(x0..x1)? {
                            tally.add(*value);
                        }
                    }
                    Some(tally.mean())
                });
            out.push(mean.unwrap_or(0.0));
        }
    }
    out
}

/// `display`'s preview: [`PREVIEW_WIDTH`] pixels wide, its height in the
/// frame's proportion, each pixel the mean of those it covers.
#[must_use]
pub fn preview(display: &Display) -> Display {
    let (width, height) = (display.width, display.height);
    // height × 640 ÷ width, rounded.
    let out_height = height
        .checked_mul(PREVIEW_WIDTH)
        .and_then(|scaled| scaled.checked_add(width / 2))
        .and_then(|scaled| scaled.checked_div(width))
        .unwrap_or(1)
        .max(1);
    let out = (PREVIEW_WIDTH, out_height);
    let scale = |values: &[f32]| scaled(values, (width, height), out);
    let pixels = match &display.pixels {
        Pixels::Grey(grey) => Pixels::Grey(scale(grey)),
        Pixels::Rgb { red, green, blue } => Pixels::Rgb {
            red: scale(red),
            green: scale(green),
            blue: scale(blue),
        },
    };
    Display {
        width: PREVIEW_WIDTH,
        height: out_height,
        pixels,
    }
}

/// `linear`, a display brightness from 0 to 1, through the sRGB curve to
/// eight bits.
#[must_use]
pub fn srgb8(linear: f32) -> u8 {
    (encode(linear) * 255.0).round().to_u8().unwrap_or(u8::MAX)
}

/// `display`'s pixels in eight-bit sRGB: one byte a pixel for a grey frame,
/// red, green and blue for a colour one.
#[must_use]
pub fn srgb_bytes(display: &Display) -> Vec<u8> {
    match &display.pixels {
        Pixels::Grey(grey) => grey.iter().map(|value| srgb8(*value)).collect(),
        Pixels::Rgb { red, green, blue } => red
            .iter()
            .zip(green)
            .zip(blue)
            .flat_map(|((r, g), b)| [srgb8(*r), srgb8(*g), srgb8(*b)])
            .collect(),
    }
}

/// `display` as a JPEG at `quality`, 1 to 100.
///
/// # Errors
///
/// A message when the frame is too large for a JPEG or does not encode.
pub fn jpeg(display: &Display, quality: u8) -> Result<Vec<u8>, String> {
    let (Ok(width), Ok(height)) = (u16::try_from(display.width), u16::try_from(display.height))
    else {
        return Err(format!(
            "a frame of {} × {} is too large for a JPEG",
            display.width, display.height
        ));
    };
    let colour = match display.pixels {
        Pixels::Grey(_) => ColorType::Luma,
        Pixels::Rgb { .. } => ColorType::Rgb,
    };
    let mut out = Vec::new();
    Encoder::new(&mut out, quality)
        .encode(&srgb_bytes(display), width, height, colour)
        .map_err(|e| format!("encoding the JPEG failed: {e}"))?;
    Ok(out)
}

/// A frame rendered: its JPEG, its preview's, and the white balance's
/// moving averages it was balanced with.
#[derive(Debug, Clone, PartialEq)]
pub struct Rendered {
    pub jpeg: Vec<u8>,
    pub preview: Vec<u8>,
    /// `None` for a monochrome frame.
    pub gains: Option<Gains>,
}

/// `image` rendered as `rendering` says, balanced from the averages
/// `previous` with the newest frame weighted by `smoothing`, and encoded at
/// `quality`.
///
/// # Errors
///
/// A message when the frame holds no pixels once an odd last column or row
/// is dropped, or does not encode.
pub fn render(
    image: &ImageArray,
    rendering: Rendering,
    previous: Option<Gains>,
    smoothing: f64,
    quality: u8,
) -> Result<Rendered, String> {
    let raw = raw_plane(image);
    if raw.values.is_empty() {
        return Err(format!(
            "a frame of {} × {} has no pixels once its odd last column or row is dropped",
            image.dim().0,
            image.dim().1
        ));
    }
    let (display, gains) = display(&raw, rendering, previous, smoothing);
    Ok(Rendered {
        jpeg: jpeg(&display, quality)?,
        preview: jpeg(&preview(&display), quality)?,
        gains,
    })
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
