#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
//! A frame as a picture: an 8-bit PNG of a camera frame, subsampled to a
//! requested width — grayscale, linearly stretched between percentiles or
//! between levels another frame's percentiles gave, or RGB from three
//! planes, under a fixed gamma curve (docs/crates/rusty-photon-preview.md).
//!
//! Presentation only: `polar-align` renders its captured frames with it
//! for its UI's overlay, and `ui-htmx` its survey image
//! (docs/services/ui-htmx.md § The survey image). Nothing here measures the
//! pixels.

/// Requests below this width render at it (a smaller preview has no
/// UI value and invites accidental `width=1` requests). Typed as the
/// frame geometry it is compared against, not as the request.
const MIN_PREVIEW_WIDTH: usize = 64;

/// The linear stretch spans these percentiles of the preview pixels:
/// the low cut swallows outlier-dark pixels, the high cut keeps star
/// cores from crushing the sky background to black.
const STRETCH_LOW_PERCENTILE: f64 = 0.005;
const STRETCH_HIGH_PERCENTILE: f64 = 0.999;

/// The colour curve's exponent, which brings the sky and the faint
/// nebulosity of a colour survey, a few counts above black, up to where a
/// screen shows them.
const COLOUR_GAMMA: f64 = 0.55;

/// Why a frame could not be rendered: its geometry does not match its
/// pixel count, or the PNG could not be encoded.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct RenderError(String);

/// The values a grayscale PNG is stretched between: `low` and below render
/// black, `high` and above white, linearly in between.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Levels {
    pub low: i32,
    pub high: i32,
}

/// Render a frame as an 8-bit grayscale PNG.
///
/// `pixels` is a frame of `native_w` × `native_h` in row-major order (row
/// 0 first, each row's pixels left to right). The PNG is at most `width`
/// pixels across, clamped to [64, native width]: stride-subsampled, then
/// linearly stretched between the 0.5th and 99.9th percentiles of the
/// subsampled pixels ([`levels`]). A constant frame renders mid-gray.
///
/// The native geometry indexes `pixels`, so it is `usize`; the request
/// and the rendered size are PNG header fields, so they are `u32`. The
/// subsampling in between is buffer arithmetic and stays in `usize`.
///
/// # Errors
///
/// Returns [`RenderError`] when the geometry does not match the pixel
/// count, or the PNG cannot be encoded.
pub fn render_png(
    pixels: &[i32],
    native_w: usize,
    native_h: usize,
    width: u32,
) -> Result<Vec<u8>, RenderError> {
    let levels = levels(pixels, native_w, native_h, width)?;
    render_png_with_levels(pixels, native_w, native_h, width, levels)
}

/// The [`Levels`] [`render_png`] stretches a frame between at `width`: the
/// 0.5th and 99.9th percentiles of its subsampled pixels.
///
/// # Errors
///
/// Returns [`RenderError`] when the geometry does not match the pixel
/// count.
pub fn levels(
    pixels: &[i32],
    native_w: usize,
    native_h: usize,
    width: u32,
) -> Result<Levels, RenderError> {
    let grid = Grid::new(pixels.len(), native_w, native_h, width)?;
    let mut sorted = grid.subsample(pixels);
    sorted.sort_unstable();
    // The subsample holds at least one pixel (the guard rejects an empty
    // frame), so a missing percentile is a broken invariant, reported
    // through the error this function already returns.
    let percentile = |p: f64| -> Result<i32, RenderError> {
        sorted
            .get(stretch::percentile_index(sorted.len(), p))
            .copied()
            .ok_or_else(|| RenderError("empty preview sample".to_string()))
    };
    Ok(Levels {
        low: percentile(STRETCH_LOW_PERCENTILE)?,
        high: percentile(STRETCH_HIGH_PERCENTILE)?,
    })
}

/// Render a frame as [`render_png`] does, between `levels`.
///
/// The levels stand in for the frame's own percentiles, so it is drawn at
/// another frame's stretch: the same value the same grey in both. Levels
/// whose `high` is not above `low` render mid-gray, as a constant frame
/// does.
///
/// # Errors
///
/// Returns [`RenderError`] when the geometry does not match the pixel
/// count, or the PNG cannot be encoded.
pub fn render_png_with_levels(
    pixels: &[i32],
    native_w: usize,
    native_h: usize,
    width: u32,
    levels: Levels,
) -> Result<Vec<u8>, RenderError> {
    let grid = Grid::new(pixels.len(), native_w, native_h, width)?;
    let sampled = grid.subsample(pixels);
    let Levels { low, high } = levels;
    let bytes: Vec<u8> = if high > low {
        // Widen before subtracting: pixels can span the full i32
        // range (the reader saturates to it), where `high - low`
        // overflows i32.
        let low = i64::from(low);
        let range = stretch::range(low, i64::from(high));
        sampled
            .iter()
            .map(|&v| stretch::to_u8(v, low, range))
            .collect()
    } else {
        // A constant frame (cover closed, test pattern) renders
        // mid-gray instead of dividing by zero.
        vec![128; sampled.len()]
    };
    grid.encode(&bytes, png::ColorType::Grayscale)
}

