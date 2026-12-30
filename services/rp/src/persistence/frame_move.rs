//! The move of a target's frames between its own slug and its anchor
//! panel's (rp.md § Mosaics, Renaming the target's frames).
//!
//! A frame counts for the slug its name carries, so a single target grown
//! into a mosaic round its frame has its files renamed into the anchor
//! panel's slug, and a mosaic shrunk to its anchor panel has them renamed
//! back. A move renames and never copies, replaces or removes a frame: each
//! file is under its old name or its new one at every moment, and under
//! one of them only.
//!
//! What a crash could split is the *set*: some files renamed and the
//! target's row not yet written. So the move is journalled. The plan of
//! every rename is written beside the target store before the first one
//! ([`MoveJournals`]) and removed once the row is written, and a journal
//! found later is settled by the store ([`settle`]): the move is finished
//! when the row reads as the move leaves it, and undone when it does not.
//! Settling takes each file from wherever it is, so it can itself be cut
//! short and made again.

use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rp_targets::{Mosaic, Target, TargetSlug, TargetStore};
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::config::naming_template::NamingTemplates;

/// What a journal's file name ends with, after the store's file name and
/// the target's slug (`targets.redb.m31.move.json`).
const JOURNAL_SUFFIX: &str = ".move.json";

/// One file of a move, by its old and new path below the data directory,
/// their components joined with `/` on every platform.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Rename {
    from: String,
    to: String,
}

/// The plan of a move, and its journal: every rename, and the row the
/// target has once they are made.
///
/// The paths are relative to the data directory, so a journal that travels
/// with the frames, as the store's default place does, still names them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameMove {
    /// The target whose frames move.
    target: TargetSlug,
    /// The block the target moves to; `None` for a move back.
    mosaic: Option<Mosaic>,
    files: Vec<Rename>,
}

/// Why [`FrameMove::carry_out`] stopped.
#[derive(Debug, PartialEq, Eq)]
struct Stopped {
    /// The file whose rename failed, and why.
    reason: String,
    /// The file that could not go back, and why; `None` once every rename
    /// made is undone.
    left: Option<String>,
}

/// Which way a journal was settled, and how many files were still to be
/// renamed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Settled {
    /// The store holds the target as the move leaves it: the rest of the
    /// renames are made.
    Finished(usize),
    /// It does not: the renames made are taken back.
    Undone(usize),
}

impl FrameMove {
    /// The renames that carry every file under `from` into `to`: each file
    /// the naming patterns render for the slug, which is each frame of any
    /// type, its sidecar, and every file beside it of the same name before
    /// the extension, such as a plate solver's `.ini` and `.wcs`. Each takes
    /// the name the patterns render for `to`.
    ///
    /// The walk is the progress scan's (rp.md § Progress derivation, Which
    /// directories are walked), but for a directory it cannot read, which
    /// is an error here where it can hold the slug's frames: they would
    /// stay behind.
    ///
    /// # Errors
    ///
    /// The message naming a directory that cannot be read, or a file whose
    /// name is not UTF-8 and so cannot be journalled.
    fn plan(
        data_directory: &Path,
        templates: &NamingTemplates,
        from: &TargetSlug,
        to: &TargetSlug,
        moved: &Target,
    ) -> Result<Self, String> {
        let mut files = Vec::new();
        let depth = templates.directory.path_component_count();
        for relative in directories(data_directory, depth, from)? {
            let Some(fields) = templates.directory.parse(&relative) else {
                continue;
            };
            if fields.target.as_ref().is_some_and(|slug| slug != from) {
                continue;
            }
            let Some(renamed) = templates.directory.retarget(&relative, to) else {
                continue;
            };
            let directory = below(data_directory, &relative);
            for (name, is_dir) in entries(&directory).map_err(|e| unreadable(&directory, &e))? {
                if is_dir {
                    continue;
                }
                let Some(stem) = Path::new(&name).file_stem().and_then(|stem| stem.to_str()) else {
                    continue;
                };
                let of_the_slug = templates.file.parse(stem).is_some_and(|parsed| {
                    parsed.target.as_ref().or(fields.target.as_ref()) == Some(from)
                });
                if !of_the_slug {
                    continue;
                }
                let Some(renamed_stem) = templates.file.retarget(stem, to) else {
                    continue;
                };
                let Some(extension) = name.to_str().and_then(|name| name.strip_prefix(stem)) else {
                    return Err(format!(
                        "`{relative}/{}` has a name that is not UTF-8",
                        name.to_string_lossy()
                    ));
                };
                files.push(Rename {
                    from: format!("{relative}/{stem}{extension}"),
                    to: format!("{renamed}/{renamed_stem}{extension}"),
                });
            }
        }
        // A frame and the files beside it next to one another.
        files.sort_by(|a, b| a.from.cmp(&b.from));
        debug!(
            target = %moved.slug,
            %from,
            %to,
            files = files.len(),
            "planned the move of a target's frames"
        );
        Ok(Self {
            target: moved.slug.clone(),
            mosaic: moved.mosaic.clone(),
            files,
        })
    }

    /// Whether `stored`, the target's row, is as the move leaves it: a
    /// mosaic round the block's anchor panel, or a single frame for a move
    /// back.
    ///
    /// The anchor alone tells the two rows apart, and it says which slug the
    /// frames belong under: a row whose block has since taken a new overlap
    /// is still the one they moved for.
    fn is_made_in(&self, stored: Option<&Target>) -> bool {
        let anchor = |mosaic: Option<&Mosaic>| mosaic.map(|mosaic| mosaic.anchor);
        stored.is_some_and(|stored| anchor(stored.mosaic.as_ref()) == anchor(self.mosaic.as_ref()))
    }

    /// Make every rename. One that fails, or a directory that cannot be
    /// synced after them, takes back the ones made, last first.
    fn carry_out(&self, data_directory: &Path) -> Result<(), Stopped> {
        for (made, file) in self.files.iter().enumerate() {
            let renamed = rename(
                &below(data_directory, &file.from),
                &below(data_directory, &file.to),
            );
            if let Err(e) = renamed {
                return Err(Stopped {
                    reason: cannot_rename(&file.from, &file.to, &e),
                    left: self.take_back(data_directory, made).err(),
                });
            }
        }
        self.sync(data_directory).map_err(|reason| Stopped {
            reason,
            left: self.take_back(data_directory, self.files.len()).err(),
        })
    }

