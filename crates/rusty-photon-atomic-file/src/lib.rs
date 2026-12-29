//! Atomic whole-file writes for rusty-photon.
//!
//! Every file a service replaces whole — a FITS frame, a sidecar, a config, a state record, a
//! key — is written here: staged in a [`StagedFile`] beside the destination, synced, given the
//! replaced file's owner and mode, renamed over the destination with [`persist_replacing`], and
//! the directory synced. A crash or power cut leaves the old file or the new one, whole, never a
//! partial one under the file's name. [`AtomicWrite`] picks the mode a new file gets and whether
//! the write is synced; [`write`] is the default: private, synced. See
//! `docs/crates/rusty-photon-atomic-file.md`.

#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
// Curated test-scope allow list — documented in the root Cargo.toml [workspace.lints] block.
#![cfg_attr(
    test,
    allow(
        clippy::needless_pass_by_ref_mut,
        clippy::needless_pass_by_value,
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        clippy::used_underscore_binding,
        clippy::significant_drop_tightening,
        clippy::significant_drop_in_scrutinee,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        clippy::cast_possible_wrap,
        clippy::suboptimal_flops,
        clippy::too_many_lines,
        clippy::option_if_let_else,
        clippy::match_same_arms,
        clippy::float_cmp,
        clippy::similar_names,
        clippy::struct_excessive_bools,
    )
)]

mod staged;

use std::io::{self, Write as _};
use std::path::Path;

use staged::CreateMode;
pub use staged::{persist_replacing, StagedFile};

/// The mode a written file ends up with (Unix; Windows has no mode bits to set).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// A new file is `0o600`; a replaced file keeps its mode.
    Private,
    /// A new file gets `0o666` less the umask; a replaced file keeps its mode.
    Readable,
    /// `0o600`, new or replaced.
    Restricted,
}

/// How a whole-file write is made. [`AtomicWrite::new`] is private and synced; each method
/// changes one thing.
///
/// Every write creates `path`'s missing parent directories, stages the body beside `path`,
/// renames it into place with [`persist_replacing`], and on Unix keeps the replaced file's owner
/// (a privileged caller never leaves a file the owning service cannot read; one that cannot keep
/// the owner fails with `PermissionDenied` rather than changing who owns the file). A synced
/// write also syncs the file before the rename and the directory after it (Unix), so the write
/// survives a power cut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub struct AtomicWrite {
    mode: Mode,
    synced: bool,
}

impl Default for AtomicWrite {
    fn default() -> Self {
        Self::new()
    }
}

impl AtomicWrite {
    /// A private, synced write: a new file is `0o600` (before the umask), a replaced file keeps
    /// its mode, and the write survives a power cut.
    pub const fn new() -> Self {
        Self {
            mode: Mode::Private,
            synced: true,
        }
    }

    /// A new file gets `0o666` less the umask, as `std::fs::File::create` gives it, instead of
    /// `0o600`: for a file other users must read, such as a certificate. A replaced file still
    /// keeps its mode.
    pub const fn readable(self) -> Self {
        Self {
            mode: Mode::Readable,
            ..self
        }
    }

    /// The file is `0o600` whether it is new or replaced, for a secret such as a private key.
    ///
    /// The staged file is created `0o600`, so the bytes never exist under a looser mode. A
    /// replaced regular file's owner is kept; a symlink at `path` lends nothing, neither its own
    /// owner nor its target's, and the file that replaces it belongs to the writer.
    pub const fn restricted(self) -> Self {
        Self {
            mode: Mode::Restricted,
            ..self
        }
    }

    /// Neither the file nor the directory is synced: the rename is still atomic, so a reader
    /// sees the old file or the new one, but a power cut can lose the write. For data that can
    /// be rebuilt, such as a cache.
    pub const fn unsynced(self) -> Self {
        Self {
            synced: false,
            ..self
        }
    }

