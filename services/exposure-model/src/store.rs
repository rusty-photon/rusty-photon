//! The store (docs/services/exposure-model.md § Store).
//!
//! One redb file with the `rp-targets` conventions: a `meta` table
//! carrying `schema_version`, serde-tolerant JSON values, and a refusal to
//! open a file written by a newer build. Records are keyed by what they
//! are about; the `camera_modes` table holds a [`CameraModeRecord`] per
//! camera, readout mode, gain, offset, binning and time measured. Every
//! measurement is kept, and the newest at its settings is current. A sky
//! fit is a [`SkyFitRecord`] in the `sky_fits` table, per camera and time
//! fitted, and what it found of each target in `target_dark_levels`, keyed
//! by the target too. Every fit is kept, and a camera's newest is current.
//! A [`HighlightRecord`] in the `highlights` table is how bright a target
//! is in a filter and mode, measured or estimated, and what says so. The
//! `recommendations` table keeps what was recommended, and `frame_scores`
//! and `first_frames` how the predictions did: a score made again
//! replaces the one before it.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};
use rp_exposure_model::{Adu, CameraMode, Electrons, ElectronsPerAdu, ExposureModel, ModeKey};
use rp_vocabulary::Binning;
use serde::{Deserialize, Serialize};

use crate::highlights::{Evidence, HighlightRecord};
use crate::record::{FirstFrames, FrameScore, RecommendationRecord};
use crate::sky::{SkyFitRecord, TargetFit};

/// The schema version this build writes for a fresh store.
///
/// Additive changes need no bump: a new field is `#[serde(default)]`, and
/// a new table is created at open.
pub const CURRENT_SCHEMA_VERSION: u32 = 1;

const CAMERA_MODES_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("camera_modes");
const SKY_FITS_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("sky_fits");
const TARGET_DARK_LEVELS_TABLE: TableDefinition<&str, &[u8]> =
    TableDefinition::new("target_dark_levels");
const HIGHLIGHTS_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("highlights");
const RECOMMENDATIONS_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("recommendations");
const FRAME_SCORES_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("frame_scores");
const FIRST_FRAMES_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("first_frames");
const META_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("meta");
const SCHEMA_VERSION_KEY: &str = "schema_version";

/// Separates the parts of a record key: the ASCII unit separator.
const KEY_SEPARATOR: char = '\u{1f}';

/// One flat level of a measurement.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LevelRecord {
    #[serde(with = "humantime_serde")]
    pub exposure: Duration,
    /// The mean of the level's two flats, less the bias.
    pub signal_adu: f64,
    /// Half the variance of the difference of the two flats.
    pub variance_adu2: f64,
    /// The level's distance from the response line, as a fraction of it.
    pub departure: f64,
    /// Whether the level lies on the line's own part of the response.
    pub in_line: bool,
}

/// One measurement of a camera at one readout mode, gain, offset and
/// binning. Every figure is per output pixel at the binning.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CameraModeRecord {
    /// The camera's id in `rp`'s configuration when it was measured.
    pub camera_id: String,
    /// The camera's ASCOM `UniqueID`.
    pub unique_id: String,
    /// The driver's ASCOM `DriverVersion`.
    pub driver_version: String,
    /// The readout mode's name; `None` for a camera without them.
    #[serde(default)]
    pub readout_mode: Option<String>,
    #[serde(default)]
    pub gain: Option<i32>,
    #[serde(default)]
    pub offset: Option<i32>,
    pub binning: Binning,
    pub bias_adu: Adu,
    pub conversion_gain_e_per_adu: ElectronsPerAdu,
    /// The noise of one bias frame, its fixed pattern included.
    pub read_noise_e: Electrons,
    /// The noise from one bias frame to the next alone.
    pub temporal_noise_e: Electrons,
    pub usable_well_e: Electrons,
    /// The level where the response leaves its line, bias included.
    pub saturation_adu: Adu,
    /// The camera's `MaxADU` in the mode.
    pub max_adu: u32,
    /// The panel level the flats were taken at.
    pub brightness: u32,
    pub levels: Vec<LevelRecord>,
    pub measured_at: Timestamp,
}

/// What the newest of several measurements is the newest of.
type SettingsKey<'a> = (&'a str, Option<&'a str>, Option<i32>, Option<i32>, (u8, u8));

impl CameraModeRecord {
    /// The camera and the settings the record is of.
    fn settings(&self) -> SettingsKey<'_> {
        (
            &self.unique_id,
            self.readout_mode.as_deref(),
            self.gain,
            self.offset,
            (self.binning.x, self.binning.y),
        )
    }

    /// The store key: the parts joined by [`KEY_SEPARATOR`], one the
    /// camera does not have left empty.
    fn key(&self) -> Result<String, StoreError> {
        check_key_part("unique_id", &self.unique_id)?;
        if let Some(mode) = &self.readout_mode {
            check_key_part("readout_mode", mode)?;
        }
        let [readout_mode, gain, offset, binning] = mode_parts(&self.mode_key());
        Ok(joined(&[
            self.unique_id.clone(),
            readout_mode,
            gain,
            offset,
            binning,
            self.measured_at.to_string(),
        ]))
    }

    /// The settings the record is of.
    #[must_use]
    pub fn mode_key(&self) -> ModeKey {
        ModeKey {
            readout_mode: self.readout_mode.clone(),
            gain: self.gain,
            offset: self.offset,
            binning: self.binning,
        }
    }

    /// The entry `rp` is sent of the record.
    #[must_use]
    pub fn published(&self) -> CameraMode {
        CameraMode {
            unique_id: self.unique_id.clone(),
            driver_version: self.driver_version.clone(),
            readout_mode: self.readout_mode.clone(),
            gain: self.gain,
            offset: self.offset,
            binning: self.binning,
            bias_adu: self.bias_adu,
            conversion_gain_e_per_adu: self.conversion_gain_e_per_adu,
            read_noise_e: self.read_noise_e,
            usable_well_e: self.usable_well_e,
            measured_at: self.measured_at,
        }
    }
}

/// The key parts of a camera's settings, one it does not have empty.
fn mode_parts(mode: &ModeKey) -> [String; 4] {
    let optional = |value: Option<i32>| value.map_or_else(String::new, |v| v.to_string());
    [
        mode.readout_mode.clone().unwrap_or_default(),
        optional(mode.gain),
        optional(mode.offset),
        mode.binning.to_string(),
    ]
}

