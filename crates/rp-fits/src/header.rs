//! The primary header of an existing file: its cards compared with others,
//! and overwritten in place.
//!
//! A header card is 80 bytes wherever it stands, so a card can take
//! another value without moving anything else in the file.
//! [`PrimaryHeader::overwrite`] does that for a run of cards that stand next
//! to each other, in one write, and leaves a file alone that holds them
//! already. It adds no card: a run the header does not have is
//! [`HeldCards::Absent`].

use std::io::{Cursor, ErrorKind, Read, Seek, SeekFrom, Write};

use crate::error::FitsError;
use crate::reader::read_primary_keyword;
use crate::writer::{card_bytes, Keyword, KeywordValue, BLOCK_SIZE, CARD_SIZE};

/// Length of the keyword at the start of a card.
const KEY_SIZE: usize = 8;

/// What a header holds of a run of cards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeldCards {
    /// The keywords do not stand next to each other in that order.
    Absent,
    /// The very cards, byte for byte.
    Equal,
    /// The keywords, with another value or comment on at least one.
    Different,
}

/// The cards of a file's primary header, as they were read.
#[derive(Debug, Clone)]
pub struct PrimaryHeader {
    /// Whole blocks, the last one with the `END` card.
    bytes: Vec<u8>,
}

const fn cards_in(bytes: &[u8]) -> &[[u8; CARD_SIZE]] {
    bytes.as_chunks().0
}

impl PrimaryHeader {
    /// Read the header at the start of `reader`, and none of the data after
    /// it.
    ///
    /// # Errors
    ///
    /// [`FitsError::MalformedHeader`] where the stream does not begin with a
    /// `SIMPLE` card, holds a byte no card can, or ends before an `END`
    /// card, and [`FitsError::Io`] where it cannot be read.
    pub fn read<R: Read + Seek>(reader: &mut R) -> Result<Self, FitsError> {
        reader.seek(SeekFrom::Start(0))?;
        let mut bytes = Vec::new();
        loop {
            let mut block = [0_u8; BLOCK_SIZE];
            reader.read_exact(&mut block).map_err(|e| match e.kind() {
                ErrorKind::UnexpectedEof => {
                    FitsError::MalformedHeader("no END card before the end of the file".into())
                }
                _ => FitsError::Io(e),
            })?;
            // Ends the read of a file that is no FITS file at once.
            if bytes.is_empty() && !block.starts_with(b"SIMPLE  ") {
                return Err(FitsError::MalformedHeader("no SIMPLE card".into()));
            }
            if block.iter().any(|byte| !(0x20..=0x7E).contains(byte)) {
                return Err(FitsError::MalformedHeader(
                    "a byte outside printable ASCII before the END card".into(),
                ));
            }
            bytes.extend_from_slice(&block);
            if cards_in(&block)
                .iter()
                .any(|card| card.starts_with(b"END     "))
            {
                return Ok(Self { bytes });
            }
        }
    }

    /// The value of `key`, as
    /// [`read_primary_keyword`](crate::reader::read_primary_keyword) reads
    /// it.
    ///
    /// # Errors
    ///
    /// As [`read_primary_keyword`](crate::reader::read_primary_keyword).
    pub fn keyword(&self, key: &str) -> Result<Option<KeywordValue>, FitsError> {
        read_primary_keyword(Cursor::new(self.bytes.as_slice()), key)
    }

    /// What the header holds of `cards`.
    ///
    /// # Errors
    ///
    /// [`FitsError::InvalidKeyword`] where one of `cards` does not fit in a
    /// card.
    pub fn compare(&self, cards: &[Keyword]) -> Result<HeldCards, FitsError> {
        Ok(self.locate(&card_bytes(cards)?).0)
    }

