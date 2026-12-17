//! The frame pipeline's steps, each on frames built for it.

use super::*;

const OFFSETS: [(u8, u8); 4] = [(0, 0), (1, 0), (0, 1), (1, 1)];

/// A plane of `width` × `height` whose value at `(x, y)` is `value(x, y)`.
fn plane(width: usize, height: usize, value: impl Fn(usize, usize) -> f32) -> Plane {
    let mut values = Vec::new();
    for y in 0..height {
        for x in 0..width {
            values.push(value(x, y));
        }
    }
    Plane {
        width,
        height,
        values,
    }
}

/// The mosaic an RGGB sensor whose red pixel is at `offset` makes of a
/// scene whose red, green and blue at `(x, y)` are `scene(x, y)`.
fn mosaic(
    width: usize,
    height: usize,
    offset: (u8, u8),
    scene: impl Fn(usize, usize) -> [f32; 3],
) -> Plane {
    plane(width, height, |x, y| {
        let [red, green, blue] = scene(x, y);
        match site(x, y, offset) {
            Colour::Red => red,
            Colour::Green => green,
            Colour::Blue => blue,
        }
    })
}

/// An image array of `width` × `height`, one plane, `value(x, y)` at each
/// pixel.
fn image(width: usize, height: usize, value: impl Fn(usize, usize) -> u16) -> ImageArray {
    ImageArray::from(ndarray::Array3::<u16>::from_shape_fn(
        (width, height, 1),
        |(x, y, _)| value(x, y),
    ))
}

/// A deterministic scatter of `n`: 0 to 999.
fn scatter(n: usize) -> u32 {
    let mut v = (n as u32).wrapping_mul(2_654_435_761);
    v ^= v >> 15;
    v.wrapping_mul(2_246_822_519) % 1000
}

/// A starless night sky's signal above the camera's offset at `(x, y)`: a
/// gradient and noise, red half of green and blue three quarters.
fn starless(x: usize, y: usize) -> [f32; 3] {
    let base = 400.0 + x as f32 * 2.0 + y as f32 + scatter(y * 1000 + x) as f32 / 50.0;
    [base * 0.5, base, base * 0.75]
}

/// [`starless`], with a star every so often.
fn sky(x: usize, y: usize) -> [f32; 3] {
    let star = if scatter(x * 7 + y * 13) < 8 {
        3000.0
    } else {
        0.0
    };
    starless(x, y).map(|signal| signal + star)
}

/// `display`'s eight-bit pixels.
fn bytes(display: &Display) -> Vec<u8> {
    srgb_bytes(display)
}

#[test]
fn the_red_pixel_is_at_the_bayer_offsets_and_blue_diagonal_to_it() {
    for (x, y) in OFFSETS {
        let (x, y) = (usize::from(x), usize::from(y));
        let offset = (x as u8, y as u8);
        assert_eq!(site(x, y, offset), Colour::Red, "{offset:?}");
        assert_eq!(site(x ^ 1, y ^ 1, offset), Colour::Blue, "{offset:?}");
        assert_eq!(site(x ^ 1, y, offset), Colour::Green, "{offset:?}");
        assert_eq!(site(x, y ^ 1, offset), Colour::Green, "{offset:?}");
        assert_eq!(site(x + 2, y + 4, offset), Colour::Red, "{offset:?}");
    }
}

#[test]
fn a_mosaic_laid_by_hand_debayers_to_its_colours_at_each_bayer_offset() {
    const R: f32 = 100.0;
    const G: f32 = 200.0;
    const B: f32 = 50.0;
    // Each offset's 2 × 2 tile, rows first: the red pixel at the offset.
    for (offset, tile) in [
        ((0, 0), [[R, G], [G, B]]),
        ((1, 0), [[G, R], [B, G]]),
        ((0, 1), [[G, B], [R, G]]),
        ((1, 1), [[B, G], [G, R]]),
    ] {
        let raw = plane(4, 4, |x, y| tile[y % 2][x % 2]);
        let [red, green, blue] = debayer(&raw, offset);
        assert!(red.values.iter().all(|v| *v == R), "{offset:?}: {red:?}");
        assert!(
            green.values.iter().all(|v| *v == G),
            "{offset:?}: {green:?}"
        );
        assert!(blue.values.iter().all(|v| *v == B), "{offset:?}: {blue:?}");
    }
}

