//! The cards a light frame's grade has in its FITS header
//! (`docs/services/rp.md` §"The grade's cards").
//!
//! They are the one part of a header that is written again. `capture`
//! reserves them in every light frame and `record_grading` overwrites them
//! in place. Like every other card they are an export: what is read of them
//! is compared with the grade they are to carry and goes nowhere else.

use std::fs::{File, OpenOptions};
use std::io::ErrorKind;
use std::path::Path;

use rp_fits::header::{HeldCards, PrimaryHeader};
use rp_fits::writer::{Keyword, KeywordValue};
use rp_fits::FitsError;
use tracing::{debug, warn};

use super::fits::DOC_ID_KEY;
use super::fits_header::Cards;

/// The field of a document's `grading` section that holds a
/// [`HeaderStatus`].
pub const HEADER_STATUS: &str = "fits_header";

/// Whether a frame's FITS header carries the grade its document holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeaderStatus {
    /// The header carries the grade.
    Written,
    /// The header could not be written, or has not been yet. A later grade
    /// of the frame writes it.
    Behind,
    /// The header has no cards for a grade, as one of a frame captured
    /// without them.
    Unreserved,
    /// No file says that it is the frame's: it is gone, is no FITS file, or
    /// its `DOC_ID` names no document or another one.
    Unconfirmed,
}

impl HeaderStatus {
    /// What the document and the tools' answers call it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Written => "written",
            Self::Behind => "behind",
            Self::Unreserved => "unreserved",
            Self::Unconfirmed => "unconfirmed",
        }
    }
}

/// What the cards say of a grade.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GradeExport {
    /// `rp`'s verdict, by its name.
    pub verdict: &'static str,
    /// The metric that rejected the frame, by its name.
    pub reason: Option<&'static str>,
    pub transparency: Option<f64>,
    pub hfr_ratio: Option<f64>,
    pub worth: Option<f64>,
}

impl GradeExport {
    /// Of a frame nobody has graded.
    pub const UNGRADED: Self = Self {
        verdict: "ungraded",
        reason: None,
        transparency: None,
        hfr_ratio: None,
        worth: None,
    };

    /// The five cards, in header order. A figure the grade does not have
    /// leaves its card without a value.
    #[must_use]
    pub fn cards(&self) -> Vec<Keyword> {
        let text = |value: &str| KeywordValue::Str(value.to_owned());
        let real = |value: Option<f64>| value.map_or(KeywordValue::Undefined, KeywordValue::Float);
        let reason = self.reason.map_or(KeywordValue::Undefined, text);
        let mut cards = Cards::default();
        cards.push("RPGRADE", text(self.verdict), "verdict on the frame");
        cards.push("RPREASON", reason, "metric that rejected the frame");
        cards.push(
            "RPTRANSP",
            real(self.transparency),
            "share of a clear sky's starlight, 0 to 1",
        );
        cards.push(
            "RPHFRREL",
            real(self.hfr_ratio),
            "HFR over the median of the frames around it",
        );
        cards.push(
            "RPWORTH",
            real(self.worth),
            "worth against a clear frame of its run",
        );
        cards.0
    }
}

/// Whether the header at `fits_path` carries `cards`, read only:
/// [`HeaderStatus::Behind`] where it carries others. Blocking.
#[must_use]
pub fn compare(fits_path: &Path, document_id: &str, cards: &[Keyword]) -> HeaderStatus {
    let held = File::open(fits_path)
        .map_err(FitsError::Io)
        .and_then(|mut file| {
            let header = confirmed(&mut file, document_id)?;
            header.map(|header| header.compare(cards)).transpose()
        });
    status(fits_path, held, HeaderStatus::Behind)
}

/// Overwrite the cards of the header at `fits_path` with `cards` in place,
/// and leave a file alone that carries them already. Blocking.
///
/// The header is confirmed and its cards are found again on the handle that
/// writes, so the write lands in the file it was meant for. It is on the
/// disk when this answers [`HeaderStatus::Written`].
#[must_use]
pub fn overwrite(fits_path: &Path, document_id: &str, cards: &[Keyword]) -> HeaderStatus {
    let held = OpenOptions::new()
        .read(true)
        .write(true)
        .open(fits_path)
        .map_err(FitsError::Io)
        .and_then(|mut file| {
            let Some(header) = confirmed(&mut file, document_id)? else {
                return Ok(None);
            };
            let held = header.overwrite(&mut file, cards)?;
            file.sync_data()?;
            Ok(Some(held))
        });
    status(fits_path, held, HeaderStatus::Written)
}