    /// Write `cards` over those of the same keywords in `file`, the file
    /// this header was read from, in one write. What the header held
    /// before: nothing is written unless that is [`HeldCards::Different`].
    ///
    /// # Errors
    ///
    /// As [`compare`](Self::compare), and [`FitsError::Io`] where the write
    /// fails. Some of the cards can have been written then.
    pub fn overwrite<F: Write + Seek>(
        &self,
        file: &mut F,
        cards: &[Keyword],
    ) -> Result<HeldCards, FitsError> {
        let wanted = card_bytes(cards)?;
        let (held, offset) = self.locate(&wanted);
        if held == HeldCards::Different {
            file.seek(SeekFrom::Start(offset))?;
            file.write_all(&wanted)?;
            file.flush()?;
        }
        Ok(held)
    }

    /// What the header holds of the cards `wanted`, and where the run of
    /// their keywords starts.
    fn locate(&self, wanted: &[u8]) -> (HeldCards, u64) {
        let has_keys = |held: &[u8]| {
            cards_in(held)
                .iter()
                .zip(cards_in(wanted))
                .all(|(held, wanted)| held.get(..KEY_SIZE) == wanted.get(..KEY_SIZE))
        };
        for offset in (0..self.bytes.len()).step_by(CARD_SIZE) {
            let run = self
                .bytes
                .get(offset..)
                .and_then(|rest| rest.get(..wanted.len()));
            if let (Some(run), Ok(offset)) =
                (run.filter(|run| has_keys(run)), u64::try_from(offset))
            {
                let is_equal = run == wanted;
                let held = if is_equal {
                    HeldCards::Equal
                } else {
                    HeldCards::Different
                };
                return (held, offset);
            }
        }
        (HeldCards::Absent, 0)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::reader::read_primary_as_i32;
    use crate::writer::write_u16_image;

    fn text(key: &str, value: &str) -> Keyword {
        Keyword::new(key, KeywordValue::Str(value.into())).unwrap()
    }

    fn real(key: &str, value: f64) -> Keyword {
        Keyword::new(key, KeywordValue::Float(value)).unwrap()
    }

    fn undefined(key: &str) -> Keyword {
        Keyword::new(key, KeywordValue::Undefined)
            .unwrap()
            .with_comment("a figure")
    }

    fn reserved() -> Vec<Keyword> {
        vec![text("STATE", "open"), undefined("WHY"), undefined("FIGURE")]
    }

    fn settled() -> Vec<Keyword> {
        vec![
            text("STATE", "closed"),
            text("WHY", "a reason of some length"),
            real("FIGURE", 0.87),
        ]
    }

    /// A 2 × 2 image whose header holds `before` other cards, then `cards`,
    /// then one more.
    fn file(before: usize, cards: &[Keyword]) -> Cursor<Vec<u8>> {
        let mut extra: Vec<Keyword> = (0..before)
            .map(|number| text(&format!("K{number}"), "x"))
            .collect();
        extra.extend_from_slice(cards);
        extra.push(text("LAST", "one"));
        let mut bytes = Vec::new();
        write_u16_image(&mut bytes, &[1, 2, 3, 4], 2, 2, &extra).unwrap();
        Cursor::new(bytes)
    }

    fn read(file: &mut Cursor<Vec<u8>>) -> PrimaryHeader {
        PrimaryHeader::read(file).unwrap()
    }

    /// The offsets at which two files of one length differ.
    fn differences(a: &[u8], b: &[u8]) -> Vec<usize> {
        assert_eq!(a.len(), b.len());
        (0..a.len()).filter(|at| a[*at] != b[*at]).collect()
    }

    /// In the first block, and across the end of one: a block holds 36
    /// cards, and seven stand before the first `K` card.
    #[test]
    fn overwriting_changes_the_cards_and_no_other_byte() {
        for before in [0, 27, 60] {
            let mut file = file(before, &reserved());
            let original = file.get_ref().clone();
            let header = read(&mut file);
            assert_eq!(header.compare(&settled()).unwrap(), HeldCards::Different);
            let held = header.overwrite(&mut file, &settled()).unwrap();
            assert_eq!(held, HeldCards::Different);

            let start = (7 + before) * CARD_SIZE;
            let run = start..start + 3 * CARD_SIZE;
            let changed = differences(&original, file.get_ref());
            assert_ne!(changed, [0; 0]);
            assert!(
                changed.iter().all(|at| run.contains(at)),
                "{before}: {changed:?}"
            );

            let after = read(&mut file);
            assert_eq!(after.compare(&settled()).unwrap(), HeldCards::Equal);
            assert_eq!(
                after.keyword("STATE").unwrap(),
                Some(KeywordValue::Str("closed".into()))
            );
            assert_eq!(
                after.keyword("FIGURE").unwrap(),
                Some(KeywordValue::Float(0.87))
            );
            assert_eq!(
                after.keyword("LAST").unwrap(),
                Some(KeywordValue::Str("one".into()))
            );
            file.set_position(0);
            assert_eq!(read_primary_as_i32(file).unwrap().0, [1, 2, 3, 4]);
        }
    }

    #[test]
    fn a_value_can_be_taken_back() {
        let mut file = file(3, &reserved());
        let original = file.get_ref().clone();
        read(&mut file).overwrite(&mut file, &settled()).unwrap();
        read(&mut file).overwrite(&mut file, &reserved()).unwrap();
        assert_eq!(*file.get_ref(), original);
    }

    /// A file that cannot be written to, so a write would be an error.
    struct ReadOnly;

    impl Write for ReadOnly {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(ErrorKind::PermissionDenied.into())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Seek for ReadOnly {
        fn seek(&mut self, _: SeekFrom) -> std::io::Result<u64> {
            Ok(0)
        }
    }

    #[test]
    fn cards_that_are_there_already_are_not_written() {
        let header = read(&mut file(2, &settled()));
        let held = header.overwrite(&mut ReadOnly, &settled()).unwrap();
        assert_eq!(held, HeldCards::Equal);
        let refused = header.overwrite(&mut ReadOnly, &reserved()).unwrap_err();
        assert!(matches!(refused, FitsError::Io(_)), "{refused:?}");
    }

    #[test]
    fn keywords_that_do_not_stand_together_in_order_are_absent() {
        let mut swapped = reserved();
        swapped.swap(1, 2);
        let mut parted = reserved();
        parted.insert(1, text("BETWEEN", "x"));
        for cards in [&[][..], &reserved()[..2], &swapped, &parted] {
            let mut file = file(1, cards);
            let original = file.get_ref().clone();
            let header = read(&mut file);
            assert_eq!(header.compare(&settled()).unwrap(), HeldCards::Absent);
            let held = header.overwrite(&mut file, &settled()).unwrap();
            assert_eq!(held, HeldCards::Absent);
            assert_eq!(*file.get_ref(), original);
        }
    }

    #[test]
    fn what_is_no_header_is_refused() {
        let whole = file(0, &reserved()).into_inner();
        let mut binary = whole.clone();
        binary[200] = 0;
        let mut endless = whole;
        let end = endless.windows(8).position(|at| at == b"END     ").unwrap();
        endless[end..end + 3].copy_from_slice(b"XYZ");
        endless.truncate(BLOCK_SIZE);
        for (bytes, message) in [
            (vec![b'x'; BLOCK_SIZE], "no SIMPLE card"),
            (binary, "outside printable ASCII"),
            (endless, "no END card"),
            (b"SIMPLE".to_vec(), "no END card"),
        ] {
            let refused = PrimaryHeader::read(&mut Cursor::new(bytes)).unwrap_err();
            assert!(
                matches!(refused, FitsError::MalformedHeader(_)),
                "{refused:?}"
            );
            assert!(refused.to_string().contains(message), "{refused}");
        }
    }

    /// A directory opens for reading on Unix and then cannot be read.
    #[cfg(unix)]
    #[test]
    fn a_read_that_fails_is_an_io_error() {
        let dir = tempfile::tempdir().unwrap();
        let mut opened = std::fs::File::open(dir.path()).unwrap();
        let refused = PrimaryHeader::read(&mut opened).unwrap_err();
        assert!(matches!(refused, FitsError::Io(_)), "{refused:?}");
    }
}
