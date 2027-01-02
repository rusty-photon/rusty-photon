//! What a grade rests on of a light frame
//! (docs/crates/rp-frame-grading.md § What goes in).

use jiff::Timestamp;
use serde::Deserialize;

use crate::background::LEAST_BACKGROUND_ADU;

/// One light frame, as much of it as a grade rests on.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Frame {
    /// The frame's document.
    pub document_id: String,
    /// The night `rp` files the frame under.
    pub night: String,
    /// When the exposure began.
    pub exposure_started_at: Timestamp,
    /// The target's slug.
    pub target: Option<String>,
    /// The filter's name; none on a train without a filter wheel.
    pub filter: Option<String>,
    /// The exposure, in seconds.
    pub exposure_secs: f64,
    /// The camera's readout mode, by name.
    pub readout_mode: Option<String>,
    /// The camera's gain.
    pub gain: Option<i64>,
    /// The camera's offset.
    pub offset: Option<i64>,
    /// The binning, as `rp` writes it: `1x1`.
    pub binning: String,
    /// The airmass the frame was taken through.
    pub airmass: Option<f64>,
    /// The half-flux radius of the frame's stars, in pixels.
    pub hfr: Option<f64>,
    /// The stars detected in the frame.
    pub star_count: Option<u32>,
    /// The mean of the frame's background, in ADU.
    pub background_adu: Option<f64>,
    /// The bias of the camera at the frame's settings, in ADU.
    pub bias_adu: Option<f64>,
    /// The guide stars' flux over the exposure.
    pub guide_flux: Option<GuideFlux>,
    /// The centre of the frame's plate solution.
    pub solution: Option<Solution>,
    /// The field's distance from the target, in arcseconds.
    pub offset_arcsec: Option<f64>,
    /// Whether the guider guided through the whole exposure.
    pub guided_throughout: Option<bool>,
}

/// The guide stars' flux over an exposure, and the selection of guide
/// stars it belongs to.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuideFlux {
    /// The mean, over the exposure's guide frames, of the guide stars'
    /// flux against their references.
    pub relative_flux: f64,
    /// The run of the guider service the selection was made in.
    pub epoch: String,
    /// The guider's count of selections when the flux was measured.
    pub selections: u64,
}

/// The centre of a plate solution.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Solution {
    /// The right ascension, in degrees.
    pub ra_degrees: f64,
    /// The declination, in degrees.
    pub dec_degrees: f64,
}

impl Solution {
    /// The angle between two centres, in arcseconds.
    pub(crate) fn separation_arcsec(&self, other: &Self) -> f64 {
        let (dec, other_dec) = (
            self.dec_degrees.to_radians(),
            other.dec_degrees.to_radians(),
        );
        let half_dec = ((other_dec - dec) / 2.0).sin();
        let half_ra = ((other.ra_degrees - self.ra_degrees).to_radians() / 2.0).sin();
        let haversine = half_dec.mul_add(half_dec, dec.cos() * other_dec.cos() * half_ra * half_ra);
        (2.0 * haversine.sqrt().min(1.0).asin()).to_degrees() * 3600.0
    }

    /// Whether both coordinates are numbers.
    const fn is_finite(&self) -> bool {
        self.ra_degrees.is_finite() && self.dec_degrees.is_finite()
    }
}

/// What a frame was taken of and with: the frames of one kind in one
/// night are a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Kind<'a> {
    target: Option<&'a str>,
    filter: Option<&'a str>,
    /// The exposure's bits: two frames are of one kind when `rp` records
    /// the same exposure for both.
    exposure: u64,
    readout_mode: Option<&'a str>,
    gain: Option<i64>,
    offset: Option<i64>,
    binning: &'a str,
}

impl Frame {
    /// The frame's kind.
    pub(crate) fn kind(&self) -> Kind<'_> {
        Kind {
            target: self.target.as_deref(),
            filter: self.filter.as_deref(),
            exposure: self.exposure_secs.to_bits(),
            readout_mode: self.readout_mode.as_deref(),
            gain: self.gain,
            offset: self.offset,
            binning: &self.binning,
        }
    }
}

/// A frame as the measurements read it: each figure is there only where
/// it can be measured against.
#[derive(Debug, Clone, Copy)]
pub struct Seen<'a> {
    /// The frame.
    pub frame: &'a Frame,
    /// Its HFR, above zero.
    pub hfr: Option<f64>,
    /// Its star count.
    pub stars: Option<u32>,
    /// Its background above the bias, [`LEAST_BACKGROUND_ADU`] or more.
    pub above_bias: Option<f64>,
    /// Its airmass, above zero.
    pub airmass: Option<f64>,
    /// Its guide flux, above zero, with the selection it belongs to.
    pub guide: Option<(f64, &'a GuideFlux)>,
    /// The centre of its plate solution.
    pub solution: Option<&'a Solution>,
}