    /// Replace the file at `path` with `body`, or create it.
    ///
    /// # Errors
    ///
    /// Returns [`io::ErrorKind::InvalidInput`] if `path` has no parent directory, and otherwise
    /// the I/O error from creating the parent directories, staging, writing, keeping the owner
    /// or mode, syncing, or the rename.
    pub fn write(self, path: &Path, body: &[u8]) -> io::Result<()> {
        self.write_with(path, |w| w.write_all(body))
    }

    /// Replace the file at `path` with what `build` writes, or create it. For a body produced by
    /// a streaming writer, such as a FITS image.
    ///
    /// # Errors
    ///
    /// Returns what `build` returns, and otherwise [`write`](Self::write)'s errors.
    pub fn write_with<E, F>(self, path: &Path, build: F) -> Result<(), E>
    where
        E: From<io::Error>,
        F: FnOnce(&mut dyn io::Write) -> Result<(), E>,
    {
        let parent = staging_dir(path)?;
        let mut staged = StagedFile::create(parent, self.create_mode())?;
        build(&mut staged)?;
        staged.flush()?;
        keep_owner_and_mode(self.mode, path, &staged)?;
        if self.synced {
            staged.as_file().sync_all()?;
        }
        persist_replacing(staged, path)?;
        if self.synced {
            sync_dir(parent)?;
        }
        Ok(())
    }

    /// Create the file at `path` holding `body`, unless a file is already there.
    ///
    /// Returns whether the file was written. An existing file is never touched: the final step
    /// is an atomic no-clobber link, so even a file created between the check and the write
    /// survives intact.
    ///
    /// # Errors
    ///
    /// Returns [`write`](Self::write)'s errors, except that an existing file is `Ok(false)`.
    pub fn write_if_absent(self, path: &Path, body: &[u8]) -> io::Result<bool> {
        if path.exists() {
            return Ok(false);
        }
        let parent = staging_dir(path)?;
        let mut staged = StagedFile::create(parent, self.create_mode())?;
        staged.write_all(body)?;
        staged.flush()?;
        keep_owner_and_mode(self.mode, path, &staged)?;
        if self.synced {
            staged.as_file().sync_all()?;
        }
        match staged.0.persist_noclobber(path) {
            Ok(_) => {
                if self.synced {
                    sync_dir(parent)?;
                }
                Ok(true)
            }
            Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
            Err(e) => Err(e.error),
        }
    }

    const fn create_mode(self) -> CreateMode {
        match self.mode {
            Mode::Readable => CreateMode::Readable,
            Mode::Private | Mode::Restricted => CreateMode::Private,
        }
    }
}

/// Replace the file at `path` with `body`, or create it: [`AtomicWrite::new`]'s private, synced
/// write.
///
/// # Errors
///
/// As [`AtomicWrite::write`].
pub fn write(path: &Path, body: &[u8]) -> io::Result<()> {
    AtomicWrite::new().write(path, body)
}

/// Carry the replaced file's owner, and its mode unless the write is restricted, over to the
/// staged file; a restricted write's file is exactly `0o600`, whatever the umask made of it.
#[cfg(unix)]
fn keep_owner_and_mode(mode: Mode, path: &Path, staged: &StagedFile) -> io::Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let original = if mode == Mode::Restricted {
        // A restricted write takes nothing from a symlink: following one would let a planted
        // link hand the secret to its target's owner.
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_symlink() => None,
            Ok(meta) => Some(meta),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        }
    } else {
        // Deliberately follows a symlinked file to its target: the target's attributes are what
        // a reader of the path effectively sees, while the link inode's are a fixed 0o777 and the
        // link creator's uid — exactly the wrong thing to stamp onto the regular file the rename
        // leaves in the link's place. The rename itself never follows the link, so the target is
        // only ever read, never written.
        match std::fs::metadata(path) {
            Ok(meta) => Some(meta),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        }
    };
    if let Some(original) = original {
        // Ownership before mode: chown clears setuid (and setgid on group-executable files) even
        // for root, so the mode must be applied to the final owner.
        let current = staged.as_file().metadata()?;
        if (current.uid(), current.gid()) != (original.uid(), original.gid()) {
            std::os::unix::fs::fchown(staged.as_file(), Some(original.uid()), Some(original.gid()))
                .map_err(|e| ownership_error(original.uid(), original.gid(), &e))?;
        }
        if mode != Mode::Restricted {
            staged
                .as_file()
                .set_permissions(std::fs::Permissions::from_mode(original.mode() & 0o7777))?;
        }
    }
    if mode == Mode::Restricted {
        staged
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

/// Windows has neither owners nor mode bits to carry.
#[cfg(not(unix))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "mirrors the fallible unix variant's signature"
)]
const fn keep_owner_and_mode(_mode: Mode, _path: &Path, _staged: &StagedFile) -> io::Result<()> {
    Ok(())
}

