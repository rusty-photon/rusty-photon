//! The frames being written: downloaded, their FITS file or sidecar not
//! yet on disk (rp.md § Capture Tool Details, Answering at download).
//!
//! A capture that answers at download hands its caller a `document_id`
//! and an `image_path` before either file exists, so everything that
//! reads frames by id, by path or by directory keeps such a frame in
//! view: a lookup of it waits for its write to end, and the progress and
//! `{frame_number}` scans count it by the path it will be written under.
//! The registry says what each frame was taken as ([`TakenAs`]), since no
//! document does yet. Shutdown waits for every write to end.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use jiff::Timestamp;
use rp_vocabulary::Binning;
use tokio::sync::watch;
use tracing::debug;

/// The registry of frames being written. Cheap to clone; every clone
/// sees the same frames.
#[derive(Clone, Default)]
pub struct FramesBeingWritten {
    frames: Arc<Mutex<HashMap<String, Writing>>>,
}

/// What a frame was taken as: the fields of that name its exposure
/// document will have.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakenAs {
    pub camera_id: String,
    pub exposure_started_at: Timestamp,
    pub duration: Duration,
    pub filter: Option<String>,
    pub binning: Binning,
    pub readout_mode: Option<u32>,
    pub readout_mode_name: Option<String>,
    pub gain: Option<i32>,
    pub offset: Option<i32>,
}

/// One frame being written: the path its FITS file will have, what it was
/// taken as, and a receiver that wakes when the write ends (its sender is
/// dropped).
struct Writing {
    path: PathBuf,
    taken: TakenAs,
    ended: watch::Receiver<()>,
}

/// A frame's place in the registry, held for the length of its write.
/// Dropping it ends the write: the frame leaves the registry, and every
/// lookup waiting on it goes on.
#[must_use = "dropping it ends the frame's write"]
pub struct WritingFrame {
    frames: Arc<Mutex<HashMap<String, Writing>>>,
    document_id: String,
    // Dropped after `drop` has removed the entry, so a woken waiter
    // finds the frame gone.
    _ended: watch::Sender<()>,
}

impl Drop for WritingFrame {
    fn drop(&mut self) {
        self.frames
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.document_id);
        debug!(document_id = %self.document_id, "frame no longer being written");
    }
}

impl FramesBeingWritten {
    /// Enter a frame `taken` so as being written under `document_id`, its
    /// FITS file to be written at `path`. It stays in until the returned
    /// guard is dropped.
    pub fn begin(&self, document_id: &str, path: PathBuf, taken: TakenAs) -> WritingFrame {
        let (ended_tx, ended_rx) = watch::channel(());
        self.frames
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                document_id.to_owned(),
                Writing {
                    path,
                    taken,
                    ended: ended_rx,
                },
            );
        debug!(document_id, "frame being written");
        WritingFrame {
            frames: Arc::clone(&self.frames),
            document_id: document_id.to_owned(),
            _ended: ended_tx,
        }
    }

    /// Wait until the frame named `document_id` is no longer being
    /// written. Returns at once for a frame that is not.
    pub async fn wait_for_document(&self, document_id: &str) {
        let ended = self
            .frames
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(document_id)
            .map(|writing| writing.ended.clone());
        if let Some(ended) = ended {
            wait_ended(ended).await;
        }
    }

    /// Wait until no frame is being written to `path`. Returns at once
    /// when none is.
    pub async fn wait_for_path(&self, path: &Path) {
        let ended: Vec<_> = self
            .frames
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .filter(|writing| writing.path == path)
            .map(|writing| writing.ended.clone())
            .collect();
        for ended in ended {
            wait_ended(ended).await;
        }
    }

    /// Wait until no frame is being written, the ones entered while it
    /// waits included.
    pub async fn wait_all(&self) {
        loop {
            let ended: Vec<_> = self
                .frames
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .values()
                .map(|writing| writing.ended.clone())
                .collect();
            if ended.is_empty() {
                return;
            }
            debug!(frames = ended.len(), "waiting for frames being written");
            for ended in ended {
                wait_ended(ended).await;
            }
        }
    }

    /// The paths of every frame being written.
    #[must_use]
    pub fn paths(&self) -> Vec<PathBuf> {
        self.frames
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .map(|writing| writing.path.clone())
            .collect()
    }

    /// What the frame being written to `path` was taken as; `None` when
    /// none is.
    #[must_use]
    pub fn taken_as(&self, path: &Path) -> Option<TakenAs> {
        self.frames
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .find(|writing| writing.path == path)
            .map(|writing| writing.taken.clone())
    }

    /// The paths of the frames being written into `dir`.
    #[must_use]
    pub fn paths_in(&self, dir: &Path) -> Vec<PathBuf> {
        self.frames
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .filter(|writing| writing.path.parent() == Some(dir))
            .map(|writing| writing.path.clone())
            .collect()
    }
}

