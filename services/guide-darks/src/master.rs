//! The master dark: the darks agreeing, their mean and their noise
//! (docs/services/guide-darks.md § The master).

use ndarray::{Array2, Zip};
use serde::Deserialize;

/// One dark as the build reads it back from `rp`: its exposure document's
/// id, its pixels indexed `[[y, x]]`, and the settings its document
/// records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DarkFrame {
    pub document_id: String,
    pub pixels: Array2<i32>,
    pub recorded: Recorded,
}

/// What a dark's exposure document records of the camera's settings
/// (rp.md § Core Fields). A value the camera did not report is absent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Recorded {
    /// `"AxB"`, as the camera read back after `rp` wrote it.
    #[serde(default)]
    pub binning: Option<String>,
    #[serde(default)]
    pub gain: Option<i32>,
    #[serde(default)]
    pub offset: Option<i32>,
    #[serde(default)]
    pub readout_mode: Option<u32>,
}

/// What every dark of a master must be: the size of the camera at the
/// guider's binning, that binning, and the gain and the offset the
/// guider's configuration sets, where it sets them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Expected {
    pub width: usize,
    pub height: usize,
    pub binning: u8,
    pub gain: Option<i32>,
    pub offset: Option<i32>,
}

/// The settings the darks agree they were taken at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Agreed {
    pub gain: Option<i32>,
    pub offset: Option<i32>,
    pub readout_mode: Option<u32>,
}

/// A master and the darks' noise.
#[derive(Debug, Clone, PartialEq)]
pub struct Master {
    pub pixels: Array2<i32>,
    pub noise_adu: f64,
}

/// Check that `darks` agree with `expected` and with one another.
///
/// Each is the camera's size at the binning, and records the binning
/// asked for. Each records the gain and the offset asked for, or, where
/// the guider sets none, the first dark's, as it does the first dark's
/// readout mode: a dark that lacks a value the first records, or records
/// one the first lacks, does not agree.
///
/// # Errors
///
/// The first disagreement, naming the dark's document.
pub fn agree(darks: &[DarkFrame], expected: &Expected) -> Result<Agreed, String> {
    let first = darks
        .first()
        .ok_or_else(|| "no dark was taken".to_owned())?;
    let binning = format!("{0}x{0}", expected.binning);
    for dark in darks {
        let id = &dark.document_id;
        let (height, width) = dark.pixels.dim();
        if (width, height) != (expected.width, expected.height) {
            return Err(format!(
                "the dark {id} is {width} × {height} pixels, and the camera at binning {} is {} × {}",
                expected.binning, expected.width, expected.height
            ));
        }
        if dark.recorded.binning.as_deref() != Some(binning.as_str()) {
            return Err(format!(
                "the dark {id} records {}, not the binning {binning} it was taken at",
                shown("binning", dark.recorded.binning.as_deref())
            ));
        }
        same(
            id,
            "gain",
            dark.recorded.gain,
            expected.gain.or(first.recorded.gain),
        )?;
        same(
            id,
            "offset",
            dark.recorded.offset,
            expected.offset.or(first.recorded.offset),
        )?;
        same(
            id,
            "readout mode",
            dark.recorded.readout_mode,
            first.recorded.readout_mode,
        )?;
    }
    Ok(Agreed {
        gain: first.recorded.gain,
        offset: first.recorded.offset,
        readout_mode: first.recorded.readout_mode,
    })
}

fn same<T: PartialEq + std::fmt::Display>(
    id: &str,
    what: &str,
    recorded: Option<T>,
    wanted: Option<T>,
) -> Result<(), String> {
    if recorded == wanted {
        return Ok(());
    }
    let recorded = recorded.map(|v| v.to_string());
    let wanted = wanted.map(|v| v.to_string());
    Err(format!(
        "the dark {id} records {}, where the darks of its master record {}",
        shown(what, recorded.as_deref()),
        shown(what, wanted.as_deref())
    ))
}

fn shown(what: &str, value: Option<&str>) -> String {
    value.map_or_else(|| format!("no {what}"), |value| format!("{what} {value}"))
}

