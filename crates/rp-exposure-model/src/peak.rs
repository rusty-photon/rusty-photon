//! How bright a target is, from what `rp` measured of it on its frames
//! (docs/crates/rp-exposure-model.md § The target's peak).
//!
//! [`PeakRecord::complete`] says whether a frame's record measures the
//! target, [`CameraMode::read_peak`] what it says of it, and
//! [`TargetPeak::of`] what several frames say together.

use std::collections::HashMap;
use std::hash::Hash;
use std::time::Duration;

use crate::model::CameraMode;
use crate::units::{Adu, ElectronsPerSecond, UnitError};

/// The part of a target's frames, brightest first, that a good frame is
/// among: seeing, focus and haze only dim a peak.
const BRIGHT_END: f64 = 0.9;

/// The noise of a 5 × 5 median, over that of one pixel.
const MEDIAN_NOISE: f64 = 0.25;
/// How far above what noise alone gives the largest median a peak stands
/// to be the target's: it is then no more than twice too bright.
const CLEAR_OF_NOISE: f64 = 2.0;

/// How many times the usual half-flux radius of its target's frames like it
/// a frame's is when its stars are trailed: under 2 on sharp frames, over 3.8
/// on trailed ones.
const TRAILED: f64 = 3.0;

/// How much of the well a clipped peak fills at the least: where pixels fill
/// before the converter does, each stops at a level of its own, up to a
/// twentieth short.
const CLIPPED_FILL: f64 = 0.95;
/// How much of it a peak fills whose own core is what clips.
const CORE_FILL: f64 = 0.5;

/// What a frame's `image_analysis` records of its target, each field `None`
/// where the record has none.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PeakRecord {
    pub background: Option<Adu>,
    /// The largest 5 × 5 median of the target's footprint, bias and sky
    /// included.
    pub peak: Option<Adu>,
    /// How many pixels the peak is the largest over.
    pub footprint_pixels: Option<u32>,
    /// `None` when no star could be left out of the peak.
    pub star_radius_px: Option<f64>,
    /// Whether its stars are trailed, as [`trailed`] says.
    pub trailed: bool,
    /// Whether a plate solver found the frame's solution; `None` when none
    /// has looked at it.
    pub solved: Option<bool>,
    /// The pixels past the usable well.
    pub pixels_at_usable_well: Option<u32>,
    /// Where the camera clips.
    pub clip_level: Option<Adu>,
}

/// Why a frame's record measures no peak of its target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum NoPeak {
    #[error("rp measured no target highlight")]
    NotMeasured,
    #[error("no star could be told from its target, so its highlight may be a star's")]
    PerhapsAStar,
    #[error("its stars are trailed, so its highlight may be a star's")]
    Trailed,
    #[error("the plate solver found no solution of it, so its highlight may not be its target's")]
    Unsolved,
    #[error("rp measured no background")]
    NoBackground,
}

impl PeakRecord {
    /// Why nothing the frame shows can be taken for its target, however much
    /// of it was measured; `None` for a good frame.
    #[must_use]
    pub fn spoilt(&self) -> Option<NoPeak> {
        if self.star_radius_px.is_none() {
            Some(NoPeak::PerhapsAStar)
        } else if self.trailed {
            Some(NoPeak::Trailed)
        } else {
            (self.solved == Some(false)).then_some(NoPeak::Unsolved)
        }
    }

    /// The peak the record measures.
    ///
    /// # Errors
    ///
    /// [`NoPeak`] when it measures none.
    pub fn complete(self) -> Result<FramePeak, NoPeak> {
        let (Some(peak), Some(footprint_pixels)) = (self.peak, self.footprint_pixels) else {
            return Err(NoPeak::NotMeasured);
        };
        if let Some(reason) = self.spoilt() {
            return Err(reason);
        }
        Ok(FramePeak {
            background: self.background.ok_or(NoPeak::NoBackground)?,
            peak,
            footprint_pixels,
            has_full_pixels: self.pixels_at_usable_well.is_some_and(|full| full > 0),
            clip_level: self.clip_level,
        })
    }
}

