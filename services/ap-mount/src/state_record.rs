//! The state record: what must outlive the process, beside the
//! configuration (`ap-mount.state.json` next to `ap-mount.json`).
//!
//! It holds the uninitialized verdict, the park record and the operator's
//! disarm of the servo's watchdog, and keeps any other key the file holds. Every write is atomic, and one lock orders
//! every read and write. It is written only when what it holds changes, by
//! a writer thread of its own, so a slow or stalled disk never holds the
//! poll; a write that fails is retried at every tick and logged once at
//! `warn!`, and the driver acts on what it holds in memory meanwhile.
//!
//! The process opens the record once: a reload keeps the record in memory,
//! with its one writer thread, so a change not yet written survives the
//! reload and no write of the old server can land after one of the new.
//! A record that exists and does not parse reads as the closed side: the
//! controller uninitialized, no park record, the watchdog disarmed until
//! the operator arms it. See
//! `docs/services/ap-mount.md` § The state record.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use tracing::{debug, warn};

use crate::config::ParkPosition;

/// Whether the controller knows where it points, as the driver judged it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Initialized,
    Uninitialized,
}

/// Whether the park record holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParkRecordState {
    Holds,
    Void,
}

/// The configured site a park record was written for.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RecordedSite {
    pub latitude_degrees: f64,
    pub longitude_degrees: f64,
}

/// The reading that confirmed a park's pose.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecordedReading {
    pub hour_angle_hours: f64,
    pub declination_degrees: f64,
    pub pier_side: String,
}

/// A park of the driver's that ended at the configured pose, or its void.
/// Every field but the state may be absent; a record without the pose, the
/// site or the endpoint does not hold.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParkRecord {
    pub state: ParkRecordState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pose: Option<ParkPosition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<RecordedSite>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reading: Option<RecordedReading>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub void_reason: Option<String>,
}

impl ParkRecord {
    /// The record voided for `reason`, its pose and reading kept.
    #[must_use]
    pub fn voided(&self, reason: &str) -> Self {
        Self {
            state: ParkRecordState::Void,
            void_reason: Some(reason.to_owned()),
            ..self.clone()
        }
    }
}

/// The file's contents.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Record {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<Verdict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub park_record: Option<ParkRecord>,
    /// The operator's disarm of the servo's watchdog, which holds across
    /// reloads and restarts until the operator arms it again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watchdog_disarmed: Option<bool>,
    /// The keys this driver does not read, kept as the file holds them.
    #[serde(flatten)]
    pub other: serde_json::Map<String, serde_json::Value>,
}