    /// Take back the first `made` renames, last first. Every one is tried,
    /// so one file that will not go back leaves no other behind.
    fn take_back(&self, data_directory: &Path, made: usize) -> Result<(), String> {
        let mut failed = None;
        for file in self.files.iter().take(made).rev() {
            if let Err(e) = place(data_directory, &file.to, &file.from) {
                failed.get_or_insert(e);
            }
        }
        failed.map_or_else(|| self.sync(data_directory), Err)
    }

    /// Bring every file to its new name (`finish`), or to its old one, from
    /// wherever it is, and answer how many had to be renamed. A file already
    /// there is passed over, and so is one at neither name, which someone
    /// removed.
    ///
    /// # Errors
    ///
    /// The first file that would not go, once every other has been tried;
    /// or that none of them is at either name, as while the data directory
    /// is not mounted.
    fn settle_files(&self, data_directory: &Path, finish: bool) -> Result<usize, String> {
        let (mut renamed, mut found) = (0_usize, 0_usize);
        let mut failed = None;
        for file in &self.files {
            let (from, to) = if finish {
                (&file.from, &file.to)
            } else {
                (&file.to, &file.from)
            };
            match place(data_directory, from, to) {
                Ok(Placed::Renamed) => {
                    renamed = renamed.saturating_add(1);
                    found = found.saturating_add(1);
                }
                Ok(Placed::Already) => found = found.saturating_add(1),
                Ok(Placed::Gone) => {
                    warn!(target = %self.target, file = %to, "a file of an interrupted frame move is under neither its old name nor its new one");
                }
                Err(e) => {
                    failed.get_or_insert(e);
                }
            }
        }
        if let Some(e) = failed {
            return Err(e);
        }
        if found == 0 {
            return Err(format!(
                "none of its {} files is under `{}`",
                self.files.len(),
                data_directory.display()
            ));
        }
        self.sync(data_directory)?;
        Ok(renamed)
    }

    /// Sync every directory a rename touched, and those above it up to the
    /// data directory, so the names the store or a removed journal relies on
    /// are there after a power cut.
    fn sync(&self, data_directory: &Path) -> Result<(), String> {
        let touched: BTreeSet<&str> = self
            .files
            .iter()
            .flat_map(|file| [file.from.as_str(), file.to.as_str()])
            .flat_map(|path| {
                std::iter::successors(path.rsplit_once('/'), |(parent, _)| parent.rsplit_once('/'))
                    .map(|(parent, _)| parent)
            })
            .collect();
        for directory in std::iter::once(data_directory.to_path_buf())
            .chain(touched.iter().map(|path| below(data_directory, path)))
        {
            match rusty_photon_atomic_file::sync_directory(&directory) {
                // A directory a rename taken back never made.
                Err(e) if e.kind() != ErrorKind::NotFound => {
                    return Err(format!("cannot sync `{}`: {e}", directory.display()));
                }
                _ => {}
            }
        }
        Ok(())
    }
}

/// What [`place`] found of a file.
#[derive(Debug, PartialEq, Eq)]
enum Placed {
    Renamed,
    Already,
    Gone,
}

/// Bring one file to `to`, from `from` unless it is there already.
fn place(data_directory: &Path, from: &str, to: &str) -> Result<Placed, String> {
    let (old, new) = (below(data_directory, from), below(data_directory, to));
    let there = |path: &Path| {
        is_there(path).map_err(|e| format!("cannot tell whether `{}` exists: {e}", path.display()))
    };
    match (there(&old)?, there(&new)?) {
        (true, false) => rename(&old, &new)
            .map(|()| Placed::Renamed)
            .map_err(|e| cannot_rename(from, to, &e)),
        (false, true) => Ok(Placed::Already),
        (false, false) => Ok(Placed::Gone),
        (true, true) => Err(format!("`{from}` and `{to}` are both there")),
    }
}

/// Rename `from` to `to`, making `to`'s directories, unless a file is
/// already there: a rename replaces the file at its destination on every
/// platform, and no frame is ever written over.
fn rename(from: &Path, to: &Path) -> std::io::Result<()> {
    if let Some(directory) = to.parent() {
        std::fs::create_dir_all(directory)?;
    }
    if is_there(to)? {
        return Err(std::io::Error::new(
            ErrorKind::AlreadyExists,
            "a file of that name is already there",
        ));
    }
    std::fs::rename(from, to)
}

/// Whether anything, a dangling link included, is at `path`. A path whose
/// directory is not there, or is a file, holds nothing.
fn is_there(path: &Path) -> std::io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(false),
        Err(e) => Err(e),
    }
}

fn cannot_rename(from: &str, to: &str, e: &std::io::Error) -> String {
    format!("cannot rename `{from}` to `{to}`: {e}")
}

/// `relative`, its components joined with `/`, below `directory`.
fn below(directory: &Path, relative: &str) -> PathBuf {
    relative
        .split('/')
        .fold(directory.to_path_buf(), |path, component| {
            path.join(component)
        })
}

/// The directories `depth` levels below `data_directory`, each by its
/// components joined with `/`, that can hold a frame of `slug`'s.
///
/// A directory on the way that `rp` may not read is passed over unless its
/// path names the slug: a volume's own (`lost+found`, `System Volume
/// Information`) is nobody's frames, and `rp` can read each one it made.
fn directories(
    data_directory: &Path,
    depth: usize,
    slug: &TargetSlug,
) -> Result<Vec<String>, String> {
    let mut frontier: Vec<Option<String>> = vec![None];
    for _ in 0..depth {
        let mut next = Vec::new();
        for parent in frontier {
            let path = parent.as_deref().map_or_else(
                || data_directory.to_path_buf(),
                |p| below(data_directory, p),
            );
            let names = match entries(&path) {
                Ok(names) => names,
                Err(e)
                    if e.kind() == ErrorKind::PermissionDenied
                        && parent
                            .as_deref()
                            .is_some_and(|p| !p.contains(slug.as_str())) =>
                {
                    debug!(path = %path.display(), error = %e, "passed over a directory rp may not read");
                    continue;
                }
                Err(e) => return Err(unreadable(&path, &e)),
            };
            for (name, is_dir) in names {
                // A directory of a name no pattern can render holds no
                // frame of rp's.
                let Some(name) = name.to_str().filter(|_| is_dir) else {
                    continue;
                };
                next.push(Some(parent.as_deref().map_or_else(
                    || name.to_string(),
                    |parent| format!("{parent}/{name}"),
                )));
            }
        }
        frontier = next;
    }
    Ok(frontier.into_iter().flatten().collect())
}