impl<'a> Seen<'a> {
    /// `frame`, with what cannot be measured against left out.
    pub(crate) fn of(frame: &'a Frame) -> Self {
        let above_bias = frame
            .background_adu
            .zip(frame.bias_adu)
            .map(|(background, bias)| background - bias)
            .filter(|above| above.is_finite() && *above >= LEAST_BACKGROUND_ADU);
        let guide = frame
            .guide_flux
            .as_ref()
            .and_then(|guide| Some((positive(Some(guide.relative_flux))?, guide)));
        Self {
            frame,
            hfr: positive(frame.hfr),
            stars: frame.star_count,
            above_bias,
            airmass: positive(frame.airmass),
            guide,
            solution: frame.solution.as_ref().filter(|centre| centre.is_finite()),
        }
    }
}

/// `value` where it is a finite number above zero.
fn positive(value: Option<f64>) -> Option<f64> {
    value.filter(|value| value.is_finite() && *value > 0.0)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
pub mod tests {
    use jiff::SignedDuration;

    use super::*;

    /// A clear, sharp 60 s frame of the run `j0401p3627` in L,
    /// `minutes` into the night of 2026-12-30.
    pub fn frame(minutes: i64) -> Frame {
        let dusk: Timestamp = "2026-12-31T01:00:00Z".parse().unwrap();
        Frame {
            document_id: format!("frame-{minutes}"),
            night: "2026-12-30".to_owned(),
            exposure_started_at: dusk
                .checked_add(SignedDuration::from_mins(minutes))
                .unwrap(),
            target: Some("j0401p3627".to_owned()),
            filter: Some("L".to_owned()),
            exposure_secs: 60.0,
            readout_mode: Some("2CMS-0".to_owned()),
            gain: Some(26),
            offset: Some(30),
            binning: "1x1".to_owned(),
            airmass: Some(1.0),
            hfr: Some(2.5),
            star_count: Some(20_000),
            background_adu: Some(600.0),
            bias_adu: Some(500.0),
            guide_flux: Some(flux(1.0, 1)),
            solution: Some(Solution {
                ra_degrees: 60.25,
                dec_degrees: 36.45,
            }),
            offset_arcsec: Some(4.0),
            guided_throughout: Some(true),
        }
    }

    /// A relative flux of the guider's `selections`-th selection.
    pub fn flux(relative_flux: f64, selections: u64) -> GuideFlux {
        GuideFlux {
            relative_flux,
            epoch: "epoch-1".to_owned(),
            selections,
        }
    }

    /// The frames as the measurements read them.
    pub fn seen(frames: &[Frame]) -> Vec<Seen<'_>> {
        frames.iter().map(Seen::of).collect()
    }

    #[test]
    fn a_figure_that_is_no_number_or_not_above_zero_is_absent() {
        let unusable = Frame {
            hfr: Some(0.0),
            airmass: Some(f64::NAN),
            guide_flux: Some(flux(-1.0, 1)),
            solution: Some(Solution {
                ra_degrees: f64::INFINITY,
                dec_degrees: 0.0,
            }),
            ..frame(0)
        };
        let seen = Seen::of(&unusable);
        assert_eq!(seen.hfr, None);
        assert_eq!(seen.airmass, None);
        assert!(seen.guide.is_none());
        assert!(seen.solution.is_none());
    }

    #[test]
    fn a_background_is_measured_from_3_adu_above_the_bias() {
        let with = |background: f64| {
            let frame = Frame {
                background_adu: Some(background),
                ..frame(0)
            };
            Seen::of(&frame).above_bias
        };
        assert_eq!(with(502.9), None);
        assert_eq!(with(503.0), Some(3.0));
        let unmeasured = Frame {
            bias_adu: None,
            ..frame(0)
        };
        assert_eq!(Seen::of(&unmeasured).above_bias, None);
    }

    #[test]
    fn two_centres_an_arcminute_apart_in_declination_are_60_arcseconds_apart() {
        let one = Solution {
            ra_degrees: 60.0,
            dec_degrees: 36.0,
        };
        let other = Solution {
            ra_degrees: 60.0,
            dec_degrees: 36.0 + 1.0 / 60.0,
        };
        assert!((one.separation_arcsec(&other) - 60.0).abs() < 1e-6);
    }

    #[test]
    fn a_step_in_right_ascension_shrinks_with_the_declination() {
        let one = Solution {
            ra_degrees: 359.99,
            dec_degrees: 60.0,
        };
        let other = Solution {
            ra_degrees: 0.01,
            dec_degrees: 60.0,
        };
        // 0.02° across the wrap, at cos 60° = 0.5: 36″.
        assert!((one.separation_arcsec(&other) - 36.0).abs() < 1e-3);
    }

    #[test]
    fn frames_of_another_filter_or_exposure_are_of_another_kind() {
        let one = frame(0);
        assert_eq!(one.kind(), frame(1).kind());
        let red = Frame {
            filter: Some("R".to_owned()),
            ..frame(0)
        };
        assert_ne!(one.kind(), red.kind());
        let long = Frame {
            exposure_secs: 120.0,
            ..frame(0)
        };
        assert_ne!(one.kind(), long.kind());
    }
}