/// The directory `path` is staged in, created if missing: its parent, or the current directory
/// for a bare file name, so the rename stays on one filesystem.
fn staging_dir(path: &Path) -> io::Result<&Path> {
    let parent = match path.parent() {
        Some(p) if p.as_os_str().is_empty() => Path::new("."),
        Some(p) => p,
        None => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} has no parent directory to write in", path.display()),
            ))
        }
    };
    std::fs::create_dir_all(parent)?;
    Ok(parent)
}

#[cfg(unix)]
fn sync_dir(dir: &Path) -> io::Result<()> {
    std::fs::File::open(dir)?.sync_all()
}

/// Windows cannot open a directory as a regular file to sync it; a rename there is made durable
/// by the file system's own journal.
#[cfg(not(unix))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "mirrors the fallible unix variant's signature"
)]
const fn sync_dir(_dir: &Path) -> io::Result<()> {
    Ok(())
}

/// Sync the directory `dir`, so that the files a caller has renamed, created or removed in it stay
/// so across a power cut (Unix).
///
/// A write here syncs its own directory; this is for a caller whose step is a rename or a removal
/// rather than a write. On Windows, where the file system's own journal keeps a rename, it does
/// nothing.
///
/// # Errors
///
/// Returns the I/O error from opening or syncing the directory.
pub fn sync_directory(dir: &Path) -> io::Result<()> {
    sync_dir(dir)
}