fn unreadable(directory: &Path, e: &std::io::Error) -> String {
    format!("cannot read the directory `{}`: {e}", directory.display())
}

/// The names in `directory`, each with whether it is a directory; none for
/// one that is not there.
fn entries(directory: &Path) -> std::io::Result<Vec<(std::ffi::OsString, bool)>> {
    let read = match std::fs::read_dir(directory) {
        Ok(read) => read,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    read.map(|entry| {
        let entry = entry?;
        Ok((entry.file_name(), entry.file_type()?.is_dir()))
    })
    .collect()
}

/// The journals of the moves in progress, one per target, beside the
/// target store: `<store file>.<slug>.move.json`.
#[derive(Debug, Clone)]
pub struct MoveJournals {
    store: PathBuf,
}

impl MoveJournals {
    /// The journals beside the target store at `store`.
    #[must_use]
    pub const fn beside(store: PathBuf) -> Self {
        Self { store }
    }

    /// The store's directory, `.` for a bare file name.
    fn directory(&self) -> &Path {
        self.store
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
    }

    /// What a journal's name starts with: the store's file name and a dot.
    fn prefix(&self) -> String {
        let store = self.store.file_name().unwrap_or_default();
        format!("{}.", store.to_string_lossy())
    }

    fn path(&self, target: &TargetSlug) -> PathBuf {
        self.directory()
            .join(format!("{}{target}{JOURNAL_SUFFIX}", self.prefix()))
    }

    /// Whether `target` has a journal: a move of its frames in progress, or
    /// cut short and not settled.
    #[must_use]
    pub fn holds(&self, target: &TargetSlug) -> bool {
        is_there(&self.path(target)).unwrap_or(true)
    }

    /// Write `planned`'s journal, whole and synced with its directory. A
    /// failed write leaves none.
    fn write(&self, planned: &FrameMove) -> Result<(), String> {
        let path = self.path(&planned.target);
        serde_json::to_vec_pretty(planned)
            .map_err(std::io::Error::from)
            .and_then(|body| rusty_photon_atomic_file::write(&path, &body))
            .map_err(|e| {
                // The write can fail at its last step, with the journal in
                // place; nothing has moved, so it has nothing to say.
                if let Err(e) = self.remove(&planned.target) {
                    debug!(error = %e, "the journal of a move not begun stays; settling it renames nothing");
                }
                format!("cannot write the move's journal `{}`: {e}", path.display())
            })
    }

    /// `target`'s journal; `None` when no move of its frames is in progress.
    fn read(&self, target: &TargetSlug) -> Result<Option<FrameMove>, String> {
        let path = self.path(target);
        let unreadable =
            |e: &dyn std::fmt::Display| format!("cannot read `{}`: {e}", path.display());
        let body = match std::fs::read(&path) {
            Ok(body) => body,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(unreadable(&e)),
        };
        let journal: FrameMove = serde_json::from_slice(&body).map_err(|e| unreadable(&e))?;
        if journal.target != *target {
            return Err(unreadable(&format!(
                "it is the journal of `{}`",
                journal.target
            )));
        }
        Ok(Some(journal))
    }

    /// Remove `target`'s journal and sync its directory, so that a removed
    /// one is not there again after a power cut.
    fn remove(&self, target: &TargetSlug) -> Result<(), String> {
        let path = self.path(target);
        match std::fs::remove_file(&path) {
            Err(e) if e.kind() != ErrorKind::NotFound => {
                Err(format!("cannot remove `{}`: {e}", path.display()))
            }
            _ => rusty_photon_atomic_file::sync_directory(self.directory())
                .map_err(|e| format!("cannot sync `{}`: {e}", self.directory().display())),
        }
    }

    /// The targets a journal is there for.
    fn pending(&self) -> Result<Vec<TargetSlug>, String> {
        let prefix = self.prefix();
        let mut targets: Vec<TargetSlug> = entries(self.directory())
            .map_err(|e| unreadable(self.directory(), &e))?
            .iter()
            .filter_map(|(name, _)| {
                let slug = name
                    .to_str()?
                    .strip_prefix(&prefix)?
                    .strip_suffix(JOURNAL_SUFFIX)?;
                TargetSlug::new(slug).ok()
            })
            .collect();
        targets.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        Ok(targets)
    }
}

/// Where a move's files, its journal and the target's row are.
#[derive(Clone)]
pub struct MoveContext {
    pub store: Arc<dyn TargetStore>,
    pub journals: MoveJournals,
    pub data_directory: PathBuf,
}

/// Run `work`, which reads and renames files, on the blocking pool.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| format!("the frame move's task did not end: {e}"))?
}

