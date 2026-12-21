//! Renders the most recent captured FITS frame as an 8-bit grayscale
//! PNG for `GET /preview.png`.
//!
//! Presentation only, so a UI can draw the star/target overlay
//! over the actual sky. Nothing here feeds the alignment math; star
//! *analysis* stays in rp's `detect_stars`.
//!
//! The frame is read here and rendered by `rusty_photon_preview`:
//! stride-subsampled to the requested width, linearly stretched between
//! percentiles of the preview pixels, encoded as a grayscale PNG.
//! Downscaling never affects overlay accuracy — `/status` speaks native
//! pixel coordinates and the UI scales the bitmap under its viewBox.

use std::fs::File;
use std::io::BufReader;
use std::path::Path;

/// Default preview width when `?width=` is absent.
pub const DEFAULT_PREVIEW_WIDTH: u32 = 1024;

/// Why a preview could not be rendered. `NoFrameOnDisk` maps to 404
/// (rp owns the capture directory and may prune it); `Unreadable` is
/// a real failure and maps to 500.
#[derive(Debug, thiserror::Error)]
pub enum PreviewError {
    #[error("the captured frame no longer exists on disk: {0}")]
    NoFrameOnDisk(String),
    #[error("failed to render the preview: {0}")]
    Unreadable(String),
}

/// Render the FITS primary HDU at `path` as a grayscale PNG of at
/// most `width` pixels across (clamped to [64, native width]).
///
/// # Errors
///
/// Returns [`PreviewError::NoFrameOnDisk`] if `path` does not exist, and
/// [`PreviewError::Unreadable`] if it cannot be opened or read as a FITS
/// primary HDU, its geometry does not match its pixel count, or the PNG
/// cannot be encoded.
pub fn render_png(path: &Path, width: u32) -> Result<Vec<u8>, PreviewError> {
    let file = File::open(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            PreviewError::NoFrameOnDisk(path.display().to_string())
        } else {
            PreviewError::Unreadable(format!("open {}: {e}", path.display()))
        }
    })?;
    let (pixels, native_w, native_h) =
        rp_fits::reader::read_primary_as_i32(BufReader::new(file))
            .map_err(|e| PreviewError::Unreadable(format!("read {}: {e}", path.display())))?;
    rusty_photon_preview::render_png(&pixels, native_w, native_h, width)
        .map_err(|e| PreviewError::Unreadable(e.to_string()))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::unreachable)]
mod tests {
    use super::*;

    fn decode(png_bytes: &[u8]) -> (u32, u32, Vec<u8>) {
        let decoder = png::Decoder::new(std::io::Cursor::new(png_bytes));
        let mut reader = decoder.read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size().expect("frame fits in memory")];
        let info = reader.next_frame(&mut buf).unwrap();
        assert_eq!(info.color_type, png::ColorType::Grayscale);
        assert_eq!(info.bit_depth, png::BitDepth::Eight);
        buf.truncate(info.buffer_size());
        (info.width, info.height, buf)
    }

    #[test]
    fn test_missing_file_maps_to_no_frame_on_disk() {
        let err = render_png(Path::new("/nonexistent/pa-preview.fits"), 1024).unwrap_err();
        assert!(matches!(err, PreviewError::NoFrameOnDisk(_)), "{err}");
    }

    /// End-to-end through a real FITS file written with `rp-fits`.
    #[test]
    fn test_fits_round_trip_renders() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("frame.fits");
        let pixels: Vec<u16> = (0..96u32 * 64).map(|i| (i % 9000) as u16).collect();
        let mut file = File::create(&path).unwrap();
        rp_fits::writer::write_u16_image(&mut file, &pixels, 96, 64, &[]).unwrap();
        drop(file);

        let png_bytes = render_png(&path, 96).unwrap();
        let (w, h, gray) = decode(&png_bytes);
        assert_eq!((w, h), (96, 64));
        assert!(gray.iter().any(|&g| g > 200), "stretch reaches the top");
        assert!(gray.iter().any(|&g| g < 50), "stretch reaches the bottom");
    }
}