#[test]
fn a_flat_colour_debayers_to_itself_everywhere_at_each_bayer_offset() {
    for offset in OFFSETS {
        let raw = mosaic(6, 4, offset, |_, _| [100.0, 200.0, 50.0]);
        let [red, green, blue] = debayer(&raw, offset);
        assert!(
            red.values.iter().all(|v| *v == 100.0),
            "{offset:?}: {red:?}"
        );
        assert!(
            green.values.iter().all(|v| *v == 200.0),
            "{offset:?}: {green:?}"
        );
        assert!(
            blue.values.iter().all(|v| *v == 50.0),
            "{offset:?}: {blue:?}"
        );
    }
}

#[test]
fn a_linear_scene_debayers_exactly_inside_the_frame_at_each_bayer_offset() {
    let scene = |x: usize, y: usize| {
        let (x, y) = (x as f32, y as f32);
        [
            1000.0 + 4.0 * x + 8.0 * y,
            2000.0 + 2.0 * x + 6.0 * y,
            3000.0 + 6.0 * x + 2.0 * y,
        ]
    };
    for offset in OFFSETS {
        let raw = mosaic(8, 6, offset, scene);
        let planes = debayer(&raw, offset);
        for y in 1..5 {
            for x in 1..7 {
                let want = scene(x, y);
                for (channel, plane) in planes.iter().enumerate() {
                    assert_eq!(
                        plane.at(x, y),
                        Some(want[channel]),
                        "{offset:?}: channel {channel} at ({x}, {y})"
                    );
                }
            }
        }
    }
}

#[test]
fn an_edge_pixel_takes_the_mean_of_the_pixels_of_its_colour_the_frame_holds() {
    // Offset (0, 0): (0, 0) is red, (1, 0) and (0, 1) green, (1, 1) blue.
    let raw = plane(4, 4, |x, y| (y * 4 + x) as f32);
    let [red, green, blue] = debayer(&raw, (0, 0));
    assert_eq!(red.at(0, 0), Some(0.0), "its own value");
    assert_eq!(green.at(0, 0), Some(f32::midpoint(1.0, 4.0)));
    assert_eq!(blue.at(0, 0), Some(5.0));
    // (1, 0) is green on the top row: red from left and right, blue from
    // below.
    assert_eq!(red.at(1, 0), Some(f32::midpoint(0.0, 2.0)));
    assert_eq!(blue.at(1, 0), Some(5.0));
}

#[test]
fn the_raw_plane_is_row_by_row_with_an_odd_last_column_and_row_dropped() {
    let raw = raw_plane(&image(5, 3, |x, y| (y * 10 + x) as u16));
    assert_eq!(raw.width, 4);
    assert_eq!(raw.height, 2);
    assert_eq!(raw.values, [0.0, 1.0, 2.0, 3.0, 10.0, 11.0, 12.0, 13.0]);
    let even = raw_plane(&image(4, 2, |x, y| (y * 10 + x) as u16));
    assert_eq!(even, raw, "an even frame keeps every pixel");
}

#[test]
fn a_percentile_is_the_value_of_its_nearest_rank() {
    let values: Vec<f32> = (0..=200).rev().map(|v| v as f32).collect();
    assert_eq!(percentile(&values, BLACK_PERCENTILE), Some(1.0));
    assert_eq!(percentile(&values, 0.5), Some(100.0));
    assert_eq!(percentile(&values, 1.0), Some(200.0));
    assert_eq!(percentile(&[], 0.5), None);
}

#[test]
fn a_level_is_the_black_point_and_the_mean_above_it() {
    let values: Vec<f32> = (0..=200).map(|v| v as f32 + 50.0).collect();
    let level = level(&values).unwrap();
    assert_eq!(level.black, 51.0);
    assert!((level.signal - 99.0).abs() < 1e-9, "{level:?}");
}

#[test]
fn the_gray_world_gains_are_greens_signal_over_reds_and_over_blues() {
    let level = |signal| Level {
        black: 100.0,
        signal,
    };
    let gains = gray_world(level(50.0), level(200.0), level(80.0)).unwrap();
    assert_eq!(
        gains,
        Gains {
            red: 4.0,
            blue: 2.5
        }
    );
    assert_eq!(
        gray_world(level(0.0), level(200.0), level(80.0)),
        None,
        "red without signal"
    );
    assert_eq!(
        gray_world(level(50.0), level(0.0), level(80.0)),
        None,
        "green without signal"
    );
}

#[test]
fn smoothing_weights_the_newest_frames_gains() {
    let previous = Gains {
        red: 2.0,
        blue: 1.0,
    };
    let measured = Gains {
        red: 1.0,
        blue: 2.0,
    };
    let smoothed = smooth(Some(previous), Some(measured), 0.2).unwrap();
    assert!((smoothed.red - 1.8).abs() < 1e-12, "{smoothed:?}");
    assert!((smoothed.blue - 1.2).abs() < 1e-12, "{smoothed:?}");
    assert_eq!(
        smooth(Some(previous), Some(measured), 1.0),
        Some(measured),
        "a smoothing of 1 is no smoothing"
    );
}