impl MoveContext {
    /// Write `moved`, the row the target has once its files under `from`
    /// are under `to`, and move them: the journal, the renames, the row, and
    /// the journal's removal. A slug with no file has nothing to move, and
    /// its row is written alone.
    ///
    /// # Errors
    ///
    /// The message naming the file, or the step, that failed. The renames
    /// made are undone and the row is as it was, but for a file that would
    /// not go back, which the message names too: its journal stays, and the
    /// next [`settle`](Self::settle) puts it back.
    pub async fn write_moved(
        &self,
        templates: Option<Arc<NamingTemplates>>,
        from: TargetSlug,
        to: TargetSlug,
        moved: Target,
    ) -> Result<(), String> {
        let slug = moved.slug.clone();
        let (journals, data_directory) = (self.journals.clone(), self.data_directory.clone());
        let row = moved.clone();
        let files = blocking(move || {
            // With no naming pattern no file carries a slug.
            let Some(templates) = templates else {
                return Ok(0);
            };
            let planned = FrameMove::plan(&data_directory, &templates, &from, &to, &row)?;
            if planned.files.is_empty() {
                return Ok(0);
            }
            journals.write(&planned)?;
            planned
                .carry_out(&data_directory)
                .map_err(|stopped| give_up(&journals, &planned.target, stopped))?;
            Ok(planned.files.len())
        })
        .await?;
        let written = self.store.upsert_target(moved).await;
        if files == 0 {
            return written.map_err(|e| format!("target store error: {e}"));
        }
        match written {
            Ok(()) => {
                debug!(target = %slug, files, "moved a target's frames");
                let (journals, target) = (self.journals.clone(), slug.clone());
                if let Err(error) = blocking(move || journals.remove(&target)).await {
                    // Settling it finds every file where it goes.
                    warn!(target = %slug, %error, "a finished frame move's journal stays until rp starts or the target's mosaic changes");
                }
                Ok(())
            }
            // Whether the row was written after all is the store's to say.
            Err(e) => match self.settle(&slug).await {
                Ok(Some(Settled::Finished(_))) => {
                    debug!(target = %slug, error = %e, "the store reported a failed write of a row it holds");
                    Ok(())
                }
                Ok(_) => Err(format!(
                    "target store error: {e}; the target's frames are back where they were"
                )),
                Err(left) => Err(format!("target store error: {e}; {left}")),
            },
        }
    }

    /// Settle the move of `target`'s frames that was cut short, if one was:
    /// finish it when the store holds the target as the move leaves it, and
    /// undo it when it does not.
    ///
    /// # Errors
    ///
    /// The message naming the journal, which stays, and what kept it from
    /// being settled.
    pub async fn settle(&self, target: &TargetSlug) -> Result<Option<Settled>, String> {
        let not_settled = |e: String| {
            format!(
                "the move of `{target}`'s frames that `{}` records is not settled: {e}",
                self.journals.path(target).display()
            )
        };
        let (journals, slug) = (self.journals.clone(), target.clone());
        let Some(journal) = blocking(move || journals.read(&slug))
            .await
            .map_err(not_settled)?
        else {
            return Ok(None);
        };
        let stored = self
            .store
            .get_target(target)
            .await
            .map_err(|e| not_settled(format!("target store error: {e}")))?;
        let finish = journal.is_made_in(stored.as_ref());
        let (journals, data_directory) = (self.journals.clone(), self.data_directory.clone());
        blocking(move || {
            let renamed = journal.settle_files(&data_directory, finish)?;
            journals.remove(&journal.target)?;
            Ok(Some(if finish {
                Settled::Finished(renamed)
            } else {
                Settled::Undone(renamed)
            }))
        })
        .await
        .map_err(not_settled)
    }

    /// Settle every move a journal is there for, as `rp` starts and before
    /// anything reads a frame or takes one. One that cannot be settled keeps
    /// its journal, for the next start or the target's next change of
    /// mosaic, and does not keep `rp` from starting: a night's imaging does
    /// not wait on it.
    pub async fn settle_all(&self) {
        let journals = self.journals.clone();
        let pending = match blocking(move || journals.pending()).await {
            Ok(pending) => pending,
            Err(error) => {
                warn!(%error, "cannot tell whether a move of a target's frames was cut short");
                return;
            }
        };
        for target in pending {
            match self.settle(&target).await {
                Ok(Some(Settled::Finished(files))) => {
                    info!(%target, files, "finished the move of a target's frames into its anchor panel's slug, or back, that was cut short");
                }
                Ok(Some(Settled::Undone(files))) => {
                    info!(%target, files, "undid the move of a target's frames that was cut short before the target was written");
                }
                Ok(None) => {}
                Err(error) => {
                    warn!(%target, %error, "a target's frames are under two slugs; its progress counts part of them");
                }
            }
        }
    }
}