/// Render a frame of three planes as an 8-bit RGB PNG.
///
/// `pixels` holds the red plane, then the green, then the blue, each
/// `native_w` × `native_h` in row-major order. The PNG's width is
/// [`render_png`]'s. The values are a picture's, 0 to 255, one outside
/// taken as the nearest end, and each channel is lifted by one fixed gamma
/// curve: percentiles of an empty field would magnify the steps between a
/// survey's photographic plates into false colour.
///
/// # Errors
///
/// Returns [`RenderError`] when the geometry does not match the pixel
/// count, or the PNG cannot be encoded.
pub fn render_rgb_png(
    pixels: &[i32],
    native_w: usize,
    native_h: usize,
    width: u32,
) -> Result<Vec<u8>, RenderError> {
    let (triples, rest) = pixels.as_chunks::<3>();
    if !rest.is_empty() {
        return Err(RenderError(format!(
            "{} pixels are not three planes",
            pixels.len()
        )));
    }
    let plane_len = triples.len();
    let grid = Grid::new(plane_len, native_w, native_h, width)?;
    let mut channels = pixels
        .chunks(plane_len)
        .map(|plane| grid.subsample(plane).into_iter());
    let (Some(red), Some(green), Some(blue)) = (channels.next(), channels.next(), channels.next())
    else {
        return Err(RenderError("a colour plane is missing".to_string()));
    };
    let curve: Vec<u8> = (0..=u8::MAX).map(stretch::gamma).collect();
    let lift = |v: i32| {
        let index = usize::try_from(v.clamp(0, 255)).unwrap_or_default();
        curve.get(index).copied().unwrap_or_default()
    };
    let bytes: Vec<u8> = red
        .zip(green)
        .zip(blue)
        .flat_map(|((r, g), b)| [lift(r), lift(g), lift(b)])
        .collect();
    grid.encode(&bytes, png::ColorType::Rgb)
}

/// A frame's geometry and the pixels of it a preview keeps: every
/// `stride`-th of every `stride`-th row.
struct Grid {
    native_w: usize,
    stride: usize,
    out_w: usize,
    out_h: usize,
}

impl Grid {
    /// The preview, at most `width` pixels across, of a frame whose planes
    /// hold `plane_len` pixels each.
    fn new(
        plane_len: usize,
        native_w: usize,
        native_h: usize,
        width: u32,
    ) -> Result<Self, RenderError> {
        if native_w == 0 || native_h == 0 || native_w.checked_mul(native_h) != Some(plane_len) {
            return Err(RenderError(format!(
                "frame geometry {native_w}×{native_h} does not match {plane_len} pixels"
            )));
        }
        // A request wider than `usize` can hold clamps to the frame width
        // on the next line anyway, so saturating here is the exact answer
        // rather than a fallback.
        let requested = usize::try_from(width).unwrap_or(usize::MAX);
        let width = requested.min(native_w).max(MIN_PREVIEW_WIDTH.min(native_w));
        let stride = native_w.div_ceil(width);
        Ok(Self {
            native_w,
            stride,
            out_w: native_w.div_ceil(stride),
            out_h: native_h.div_ceil(stride),
        })
    }

    /// The preview's pixels of one plane.
    fn subsample(&self, plane: &[i32]) -> Vec<i32> {
        // The product cannot saturate: out_w·out_h ≤ native_w·native_h,
        // which `new` proved equals the plane's length.
        let mut sampled = Vec::with_capacity(self.out_w.saturating_mul(self.out_h));
        for row in plane.chunks(self.native_w).step_by(self.stride) {
            sampled.extend(row.iter().copied().step_by(self.stride));
        }
        sampled
    }

    /// The preview's `bytes` as an 8-bit PNG.
    fn encode(&self, bytes: &[u8], color: png::ColorType) -> Result<Vec<u8>, RenderError> {
        let Self { out_w, out_h, .. } = self;
        // The PNG header carries fixed-width dimensions, so this is
        // where the buffer geometry stops being a length. Subsampling
        // only ever shrinks the frame, so a frame that fit in memory
        // encodes — but the size is the format's to bound, not ours.
        let (Ok(png_w), Ok(png_h)) = (u32::try_from(*out_w), u32::try_from(*out_h)) else {
            return Err(RenderError(format!(
                "rendered size {out_w}×{out_h} exceeds what a PNG header can hold"
            )));
        };
        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(&mut out, png_w, png_h);
        encoder.set_color(color);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|e| RenderError(format!("png header: {e}")))?;
        writer
            .write_image_data(bytes)
            .map_err(|e| RenderError(format!("png data: {e}")))?;
        writer
            .finish()
            .map_err(|e| RenderError(format!("png end: {e}")))?;
        Ok(out)
    }
}

