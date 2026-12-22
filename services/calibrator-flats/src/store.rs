//! The flat-timing store (docs/services/calibrator-flats.md § Store).
//!
//! One redb file holding a [`FlatRecord`] per train, filter, binning and
//! camera settings, with the `rp-targets` conventions — a `meta` table
//! carrying `schema_version`, serde-tolerant record values, and a refusal
//! to open a file written by a newer build.
//!
//! The store is pure storage. Who writes (a converged `train_flats`
//! search) and who removes (`delete_flat_training`), and what a stale
//! record means for a caller, are the workflow's business; this module
//! only knows how to key a record, how to compare it against the camera
//! facts it was trained at, and how to remove a set of records all or
//! none.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition, WriteTransaction};
use rp_vocabulary::Binning;
use serde::{Deserialize, Serialize};
use tracing::debug;

/// The schema version this build writes for a fresh store.
///
/// Additive record changes need no bump (new fields `#[serde(default)]`);
/// a breaking re-shape adds a migration step in `init_schema` and bumps
/// this. Version 2 keys a record by its binning and settings as well as
/// its train and filter; a version-1 store is re-keyed at open.
pub const CURRENT_SCHEMA_VERSION: u32 = 2;

const RECORDS_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("flat_records");
const META_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("meta");
const SCHEMA_VERSION_KEY: &str = "schema_version";

/// Separates the parts of a record key: the ASCII unit separator. A part
/// carrying it could collide with another record's key, so the store
/// refuses one ([`StoreError::InvalidKey`]) rather than assume it never
/// happens.
const KEY_SEPARATOR: char = '\u{1f}';

/// Refuse a key part that carries [`KEY_SEPARATOR`].
fn check_key_part(field: &'static str, value: &str) -> Result<(), StoreError> {
    if value.contains(KEY_SEPARATOR) {
        return Err(StoreError::InvalidKey {
            field,
            value: value.to_owned(),
            reason: "contains the reserved key separator U+001F",
        });
    }
    Ok(())
}

/// Refuse a named key part that is empty: an empty part is the key of a
/// filterless train's records, or of a `null` setting, so a name `""`
/// would collide with it.
fn check_named_part(field: &'static str, value: &str) -> Result<(), StoreError> {
    check_key_part(field, value)?;
    if value.is_empty() {
        return Err(StoreError::InvalidKey {
            field,
            value: value.to_owned(),
            reason: "is empty, which the key keeps for a part that names nothing",
        });
    }
    Ok(())
}

/// The binning and camera settings a flat is taken at.
///
/// What every capture of a run names, and the part of a record's key
/// after its train and filter (docs/services/calibrator-flats.md
/// § Binning and camera settings). `None` says the camera has no such
/// property.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CaptureSettings {
    pub binning: Binning,
    /// The name of one of the camera's readout modes.
    pub readout_mode: Option<String>,
    pub gain: Option<i32>,
    pub offset: Option<i32>,
}

/// `1x1, readout mode High Gain Mode 16BIT, gain 30, offset 10`, leaving
/// out a setting the camera does not have.
impl fmt::Display for CaptureSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.binning)?;
        if let Some(mode) = &self.readout_mode {
            write!(f, ", readout mode {mode}")?;
        }
        if let Some(gain) = self.gain {
            write!(f, ", gain {gain}")?;
        }
        if let Some(offset) = self.offset {
            write!(f, ", offset {offset}")?;
        }
        Ok(())
    }
}

/// What a converged search learned for one train and filter at one
/// binning and set of camera settings: the timing, the settings it was
/// learned at, and the camera facts it is only valid at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlatRecord {
    pub train_id: String,
    /// The wheel filter name; `None` for a filterless train, whose
    /// records leave the key's filter part empty.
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
    // --- the binning and settings the search captured at: the key ---
    pub bin_x: u8,
    pub bin_y: u8,
    #[serde(default)]
    pub gain: Option<i32>,
    #[serde(default)]
    pub offset: Option<i32>,
    /// The name of the camera's readout mode, as `rp` lists it; `None`
    /// for a camera without readout modes.
    #[serde(default)]
    pub readout_mode: Option<String>,
    // --- the camera facts the record is only valid at ---
    /// The camera's `MaxADU` in the record's readout mode.
    pub max_adu: u32,
    pub camera_id: String,
    /// RFC 3339, UTC.
    pub trained_at: String,
}

/// What `rp` reports for a train's camera right now.
///
/// The facts a record is judged against, `camera_id` and `max_adu`, and
/// the settings the camera is at, which tell whether its `max_adu` is
/// the one of a record's readout mode.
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

