//! FITS primary-HDU reader for sky-survey-camera.
//!
//! Thin shim over [`rp_fits::reader::read_primary_planes_as_i32`]; the
//! workspace's FITS surface lives in `crates/rp-fits`.
//!
//! Output is normalised to `i32` ADU values (BSCALE/BZERO applied,
//! saturating into `i32::MIN..=i32::MAX`), matching what ASCOM
//! `ImageArray` expects.

use std::io::Cursor;

use rp_fits::reader::read_primary_planes_as_i32;

pub use rp_fits::FitsError;

/// A cutout's pixels and their shape.
///
/// `width` and `height` are `usize`: they describe `data`, and every
/// consumer uses them to slice or shape it. `data` holds `planes` images
/// of that size one after the other: one, or a colour cutout's red, green
/// and blue.
#[derive(Debug, Clone)]
pub struct FitsImage {
    pub width: usize,
    pub height: usize,
    pub planes: usize,
    pub data: Vec<i32>,
}

/// Parse the primary HDU of a FITS payload.
///
/// Reads BITPIX to size the data buffer, applies optional BSCALE /
/// BZERO, and saturates floats to `i32::MIN..=i32::MAX`. hips2fits
/// serves a colour cutout as red, green, blue and alpha; the alpha is
/// dropped.
///
/// # Errors
///
/// Returns the [`FitsError`] that `rp_fits`'s primary-HDU reader
/// reports for a malformed or truncated payload, and
/// [`FitsError::Unsupported`] for a number of planes that is neither
/// black and white nor colour.
pub fn parse_primary_hdu(bytes: &[u8]) -> Result<FitsImage, FitsError> {
    let mut image = read_primary_planes_as_i32(Cursor::new(bytes))?;
    let planes = match image.planes {
        1 => 1,
        3 => 3,
        4 => {
            // The reader proved `data` to be four planes long.
            let plane = image.width.saturating_mul(image.height);
            image.data.truncate(plane.saturating_mul(3));
            3
        }
        other => {
            return Err(FitsError::Unsupported(format!(
                "a survey cutout has 1, 3 or 4 planes, not {other}"
            )))
        }
    };
    Ok(FitsImage {
        width: image.width,
        height: image.height,
        planes,
        data: image.data,
    })
}