/// The stretch's float↔integer seam, named and bounded in one place.
/// Pixels arrive as `i32`, so every widening below spans at most 2³² —
/// exact in `f64` (< 2⁵³) — and both narrowing casts land after a
/// round or clamp that bounds them; float→int `as` has saturated since
/// Rust 1.45, and no fallible `f64` conversion API exists to spell any
/// of this otherwise.
#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    reason = "widenings are exact below 2^53; narrowings are round/clamp-bounded and `as` saturates"
)]
mod stretch {
    /// Index of the `p`-th percentile in a sorted slice of `len`
    /// elements: `round((len − 1) · p)`, in bounds for `p` in [0, 1].
    pub fn percentile_index(len: usize, p: f64) -> usize {
        (len.saturating_sub(1) as f64 * p).round() as usize
    }

    /// The stretch span `high − low` as the divisor the mapping needs.
    pub const fn range(low: i64, high: i64) -> f64 {
        high.saturating_sub(low) as f64
    }

    /// Linear map of `v` from `[low, low + range]` onto 0..=255.
    pub fn to_u8(v: i32, low: i64, range: f64) -> u8 {
        ((i64::from(v).saturating_sub(low) as f64 / range) * 255.0).clamp(0.0, 255.0) as u8
    }

    /// `v` of 0..=255 on the colour curve, which keeps both ends.
    pub fn gamma(v: u8) -> u8 {
        ((f64::from(v) / 255.0).powf(super::COLOUR_GAMMA) * 255.0).round() as u8
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::unreachable)]
mod tests {
    use super::*;

    fn decode(png_bytes: &[u8]) -> (u32, u32, Vec<u8>) {
        decode_as(png_bytes, png::ColorType::Grayscale)
    }