/// The master of `darks`: each pixel the mean of that pixel over the
/// darks, rounded to the nearest whole ADU, and the darks' noise.
///
/// The noise is the noise of one dark from frame to frame: for each pair
/// of consecutive darks, the standard deviation of their difference,
/// estimated as the guider estimates a frame's background, over √2; and
/// the median of those.
///
/// # Errors
///
/// When fewer than two darks are given, or their noise is not a positive
/// number (darks that hold no noise, as no camera's do).
pub fn combine(darks: &[DarkFrame]) -> Result<Master, String> {
    let (first, rest) = darks
        .split_first()
        .ok_or_else(|| "no dark was taken".to_owned())?;
    if rest.is_empty() {
        return Err("a master needs two darks or more".to_owned());
    }
    let count = i64::try_from(darks.len()).unwrap_or(i64::MAX);
    let mut sums = first.pixels.mapv(i64::from);
    for dark in rest {
        Zip::from(&mut sums)
            .and(&dark.pixels)
            .for_each(|sum, &value| *sum = sum.saturating_add(i64::from(value)));
    }
    let pixels = sums.mapv(|sum| rounded_mean(sum, count));

    let mut noises: Vec<f64> = darks
        .windows(2)
        .filter_map(|pair| match pair {
            [a, b] => pair_noise(&a.pixels, &b.pixels),
            _ => None,
        })
        .collect();
    noises.sort_by(f64::total_cmp);
    let noise_adu = median(&noises).unwrap_or(0.0);
    if !(noise_adu.is_finite() && noise_adu > 0.0) {
        return Err(format!(
            "the darks' noise is {noise_adu} ADU: a master needs darks that hold the camera's noise"
        ));
    }
    Ok(Master { pixels, noise_adu })
}

/// `sum / count`, rounded half away from zero, held to `i32`.
fn rounded_mean(sum: i64, count: i64) -> i32 {
    let twice = sum.saturating_mul(2);
    let half = if sum < 0 {
        count.saturating_neg()
    } else {
        count
    };
    let mean = twice
        .saturating_add(half)
        .checked_div(count.saturating_mul(2))
        .unwrap_or_default();
    i32::try_from(mean).unwrap_or(if mean < 0 { i32::MIN } else { i32::MAX })
}

/// The noise of one dark of the pair: the standard deviation of their
/// difference over √2.
fn pair_noise(a: &Array2<i32>, b: &Array2<i32>) -> Option<f64> {
    let difference = Zip::from(a)
        .and(b)
        .map_collect(|&a, &b| a.saturating_sub(b));
    rp_guiding::sampled_background(&difference.view())
        .map(|stats| stats.stddev / std::f64::consts::SQRT_2)
}