#[test]
fn the_first_frame_starts_the_averages_and_one_without_gains_leaves_them() {
    let gains = Gains {
        red: 1.5,
        blue: 1.25,
    };
    assert_eq!(smooth(None, Some(gains), 0.2), Some(gains));
    assert_eq!(smooth(Some(gains), None, 0.2), Some(gains));
    assert_eq!(smooth(None, None, 0.2), None);
}

#[test]
fn a_steady_cast_is_approached_frame_by_frame_without_a_jump() {
    let measured = Gains {
        red: 2.0,
        blue: 2.0,
    };
    let mut average = Some(Gains {
        red: 1.0,
        blue: 1.0,
    });
    for frame in 1..=10 {
        average = smooth(average, Some(measured), 0.2);
        let want = 2.0 - 0.8_f64.powi(frame);
        let red = average.unwrap().red;
        assert!(
            (red - want).abs() < 1e-12,
            "frame {frame}: {red} against {want}"
        );
    }
}

#[test]
fn a_colour_frame_is_balanced_with_the_averages_and_returns_them() {
    let raw = mosaic(32, 24, (0, 0), starless);
    let rendering = Rendering::Rggb { x: 0, y: 0 };
    let (_, measured) = display(&raw, rendering, None, 0.2);
    let measured = measured.unwrap();
    assert!((measured.red - 2.0).abs() < 0.1, "{measured:?}");
    assert!((measured.blue - 4.0 / 3.0).abs() < 0.1, "{measured:?}");
    let previous = Gains {
        red: 1.0,
        blue: 1.0,
    };
    let (_, smoothed) = display(&raw, rendering, Some(previous), 0.2);
    assert_eq!(smoothed, smooth(Some(previous), Some(measured), 0.2));
}

#[test]
fn a_monochrome_frame_has_no_white_balance() {
    let raw = plane(8, 6, |x, y| (x + y) as f32);
    let (display, gains) = display(&raw, Rendering::Monochrome, None, 0.2);
    assert_eq!(gains, None);
    assert!(matches!(display.pixels, Pixels::Grey(_)));
}

#[test]
fn the_stretch_puts_black_at_the_half_percentile_and_the_median_at_its_brightness() {
    let values: Vec<f32> = (0..=1000).map(|v| v as f32).collect();
    let stretch = Stretch::of(&values);
    assert_eq!(stretch.black, 5.0);
    assert!((stretch.apply(500.0) - MEDIAN_BRIGHTNESS).abs() < 1e-6);
    assert_eq!(stretch.apply(5.0), 0.0);
    assert_eq!(stretch.apply(0.0), 0.0, "below black is black");
    assert_eq!(stretch.apply(5000.0), 1.0, "white at most");
}

#[test]
fn a_frame_of_one_value_is_black_and_one_whose_median_is_its_black_shows_its_brightest_white() {
    let flat = Stretch::of(&[7.0; 100]);
    assert_eq!(flat.apply(7.0), 0.0);
    let mut dark = vec![10.0_f32; 100];
    dark[0] = 110.0;
    let stretch = Stretch::of(&dark);
    assert_eq!(stretch.apply(10.0), 0.0);
    assert_eq!(stretch.apply(110.0), 1.0);
}

/// Each frame's eight-bit pixels against the other's: the largest
/// difference.
fn largest_difference(a: &[u8], b: &[u8]) -> u8 {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max().unwrap()
}

/// The median of `bytes`, `step` apart.
fn median_of(bytes: &[u8], step: usize) -> u8 {
    let mut values: Vec<u8> = bytes.iter().step_by(step).copied().collect();
    values.sort_unstable();
    values[values.len() / 2]
}

