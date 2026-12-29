//! How bright a goal's target is (rp.md § The Sub Length).
//!
//! The highlight published for it says so, and the ones `rp` measured on
//! tonight's frames, read by the functions the provider reads them by
//! ([`CameraMode::read_peak`], [`TargetPeak`]).

use std::fmt;

use rp_exposure_model::{
    CameraMode, ElectronsPerSecond, FramePeak, HighlightBasis, PeakReading, TargetHighlight,
    TargetPeak,
};

use super::live_sky::LightFrame;

/// What a measured frame says of its target's brightest region.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FrameHighlight {
    /// The peak it holds of it.
    Peak(FramePeak),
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
    let mut shown = Vec::new();
    let mut faint: Option<ElectronsPerSecond> = None;
    let mut looked = false;
    for frame in frames {
        let peak = match &frame.highlight {
            Some(FrameHighlight::Peak(peak)) => peak,
            Some(FrameHighlight::NothingToMeasure) => {
                looked = true;
                continue;
            }
            None => continue,
        };
        match mode.read_peak(peak, frame.exposure) {
            Ok(PeakReading::Shown(peak)) => shown.push(peak),
            Ok(PeakReading::Lost { limit, .. }) => {
                faint = Some(faint.filter(|least| *least <= limit).unwrap_or(limit));
            }
            Err(error) => tracing::debug!(
                document_id = frame.document_id.as_deref(),
                %error,
                "a frame's highlight gives no rate"
            ),
        }
    }
    let mut measured = TargetPeak::of(&shown).map(|peak| {
        let source = if peak.at_least {
            Source::Clipped
        } else {
            let frames = shown.iter().filter(|shown| peak.rests_on(shown)).count();
            Source::Tonight { frames }
        };
        (peak.rate, source)
    });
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

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::time::Duration;

    use jiff::Timestamp;
    use rp_exposure_model::Adu;

    use super::*;
    use crate::planner::live_sky::tests::light;
    use crate::planner::moon_cost::tests::camera_mode;

    /// A frame of `secs` whose peak stands at `level` ADU. The mode has a
    /// bias of 500 ADU, half an electron an ADU and a well of 21900 e⁻, and
    /// the frame's background is 1000 ADU.
    fn frame(secs: u64, level: f64) -> LightFrame {
        light(
            Timestamp::UNIX_EPOCH,
            Duration::from_secs(secs),
            Some(FrameHighlight::Peak(FramePeak {
                background: Adu::try_from(1000.0).unwrap(),
                peak: Adu::try_from(level).unwrap(),
                footprint_pixels: 1000,
                has_full_pixels: false,
                clip_level: None,
            })),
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
    fn frames_that_clipped_say_the_target_is_at_least_so_bright() {
        // The well of 21900 e⁻ ends at 44300 ADU.
        assert_eq!(
            found(None, &[frame(100, 44_300.0)]),
            Some((219.0, Source::Clipped))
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