impl FlatRecord {
    /// The binning and settings the record was trained at.
    #[must_use]
    pub fn settings(&self) -> CaptureSettings {
        CaptureSettings {
            binning: Binning {
                x: self.bin_x,
                y: self.bin_y,
            },
            readout_mode: self.readout_mode.clone(),
            gain: self.gain,
            offset: self.offset,
        }
    }

    /// The store key for this record.
    ///
    /// # Errors
    ///
    /// [`StoreError::InvalidKey`] for a part the key cannot hold.
    pub fn key(&self) -> Result<String, StoreError> {
        record_key(&self.train_id, self.filter.as_deref(), &self.settings())
    }

    /// Every camera fact that differs between the record and `facts`, in
    /// a fixed order: the `camera_id`, and the `max_adu` while the camera
    /// is in the record's readout mode, since another mode can have
    /// another `MaxADU`. Empty means the record is current.
    #[must_use]
    pub fn stale_fields(&self, facts: &CameraFacts) -> Vec<StaleField> {
        let mut stale = Vec::new();
        if self.camera_id != facts.camera_id {
            stale.push(StaleField {
                field: "camera_id",
                recorded: self.camera_id.clone(),
                current: facts.camera_id.clone(),
            });
        }
        if self.readout_mode == facts.readout_mode {
            stale.extend(self.max_adu_change(facts.max_adu));
        }
        // A record that names no readout mode, for a camera that has
        // modes, is one no call reads: every call on such a camera names
        // a mode.
        if let (None, Some(current)) = (&self.readout_mode, &facts.readout_mode) {
            stale.push(StaleField {
                field: "readout_mode",
                recorded: "none".to_owned(),
                current: current.clone(),
            });
        }
        stale
    }

    /// The record's `max_adu` against `current`, the camera's in the
    /// record's readout mode: the change, or `None` when they match.
    #[must_use]
    pub fn max_adu_change(&self, current: u32) -> Option<StaleField> {
        (self.max_adu != current).then(|| StaleField {
            field: "max_adu",
            recorded: self.max_adu.to_string(),
            current: current.to_string(),
        })
    }
}

/// The store key for a train, filter, binning and settings: the six
/// parts joined by [`KEY_SEPARATOR`], a filterless train's filter part
/// and a `null` setting's part left empty.
///
/// # Errors
///
/// [`StoreError::InvalidKey`] for a train id, filter name or readout mode
/// carrying the separator, and for a filter name or readout mode `""`,
/// whose part would read as naming nothing.
pub fn record_key(
    train_id: &str,
    filter: Option<&str>,
    settings: &CaptureSettings,
) -> Result<String, StoreError> {
    check_key_part("train_id", train_id)?;
    if let Some(filter) = filter {
        check_named_part("filter", filter)?;
    }
    if let Some(mode) = &settings.readout_mode {
        check_named_part("readout_mode", mode)?;
    }
    let optional = |value: Option<i32>| value.map_or_else(String::new, |v| v.to_string());
    let parts = [
        train_id.to_owned(),
        filter.unwrap_or_default().to_owned(),
        settings.binning.to_string(),
        settings.readout_mode.clone().unwrap_or_default(),
        optional(settings.gain),
        optional(settings.offset),
    ];
    Ok(parts.join(&KEY_SEPARATOR.to_string()))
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
    /// A key part two records could share a key through: a train id,
    /// filter name or readout mode carrying the reserved key separator
    /// (U+001F), or a filter name or readout mode `""`.
    #[error("{field} {value:?} {reason}")]
    InvalidKey {
        field: &'static str,
        value: String,
        reason: &'static str,
    },
}