#[test]
fn a_change_of_exposure_or_gain_leaves_the_stretched_frame_unchanged() {
    const OFFSET: f32 = 256.0;
    let rendering = Rendering::Rggb { x: 1, y: 0 };
    // The signal above the camera's fixed offset, scaled by an exposure
    // three times as long, and by gain at 1.5 a step two steps up.
    let frame = |factor: f32| {
        let raw = mosaic(64, 48, (1, 0), |x, y| {
            sky(x, y).map(|signal| OFFSET + factor * signal)
        });
        bytes(&display(&raw, rendering, None, 0.2).0)
    };
    let reference = frame(1.0);
    assert!(
        reference.iter().any(|v| *v <= 2) && reference.contains(&255),
        "the frame is stretched from black to white"
    );
    for factor in [3.0, 2.25, 0.5] {
        assert!(
            largest_difference(&reference, &frame(factor)) <= 1,
            "a signal scaled by {factor} renders the same frame"
        );
    }

    let mono = |factor: f32| {
        let raw = plane(64, 48, |x, y| OFFSET + factor * sky(x, y)[1]);
        bytes(&display(&raw, Rendering::Monochrome, None, 0.2).0)
    };
    let reference = mono(1.0);
    assert!(
        median_of(&reference, 1).abs_diff(srgb8(MEDIAN_BRIGHTNESS)) <= 1,
        "its median at a quarter of display brightness"
    );
    for factor in [3.0, 2.25, 0.5] {
        assert!(
            largest_difference(&reference, &mono(factor)) <= 1,
            "a monochrome signal scaled by {factor} renders the same frame"
        );
    }
}

#[test]
fn a_balanced_sky_is_grey() {
    // Red and blue weaker than green above the offset: balanced, the sky is
    // grey.
    let raw = mosaic(64, 48, (0, 0), |x, y| {
        starless(x, y).map(|signal| 256.0 + signal)
    });
    let (display, _) = display(&raw, Rendering::Rggb { x: 0, y: 0 }, None, 1.0);
    let bytes = bytes(&display);
    let (red, green, blue) = (
        median_of(&bytes, 3),
        median_of(&bytes[1..], 3),
        median_of(&bytes[2..], 3),
    );
    assert!(
        red.abs_diff(green) <= 2 && blue.abs_diff(green) <= 2,
        "{red} {green} {blue}"
    );
}

#[test]
fn a_frame_shows_its_stretch_through_the_contrast_curve() {
    let values: Vec<f32> = (0..=1000).map(|v| v as f32).collect();
    let stretch = Stretch::of(&values);
    for value in [0.0, 5.0, 100.0, 500.0, 900.0] {
        assert_eq!(stretch.shown(value), contrast(stretch.apply(value)));
    }
    let raw = Plane {
        width: 1001,
        height: 1,
        values: values.clone(),
    };
    let (display, _) = display(&raw, Rendering::Monochrome, None, 0.2);
    let Pixels::Grey(grey) = display.pixels else {
        panic!("a monochrome frame shows grey");
    };
    let shown: Vec<f32> = values.iter().map(|value| stretch.shown(*value)).collect();
    assert_eq!(grey, shown);
}

#[test]
fn the_contrast_curve_holds_black_white_and_the_median() {
    assert_eq!(contrast(0.0), 0.0);
    assert!((contrast(1.0) - 1.0).abs() < 1e-6);
    assert!((contrast(MEDIAN_BRIGHTNESS) - MEDIAN_BRIGHTNESS).abs() < 1e-6);
    assert_eq!(srgb8(contrast(MEDIAN_BRIGHTNESS)), 117);
}

#[test]
fn the_contrast_curve_darkens_below_the_median_and_lightens_above_it() {
    for dark in [0.01, 0.05, 0.1, 0.15] {
        assert!(contrast(dark) < dark, "{dark} -> {}", contrast(dark));
    }
    for light in [0.25, 0.5, 0.75, 0.95] {
        assert!(contrast(light) > light, "{light} -> {}", contrast(light));
    }
}

#[test]
fn the_contrast_curve_has_its_slope_at_the_median_in_encoded_brightness() {
    let step = 1e-3_f32;
    let pivot = encode(MEDIAN_BRIGHTNESS);
    let slope = (encode(contrast(decode(pivot + step))) - encode(contrast(decode(pivot - step))))
        / (2.0 * step);
    assert!((slope - CONTRAST).abs() < 0.01, "slope {slope}");
}

#[test]
fn the_contrast_curve_rises_with_brightness() {
    let curve: Vec<f32> = (0..=100).map(|i| contrast(i as f32 / 100.0)).collect();
    assert!(curve.windows(2).all(|pair| pair[0] < pair[1]), "{curve:?}");
}

#[test]
fn the_srgb_curve_encodes_linear_light_in_eight_bits() {
    assert_eq!(srgb8(0.0), 0);
    assert_eq!(srgb8(1.0), 255);
    assert_eq!(srgb8(0.25), 137);
    assert_eq!(srgb8(MEDIAN_BRIGHTNESS), 117, "the median's brightness");
    assert_eq!(srgb8(0.002), 7, "the curve's linear foot");
    assert_eq!(srgb8(-1.0), 0);
    assert_eq!(srgb8(2.0), 255);
}