/// Context for a failed ownership transfer: names the step and the owner being kept, so a
/// packaged-install failure is diagnosable from the write's error alone instead of a bare EPERM.
#[cfg(unix)]
fn ownership_error(uid: u32, gid: u32, e: &io::Error) -> io::Error {
    io::Error::new(
        e.kind(),
        format!("keeping the replaced file's owner {uid}:{gid}: {e}"),
    )
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    /// The names in `dir`, sorted.
    pub fn entry_names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[cfg(unix)]
    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o7777
    }

    #[test]
    fn write_replaces_the_file_and_leaves_no_staged_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.bin");
        std::fs::write(&path, b"old and longer").unwrap();

        write(&path, b"\x00new\n").unwrap();

        assert_eq!(std::fs::read(&path).unwrap(), b"\x00new\n");
        assert_eq!(entry_names(dir.path()), vec!["state.bin"]);
    }

    #[test]
    fn write_creates_missing_parent_directories() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("dir").join("data.bin");

        write(&path, b"hi").unwrap();

        assert_eq!(std::fs::read(&path).unwrap(), b"hi");
    }

    #[test]
    fn sync_directory_syncs_a_directory_that_is_there() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a"), b"x").unwrap();
        std::fs::rename(dir.path().join("a"), dir.path().join("b")).unwrap();

        sync_directory(dir.path()).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn sync_directory_reports_a_directory_that_is_not_there() {
        let dir = tempfile::tempdir().unwrap();

        let err = sync_directory(&dir.path().join("missing")).unwrap_err();

        assert_eq!(err.kind(), io::ErrorKind::NotFound, "{err}");
    }

    #[test]
    fn write_refuses_a_path_with_no_parent() {
        let err = write(Path::new("/"), b"x").unwrap_err();

        assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{err}");
    }

    #[test]
    fn write_with_streams_the_body() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("streamed.bin");

        AtomicWrite::new()
            .write_with(&path, |w| -> io::Result<()> {
                w.write_all(b"part1 ")?;
                w.write_all(b"part2")
            })
            .unwrap();

        assert_eq!(std::fs::read(&path).unwrap(), b"part1 part2");
    }

    #[test]
    fn a_failed_build_leaves_the_old_file_and_no_staged_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data.bin");
        std::fs::write(&path, b"old").unwrap();

        let err = AtomicWrite::new()
            .write_with(&path, |w| -> io::Result<()> {
                w.write_all(b"partial")?;
                Err(io::Error::other("the body could not be built"))
            })
            .unwrap_err();

        assert_eq!(err.to_string(), "the body could not be built");
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        assert_eq!(entry_names(dir.path()), vec!["data.bin"]);
    }

    #[test]
    fn an_unsynced_write_replaces_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.bin");
        std::fs::write(&path, b"old").unwrap();

        AtomicWrite::new().unsynced().write(&path, b"new").unwrap();

        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        assert_eq!(entry_names(dir.path()), vec!["cache.bin"]);
    }

    #[test]
    fn write_if_absent_writes_a_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.json");

        assert!(AtomicWrite::new().write_if_absent(&path, b"first").unwrap());

        assert_eq!(std::fs::read(&path).unwrap(), b"first");
        assert_eq!(entry_names(dir.path()), vec!["c.json"]);
    }

    #[test]
    fn write_if_absent_never_touches_an_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.json");
        std::fs::write(&path, b"mine").unwrap();

        assert!(!AtomicWrite::new()
            .write_if_absent(&path, b"default")
            .unwrap());

        assert_eq!(std::fs::read(&path).unwrap(), b"mine");
    }

    #[cfg(unix)]
    #[test]
    fn a_new_file_is_private_by_default() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new.bin");

        write(&path, b"x").unwrap();

        assert_eq!(mode_of(&path) & 0o077, 0, "mode {:o}", mode_of(&path));
    }

    #[cfg(unix)]
    #[test]
    fn a_readable_new_file_gets_the_mode_file_create_gives() {
        let dir = tempfile::tempdir().unwrap();
        let reference = dir.path().join("reference");
        std::fs::File::create(&reference).unwrap();
        let path = dir.path().join("cert.pem");

        AtomicWrite::new().readable().write(&path, b"x").unwrap();

        assert_eq!(mode_of(&path), mode_of(&reference));
    }

    #[cfg(unix)]
    #[test]
    fn a_replaced_file_keeps_its_mode() {
        use std::os::unix::fs::PermissionsExt;
        for write in [AtomicWrite::new(), AtomicWrite::new().readable()] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("c.json");
            std::fs::write(&path, "{}").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();

            write.write(&path, b"new").unwrap();

            assert_eq!(mode_of(&path), 0o640, "{write:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_restricted_write_is_0600_new_or_replaced() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let new = dir.path().join("new-key.pem");
        let replaced = dir.path().join("key.pem");
        std::fs::write(&replaced, "old").unwrap();
        std::fs::set_permissions(&replaced, std::fs::Permissions::from_mode(0o644)).unwrap();

        AtomicWrite::new().restricted().write(&new, b"KEY").unwrap();
        AtomicWrite::new()
            .restricted()
            .write(&replaced, b"KEY")
            .unwrap();

        assert_eq!(mode_of(&new), 0o600);
        assert_eq!(mode_of(&replaced), 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn a_restricted_write_replaces_a_symlink_and_leaves_its_target_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        std::fs::write(&target, "existing").unwrap();
        let link = dir.path().join("key.pem");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        AtomicWrite::new()
            .restricted()
            .write(&link, b"KEY")
            .unwrap();

        assert_eq!(std::fs::read(&target).unwrap(), b"existing");
        let meta = std::fs::symlink_metadata(&link).unwrap();
        assert!(meta.file_type().is_file(), "{meta:?}");
        assert_eq!(std::fs::read(&link).unwrap(), b"KEY");
        assert_eq!(mode_of(&link), 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn a_replaced_file_keeps_its_owner_and_setuid() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.json");
        std::fs::write(&path, "{}").unwrap();
        // Only root may hand a file to another owner, so the cross-owner case (a sudo'd doctor
        // rewriting the service user's config) is exercised on privileged runs (root CI
        // containers); unprivileged runs still pin the owner across the inode swap.
        let cross_owner = std::os::unix::fs::chown(&path, Some(12345), Some(12345)).is_ok();
        // The setuid bit doubles as an ordering probe: chown always clears it (setgid survives
        // on non-group-executable files), so it only survives a cross-owner write if the mode is
        // applied after the ownership transfer. Set after the chown above for the same reason.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o4640)).unwrap();
        let before = std::fs::metadata(&path).unwrap();

        write(&path, b"new").unwrap();

        let after = std::fs::metadata(&path).unwrap();
        assert_eq!(
            (after.uid(), after.gid()),
            (before.uid(), before.gid()),
            "owner must survive the rename (cross-owner run: {cross_owner})"
        );
        if cross_owner {
            assert_eq!((after.uid(), after.gid()), (12345, 12345));
        }
        assert_eq!(
            mode_of(&path),
            0o4640,
            "setuid must survive the ownership transfer (cross-owner run: {cross_owner})"
        );
    }

    /// A gid from `id -G` different from `primary`, if the environment has one. An owner may
    /// hand a file to any group they belong to, so this lets the ownership-transfer path run
    /// without privileges.
    #[cfg(unix)]
    fn supplementary_gid(primary: u32) -> Option<u32> {
        let out = std::process::Command::new("id").arg("-G").output().ok()?;
        String::from_utf8(out.stdout)
            .ok()?
            .split_whitespace()
            .filter_map(|g| g.parse().ok())
            .find(|g| *g != primary)
    }

    #[cfg(unix)]
    #[test]
    fn a_replaced_file_keeps_its_group() {
        use std::os::unix::fs::MetadataExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.json");
        std::fs::write(&path, "{}").unwrap();
        let primary = std::fs::metadata(&path).unwrap().gid();
        let Some(other) = supplementary_gid(primary) else {
            eprintln!("single-group environment; the cross-gid path needs the privileged tests");
            return;
        };
        // Sandboxes with a single-mapping user namespace (bazel's linux-sandbox) cannot express
        // the transfer at all (EINVAL); plain cargo runs and real machines can.
        if std::os::unix::fs::chown(&path, None, Some(other)).is_err() {
            eprintln!("environment cannot chgrp to a supplementary group; skipping");
            return;
        }

        write(&path, b"new").unwrap();

        assert_eq!(
            std::fs::metadata(&path).unwrap().gid(),
            other,
            "the staged file's primary gid must not replace the original's group"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_stat_error_on_the_replaced_path_fails_the_write() {
        #[cfg(target_os = "linux")]
        const ELOOP: i32 = 40;
        #[cfg(not(target_os = "linux"))]
        const ELOOP: i32 = 62;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.json");
        // A self-looping symlink: the only stat outcome that is neither success nor NotFound
        // and needs no privileges to set up.
        std::os::unix::fs::symlink("c.json", &path).unwrap();

        let err = write(&path, b"{}").unwrap_err();

        assert_eq!(err.raw_os_error(), Some(ELOOP), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn ownership_error_keeps_the_kind_and_names_the_owner() {
        let e = ownership_error(985, 985, &io::Error::from(io::ErrorKind::PermissionDenied));
        assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
        let msg = e.to_string();
        assert!(
            msg.contains("keeping the replaced file's owner 985:985"),
            "{msg}"
        );
    }

    /// A failed write leaves the prior file's contents intact: the destination is the old file
    /// or the new one, never torn or missing.
    #[cfg(unix)]
    #[test]
    fn a_failed_write_leaves_the_prior_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data.bin");
        write(&path, b"first").unwrap();
        let writable = std::fs::metadata(dir.path()).unwrap().permissions();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o555)).unwrap();

        let result = write(&path, b"second");

        std::fs::set_permissions(dir.path(), writable).unwrap();
        result.unwrap_err();
        assert_eq!(std::fs::read(&path).unwrap(), b"first");
    }
}