/// What the record held when the service started.
#[derive(Debug, Clone, PartialEq)]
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
    /// Woken after every write the writer thread makes, landed or failed.
    flushed: Notify,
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
    /// `warn!`. A record that does not parse holds the verdict
    /// uninitialized, to be written over the file at the next change.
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
                 uninitialized until an initialization or the operator's declaration, and no \
                 park record holds"
            );
        }
        let (record, written) = match &loaded {
            Loaded::Parsed(record) => (record.clone(), true),
            // No file and an empty record say the same.
            Loaded::None => (Record::default(), true),
            Loaded::Unreadable(_) => (
                Record {
                    verdict: Some(Verdict::Uninitialized),
                    watchdog_disarmed: Some(true),
                    ..Record::default()
                },
                false,
            ),
        };
        let held = Held {
            record,
            written,
            warned: false,
        };
        let shared = Arc::new(Shared {
            path,
            held: Mutex::new(held),
            flushed: Notify::new(),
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

    /// The path the record is written to.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.shared.path
    }

    /// The verdict the record holds.
    #[must_use]
    pub fn verdict(&self) -> Option<Verdict> {
        self.shared.lock().record.verdict
    }

    /// The park record the record holds.
    #[must_use]
    pub fn park_record(&self) -> Option<ParkRecord> {
        self.shared.lock().record.park_record.clone()
    }

    /// Whether the operator has disarmed the servo's watchdog.
    #[must_use]
    pub fn watchdog_disarmed(&self) -> bool {
        self.shared.lock().record.watchdog_disarmed == Some(true)
    }

    /// Records the operator's disarm of the servo's watchdog, or its
    /// re-arm. A disarm also voids a park record that holds: it is how the
    /// procedures hand the mount to another program, whose motion the
    /// driver cannot see.
    pub fn set_watchdog_disarmed(&self, disarmed: bool) {
        self.update(|r| r.watchdog_disarmed = Some(disarmed));
        debug!(disarmed, "the watchdog's disarm is recorded");
        if disarmed {
            self.void_park_record("the operator disarmed the watchdog");
        }
    }

    /// Records `verdict`. The writer thread writes the file when it does
    /// not hold what the record holds, so a call while an earlier write
    /// failed retries it.
    pub fn set_verdict(&self, verdict: Verdict) {
        self.update(|r| r.verdict = Some(verdict));
    }

    /// Records `record` as the park record.
    pub fn set_park_record(&self, record: ParkRecord) {
        self.update(|r| r.park_record = Some(record));
    }

    /// Voids a park record that holds, for `reason`, and says whether it
    /// did; one already void, or none, is left as it is.
    pub fn void_park_record(&self, reason: &str) -> bool {
        let mut voided = false;
        self.update(|r| {
            if let Some(park) = r
                .park_record
                .as_ref()
                .filter(|p| p.state == ParkRecordState::Holds)
            {
                r.park_record = Some(park.voided(reason));
                voided = true;
            }
        });
        if voided {
            debug!(reason, "the park record is voided");
        }
        voided
    }

    /// Changes the record in memory with `change`, and wakes the writer
    /// thread while the file does not hold what memory holds.
    fn update(&self, change: impl FnOnce(&mut Record)) {
        let mut held = self.shared.lock();
        let before = held.record.clone();
        change(&mut held.record);
        if held.record != before {
            held.written = false;
        }
        let unwritten = !held.written;
        drop(held);
        if unwritten {
            // The thread ends only when this sender drops.
            let _ = self.nudge.send(());
        }
    }

    /// Waits, up to `wait`, until the file holds what memory holds, and
    /// says whether it does.
    pub async fn written_within(&self, wait: Duration) -> bool {
        let deadline = tokio::time::Instant::now().checked_add(wait);
        loop {
            let flushed = self.shared.flushed.notified();
            tokio::pin!(flushed);
            flushed.as_mut().enable();
            if self.shared.lock().written {
                return true;
            }
            let Some(deadline) = deadline else {
                return false;
            };
            if tokio::time::timeout_at(deadline, flushed).await.is_err() {
                return self.shared.lock().written;
            }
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
        self.flushed.notify_waiters();
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    /// `pkg/doctor.toml` declares the record as the service's state file, so
    /// doctor never takes it for a misnamed config
    /// (docs/services/doctor.md §The derived catalog); the name is the one
    /// the driver writes beside its packaged config.
    #[test]
    fn test_doctor_toml_state_file_is_the_record_beside_the_config() {
        let meta =
            rusty_photon_server_config::doctor_toml::parse(include_str!("../pkg/doctor.toml"))
                .unwrap();
        let record = path_beside(Path::new("ap-mount.json"));
        assert_eq!(meta.state_file.as_deref(), Some(record.to_str().unwrap()));
    }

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

    fn holding() -> ParkRecord {
        ParkRecord {
            state: ParkRecordState::Holds,
            pose: Some(ParkPosition::Park3),
            site: None,
            endpoint: None,
            reading: None,
            confirmed_at: None,
            void_reason: None,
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
    fn test_state_record_unparsable_file_loads_as_unreadable_and_uninitialized() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r.json");
        std::fs::write(&path, "{not json").unwrap();
        let (record, loaded) = StateRecord::open(path);
        assert!(matches!(loaded, Loaded::Unreadable(_)), "{loaded:?}");
        assert_eq!(record.verdict(), Some(Verdict::Uninitialized));
        assert_eq!(record.park_record(), None);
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
                verdict: Some(Verdict::Uninitialized),
                ..Record::default()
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

    #[test]
    fn test_state_record_minimal_park_record_parses() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r.json");
        std::fs::write(
            &path,
            r#"{"verdict": "initialized", "park_record": {"state": "holds", "pose": "park_3"}}"#,
        )
        .unwrap();
        let (record, _) = StateRecord::open(path);
        assert_eq!(record.park_record(), Some(holding()));
    }

    #[test]
    fn test_state_record_void_writes_the_reason_and_keeps_the_pose() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r.json");
        let (record, _) = StateRecord::open(path.clone());
        record.set_park_record(holding());
        assert!(record.void_park_record("unpark"));
        assert!(!record.void_park_record("again"), "a void record stays");
        let park = record.park_record().unwrap();
        assert_eq!(park.state, ParkRecordState::Void);
        assert_eq!(park.void_reason.as_deref(), Some("unpark"));
        assert_eq!(park.pose, Some(ParkPosition::Park3));
        let text = written(&path);
        assert!(text.contains("\"void\""), "{text}");
    }

    #[test]
    fn test_state_record_keys_it_does_not_read_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r.json");
        std::fs::write(&path, r#"{"a_later_key": true}"#).unwrap();
        let (record, _) = StateRecord::open(path.clone());
        std::fs::remove_file(&path).unwrap();
        record.set_verdict(Verdict::Initialized);
        let text = written(&path);
        assert!(text.contains("a_later_key"), "{text}");
    }

    #[test]
    fn test_state_record_watchdog_disarm_is_written_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r.json");
        let (record, _) = StateRecord::open(path.clone());
        assert!(!record.watchdog_disarmed());
        record.set_watchdog_disarmed(true);
        let text = written(&path);
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            value["watchdog_disarmed"],
            serde_json::json!(true),
            "{text}"
        );
        let (reopened, _) = StateRecord::open(path);
        assert!(reopened.watchdog_disarmed());
    }

    #[test]
    fn test_state_record_watchdog_disarm_voids_the_park_record() {
        let dir = tempfile::tempdir().unwrap();
        let (record, _) = StateRecord::open(dir.path().join("r.json"));
        record.set_park_record(holding());
        record.set_watchdog_disarmed(true);
        assert_eq!(record.park_record().unwrap().state, ParkRecordState::Void);
    }

    #[test]
    fn test_state_record_watchdog_re_arm_clears_the_disarm_and_leaves_the_park_record() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r.json");
        std::fs::write(&path, r#"{"watchdog_disarmed": true}"#).unwrap();
        let (record, _) = StateRecord::open(path);
        record.set_park_record(holding());
        record.set_watchdog_disarmed(false);
        assert!(!record.watchdog_disarmed());
        assert_eq!(record.park_record(), Some(holding()));
    }

    #[test]
    fn test_state_record_unparsable_file_reads_the_watchdog_disarmed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r.json");
        std::fs::write(&path, "{not json").unwrap();
        let (record, _) = StateRecord::open(path);
        assert!(record.watchdog_disarmed());
    }

    #[tokio::test]
    async fn test_state_record_written_within_waits_for_the_write() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r.json");
        let (record, _) = StateRecord::open(path.clone());
        record.set_park_record(holding());
        assert!(record.written_within(Duration::from_secs(5)).await);
        assert!(std::fs::read_to_string(&path)
            .unwrap()
            .contains("\"holds\""));
    }

    #[tokio::test]
    async fn test_state_record_written_within_gives_up_on_a_failing_disk() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("sub");
        std::fs::write(&blocker, "a file where a directory must be").unwrap();
        let (record, _) = StateRecord::open(blocker.join("r.json"));
        record.set_park_record(holding());
        assert!(!record.written_within(Duration::from_millis(300)).await);
        assert_eq!(
            record.park_record().map(|p| p.state),
            Some(ParkRecordState::Holds),
            "memory holds what the disk refused"
        );
    }
}
