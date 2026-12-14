//! The flat-timing store (docs/services/calibrator-flats.md § Store).
//!
//! One redb file holding a [`FlatRecord`] per train and filter, with the
//! `rp-targets` conventions — a `meta` table carrying `schema_version`,
//! serde-tolerant record values, and a refusal to open a file written by
//! a newer build.
//!
//! The store is pure storage. Who writes (a converged `train_flats`
//! search, and nothing else) and what a stale record means for a caller
//! are the workflow's business; this module only knows how to compare a
//! record against the camera facts it was trained at.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};
use rp_vocabulary::Binning;
use serde::{Deserialize, Serialize};

/// The schema version this build writes for a fresh store.
///
/// Additive record changes need no bump (new fields `#[serde(default)]`);
/// a breaking re-shape adds a migration step in `open_and_init` and
/// bumps this.
pub const CURRENT_SCHEMA_VERSION: u32 = 1;

const RECORDS_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("flat_records");
const META_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("meta");
const SCHEMA_VERSION_KEY: &str = "schema_version";

/// Separates the train id from the filter name in a record key: the
/// ASCII unit separator. A train id or filter name carrying it could
/// collide with another pair's key, so the store refuses one
/// ([`StoreError::InvalidKey`]) rather than assume it never happens.
const KEY_SEPARATOR: char = '\u{1f}';

/// Refuse a key part that carries [`KEY_SEPARATOR`].
fn check_key_part(field: &'static str, value: &str) -> Result<(), StoreError> {
    if value.contains(KEY_SEPARATOR) {
        return Err(StoreError::InvalidKey {
            field,
            value: value.to_owned(),
        });
    }
    Ok(())
}

/// What a converged search learned for one train and filter: the
/// timing, the binning it was learned at, and the camera facts it is
/// only valid at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlatRecord {
    pub train_id: String,
    /// The wheel filter name; `None` for a filterless train, which
    /// stores under the train id alone.
    #[serde(default)]
    pub filter: Option<String>,
    /// The exposure that produced the 50 % flat.
    #[serde(with = "humantime_serde")]
    pub duration: Duration,
    /// The ladder level the search settled on; `take_flats` relights
    /// the panel here.
    pub brightness: u32,
    /// The median the search converged at.
    pub median_adu: u32,
    /// The binning the search captured at, which `take_flats` captures
    /// at too: a binning the provider names, never one it read off the
    /// camera, so it is no camera fact.
    pub bin_x: u8,
    pub bin_y: u8,
    // --- the camera facts the record is only valid at ---
    pub max_adu: u32,
    #[serde(default)]
    pub gain: Option<i32>,
    #[serde(default)]
    pub offset: Option<i32>,
    /// The name of the camera's readout mode, as `rp` reports it;
    /// `None` when `rp` reports none, and in a record that carries no
    /// mode, which reads stale against a camera that reports one.
    #[serde(default)]
    pub readout_mode: Option<String>,
    pub camera_id: String,
    /// RFC 3339, UTC.
    pub trained_at: String,
}

/// What `rp` reports for a train's camera right now — the facts a
/// record is judged against.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CameraFacts {
    pub camera_id: String,
    pub max_adu: u32,
    pub gain: Option<i32>,
    pub offset: Option<i32>,
    /// The name of the camera's current readout mode; `None` when `rp`
    /// reports none.
    pub readout_mode: Option<String>,
}

/// One camera fact a record no longer matches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaleField {
    pub field: &'static str,
    pub recorded: String,
    pub current: String,
}

impl fmt::Display for StaleField {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} changed from {} to {}",
            self.field, self.recorded, self.current
        )
    }
}

fn fmt_optional<T: fmt::Display>(value: Option<T>) -> String {
    value.map_or_else(|| "none".to_owned(), |v| v.to_string())
}

impl FlatRecord {
    /// The store key for this record.
    #[must_use]
    pub fn key(&self) -> String {
        record_key(&self.train_id, self.filter.as_deref())
    }

    /// The binning the search captured at.
    #[must_use]
    pub const fn binning(&self) -> Binning {
        Binning {
            x: self.bin_x,
            y: self.bin_y,
        }
    }

