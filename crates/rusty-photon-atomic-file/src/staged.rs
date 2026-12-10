//! The staged file and the rename that puts it in place.

use std::io;
use std::path::Path;

/// The mode a staged file is created with (Unix; Windows has no mode bits to set).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CreateMode {
    /// `0o600`, before the umask.
    Private,
    /// `0o666`, before the umask: what `std::fs::File::create` gives a new file.
    Readable,
}

/// A file staged in the directory of the file it is to replace, for [`persist_replacing`] to
/// rename into place. Dropping it removes the file.
///
/// On Windows the staged file shares delete access only, so no other process can open it to read
/// or write while it is staged. A process that walks the directory on its own schedule — a sync
/// client, an indexer — and comes across the file mid-write is refused, and finds it again under
/// its final name. Had it held the file open without delete sharing, the rename would be refused
/// with a sharing violation until it let go. The rename itself opens the file for delete, which
/// that sharing admits. On Unix a rename does not depend on who else holds the file open; there
/// the file is created `0o600`, before the umask.
///
/// The file is created exclusively under a random name, so a file or symlink already at that
/// name fails the create rather than being written through.
#[derive(Debug)]
pub struct StagedFile(pub(crate) tempfile::NamedTempFile);

impl StagedFile {
    /// Create an empty staged file, uniquely named, in `dir`.
    ///
    /// # Errors
    ///
    /// Returns the I/O error from creating the file.
    pub fn new_in(dir: &Path) -> io::Result<Self> {
        Self::create(dir, CreateMode::Private)
    }

    pub(crate) fn create(dir: &Path, mode: CreateMode) -> io::Result<Self> {
        create_staged(dir, mode).map(Self)
    }

    /// The open staged file.
    #[must_use]
    pub fn as_file(&self) -> &std::fs::File {
        self.0.as_file()
    }

    /// The open staged file, to write through.
    pub fn as_file_mut(&mut self) -> &mut std::fs::File {
        self.0.as_file_mut()
    }

    /// The staged file's path.
    #[must_use]
    pub fn path(&self) -> &Path {
        self.0.path()
    }
}

impl io::Write for StagedFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        io::Write::write(&mut self.0, buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        io::Write::flush(&mut self.0)
    }
}

/// Create a staged file sharing delete access only (see [`StagedFile`]), with the temporary
/// attribute `tempfile` gives the files it stages. Windows has no mode bits, so `mode` changes
/// nothing here.
#[cfg(windows)]
fn create_staged(dir: &Path, _mode: CreateMode) -> io::Result<tempfile::NamedTempFile> {
    use std::os::windows::fs::OpenOptionsExt as _;

    // Win32 `FILE_SHARE_DELETE` and `FILE_ATTRIBUTE_TEMPORARY`.
    const FILE_SHARE_DELETE: u32 = 0x0000_0004;
    const FILE_ATTRIBUTE_TEMPORARY: u32 = 0x0000_0100;

    tempfile::Builder::new().make_in(dir, |path| {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .share_mode(FILE_SHARE_DELETE)
            .attributes(FILE_ATTRIBUTE_TEMPORARY)
            .open(path)
    })
}

/// Create a staged file with `mode`'s bits, which the umask then narrows, as `open(2)` does.
#[cfg(unix)]
fn create_staged(dir: &Path, mode: CreateMode) -> io::Result<tempfile::NamedTempFile> {
    use std::os::unix::fs::PermissionsExt as _;

    let bits = match mode {
        CreateMode::Private => 0o600,
        CreateMode::Readable => 0o666,
    };
    tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(bits))
        .tempfile_in(dir)
}

#[cfg(not(any(unix, windows)))]
fn create_staged(dir: &Path, _mode: CreateMode) -> io::Result<tempfile::NamedTempFile> {
    tempfile::NamedTempFile::new_in(dir)
}