#[test]
fn the_preview_is_640_wide_in_the_frames_proportion() {
    let grey = |width: usize, height: usize| Display {
        width,
        height,
        pixels: Pixels::Grey(vec![0.5; width * height]),
    };
    for ((width, height), want) in [
        ((1920, 1080), 360),
        ((800, 600), 480),
        ((3008, 3000), 638),
        ((320, 240), 480),
    ] {
        let preview = preview(&grey(width, height));
        assert_eq!(
            (preview.width, preview.height),
            (640, want),
            "{width} × {height}"
        );
        let Pixels::Grey(values) = preview.pixels else {
            panic!("a grey frame's preview is grey");
        };
        assert_eq!(values.len(), 640 * want);
        assert!(values.iter().all(|v| *v == 0.5));
    }
}

#[test]
fn each_preview_pixel_is_the_mean_of_the_pixels_it_covers() {
    // Three columns to a preview pixel: 0, 0.3 and 0.6.
    let values: Vec<f32> = (0..1920 * 2).map(|i| (i % 3) as f32 * 0.3).collect();
    let display = Display {
        width: 1920,
        height: 2,
        pixels: Pixels::Rgb {
            red: values.clone(),
            green: values.clone(),
            blue: values,
        },
    };
    let preview = preview(&display);
    assert_eq!((preview.width, preview.height), (640, 1));
    let Pixels::Rgb { red, .. } = preview.pixels else {
        panic!("a colour frame's preview is in colour");
    };
    assert!(red.iter().all(|v| (*v - 0.3).abs() < 1e-6), "{red:?}");
}

/// A JPEG's width, height and number of components, from its start of
/// frame.
fn jpeg_frame(jpeg: &[u8]) -> (u16, u16, u8) {
    assert!(jpeg.starts_with(&[0xFF, 0xD8]), "not a JPEG");
    let mut at = 2;
    while at + 4 <= jpeg.len() {
        assert_eq!(jpeg[at], 0xFF, "a JPEG segment starts with 0xFF");
        let marker = jpeg[at + 1];
        let length = usize::from(u16::from_be_bytes([jpeg[at + 2], jpeg[at + 3]]));
        if (0xC0..=0xCF).contains(&marker) && ![0xC4, 0xC8, 0xCC].contains(&marker) {
            let height = u16::from_be_bytes([jpeg[at + 5], jpeg[at + 6]]);
            let width = u16::from_be_bytes([jpeg[at + 7], jpeg[at + 8]]);
            return (width, height, jpeg[at + 9]);
        }
        at += 2 + length;
    }
    panic!("the JPEG has no start of frame");
}

#[test]
fn a_colour_frame_renders_a_jpeg_of_its_full_frame_and_a_preview_640_wide() {
    let raw = image(65, 49, |x, y| {
        let [red, green, blue] = sky(x, y);
        let value = match site(x, y, (0, 1)) {
            Colour::Red => red,
            Colour::Green => green,
            Colour::Blue => blue,
        };
        (256.0 + value) as u16
    });
    let rendered = render(&raw, Rendering::Rggb { x: 0, y: 1 }, None, 0.2, 90).unwrap();
    assert_eq!(
        jpeg_frame(&rendered.jpeg),
        (64, 48, 3),
        "the odd column and row dropped"
    );
    assert_eq!(jpeg_frame(&rendered.preview), (640, 480, 3));
    assert!(rendered.gains.is_some());
}

#[test]
fn a_monochrome_frame_renders_a_grey_jpeg() {
    let raw = image(40, 30, |x, y| (100 + x * y) as u16);
    let rendered = render(&raw, Rendering::Monochrome, None, 0.2, 75).unwrap();
    assert_eq!(jpeg_frame(&rendered.jpeg), (40, 30, 1));
    assert_eq!(jpeg_frame(&rendered.preview), (640, 480, 1));
    assert_eq!(rendered.gains, None);
}

#[test]
fn a_lower_quality_makes_a_smaller_jpeg() {
    let raw = image(64, 48, |x, y| (scatter(y * 64 + x) * 60) as u16);
    let best = render(&raw, Rendering::Monochrome, None, 0.2, 100).unwrap();
    let worst = render(&raw, Rendering::Monochrome, None, 0.2, 10).unwrap();
    assert!(worst.jpeg.len() < best.jpeg.len());
}

#[test]
fn a_frame_with_no_pixels_once_its_odd_column_is_dropped_is_refused() {
    let raw = image(1, 4, |_, _| 100);
    let error = render(&raw, Rendering::Monochrome, None, 0.2, 90).unwrap_err();
    assert!(error.contains("no pixels"), "{error}");
}
