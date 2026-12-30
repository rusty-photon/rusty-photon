//! How bright a goal's target is (rp.md § The Sub Length).
//!
//! The highlight published for it says so, and the ones `rp` measured on
//! tonight's frames, read by the functions the provider reads them by
//! ([`CameraMode::read_peak`], [`TargetPeak`]).

use std::fmt;
use std::time::Duration;

use rp_exposure_model::{
    CameraMode, Electrons, ElectronsPerSecond, FramePeak, HighlightBasis, ModeKey, PeakReading,
    TargetPeak,
};

use super::live_sky::LightFrame;
use crate::exposure_model::PublishedHighlight;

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
    /// The publication's figure for the mosaic the target is a panel of.
    Mosaic(HighlightBasis),
}

impl From<HighlightBasis> for Source {
    fn from(basis: HighlightBasis) -> Self {
        match basis {
            HighlightBasis::Measured { at_least: true, .. } => Self::Clipped,
            HighlightBasis::Measured { frames, .. } => Self::Published { frames },
            HighlightBasis::Catalogue => Self::Catalogue,
        }
    }
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Published { frames } => write!(f, "measured on {frames} frames"),
            Self::Tonight { frames } => write!(f, "measured on {frames} of tonight's frames"),
            Self::Clipped => write!(f, "or more, since it clipped where it was measured"),
            Self::Faint => write!(f, "or less, since tonight's frames do not show it"),
            Self::Catalogue => write!(f, "estimated from the catalogue"),
            Self::Mosaic(basis) => write!(f, "the mosaic's, {}", Self::from(*basis)),
        }
    }
}

/// How many frames that say otherwise outvote one: the odd frame holds a
/// trail or a moment of cloud, and no more than a tenth of them do.
const OUTVOTES: usize = 9;

/// A sub in a camera mode, by what it asks of the mode's well.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WellSub {
    pub length: Duration,
    pub usable_well: Electrons,
}

impl WellSub {
    /// Whether one light fills at least as much of the well in this sub as
    /// in `other`. In one mode the longer sub does.
    #[must_use]
    pub fn fills_as_much_as(&self, other: &Self) -> bool {
        self.length.as_secs_f64() * other.usable_well.get()
            >= other.length.as_secs_f64() * self.usable_well.get()
    }
}

/// What a frame says of its target, read in the frame's own camera mode.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Look {
    Peak {
        reading: PeakReading,
        /// The sub it was read in.
        taken: WellSub,
    },
    NothingToMeasure,
}

/// What `frames` say of their target. `mode_of` gives the published mode of
/// a frame's settings; a frame in one that has none says nothing.
pub fn looks<'a>(
    frames: impl IntoIterator<Item = &'a LightFrame>,
    mode_of: impl Fn(&ModeKey) -> Option<CameraMode>,
) -> Vec<Look> {
    frames
        .into_iter()
        .filter_map(|frame| {
            let peak = match &frame.highlight.as_ref()? {
                FrameHighlight::Peak(peak) => peak,
                FrameHighlight::NothingToMeasure => return Some(Look::NothingToMeasure),
            };
            let mode = mode_of(&frame.mode)?;
            let taken = WellSub {
                length: frame.exposure,
                usable_well: mode.usable_well_e,
            };
            mode.read_peak(peak, frame.exposure)
                .inspect_err(|error| {
                    tracing::debug!(
                        document_id = frame.document_id.as_deref(),
                        %error,
                        "a frame's highlight gives no rate"
                    );
                })
                .ok()
                .map(|reading| Look::Peak { reading, taken })
        })
        .collect()
}