/// The message of a move that stopped, its journal removed once every
/// rename made is undone.
fn give_up(journals: &MoveJournals, target: &TargetSlug, stopped: Stopped) -> String {
    let Stopped { reason, left } = stopped;
    left.map_or_else(
        || {
            if let Err(error) = journals.remove(target) {
                debug!(%target, %error, "the journal of an undone move stays; settling it renames nothing");
            }
            format!("{reason}; the renames made are undone, and the target is as it was")
        },
        |left| {
            format!(
                "{reason}; and undoing the renames made, {left}: rp puts the rest back when it \
                 starts, or before the target's mosaic next changes"
            )
        },
    )
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    use rp_targets::{IcrsCoord, RedbTargetStore};

    /// `m31`'s frames of two nights, with a sidecar, a solver's files and a
    /// flat among them: every file the move takes.
    const FRAMES: [&str; 8] = [
        "m31/2026-12-19/Light/m31_L_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.fits",
        "m31/2026-12-19/Light/m31_L_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.ini",
        "m31/2026-12-19/Light/m31_L_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.json",
        "m31/2026-12-19/Light/m31_L_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.wcs",
        "m31/2026-12-20/Flat/m31_L_1x1_0001_2s_fpos_1_-10C_aaaaaaa2.fits",
        "m31/2026-12-20/Light/m31_L_1x1_0001_5m_fpos_1_-10C_aaaaaaa3.fits",
        "m31/2026-12-20/Light/m31_L_1x1_0001_5m_fpos_1_-10C_aaaaaaa3.json",
        "m31/2026-12-20/Light/m31_L_1x1_2_5m_fpos_1_-10C_aaaaaaa4.fits",
    ];

    /// What the move leaves alone: other targets' frames, one of them under
    /// a slug `m31`'s begins, and files no pattern renders.
    const OTHERS: [&str; 5] = [
        "m31-2/2026-12-20/Light/m31-2_L_1x1_0001_5m_fpos_1_-10C_bbbbbbb1.fits",
        "m33/2026-12-20/Light/m33_L_1x1_0001_5m_fpos_1_-10C_bbbbbbb2.fits",
        "m31/2026-12-20/Light/notes.txt",
        "m31/notes.txt",
        "bbbbbbb3.fits",
    ];

    fn slug(text: &str) -> TargetSlug {
        TargetSlug::new(text).unwrap()
    }

    /// `path`, one of [`FRAMES`], under the anchor panel's slug.
    fn as_panel(path: &str) -> String {
        path.replace("m31", "m31--p1")
    }

    fn templates(directory_pattern: Option<&str>) -> Arc<NamingTemplates> {
        Arc::new(
            NamingTemplates::from_session_config(&crate::config::session::SessionConfig {
                data_directory: String::new(),
                file_naming_pattern: Some(
                    "{target}_{filter}_{binning}_{frame_number}_{exposure_duration}_fpos_{filter_position}_{sensor_temp}"
                        .to_string(),
                ),
                directory_pattern: directory_pattern.map(String::from),
                session_state_file: None,
            })
            .unwrap()
            .unwrap(),
        )
    }

    fn block(anchor: Option<u16>) -> Mosaic {
        Mosaic {
            train_id: "main".to_string(),
            columns: 1,
            rows: 2,
            overlap_percent: 15,
            numbers: Some(vec![1, 2]),
            anchor,
        }
    }

    fn m31(mosaic: Option<Mosaic>) -> Target {
        Target {
            slug: slug("m31"),
            display_name: "M 31".to_string(),
            coord: IcrsCoord::try_new(0.712, 41.269).unwrap(),
            catalog_ref: None,
            object_type: None,
            magnitude: None,
            size_arcmin: None,
            position_angle_degrees: None,
            mosaic,
            active: true,
            goals: Vec::new(),
            scheduling: None,
            grading: None,
            notes: None,
            created_at: "2026-12-21T00:00:00Z".to_string(),
            updated_at: "2026-12-21T00:00:00Z".to_string(),
            created_by: "operator".to_string(),
            updated_by: "operator".to_string(),
        }
    }

    /// A data directory of files whose contents are the paths they were
    /// written at, and a store beside it holding `m31`.
    struct Rig {
        context: MoveContext,
        root: tempfile::TempDir,
    }

    impl Rig {
        async fn holding(paths: impl IntoIterator<Item = String>, mosaic: Option<Mosaic>) -> Self {
            let root = tempfile::tempdir().unwrap();
            let data_directory = root.path().join("data");
            let store_path = root.path().join("plan").join("targets.redb");
            std::fs::create_dir_all(&data_directory).unwrap();
            std::fs::create_dir_all(store_path.parent().unwrap()).unwrap();
            let store = RedbTargetStore::open(&store_path).await.unwrap();
            store.upsert_target(m31(mosaic)).await.unwrap();
            let rig = Self {
                context: MoveContext {
                    store: Arc::new(store),
                    journals: MoveJournals::beside(store_path),
                    data_directory,
                },
                root,
            };
            for path in paths {
                rig.put(&path);
            }
            rig
        }

        /// A single `m31` and the frames it is to be moved with.
        async fn single() -> Self {
            Self::holding(FRAMES.iter().chain(&OTHERS).map(ToString::to_string), None).await
        }

        fn put(&self, path: &str) {
            let file = below(&self.context.data_directory, path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, path).unwrap();
        }

        /// Every file in the data directory, by its path, with its contents.
        fn files(&self) -> BTreeMap<String, String> {
            fn walk(directory: &Path, under: &str, found: &mut BTreeMap<String, String>) {
                for entry in std::fs::read_dir(directory).unwrap() {
                    let entry = entry.unwrap();
                    let path = format!("{under}{}", entry.file_name().to_str().unwrap());
                    if entry.file_type().unwrap().is_dir() {
                        walk(&entry.path(), &format!("{path}/"), found);
                    } else {
                        let contents = std::fs::read_to_string(entry.path()).unwrap();
                        found.insert(path, contents);
                    }
                }
            }
            let mut found = BTreeMap::new();
            walk(&self.context.data_directory, "", &mut found);
            found
        }

        /// The names beside the store but its own.
        fn journals(&self) -> Vec<String> {
            std::fs::read_dir(self.root.path().join("plan"))
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_str().unwrap().to_string())
                .filter(|name| name != "targets.redb")
                .collect()
        }

        async fn stored(&self) -> Option<Mosaic> {
            let row = self.context.store.get_target(&slug("m31")).await.unwrap();
            row.unwrap().mosaic
        }

        async fn grow(&self) -> Result<(), String> {
            self.context
                .write_moved(
                    Some(templates(None)),
                    slug("m31"),
                    slug("m31--p1"),
                    m31(Some(block(Some(1)))),
                )
                .await
        }

        fn planned(&self) -> FrameMove {
            FrameMove::plan(
                &self.context.data_directory,
                &templates(None),
                &slug("m31"),
                &slug("m31--p1"),
                &m31(Some(block(Some(1)))),
            )
            .unwrap()
        }
    }

    /// Each of `moved` at the name `renamed` gives it and every other file
    /// where it was, each with the contents it was written with.
    fn expected(moved: &[&str], renamed: impl Fn(&str) -> String) -> BTreeMap<String, String> {
        moved
            .iter()
            .map(|path| (renamed(path), (*path).to_string()))
            .chain(OTHERS.iter().map(|p| ((*p).to_string(), (*p).to_string())))
            .collect()
    }

    fn unmoved() -> BTreeMap<String, String> {
        expected(&FRAMES, ToString::to_string)
    }

    fn moved() -> BTreeMap<String, String> {
        expected(&FRAMES, as_panel)
    }

    #[tokio::test]
    async fn growing_moves_every_file_of_the_targets_frames_and_no_other() {
        let rig = Rig::single().await;
        rig.grow().await.unwrap();
        assert_eq!(rig.files(), moved());
        assert_eq!(rig.stored().await, Some(block(Some(1))));
        assert_eq!(rig.journals(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn clearing_moves_the_anchor_panels_files_back() {
        let rig = Rig::single().await;
        rig.grow().await.unwrap();
        rig.context
            .write_moved(
                Some(templates(None)),
                slug("m31--p1"),
                slug("m31"),
                m31(None),
            )
            .await
            .unwrap();
        assert_eq!(rig.files(), unmoved());
        assert_eq!(rig.stored().await, None);
        assert_eq!(rig.journals(), Vec::<String>::new());
    }

    /// A rename that fails part-way: a file already at the destination of a
    /// solver's file in the middle of the set.
    #[tokio::test]
    async fn a_rename_that_fails_leaves_every_file_where_it_was_and_names_the_file() {
        for blocked in FRAMES {
            let rig = Rig::single().await;
            let taken = as_panel(blocked);
            rig.put(&taken);
            let err = rig.grow().await.unwrap_err();
            assert!(err.contains(blocked), "{err}");
            assert!(err.contains("already there"), "{err}");
            let mut files = unmoved();
            files.insert(taken.clone(), taken);
            assert_eq!(rig.files(), files, "blocked at {blocked}");
            assert_eq!(rig.stored().await, None);
            assert_eq!(rig.journals(), Vec::<String>::new());
        }
    }

    /// A row the store refuses once the files have moved: they go back.
    #[tokio::test]
    async fn a_row_that_cannot_be_written_takes_the_files_back() {
        let rig = Rig::single().await;
        let refused = m31(Some(block(Some(9))));
        let err = rig
            .context
            .write_moved(Some(templates(None)), slug("m31"), slug("m31--p9"), refused)
            .await
            .unwrap_err();
        assert!(err.contains("anchor must be one of"), "{err}");
        assert_eq!(rig.files(), unmoved());
        assert_eq!(rig.stored().await, None);
        assert_eq!(rig.journals(), Vec::<String>::new());
    }

    /// The store, noting whether the journal was there as the row was
    /// written, and reporting that write as failed when `fails` says so.
    struct Watched {
        store: RedbTargetStore,
        journal: PathBuf,
        journalled: std::sync::atomic::AtomicBool,
        fails: bool,
    }

    #[async_trait::async_trait]
    impl TargetStore for Watched {
        async fn upsert_target(&self, target: Target) -> Result<(), rp_targets::TargetStoreError> {
            self.journalled
                .store(self.journal.exists(), std::sync::atomic::Ordering::SeqCst);
            self.store.upsert_target(target).await?;
            if self.fails {
                return Err(rp_targets::TargetStoreError::Join("cut off".to_string()));
            }
            Ok(())
        }

        async fn get_target(
            &self,
            slug: &TargetSlug,
        ) -> Result<Option<Target>, rp_targets::TargetStoreError> {
            self.store.get_target(slug).await
        }

        async fn list_targets(&self) -> Result<Vec<Target>, rp_targets::TargetStoreError> {
            self.store.list_targets().await
        }

        async fn delete_target(
            &self,
            slug: &TargetSlug,
        ) -> Result<bool, rp_targets::TargetStoreError> {
            self.store.delete_target(slug).await
        }

        async fn set_goals(
            &self,
            slug: &TargetSlug,
            goals: Vec<rp_targets::AcquisitionGoal>,
            stamp: rp_targets::WriteStamp,
        ) -> Result<(), rp_targets::TargetStoreError> {
            self.store.set_goals(slug, goals, stamp).await
        }
    }

    /// The journal outlasts the renames until the row is written, and a
    /// write the store reports as failed counts as made when the store holds
    /// the row: undoing it would part the frames from the row.
    #[tokio::test]
    async fn the_journal_is_there_until_the_row_is_and_the_store_says_whether_it_is() {
        for fails in [false, true] {
            let mut rig =
                Rig::holding(FRAMES.iter().chain(&OTHERS).map(ToString::to_string), None).await;
            let plan = rig.root.path().join("watched");
            std::fs::create_dir_all(&plan).unwrap();
            let store = RedbTargetStore::open(plan.join("targets.redb"))
                .await
                .unwrap();
            store.upsert_target(m31(None)).await.unwrap();
            let watched = Arc::new(Watched {
                store,
                journal: plan.join("targets.redb.m31.move.json"),
                journalled: false.into(),
                fails,
            });
            rig.context.store = watched.clone();
            rig.context.journals = MoveJournals::beside(plan.join("targets.redb"));

            rig.grow().await.unwrap();

            assert!(watched.journalled.load(std::sync::atomic::Ordering::SeqCst));
            assert_eq!(rig.files(), moved(), "store reports failure: {fails}");
            assert_eq!(rig.stored().await, Some(block(Some(1))));
            assert!(!watched.journal.exists());
        }
    }

    /// No file moves before the journal is written: here its name is a
    /// directory's.
    #[tokio::test]
    async fn a_journal_that_cannot_be_written_moves_nothing() {
        let rig = Rig::single().await;
        let path = rig.root.path().join("plan/targets.redb.m31.move.json");
        std::fs::create_dir(&path).unwrap();
        let err = rig.grow().await.unwrap_err();
        assert!(err.contains("cannot write the move's journal"), "{err}");
        assert_eq!(rig.files(), unmoved());
        assert_eq!(rig.stored().await, None);
    }

    /// `rp` stopped with the journal written and `made` files renamed, the
    /// row not written yet: settling puts every file back.
    #[tokio::test]
    async fn a_move_cut_short_before_the_row_is_written_is_undone() {
        for made in 0..=FRAMES.len() {
            let rig = Rig::single().await;
            let planned = rig.planned();
            assert_eq!(planned.files.len(), FRAMES.len());
            rig.context.journals.write(&planned).unwrap();
            for file in &planned.files[..made] {
                place(&rig.context.data_directory, &file.from, &file.to).unwrap();
            }
            rig.context.settle_all().await;
            assert_eq!(rig.files(), unmoved(), "after {made} renames");
            assert_eq!(rig.journals(), Vec::<String>::new());
        }
    }

    /// `rp` stopped with the row written: settling brings every file to the
    /// anchor panel's slug, whichever a power cut left behind.
    #[tokio::test]
    async fn a_move_cut_short_after_the_row_is_written_is_finished() {
        for made in 0..=FRAMES.len() {
            let rig = Rig::single().await;
            let planned = rig.planned();
            rig.context.journals.write(&planned).unwrap();
            for file in &planned.files[..made] {
                place(&rig.context.data_directory, &file.from, &file.to).unwrap();
            }
            let grown = m31(Some(block(Some(1))));
            rig.context.store.upsert_target(grown).await.unwrap();
            let settled = rig.context.settle(&slug("m31")).await.unwrap();
            assert_eq!(settled, Some(Settled::Finished(FRAMES.len() - made)));
            assert_eq!(rig.files(), moved(), "after {made} renames");
            assert_eq!(rig.journals(), Vec::<String>::new());
        }
    }

    /// The same for a move back, whose row is a single frame.
    #[tokio::test]
    async fn a_move_back_cut_short_is_settled_by_the_row() {
        for written in [false, true] {
            let rig = Rig::single().await;
            rig.grow().await.unwrap();
            let planned = FrameMove::plan(
                &rig.context.data_directory,
                &templates(None),
                &slug("m31--p1"),
                &slug("m31"),
                &m31(None),
            )
            .unwrap();
            rig.context.journals.write(&planned).unwrap();
            for file in &planned.files[..3] {
                place(&rig.context.data_directory, &file.from, &file.to).unwrap();
            }
            if written {
                rig.context.store.upsert_target(m31(None)).await.unwrap();
            }
            rig.context.settle_all().await;
            let files = if written { unmoved() } else { moved() };
            assert_eq!(rig.files(), files, "row written: {written}");
            assert_eq!(rig.journals(), Vec::<String>::new());
        }
    }

    /// Settling takes each file from where it is, so one cut short itself,
    /// or an undo a held file left gaps in, is made again.
    #[tokio::test]
    async fn settling_takes_each_file_from_wherever_it_is() {
        for finish in [false, true] {
            let rig = Rig::single().await;
            let planned = rig.planned();
            rig.context.journals.write(&planned).unwrap();
            for index in [1, 4, 6] {
                let file = &planned.files[index];
                place(&rig.context.data_directory, &file.from, &file.to).unwrap();
            }
            if finish {
                let grown = m31(Some(block(Some(1))));
                rig.context.store.upsert_target(grown).await.unwrap();
            }
            rig.context.settle_all().await;
            assert_eq!(rig.files(), if finish { moved() } else { unmoved() });
        }
    }

    /// The anchor panel says where the frames belong, so a block given a new
    /// overlap since is still the one they moved for.
    #[tokio::test]
    async fn a_journal_that_outlived_its_move_is_not_undone() {
        let rig = Rig::single().await;
        let planned = rig.planned();
        rig.grow().await.unwrap();
        rig.context.journals.write(&planned).unwrap();
        let wider = Mosaic {
            overlap_percent: 30,
            ..block(Some(1))
        };
        rig.context
            .store
            .upsert_target(m31(Some(wider)))
            .await
            .unwrap();
        let settled = rig.context.settle(&slug("m31")).await.unwrap();
        assert_eq!(settled, Some(Settled::Finished(0)));
        assert_eq!(rig.files(), moved());
    }

    /// A target deleted since has no block, and its frames go back under its
    /// slug, where a new target of the name finds them.
    #[tokio::test]
    async fn the_move_of_a_deleted_target_is_undone() {
        let rig = Rig::single().await;
        let planned = rig.planned();
        rig.context.journals.write(&planned).unwrap();
        planned.carry_out(&rig.context.data_directory).unwrap();
        rig.context.store.delete_target(&slug("m31")).await.unwrap();
        rig.context.settle_all().await;
        assert_eq!(rig.files(), unmoved());
    }

    /// A data directory that is not mounted holds none of the files: the
    /// journal stays, and settles the move once it is.
    #[tokio::test]
    async fn a_journal_is_kept_while_none_of_its_files_can_be_found() {
        let rig = Rig::single().await;
        rig.context.journals.write(&rig.planned()).unwrap();
        let away = rig.root.path().join("unmounted");
        std::fs::rename(&rig.context.data_directory, &away).unwrap();
        let err = rig.context.settle(&slug("m31")).await.unwrap_err();
        assert!(err.contains("none of its 8 files is under"), "{err}");
        assert!(err.contains("targets.redb.m31.move.json"), "{err}");
        assert_eq!(rig.journals(), ["targets.redb.m31.move.json"]);

        std::fs::rename(&away, &rig.context.data_directory).unwrap();
        let settled = rig.context.settle(&slug("m31")).await.unwrap();
        assert_eq!(settled, Some(Settled::Undone(0)));
        assert_eq!(rig.journals(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_file_someone_removed_does_not_keep_the_others_from_settling() {
        let rig = Rig::single().await;
        let planned = rig.planned();
        rig.context.journals.write(&planned).unwrap();
        planned.carry_out(&rig.context.data_directory).unwrap();
        std::fs::remove_file(below(&rig.context.data_directory, &as_panel(FRAMES[4]))).unwrap();
        rig.context.settle_all().await;
        let mut files = unmoved();
        files.remove(FRAMES[4]);
        assert_eq!(rig.files(), files);
        assert_eq!(rig.journals(), Vec::<String>::new());
    }

    /// One file that will not go back, its old name taken: the rest do, the
    /// message says so, and the journal stays until that file can.
    #[tokio::test]
    async fn a_file_that_cannot_be_settled_keeps_the_journal_and_no_other_file() {
        let rig = Rig::single().await;
        let planned = rig.planned();
        rig.context.journals.write(&planned).unwrap();
        planned.carry_out(&rig.context.data_directory).unwrap();
        rig.put(FRAMES[5]);
        let err = rig.context.settle(&slug("m31")).await.unwrap_err();
        assert!(err.contains(FRAMES[5]), "{err}");
        let mut files = unmoved();
        files.insert(as_panel(FRAMES[5]), FRAMES[5].to_string());
        assert_eq!(rig.files(), files);
        assert_eq!(rig.journals(), ["targets.redb.m31.move.json"]);

        std::fs::remove_file(below(&rig.context.data_directory, FRAMES[5])).unwrap();
        let settled = rig.context.settle(&slug("m31")).await.unwrap();
        assert_eq!(settled, Some(Settled::Undone(1)));
        assert_eq!(rig.files(), unmoved());
    }

    /// An undo that cannot put one file back says which, and says when it
    /// is tried again.
    #[test]
    fn a_stopped_move_says_what_it_undid() {
        let root = tempfile::tempdir().unwrap();
        let journals = MoveJournals::beside(root.path().join("targets.redb"));
        let stopped = |left: Option<&str>| Stopped {
            reason: "cannot rename `a` to `b`: in use".to_string(),
            left: left.map(String::from),
        };
        assert_eq!(
            give_up(&journals, &slug("m31"), stopped(None)),
            "cannot rename `a` to `b`: in use; the renames made are undone, and the target is \
             as it was"
        );
        let message = give_up(
            &journals,
            &slug("m31"),
            stopped(Some("cannot rename `d` to `c`")),
        );
        assert!(message.contains("cannot rename `d` to `c`: rp puts the rest back when it"));
    }

    #[tokio::test]
    async fn a_target_without_files_is_written_with_no_journal() {
        let rig = Rig::holding([], None).await;
        rig.grow().await.unwrap();
        assert_eq!(rig.stored().await, Some(block(Some(1))));
        assert_eq!(rig.files(), BTreeMap::new());
    }

    /// With no naming pattern a frame's name carries no target.
    #[tokio::test]
    async fn without_a_naming_pattern_nothing_moves() {
        let rig = Rig::single().await;
        rig.context
            .write_moved(
                None,
                slug("m31"),
                slug("m31--p1"),
                m31(Some(block(Some(1)))),
            )
            .await
            .unwrap();
        assert_eq!(rig.files(), unmoved());
        assert_eq!(rig.stored().await, Some(block(Some(1))));
    }

    /// The patterns decide where the slug stands, once or more in the
    /// directory, or in the file name alone.
    #[test]
    fn each_file_takes_the_name_the_patterns_render_for_the_new_slug() {
        for (pattern, from, to) in [
            (
                "{night_date}",
                "2026-12-20/m31_L_1x1_0001_5m_fpos_1_NA_aaaaaaa1.fits",
                "2026-12-20/m31--p1_L_1x1_0001_5m_fpos_1_NA_aaaaaaa1.fits",
            ),
            (
                "{target}/{frame_type}/of_{target}",
                "m31/Light/of_m31/m31_L_1x1_0001_5m_fpos_1_NA_aaaaaaa1.fits",
                "m31--p1/Light/of_m31--p1/m31--p1_L_1x1_0001_5m_fpos_1_NA_aaaaaaa1.fits",
            ),
        ] {
            let root = tempfile::tempdir().unwrap();
            let file = below(root.path(), from);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, b"").unwrap();
            let planned = FrameMove::plan(
                root.path(),
                &templates(Some(pattern)),
                &slug("m31"),
                &slug("m31--p1"),
                &m31(None),
            )
            .unwrap();
            assert_eq!(
                planned.files,
                [Rename {
                    from: from.to_string(),
                    to: to.to_string()
                }],
                "{pattern}"
            );
        }
    }

    /// A directory of the target's that cannot be read refuses the move,
    /// rather than leave its frames behind; one that is not the target's
    /// does not.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_unreadable_directory_refuses_the_move_only_where_the_slugs_frames_can_be() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path, mode: u32| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        let rig = Rig::single().await;
        let foreign = rig.context.data_directory.join("lost+found");
        std::fs::create_dir(&foreign).unwrap();
        let night = below(&rig.context.data_directory, "m31/2026-12-20");
        mode(&foreign, 0o000);
        mode(&night, 0o000);
        // A test run as root reads them all the same.
        let readable = std::fs::read_dir(&night).is_ok();
        let refused = rig.grow().await;
        mode(&night, 0o755);
        if !readable {
            let err = refused.unwrap_err();
            assert!(err.contains("cannot read the directory"), "{err}");
            assert!(err.contains("2026-12-20"), "{err}");
            assert_eq!(rig.stored().await, None);
            rig.grow().await.unwrap();
        }
        mode(&foreign, 0o755);
        assert_eq!(rig.files(), moved());
    }

    /// A name that cannot be journalled refuses the move, rather than leave
    /// the file behind. macOS and Windows hold no such name.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_file_whose_name_is_not_utf_8_refuses_the_move() {
        use std::os::unix::ffi::OsStrExt;
        let root = tempfile::tempdir().unwrap();
        let directory = below(root.path(), "m31/2026-12-20/Light");
        std::fs::create_dir_all(&directory).unwrap();
        let mut name = b"m31_L_1x1_0001_5m_fpos_1_NA_aaaaaaa1.".to_vec();
        name.push(0xff);
        std::fs::write(directory.join(std::ffi::OsStr::from_bytes(&name)), b"").unwrap();
        let err = FrameMove::plan(
            root.path(),
            &templates(None),
            &slug("m31"),
            &slug("m31--p1"),
            &m31(None),
        )
        .unwrap_err();
        assert!(err.contains("not UTF-8"), "{err}");
    }

    #[test]
    fn a_journal_is_beside_its_store_under_the_targets_slug() {
        let root = tempfile::tempdir().unwrap();
        let journals = MoveJournals::beside(root.path().join("targets.redb"));
        let journal = |target: &str| FrameMove {
            target: slug(target),
            mosaic: Some(block(Some(1))),
            files: vec![Rename {
                from: "a".to_string(),
                to: "b".to_string(),
            }],
        };
        journals.write(&journal("m33")).unwrap();
        journals.write(&journal("m31")).unwrap();
        // Another store's journal, and a file of neither.
        std::fs::write(root.path().join("other.redb.m42.move.json"), b"").unwrap();
        std::fs::write(root.path().join("targets.redb.bak"), b"").unwrap();
        assert_eq!(journals.pending().unwrap(), [slug("m31"), slug("m33")]);
        assert_eq!(journals.read(&slug("m31")).unwrap(), Some(journal("m31")));
        assert!(journals.holds(&slug("m31")));
        journals.remove(&slug("m31")).unwrap();
        assert_eq!(journals.read(&slug("m31")).unwrap(), None);
        assert!(!journals.holds(&slug("m31")));
        assert_eq!(journals.pending().unwrap(), [slug("m33")]);
    }

    /// A journal that does not read, or names another target, settles
    /// nothing and stays.
    #[tokio::test]
    async fn a_journal_that_does_not_read_is_kept() {
        for body in [
            "{".to_string(),
            serde_json::json!({"target": "m33", "mosaic": null, "files": []}).to_string(),
        ] {
            let rig = Rig::single().await;
            let path = rig.root.path().join("plan/targets.redb.m31.move.json");
            std::fs::write(&path, &body).unwrap();
            rig.context.settle_all().await;
            assert_eq!(rig.files(), unmoved());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), body);
            let err = rig.context.settle(&slug("m31")).await.unwrap_err();
            assert!(err.contains("targets.redb.m31.move.json"), "{err}");
        }
    }
}
