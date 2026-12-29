//! The units the figures are in. None converts to another implicitly, so
//! a level in ADU cannot be passed where electrons are meant.

use rp_vocabulary::Binning;
use serde::{Deserialize, Serialize};

/// A figure that is not a number its unit can hold.
#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
#[error("{value} is not {unit}: {rule}")]
pub struct UnitError {
    value: f64,
    unit: &'static str,
    rule: &'static str,
}

const NOT_NEGATIVE: Rule = Rule {
    least: 0.0,
    least_included: true,
    text: "it must be finite and 0 or more",
};
const POSITIVE: Rule = Rule {
    least: 0.0,
    least_included: false,
    text: "it must be finite and above 0",
};
const ONE_OR_MORE: Rule = Rule {
    least: 1.0,
    least_included: true,
    text: "it must be finite and 1 or more",
};

/// The numbers a unit can hold.
struct Rule {
    least: f64,
    least_included: bool,
    text: &'static str,
}

impl Rule {
    fn holds(&self, value: f64) -> bool {
        value.is_finite() && (value > self.least || (self.least_included && value >= self.least))
    }
}

/// A unit: a plain number on the wire, valid by construction.
macro_rules! unit {
    ($(#[$doc:meta])* $name:ident, $unit:literal, $rule:expr) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Serialize, Deserialize)]
        #[cfg_attr(
            feature = "schema",
            derive(schemars::JsonSchema),
            schemars(with = "f64")
        )]
        #[serde(into = "f64", try_from = "f64")]
        pub struct $name(f64);

        impl TryFrom<f64> for $name {
            type Error = UnitError;

            fn try_from(value: f64) -> Result<Self, Self::Error> {
                const RULE: Rule = $rule;
                if RULE.holds(value) {
                    Ok(Self(value))
                } else {
                    Err(UnitError {
                        value,
                        unit: $unit,
                        rule: RULE.text,
                    })
                }
            }
        }

        impl From<$name> for f64 {
            fn from(figure: $name) -> Self {
                figure.0
            }
        }

        impl $name {
            /// The figure as a plain number.
            #[must_use]
            pub const fn get(self) -> f64 {
                self.0
            }
        }
    };
}

unit!(
    /// A level or a noise in the camera's own counts: finite, 0 or more.
    Adu,
    "a level in ADU",
    NOT_NEGATIVE
);
unit!(
    /// A number of electrons in one output pixel, or a noise in electrons:
    /// finite, 0 or more.
    Electrons,
    "a number of electrons",
    NOT_NEGATIVE
);
unit!(
    /// A conversion gain, the electrons one ADU stands for: finite, above 0.
    ElectronsPerAdu,
    "a conversion gain in electrons per ADU",
    POSITIVE
);
unit!(
    /// What one pixel collects in a second: finite, 0 or more.
    ElectronsPerSecond,
    "a rate in electrons per second",
    NOT_NEGATIVE
);
unit!(
    /// A surface brightness of the sky in nanoLamberts: finite, 0 or more.
    NanoLamberts,
    "a surface brightness in nanoLamberts",
    NOT_NEGATIVE
);
unit!(
    /// The electrons a second one unbinned pixel collects for each
    /// nanoLambert of moonlit sky, through one filter: finite, above 0.
    MoonlightScale,
    "a moonlight scale in electrons per second per nanoLambert",
    POSITIVE
);
unit!(
    /// How much the air dims light, in magnitudes per airmass: finite, 0 or
    /// more.
    Extinction,
    "an extinction in magnitudes per airmass",
    NOT_NEGATIVE
);
unit!(
    /// A path through the air, 1 toward the zenith: finite, 1 or more.
    Airmass,
    "an airmass",
    ONE_OR_MORE
);
unit!(
    /// The fraction the dark sky gains for each airmass past the zenith's
    /// one: finite, 0 or more.
    AirmassTerm,
    "an airmass term",
    NOT_NEGATIVE
);

unit!(
    /// The electrons a frame collects of the sky over its read noise
    /// squared: finite, 0 or more.
    SwampFactor,
    "a swamp factor",
    NOT_NEGATIVE
);

unit!(
    /// The half-flux radius of a frame's stars, in pixels: finite, above 0.
    HalfFluxRadius,
    "a half-flux radius in pixels",
    POSITIVE
);
unit!(
    /// What one pixel sees along its side, in arcseconds: finite, above 0.
    PixelScale,
    "a pixel scale in arcseconds",
    POSITIVE
);

impl SwampFactor {
    /// The factor at which the read noise adds 5 % to a frame's noise: a
    /// longer sub gains little past it.
    pub const COMFORTABLE: Self = Self(10.0);

    /// What the read noise adds to the frame's noise, as a fraction of the
    /// noise the sky alone gives it. Infinite without any sky.
    #[must_use]
    pub fn read_noise_adds(self) -> f64 {
        (1.0 + self.0.recip()).sqrt() - 1.0
    }
}