    /// Every camera fact that differs between the record and `facts`,
    /// in a fixed order. Empty means the record is current.
    #[must_use]
    pub fn stale_fields(&self, facts: &CameraFacts) -> Vec<StaleField> {
        let mut stale = Vec::new();
        let mut check = |field: &'static str, recorded: String, current: String| {
            if recorded != current {
                stale.push(StaleField {
                    field,
                    recorded,
                    current,
                });
            }
        };
        check("camera_id", self.camera_id.clone(), facts.camera_id.clone());
        check(
            "max_adu",
            self.max_adu.to_string(),
            facts.max_adu.to_string(),
        );
        check("gain", fmt_optional(self.gain), fmt_optional(facts.gain));
        check(
            "offset",
            fmt_optional(self.offset),
            fmt_optional(facts.offset),
        );
        // Compared as names rather than as rendered text, so a mode
        // named "none" is not taken for a camera that reports no mode.
        if self.readout_mode != facts.readout_mode {
            stale.push(StaleField {
                field: "readout_mode",
                recorded: fmt_optional(self.readout_mode.as_deref()),
                current: fmt_optional(facts.readout_mode.as_deref()),
            });
        }
        stale
    }
}

/// The store key for a train and filter: the bare train id for a
/// filterless train, otherwise the train id, the separator and the
/// filter name — so `None` and an empty filter name never collide.
#[must_use]
pub fn record_key(train_id: &str, filter: Option<&str>) -> String {
    filter.map_or_else(
        || train_id.to_owned(),
        |filter| format!("{train_id}{KEY_SEPARATOR}{filter}"),
    )
}