/// Which of `frames` have trailed stars.
///
/// Each is given with what it is like, its target, filter, binning and
/// exposure, and the median half-flux radius of its detections. A frame
/// alone of its kind is not known to be trailed. Its radius by itself does
/// not say: the patches of a bright nebula are as wide as short trails.
#[must_use]
pub fn trailed<K: Eq + Hash>(frames: &[(K, Option<f64>)]) -> Vec<bool> {
    let mut radii: HashMap<&K, Vec<f64>> = HashMap::new();
    for (like, hfr) in frames {
        radii.entry(like).or_default().extend(hfr);
    }
    let usual: HashMap<&K, f64> = radii
        .into_iter()
        .filter_map(|(like, mut radii)| {
            radii.sort_by(f64::total_cmp);
            // Of two, the sharper one.
            let middle = radii.len().checked_sub(1)? / 2;
            Some((like, *radii.get(middle)?))
        })
        .collect();
    frames
        .iter()
        .map(|(like, hfr)| {
            hfr.zip(usual.get(like).copied())
                .is_some_and(|(hfr, usual)| hfr > TRAILED * usual)
        })
        .collect()
}

/// A target's peak as a frame holds it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FramePeak {
    pub background: Adu,
    pub peak: Adu,
    pub footprint_pixels: u32,
    /// Whether the footprint holds pixels past the usable well.
    pub has_full_pixels: bool,
    pub clip_level: Option<Adu>,
}

/// What a frame's peak says of the target.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PeakReading {
    /// The frame shows the target.
    Shown(ShownPeak),
    /// The peak is no clearer than the frame's noise.
    Lost {
        /// The least the frame would show: the target collects no more.
        limit: ElectronsPerSecond,
        /// Whether the peak stands above the background at all.
        above_background: bool,
    },
}

/// A target's brightest region on one frame, over its sky.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShownPeak {
    /// What it collects. Of a clipped one, what fills the well in the
    /// frame, the sky included: the same sub is then seen to clip whatever
    /// its sky.
    pub peak: ElectronsPerSecond,
    /// What it collects at the least, whatever the sky's part of the peak:
    /// the peak itself when it is not clipped.
    pub proven: ElectronsPerSecond,
    /// Whether the target reached the end of what the mode records.
    pub clipped: bool,
}

impl CameraMode {
    /// What `frame`, an exposure in this mode, says of its target.
    ///
    /// # Errors
    ///
    /// [`UnitError`] for figures no rate comes of, as for an exposure of no
    /// length.
    pub fn read_peak(
        &self,
        frame: &FramePeak,
        exposure: Duration,
    ) -> Result<PeakReading, UnitError> {
        let bias = self.bias_adu.get();
        let background = frame.background.get();
        let well_end = self.saturation_level()?.get();
        let end = frame
            .clip_level
            .map_or(well_end, |clip| clip.get().min(well_end));
        let above = frame.peak.get().min(well_end) - background;
        let clear = CLEAR_OF_NOISE * self.noise_peak(frame.background, frame.footprint_pixels);
        if above <= 0.0 || above * self.conversion_gain_e_per_adu.get() < clear {
            return Ok(PeakReading::Lost {
                limit: ElectronsPerSecond::try_from(clear / exposure.as_secs_f64())?,
                above_background: above > 0.0,
            });
        }
        let fill = (frame.peak.get() - bias) / (end - bias);
        let clipped = fill >= CLIPPED_FILL || (frame.has_full_pixels && fill >= CORE_FILL);
        let proven = self.rate_of(above, exposure)?;
        let peak = if clipped {
            self.rate_of(well_end - bias, exposure)?
        } else {
            proven
        };
        Ok(PeakReading::Shown(ShownPeak {
            peak,
            proven,
            clipped,
        }))
    }