/// Rename the staged file onto `path`, replacing the file there — even one another process holds
/// open for reading.
///
/// Every write that stages a file to replace another commits through this, and `clippy.toml`
/// disallows `tempfile`'s `persist` in its favour.
///
/// On Windows `persist` is a bare `MoveFileExW`, which is refused with `ERROR_ACCESS_DENIED` while
/// any other handle holds the destination open (a reader of the file, a test polling it, an
/// indexer). [`std::fs::rename`] retries that refusal with a POSIX-semantics rename, which
/// replaces the file the way `rename(2)` does: the reader keeps the contents it opened. A reader
/// that opened the destination without delete sharing still refuses the replace.
///
/// The caller stages the file in `path`'s directory, and syncs the file before the rename and
/// the directory after it where it wants the write durable. The staged file stays open until the
/// rename has landed, and on Windows no other process can open it meanwhile, so nothing that
/// scans the directory holds it open against the rename. A symlink at `path` is replaced by the
/// file, never written through.
///
/// # Errors
///
/// Returns the error from clearing the staged file's temporary attribute (Windows) or from the
/// rename. The staged file is removed either way. When the removal after a failed rename fails
/// too, the error says so and names the staged file left behind.
pub fn persist_replacing(staged: StagedFile, path: &Path) -> io::Result<()> {
    // `keep` disarms the drop guard and, on Windows, clears the temporary-file attribute the file
    // is created with; when it fails, the `NamedTempFile` it hands back drops and removes the
    // file.
    let (file, staged) = staged.0.keep().map_err(|e| e.error)?;
    let renamed = std::fs::rename(&staged, path);
    drop(file);
    match renamed {
        Ok(()) => Ok(()),
        // The staged file holds nothing the destination needs. One that cannot be removed stays
        // beside the destination, so the error names it.
        Err(e) => match std::fs::remove_file(&staged) {
            Ok(()) => Err(e),
            Err(removal) => Err(io::Error::new(
                e.kind(),
                format!(
                    "{e}; the staged file {} is left behind: {removal}",
                    staged.display()
                ),
            )),
        },
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::tests::entry_names;
    use std::io::Write as _;

    /// A staged file in `dir` holding `body`.
    fn staged(dir: &Path, body: &[u8]) -> StagedFile {
        let mut tmp = StagedFile::new_in(dir).unwrap();
        tmp.write_all(body).unwrap();
        tmp
    }

    #[test]
    fn dropping_a_staged_file_removes_it() {
        let dir = tempfile::tempdir().unwrap();

        drop(staged(dir.path(), b"new"));

        assert_eq!(entry_names(dir.path()), Vec::<String>::new());
    }

    /// The most permissive opener there is, one sharing read, write and delete, is refused while
    /// the file is staged.
    #[cfg(windows)]
    #[test]
    fn no_other_opener_can_open_a_staged_file() {
        const ERROR_SHARING_VIOLATION: i32 = 32;
        let dir = tempfile::tempdir().unwrap();
        let tmp = staged(dir.path(), b"new");

        let err = std::fs::File::open(tmp.path()).unwrap_err();

        assert_eq!(err.raw_os_error(), Some(ERROR_SHARING_VIOLATION), "{err}");
    }

    #[test]
    fn persist_replacing_replaces_a_file_a_reader_holds_open() {
        use std::io::Read as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.json");
        std::fs::write(&path, "old").unwrap();
        let mut reader = std::fs::File::open(&path).unwrap();

        persist_replacing(staged(dir.path(), b"new"), &path).unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
        let mut held = String::new();
        reader.read_to_string(&mut held).unwrap();
        assert_eq!(held, "old", "the reader keeps the file it opened");
    }

    #[test]
    fn persist_replacing_failure_removes_the_staged_file() {
        let dir = tempfile::tempdir().unwrap();
        // A directory at the destination refuses the rename on every platform.
        let path = dir.path().join("s.json");
        std::fs::create_dir(&path).unwrap();

        persist_replacing(staged(dir.path(), b"new"), &path).unwrap_err();

        assert_eq!(entry_names(dir.path()), vec!["s.json"]);
    }

    #[cfg(unix)]
    #[test]
    fn persist_replacing_failure_names_a_staged_file_it_cannot_remove() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let tmp = staged(dir.path(), b"new");
        let staged_path = tmp.path().to_path_buf();
        // A read-only directory refuses both the rename and the removal.
        let writable = std::fs::metadata(dir.path()).unwrap().permissions();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o555)).unwrap();

        let err = persist_replacing(tmp, &dir.path().join("s.json")).unwrap_err();

        std::fs::set_permissions(dir.path(), writable).unwrap();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "{err}");
        let left_behind = format!("the staged file {} is left behind", staged_path.display());
        assert!(err.to_string().contains(&left_behind), "{err}");
        assert!(staged_path.exists());
    }
}
