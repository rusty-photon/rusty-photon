//! How bright a goal's target is (rp.md § The Sub Length).
//!
//! The highlight published for it says so, and the ones `rp` measured on
//! tonight's frames, which are read as the provider reads them
//! (docs/services/exposure-model.md § Target highlights, Measured).

use std::fmt;

use rp_exposure_model::{Adu, CameraMode, ElectronsPerSecond, HighlightBasis, TargetHighlight};

use super::live_sky::LightFrame;

/// The share of tonight's peaks a target is taken to be as bright as:
/// seeing, focus and haze only dim a peak, and one frame of many with a
/// satellite on the core does not count.
const BRIGHT_END: f64 = 0.9;

/// The share of the well a clipped peak fills.
const CLIPPED_FILL: f64 = 0.95;

/// The share of it a peak fills whose core, narrower than the window the
/// peak is the median of, is what filled pixels are.
const CORE_FILL: f64 = 0.5;

/// How many times over the noise's own largest median a peak must stand.
const CLEAR_OF_NOISE: f64 = 2.0;

/// The noise of a 5 × 5 median, in a pixel's.
const MEDIAN_NOISE: f64 = 0.25;

/// What a measured frame says of its target's brightest region.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FrameHighlight {
    /// The largest 5 × 5 median of the target's footprint, bias and sky
    /// included.
    Peak {
        level: Adu,
        footprint_pixels: u32,
        /// Whether the footprint holds pixels past the usable well.
        full_pixels: bool,
        /// Where the camera clips.
        clip_level: Option<Adu>,
    },
    /// There is no region to look for: the target has no catalogue object,
    /// or the catalogue no size of it.
    NothingToMeasure,
}

/// How bright a target's brightest region is over its sky.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Brightness {
    /// What one output pixel collects of it.
    Peak {
        rate: ElectronsPerSecond,
        source: Source,
    },
    /// A frame was measured and there was nothing to look for, so nothing
    /// but the ladder limits a sub.
    NothingToMeasure,
}

impl Brightness {
    #[must_use]
    pub const fn peak(&self) -> Option<ElectronsPerSecond> {
        match self {
            Self::Peak { rate, .. } => Some(*rate),
            Self::NothingToMeasure => None,
        }
    }
}

/// What says how bright a target is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// The publication, from so many of the target's frames.
    Published { frames: u32 },
    /// So many of tonight's frames.
    Tonight { frames: usize },
    /// Frames that clipped it: it is at least that bright.
    Clipped,
    /// Frames of tonight it is lost in the noise of: it is at most that
    /// bright.
    Faint,
    /// The publication's estimate from the catalogue.
    Catalogue,
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Published { frames } => write!(f, "measured on {frames} frames"),
            Self::Tonight { frames } => write!(f, "measured on {frames} of tonight's frames"),
            Self::Clipped => write!(f, "or more, since it clipped where it was measured"),
            Self::Faint => write!(f, "or less, since tonight's frames do not show it"),
            Self::Catalogue => write!(f, "estimated from the catalogue"),
        }
    }
}

/// How bright the target of `frames` is, the goal's of tonight in `mode`.
///
/// The largest figure measured serves, whether `published` holds it or
/// `frames` do, since what sets two apart only makes one too small. Then
/// what a frame that does not show the target allows it, then the
/// `published` estimate. `None` when nothing says so and no frame has
/// looked.
#[must_use]
pub fn brightness<'a>(
    published: Option<&TargetHighlight>,
    frames: impl IntoIterator<Item = &'a LightFrame>,
    mode: &CameraMode,
) -> Option<Brightness> {
    let mut seen = Vec::new();
    let mut faint = None;
    let mut looked = false;
    for frame in frames {
        looked |= frame.highlight == Some(FrameHighlight::NothingToMeasure);
        match look(frame, mode) {
            Some(Look::Seen(sighting)) => seen.push(sighting),
            Some(Look::Lost(limit)) => {
                faint = Some(faint.map_or(limit, |least| smaller(least, limit)));
            }
            None => {}
        }
    }
    let mut measured = combined(&seen);
    let mut estimate = None;
    if let Some(highlight) = published {
        let rate = highlight.peak_e_per_s;
        let source = match highlight.basis {
            HighlightBasis::Measured { at_least: true, .. } => Source::Clipped,
            HighlightBasis::Measured { frames, .. } => Source::Published { frames },
            HighlightBasis::Catalogue => Source::Catalogue,
        };
        if source == Source::Catalogue {
            estimate = Some((rate, source));
        } else if measured.is_none_or(|(tonight, _)| rate >= tonight) {
            measured = Some((rate, source));
        }
    }
    measured
        .or_else(|| faint.map(|rate| (rate, Source::Faint)))
        .or(estimate)
        .map(|(rate, source)| Brightness::Peak { rate, source })
        .or_else(|| looked.then_some(Brightness::NothingToMeasure))
}