/// Errors from the store. See the `rp-targets` crate design for the
/// redb-generation vs schema-version distinction.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// The parent directory of the store file could not be created.
    #[error("failed to create the store directory '{}': {source}", path.display())]
    CreateDir {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// Failed to open or create the redb file. Never constructed for a
    /// redb-format generation bump — see [`Self::RedbUpgradeRequired`].
    #[error("failed to open the flat-timing store: {0}")]
    Open(redb::DatabaseError),
    #[error("failed to begin transaction: {0}")]
    Txn(#[from] redb::TransactionError),
    #[error("failed to open table: {0}")]
    Table(#[from] redb::TableError),
    #[error("storage error: {0}")]
    Storage(#[from] redb::StorageError),
    #[error("failed to commit transaction: {0}")]
    Commit(#[from] redb::CommitError),
    #[error("failed to encode/decode a flat record: {0}")]
    Encode(#[from] serde_json::Error),
    /// The redb file-format generation on disk is older than this
    /// build's redb understands; run the documented one-time
    /// `redb::Database::upgrade()`.
    #[error(
        "the flat-timing store's file format requires a one-time redb upgrade (see docs/crates/rp-targets.md)"
    )]
    RedbUpgradeRequired,
    /// The on-disk `schema_version` is newer than this build supports.
    #[error("on-disk schema version {found} is newer than this build supports (max {supported})")]
    UnsupportedSchemaVersion { found: u32, supported: u32 },
    /// The blocking task running a redb operation panicked or was
    /// cancelled.
    #[error("flat-timing store blocking task join error: {0}")]
    Join(String),
    /// A `meta` value was not shaped as this module writes it.
    #[error("the flat-timing store's meta table is corrupt: {0}")]
    Corrupt(String),
    /// A train id or filter name carries the reserved key separator
    /// (U+001F), which would let two records share one key.
    #[error("{field} {value:?} contains the reserved key separator U+001F")]
    InvalidKey { field: &'static str, value: String },
}

/// The store: one redb file, opened once at startup and shared behind an
/// `Arc`. Every operation runs its transaction on the Tokio blocking
/// pool.
#[derive(Debug, Clone)]
pub struct FlatStore {
    db: Arc<Database>,
}

impl FlatStore {
    /// Open (creating if absent) the store at `path`, creating its parent
    /// directory, initializing a fresh file's `schema_version` or
    /// checking an existing one.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::CreateDir`] if the parent directory cannot
    /// be created, [`StoreError::RedbUpgradeRequired`] if the file was
    /// written by an older redb generation,
    /// [`StoreError::UnsupportedSchemaVersion`] if it was written by a
    /// newer build, or the relevant I/O variant otherwise.
    pub async fn open(path: impl Into<PathBuf>) -> Result<Self, StoreError> {
        let path = path.into();
        let db = tokio::task::spawn_blocking(move || open_and_init(&path))
            .await
            .map_err(|e| StoreError::Join(e.to_string()))??;
        Ok(Self { db: Arc::new(db) })
    }

    /// A store held in memory, initialized as a fresh file is.
    ///
    /// Every redb commit flushes its file to the disk, so a test that
    /// opens a file pays a flush per write and runs as slowly as the
    /// disk under it answers. A test whose subject is not the file holds
    /// its store here; the store's own tests open the file.
    #[cfg(test)]
    pub(crate) fn in_memory() -> Self {
        let db = Database::builder()
            .create_with_backend(redb::backends::InMemoryBackend::new())
            .unwrap();
        Self {
            db: Arc::new(init_schema(db).unwrap()),
        }
    }

    /// Write `record`, overwriting any record for the same train and
    /// filter.
    ///
    /// # Errors
    ///
    /// Returns the redb or encoding variant of [`StoreError`].
    pub async fn put(&self, record: FlatRecord) -> Result<(), StoreError> {
        check_key_part("train_id", &record.train_id)?;
        if let Some(filter) = &record.filter {
            check_key_part("filter", filter)?;
        }
        let db = Arc::clone(&self.db);
        tokio::task::spawn_blocking(move || put_sync(&db, &record))
            .await
            .map_err(|e| StoreError::Join(e.to_string()))?
    }

    /// The record for `train_id` and `filter`, if any.
    ///
    /// # Errors
    ///
    /// Returns the redb or decoding variant of [`StoreError`].
    pub async fn get(
        &self,
        train_id: &str,
        filter: Option<&str>,
    ) -> Result<Option<FlatRecord>, StoreError> {
        check_key_part("train_id", train_id)?;
        if let Some(filter) = filter {
            check_key_part("filter", filter)?;
        }
        let db = Arc::clone(&self.db);
        let key = record_key(train_id, filter);
        tokio::task::spawn_blocking(move || get_sync(&db, &key))
            .await
            .map_err(|e| StoreError::Join(e.to_string()))?
    }

    /// Every record for `train_id`, in key order (filterless first, then
    /// filters by name).
    ///
    /// # Errors
    ///
    /// Returns the redb or decoding variant of [`StoreError`].
    pub async fn list(&self, train_id: &str) -> Result<Vec<FlatRecord>, StoreError> {
        check_key_part("train_id", train_id)?;
        let db = Arc::clone(&self.db);
        let train_id = train_id.to_owned();
        tokio::task::spawn_blocking(move || list_sync(&db, &train_id))
            .await
            .map_err(|e| StoreError::Join(e.to_string()))?
    }
}

fn open_and_init(path: &Path) -> Result<Database, StoreError> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|source| StoreError::CreateDir {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    let db = Database::create(path).map_err(|e| match e {
        redb::DatabaseError::UpgradeRequired(_) => StoreError::RedbUpgradeRequired,
        other => StoreError::Open(other),
    })?;
    init_schema(db)
}

/// Give a fresh database its tables and `schema_version`, or check the
/// version of one that has them.
fn init_schema(db: Database) -> Result<Database, StoreError> {
    let write_txn = db.begin_write()?;
    {
        // Touch the records table so a fresh file always has both tables.
        write_txn.open_table(RECORDS_TABLE)?;

        let mut meta = write_txn.open_table(META_TABLE)?;
        let found = match meta.get(SCHEMA_VERSION_KEY)? {
            None => None,
            Some(bytes) => Some(decode_schema_version(bytes.value())?),
        };
        match found {
            None => {
                meta.insert(
                    SCHEMA_VERSION_KEY,
                    CURRENT_SCHEMA_VERSION.to_le_bytes().as_slice(),
                )?;
            }
            Some(found) if found > CURRENT_SCHEMA_VERSION => {
                return Err(StoreError::UnsupportedSchemaVersion {
                    found,
                    supported: CURRENT_SCHEMA_VERSION,
                });
            }
            Some(found) => {
                // found < CURRENT_SCHEMA_VERSION would run ordered
                // migration steps here; there are none.
                if found < CURRENT_SCHEMA_VERSION {
                    meta.insert(
                        SCHEMA_VERSION_KEY,
                        CURRENT_SCHEMA_VERSION.to_le_bytes().as_slice(),
                    )?;
                }
            }
        }
    }
    write_txn.commit()?;
    Ok(db)
}

fn decode_schema_version(bytes: &[u8]) -> Result<u32, StoreError> {
    let array: [u8; 4] = bytes.try_into().map_err(|_| {
        StoreError::Corrupt(format!(
            "schema_version value is {} bytes, expected 4",
            bytes.len()
        ))
    })?;
    Ok(u32::from_le_bytes(array))
}

fn put_sync(db: &Database, record: &FlatRecord) -> Result<(), StoreError> {
    let write_txn = db.begin_write()?;
    {
        let mut table = write_txn.open_table(RECORDS_TABLE)?;
        let bytes = serde_json::to_vec(record)?;
        table.insert(record.key().as_str(), bytes.as_slice())?;
    }
    write_txn.commit()?;
    Ok(())
}

fn get_sync(db: &Database, key: &str) -> Result<Option<FlatRecord>, StoreError> {
    let read_txn = db.begin_read()?;
    let table = read_txn.open_table(RECORDS_TABLE)?;
    let record = match table.get(key)? {
        Some(value) => Some(serde_json::from_slice(value.value())?),
        None => None,
    };
    Ok(record)
}

fn list_sync(db: &Database, train_id: &str) -> Result<Vec<FlatRecord>, StoreError> {
    let read_txn = db.begin_read()?;
    let table = read_txn.open_table(RECORDS_TABLE)?;
    // Exactly the two key forms of this train: the bare id (filterless)
    // and `<id><separator>…` (filtered). A bare-prefix match would also
    // catch another train whose id merely starts with this one.
    let filtered_prefix = format!("{train_id}{KEY_SEPARATOR}");
    let mut out = Vec::new();
    for entry in table.iter()? {
        let (key, value) = entry?;
        let key = key.value();
        if key == train_id || key.starts_with(&filtered_prefix) {
            out.push(serde_json::from_slice(value.value())?);
        }
    }
    Ok(out)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    const MODE: &str = "PhotoGraphic DSO 16BIT";

    fn facts() -> CameraFacts {
        CameraFacts {
            camera_id: "main-cam".into(),
            max_adu: 65_535,
            gain: Some(100),
            offset: Some(10),
            readout_mode: Some(MODE.into()),
        }
    }

    fn record(train: &str, filter: Option<&str>) -> FlatRecord {
        FlatRecord {
            train_id: train.into(),
            filter: filter.map(str::to_owned),
            duration: Duration::from_millis(1200),
            brightness: 127,
            median_adu: 32_100,
            max_adu: 65_535,
            bin_x: 1,
            bin_y: 1,
            gain: Some(100),
            offset: Some(10),
            readout_mode: Some(MODE.into()),
            camera_id: "main-cam".into(),
            trained_at: "2026-09-05T19:02:11Z".into(),
        }
    }

    async fn open_temp() -> (FlatStore, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let store = FlatStore::open(dir.path().join("calibrator-flats.redb"))
            .await
            .unwrap();
        (store, dir)
    }

    #[tokio::test]
    async fn open_creates_the_parent_directory() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("state").join("flats.redb");
        FlatStore::open(&path).await.unwrap();
        assert!(path.exists());
    }

    #[tokio::test]
    async fn get_absent_record_returns_none() {
        let (store, _dir) = open_temp().await;
        assert_eq!(store.get("main", Some("Luminance")).await.unwrap(), None);
    }

    #[tokio::test]
    async fn put_then_get_round_trips() {
        let (store, _dir) = open_temp().await;
        let record = record("main", Some("Luminance"));
        store.put(record.clone()).await.unwrap();
        assert_eq!(
            store.get("main", Some("Luminance")).await.unwrap(),
            Some(record)
        );
    }

    #[tokio::test]
    async fn a_put_for_the_same_train_and_filter_overwrites() {
        let (store, _dir) = open_temp().await;
        store.put(record("main", Some("Luminance"))).await.unwrap();
        let mut newer = record("main", Some("Luminance"));
        newer.duration = Duration::from_secs(3);
        newer.brightness = 63;
        store.put(newer.clone()).await.unwrap();

        assert_eq!(
            store.get("main", Some("Luminance")).await.unwrap(),
            Some(newer)
        );
        assert_eq!(store.list("main").await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_filterless_train_stores_under_the_train_id_alone() {
        let (store, _dir) = open_temp().await;
        let osc = record("osc", None);
        store.put(osc.clone()).await.unwrap();
        assert_eq!(store.get("osc", None).await.unwrap(), Some(osc));
        // An empty filter name is a different key, not the filterless one.
        assert_eq!(store.get("osc", Some("")).await.unwrap(), None);
        assert_eq!(record_key("osc", None), "osc");
        assert_eq!(record_key("osc", Some("")), "osc\u{1f}");
        assert_eq!(record_key("osc", Some("L")), "osc\u{1f}L");
    }

    #[tokio::test]
    async fn list_returns_only_the_trains_records_in_key_order() {
        let (store, _dir) = open_temp().await;
        store.put(record("main", Some("Red"))).await.unwrap();
        store.put(record("main", Some("Blue"))).await.unwrap();
        store.put(record("main", None)).await.unwrap();
        store.put(record("guide", Some("Red"))).await.unwrap();
        // "main-2" shares a prefix with "main" but is a different train,
        // filtered or not.
        store.put(record("main-2", Some("Red"))).await.unwrap();
        store.put(record("main-2", None)).await.unwrap();

        let filters: Vec<Option<String>> = store
            .list("main")
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.filter)
            .collect();
        assert_eq!(filters, vec![None, Some("Blue".into()), Some("Red".into())]);
    }

    #[tokio::test]
    async fn a_key_part_carrying_the_separator_is_refused() {
        let (store, _dir) = open_temp().await;
        let err = store
            .put(record("main", Some("L\u{1f}R")))
            .await
            .unwrap_err();
        assert!(
            matches!(
                &err,
                StoreError::InvalidKey {
                    field: "filter",
                    ..
                }
            ),
            "{err:?}"
        );
        assert!(err.to_string().contains("U+001F"), "{err}");

        let err = store.get("ma\u{1f}in", None).await.unwrap_err();
        assert!(
            matches!(
                err,
                StoreError::InvalidKey {
                    field: "train_id",
                    ..
                }
            ),
            "{err:?}"
        );
        let err = store.list("ma\u{1f}in").await.unwrap_err();
        assert!(matches!(err, StoreError::InvalidKey { .. }), "{err:?}");
        assert!(
            store.list("main").await.unwrap().is_empty(),
            "nothing was written"
        );
    }

    #[tokio::test]
    async fn reopen_preserves_records() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("flats.redb");
        {
            let store = FlatStore::open(&path).await.unwrap();
            store.put(record("main", Some("Red"))).await.unwrap();
        }
        let store = FlatStore::open(&path).await.unwrap();
        assert!(store.get("main", Some("Red")).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn open_rejects_a_newer_schema_version() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("flats.redb");
        let db = Database::create(&path).unwrap();
        let write_txn = db.begin_write().unwrap();
        {
            let mut meta = write_txn.open_table(META_TABLE).unwrap();
            meta.insert(
                SCHEMA_VERSION_KEY,
                (CURRENT_SCHEMA_VERSION + 1).to_le_bytes().as_slice(),
            )
            .unwrap();
        }
        write_txn.commit().unwrap();
        drop(db);

        let err = FlatStore::open(&path).await.unwrap_err();
        assert!(
            matches!(err, StoreError::UnsupportedSchemaVersion { found, .. } if found == CURRENT_SCHEMA_VERSION + 1),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn a_record_written_by_an_older_shape_still_reads() {
        // Serde tolerance: a stored value without the optional fields
        // deserializes with them defaulted.
        let (store, _dir) = open_temp().await;
        let db = Arc::clone(&store.db);
        tokio::task::spawn_blocking(move || {
            let write_txn = db.begin_write().unwrap();
            {
                let mut table = write_txn.open_table(RECORDS_TABLE).unwrap();
                let legacy = serde_json::json!({
                    "train_id": "main", "duration": "1s", "brightness": 255,
                    "median_adu": 30000, "max_adu": 65535, "bin_x": 1, "bin_y": 1,
                    "camera_id": "main-cam", "trained_at": "2026-01-01T00:00:00Z",
                    "future_field": true
                });
                table
                    .insert(
                        record_key("main", None).as_str(),
                        serde_json::to_vec(&legacy).unwrap().as_slice(),
                    )
                    .unwrap();
            }
            write_txn.commit().unwrap();
        })
        .await
        .unwrap();

        let stored = store.get("main", None).await.unwrap().unwrap();
        assert_eq!(stored.filter, None);
        assert_eq!(stored.gain, None);
        assert_eq!(stored.offset, None);
        assert_eq!(stored.readout_mode, None);
    }

    #[test]
    fn a_matching_record_has_no_stale_fields() {
        let stale = record("main", Some("L")).stale_fields(&facts());
        assert!(stale.is_empty(), "{stale:?}");
    }

    #[test]
    fn every_camera_fact_is_judged_by_name() {
        let record = record("main", Some("L"));

        let mut changed = facts();
        changed.camera_id = "new-cam".into();
        let stale = record.stale_fields(&changed);
        assert_eq!(stale.len(), 1);
        assert_eq!(
            stale[0].to_string(),
            "camera_id changed from main-cam to new-cam"
        );

        let mut changed = facts();
        changed.max_adu = 4095;
        assert_eq!(
            record.stale_fields(&changed)[0].to_string(),
            "max_adu changed from 65535 to 4095"
        );

        let mut changed = facts();
        changed.gain = Some(120);
        assert_eq!(
            record.stale_fields(&changed)[0].to_string(),
            "gain changed from 100 to 120"
        );

        let mut changed = facts();
        changed.offset = None;
        assert_eq!(
            record.stale_fields(&changed)[0].to_string(),
            "offset changed from 10 to none"
        );

        let mut changed = facts();
        changed.readout_mode = Some("High Gain Mode".into());
        let stale = record.stale_fields(&changed);
        assert_eq!(stale.len(), 1);
        assert_eq!(
            stale[0].to_string(),
            "readout_mode changed from PhotoGraphic DSO 16BIT to High Gain Mode"
        );
    }

    #[test]
    fn a_record_without_a_readout_mode_is_stale_against_a_camera_reporting_one() {
        let mut record = record("main", Some("L"));
        record.readout_mode = None;
        let stale = record.stale_fields(&facts());
        assert_eq!(stale.len(), 1);
        assert_eq!(
            stale[0].to_string(),
            "readout_mode changed from none to PhotoGraphic DSO 16BIT"
        );
    }

    #[test]
    fn a_camera_without_a_readout_mode_matches_a_record_without_one() {
        let mut record = record("main", Some("L"));
        record.readout_mode = None;
        let mut facts = facts();
        facts.readout_mode = None;
        let stale = record.stale_fields(&facts);
        assert!(stale.is_empty(), "{stale:?}");
    }

    #[test]
    fn a_readout_mode_named_none_is_not_a_camera_without_a_mode() {
        let mut record = record("main", Some("L"));
        record.readout_mode = None;
        let mut facts = facts();
        facts.readout_mode = Some("none".into());
        let stale = record.stale_fields(&facts);
        assert_eq!(stale.len(), 1);
        assert_eq!(stale[0].field, "readout_mode");
    }

    #[test]
    fn a_record_at_any_binning_is_judged_by_the_camera_facts_alone() {
        let mut record = record("main", Some("L"));
        record.bin_x = 2;
        record.bin_y = 2;
        assert_eq!(record.binning(), Binning { x: 2, y: 2 });
        let stale = record.stale_fields(&facts());
        assert!(stale.is_empty(), "{stale:?}");
    }

    #[test]
    fn a_driver_without_gain_matches_a_record_without_gain() {
        let mut record = record("main", Some("L"));
        record.gain = None;
        record.offset = None;
        let mut facts = facts();
        facts.gain = None;
        facts.offset = None;
        let stale = record.stale_fields(&facts);
        assert!(stale.is_empty(), "{stale:?}");
    }
}