/// The shortest sub the target of `looks` clips, by the frames alone.
///
/// A frame that clipped rules out its sub and every longer one, whatever
/// rate the frames give: the rate is of a 5 × 5 median, which a core
/// sharper than that fills the pixels under before the median says so.
/// Only frames as long or longer that did not clip say otherwise, and
/// [`OUTVOTES`] of them outvote one.
#[must_use]
pub fn shortest_clipped(looks: &[Look]) -> Option<WellSub> {
    let (mut clipped, mut whole) = (Vec::new(), Vec::new());
    for look in looks {
        match look {
            Look::Peak {
                reading: PeakReading::Shown(shown),
                taken,
            } if shown.clipped => clipped.push(*taken),
            Look::Peak { taken, .. } => whole.push(*taken),
            Look::NothingToMeasure => {}
        }
    }
    clipped
        .iter()
        .copied()
        .filter(|sub| {
            let for_it = clipped.iter().filter(|c| sub.fills_as_much_as(c)).count();
            let against = whole.iter().filter(|w| w.fills_as_much_as(sub)).count();
            against < for_it.saturating_mul(OUTVOTES)
        })
        .reduce(|least, sub| {
            if sub.fills_as_much_as(&least) {
                least
            } else {
                sub
            }
        })
}

/// How bright the target of `looks` is, tonight's through a goal's filter at
/// its binning.
///
/// The figure is over the sky and does not depend on the camera mode, so
/// those of every mode stand together. The largest figure measured of the
/// target serves, whether `published` holds it or `looks` do, since what
/// sets two apart only makes one too small. A target that [`OUTVOTES`]
/// frames do not show for one that does is not shown: a trail is. Then
/// what a frame that does not show the target allows it. Then a `published` figure that is no
/// measurement of it: an estimate, or that of the mosaic it is a panel of,
/// whose brightest region may be on another panel. `None` when nothing says
/// so and no frame has looked.
#[must_use]
pub fn brightness(published: Option<&PublishedHighlight>, looks: &[Look]) -> Option<Brightness> {
    let mut shown = Vec::new();
    let mut faint: Option<ElectronsPerSecond> = None;
    let mut lost: usize = 0;
    let mut looked = false;
    for look in looks {
        match *look {
            Look::Peak {
                reading: PeakReading::Shown(peak),
                ..
            } => shown.push(peak),
            Look::Peak {
                reading: PeakReading::Lost { limit, .. },
                ..
            } => {
                lost = lost.saturating_add(1);
                faint = Some(faint.filter(|least| *least <= limit).unwrap_or(limit));
            }
            Look::NothingToMeasure => looked = true,
        }
    }
    if lost >= shown.len().saturating_mul(OUTVOTES) {
        shown.clear();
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
    let mut presumed = None;
    match published {
        Some(PublishedHighlight::OfTheMosaic(entry)) => {
            presumed = Some((entry.peak_e_per_s, Source::Mosaic(entry.basis)));
        }
        Some(PublishedHighlight::Own(entry)) => {
            let rate = entry.peak_e_per_s;
            if entry.basis == HighlightBasis::Catalogue {
                presumed = Some((rate, Source::Catalogue));
            } else if measured.is_none_or(|(tonight, _)| rate >= tonight) {
                measured = Some((rate, Source::from(entry.basis)));
            }
        }
        None => {}
    }
    measured
        .or_else(|| faint.map(|rate| (rate, Source::Faint)))
        .or(presumed)
        .map(|(rate, source)| Brightness::Peak { rate, source })
        .or_else(|| looked.then_some(Brightness::NothingToMeasure))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::time::Duration;

    use jiff::Timestamp;
    use rp_exposure_model::{Adu, TargetHighlight};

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

    fn of(published: Option<&TargetHighlight>, frames: &[LightFrame]) -> Option<Brightness> {
        let published = published.cloned().map(PublishedHighlight::Own);
        brightness(published.as_ref(), &looks(frames, |_| Some(camera_mode())))
    }

    fn found(published: Option<&TargetHighlight>, frames: &[LightFrame]) -> Option<(f64, Source)> {
        match of(published, frames)? {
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

    /// The mosaic's figure is 900 e⁻/s, its brightest panel's.
    #[test]
    fn a_mosaics_figure_bounds_a_panel_until_a_frame_of_its_own_says_one() {
        let looked = light(
            Timestamp::UNIX_EPOCH,
            Duration::from_secs(100),
            Some(FrameHighlight::NothingToMeasure),
        );
        for basis in [
            serde_json::json!({"basis": "measured", "frames": 40, "at_least": false}),
            serde_json::json!({"basis": "measured", "frames": 40, "at_least": true}),
            serde_json::json!({"basis": "catalogue"}),
        ] {
            let entry = published(900.0, basis);
            let mosaics = Source::Mosaic(entry.basis);
            let inherited = PublishedHighlight::OfTheMosaic(entry);
            let source = |frames: &[LightFrame]| {
                let found = brightness(Some(&inherited), &looks(frames, |_| Some(camera_mode())));
                match found.unwrap() {
                    Brightness::Peak { source, .. } => source,
                    Brightness::NothingToMeasure => panic!("the bound is gone"),
                }
            };
            assert_eq!(source(&[]), mosaics);
            assert_eq!(source(std::slice::from_ref(&looked)), mosaics);
            assert_eq!(source(&[frame(100, 1010.0)]), Source::Faint);
            assert_eq!(source(&[frame(100, 3000.0)]), Source::Tonight { frames: 1 });
        }
    }

    #[test]
    fn a_clipped_sub_rules_out_as_much_of_the_well_in_another_mode() {
        let sub = |length, well: f64| WellSub {
            length: Duration::from_secs(length),
            usable_well: well.try_into().unwrap(),
        };
        let clipped = PeakReading::Shown(rp_exposure_model::ShownPeak {
            peak: 100.0.try_into().unwrap(),
            proven: 60.0.try_into().unwrap(),
            clipped: true,
        });
        let taken = |taken| Look::Peak {
            reading: clipped,
            taken,
        };
        // Twice the well fills in twice the time.
        let found = shortest_clipped(&[taken(sub(300, 60_000.0)), taken(sub(200, 20_000.0))]);
        assert_eq!(found, Some(sub(300, 60_000.0)));
        let clipped = found.unwrap();
        assert!(sub(100, 20_000.0).fills_as_much_as(&clipped));
        assert!(!sub(99, 20_000.0).fills_as_much_as(&clipped));
        assert_eq!(shortest_clipped(&[Look::NothingToMeasure]), None);
    }

    #[test]
    fn nothing_is_known_until_a_frame_has_looked() {
        let says = |highlight| {
            let frame = light(Timestamp::UNIX_EPOCH, Duration::from_secs(100), highlight);
            of(None, &[frame])
        };
        assert_eq!(of(None, &[]), None);
        assert_eq!(says(None), None);
        assert_eq!(
            says(Some(FrameHighlight::NothingToMeasure)),
            Some(Brightness::NothingToMeasure)
        );
    }

    /// The same peak in ADU is twice the electrons in a mode of twice the
    /// gain.
    #[test]
    fn frames_of_every_mode_stand_together_each_read_in_its_own() {
        let in_mode = |gain, level| {
            let mut frame = frame(100, level);
            frame.mode.gain = Some(gain);
            frame
        };
        let mode_of = |key: &ModeKey| {
            let mut mode = camera_mode();
            match key.gain {
                Some(56) => Some(mode),
                Some(0) => {
                    mode.conversion_gain_e_per_adu = 1.0.try_into().unwrap();
                    Some(mode)
                }
                _ => None,
            }
        };
        let figure = |frames: &[LightFrame]| {
            let found = brightness(None, &looks(frames, mode_of))?;
            found.peak().map(rp_exposure_model::ElectronsPerSecond::get)
        };
        assert_eq!(figure(&[in_mode(0, 3000.0)]), Some(20.0));
        // Of a mode that is not published nothing is known.
        assert_eq!(figure(&[in_mode(7, 3000.0)]), None);
        // One frame of a rare mode does not outweigh the rest.
        let mut frames = vec![in_mode(56, 3000.0); 20];
        frames.push(in_mode(0, 9000.0));
        assert_eq!(figure(&frames), Some(10.0));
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
            (
                Source::Mosaic(HighlightBasis::Measured {
                    frames: 40,
                    at_least: false,
                }),
                "the mosaic's, measured on 40 frames",
            ),
            (
                Source::Mosaic(HighlightBasis::Catalogue),
                "the mosaic's, estimated from the catalogue",
            ),
        ] {
            assert_eq!(source.to_string(), text);
        }
    }
}