fn joined(parts: &[String]) -> String {
    parts.join(&KEY_SEPARATOR.to_string())
}

/// What a sky fit found of one target, as its table holds it: with the fit
/// it is of.
#[derive(Debug, Serialize, Deserialize)]
struct TargetDarkLevelRecord {
    unique_id: String,
    fitted_at: Timestamp,
    #[serde(flatten)]
    level: TargetFit,
}

impl TargetDarkLevelRecord {
    fn key(&self) -> Result<String, StoreError> {
        check_key_part("target", &self.level.target)?;
        if let Some(filter) = &self.level.filter {
            check_key_part("filter", filter)?;
        }
        if let Some(mode) = &self.level.mode.readout_mode {
            check_key_part("readout_mode", mode)?;
        }
        let [readout_mode, gain, offset, binning] = mode_parts(&self.level.mode);
        Ok(joined(&[
            self.unique_id.clone(),
            self.level.target.clone(),
            self.level.filter.clone().unwrap_or_default(),
            readout_mode,
            gain,
            offset,
            binning,
            self.fitted_at.to_string(),
        ]))
    }
}

/// The key of what was found of `target` in a filter and mode at `made_at`.
fn made_key(
    unique_id: &str,
    target: &str,
    filter: Option<&str>,
    mode: &ModeKey,
    made_at: Timestamp,
) -> Result<String, StoreError> {
    check_key_part("unique_id", unique_id)?;
    check_key_part("target", target)?;
    if let Some(filter) = filter {
        check_key_part("filter", filter)?;
    }
    if let Some(mode) = &mode.readout_mode {
        check_key_part("readout_mode", mode)?;
    }
    let [readout_mode, gain, offset, binning] = mode_parts(mode);
    Ok(joined(&[
        unique_id.to_owned(),
        target.to_owned(),
        filter.unwrap_or_default().to_owned(),
        readout_mode,
        gain,
        offset,
        binning,
        made_at.to_string(),
    ]))
}

impl HighlightRecord {
    fn key(&self) -> Result<String, StoreError> {
        made_key(
            &self.unique_id,
            &self.target,
            self.filter.as_deref(),
            &self.mode,
            self.made_at,
        )
    }
}

impl RecommendationRecord {
    fn key(&self) -> Result<String, StoreError> {
        made_key(
            &self.unique_id,
            &self.target,
            self.filter.as_deref(),
            &self.mode,
            self.made_at,
        )
    }
}

impl FrameScore {
    /// The key: the frame's, whatever its scores.
    pub(crate) fn key(&self) -> Result<String, StoreError> {
        check_key_part("unique_id", &self.unique_id)?;
        check_key_part("document_id", &self.document_id)?;
        Ok(joined(&[
            self.unique_id.clone(),
            self.exposure_started_at.to_string(),
            self.document_id.clone(),
        ]))
    }
}

impl FirstFrames {
    fn key(&self) -> Result<String, StoreError> {
        check_key_part("unique_id", &self.unique_id)?;
        check_key_part("target", &self.target)?;
        if let Some(filter) = &self.filter {
            check_key_part("filter", filter)?;
        }
        Ok(joined(&[
            self.unique_id.clone(),
            self.target.clone(),
            self.filter.clone().unwrap_or_default(),
            self.binning.to_string(),
        ]))
    }
}

/// The current ones of `newest_first`: of each target, filter and mode the
/// newest measured, or the newest estimate while none is measured.
///
/// A highlight is one figure for every mode of a binning, kept under those
/// it was measured in or asked for. So what an older one says is not
/// current in any mode once a newer one of its kind says something else.
fn current_highlights(newest_first: &[HighlightRecord]) -> Vec<HighlightRecord> {
    let is_measured =
        |record: &&HighlightRecord| matches!(record.evidence, Evidence::Measured { .. });
    let mut current: Vec<HighlightRecord> = Vec::new();
    for measured in [true, false] {
        let of_a_kind = || newest_first.iter().filter(|r| is_measured(r) == measured);
        for record in of_a_kind() {
            let newest = of_a_kind().find(|newer| newer.shares_a_figure_with(record));
            if newest.is_some_and(|newest| newest.says_the_same(record))
                && !current.iter().any(|kept| kept.is_of_same(record))
            {
                current.push(record.clone());
            }
        }
    }
    current.sort_by_cached_key(|record| {
        (
            record.unique_id.clone(),
            record.filter.clone(),
            record.mode.to_string(),
            record.target.clone(),
        )
    });
    current
}

/// A sky fit as its tables take it: its own record without the targets,
/// and each target's, all under their keys.
struct SkyFitRows {
    fit: (String, SkyFitRecord),
    levels: Vec<(String, TargetDarkLevelRecord)>,
}

impl SkyFitRows {
    fn of(mut fit: SkyFitRecord) -> Result<Self, StoreError> {
        check_key_part("unique_id", &fit.unique_id)?;
        let key = joined(&[fit.unique_id.clone(), fit.fitted_at.to_string()]);
        let levels = std::mem::take(&mut fit.target_dark_levels)
            .into_iter()
            .map(|level| {
                let record = TargetDarkLevelRecord {
                    unique_id: fit.unique_id.clone(),
                    fitted_at: fit.fitted_at,
                    level,
                };
                Ok((record.key()?, record))
            })
            .collect::<Result<_, StoreError>>()?;
        Ok(Self {
            fit: (key, fit),
            levels,
        })
    }
}