/// What [`FlatStore::delete`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Deletion {
    /// The records removed, in key order; empty when none matched.
    Deleted(Vec<FlatRecord>),
    /// The named filters with no record at the settings, in the order
    /// named, `None` for a filterless train's record; nothing was removed.
    Missing(Vec<Option<String>>),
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

    /// Write `record`, overwriting any record for the same train,
    /// filter, binning and settings.
    ///
    /// # Errors
    ///
    /// [`StoreError::InvalidKey`] for a record the key cannot hold, or the
    /// redb or encoding variant of [`StoreError`].
    pub async fn put(&self, record: FlatRecord) -> Result<(), StoreError> {
        let key = record.key()?;
        let db = Arc::clone(&self.db);
        tokio::task::spawn_blocking(move || put_sync(&db, &key, &record))
            .await
            .map_err(|e| StoreError::Join(e.to_string()))?
    }

    /// The record for `train_id` and `filter` at `settings`, if any.
    ///
    /// # Errors
    ///
    /// [`StoreError::InvalidKey`] for a part the key cannot hold, or the
    /// redb or decoding variant of [`StoreError`].
    pub async fn get(
        &self,
        train_id: &str,
        filter: Option<&str>,
        settings: &CaptureSettings,
    ) -> Result<Option<FlatRecord>, StoreError> {
        let key = record_key(train_id, filter, settings)?;
        let db = Arc::clone(&self.db);
        tokio::task::spawn_blocking(move || get_sync(&db, &key))
            .await
            .map_err(|e| StoreError::Join(e.to_string()))?
    }

    /// Every record for `train_id`, at every binning and set of settings,
    /// in key order (filterless first, then filters by name, each by its
    /// settings).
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

    /// Remove `train_id`'s records at `settings`, in one transaction: the
    /// records of `filters`, `None` naming a filterless train's record and
    /// a filter named twice counted once, or of every filter (a filterless
    /// train's included) when `filters` is `None`. A named filter with no
    /// record at `settings` removes nothing and is answered in
    /// [`Deletion::Missing`].
    ///
    /// # Errors
    ///
    /// [`StoreError::InvalidKey`] for a part the key cannot hold, or the
    /// redb or decoding variant of [`StoreError`].
    pub async fn delete(
        &self,
        train_id: &str,
        filters: Option<&[Option<String>]>,
        settings: &CaptureSettings,
    ) -> Result<Deletion, StoreError> {
        let db = Arc::clone(&self.db);
        if let Some(filters) = filters {
            let mut named: Vec<(Option<String>, String)> = Vec::new();
            for filter in filters {
                if named.iter().all(|(seen, _)| seen != filter) {
                    named.push((
                        filter.clone(),
                        record_key(train_id, filter.as_deref(), settings)?,
                    ));
                }
            }
            return tokio::task::spawn_blocking(move || delete_named_sync(&db, &named))
                .await
                .map_err(|e| StoreError::Join(e.to_string()))?;
        }
        check_key_part("train_id", train_id)?;
        let train_id = train_id.to_owned();
        let settings = settings.clone();
        tokio::task::spawn_blocking(move || delete_at_settings_sync(&db, &train_id, &settings))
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
/// version of one that has them and migrate an older one, in one
/// transaction.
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
            Some(found) if found > CURRENT_SCHEMA_VERSION => {
                return Err(StoreError::UnsupportedSchemaVersion {
                    found,
                    supported: CURRENT_SCHEMA_VERSION,
                });
            }
            Some(found) if found == CURRENT_SCHEMA_VERSION => {}
            found => {
                if found.is_some_and(|found| found < 2) {
                    rekey_by_settings(&write_txn)?;
                }
                meta.insert(
                    SCHEMA_VERSION_KEY,
                    CURRENT_SCHEMA_VERSION.to_le_bytes().as_slice(),
                )?;
            }
        }
    }
    write_txn.commit()?;
    Ok(db)
}