impl ElectronsPerAdu {
    /// The electrons a level or a noise of `adu` stands for.
    ///
    /// # Errors
    ///
    /// [`UnitError`] when the product is too large for a number.
    pub fn electrons(self, adu: Adu) -> Result<Electrons, UnitError> {
        Electrons::try_from(adu.0 * self.0)
    }

    /// The level `electrons` reach.
    ///
    /// # Errors
    ///
    /// [`UnitError`] when the quotient is too large for a number.
    pub fn adu(self, electrons: Electrons) -> Result<Adu, UnitError> {
        Adu::try_from(electrons.0 / self.0)
    }
}

impl MoonlightScale {
    /// What one output pixel at `binning` collects of a sky as bright as
    /// `moonlight`.
    ///
    /// # Errors
    ///
    /// [`UnitError`] when the product is too large for a number.
    pub fn rate(
        self,
        moonlight: NanoLamberts,
        binning: Binning,
    ) -> Result<ElectronsPerSecond, UnitError> {
        let area = f64::from(binning.x) * f64::from(binning.y);
        ElectronsPerSecond::try_from(self.0 * area * moonlight.0)
    }
}

impl AirmassTerm {
    /// How many times the zenith's dark sky the sky at `airmass` is.
    #[must_use]
    pub fn brightening(self, airmass: Airmass) -> f64 {
        self.0.mul_add(airmass.0 - 1.0, 1.0)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_level_is_finite_and_not_negative() {
        assert_eq!(Adu::try_from(0.0).unwrap().get(), 0.0);
        for value in [-0.1, f64::NAN, f64::INFINITY] {
            Adu::try_from(value).unwrap_err();
        }
    }

    #[test]
    fn electrons_are_finite_and_not_negative() {
        assert_eq!(Electrons::try_from(1.3).unwrap().get(), 1.3);
        for value in [-0.1, f64::NAN, f64::INFINITY] {
            Electrons::try_from(value).unwrap_err();
        }
    }

    #[test]
    fn a_conversion_gain_is_above_zero() {
        assert_eq!(ElectronsPerAdu::try_from(0.337).unwrap().get(), 0.337);
        for value in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            ElectronsPerAdu::try_from(value).unwrap_err();
        }
    }

    #[test]
    fn a_refusal_names_the_unit_and_its_rule() {
        let err = ElectronsPerAdu::try_from(0.0).unwrap_err();
        assert_eq!(
            err.to_string(),
            "0 is not a conversion gain in electrons per ADU: it must be finite and above 0"
        );
    }

    #[test]
    fn electrons_and_adu_convert_through_the_gain() {
        let gain = ElectronsPerAdu::try_from(0.5).unwrap();
        let electrons = gain.electrons(Adu::try_from(300.0).unwrap()).unwrap();
        assert_eq!(electrons.get(), 150.0);
        assert_eq!(gain.adu(electrons).unwrap().get(), 300.0);
    }

    #[test]
    fn a_level_past_the_largest_number_is_refused() {
        let gain = ElectronsPerAdu::try_from(1e-300).unwrap();
        gain.adu(Electrons::try_from(1e300).unwrap()).unwrap_err();
        let gain = ElectronsPerAdu::try_from(1e300).unwrap();
        gain.electrons(Adu::try_from(1e300).unwrap()).unwrap_err();
    }

    #[test]
    fn a_unit_is_a_plain_number_on_the_wire() {
        let gain: ElectronsPerAdu = serde_json::from_str("0.337").unwrap();
        assert_eq!(serde_json::to_string(&gain).unwrap(), "0.337");
        serde_json::from_str::<ElectronsPerAdu>("0").unwrap_err();
        serde_json::from_str::<Electrons>("-1").unwrap_err();
    }

    #[test]
    fn an_airmass_is_one_or_more() {
        assert_eq!(Airmass::try_from(1.0).unwrap().get(), 1.0);
        for value in [0.999, f64::NAN, f64::INFINITY] {
            Airmass::try_from(value).unwrap_err();
        }
    }

    #[test]
    fn a_moonlight_scale_is_above_zero_and_an_extinction_may_be_zero() {
        MoonlightScale::try_from(0.0).unwrap_err();
        assert_eq!(Extinction::try_from(0.0).unwrap().get(), 0.0);
        assert_eq!(AirmassTerm::try_from(0.0).unwrap().get(), 0.0);
    }

    #[test]
    fn a_binned_pixel_collects_the_moonlight_of_all_its_pixels() {
        let scale = MoonlightScale::try_from(0.25).unwrap();
        let sky = NanoLamberts::try_from(2.0).unwrap();
        let rate = |x, y| scale.rate(sky, Binning { x, y }).unwrap().get();
        assert_eq!(rate(1, 1), 0.5);
        assert_eq!(rate(2, 3), 3.0);
    }

    #[test]
    fn the_dark_sky_brightens_by_the_term_for_each_airmass_past_the_first() {
        let term = AirmassTerm::try_from(0.5).unwrap();
        assert_eq!(term.brightening(Airmass::try_from(1.0).unwrap()), 1.0);
        assert_eq!(term.brightening(Airmass::try_from(3.0).unwrap()), 2.0);
    }
}