/// The header of `file`, if its `DOC_ID` names `document_id`.
fn confirmed(file: &mut File, document_id: &str) -> Result<Option<PrimaryHeader>, FitsError> {
    let header = PrimaryHeader::read(file)?;
    let named = header.keyword(DOC_ID_KEY)?;
    let is_its = matches!(named, Some(KeywordValue::Str(id)) if id == document_id);
    Ok(is_its.then_some(header))
}

/// What became of the header, `None` for one that is not the frame's.
/// `of_different` is what other cards than the wanted come to.
fn status(
    fits_path: &Path,
    held: Result<Option<HeldCards>, FitsError>,
    of_different: HeaderStatus,
) -> HeaderStatus {
    match held {
        Ok(Some(HeldCards::Equal)) => HeaderStatus::Written,
        Ok(Some(HeldCards::Different)) => of_different,
        Ok(Some(HeldCards::Absent)) => HeaderStatus::Unreserved,
        Ok(None) => HeaderStatus::Unconfirmed,
        // Another process can hold the file for now.
        Err(FitsError::Io(e)) if e.kind() != ErrorKind::NotFound => {
            warn!(fits_path = %fits_path.display(), error = %e, "a frame's FITS header is left behind its grade");
            HeaderStatus::Behind
        }
        Err(e) => {
            debug!(fits_path = %fits_path.display(), error = %e, "no FITS header to take a frame's grade");
            HeaderStatus::Unconfirmed
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::persistence::write_fits_u16;

    const ID: &str = "550e8400-e29b-41d4-a716-446655440000";

    const REJECTED: GradeExport = GradeExport {
        verdict: "rejected",
        reason: Some("background_rise"),
        transparency: Some(0.87),
        hfr_ratio: Some(1.02),
        worth: None,
    };

    /// A frame of document [`ID`] with `cards` in its header.
    async fn frame(cards: &[Keyword]) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("frame.fits");
        write_fits_u16(&path, &[1, 2, 3, 4], 2, 2, ID, cards)
            .await
            .unwrap();
        (dir, path)
    }

    /// The five cards in the file, as text without the padding.
    fn held(path: &Path) -> Vec<String> {
        let bytes = std::fs::read(path).unwrap();
        bytes
            .as_chunks::<80>()
            .0
            .iter()
            .skip_while(|card| !card.starts_with(b"RPGRADE "))
            .take(5)
            .map(|card| std::str::from_utf8(card).unwrap().trim_end().to_owned())
            .collect()
    }

    #[tokio::test]
    async fn a_reserved_header_takes_a_grade_and_then_carries_it() {
        let (_dir, path) = frame(&GradeExport::UNGRADED.cards()).await;
        assert_eq!(
            held(&path),
            [
                "RPGRADE = 'ungraded' / verdict on the frame",
                "RPREASON=                      / metric that rejected the frame",
                "RPTRANSP=                      / share of a clear sky's starlight, 0 to 1",
                "RPHFRREL=                      / HFR over the median of the frames around it",
                "RPWORTH =                      / worth against a clear frame of its run",
            ]
        );
        let cards = REJECTED.cards();
        assert_eq!(compare(&path, ID, &cards), HeaderStatus::Behind);
        assert_eq!(overwrite(&path, ID, &cards), HeaderStatus::Written);
        assert_eq!(
            held(&path),
            [
                "RPGRADE = 'rejected' / verdict on the frame",
                "RPREASON= 'background_rise' / metric that rejected the frame",
                "RPTRANSP=     8.7000000000E-01 / share of a clear sky's starlight, 0 to 1",
                "RPHFRREL=     1.0200000000E+00 / HFR over the median of the frames around it",
                "RPWORTH =                      / worth against a clear frame of its run",
            ]
        );
        assert_eq!(compare(&path, ID, &cards), HeaderStatus::Written);
        assert_eq!(overwrite(&path, ID, &cards), HeaderStatus::Written);
    }

    #[tokio::test]
    async fn a_header_without_the_cards_is_unreserved() {
        let (_dir, path) = frame(&[]).await;
        let before = std::fs::read(&path).unwrap();
        assert_eq!(
            compare(&path, ID, &REJECTED.cards()),
            HeaderStatus::Unreserved
        );
        assert_eq!(
            overwrite(&path, ID, &REJECTED.cards()),
            HeaderStatus::Unreserved
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[tokio::test]
    async fn a_file_that_is_not_the_frames_is_unconfirmed_and_kept() {
        let other = "5b0d1c52-6f1c-4d0e-9d6f-0d9b6c1f2a3e";
        let (dir, path) = frame(&GradeExport::UNGRADED.cards()).await;
        let before = std::fs::read(&path).unwrap();
        let text = dir.path().join("text.fits");
        std::fs::write(&text, b"no FITS file").unwrap();
        for (path, id) in [
            (&path, other),
            (&text, ID),
            (&dir.path().join("gone.fits"), ID),
        ] {
            assert_eq!(
                compare(path, id, &REJECTED.cards()),
                HeaderStatus::Unconfirmed
            );
            assert_eq!(
                overwrite(path, id, &REJECTED.cards()),
                HeaderStatus::Unconfirmed
            );
        }
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[tokio::test]
    async fn a_file_that_cannot_be_written_to_is_behind() {
        let (_dir, path) = frame(&GradeExport::UNGRADED.cards()).await;
        let writable = std::fs::metadata(&path).unwrap().permissions();
        let mut protected = writable.clone();
        protected.set_readonly(true);
        std::fs::set_permissions(&path, protected).unwrap();
        let status = overwrite(&path, ID, &REJECTED.cards());
        std::fs::set_permissions(&path, writable).unwrap();
        assert_eq!(status, HeaderStatus::Behind);
        assert_eq!(
            compare(&path, ID, &GradeExport::UNGRADED.cards()),
            HeaderStatus::Written
        );
    }

    /// What a program that shares a file for reading only does on Windows.
    #[cfg(windows)]
    #[tokio::test]
    async fn a_file_another_process_holds_is_behind_until_it_lets_go() {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        let (_dir, path) = frame(&GradeExport::UNGRADED.cards()).await;
        let holder = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&path)
            .unwrap();
        assert_eq!(
            overwrite(&path, ID, &REJECTED.cards()),
            HeaderStatus::Behind
        );
        drop(holder);
        assert_eq!(
            overwrite(&path, ID, &REJECTED.cards()),
            HeaderStatus::Written
        );
    }

    /// The same grade is the same bytes, as a file left alone needs.
    #[test]
    fn a_figure_reads_back_as_the_card_holds_it() {
        use rp_fits::writer::{real_as_written, write_u8_image};
        for figure in [0.0, -0.0, 1.0 / 3.0, 0.95 * 0.95 / 1.04, 1e-12, 1.0] {
            let export = GradeExport {
                worth: Some(figure),
                ..REJECTED
            };
            let mut bytes = Vec::new();
            write_u8_image(&mut bytes, &[0], 1, 1, &export.cards()).unwrap();
            let header = PrimaryHeader::read(&mut std::io::Cursor::new(&bytes)).unwrap();
            assert_eq!(
                header.keyword("RPWORTH").unwrap(),
                Some(KeywordValue::Float(real_as_written(figure)))
            );
            assert_eq!(header.compare(&export.cards()).unwrap(), HeldCards::Equal);
        }
    }

    /// Cut by the end of the card, a comment would say half of it.
    #[test]
    fn every_comment_fits_beside_the_longest_value() {
        let longest = GradeExport {
            reason: Some("star_count_ratio"),
            worth: Some(0.5),
            ..REJECTED
        };
        let mut bytes = Vec::new();
        rp_fits::writer::write_u8_image(&mut bytes, &[0], 1, 1, &longest.cards()).unwrap();
        for end in [
            "verdict on the frame",
            "metric that rejected the frame",
            "0 to 1",
            "the frames around it",
            "its run",
        ] {
            let card = bytes.as_chunks::<80>().0.iter().find(|card| {
                std::str::from_utf8(&card[..])
                    .unwrap()
                    .trim_end()
                    .ends_with(end)
            });
            assert!(card.is_some(), "{end}");
        }
    }
}