    /// What noise alone gives the largest 5 × 5 median over `pixels` of a
    /// frame with this `background`, in electrons over it: the extreme of
    /// as many normal values.
    fn noise_peak(&self, background: Adu, pixels: u32) -> f64 {
        let sky = (background.get() - self.bias_adu.get()).max(0.0);
        let read_noise = self.read_noise_e.get();
        let variance = sky.mul_add(
            self.conversion_gain_e_per_adu.get(),
            read_noise * read_noise,
        );
        MEDIAN_NOISE * variance.sqrt() * (2.0 * f64::from(pixels.max(2)).ln()).sqrt()
    }

    /// `adu` above the bias or the sky, collected in `exposure`.
    fn rate_of(&self, adu: f64, exposure: Duration) -> Result<ElectronsPerSecond, UnitError> {
        let electrons = self
            .conversion_gain_e_per_adu
            .electrons(Adu::try_from(adu)?)?;
        ElectronsPerSecond::try_from(electrons.get() / exposure.as_secs_f64())
    }
}

/// How bright the frames that show a target say it is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TargetPeak {
    pub rate: ElectronsPerSecond,
    /// Whether the target clipped in the frames the figure rests on, so
    /// that it is at least this bright.
    pub at_least: bool,
    /// The bright end of the frames that did not clip.
    whole: Option<ElectronsPerSecond>,
}

impl TargetPeak {
    /// What `shown`, all of one target, filter and camera mode, stand for;
    /// `None` when there is none.
    ///
    /// It is the bright end of the frames that did not clip, unless that
    /// rank falls among the clipped ones once those that prove the target
    /// brighter are counted with them.
    #[must_use]
    pub fn of(shown: &[ShownPeak]) -> Option<Self> {
        let mut peaks: Vec<ElectronsPerSecond> = shown
            .iter()
            .filter(|shown| !shown.clipped)
            .map(|shown| shown.peak)
            .collect();
        peaks.sort_by(|a, b| a.get().total_cmp(&b.get()));
        let whole = at_rank(&peaks, BRIGHT_END);
        let brighter = || shown.iter().filter(|shown| proves_more(shown, whole));
        let all = peaks.len().saturating_add(brighter().count());
        let at_least = count(peaks.len()) < BRIGHT_END * count(all);
        let rate = if at_least {
            brighter()
                .map(|shown| shown.peak)
                .max_by(|a, b| a.get().total_cmp(&b.get()))?
        } else {
            whole?
        };
        Some(Self {
            rate,
            at_least,
            whole,
        })
    }

    /// Whether the figure rests on `shown`, one of the frames it is of.
    #[must_use]
    pub fn rests_on(&self, shown: &ShownPeak) -> bool {
        if self.at_least {
            proves_more(shown, self.whole)
        } else {
            !shown.clipped
        }
    }
}

/// Whether `shown` clipped and proves the target brighter than `whole`.
fn proves_more(shown: &ShownPeak, whole: Option<ElectronsPerSecond>) -> bool {
    shown.clipped && whole.is_none_or(|whole| shown.proven > whole)
}

/// The value of `sorted` at the nearest rank to `share` of it.
fn at_rank(sorted: &[ElectronsPerSecond], share: f64) -> Option<ElectronsPerSecond> {
    let total = count(sorted.len());
    (1_u32..)
        .zip(sorted)
        .find(|(rank, _)| f64::from(*rank) >= share * total)
        .map(|(_, value)| *value)
}