/// Wait for a write to end: its sender is dropped with its guard, which
/// is the only way the channel changes.
async fn wait_ended(mut ended: watch::Receiver<()>) {
    // `changed` errs once the sender is gone, which is the end of the
    // write; it never sees a value sent.
    while ended.changed().await.is_ok() {}
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
pub(crate) mod tests {
    use super::*;

    /// An unfiltered frame of `cam`, of a minute at 1x1.
    #[must_use]
    pub fn taken() -> TakenAs {
        TakenAs {
            camera_id: "cam".to_owned(),
            exposure_started_at: Timestamp::UNIX_EPOCH,
            duration: Duration::from_mins(1),
            filter: None,
            binning: Binning { x: 1, y: 1 },
            readout_mode: None,
            readout_mode_name: None,
            gain: None,
            offset: None,
        }
    }

    #[tokio::test]
    async fn a_lookup_of_a_frame_not_being_written_returns_at_once() {
        let frames = FramesBeingWritten::default();
        tokio::time::timeout(Duration::from_secs(1), frames.wait_for_document("absent"))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_lookup_waits_until_the_frame_s_write_ends() {
        let frames = FramesBeingWritten::default();
        let writing = frames.begin("doc", PathBuf::from("/data/m31/a.fits"), taken());
        let waiter = {
            let frames = frames.clone();
            tokio::spawn(async move { frames.wait_for_document("doc").await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            !waiter.is_finished(),
            "the lookup returned while the frame was being written"
        );
        drop(writing);
        tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn a_lookup_by_path_waits_until_the_frame_s_write_ends() {
        let frames = FramesBeingWritten::default();
        let path = PathBuf::from("/data/m31/a.fits");
        let writing = frames.begin("doc", path.clone(), taken());
        let waiter = {
            let frames = frames.clone();
            tokio::spawn(async move { frames.wait_for_path(&path).await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            !waiter.is_finished(),
            "the lookup returned while the frame was being written"
        );
        drop(writing);
        tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn wait_all_waits_for_every_frame_being_written() {
        let frames = FramesBeingWritten::default();
        let first = frames.begin("first", PathBuf::from("/data/a.fits"), taken());
        let second = frames.begin("second", PathBuf::from("/data/b.fits"), taken());
        let waiter = {
            let frames = frames.clone();
            tokio::spawn(async move { frames.wait_all().await })
        };
        drop(first);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            !waiter.is_finished(),
            "wait_all returned with a frame still being written"
        );
        drop(second);
        tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .unwrap()
            .unwrap();
    }

    #[test]
    fn paths_in_names_the_frames_being_written_into_that_directory_alone() {
        let frames = FramesBeingWritten::default();
        let _here = frames.begin("here", PathBuf::from("/data/m31/Light/a.fits"), taken());
        let _there = frames.begin("there", PathBuf::from("/data/m42/Light/b.fits"), taken());
        assert_eq!(
            frames.paths_in(Path::new("/data/m31/Light")),
            vec![PathBuf::from("/data/m31/Light/a.fits")]
        );
    }

    #[test]
    fn a_frame_leaves_the_registry_when_its_write_ends() {
        let frames = FramesBeingWritten::default();
        let path = PathBuf::from("/data/m31/a.fits");
        let writing = frames.begin("doc", path.clone(), taken());
        assert_eq!(frames.taken_as(&path), Some(taken()));
        drop(writing);
        assert_eq!(frames.taken_as(&path), None);
        assert_eq!(
            frames.paths_in(Path::new("/data/m31")),
            Vec::<PathBuf>::new()
        );
    }
}
