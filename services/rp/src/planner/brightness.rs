//! How bright a goal's target is (rp.md § The Sub Length, How bright the
//! target is): by the highlight published for it and by the ones `rp`
//! measured on tonight's frames.

use std::fmt;

use rp_exposure_model::{Adu, CameraMode, ElectronsPerSecond, HighlightBasis, TargetHighlight};

use super::live_sky::LightFrame;

/// The share of tonight's peaks a target is taken to be as bright as, the
/// provider's own: seeing, focus and haze only dim a peak, and one frame
/// of many with a satellite on the core does not count.
const BRIGHT_END: f64 = 0.9;

/// What a measured frame says of its target's brightest region.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FrameHighlight {
    /// Its level as the frame holds it, bias and sky included, and whether
    /// the camera clips there.
    Peak { level: Adu, clipped: bool },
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
    /// Frames that all clipped it: it is at least that bright.
    Clipped,
    /// The publication's estimate from the catalogue.
    Catalogue,
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Published { frames } => write!(f, "measured on {frames} frames"),
            Self::Tonight { frames } => write!(f, "measured on {frames} of tonight's frames"),
            Self::Clipped => write!(f, "or more, since every frame measured clipped it"),
            Self::Catalogue => write!(f, "estimated from the catalogue"),
        }
    }
}

/// How bright the target of `frames` is, the goal's of tonight in `mode`.
///
/// `published` serves when it was measured, then what `frames` measured,
/// then the lower limit frames that clipped the target give, then the
/// `published` estimate. `None` when nothing says so and no frame has
/// looked.
#[must_use]
pub fn brightness<'a>(
    published: Option<&TargetHighlight>,
    frames: impl IntoIterator<Item = &'a LightFrame>,
    mode: &CameraMode,
) -> Option<Brightness> {
    let peak = |rate, source| Some(Brightness::Peak { rate, source });
    let published = published.map(|highlight| (highlight.peak_e_per_s, highlight.basis));
    if let Some((
        rate,
        HighlightBasis::Measured {
            frames,
            at_least: false,
        },
    )) = published
    {
        return peak(rate, Source::Published { frames });
    }
    let mut whole = Vec::new();
    let mut clipped = Vec::new();
    let mut looked = false;
    for frame in frames {
        match frame.highlight {
            Some(FrameHighlight::Peak { .. }) => match sighting(frame, mode) {
                Some((rate, true)) => clipped.push(rate),
                Some((rate, false)) => whole.push(rate),
                None => {}
            },
            Some(FrameHighlight::NothingToMeasure) => looked = true,
            None => {}
        }
    }
    if let Some(rate) = at_rank(&mut whole) {
        let frames = whole.len();
        return peak(rate, Source::Tonight { frames });
    }
    if let Some((rate, HighlightBasis::Measured { .. })) = published {
        clipped.push(rate);
    }
    if let Some(rate) = clipped
        .into_iter()
        .max_by(|a, b| a.get().total_cmp(&b.get()))
    {
        return peak(rate, Source::Clipped);
    }
    if let Some((rate, HighlightBasis::Catalogue)) = published {
        return peak(rate, Source::Catalogue);
    }
    looked.then_some(Brightness::NothingToMeasure)
}

/// What `frame` collected of its target's brightest region, and whether
/// that reached the end of the usable well of `mode`: then what fills the
/// well in it, its sky included, as the provider takes it. `None` for a
/// frame without a peak above its background.
fn sighting(frame: &LightFrame, mode: &CameraMode) -> Option<(ElectronsPerSecond, bool)> {
    let Some(FrameHighlight::Peak { level, clipped }) = frame.highlight else {
        return None;
    };
    let well_end = mode.saturation_level().ok()?;
    let clipped = clipped || level >= well_end;
    let above = if clipped {
        well_end.get() - mode.bias_adu.get()
    } else {
        level.get() - frame.background?.get()
    };
    let electrons = mode
        .conversion_gain_e_per_adu
        .electrons(Adu::try_from(above).ok()?)
        .ok()?
        .get();
    let rate = ElectronsPerSecond::try_from(electrons / frame.exposure.as_secs_f64()).ok()?;
    (rate.get() > 0.0).then_some((rate, clipped))
}

/// The peak at the nearest rank to [`BRIGHT_END`] of `peaks`.
fn at_rank(peaks: &mut [ElectronsPerSecond]) -> Option<ElectronsPerSecond> {
    peaks.sort_by(|a, b| a.get().total_cmp(&b.get()));
    let total = f64::from(u32::try_from(peaks.len()).unwrap_or(u32::MAX));
    (1_u32..)
        .zip(peaks.iter())
        .find(|(rank, _)| f64::from(*rank) >= BRIGHT_END * total)
        .map(|(_, peak)| *peak)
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
        light(
            Timestamp::UNIX_EPOCH,
            Duration::from_secs(secs),
            Some(FrameHighlight::Peak {
                level: Adu::try_from(level).unwrap(),
                clipped: false,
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
    fn a_published_measurement_goes_before_tonights_frames() {
        let measured = serde_json::json!({"basis": "measured", "frames": 40, "at_least": false});
        let published = published(129.0, measured);
        assert_eq!(
            found(Some(&published), &[frame(100, 3000.0)]),
            Some((129.0, Source::Published { frames: 40 }))
        );
    }

    #[test]
    fn tonights_frames_go_before_an_estimate_and_a_lower_limit() {
        // 2000 ADU over the background at half an electron each, in 100 s.
        let tonight = Some((10.0, Source::Tonight { frames: 1 }));
        for basis in [
            serde_json::json!({"basis": "catalogue"}),
            serde_json::json!({"basis": "measured", "frames": 3, "at_least": true}),
        ] {
            let published = published(900.0, basis);
            assert_eq!(found(Some(&published), &[frame(100, 3000.0)]), tonight);
        }
        assert_eq!(found(None, &[frame(100, 3000.0)]), tonight);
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
    fn a_frame_that_reached_the_well_counts_only_when_all_did() {
        // The well of 21900 e⁻ ends at 44300 ADU.
        let full = frame(100, 44_300.0);
        assert_eq!(
            found(None, &[full.clone(), frame(100, 3000.0)]),
            Some((10.0, Source::Tonight { frames: 1 }))
        );
        assert_eq!(
            found(None, &[full.clone(), frame(50, 50_000.0)]),
            Some((438.0, Source::Clipped))
        );
        let limit = serde_json::json!({"basis": "measured", "frames": 3, "at_least": true});
        let published = published(300.0, limit);
        assert_eq!(
            found(Some(&published), &[full]),
            Some((300.0, Source::Clipped))
        );
    }

    #[test]
    fn a_frame_at_the_cameras_clip_level_reached_the_well_whatever_the_table_says() {
        let mut clipped = frame(100, 3000.0);
        clipped.highlight = Some(FrameHighlight::Peak {
            level: Adu::try_from(3000.0).unwrap(),
            clipped: true,
        });
        assert_eq!(found(None, &[clipped]), Some((219.0, Source::Clipped)));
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
        // A peak no brighter than the background is no peak.
        assert_eq!(brightness(None, &[frame(100, 1000.0)], &mode), None);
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
                "or more, since every frame measured clipped it",
            ),
            (Source::Catalogue, "estimated from the catalogue"),
        ] {
            assert_eq!(source.to_string(), text);
        }
    }
}