impl FitsImage {
    /// The image with the rows of each plane in reverse order, top row
    /// first.
    ///
    /// A survey's FITS stores its rows bottom-up, FITS's own convention:
    /// the file's first row is the frame's southern edge. A camera's
    /// `ImageArray` starts at the top row, and rp writes its own FITS
    /// top-down (`ROWORDER = 'TOP-DOWN'`), so the frame turns its rows
    /// over once it is parsed: row 0 is then the northern edge, and a
    /// frame drawn top-down is north up and east left at rotation 0.
    #[must_use]
    pub fn top_row_first(self) -> Self {
        let plane = self.width.saturating_mul(self.height);
        if plane == 0 {
            return self;
        }
        let data = self
            .data
            .chunks(plane)
            .flat_map(|plane| plane.chunks(self.width).rev())
            .flatten()
            .copied()
            .collect();
        Self {
            width: self.width,
            height: self.height,
            planes: self.planes,
            data,
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use rp_fits::writer::{write_i32_image, write_u16_image, write_u8_image};

    #[test]
    fn top_row_first_reverses_the_rows_and_keeps_each_rows_order() {
        let bottom_up = FitsImage {
            width: 3,
            height: 2,
            planes: 1,
            data: vec![1, 2, 3, 4, 5, 6],
        };
        let image = bottom_up.top_row_first();
        assert_eq!((image.width, image.height), (3, 2));
        assert_eq!(image.data, vec![4, 5, 6, 1, 2, 3]);
    }

    #[test]
    fn top_row_first_turns_each_plane_over_in_its_place() {
        let bottom_up = FitsImage {
            width: 2,
            height: 2,
            planes: 3,
            data: vec![1, 2, 3, 4, 11, 12, 13, 14, 21, 22, 23, 24],
        };
        let image = bottom_up.top_row_first();
        assert_eq!((image.width, image.height, image.planes), (2, 2, 3));
        assert_eq!(image.data, vec![3, 4, 1, 2, 13, 14, 11, 12, 23, 24, 21, 22]);
    }

    #[test]
    fn top_row_first_of_an_empty_image_is_empty() {
        let empty = FitsImage {
            width: 0,
            height: 0,
            planes: 1,
            data: Vec::new(),
        };
        assert_eq!(empty.top_row_first().data, Vec::<i32>::new());
    }

    #[test]
    fn parses_bitpix32_image() {
        let pixels = vec![100i32, -200, 0, 1_000_000];
        let mut buf = Vec::new();
        write_i32_image(&mut buf, &pixels, 2, 2, &[]).unwrap();
        let img = parse_primary_hdu(&buf).unwrap();
        assert_eq!((img.width, img.height), (2, 2));
        assert_eq!(img.data, pixels);
    }

    #[test]
    fn parses_bitpix8_image() {
        let mut buf = Vec::new();
        write_u8_image(&mut buf, &[1u8, 2, 3, 4], 2, 2, &[]).unwrap();
        let img = parse_primary_hdu(&buf).unwrap();
        assert_eq!(img.data, vec![1i32, 2, 3, 4]);
    }

    #[test]
    fn parses_bitpix16_with_bzero_unsigned() {
        // SkyView-shaped fixture: BITPIX=16 + BZERO=32768. The wrapper
        // must apply BSCALE/BZERO so unsigned 16-bit values round-trip
        // back to their physical values, not the on-disk i16 storage.
        let pixels = vec![0u16, 32768, 65535, 12345];
        let mut buf = Vec::new();
        write_u16_image(&mut buf, &pixels, 2, 2, &[]).unwrap();
        let img = parse_primary_hdu(&buf).unwrap();
        assert_eq!(img.data, vec![0i32, 32768, 65535, 12345]);
    }

    #[test]
    fn rejects_truncated_payload() {
        parse_primary_hdu(&[0u8; 100]).unwrap_err();
    }

    #[test]
    fn rejects_non_fits_bytes() {
        let bytes = b"not a fits file at all -- random bytes here".repeat(100);
        parse_primary_hdu(&bytes).unwrap_err();
    }

    /// An 8-bit image of 2 × 1 pixels and `planes` planes, its bytes
    /// counting up from 1.
    fn cube(planes: u8) -> Vec<u8> {
        let header = [
            "SIMPLE  =                    T".to_string(),
            "BITPIX  =                    8".to_string(),
            "NAXIS   =                    3".to_string(),
            "NAXIS1  =                    2".to_string(),
            "NAXIS2  =                    1".to_string(),
            format!("NAXIS3  = {planes:>20}"),
            "END".to_string(),
        ]
        .map(|card| format!("{card:<80}"))
        .concat();
        let mut bytes = format!("{header:<2880}").into_bytes();
        bytes.extend(1..=2 * planes);
        bytes.resize(2 * 2880, 0);
        bytes
    }

    #[test]
    fn parses_the_red_green_and_blue_of_a_colour_cutout_and_drops_its_alpha() {
        for planes in [3, 4] {
            let img = parse_primary_hdu(&cube(planes)).unwrap();
            assert_eq!((img.width, img.height, img.planes), (2, 1, 3));
            assert_eq!(img.data, vec![1, 2, 3, 4, 5, 6]);
        }
    }

    #[test]
    fn parses_a_cube_of_one_plane_as_black_and_white() {
        let img = parse_primary_hdu(&cube(1)).unwrap();
        assert_eq!(img.planes, 1);
        assert_eq!(img.data, vec![1, 2]);
    }

    #[test]
    fn rejects_a_number_of_planes_that_is_no_picture() {
        for planes in [2, 5] {
            let err = parse_primary_hdu(&cube(planes)).unwrap_err();
            assert!(matches!(err, FitsError::Unsupported(_)), "{err:?}");
        }
    }

    #[test]
    fn rejects_unknown_bitpix() {
        let mut header = String::new();
        let push = |h: &mut String, line: String| {
            let mut padded = format!("{line:<80}");
            padded.truncate(80);
            h.push_str(&padded);
        };
        push(&mut header, "SIMPLE  =                    T".into());
        push(&mut header, "BITPIX  =                   24".into());
        push(&mut header, "NAXIS   =                    2".into());
        push(&mut header, "NAXIS1  =                    1".into());
        push(&mut header, "NAXIS2  =                    1".into());
        push(&mut header, "END".into());
        while !header.len().is_multiple_of(2880) {
            header.push(' ');
        }
        let mut bytes = header.into_bytes();
        bytes.extend(vec![0u8; 2880]);

        // fitsrs surfaces BITPIX=24 as a parse error before we even
        // see the value; either parse failure or unsupported is fine.
        let err = parse_primary_hdu(&bytes).unwrap_err();
        assert!(
            matches!(err, FitsError::Parse(_) | FitsError::Unsupported(_)),
            "unexpected error: {err:?}"
        );
    }
}
