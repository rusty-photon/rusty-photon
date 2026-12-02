//! The state record: what must outlive the process, beside the
//! configuration (`ap-mount.state.json` next to `ap-mount.json`).
//!
//! It holds the uninitialized verdict. Every write is atomic, and one lock
//! orders every read and write. It is written only when what it holds
//! changes; a write that fails is retried at every tick and logged once at
//! `warn!`, and the driver acts on what it holds in memory meanwhile. A
//! record that exists and does not parse reads as the closed side: the
//! controller uninitialized. See `docs/services/ap-mount.md` § The state
//! record.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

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

/// The record and the lock that orders its reads and writes.
#[derive(Debug)]
pub struct StateRecord {
    path: PathBuf,
    held: Mutex<Held>,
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
        (
            Self {
                path,
                held: Mutex::new(held),
            },
            loaded,
        )
    }

    fn lock(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The verdict the record holds.
    #[must_use]
    pub fn verdict(&self) -> Option<Verdict> {
        self.lock().record.verdict
    }

    /// Records `verdict`, writing the file when it changes what the file
    /// holds.
    pub fn set_verdict(&self, verdict: Verdict) {
        let mut held = self.lock();
        if held.record.verdict != Some(verdict) {
            held.record.verdict = Some(verdict);
            held.written = false;
        }
        self.flush(&mut held);
        drop(held);
    }

    /// Writes what the file does not yet hold; the poll calls it at every
    /// tick, so a failed write is retried.
    pub fn retry(&self) {
        let mut held = self.lock();
        self.flush(&mut held);
        drop(held);
    }

    fn flush(&self, held: &mut Held) {
        if held.written {
            return;
        }
        let result = serde_json::to_value(&held.record)
            .map_err(std::io::Error::other)
            .and_then(|value| rusty_photon_config::save(&self.path, &value));
        match result {
            Ok(()) => {
                debug!(path = %self.path.display(), record = ?held.record, "state record written");
                held.written = true;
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(!path.exists());
        std::fs::remove_file(&blocker).unwrap();
        record.retry();
        assert!(path.exists());
    }
}