fn count(items: usize) -> f64 {
    f64::from(u32::try_from(items).unwrap_or(u32::MAX))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    /// A bias of 500 ADU, half an electron an ADU, 1.3 e⁻ of read noise and
    /// a well of 21900 e⁻, which ends at 44300 ADU.
    fn mode() -> CameraMode {
        serde_json::from_value(serde_json::json!({
            "unique_id": "cam-1", "driver_version": "0.1.0", "binning": "1x1",
            "bias_adu": 500.0, "conversion_gain_e_per_adu": 0.5,
            "read_noise_e": 1.3, "usable_well_e": 21900.0,
            "measured_at": "2026-12-28T17:20:03Z"
        }))
        .unwrap()
    }

    fn adu(level: f64) -> Adu {
        Adu::try_from(level).unwrap()
    }

    /// A record of a peak at `level` over a background of 1000 ADU.
    fn record(level: f64) -> PeakRecord {
        PeakRecord {
            background: Some(adu(1000.0)),
            peak: Some(adu(level)),
            footprint_pixels: Some(1000),
            star_radius_px: Some(1.4),
            trailed: false,
            solved: Some(true),
            pixels_at_usable_well: None,
            clip_level: None,
        }
    }

    fn read(record: PeakRecord, secs: u64) -> PeakReading {
        mode()
            .read_peak(&record.complete().unwrap(), Duration::from_secs(secs))
            .unwrap()
    }

    fn shown(record: PeakRecord, secs: u64) -> ShownPeak {
        match read(record, secs) {
            PeakReading::Shown(shown) => shown,
            lost @ PeakReading::Lost { .. } => panic!("{lost:?}"),
        }
    }

    /// The figure of frames of the peaks and lengths given, whether it is a
    /// limit, and how many frames it rests on.
    fn figure(frames: &[(f64, u64)]) -> Option<(f64, bool, usize)> {
        let frames: Vec<ShownPeak> = frames
            .iter()
            .map(|(level, secs)| shown(record(*level), *secs))
            .collect();
        let peak = TargetPeak::of(&frames)?;
        let on = frames.iter().filter(|shown| peak.rests_on(shown)).count();
        Some((peak.rate.get(), peak.at_least, on))
    }

    #[test]
    fn a_record_that_lacks_something_measures_no_peak() {
        let whole = record(3000.0);
        whole.complete().unwrap();
        for (record, reason) in [
            (PeakRecord::default(), NoPeak::NotMeasured),
            (
                PeakRecord {
                    footprint_pixels: None,
                    ..whole
                },
                NoPeak::NotMeasured,
            ),
            (
                PeakRecord {
                    star_radius_px: None,
                    ..whole
                },
                NoPeak::PerhapsAStar,
            ),
            (
                PeakRecord {
                    trailed: true,
                    ..whole
                },
                NoPeak::Trailed,
            ),
            (
                PeakRecord {
                    solved: Some(false),
                    ..whole
                },
                NoPeak::Unsolved,
            ),
            (
                PeakRecord {
                    background: None,
                    ..whole
                },
                NoPeak::NoBackground,
            ),
        ] {
            assert_eq!(record.complete(), Err(reason));
        }
    }

    #[test]
    fn a_frame_no_solver_looked_at_measures_its_target() {
        let record = PeakRecord {
            solved: None,
            ..record(3000.0)
        };
        record.complete().unwrap();
    }

    #[test]
    fn a_frame_far_wider_than_the_others_like_it_is_trailed() {
        let of = |hfrs: &[Option<f64>]| {
            let frames: Vec<_> = hfrs.iter().map(|hfr| ("m31", *hfr)).collect();
            trailed(&frames)
        };
        // The night of NGC 2264, and one of a bad focus among sharp ones.
        let night = [Some(2.9), Some(21.1), Some(3.0), Some(2.8), Some(5.6)];
        assert_eq!(of(&night), [false, true, false, false, false]);
        // Of two the wider one, whichever came first; one alone does not say.
        assert_eq!(of(&[Some(21.1), Some(2.9)]), [true, false]);
        assert_eq!(of(&[Some(21.1)]), [false]);
        assert_eq!(of(&[Some(21.1), None]), [false, false]);
        assert_eq!(of(&[]), [false; 0]);
    }

    /// The patches of a bright nebula are wide on every frame of it.
    #[test]
    fn frames_are_held_against_those_like_them_only() {
        let frames = [
            ("ha", Some(1.2)),
            ("l", Some(3.8)),
            ("ha", Some(1.2)),
            ("l", Some(3.9)),
        ];
        assert_eq!(trailed(&frames), [false; 4]);
    }

    #[test]
    fn a_peak_over_its_background_becomes_electrons_a_second() {
        // 2000 ADU at half an electron each, in 100 s.
        let shown = shown(record(3000.0), 100);
        assert_eq!((shown.peak.get(), shown.proven.get()), (10.0, 10.0));
        assert!(!shown.clipped);
    }

    #[test]
    fn a_clipped_peak_gives_what_fills_the_well_and_what_it_proves() {
        let shown = shown(record(50_000.0), 100);
        assert!(shown.clipped);
        assert_eq!(shown.peak.get(), 219.0);
        // Without the 250 e⁻ of its sky.
        assert_eq!(shown.proven.get(), 216.5);
    }

    #[test]
    fn a_peak_near_the_end_of_the_well_or_with_a_full_core_is_clipped() {
        // 95 % of the well stand at 42110 ADU and half of it at 22400.
        for (level, full, clip_level, clipped) in [
            (42_200.0, 0, None, true),
            (42_000.0, 0, None, false),
            (22_500.0, 9, None, true),
            (22_300.0, 9, None, false),
            (30_000.0, 0, Some(30_000.0), true),
            (30_000.0, 0, Some(65_535.0), false),
        ] {
            let record = PeakRecord {
                pixels_at_usable_well: Some(full),
                clip_level: clip_level.map(adu),
                ..record(level)
            };
            assert_eq!(shown(record, 100).clipped, clipped, "{level}");
        }
    }

    #[test]
    fn a_peak_no_clearer_than_noise_is_lost_and_says_how_much_would_show() {
        // 251.7 e⁻ of variance give the largest of 1000 medians 14.7 e⁻, and
        // twice that is 59 ADU.
        for (level, above) in [(1050.0, true), (1000.0, false), (990.0, false)] {
            let PeakReading::Lost {
                limit,
                above_background,
            } = read(record(level), 100)
            else {
                panic!("{level} is lost");
            };
            assert!((limit.get() - 0.295).abs() < 1e-3, "{limit:?}");
            assert_eq!(above_background, above);
        }
        assert_eq!(shown(record(1100.0), 100).peak.get(), 0.5);
    }

    #[test]
    fn an_exposure_of_no_length_has_no_rate() {
        let frame = record(3000.0).complete().unwrap();
        mode().read_peak(&frame, Duration::ZERO).unwrap_err();
    }

    #[test]
    fn of_many_frames_the_bright_end_counts_and_not_the_brightest() {
        let frames: Vec<(f64, u64)> = (1..=10_u32)
            .map(|step| (f64::from(step).mul_add(200.0, 1000.0), 100))
            .collect();
        assert_eq!(figure(&frames), Some((9.0, false, 10)));
        assert_eq!(figure(&[]), None);
    }

    #[test]
    fn clipped_frames_count_when_they_prove_the_target_brighter() {
        const FULL: f64 = 44_300.0;
        // The shorter one proves the more.
        assert_eq!(
            figure(&[(FULL, 100), (50_000.0, 50)]),
            Some((438.0, true, 2))
        );
        // The other frame was dimmed by haze.
        assert_eq!(
            figure(&[(FULL, 100), (3000.0, 100)]),
            Some((219.0, true, 1))
        );
        // 300 e⁻/s in 20 s, which 100 s could not hold.
        assert_eq!(
            figure(&[(FULL, 100), (13_000.0, 20)]),
            Some((300.0, false, 1))
        );
        // One of many is a satellite's.
        let mut frames = vec![(3000.0, 100); 9];
        frames.push((FULL, 100));
        assert_eq!(figure(&frames), Some((10.0, false, 9)));
    }
}
