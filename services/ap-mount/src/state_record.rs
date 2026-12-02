//! The state record: what must outlive the process, beside the
//! configuration (`ap-mount.state.json` next to `ap-mount.json`).
//!
//! It holds the uninitialized verdict. Every write is atomic, and one lock
//! orders every read and write. It is written only when what it holds
//! changes, by a writer thread of its own, so a slow or stalled disk never
//! holds the poll; a write that fails is retried at every tick and logged
//! once at `warn!`, and the driver acts on what it holds in memory
//! meanwhile. A
//! record that exists and does not parse reads as the closed side: the
//! controller uninitialized. See `docs/services/ap-mount.md` § The state
//! record.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

/// Whether the controller knows where it points, as the driver judged it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Initialized,
    Uninitialized,
}

/// The file's contents.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<Verdict>,
}

/// What the record held when the service started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Loaded {
    /// No file.
    None,
    /// A file that parsed.
    Parsed(Record),
    /// A file that exists and does not parse, or cannot be read.
    Unreadable(String),
}

#[derive(Debug)]
struct Held {
    record: Record,
    /// Whether the file holds `record`.
    written: bool,
    /// Whether a failed write has been logged since the last success.
    warned: bool,
}

/// What the record and its writer thread share.
#[derive(Debug)]
struct Shared {
    path: PathBuf,
    held: Mutex<Held>,
}

/// The record, the lock that orders its reads and writes, and the writer
/// thread that writes the file.
#[derive(Debug)]
pub struct StateRecord {
    shared: Arc<Shared>,
    /// Wakes the writer thread; dropping it ends the thread.
    nudge: Sender<()>,
}

/// The record's path for the configuration at `config_path`.
#[must_use]
pub fn path_beside(config_path: &Path) -> PathBuf {
    config_path.with_extension("state.json")
}

impl StateRecord {
    /// Reads the record at `path`, logging a file that does not parse at
    /// `warn!`.
    pub fn open(path: PathBuf) -> (Self, Loaded) {
        let loaded = match std::fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str::<Record>(&text) {
                Ok(record) => Loaded::Parsed(record),
                Err(e) => Loaded::Unreadable(e.to_string()),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Loaded::None,
            Err(e) => Loaded::Unreadable(e.to_string()),
        };
        if let Loaded::Unreadable(why) = &loaded {
            warn!(
                path = %path.display(),
                "the state record does not parse ({why}); the controller is judged \
                 uninitialized until an initialization or the operator's declaration"
            );
        }
        let (record, written) = match &loaded {
            Loaded::Parsed(record) => (record.clone(), true),
            Loaded::None | Loaded::Unreadable(_) => (Record::default(), false),
        };
        let held = Held {
            record,
            written,
            warned: false,
        };
        let shared = Arc::new(Shared {
            path,
            held: Mutex::new(held),
        });
        let (nudge, woken) = mpsc::channel::<()>();
        let writer = Arc::clone(&shared);
        let spawned = std::thread::Builder::new()
            .name("ap-mount-state-record".to_owned())
            .spawn(move || {
                for () in woken {
                    writer.flush();
                }
            });
        if let Err(e) = spawned {
            warn!("the state record's writer thread could not start ({e}); it is not written");
        }
        (Self { shared, nudge }, loaded)
    }

    /// The verdict the record holds.
    #[must_use]
    pub fn verdict(&self) -> Option<Verdict> {
        self.shared.lock().record.verdict
    }

    /// Records `verdict`. The writer thread writes the file when it does
    /// not hold what the record holds, so a call while an earlier write
    /// failed retries it.
    pub fn set_verdict(&self, verdict: Verdict) {
        let mut held = self.shared.lock();
        if held.record.verdict != Some(verdict) {
            held.record.verdict = Some(verdict);
            held.written = false;
        }
        let unwritten = !held.written;
        drop(held);
        if unwritten {
            // The thread ends only when this sender drops.
            let _ = self.nudge.send(());
        }
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Writes what the file does not yet hold, the lock released while the
    /// disk works; a record changed meanwhile stays unwritten for the next
    /// nudge.
    fn flush(&self) {
        let record = {
            let held = self.lock();
            if held.written {
                return;
            }
            held.record.clone()
        };
        let result = serde_json::to_value(&record)
            .map_err(std::io::Error::other)
            .and_then(|value| rusty_photon_config::save(&self.path, &value));
        let mut held = self.lock();
        match result {
            Ok(()) => {
                debug!(path = %self.path.display(), ?record, "state record written");
                held.written = held.record == record;
                held.warned = false;
            }
            Err(e) => {
                if held.warned {
                    debug!(path = %self.path.display(), "state record write failed again: {e}");
                } else {
                    warn!(
                        path = %self.path.display(),
                        "the state record could not be written ({e}); retried at every poll"
                    );
                    held.warned = true;
                }
            }
        }
        drop(held);
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    /// Waits for the writer thread to leave `path` holding a record.
    fn written(path: &Path) -> String {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(text) = std::fs::read_to_string(path) {
                return text;
            }
            assert!(
                Instant::now() < deadline,
                "{} was never written",
                path.display()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn test_state_record_path_sits_beside_the_configuration() {
        assert_eq!(
            path_beside(Path::new("/etc/rp/ap-mount.json")),
            PathBuf::from("/etc/rp/ap-mount.state.json")
        );
    }

    #[test]
    fn test_state_record_absent_file_loads_as_none() {
        let dir = tempfile::tempdir().unwrap();
        let (record, loaded) = StateRecord::open(dir.path().join("r.json"));
        assert_eq!(loaded, Loaded::None);
        assert_eq!(record.verdict(), None);
    }

    #[test]
    fn test_state_record_unparsable_file_loads_as_unreadable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r.json");
        std::fs::write(&path, "{not json").unwrap();
        let (_, loaded) = StateRecord::open(path);
        assert!(matches!(loaded, Loaded::Unreadable(_)), "{loaded:?}");
    }

    #[test]
    fn test_state_record_verdict_is_written_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r.json");
        let (record, _) = StateRecord::open(path.clone());
        record.set_verdict(Verdict::Uninitialized);
        written(&path);
        let (reopened, loaded) = StateRecord::open(path);
        assert_eq!(
            loaded,
            Loaded::Parsed(Record {
                verdict: Some(Verdict::Uninitialized)
            })
        );
        assert_eq!(reopened.verdict(), Some(Verdict::Uninitialized));
    }

    #[test]
    fn test_state_record_unchanged_verdict_is_not_written_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r.json");
        std::fs::write(&path, r#"{"verdict": "initialized"}"#).unwrap();
        let (record, _) = StateRecord::open(path.clone());
        std::fs::remove_file(&path).unwrap();
        record.set_verdict(Verdict::Initialized);
        std::thread::sleep(Duration::from_millis(200));
        assert!(!path.exists());
    }

    #[test]
    fn test_state_record_failed_write_is_retried() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("sub");
        std::fs::write(&blocker, "a file where a directory must be").unwrap();
        let path = blocker.join("r.json");
        let (record, _) = StateRecord::open(path.clone());
        record.set_verdict(Verdict::Uninitialized);
        std::thread::sleep(Duration::from_millis(200));
        assert!(!path.exists());
        std::fs::remove_file(&blocker).unwrap();
        record.set_verdict(Verdict::Uninitialized);
        assert!(written(&path).contains("uninitialized"));
    }
}