/// What a frame with a peak says.
enum Look {
    Seen(Sighting),
    /// The peak is no clearer than noise: the target collects less than
    /// this.
    Lost(ElectronsPerSecond),
}

/// A target's peak on one frame.
#[derive(Debug, Clone, Copy)]
struct Sighting {
    /// Its rate; of a clipped one, what fills the well in the frame, its
    /// sky included, so that the same sub is seen to clip.
    peak: ElectronsPerSecond,
    /// What the target collects at the least, whatever the sky's part.
    proven: ElectronsPerSecond,
    clipped: bool,
}

fn look(frame: &LightFrame, mode: &CameraMode) -> Option<Look> {
    let Some(FrameHighlight::Peak {
        level,
        footprint_pixels,
        full_pixels,
        clip_level,
    }) = frame.highlight
    else {
        return None;
    };
    let background = frame.background?.get();
    let bias = mode.bias_adu.get();
    let gain = mode.conversion_gain_e_per_adu.get();
    let rate =
        |adu: f64| ElectronsPerSecond::try_from(adu * gain / frame.exposure.as_secs_f64()).ok();
    let well_end = mode.saturation_level().ok()?.get();
    let end = clip_level.map_or(well_end, |clip| clip.get().min(well_end));
    let fill = (level.get() - bias) / (end - bias);
    let clipped = fill >= CLIPPED_FILL || (full_pixels && fill >= CORE_FILL);
    let above = level.get().min(well_end) - background;
    let clear = CLEAR_OF_NOISE * noise_peak(mode, background, footprint_pixels) / gain;
    if above < clear {
        return rate(clear).map(Look::Lost);
    }
    let proven = rate(above)?;
    let peak = if clipped {
        rate(well_end - bias)?
    } else {
        proven
    };
    Some(Look::Seen(Sighting {
        peak,
        proven,
        clipped,
    }))
}

/// What noise alone gives the largest 5 × 5 median over `pixels` of a frame
/// in `mode` with this `background`, in electrons over it: the extreme of
/// as many normal values.
fn noise_peak(mode: &CameraMode, background: f64, pixels: u32) -> f64 {
    let sky = (background - mode.bias_adu.get()).max(0.0) * mode.conversion_gain_e_per_adu.get();
    let read_noise = mode.read_noise_e.get();
    let variance = read_noise.mul_add(read_noise, sky);
    MEDIAN_NOISE * variance.sqrt() * (2.0 * f64::from(pixels.max(2)).ln()).sqrt()
}

/// What `seen` stand for: the bright end of the frames that did not clip,
/// unless that rank falls among the clipped ones once those that prove the
/// target brighter are counted with them.
fn combined(seen: &[Sighting]) -> Option<(ElectronsPerSecond, Source)> {
    let mut whole: Vec<ElectronsPerSecond> = seen
        .iter()
        .filter(|sighting| !sighting.clipped)
        .map(|sighting| sighting.peak)
        .collect();
    let peak = at_rank(&mut whole);
    let brighter: Vec<ElectronsPerSecond> = seen
        .iter()
        .filter(|sighting| sighting.clipped && peak.is_none_or(|peak| sighting.proven > peak))
        .map(|sighting| sighting.peak)
        .collect();
    let all = whole.len().saturating_add(brighter.len());
    if count(whole.len()) < BRIGHT_END * count(all) {
        let limit = brighter.into_iter().reduce(larger)?;
        return Some((limit, Source::Clipped));
    }
    let frames = whole.len();
    peak.map(|peak| (peak, Source::Tonight { frames }))
}