    fn decode_as(png_bytes: &[u8], color: png::ColorType) -> (u32, u32, Vec<u8>) {
        let decoder = png::Decoder::new(std::io::Cursor::new(png_bytes));
        let mut reader = decoder.read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size().expect("frame fits in memory")];
        let info = reader.next_frame(&mut buf).unwrap();
        assert_eq!(info.color_type, color);
        assert_eq!(info.bit_depth, png::BitDepth::Eight);
        buf.truncate(info.buffer_size());
        (info.width, info.height, buf)
    }

    /// A gradient frame keeps its ordering through the stretch and
    /// spans the full output range.
    #[test]
    fn test_gradient_renders_full_range_at_native_size() {
        let pixels: Vec<i32> = (0..64 * 64).map(|i| i % 4096).collect();
        let png_bytes = render_png(&pixels, 64, 64, 64).unwrap();
        let (w, h, gray) = decode(&png_bytes);
        assert_eq!((w, h), (64, 64));
        assert_eq!(*gray.iter().min().unwrap(), 0);
        assert_eq!(*gray.iter().max().unwrap(), 255);
    }

    #[test]
    fn test_width_request_downsamples_by_integer_stride() {
        let pixels: Vec<i32> = (0..200 * 100).map(|i| i % 1000).collect();
        // Requesting 90 of 200 gives stride 3 → 67×34.
        let png_bytes = render_png(&pixels, 200, 100, 90).unwrap();
        let (w, h, _) = decode(&png_bytes);
        assert_eq!((w, h), (67, 34));
    }

    #[test]
    fn test_width_is_clamped_to_the_native_and_minimum_bounds() {
        let pixels: Vec<i32> = (0..128 * 96).map(|i| i % 500).collect();
        // Larger than native → native.
        let (w, _, _) = decode(&render_png(&pixels, 128, 96, 4096).unwrap());
        assert_eq!(w, 128);
        // Absurdly small → the 64-px floor.
        let (w, _, _) = decode(&render_png(&pixels, 128, 96, 1).unwrap());
        assert_eq!(w, 64);
    }

    /// The reader saturates pixels to the full i32 range; the
    /// stretch must widen before subtracting or `high - low`
    /// overflows.
    #[test]
    fn test_extreme_pixel_range_does_not_overflow_the_stretch() {
        let mut pixels = vec![i32::MIN; 32 * 64];
        pixels.extend(vec![i32::MAX; 32 * 64]);
        let (_, _, gray) = decode(&render_png(&pixels, 64, 64, 64).unwrap());
        assert_eq!(*gray.iter().min().unwrap(), 0);
        assert_eq!(*gray.iter().max().unwrap(), 255);
    }

    #[test]
    fn test_constant_frame_renders_mid_gray() {
        let pixels = vec![7000; 64 * 64];
        let (_, _, gray) = decode(&render_png(&pixels, 64, 64, 64).unwrap());
        assert!(gray.iter().all(|&g| g == 128), "constant frame → mid-gray");
    }

    #[test]
    fn test_geometry_mismatch_is_an_error() {
        let err = render_png(&[0; 10], 64, 64, 64).unwrap_err();
        assert!(err.to_string().contains("does not match"), "{err}");
        levels(&[0; 10], 64, 64, 64).unwrap_err();
        render_png_with_levels(&[0; 10], 64, 64, 64, Levels { low: 0, high: 1 }).unwrap_err();
    }

    /// A gradient of 0..=999 across 1000 pixels: its percentiles are the
    /// values at those places.
    fn gradient() -> Vec<i32> {
        (0..1000).cycle().take(1000 * 64).collect()
    }

    #[test]
    fn test_the_levels_are_the_percentiles_of_the_subsample() {
        let levels = levels(&gradient(), 1000, 64, 1000).unwrap();
        assert_eq!(levels, Levels { low: 5, high: 998 });
    }

    #[test]
    fn test_render_png_is_its_levels_rendered_with() {
        let pixels = gradient();
        let own = levels(&pixels, 1000, 64, 250).unwrap();
        assert_eq!(
            render_png(&pixels, 1000, 64, 250).unwrap(),
            render_png_with_levels(&pixels, 1000, 64, 250, own).unwrap()
        );
    }

    /// Another frame's levels draw a value the grey they draw it in that
    /// frame, whatever this frame's own percentiles are.
    #[test]
    fn test_another_frames_levels_draw_a_value_as_that_frame_does() {
        let narrow = Levels { low: 0, high: 2000 };
        let (_, _, gray) =
            decode(&render_png_with_levels(&gradient(), 1000, 64, 1000, narrow).unwrap());
        // 500 of 2000 is a quarter of the way up: 63 of 255; 999 not quite
        // half: 127.
        assert_eq!((gray[500], gray[999]), (63, 127));
        let (_, _, own) = decode(&render_png(&gradient(), 1000, 64, 1000).unwrap());
        assert_eq!(own[999], 255);
    }

    #[test]
    fn test_levels_without_a_span_render_mid_gray() {
        let flat = Levels { low: 40, high: 40 };
        let (_, _, gray) =
            decode(&render_png_with_levels(&gradient(), 1000, 64, 1000, flat).unwrap());
        assert!(gray.iter().all(|&g| g == 128));
    }

    /// Three planes of 200 × 100, each constant but for its first pixel.
    fn three_planes(first: [i32; 3], rest: [i32; 3]) -> Vec<i32> {
        let mut pixels = Vec::new();
        for (first, rest) in first.into_iter().zip(rest) {
            pixels.push(first);
            pixels.extend(vec![rest; 200 * 100 - 1]);
        }
        pixels
    }

    #[test]
    fn test_colour_planes_become_rgb_pixels_on_the_gamma_curve() {
        let pixels = three_planes([0, 255, 20], [200, 100, 50]);
        let png_bytes = render_rgb_png(&pixels, 200, 100, 90).unwrap();
        let (w, h, rgb) = decode_as(&png_bytes, png::ColorType::Rgb);
        assert_eq!((w, h), (67, 34));
        assert_eq!(rgb[..6], [0, 255, 63, 223, 152, 104]);
        assert_eq!(rgb.len(), 67 * 34 * 3);
    }

    #[test]
    fn test_a_colour_value_outside_a_pictures_range_takes_the_nearest_end() {
        let pixels = three_planes([-5, 256, i32::MAX], [0, 0, 0]);
        let png_bytes = render_rgb_png(&pixels, 200, 100, 200).unwrap();
        let (_, _, rgb) = decode_as(&png_bytes, png::ColorType::Rgb);
        assert_eq!(rgb[..3], [0, 255, 255]);
    }

    #[test]
    fn test_a_constant_colour_frame_keeps_its_colour() {
        let pixels = three_planes([200, 100, 50], [200, 100, 50]);
        let png_bytes = render_rgb_png(&pixels, 200, 100, 64).unwrap();
        let (_, _, rgb) = decode_as(&png_bytes, png::ColorType::Rgb);
        assert!(rgb.chunks(3).all(|p| p == [223, 152, 104]));
    }

    #[test]
    fn test_a_colour_geometry_mismatch_is_an_error() {
        for pixels in [vec![0; 64 * 64], vec![0; 64 * 64 * 2], vec![0; 4], vec![]] {
            render_rgb_png(&pixels, 64, 64, 64).unwrap_err();
        }
    }
}
