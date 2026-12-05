//! [`fold_to_ascii`]: the one ASCII form of a name, shared by every
//! surface that has to write a name in ASCII — a target's slug and a FITS
//! string card — so the two cannot drift apart.

use unicode_normalization::char::is_combining_mark;
use unicode_normalization::UnicodeNormalization;

/// Free text with its typographic look-alikes and accents folded to ASCII.
///
/// Dashes, quotes (curly, low-9, primes, guillemets, the modifier
/// apostrophe) and spaces become `-`, `'`, `"` and ` ` (`Pleiades – M45` →
/// `Pleiades - M45`, `„M31“` → `"M31"`), an accented letter loses its
/// accent (`Hélix` → `Helix`: canonical decomposition with the combining
/// marks dropped), and the invisible characters copy-paste carries
/// (zero-width space and joiners, word joiner, byte order mark, soft
/// hyphen) are dropped. Every other character passes through: a
/// character with no ASCII stand-in (`α`, `ø`, `★`) is left for the
/// caller to judge, since no substitute would keep it distinct.
///
/// `rp-targets` derives a target's slug from this form, and `rp` writes
/// every free-text FITS card in it, so a name's slug and its `OBJECT`
/// card start from the same text.
#[must_use]
pub fn fold_to_ascii(value: &str) -> String {
    value
        .nfd()
        .filter(|&c| !is_combining_mark(c))
        .filter_map(|c| match c {
            '\u{200B}'..='\u{200D}' | '\u{2060}' | '\u{FEFF}' | '\u{00AD}' => None,
            '\u{00A0}' | '\u{2000}'..='\u{200A}' | '\u{202F}' => Some(' '),
            '\u{2010}'..='\u{2015}' | '\u{2212}' => Some('-'),
            '\u{2018}'..='\u{201B}' | '\u{2032}' | '\u{2039}' | '\u{203A}' | '\u{02BC}' => {
                Some('\'')
            }
            '\u{201C}'..='\u{201F}' | '\u{2033}' | '\u{00AB}' | '\u{00BB}' => Some('"'),
            other => Some(other),
        })
        .collect()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn typographic_look_alikes_fold_to_ascii() {
        assert_eq!(fold_to_ascii("Bode\u{2019}s Galaxy"), "Bode's Galaxy");
        assert_eq!(fold_to_ascii("Bode\u{02BC}s Galaxy"), "Bode's Galaxy");
        assert_eq!(fold_to_ascii("Pleiades \u{2013} M45"), "Pleiades - M45");
        assert_eq!(fold_to_ascii("\u{201C}M81\u{201D}"), "\"M81\"");
        assert_eq!(fold_to_ascii("NGC\u{00A0}7000"), "NGC 7000");
        assert_eq!(
            fold_to_ascii("\u{201E}Pferdekopf\u{201C}"),
            "\"Pferdekopf\""
        );
        assert_eq!(fold_to_ascii("\u{201A}x\u{2018}"), "'x'");
        assert_eq!(fold_to_ascii("\u{00AB}M42\u{00BB}"), "\"M42\"");
        assert_eq!(fold_to_ascii("\u{2039}M42\u{203A}"), "'M42'");
    }

    #[test]
    fn invisible_characters_are_dropped() {
        for pasted in [
            "M31\u{200B}",
            "\u{FEFF}M31",
            "M\u{00AD}31",
            "M3\u{2060}1",
            "M\u{200D}31",
        ] {
            assert_eq!(fold_to_ascii(pasted), "M31", "{pasted:?}");
        }
    }

    #[test]
    fn an_accented_letter_folds_to_its_base_letter() {
        assert_eq!(fold_to_ascii("H\u{e9}lix"), "Helix");
        assert_eq!(fold_to_ascii("A\u{f1}a\u{f1}uca"), "Ananuca");
        // Already decomposed: the combining mark alone is dropped.
        assert_eq!(fold_to_ascii("He\u{301}lix"), "Helix");
    }

    #[test]
    fn a_character_with_no_ascii_stand_in_passes_through() {
        for kept in ["H\u{3b1}", "Mj\u{f8}sa", "C11 \u{2605}"] {
            assert_eq!(fold_to_ascii(kept), kept, "{kept:?}");
        }
    }
}
