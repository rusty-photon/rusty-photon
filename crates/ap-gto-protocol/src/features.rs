//! `:G_E#`: the feature mask, a decimal integer whose bits Astro-Physics
//! names.

use crate::error::FieldError;

const FIELD: &str = "feature mask";

/// The `:G_E#` feature mask, with the raw bits kept for the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FeatureMask(u32);

impl FeatureMask {
    /// The mask from its bits.
    #[must_use]
    pub const fn from_bits(bits: u32) -> Self {
        Self(bits)
    }

    /// The raw bits.
    #[must_use]
    pub const fn bits(self) -> u32 {
        self.0
    }

    const fn bit(self, mask: u32) -> bool {
        self.0 & mask != 0
    }

    /// Bit 0: a fork mount, not an equatorial one.
    #[must_use]
    pub const fn fork(self) -> bool {
        self.bit(1)
    }

    /// Bit 2: encoders are supported.
    #[must_use]
    pub const fn encoders(self) -> bool {
        self.bit(4)
    }

    /// Bits 3 to 5: the encoder types supported, bit-encoded, shifted down.
    #[must_use]
    pub const fn encoder_types(self) -> u8 {
        match self.0 & 0b11_1000 {
            0b00_1000 => 1,
            0b01_0000 => 2,
            0b01_1000 => 3,
            0b10_0000 => 4,
            0b10_1000 => 5,
            0b11_0000 => 6,
            0b11_1000 => 7,
            _ => 0,
        }
    }

    /// Bit 6: stepper motors, not servos.
    #[must_use]
    pub const fn stepper(self) -> bool {
        self.bit(64)
    }

    /// Bit 7: clutch-independent encoders (the `Mach2GTO`), as Astro-Physics'
    /// text has it; meaningful only with [`encoders`](Self::encoders).
    #[must_use]
    pub const fn clutch_independent_encoders(self) -> bool {
        self.bit(128)
    }

    /// Bit 8: modeling is enabled; meaningful only in the GTOCP4.
    #[must_use]
    pub const fn modeling(self) -> bool {
        self.bit(256)
    }

    /// Parses the reply without its `#`: one to ten decimal digits, within
    /// `u32`.
    pub(crate) fn parse(text: &[u8]) -> Result<Self, FieldError> {
        if text.is_empty() || text.len() > 10 || !text.iter().all(u8::is_ascii_digit) {
            return Err(FieldError::Malformed(FIELD));
        }
        let mut value: u64 = 0;
        for &b in text {
            let digit = u64::from(char::from(b).to_digit(10).unwrap_or(0));
            value = value.saturating_mul(10).saturating_add(digit);
        }
        u32::try_from(value)
            .map(Self)
            .map_err(|_| FieldError::Malformed(FIELD))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_feature_mask_bits() {
        let mask = FeatureMask::parse(b"485").unwrap(); // 256 + 128 + 64 + 32 + 4 + 1
        assert!(mask.fork());
        assert!(mask.encoders());
        assert_eq!(mask.encoder_types(), 4);
        assert!(mask.stepper());
        assert!(mask.clutch_independent_encoders());
        assert!(mask.modeling());
        assert_eq!(mask.bits(), 485);
    }

    #[test]
    fn test_feature_mask_zero() {
        let mask = FeatureMask::parse(b"0").unwrap();
        assert!(!mask.fork());
        assert!(!mask.encoders());
        assert_eq!(mask.encoder_types(), 0);
    }

    #[test]
    fn test_feature_mask_u32_max() {
        assert_eq!(FeatureMask::parse(b"4294967295").unwrap().bits(), u32::MAX);
    }

    #[test]
    fn test_feature_mask_refuses_past_u32() {
        FeatureMask::parse(b"4294967296").unwrap_err();
    }

    #[test]
    fn test_feature_mask_refuses_eleven_digits() {
        FeatureMask::parse(b"00000000001").unwrap_err();
    }

    #[test]
    fn test_feature_mask_refuses_empty_and_sign() {
        FeatureMask::parse(b"").unwrap_err();
        FeatureMask::parse(b"+1").unwrap_err();
    }
}