/// The version-1 to version-2 step: a version-1 key names the train and
/// the filter alone, so every record moves to the key its own binning and
/// settings make. The stored bytes move as they are.
fn rekey_by_settings(write_txn: &WriteTransaction) -> Result<(), StoreError> {
    let mut table = write_txn.open_table(RECORDS_TABLE)?;
    let mut moves = Vec::new();
    for entry in table.iter()? {
        let (key, value) = entry?;
        let record: FlatRecord = serde_json::from_slice(value.value())?;
        moves.push((
            key.value().to_owned(),
            record.key()?,
            value.value().to_vec(),
        ));
    }
    for (old, _, _) in &moves {
        table.remove(old.as_str())?;
    }
    for (_, new, bytes) in &moves {
        table.insert(new.as_str(), bytes.as_slice())?;
    }
    debug!(
        records = moves.len(),
        "re-keyed the store's records by their binning and settings"
    );
    Ok(())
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

fn put_sync(db: &Database, key: &str, record: &FlatRecord) -> Result<(), StoreError> {
    let write_txn = db.begin_write()?;
    {
        let mut table = write_txn.open_table(RECORDS_TABLE)?;
        let bytes = serde_json::to_vec(record)?;
        table.insert(key, bytes.as_slice())?;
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
    // Every key of this train starts `<id><separator>`; the separator
    // keeps out another train whose id merely starts with this one.
    let prefix = format!("{train_id}{KEY_SEPARATOR}");
    let mut out = Vec::new();
    for entry in table.range(prefix.as_str()..)? {
        let (key, value) = entry?;
        if !key.value().starts_with(&prefix) {
            break;
        }
        out.push(serde_json::from_slice(value.value())?);
    }
    Ok(out)
}

/// Remove the record under each `(filter, key)`, or none of them when a
/// key holds no record.
fn delete_named_sync(
    db: &Database,
    named: &[(Option<String>, String)],
) -> Result<Deletion, StoreError> {
    let write_txn = db.begin_write()?;
    let mut found = Vec::new();
    let mut missing = Vec::new();
    {
        let mut table = write_txn.open_table(RECORDS_TABLE)?;
        for (filter, key) in named {
            let removed = table.remove(key.as_str())?;
            match removed {
                Some(value) => {
                    let record: FlatRecord = serde_json::from_slice(value.value())?;
                    found.push((key.clone(), record));
                }
                None => missing.push(filter.clone()),
            }
        }
    }
    if !missing.is_empty() {
        write_txn.abort()?;
        return Ok(Deletion::Missing(missing));
    }
    write_txn.commit()?;
    found.sort_by(|(a, _), (b, _)| a.cmp(b));
    Ok(Deletion::Deleted(
        found.into_iter().map(|(_, record)| record).collect(),
    ))
}

/// Remove every record of `train_id` trained at `settings`.
fn delete_at_settings_sync(
    db: &Database,
    train_id: &str,
    settings: &CaptureSettings,
) -> Result<Deletion, StoreError> {
    let write_txn = db.begin_write()?;
    let mut deleted = Vec::new();
    {
        let mut table = write_txn.open_table(RECORDS_TABLE)?;
        let prefix = format!("{train_id}{KEY_SEPARATOR}");
        let mut keys = Vec::new();
        for entry in table.range(prefix.as_str()..)? {
            let (key, value) = entry?;
            if !key.value().starts_with(&prefix) {
                break;
            }
            let record: FlatRecord = serde_json::from_slice(value.value())?;
            if record.settings() == *settings {
                keys.push(key.value().to_owned());
                deleted.push(record);
            }
        }
        for key in &keys {
            table.remove(key.as_str())?;
        }
    }
    write_txn.commit()?;
    Ok(Deletion::Deleted(deleted))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    const MODE: &str = "PhotoGraphic DSO 16BIT";
    const HIGH_GAIN: &str = "High Gain Mode 16BIT";
    const ONE_BY_ONE: Binning = Binning { x: 1, y: 1 };
    const TWO_BY_TWO: Binning = Binning { x: 2, y: 2 };

    fn facts() -> CameraFacts {
        CameraFacts {
            camera_id: "main-cam".into(),
            max_adu: 65_535,
            gain: Some(100),
            offset: Some(10),
            readout_mode: Some(MODE.into()),
        }
    }

    /// The settings [`record`] is trained at.
    fn settings() -> CaptureSettings {
        CaptureSettings {
            binning: ONE_BY_ONE,
            readout_mode: Some(MODE.into()),
            gain: Some(100),
            offset: Some(10),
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

    /// [`record`] at 2x2 in the high-gain mode, gain 30.
    fn high_gain_record(train: &str, filter: Option<&str>) -> FlatRecord {
        let mut record = record(train, filter);
        record.bin_x = 2;
        record.bin_y = 2;
        record.readout_mode = Some(HIGH_GAIN.into());
        record.gain = Some(30);
        record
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
        assert_eq!(
            store
                .get("main", Some("Luminance"), &settings())
                .await
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn put_then_get_round_trips() {
        let (store, _dir) = open_temp().await;
        let record = record("main", Some("Luminance"));
        store.put(record.clone()).await.unwrap();
        assert_eq!(
            store
                .get("main", Some("Luminance"), &settings())
                .await
                .unwrap(),
            Some(record)
        );
    }

    #[tokio::test]
    async fn a_put_for_the_same_train_filter_and_settings_overwrites() {
        let (store, _dir) = open_temp().await;
        store.put(record("main", Some("Luminance"))).await.unwrap();
        let mut newer = record("main", Some("Luminance"));
        newer.duration = Duration::from_secs(3);
        newer.brightness = 63;
        store.put(newer.clone()).await.unwrap();

        assert_eq!(
            store
                .get("main", Some("Luminance"), &settings())
                .await
                .unwrap(),
            Some(newer)
        );
        assert_eq!(store.list("main").await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn records_of_one_filter_at_two_settings_are_kept_apart() {
        let (store, _dir) = open_temp().await;
        let photographic = record("main", Some("Ha"));
        let high_gain = high_gain_record("main", Some("Ha"));
        store.put(photographic.clone()).await.unwrap();
        store.put(high_gain.clone()).await.unwrap();

        assert_eq!(
            store.get("main", Some("Ha"), &settings()).await.unwrap(),
            Some(photographic)
        );
        assert_eq!(
            store
                .get("main", Some("Ha"), &high_gain.settings())
                .await
                .unwrap(),
            Some(high_gain)
        );
        assert_eq!(store.list("main").await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn each_setting_is_part_of_the_key() {
        let (store, _dir) = open_temp().await;
        store.put(record("main", Some("Ha"))).await.unwrap();

        let mut binned = settings();
        binned.binning = TWO_BY_TWO;
        let mut other_mode = settings();
        other_mode.readout_mode = Some(HIGH_GAIN.into());
        let mut other_gain = settings();
        other_gain.gain = Some(30);
        let mut other_offset = settings();
        other_offset.offset = Some(20);
        for other in [binned, other_mode, other_gain, other_offset] {
            assert_eq!(
                store.get("main", Some("Ha"), &other).await.unwrap(),
                None,
                "{other}"
            );
        }
    }

    #[test]
    fn a_key_joins_its_six_parts_leaving_the_parts_that_name_nothing_empty() {
        assert_eq!(
            record_key("main", Some("L"), &settings()).unwrap(),
            "main\u{1f}L\u{1f}1x1\u{1f}PhotoGraphic DSO 16BIT\u{1f}100\u{1f}10"
        );
        let unset = CaptureSettings {
            binning: TWO_BY_TWO,
            readout_mode: None,
            gain: None,
            offset: None,
        };
        assert_eq!(
            record_key("osc", None, &unset).unwrap(),
            "osc\u{1f}\u{1f}2x2\u{1f}\u{1f}\u{1f}"
        );
    }

    #[tokio::test]
    async fn a_filterless_train_with_null_settings_round_trips() {
        let (store, _dir) = open_temp().await;
        let mut osc = record("osc", None);
        osc.readout_mode = None;
        osc.gain = None;
        osc.offset = None;
        store.put(osc.clone()).await.unwrap();
        assert_eq!(
            store.get("osc", None, &osc.settings()).await.unwrap(),
            Some(osc)
        );
    }

    #[tokio::test]
    async fn list_returns_only_the_trains_records_in_key_order() {
        let (store, _dir) = open_temp().await;
        store.put(record("main", Some("Red"))).await.unwrap();
        store.put(record("main", Some("Blue"))).await.unwrap();
        store
            .put(high_gain_record("main", Some("Blue")))
            .await
            .unwrap();
        store.put(record("main", None)).await.unwrap();
        store.put(record("guide", Some("Red"))).await.unwrap();
        // "main-2" shares a prefix with "main" but is a different train,
        // filtered or not.
        store.put(record("main-2", Some("Red"))).await.unwrap();
        store.put(record("main-2", None)).await.unwrap();

        let listed: Vec<(Option<String>, Binning)> = store
            .list("main")
            .await
            .unwrap()
            .into_iter()
            .map(|r| (r.filter.clone(), r.settings().binning))
            .collect();
        assert_eq!(
            listed,
            vec![
                (None, ONE_BY_ONE),
                (Some("Blue".into()), ONE_BY_ONE),
                (Some("Blue".into()), TWO_BY_TWO),
                (Some("Red".into()), ONE_BY_ONE),
            ]
        );
    }

    /// The filters of the records [`FlatStore::list`] holds for `train`, each
    /// with its binning.
    async fn listed(store: &FlatStore, train: &str) -> Vec<(Option<String>, Binning)> {
        store
            .list(train)
            .await
            .unwrap()
            .into_iter()
            .map(|r| (r.filter.clone(), r.settings().binning))
            .collect()
    }

    fn deleted_filters(deletion: Deletion) -> Vec<Option<String>> {
        match deletion {
            Deletion::Deleted(records) => records.into_iter().map(|r| r.filter).collect(),
            Deletion::Missing(missing) => panic!("expected a deletion, missing {missing:?}"),
        }
    }

    #[tokio::test]
    async fn a_delete_of_named_filters_removes_their_records_at_the_settings_alone() {
        let (store, _dir) = open_temp().await;
        store.put(record("main", Some("Red"))).await.unwrap();
        store.put(record("main", Some("Blue"))).await.unwrap();
        store.put(record("main", Some("Green"))).await.unwrap();
        store
            .put(high_gain_record("main", Some("Red")))
            .await
            .unwrap();

        let filters = [Some("Red".to_string()), Some("Blue".to_string())];
        let deletion = store
            .delete("main", Some(&filters), &settings())
            .await
            .unwrap();

        assert_eq!(
            deleted_filters(deletion),
            [Some("Blue".to_string()), Some("Red".to_string())],
            "in key order"
        );
        assert_eq!(
            listed(&store, "main").await,
            [
                (Some("Green".into()), ONE_BY_ONE),
                (Some("Red".into()), TWO_BY_TWO)
            ]
        );
    }

    #[tokio::test]
    async fn a_named_filter_without_a_record_at_the_settings_removes_nothing() {
        let (store, _dir) = open_temp().await;
        store.put(record("main", Some("Red"))).await.unwrap();
        store
            .put(high_gain_record("main", Some("Blue")))
            .await
            .unwrap();

        let filters = [Some("Red".to_string()), Some("Blue".to_string())];
        let deletion = store
            .delete("main", Some(&filters), &settings())
            .await
            .unwrap();

        assert_eq!(deletion, Deletion::Missing(vec![Some("Blue".to_string())]));
        assert_eq!(
            listed(&store, "main").await,
            [
                (Some("Blue".into()), TWO_BY_TWO),
                (Some("Red".into()), ONE_BY_ONE)
            ]
        );
    }

    #[tokio::test]
    async fn a_filter_named_twice_is_removed_once() {
        let (store, _dir) = open_temp().await;
        store.put(record("main", Some("Red"))).await.unwrap();

        let filters = [Some("Red".to_string()), Some("Red".to_string())];
        let deletion = store
            .delete("main", Some(&filters), &settings())
            .await
            .unwrap();

        assert_eq!(deleted_filters(deletion), [Some("Red".to_string())]);
        assert_eq!(store.list("main").await.unwrap(), Vec::<FlatRecord>::new());
    }

    /// A train that took records filterless and through a wheel holds
    /// both at the same settings; `None` names the filterless one alone.
    #[tokio::test]
    async fn a_none_filter_names_the_filterless_record_alone() {
        let (store, _dir) = open_temp().await;
        store.put(record("main", None)).await.unwrap();
        store.put(record("main", Some("Red"))).await.unwrap();

        let deletion = store
            .delete("main", Some(&[None]), &settings())
            .await
            .unwrap();

        assert_eq!(deleted_filters(deletion), [None]);
        assert_eq!(
            listed(&store, "main").await,
            [(Some("Red".into()), ONE_BY_ONE)]
        );
    }

    #[tokio::test]
    async fn a_delete_of_no_filter_removes_every_record_at_the_settings() {
        let (store, _dir) = open_temp().await;
        store.put(record("main", None)).await.unwrap();
        store.put(record("main", Some("Red"))).await.unwrap();
        store
            .put(high_gain_record("main", Some("Red")))
            .await
            .unwrap();
        // "main-2" shares a prefix with "main" but is a different train.
        store.put(record("main-2", Some("Red"))).await.unwrap();

        let deletion = store.delete("main", None, &settings()).await.unwrap();

        assert_eq!(deleted_filters(deletion), [None, Some("Red".to_string())]);
        assert_eq!(
            listed(&store, "main").await,
            [(Some("Red".into()), TWO_BY_TWO)]
        );
        assert_eq!(listed(&store, "main-2").await.len(), 1);
    }

    #[tokio::test]
    async fn null_settings_match_a_record_that_names_none() {
        let (store, _dir) = open_temp().await;
        let mut no_mode = record("main", Some("Red"));
        no_mode.readout_mode = None;
        store.put(no_mode).await.unwrap();
        store.put(record("main", Some("Red"))).await.unwrap();

        let deletion = store
            .delete(
                "main",
                None,
                &CaptureSettings {
                    readout_mode: None,
                    ..settings()
                },
            )
            .await
            .unwrap();

        assert_eq!(deleted_filters(deletion), [Some("Red".to_string())]);
        let left = store.list("main").await.unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].readout_mode.as_deref(), Some(MODE));
    }

    #[tokio::test]
    async fn a_delete_matching_no_record_removes_nothing() {
        let (store, _dir) = open_temp().await;
        store.put(record("main", Some("Red"))).await.unwrap();

        let deletion = store
            .delete(
                "main",
                None,
                &CaptureSettings {
                    gain: Some(0),
                    ..settings()
                },
            )
            .await
            .unwrap();

        assert_eq!(deletion, Deletion::Deleted(Vec::new()));
        assert_eq!(store.list("main").await.unwrap().len(), 1);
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

        let mut mode = record("main", Some("L"));
        mode.readout_mode = Some("High\u{1f}Gain".into());
        let err = store.put(mode).await.unwrap_err();
        assert!(
            matches!(
                err,
                StoreError::InvalidKey {
                    field: "readout_mode",
                    ..
                }
            ),
            "{err:?}"
        );

        let err = store
            .get("ma\u{1f}in", None, &settings())
            .await
            .unwrap_err();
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
    async fn a_readout_mode_or_a_filter_named_empty_is_refused() {
        let (store, _dir) = open_temp().await;
        let mut mode = record("main", Some("L"));
        mode.readout_mode = Some(String::new());
        let err = store.put(mode).await.unwrap_err();
        assert!(
            matches!(
                &err,
                StoreError::InvalidKey {
                    field: "readout_mode",
                    ..
                }
            ),
            "{err:?}"
        );
        assert!(err.to_string().contains("is empty"), "{err}");

        let err = store.put(record("main", Some(""))).await.unwrap_err();
        assert!(
            matches!(
                err,
                StoreError::InvalidKey {
                    field: "filter",
                    ..
                }
            ),
            "{err:?}"
        );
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
        assert!(store
            .get("main", Some("Red"), &settings())
            .await
            .unwrap()
            .is_some());
    }

    /// Write a raw `meta` schema version and raw records, as a build of
    /// that version left them.
    fn write_raw(path: &Path, version: u32, records: &[(&str, serde_json::Value)]) {
        let db = Database::create(path).unwrap();
        let write_txn = db.begin_write().unwrap();
        {
            let mut meta = write_txn.open_table(META_TABLE).unwrap();
            meta.insert(SCHEMA_VERSION_KEY, version.to_le_bytes().as_slice())
                .unwrap();
            let mut table = write_txn.open_table(RECORDS_TABLE).unwrap();
            for (key, value) in records {
                table
                    .insert(*key, serde_json::to_vec(value).unwrap().as_slice())
                    .unwrap();
            }
        }
        write_txn.commit().unwrap();
    }

    /// The schema version and the keys of the file at `path`.
    fn read_raw(path: &Path) -> (u32, Vec<String>) {
        let db = Database::create(path).unwrap();
        let read_txn = db.begin_read().unwrap();
        let meta = read_txn.open_table(META_TABLE).unwrap();
        let version =
            decode_schema_version(meta.get(SCHEMA_VERSION_KEY).unwrap().unwrap().value()).unwrap();
        let table = read_txn.open_table(RECORDS_TABLE).unwrap();
        let keys = table
            .iter()
            .unwrap()
            .map(|entry| entry.unwrap().0.value().to_owned())
            .collect();
        (version, keys)
    }

    #[tokio::test]
    async fn open_rejects_a_newer_schema_version() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("flats.redb");
        write_raw(&path, CURRENT_SCHEMA_VERSION + 1, &[]);

        let err = FlatStore::open(&path).await.unwrap_err();
        assert!(
            matches!(err, StoreError::UnsupportedSchemaVersion { found, .. } if found == CURRENT_SCHEMA_VERSION + 1),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn a_fresh_store_is_written_at_version_2() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("flats.redb");
        drop(FlatStore::open(&path).await.unwrap());
        assert_eq!(read_raw(&path), (2, Vec::new()));
    }

    #[tokio::test]
    async fn a_version_1_store_is_re_keyed_by_each_records_binning_and_settings_at_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("flats.redb");
        // Version 1 keyed a record `<train>\u{1f}<filter>`, or `<train>`
        // alone for a filterless train.
        write_raw(
            &path,
            1,
            &[
                (
                    "main\u{1f}Ha",
                    serde_json::to_value(high_gain_record("main", Some("Ha"))).unwrap(),
                ),
                (
                    "osc",
                    serde_json::json!({
                        "train_id": "osc", "duration": "1s", "brightness": 255,
                        "median_adu": 30000, "max_adu": 65535, "bin_x": 1, "bin_y": 1,
                        "camera_id": "osc-cam", "trained_at": "2026-01-01T00:00:00Z"
                    }),
                ),
            ],
        );

        let store = FlatStore::open(&path).await.unwrap();
        let ha = store
            .get(
                "main",
                Some("Ha"),
                &CaptureSettings {
                    binning: TWO_BY_TWO,
                    readout_mode: Some(HIGH_GAIN.into()),
                    gain: Some(30),
                    offset: Some(10),
                },
            )
            .await
            .unwrap();
        assert_eq!(ha, Some(high_gain_record("main", Some("Ha"))));
        // A record that stamped no readout mode is keyed with none.
        let osc = store
            .get(
                "osc",
                None,
                &CaptureSettings {
                    binning: ONE_BY_ONE,
                    readout_mode: None,
                    gain: None,
                    offset: None,
                },
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(osc.camera_id, "osc-cam");
        drop(store);

        assert_eq!(
            read_raw(&path),
            (
                2,
                vec![
                    "main\u{1f}Ha\u{1f}2x2\u{1f}High Gain Mode 16BIT\u{1f}30\u{1f}10".to_owned(),
                    "osc\u{1f}\u{1f}1x1\u{1f}\u{1f}\u{1f}".to_owned(),
                ]
            ),
            "every version-1 key is gone and the version is recorded"
        );
    }

    #[tokio::test]
    async fn a_record_written_by_an_older_shape_still_reads() {
        // Serde tolerance: a stored value without the optional fields
        // deserializes with them defaulted.
        let (store, _dir) = open_temp().await;
        let unset = CaptureSettings {
            binning: ONE_BY_ONE,
            readout_mode: None,
            gain: None,
            offset: None,
        };
        let key = record_key("main", None, &unset).unwrap();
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
                        key.as_str(),
                        serde_json::to_vec(&legacy).unwrap().as_slice(),
                    )
                    .unwrap();
            }
            write_txn.commit().unwrap();
        })
        .await
        .unwrap();

        let stored = store.get("main", None, &unset).await.unwrap().unwrap();
        assert_eq!(stored.filter, None);
        assert_eq!(stored.gain, None);
        assert_eq!(stored.offset, None);
        assert_eq!(stored.readout_mode, None);
    }

    #[test]
    fn settings_read_as_the_settings_they_name() {
        assert_eq!(
            settings().to_string(),
            "1x1, readout mode PhotoGraphic DSO 16BIT, gain 100, offset 10"
        );
        let unset = CaptureSettings {
            binning: TWO_BY_TWO,
            readout_mode: None,
            gain: None,
            offset: None,
        };
        assert_eq!(unset.to_string(), "2x2");
    }

    #[test]
    fn a_matching_record_has_no_stale_fields() {
        let stale = record("main", Some("L")).stale_fields(&facts());
        assert!(stale.is_empty(), "{stale:?}");
    }

    #[test]
    fn a_record_from_another_camera_is_stale() {
        let mut changed = facts();
        changed.camera_id = "new-cam".into();
        let stale = record("main", Some("L")).stale_fields(&changed);
        assert_eq!(stale.len(), 1);
        assert_eq!(
            stale[0].to_string(),
            "camera_id changed from main-cam to new-cam"
        );
    }

    #[test]
    fn a_max_adu_that_changed_in_the_records_readout_mode_is_stale() {
        let mut changed = facts();
        changed.max_adu = 4095;
        let stale = record("main", Some("L")).stale_fields(&changed);
        assert_eq!(stale.len(), 1);
        assert_eq!(stale[0].to_string(), "max_adu changed from 65535 to 4095");
    }

    #[test]
    fn a_camera_in_another_readout_mode_does_not_judge_the_max_adu() {
        let mut other_mode = facts();
        other_mode.readout_mode = Some(HIGH_GAIN.into());
        other_mode.max_adu = 255;
        let stale = record("main", Some("L")).stale_fields(&other_mode);
        assert!(stale.is_empty(), "{stale:?}");
    }

    #[test]
    fn a_camera_without_readout_modes_judges_the_max_adu_of_a_record_without_one() {
        let mut record = record("main", Some("L"));
        record.readout_mode = None;
        let mut facts = facts();
        facts.readout_mode = None;
        facts.max_adu = 4095;
        assert_eq!(
            record.stale_fields(&facts)[0].to_string(),
            "max_adu changed from 65535 to 4095"
        );
    }

    #[test]
    fn a_record_naming_no_readout_mode_is_stale_on_a_camera_that_has_modes() {
        let mut record = record("main", Some("L"));
        record.readout_mode = None;
        let stale: Vec<String> = record
            .stale_fields(&facts())
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            stale,
            [format!(
                "readout_mode changed from none to {}",
                facts().readout_mode.unwrap()
            )]
        );
    }

    #[test]
    fn the_camera_settings_are_not_judged() {
        let mut facts = facts();
        facts.gain = Some(120);
        facts.offset = None;
        let stale = high_gain_record("main", Some("L")).stale_fields(&facts);
        assert!(stale.is_empty(), "{stale:?}");
    }

    #[test]
    fn the_max_adu_change_names_both_values_or_none() {
        let record = record("main", Some("L"));
        assert_eq!(record.max_adu_change(65_535), None);
        assert_eq!(
            record.max_adu_change(255).unwrap().to_string(),
            "max_adu changed from 65535 to 255"
        );
    }
}