/// Refuse a named key part that is empty, which the key keeps for a part
/// that names nothing, or that carries [`KEY_SEPARATOR`]: either could
/// make two records' keys one.
fn check_key_part(field: &'static str, value: &str) -> Result<(), StoreError> {
    let reason = if value.is_empty() {
        "is empty, which the key keeps for a part that names nothing"
    } else if value.contains(KEY_SEPARATOR) {
        "contains the reserved key separator U+001F"
    } else {
        return Ok(());
    };
    Err(StoreError::InvalidKey {
        field,
        value: value.to_owned(),
        reason,
    })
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
    #[error("failed to open the exposure-model store: {0}")]
    Open(redb::DatabaseError),
    #[error("failed to begin transaction: {0}")]
    Txn(#[from] redb::TransactionError),
    #[error("failed to open table: {0}")]
    Table(#[from] redb::TableError),
    #[error("storage error: {0}")]
    Storage(#[from] redb::StorageError),
    #[error("failed to commit transaction: {0}")]
    Commit(#[from] redb::CommitError),
    #[error("failed to encode/decode a store record: {0}")]
    Encode(#[from] serde_json::Error),
    /// The redb file-format generation on disk is older than this
    /// build's redb understands; run the documented one-time
    /// `redb::Database::upgrade()`.
    #[error(
        "the exposure-model store's file format requires a one-time redb upgrade (see docs/crates/rp-targets.md)"
    )]
    RedbUpgradeRequired,
    /// The on-disk `schema_version` is newer than this build supports.
    #[error("on-disk schema version {found} is newer than this build supports (max {supported})")]
    UnsupportedSchemaVersion { found: u32, supported: u32 },
    /// The blocking task running a redb operation panicked or was
    /// cancelled.
    #[error("exposure-model store blocking task join error: {0}")]
    Join(String),
    /// A `meta` value was not shaped as this module writes it.
    #[error("the exposure-model store's meta table is corrupt: {0}")]
    Corrupt(String),
    /// A key part two records could share a key through: a name carrying
    /// the reserved key separator (U+001F), or an empty one.
    #[error("{field} {value:?} {reason}")]
    InvalidKey {
        field: &'static str,
        value: String,
        reason: &'static str,
    },
}

/// The store: one redb file, opened once at startup and shared behind an
/// `Arc`. Every operation runs its transaction on the Tokio blocking
/// pool.
#[derive(Debug, Clone)]
pub struct ExposureModelStore {
    db: Arc<Database>,
}

impl ExposureModelStore {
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

    /// Add `record` to the measurements kept.
    ///
    /// # Errors
    ///
    /// [`StoreError::InvalidKey`] for a record the key cannot hold, or the
    /// redb or encoding variant of [`StoreError`].
    pub async fn put(&self, record: CameraModeRecord) -> Result<(), StoreError> {
        let key = record.key()?;
        let db = Arc::clone(&self.db);
        tokio::task::spawn_blocking(move || put_sync(&db, &key, &record))
            .await
            .map_err(|e| StoreError::Join(e.to_string()))?
    }

    /// Add `fit` to the sky fits kept.
    ///
    /// # Errors
    ///
    /// [`StoreError::InvalidKey`] for a name the key cannot hold, or the
    /// redb or encoding variant of [`StoreError`].
    pub async fn put_sky_fit(&self, fit: SkyFitRecord) -> Result<(), StoreError> {
        let rows = SkyFitRows::of(fit)?;
        let db = Arc::clone(&self.db);
        tokio::task::spawn_blocking(move || put_sky_fit_sync(&db, &rows))
            .await
            .map_err(|e| StoreError::Join(e.to_string()))?
    }

    /// Every sky fit kept, the newest first.
    ///
    /// # Errors
    ///
    /// The redb or decoding variant of [`StoreError`].
    pub async fn sky_fits(&self) -> Result<Vec<SkyFitRecord>, StoreError> {
        let db = Arc::clone(&self.db);
        let mut fits = tokio::task::spawn_blocking(move || list_sky_fits_sync(&db))
            .await
            .map_err(|e| StoreError::Join(e.to_string()))??;
        fits.sort_by_key(|fit| std::cmp::Reverse(fit.fitted_at));
        Ok(fits)
    }

    /// The newest sky fit of each camera, the newest first.
    ///
    /// # Errors
    ///
    /// The redb or decoding variant of [`StoreError`].
    pub async fn current_sky_fits(&self) -> Result<Vec<SkyFitRecord>, StoreError> {
        let mut fits = self.sky_fits().await?;
        let mut seen = HashSet::new();
        fits.retain(|fit| seen.insert(fit.unique_id.clone()));
        Ok(fits)
    }

    /// Add the highlights that say something new to those kept: one that
    /// repeats the current one of its target, filter and mode is not.
    ///
    /// # Errors
    ///
    /// [`StoreError::InvalidKey`] for a name the key cannot hold, or the
    /// redb or encoding variant of [`StoreError`]. None is stored then.
    pub async fn put_highlights(&self, highlights: Vec<HighlightRecord>) -> Result<(), StoreError> {
        let current = self.current_highlights().await?;
        let rows = highlights
            .into_iter()
            .filter(|new| !current.iter().any(|kept| kept.repeats(new)))
            .map(|record| Ok((record.key()?, record)))
            .collect::<Result<Vec<_>, StoreError>>()?;
        self.write(vec![Rows::of(HIGHLIGHTS_TABLE, &rows)?]).await
    }

    /// Add the recommendations that say something new to those kept: one
    /// that repeats the newest of its target and filter is not.
    ///
    /// # Errors
    ///
    /// [`StoreError::InvalidKey`] for a name the key cannot hold, or the
    /// redb or encoding variant of [`StoreError`]. None is stored then.
    pub async fn put_recommendations(
        &self,
        recommendations: Vec<RecommendationRecord>,
    ) -> Result<(), StoreError> {
        let kept = self.recommendations().await?;
        let rows = recommendations
            .into_iter()
            .filter(|new| {
                let newest = kept.iter().find(|kept| kept.is_of_same(new));
                !newest.is_some_and(|kept| kept.repeats(new))
            })
            .map(|record| Ok((record.key()?, record)))
            .collect::<Result<Vec<_>, StoreError>>()?;
        self.write(vec![Rows::of(RECOMMENDATIONS_TABLE, &rows)?])
            .await
    }

    /// Every recommendation kept, the newest first.
    ///
    /// # Errors
    ///
    /// The redb or decoding variant of [`StoreError`].
    pub async fn recommendations(&self) -> Result<Vec<RecommendationRecord>, StoreError> {
        let mut kept: Vec<RecommendationRecord> = self.all(RECOMMENDATIONS_TABLE).await?;
        kept.sort_by_key(|record| std::cmp::Reverse(record.made_at));
        Ok(kept)
    }

    /// Keep the scores, each in place of the one of the same frame, or of
    /// the same target, filter and binning.
    ///
    /// # Errors
    ///
    /// [`StoreError::InvalidKey`] for a name the key cannot hold, or the
    /// redb or encoding variant of [`StoreError`]. None is stored then.
    pub async fn put_scores(
        &self,
        frames: Vec<FrameScore>,
        first_frames: Vec<FirstFrames>,
    ) -> Result<(), StoreError> {
        let frames = frames
            .into_iter()
            .map(|score| Ok((score.key()?, score)))
            .collect::<Result<Vec<_>, StoreError>>()?;
        let first_frames = first_frames
            .into_iter()
            .map(|score| Ok((score.key()?, score)))
            .collect::<Result<Vec<_>, StoreError>>()?;
        self.write(vec![
            Rows::of(FRAME_SCORES_TABLE, &frames)?,
            Rows::of(FIRST_FRAMES_TABLE, &first_frames)?,
        ])
        .await
    }

    /// Every frame's scores, the newest frame first.
    ///
    /// # Errors
    ///
    /// The redb or decoding variant of [`StoreError`].
    pub async fn frame_scores(&self) -> Result<Vec<FrameScore>, StoreError> {
        let mut scores: Vec<FrameScore> = self.all(FRAME_SCORES_TABLE).await?;
        scores.sort_by_key(|score| std::cmp::Reverse(score.exposure_started_at));
        Ok(scores)
    }

    /// What every target's first frames said, ordered by camera, target,
    /// filter and binning.
    ///
    /// # Errors
    ///
    /// The redb or decoding variant of [`StoreError`].
    pub async fn first_frames(&self) -> Result<Vec<FirstFrames>, StoreError> {
        self.all(FIRST_FRAMES_TABLE).await
    }

    /// Every record of `table`, in the order of their keys.
    async fn all<T: serde::de::DeserializeOwned + Send + 'static>(
        &self,
        table: TableDefinition<'static, &'static str, &'static [u8]>,
    ) -> Result<Vec<T>, StoreError> {
        let db = Arc::clone(&self.db);
        tokio::task::spawn_blocking(move || records(&db.begin_read()?, table))
            .await
            .map_err(|e| StoreError::Join(e.to_string()))?
    }

    /// Write `tables`' rows, all or none.
    async fn write(&self, tables: Vec<Rows>) -> Result<(), StoreError> {
        let db = Arc::clone(&self.db);
        tokio::task::spawn_blocking(move || write_sync(&db, &tables))
            .await
            .map_err(|e| StoreError::Join(e.to_string()))?
    }

    /// Every highlight kept, the newest first.
    ///
    /// # Errors
    ///
    /// The redb or decoding variant of [`StoreError`].
    pub async fn highlights(&self) -> Result<Vec<HighlightRecord>, StoreError> {
        let db = Arc::clone(&self.db);
        let mut highlights: Vec<HighlightRecord> =
            tokio::task::spawn_blocking(move || records(&db.begin_read()?, HIGHLIGHTS_TABLE))
                .await
                .map_err(|e| StoreError::Join(e.to_string()))??;
        highlights.sort_by_key(|record| std::cmp::Reverse(record.made_at));
        Ok(highlights)
    }

    /// The current highlight of each camera, target, filter and mode,
    /// ordered by camera, filter, mode and target: the newest measured, or
    /// the newest estimate while none is measured, one for all the modes of
    /// a binning.
    ///
    /// # Errors
    ///
    /// The redb or decoding variant of [`StoreError`].
    pub async fn current_highlights(&self) -> Result<Vec<HighlightRecord>, StoreError> {
        Ok(current_highlights(&self.highlights().await?))
    }

    /// Every measurement kept, ordered by camera, readout mode, gain,
    /// offset, binning and then the newest first.
    ///
    /// # Errors
    ///
    /// The redb or decoding variant of [`StoreError`].
    pub async fn history(&self) -> Result<Vec<CameraModeRecord>, StoreError> {
        let db = Arc::clone(&self.db);
        let mut records = tokio::task::spawn_blocking(move || list_sync(&db))
            .await
            .map_err(|e| StoreError::Join(e.to_string()))??;
        records.sort_by(|a, b| {
            a.camera_id
                .cmp(&b.camera_id)
                .then_with(|| a.settings().cmp(&b.settings()))
                .then_with(|| b.measured_at.cmp(&a.measured_at))
        });
        Ok(records)
    }

    /// The newest measurement of each camera and setting, in the order of
    /// [`Self::history`].
    ///
    /// # Errors
    ///
    /// The redb or decoding variant of [`StoreError`].
    pub async fn current(&self) -> Result<Vec<CameraModeRecord>, StoreError> {
        let history = self.history().await?;
        let mut newest_first: Vec<&CameraModeRecord> = history.iter().collect();
        newest_first.sort_by_key(|record| std::cmp::Reverse(record.measured_at));
        let mut seen = HashSet::new();
        let current: HashSet<String> = newest_first
            .into_iter()
            .filter(|record| seen.insert(record.settings()))
            .map(CameraModeRecord::key)
            .collect::<Result<_, _>>()?;
        let mut kept = Vec::with_capacity(current.len());
        for record in history {
            if current.contains(&record.key()?) {
                kept.push(record);
            }
        }
        Ok(kept)
    }

    /// The document `rp` is sent: the current measurements, sky fits
    /// and highlights, made at `fitted_at`.
    ///
    /// # Errors
    ///
    /// The redb or decoding variant of [`StoreError`].
    pub async fn publication(&self, fitted_at: Timestamp) -> Result<ExposureModel, StoreError> {
        let camera_modes = self
            .current()
            .await?
            .iter()
            .map(CameraModeRecord::published)
            .collect();
        let mut model = ExposureModel {
            fitted_at,
            camera_modes,
            sky_filters: Vec::new(),
            typical_dark_levels: Vec::new(),
            target_dark_levels: Vec::new(),
            target_highlights: self
                .current_highlights()
                .await?
                .iter()
                .map(HighlightRecord::published)
                .collect(),
        };
        for fit in self.current_sky_fits().await? {
            fit.publish_in(&mut model);
        }
        Ok(model)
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
/// version of one that has them, in one transaction.
fn init_schema(db: Database) -> Result<Database, StoreError> {
    let write_txn = db.begin_write()?;
    {
        write_txn.open_table(CAMERA_MODES_TABLE)?;
        write_txn.open_table(SKY_FITS_TABLE)?;
        write_txn.open_table(TARGET_DARK_LEVELS_TABLE)?;
        write_txn.open_table(HIGHLIGHTS_TABLE)?;
        write_txn.open_table(RECOMMENDATIONS_TABLE)?;
        write_txn.open_table(FRAME_SCORES_TABLE)?;
        write_txn.open_table(FIRST_FRAMES_TABLE)?;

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
            Some(_) => {}
            None => {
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

fn decode_schema_version(bytes: &[u8]) -> Result<u32, StoreError> {
    let array: [u8; 4] = bytes.try_into().map_err(|_| {
        StoreError::Corrupt(format!(
            "schema_version value is {} bytes, expected 4",
            bytes.len()
        ))
    })?;
    Ok(u32::from_le_bytes(array))
}

fn put_sync(db: &Database, key: &str, record: &CameraModeRecord) -> Result<(), StoreError> {
    let write_txn = db.begin_write()?;
    {
        let mut table = write_txn.open_table(CAMERA_MODES_TABLE)?;
        let bytes = serde_json::to_vec(record)?;
        table.insert(key, bytes.as_slice())?;
    }
    write_txn.commit()?;
    Ok(())
}

fn list_sync(db: &Database) -> Result<Vec<CameraModeRecord>, StoreError> {
    records(&db.begin_read()?, CAMERA_MODES_TABLE)
}

/// Every record of `table`.
fn records<T: serde::de::DeserializeOwned>(
    read_txn: &redb::ReadTransaction,
    table: TableDefinition<&str, &[u8]>,
) -> Result<Vec<T>, StoreError> {
    let table = read_txn.open_table(table)?;
    let mut records = Vec::new();
    for entry in table.iter()? {
        let (_, value) = entry?;
        records.push(serde_json::from_slice(value.value())?);
    }
    Ok(records)
}

/// Write a fit and its targets' levels, all or none.
fn put_sky_fit_sync(db: &Database, rows: &SkyFitRows) -> Result<(), StoreError> {
    let write_txn = db.begin_write()?;
    {
        let (key, fit) = &rows.fit;
        write_txn
            .open_table(SKY_FITS_TABLE)?
            .insert(key.as_str(), serde_json::to_vec(fit)?.as_slice())?;
        let mut table = write_txn.open_table(TARGET_DARK_LEVELS_TABLE)?;
        for (key, level) in &rows.levels {
            table.insert(key.as_str(), serde_json::to_vec(level)?.as_slice())?;
        }
    }
    write_txn.commit()?;
    Ok(())
}

/// Rows for one table, encoded under their keys.
struct Rows {
    table: TableDefinition<'static, &'static str, &'static [u8]>,
    rows: Vec<(String, Vec<u8>)>,
}

impl Rows {
    fn of<T: Serialize>(
        table: TableDefinition<'static, &'static str, &'static [u8]>,
        records: &[(String, T)],
    ) -> Result<Self, StoreError> {
        let rows = records
            .iter()
            .map(|(key, record)| Ok((key.clone(), serde_json::to_vec(record)?)))
            .collect::<Result<_, StoreError>>()?;
        Ok(Self { table, rows })
    }
}

/// Write the rows of every table, all or none.
fn write_sync(db: &Database, tables: &[Rows]) -> Result<(), StoreError> {
    let write_txn = db.begin_write()?;
    for Rows { table, rows } in tables {
        let mut table = write_txn.open_table(*table)?;
        for (key, bytes) in rows {
            table.insert(key.as_str(), bytes.as_slice())?;
        }
    }
    write_txn.commit()?;
    Ok(())
}

/// Every sky fit, each with the levels of its targets, in their order of
/// filter, mode and target.
fn list_sky_fits_sync(db: &Database) -> Result<Vec<SkyFitRecord>, StoreError> {
    let read_txn = db.begin_read()?;
    let mut fits: Vec<SkyFitRecord> = records(&read_txn, SKY_FITS_TABLE)?;
    let mut levels: HashMap<(String, Timestamp), Vec<TargetFit>> = HashMap::new();
    for record in records::<TargetDarkLevelRecord>(&read_txn, TARGET_DARK_LEVELS_TABLE)? {
        levels
            .entry((record.unique_id, record.fitted_at))
            .or_default()
            .push(record.level);
    }
    for fit in &mut fits {
        let mut own = levels
            .remove(&(fit.unique_id.clone(), fit.fitted_at))
            .unwrap_or_default();
        own.sort_by_cached_key(|level| {
            (
                level.filter.clone(),
                level.mode.to_string(),
                level.target.clone(),
            )
        });
        fit.target_dark_levels = own;
    }
    Ok(fits)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
pub mod tests {
    use super::*;

    /// A measurement of `cam-1` at 1x1.
    ///
    /// # Panics
    ///
    /// Panics if `measured_at` is no RFC 3339 time.
    #[must_use]
    pub fn record(gain: i32, measured_at: &str) -> CameraModeRecord {
        serde_json::from_value(serde_json::json!({
            "camera_id": "main-cam", "unique_id": "cam-1", "driver_version": "0.1.0",
            "readout_mode": "High Gain Mode 16BIT", "gain": gain, "offset": 30,
            "binning": "1x1", "bias_adu": 487.3, "conversion_gain_e_per_adu": 0.337,
            "read_noise_e": 1.3, "temporal_noise_e": 1.2, "usable_well_e": 21_900.0,
            "saturation_adu": 65_535.0, "max_adu": 65_535, "brightness": 80,
            "levels": [{
                "exposure": "310ms", "signal_adu": 6502.0, "variance_adu2": 19_294.0,
                "departure": 0.0004, "in_line": true
            }],
            "measured_at": measured_at
        }))
        .unwrap()
    }

    const MORNING: &str = "2026-12-28T08:00:00Z";
    const NOON: &str = "2026-12-28T12:00:00Z";

    #[tokio::test]
    async fn a_measurement_survives_reopening_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state").join("exposure-model.redb");
        let store = ExposureModelStore::open(&path).await.unwrap();
        store.put(record(56, MORNING)).await.unwrap();
        drop(store);

        let store = ExposureModelStore::open(&path).await.unwrap();
        assert_eq!(store.history().await.unwrap(), [record(56, MORNING)]);
    }

    #[tokio::test]
    async fn every_measurement_is_kept_and_the_newest_is_current() {
        let store = ExposureModelStore::in_memory();
        for measured_at in [NOON, MORNING] {
            store.put(record(56, measured_at)).await.unwrap();
        }
        assert_eq!(
            store.history().await.unwrap(),
            [record(56, NOON), record(56, MORNING)]
        );
        assert_eq!(store.current().await.unwrap(), [record(56, NOON)]);
    }

    /// The camera's id in rp's configuration is no part of what a record
    /// is of: a camera renamed there keeps one current record.
    #[tokio::test]
    async fn a_camera_under_another_name_is_the_same_camera() {
        let store = ExposureModelStore::in_memory();
        store.put(record(56, NOON)).await.unwrap();
        let mut renamed = record(56, MORNING);
        renamed.camera_id = "a-first-name".to_owned();
        store.put(renamed).await.unwrap();
        assert_eq!(store.current().await.unwrap(), [record(56, NOON)]);
    }

    #[tokio::test]
    async fn each_setting_has_a_current_measurement_of_its_own() {
        let store = ExposureModelStore::in_memory();
        let base = record(56, NOON);
        let mut others = vec![record(0, MORNING)];
        let mut other = record(56, MORNING);
        other.unique_id = "cam-2".to_owned();
        others.push(other);
        let mut other = record(56, MORNING);
        other.readout_mode = None;
        others.push(other);
        let mut other = record(56, MORNING);
        other.offset = None;
        others.push(other);
        let mut other = record(56, MORNING);
        other.binning = Binning { x: 2, y: 2 };
        others.push(other);
        store.put(base).await.unwrap();
        for other in &others {
            store.put(other.clone()).await.unwrap();
        }
        assert_eq!(store.current().await.unwrap().len(), 1 + others.len());
    }

    #[tokio::test]
    async fn records_are_ordered_by_their_settings() {
        let store = ExposureModelStore::in_memory();
        for gain in [56, -3, 0] {
            store.put(record(gain, NOON)).await.unwrap();
        }
        let gains: Vec<_> = store
            .history()
            .await
            .unwrap()
            .iter()
            .map(|record| record.gain)
            .collect();
        assert_eq!(gains, [Some(-3), Some(0), Some(56)]);
    }

    #[tokio::test]
    async fn the_publication_holds_the_current_measurements() {
        let store = ExposureModelStore::in_memory();
        store.put(record(56, MORNING)).await.unwrap();
        store.put(record(56, NOON)).await.unwrap();
        let fitted_at: Timestamp = "2026-12-28T13:00:00Z".parse().unwrap();
        let model = store.publication(fitted_at).await.unwrap();
        model.check().unwrap();
        assert_eq!(model.fitted_at, fitted_at);
        assert_eq!(model.camera_modes, [record(56, NOON).published()]);
        assert_eq!(model.camera_modes[0].usable_well_e.get(), 21_900.0);
    }

    /// A sky fit of `unique_id` that found the targets named, each in Ha.
    fn sky_fit(unique_id: &str, fitted_at: &str, targets: &[&str]) -> SkyFitRecord {
        let levels: Vec<_> = targets
            .iter()
            .map(|target| {
                serde_json::json!({
                    "target": target, "filter": "Ha", "readout_mode": "High Gain Mode 16BIT",
                    "gain": 56, "offset": 30, "binning": "1x1", "rate_e_per_s": 0.02,
                    "frames": 7
                })
            })
            .collect();
        serde_json::from_value(serde_json::json!({
            "train_id": "main", "camera_id": "main-cam", "unique_id": unique_id,
            "fitted_at": fitted_at, "first_night": "2026-12-01", "last_night": null,
            "frames": {
                "read": 9, "used": 7, "moonlit": 0, "no_sky_temperature": 0,
                "left_out": [{ "reason": "it names no target", "frames": 2 }]
            },
            "airmass_term": 0.37, "airmass_term_fitted": false,
            "extinction_mag_per_airmass": 0.061, "extinction_fitted": false,
            "residuals": { "rms_ln": 0.04, "median_abs_ln": 0.02, "outliers": 0 },
            "filters": [{
                "filter": "Ha", "frames": 7, "moonlit_frames": 0,
                "typical_airmass": 1.3, "typical_moonlight_nl": 0.0
            }],
            "typical_dark_levels": [{
                "filter": "Ha", "readout_mode": "High Gain Mode 16BIT", "gain": 56,
                "offset": 30, "binning": "1x1", "rate_e_per_s": 0.02, "targets": 2
            }],
            "target_dark_levels": levels
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn every_sky_fit_is_kept_with_its_targets_and_a_cameras_newest_is_current() {
        let store = ExposureModelStore::in_memory();
        let first = sky_fit("cam-1", MORNING, &["m31", "vdb-34"]);
        let second = sky_fit("cam-1", NOON, &["m31"]);
        let other = sky_fit("cam-2", MORNING, &["m42"]);
        for fit in [&second, &first, &other] {
            store.put_sky_fit(fit.clone()).await.unwrap();
        }
        let kept = store.sky_fits().await.unwrap();
        assert_eq!(kept.len(), 3);
        assert_eq!(kept[0], second);
        assert!(kept.contains(&first) && kept.contains(&other));
        assert_eq!(store.current_sky_fits().await.unwrap(), [second, other]);
    }

    /// The newest fit is current whole: a target only an earlier one held
    /// has no level.
    #[tokio::test]
    async fn the_publication_holds_each_cameras_current_sky_fit() {
        let store = ExposureModelStore::in_memory();
        store.put(record(56, NOON)).await.unwrap();
        for fit in [
            sky_fit("cam-1", MORNING, &["m31", "vdb-34"]),
            sky_fit("cam-1", NOON, &["m31"]),
        ] {
            store.put_sky_fit(fit).await.unwrap();
        }
        let model = store.publication(NOON.parse().unwrap()).await.unwrap();
        model.check().unwrap();
        assert_eq!(model.camera_modes.len(), 1);
        assert_eq!(model.sky_filters.len(), 1);
        assert_eq!(model.sky_filters[0].fitted_at.to_string(), NOON);
        assert_eq!(model.typical_dark_levels[0].targets, 2);
        let targets: Vec<_> = model.target_dark_levels.iter().map(|l| &l.target).collect();
        assert_eq!(targets, ["m31"]);
    }

    #[tokio::test]
    async fn a_sky_fit_survives_reopening_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("exposure-model.redb");
        let fit = sky_fit("cam-1", NOON, &["m31"]);
        let store = ExposureModelStore::open(&path).await.unwrap();
        store.put_sky_fit(fit.clone()).await.unwrap();
        drop(store);
        let store = ExposureModelStore::open(&path).await.unwrap();
        assert_eq!(store.sky_fits().await.unwrap(), [fit]);
    }

    #[tokio::test]
    async fn a_sky_fit_of_a_name_the_key_cannot_hold_is_refused_whole() {
        let store = ExposureModelStore::in_memory();
        let mut no_filter_name = sky_fit("cam-1", NOON, &["m31"]);
        no_filter_name.target_dark_levels[0].filter = Some(String::new());
        let mut no_mode_name = sky_fit("cam-1", NOON, &["m31"]);
        no_mode_name.target_dark_levels[0].mode.readout_mode = Some(String::new());
        for (bad, field) in [
            (sky_fit("", NOON, &["m31"]), "unique_id"),
            (sky_fit("cam-1", NOON, &["m31", "a\u{1f}b"]), "target"),
            (no_filter_name, "filter"),
            (no_mode_name, "readout_mode"),
        ] {
            let err = store.put_sky_fit(bad).await.unwrap_err();
            assert!(err.to_string().starts_with(field), "{err}");
        }
        assert_eq!(store.sky_fits().await.unwrap(), []);
    }

    /// A highlight of `target` in L at gain 56, measured on one frame.
    fn measured(target: &str, peak: f64, made_at: &str) -> HighlightRecord {
        serde_json::from_value(serde_json::json!({
            "camera_id": "main-cam", "unique_id": "cam-1", "target": target, "filter": "L",
            "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30, "binning": "1x1",
            "peak_e_per_s": peak, "basis": "measured", "frames": 1, "at_least": false,
            "documents": ["a1"], "made_at": made_at
        }))
        .unwrap()
    }

    fn estimated(target: &str, peak: f64, made_at: &str) -> HighlightRecord {
        serde_json::from_value(serde_json::json!({
            "camera_id": "main-cam", "unique_id": "cam-1", "target": target, "filter": "L",
            "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30, "binning": "1x1",
            "peak_e_per_s": peak, "basis": "catalogue",
            "estimate": {
                "object_type": "G", "magnitude": 3.44, "size_arcmin": 178.0,
                "concentration": 1000.0, "limited_as_a_star": false,
                "flux_scale_e_per_s": 1.9e8, "flux_scale_basis": "moonlight",
                "pixel_scale_arcsec": 1.463
            },
            "made_at": made_at
        }))
        .unwrap()
    }

    const EVENING: &str = "2026-12-28T20:00:00Z";

    #[tokio::test]
    async fn a_measured_highlight_is_current_over_a_later_estimate() {
        let store = ExposureModelStore::in_memory();
        let guess = estimated("m31", 193.0, MORNING);
        store.put_highlights(vec![guess.clone()]).await.unwrap();
        assert_eq!(store.current_highlights().await.unwrap(), [guess]);
        let peak = measured("m31", 129.0, NOON);
        for later in [peak.clone(), estimated("m31", 180.0, EVENING)] {
            store.put_highlights(vec![later]).await.unwrap();
        }
        assert_eq!(store.current_highlights().await.unwrap(), [peak]);
        assert_eq!(store.highlights().await.unwrap().len(), 3);
    }

    /// Both stay in the history, and a measurement in one mode leaves the
    /// others' beside it.
    #[tokio::test]
    async fn the_newest_estimate_is_current_whatever_mode_it_is_kept_under() {
        let store = ExposureModelStore::in_memory();
        let mut deep = estimated("m31", 800.0, MORNING);
        deep.mode.gain = Some(0);
        let mut binned = deep.clone();
        binned.mode.binning = Binning { x: 2, y: 2 };
        let quiet = estimated("m31", 190.0, NOON);
        for estimate in [deep, binned.clone(), quiet.clone()] {
            store.put_highlights(vec![estimate]).await.unwrap();
        }
        assert_eq!(store.highlights().await.unwrap().len(), 3);
        let current = store.current_highlights().await.unwrap();
        assert_eq!(current.len(), 2);
        assert!(current.contains(&quiet) && current.contains(&binned));
    }

    #[tokio::test]
    async fn a_highlight_that_says_nothing_new_is_not_kept_again() {
        let store = ExposureModelStore::in_memory();
        for highlight in [
            measured("m31", 129.0, MORNING),
            measured("m31", 129.0, NOON),
            measured("m31", 131.0, EVENING),
        ] {
            store.put_highlights(vec![highlight]).await.unwrap();
        }
        let kept = store.highlights().await.unwrap();
        let made: Vec<_> = kept.iter().map(|kept| kept.made_at.to_string()).collect();
        assert_eq!(made, [EVENING, MORNING]);
    }

    #[tokio::test]
    async fn the_publication_holds_the_current_highlights() {
        let store = ExposureModelStore::in_memory();
        let highlights = vec![measured("m31", 129.0, NOON), estimated("m33", 9.0, NOON)];
        store.put_highlights(highlights).await.unwrap();
        let model = store.publication(NOON.parse().unwrap()).await.unwrap();
        model.check().unwrap();
        let bases: Vec<_> = model.target_highlights.iter().map(|h| h.basis).collect();
        assert_eq!(
            bases,
            [
                rp_exposure_model::HighlightBasis::Measured {
                    frames: 1,
                    at_least: false
                },
                rp_exposure_model::HighlightBasis::Catalogue
            ]
        );
    }

    #[tokio::test]
    async fn highlights_with_a_name_the_key_cannot_hold_are_refused_together() {
        let store = ExposureModelStore::in_memory();
        let highlights = vec![measured("m31", 1.0, NOON), measured("a\u{1f}b", 1.0, NOON)];
        let err = store.put_highlights(highlights).await.unwrap_err();
        assert!(err.to_string().starts_with("target"), "{err}");
        assert_eq!(store.highlights().await.unwrap(), []);
    }

    /// A recommendation for `target` in L at gain 56.
    fn recommended(target: &str, sub: &str, made_at: &str) -> RecommendationRecord {
        serde_json::from_value(serde_json::json!({
            "camera_id": "main-cam", "unique_id": "cam-1", "target": target, "filter": "L",
            "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30, "binning": "1x1",
            "sub": sub, "sky_e_per_s": 0.65, "sky_kind": "typical", "swamp_factor": 11.0,
            "made_at": made_at
        }))
        .unwrap()
    }

    /// One that went back to an earlier answer says something new.
    #[tokio::test]
    async fn a_recommendation_that_repeats_the_newest_is_not_kept_again() {
        let store = ExposureModelStore::in_memory();
        for (sub, made_at) in [
            ("30s", MORNING),
            ("30s", "2026-12-28T09:00:00Z"),
            ("1m", NOON),
            ("30s", EVENING),
        ] {
            let advice = vec![recommended("m31", sub, made_at)];
            store.put_recommendations(advice).await.unwrap();
        }
        let kept = store.recommendations().await.unwrap();
        let made: Vec<_> = kept.iter().map(|kept| kept.made_at.to_string()).collect();
        assert_eq!(made, [EVENING, NOON, MORNING]);
    }

    /// A float `serde_json` reads back a digit off without its
    /// `float_roundtrip` feature.
    const NEEDS_EVERY_DIGIT: f64 = 2.0 / 11.0;

    #[tokio::test]
    async fn a_recommendation_for_a_sky_that_needs_every_digit_is_not_kept_again() {
        let store = ExposureModelStore::in_memory();
        for made_at in [MORNING, NOON] {
            let mut advice = recommended("m31", "30s", made_at);
            advice.sky_e_per_s = NEEDS_EVERY_DIGIT.try_into().unwrap();
            store.put_recommendations(vec![advice]).await.unwrap();
        }
        assert_eq!(store.recommendations().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_highlight_that_needs_every_digit_is_not_kept_again() {
        let store = ExposureModelStore::in_memory();
        for made_at in [MORNING, NOON] {
            let highlight = measured("m31", NEEDS_EVERY_DIGIT, made_at);
            store.put_highlights(vec![highlight]).await.unwrap();
        }
        assert_eq!(store.highlights().await.unwrap().len(), 1);
    }

    /// A recommendation that goes back to an earlier mode stands again.
    #[tokio::test]
    async fn a_recommendation_back_in_an_earlier_mode_is_kept() {
        let store = ExposureModelStore::in_memory();
        for (gain, made_at) in [(56, MORNING), (30, NOON), (56, EVENING)] {
            let mut advice = recommended("m31", "30s", made_at);
            advice.mode.gain = Some(gain);
            store.put_recommendations(vec![advice]).await.unwrap();
        }
        assert_eq!(store.recommendations().await.unwrap().len(), 3);
    }

    fn scored(document_id: &str, exposure_started_at: &str) -> FrameScore {
        serde_json::from_value(serde_json::json!({
            "camera_id": "main-cam", "unique_id": "cam-1", "document_id": document_id,
            "night": "2026-12-28", "exposure_started_at": exposure_started_at,
            "exposure_secs": 30.0, "target": "m31", "filter": "L", "binning": "1x1",
            "highlight": { "left_out": "rp measured no target highlight" }
        }))
        .unwrap()
    }

    fn first_frames(target: &str, night: &str) -> FirstFrames {
        serde_json::from_value(serde_json::json!({
            "camera_id": "main-cam", "unique_id": "cam-1", "target": target, "filter": "L",
            "binning": "1x1", "kind": "nebula", "night": night,
            "subs": [{
                "binning": "1x1", "sub": "30s", "frames": 1, "seen": 1, "clipped": 0,
                "recommended": false
            }]
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn a_score_made_again_replaces_the_one_before_it_and_outlives_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("exposure-model.redb");
        let store = ExposureModelStore::open(&path).await.unwrap();
        let old = scored("a", MORNING);
        let mut new = old.clone();
        new.exposure_secs = 31.0;
        for (score, night) in [(old, "2026-12-27"), (new.clone(), "2026-12-28")] {
            let first = vec![first_frames("m31", night)];
            store.put_scores(vec![score], first).await.unwrap();
        }
        let later = scored("b", NOON);
        store
            .put_scores(vec![later.clone()], Vec::new())
            .await
            .unwrap();
        drop(store);
        let store = ExposureModelStore::open(&path).await.unwrap();
        assert_eq!(store.frame_scores().await.unwrap(), [later, new]);
        let first = store.first_frames().await.unwrap();
        assert_eq!(first, [first_frames("m31", "2026-12-28")]);
    }

    #[tokio::test]
    async fn a_record_with_a_name_the_key_cannot_hold_is_refused_whole() {
        let store = ExposureModelStore::in_memory();
        let bad = vec![recommended("a\u{1f}b", "30s", NOON)];
        let err = store.put_recommendations(bad).await.unwrap_err();
        assert!(err.to_string().starts_with("target"), "{err}");
        let good = vec![first_frames("m31", "2026-12-28")];
        let bad = vec![scored("", NOON)];
        let err = store.put_scores(bad, good).await.unwrap_err();
        assert!(err.to_string().starts_with("document_id"), "{err}");
        let good = vec![scored("a", NOON)];
        let bad = vec![first_frames("", "2026-12-28")];
        let err = store.put_scores(good, bad).await.unwrap_err();
        assert!(err.to_string().starts_with("target"), "{err}");
        assert_eq!(store.frame_scores().await.unwrap(), []);
        assert_eq!(store.first_frames().await.unwrap(), []);
    }

    #[tokio::test]
    async fn a_name_the_key_cannot_hold_is_refused() {
        let store = ExposureModelStore::in_memory();
        let mut empty_mode = record(56, NOON);
        empty_mode.readout_mode = Some(String::new());
        let mut separator = record(56, NOON);
        separator.unique_id = "cam\u{1f}1".to_owned();
        for (bad, field) in [(empty_mode, "readout_mode"), (separator, "unique_id")] {
            let err = store.put(bad).await.unwrap_err();
            assert!(err.to_string().starts_with(field), "{err}");
        }
    }

    #[tokio::test]
    async fn a_store_a_newer_build_wrote_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("exposure-model.redb");
        drop(ExposureModelStore::open(&path).await.unwrap());
        let db = Database::create(&path).unwrap();
        let txn = db.begin_write().unwrap();
        txn.open_table(META_TABLE)
            .unwrap()
            .insert(SCHEMA_VERSION_KEY, 2_u32.to_le_bytes().as_slice())
            .unwrap();
        txn.commit().unwrap();
        drop(db);
        let err = ExposureModelStore::open(&path).await.unwrap_err();
        assert!(
            matches!(
                err,
                StoreError::UnsupportedSchemaVersion {
                    found: 2,
                    supported: 1
                }
            ),
            "{err:?}"
        );
    }

    #[test]
    fn a_malformed_schema_version_is_corrupt() {
        let err = decode_schema_version(&[1, 2]).unwrap_err();
        assert!(matches!(err, StoreError::Corrupt(_)), "{err:?}");
    }
}