/// The peak at the nearest rank to [`BRIGHT_END`] of `peaks`.
fn at_rank(peaks: &mut [ElectronsPerSecond]) -> Option<ElectronsPerSecond> {
    peaks.sort_by(|a, b| a.get().total_cmp(&b.get()));
    let total = count(peaks.len());
    (1_u32..)
        .zip(peaks.iter())
        .find(|(rank, _)| f64::from(*rank) >= BRIGHT_END * total)
        .map(|(_, peak)| *peak)
}

fn count(frames: usize) -> f64 {
    f64::from(u32::try_from(frames).unwrap_or(u32::MAX))
}

fn larger(a: ElectronsPerSecond, b: ElectronsPerSecond) -> ElectronsPerSecond {
    if b > a {
        b
    } else {
        a
    }
}

fn smaller(a: ElectronsPerSecond, b: ElectronsPerSecond) -> ElectronsPerSecond {
    if b < a {
        b
    } else {
        a
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::time::Duration;

    use jiff::Timestamp;

    use super::*;
    use crate::planner::live_sky::tests::light;
    use crate::planner::moon_cost::tests::camera_mode;

    /// A frame of `secs` whose peak stands at `level` ADU. The mode has a
    /// bias of 500 ADU, half an electron an ADU and a well of 21900 e⁻, and
    /// the frame's background is 1000 ADU.
    fn frame(secs: u64, level: f64) -> LightFrame {
        with(secs, level, false, None)
    }

    fn with(secs: u64, level: f64, full_pixels: bool, clip_level: Option<f64>) -> LightFrame {
        light(
            Timestamp::UNIX_EPOCH,
            Duration::from_secs(secs),
            Some(FrameHighlight::Peak {
                level: Adu::try_from(level).unwrap(),
                footprint_pixels: 1000,
                full_pixels,
                clip_level: clip_level.map(|clip| Adu::try_from(clip).unwrap()),
            }),
        )
    }

    fn published(peak: f64, basis: serde_json::Value) -> TargetHighlight {
        let mut entry = serde_json::json!({
            "unique_id": "cam-1", "target": "m31", "filter": "L", "readout_mode": "High Gain",
            "gain": 56, "offset": 30, "binning": "1x1", "peak_e_per_s": peak
        });
        entry
            .as_object_mut()
            .unwrap()
            .extend(basis.as_object().unwrap().clone());
        serde_json::from_value(entry).unwrap()
    }

    fn found(published: Option<&TargetHighlight>, frames: &[LightFrame]) -> Option<(f64, Source)> {
        match brightness(published, frames, &camera_mode())? {
            Brightness::Peak { rate, source } => Some((rate.get(), source)),
            Brightness::NothingToMeasure => None,
        }
    }

    #[test]
    fn the_largest_measurement_serves_whoever_made_it() {
        // 2000 ADU over the background at half an electron each, in 100 s.
        let tonight = [frame(100, 3000.0)];
        let measured =
            |at_least| serde_json::json!({"basis": "measured", "frames": 40, "at_least": at_least});
        for (peak, at_least, taken) in [
            (129.0, false, (129.0, Source::Published { frames: 40 })),
            (129.0, true, (129.0, Source::Clipped)),
            (9.0, false, (10.0, Source::Tonight { frames: 1 })),
            (9.0, true, (10.0, Source::Tonight { frames: 1 })),
        ] {
            let published = published(peak, measured(at_least));
            assert_eq!(found(Some(&published), &tonight), Some(taken));
        }
        assert_eq!(
            found(None, &tonight),
            Some((10.0, Source::Tonight { frames: 1 }))
        );
    }

    #[test]
    fn a_measurement_of_tonight_goes_before_an_estimate() {
        let published = published(900.0, serde_json::json!({"basis": "catalogue"}));
        assert_eq!(
            found(Some(&published), &[frame(100, 3000.0)]),
            Some((10.0, Source::Tonight { frames: 1 }))
        );
        // A frame that does not show the target says it is no 900 e⁻/s.
        let (rate, source) = found(Some(&published), &[frame(100, 1010.0)]).unwrap();
        assert!(rate < 1.0, "{rate}");
        assert_eq!(source, Source::Faint);
    }

    #[test]
    fn a_target_lost_in_the_noise_is_no_brighter_than_the_quietest_frame_allows() {
        // 251.7 e⁻ of variance give the largest of 1000 medians 14.7 e⁻.
        let (rate, source) = found(
            None,
            &[frame(100, 1050.0), frame(300, 1000.0), frame(1, 990.0)],
        )
        .unwrap();
        assert!((rate - 29.5 / 300.0).abs() < 1e-3, "{rate}");
        assert_eq!(source, Source::Faint);
        // 100 ADU, 50 e⁻, are clear of it.
        assert_eq!(
            found(None, &[frame(100, 1100.0), frame(300, 1000.0)]),
            Some((0.5, Source::Tonight { frames: 1 }))
        );
    }

    #[test]
    fn of_many_frames_the_bright_end_counts_and_not_the_brightest() {
        let frames: Vec<LightFrame> = (1..=10_u32)
            .map(|step| frame(100, f64::from(step).mul_add(200.0, 1000.0)))
            .collect();
        assert_eq!(
            found(None, &frames),
            Some((9.0, Source::Tonight { frames: 10 }))
        );
    }

    #[test]
    fn a_clipped_frame_counts_when_it_proves_the_target_brighter() {
        // The well of 21900 e⁻ ends at 44300 ADU, 250 e⁻ of it the sky's.
        let limit = |rate| Some((rate, Source::Clipped));
        assert_eq!(found(None, &[frame(100, 44_300.0)]), limit(219.0));
        assert_eq!(
            found(None, &[frame(100, 44_300.0), frame(50, 50_000.0)]),
            limit(438.0)
        );
        // The other frame was dimmed by haze.
        assert_eq!(
            found(None, &[frame(100, 44_300.0), frame(100, 3000.0)]),
            limit(219.0)
        );
        // 300 e⁻/s in 20 s, which 100 s could not hold.
        assert_eq!(
            found(None, &[frame(100, 44_300.0), frame(20, 13_000.0)]),
            Some((300.0, Source::Tonight { frames: 1 }))
        );
        // One of many is a satellite's.
        let mut frames = vec![frame(100, 3000.0); 9];
        frames.push(frame(100, 44_300.0));
        assert_eq!(
            found(None, &frames),
            Some((10.0, Source::Tonight { frames: 9 }))
        );
    }

    #[test]
    fn a_peak_near_the_end_of_the_well_or_with_a_full_core_is_clipped() {
        // 95 % of the well stand at 42110 ADU and half of it at 22400.
        for (level, full_pixels, clip_level, clipped) in [
            (42_200.0, false, None, true),
            (42_000.0, false, None, false),
            (22_500.0, true, None, true),
            (22_300.0, true, None, false),
            (30_000.0, false, Some(30_000.0), true),
            (30_000.0, false, Some(65_535.0), false),
        ] {
            let (_, source) = found(None, &[with(100, level, full_pixels, clip_level)]).unwrap();
            assert_eq!(source == Source::Clipped, clipped, "{level}");
        }
    }

    #[test]
    fn an_estimate_stands_while_no_frame_measured_a_peak() {
        let published = published(900.0, serde_json::json!({"basis": "catalogue"}));
        let looked = light(
            Timestamp::UNIX_EPOCH,
            Duration::from_secs(100),
            Some(FrameHighlight::NothingToMeasure),
        );
        assert_eq!(
            found(Some(&published), &[looked]),
            Some((900.0, Source::Catalogue))
        );
    }

    #[test]
    fn nothing_is_known_until_a_frame_has_looked() {
        let mode = camera_mode();
        let says = |highlight| {
            let frame = light(Timestamp::UNIX_EPOCH, Duration::from_secs(100), highlight);
            brightness(None, &[frame], &mode)
        };
        assert_eq!(brightness(None, &[], &mode), None);
        assert_eq!(says(None), None);
        assert_eq!(
            says(Some(FrameHighlight::NothingToMeasure)),
            Some(Brightness::NothingToMeasure)
        );
    }

    #[test]
    fn each_source_reads_as_a_phrase() {
        for (source, text) in [
            (Source::Published { frames: 40 }, "measured on 40 frames"),
            (
                Source::Tonight { frames: 2 },
                "measured on 2 of tonight's frames",
            ),
            (
                Source::Clipped,
                "or more, since it clipped where it was measured",
            ),
            (
                Source::Faint,
                "or less, since tonight's frames do not show it",
            ),
            (Source::Catalogue, "estimated from the catalogue"),
        ] {
            assert_eq!(source.to_string(), text);
        }
    }
}