/// The median of a sorted list: its middle value, or the mean of its two
/// middle values.
fn median(sorted: &[f64]) -> Option<f64> {
    let middle = sorted.len().checked_div(2)?;
    if sorted.len().is_multiple_of(2) {
        Some((sorted.get(middle.checked_sub(1)?)? + sorted.get(middle)?) / 2.0)
    } else {
        sorted.get(middle).copied()
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use ndarray::array;

    fn dark(id: &str, pixels: Array2<i32>) -> DarkFrame {
        DarkFrame {
            document_id: id.to_owned(),
            pixels,
            recorded: Recorded {
                binning: Some("1x1".to_owned()),
                gain: Some(30),
                offset: Some(10),
                readout_mode: Some(0),
            },
        }
    }

    /// A 64 × 64 dark of `level` with a fixed ±`amplitude` noise pattern
    /// that `seed` shifts, so consecutive darks differ.
    fn noisy(id: &str, level: i32, amplitude: i32, seed: usize) -> DarkFrame {
        let pixels = Array2::from_shape_fn((64, 64), |(y, x)| {
            let n = y.wrapping_mul(64).wrapping_add(x).wrapping_add(seed);
            if n.is_multiple_of(2) {
                level.wrapping_add(amplitude)
            } else {
                level.wrapping_sub(amplitude)
            }
        });
        dark(id, pixels)
    }

    const EXPECTED: Expected = Expected {
        width: 2,
        height: 2,
        binning: 1,
        gain: Some(30),
        offset: Some(10),
    };

    #[test]
    fn each_pixel_of_the_master_is_the_mean_rounded_half_away_from_zero() {
        let darks = [
            dark("a", array![[100, 1], [-3, 7]]),
            dark("b", array![[101, 2], [-4, 7]]),
            dark("c", array![[101, 2], [-4, 8]]),
        ];
        // 302/3 = 100.67 → 101, 5/3 = 1.67 → 2, -11/3 = -3.67 → -4, 22/3 = 7.33 → 7.
        assert_eq!(combine(&darks).unwrap().pixels, array![[101, 2], [-4, 7]]);
        let halves = [dark("a", array![[1, -1]]), dark("b", array![[2, -2]])];
        assert_eq!(
            combine(&halves).unwrap().pixels,
            array![[2, -2]],
            "1.5 rounds to 2 and -1.5 to -2"
        );
    }

    #[test]
    fn the_master_holds_the_mean_and_the_darks_noise() {
        let darks = [
            noisy("a", 1000, 4, 0),
            noisy("b", 1000, 4, 1),
            noisy("c", 1000, 4, 2),
        ];
        let master = combine(&darks).unwrap();
        assert_eq!(master.pixels.dim(), (64, 64));
        // Each pair differs by ±8 everywhere: a deviation of 8, so a dark's
        // noise of 8 / √2.
        let expected = 8.0 / std::f64::consts::SQRT_2;
        assert!(
            (master.noise_adu - expected).abs() < 0.05,
            "noise {} against {expected}",
            master.noise_adu
        );
    }

    #[test]
    fn the_noise_is_the_median_of_the_pairs_noises() {
        assert_eq!(median(&[1.0, 2.0, 9.0]), Some(2.0));
        assert_eq!(median(&[1.0, 2.0, 4.0, 9.0]), Some(3.0));
        assert_eq!(median(&[]), None);
    }

    #[test]
    fn darks_that_hold_no_noise_make_no_master() {
        let flat = || Array2::from_elem((8, 8), 1000);
        let err = combine(&[dark("a", flat()), dark("b", flat()), dark("c", flat())]).unwrap_err();
        assert!(err.contains("noise is 0 ADU"), "{err}");
    }

    #[test]
    fn darks_that_agree_report_their_settings() {
        let darks = [
            dark("a", Array2::zeros((2, 2))),
            dark("b", Array2::zeros((2, 2))),
        ];
        let agreed = agree(&darks, &EXPECTED).unwrap();
        assert_eq!(
            agreed,
            Agreed {
                gain: Some(30),
                offset: Some(10),
                readout_mode: Some(0)
            }
        );
    }

    #[test]
    fn a_dark_of_another_size_does_not_agree() {
        let darks = [dark("a", Array2::zeros((2, 3)))];
        let err = agree(&darks, &EXPECTED).unwrap_err();
        assert_eq!(
            err,
            "the dark a is 3 × 2 pixels, and the camera at binning 1 is 2 × 2"
        );
    }

    #[test]
    fn a_dark_at_another_binning_does_not_agree() {
        let mut other = dark("a", Array2::zeros((2, 2)));
        other.recorded.binning = Some("2x2".to_owned());
        let err = agree(&[other], &EXPECTED).unwrap_err();
        assert_eq!(
            err,
            "the dark a records binning 2x2, not the binning 1x1 it was taken at"
        );
    }

    #[test]
    fn a_dark_at_a_gain_other_than_the_guider_s_does_not_agree() {
        let mut other = dark("a", Array2::zeros((2, 2)));
        other.recorded.gain = Some(31);
        let err = agree(&[other], &EXPECTED).unwrap_err();
        assert_eq!(
            err,
            "the dark a records gain 31, where the darks of its master record gain 30"
        );
    }

    #[test]
    fn where_the_guider_sets_no_offset_the_darks_agree_on_the_first_s() {
        let expected = Expected {
            offset: None,
            ..EXPECTED
        };
        let first = dark("a", Array2::zeros((2, 2)));
        let mut second = dark("b", Array2::zeros((2, 2)));
        second.recorded.offset = Some(11);
        let err = agree(&[first.clone(), second], &expected).unwrap_err();
        assert_eq!(
            err,
            "the dark b records offset 11, where the darks of its master record offset 10"
        );
        let mut lacking = dark("c", Array2::zeros((2, 2)));
        lacking.recorded.offset = None;
        let err = agree(&[first, lacking], &expected).unwrap_err();
        assert_eq!(
            err,
            "the dark c records no offset, where the darks of its master record offset 10"
        );
    }

    #[test]
    fn a_dark_in_another_readout_mode_does_not_agree() {
        let first = dark("a", Array2::zeros((2, 2)));
        let mut second = dark("b", Array2::zeros((2, 2)));
        second.recorded.readout_mode = None;
        let err = agree(&[first, second], &EXPECTED).unwrap_err();
        assert_eq!(
            err,
            "the dark b records no readout mode, where the darks of its master record readout mode 0"
        );
    }

    #[test]
    fn a_camera_that_reports_no_gain_agrees_with_darks_that_record_none() {
        let expected = Expected {
            gain: None,
            offset: None,
            ..EXPECTED
        };
        let bare = || {
            let mut frame = dark("a", Array2::zeros((2, 2)));
            frame.recorded = Recorded {
                binning: Some("1x1".to_owned()),
                ..Recorded::default()
            };
            frame
        };
        let agreed = agree(&[bare(), bare()], &expected).unwrap();
        assert_eq!(
            agreed,
            Agreed {
                gain: None,
                offset: None,
                readout_mode: None
            }
        );
    }
}
