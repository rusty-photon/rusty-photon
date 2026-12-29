//! The published exposure model (docs/services/rp.md § Published Exposure
//! Model).
//!
//! The exposure-model provider publishes what a frame collects, and rp
//! keeps the document in a file of its own and reads it in its own
//! process. [`PublishedExposureModel::camera_mode`],
//! [`PublishedExposureModel::sky_filter`],
//! [`PublishedExposureModel::dark_level`] and
//! [`PublishedExposureModel::highlight`] are the lookups, for the
//! camera a [`CameraIdentity`] names.

use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};

use jiff::{SignedDuration, Timestamp};
use rp_exposure_model::{
    Adu, CameraMode, ExposureModel, FilterSky, ModeKey, ModelError, NearestDarkLevel,
    TargetHighlight,
};
use rp_targets::TargetSlug;
use rp_vocabulary::Binning;
use tracing::{debug, warn};

use crate::config::UniqueIdPin;
use crate::equipment::{CameraEntry, CameraInvariants};
use crate::persistence::ExposureDocument;

/// The document's file under `session.data_directory`.
pub const FILE_NAME: &str = "exposure-model.json";

/// How far ahead of rp's clock a publication's `fitted_at` may be.
const CLOCK_TOLERANCE: SignedDuration = SignedDuration::from_mins(5);

/// Why a publication was not stored.
#[derive(Debug, thiserror::Error)]
pub enum PublishError {
    #[error(transparent)]
    Invalid(#[from] ModelError),
    #[error(
        "the publication fitted at {offered} is older than the stored one, fitted at {stored}"
    )]
    Older {
        offered: Timestamp,
        stored: Timestamp,
    },
    #[error(
        "the publication's fitted_at {offered} is more than 5 minutes ahead of rp's clock, {now}"
    )]
    FromTheFuture { offered: Timestamp, now: Timestamp },
    #[error("cannot write '{path}': {reason}")]
    Write { path: String, reason: String },
}

/// The camera a session read, as a publication names one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CameraIdentity {
    pub unique_id: Option<String>,
    pub driver_version: Option<String>,
}

impl CameraIdentity {
    /// The identity of `camera`: what its last session read, and before a
    /// first one the configured `unique_id`.
    #[must_use]
    pub fn of(camera: &CameraEntry) -> Self {
        Self::from_read(camera.invariants(), camera.config.unique_id.as_ref())
    }

    /// The camera that took `document`'s frame, as the frame records it.
    #[must_use]
    pub fn of_frame(document: &ExposureDocument) -> Self {
        Self {
            unique_id: document.camera_unique_id.clone(),
            driver_version: document.camera_driver_version.clone(),
        }
    }

    /// The identity a session's `read` gives, the configured `pin` standing
    /// in for a `UniqueID` it lacks.
    pub(crate) fn from_read(read: CameraInvariants, pin: Option<&UniqueIdPin>) -> Self {
        Self {
            unique_id: read
                .unique_id
                .or_else(|| pin.map(|pin| pin.as_str().to_owned())),
            driver_version: read.driver_version,
        }
    }

    /// Whether `unique_id`, an entry's, is this camera's.
    #[must_use]
    pub fn names(&self, unique_id: &str) -> bool {
        self.unique_id.as_deref() == Some(unique_id)
    }

    /// The driver version the camera reports now, when `mode` was measured
    /// with another. A version rp could not read is not another.
    #[must_use]
    pub fn other_driver_than(&self, mode: &CameraMode) -> Option<&str> {
        self.driver_version
            .as_deref()
            .filter(|version| *version != mode.driver_version)
    }

    /// Whether `mode` is this camera's, measured with the driver version
    /// it reports now, or with one rp could not read.
    fn entry_applies(&self, mode: &CameraMode) -> bool {
        if !self.names(&mode.unique_id) {
            return false;
        }
        let Some(reported) = self.other_driver_than(mode) else {
            return true;
        };
        debug!(
            unique_id = %mode.unique_id,
            key = %mode.key(),
            measured_with = %mode.driver_version,
            reported,
            "the published camera mode was measured with another driver version; ignoring it"
        );
        false
    }
}

/// The camera settings a reader names, a goal's say: `None` where it
/// leaves the setting to whatever the camera is set to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NamedSettings<'a> {
    pub readout_mode: Option<&'a str>,
    pub gain: Option<i32>,
    pub offset: Option<i32>,
    pub binning: Binning,
}

impl NamedSettings<'_> {
    /// Whether `mode` has every setting named. One left open matches any
    /// value.
    fn matches(&self, mode: &CameraMode) -> bool {
        self.binning == mode.binning
            && self
                .readout_mode
                .is_none_or(|name| mode.readout_mode.as_deref() == Some(name))
            && self.gain.is_none_or(|gain| mode.gain == Some(gain))
            && self.offset.is_none_or(|offset| mode.offset == Some(offset))
    }
}

/// Why a camera has no one entry at the settings named.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum NoCameraMode {
    #[error("the publication holds no camera mode at these settings that applies to the camera")]
    None,
    #[error("the publication holds {matching} camera modes these settings leave open")]
    Several { matching: usize },
}

/// How bright a target is by the publication, and whose figure that is.
#[derive(Debug, Clone, PartialEq)]
pub enum PublishedHighlight {
    /// The target's own.
    Own(TargetHighlight),
    /// That of the mosaic the target is a panel of, which has none of its
    /// own. The panel may be far fainter.
    OfTheMosaic(TargetHighlight),
}

/// The document rp holds, and the file it is kept in.
#[derive(Debug)]
pub struct PublishedExposureModel {
    path: PathBuf,
    model: RwLock<Option<Arc<ExposureModel>>>,
    /// Held while a publication is compared and written, so two at once
    /// are stored one after the other.
    publishing: tokio::sync::Mutex<()>,
}

impl PublishedExposureModel {
    /// Read the document kept under `data_directory`. A file that cannot
    /// be read or does not parse is logged, and means nothing is
    /// published, as a missing one does.
    #[must_use]
    pub fn load(data_directory: impl AsRef<Path>) -> Self {
        let path = data_directory.as_ref().join(FILE_NAME);
        let model = match read(&path) {
            Ok(model) => model,
            Err(reason) => {
                warn!(
                    path = %path.display(),
                    %reason,
                    "the published exposure model cannot be used; it counts as not published until the provider publishes again"
                );
                None
            }
        };
        debug!(
            path = %path.display(),
            fitted_at = ?model.as_ref().map(|model| model.fitted_at),
            "loaded the published exposure model"
        );
        Self {
            path,
            model: RwLock::new(model.map(Arc::new)),
            publishing: tokio::sync::Mutex::const_new(()),
        }
    }

    /// The document as last published; `None` when nothing is.
    #[must_use]
    pub fn current(&self) -> Option<Arc<ExposureModel>> {
        self.model
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// What `camera` collects at exactly `key`, where an unset setting is
    /// one the camera does not have: the published entry of its
    /// `unique_id` there, unless it was measured with another driver
    /// version than the camera now reports.
    #[must_use]
    pub fn camera_mode_at(&self, camera: &CameraIdentity, key: &ModeKey) -> Option<CameraMode> {
        let model = self.current()?;
        model
            .camera_mode(camera.unique_id.as_deref()?, key)
            .filter(|mode| camera.entry_applies(mode))
            .cloned()
    }

    /// What `camera` collects at `settings`: the one published entry of
    /// its `unique_id` that has every setting named, leaving out those
    /// measured with another driver version than the camera now reports.
    ///
    /// # Errors
    ///
    /// [`NoCameraMode`] when no entry matches, and when the settings left
    /// open match several.
    pub fn camera_mode(
        &self,
        camera: &CameraIdentity,
        settings: &NamedSettings<'_>,
    ) -> Result<CameraMode, NoCameraMode> {
        let model = self.current().ok_or(NoCameraMode::None)?;
        let matching: Vec<&CameraMode> = model
            .camera_modes
            .iter()
            .filter(|mode| settings.matches(mode) && camera.entry_applies(mode))
            .collect();
        match matching.as_slice() {
            [] => Err(NoCameraMode::None),
            [mode] => Ok((*mode).clone()),
            several => Err(NoCameraMode::Several {
                matching: several.len(),
            }),
        }
    }

    /// The sky model of `filter` on `camera`, `None` naming a train without
    /// a filter wheel. The driver version does not matter: the figures are
    /// in electrons.
    #[must_use]
    pub fn sky_filter(&self, camera: &CameraIdentity, filter: Option<&str>) -> Option<FilterSky> {
        self.current()?
            .filter_sky(camera.unique_id.as_deref()?, filter)
            .cloned()
    }

    /// The dark level of `filter` for a frame at `key` on `camera`:
    /// `target`'s own or the typical one, from the mode itself or another
    /// ([`ExposureModel::nearest_dark_level`] gives the order).
    #[must_use]
    pub fn dark_level(
        &self,
        camera: &CameraIdentity,
        target: Option<&str>,
        filter: Option<&str>,
        key: &ModeKey,
    ) -> Option<NearestDarkLevel> {
        self.current()?
            .nearest_dark_level(camera.unique_id.as_deref()?, target, filter, key)
    }

    /// How bright the brightest region of `target` is in `filter` on
    /// `camera`, over its sky, for a frame at `key`: measured or estimated,
    /// as its basis says. A mosaic panel without a highlight of its own has
    /// its mosaic's, and the answer says so.
    #[must_use]
    pub fn highlight(
        &self,
        camera: &CameraIdentity,
        target: &TargetSlug,
        filter: Option<&str>,
        key: &ModeKey,
    ) -> Option<PublishedHighlight> {
        let model = self.current()?;
        let unique_id = camera.unique_id.as_deref()?;
        let of = |slug: &TargetSlug| {
            model
                .highlight(unique_id, slug.as_str(), filter, key)
                .cloned()
        };
        of(target)
            .map(PublishedHighlight::Own)
            .or_else(|| of(&target.as_panel()?.0).map(PublishedHighlight::OfTheMosaic))
    }

    /// Where the usable well of the mode `document`'s frame was taken in
    /// ends, in ADU as the frame's pixels hold it. `None` when no entry
    /// applies to the frame.
    #[must_use]
    pub fn usable_well_level(&self, document: &ExposureDocument) -> Option<Adu> {
        let key = ModeKey {
            readout_mode: document.readout_mode_name.clone(),
            gain: document.gain,
            offset: document.offset,
            binning: document.binning?,
        };
        self.camera_mode_at(&CameraIdentity::of_frame(document), &key)?
            .saturation_level()
            .inspect_err(|e| {
                debug!(document_id = %document.id, error = %e, "the published camera mode gives no usable-well level");
            })
            .ok()
    }

    /// Store `model` in place of the document held: in the file first,
    /// then for readers. `now` is rp's clock.
    ///
    /// # Errors
    ///
    /// [`PublishError`] for a document that does not check, that is older
    /// than the stored one or from the future, or that cannot be written.
    /// The stored one is kept.
    pub async fn publish(&self, model: ExposureModel, now: Timestamp) -> Result<(), PublishError> {
        model.check()?;
        let offered = model.fitted_at;
        if offered.duration_since(now) > CLOCK_TOLERANCE {
            return Err(PublishError::FromTheFuture { offered, now });
        }
        let _publishing = self.publishing.lock().await;
        if let Some(stored) = self
            .current()
            .map(|stored| stored.fitted_at)
            .filter(|stored| offered < *stored)
        {
            return Err(PublishError::Older { offered, stored });
        }
        let failed = |reason: String| PublishError::Write {
            path: self.path.display().to_string(),
            reason,
        };
        let body = serde_json::to_vec_pretty(&model).map_err(|e| failed(e.to_string()))?;
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || write(&path, &body))
            .await
            .map_err(|e| failed(e.to_string()))?
            .map_err(|e| failed(e.to_string()))?;
        debug!(
            fitted_at = %offered,
            camera_modes = model.camera_modes.len(),
            sky_filters = model.sky_filters.len(),
            target_dark_levels = model.target_dark_levels.len(),
            "stored the published exposure model"
        );
        *self.model.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(model));
        Ok(())
    }
}

/// The document in the file at `path`; `None` without a file.
fn read(path: &Path) -> Result<Option<ExposureModel>, String> {
    let body = match std::fs::read(path) {
        Ok(body) => body,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    let model: ExposureModel = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
    model.check().map_err(|e| e.to_string())?;
    Ok(Some(model))
}

fn write(path: &Path, body: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    rusty_photon_atomic_file::write(path, body)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn at(time: &str) -> Timestamp {
        time.parse().unwrap()
    }

    fn mode(unique_id: &str, driver_version: &str) -> CameraMode {
        serde_json::from_value(serde_json::json!({
            "unique_id": unique_id, "driver_version": driver_version,
            "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30,
            "binning": "1x1", "bias_adu": 500.0, "conversion_gain_e_per_adu": 0.5,
            "read_noise_e": 1.5, "usable_well_e": 20_000.0,
            "measured_at": "2026-12-28T17:20:03Z"
        }))
        .unwrap()
    }

    /// The settings of [`mode`], each named.
    fn settings() -> NamedSettings<'static> {
        NamedSettings {
            readout_mode: Some("High Gain Mode 16BIT"),
            gain: Some(56),
            offset: Some(30),
            binning: Binning { x: 1, y: 1 },
        }
    }

    fn model(fitted_at: &str, camera_modes: Vec<CameraMode>) -> ExposureModel {
        ExposureModel {
            fitted_at: at(fitted_at),
            camera_modes,
            sky_filters: Vec::new(),
            typical_dark_levels: Vec::new(),
            target_dark_levels: Vec::new(),
            target_highlights: Vec::new(),
        }
    }

    const NOON: &str = "2026-12-28T12:00:00Z";
    const LATER: &str = "2026-12-28T13:00:00Z";

    fn camera(unique_id: Option<&str>, driver_version: Option<&str>) -> CameraIdentity {
        CameraIdentity {
            unique_id: unique_id.map(str::to_owned),
            driver_version: driver_version.map(str::to_owned),
        }
    }

    async fn holding(dir: &Path, camera_modes: Vec<CameraMode>) -> PublishedExposureModel {
        let published = PublishedExposureModel::load(dir);
        published
            .publish(model(NOON, camera_modes), at(NOON))
            .await
            .unwrap();
        published
    }

    #[test]
    fn a_camera_is_the_one_its_session_read_and_before_one_its_pin() {
        let pin = UniqueIdPin::try_from("pinned".to_owned()).unwrap();
        let read = |unique_id: Option<&str>| CameraInvariants {
            unique_id: unique_id.map(str::to_owned),
            driver_version: Some("0.1.0".to_owned()),
            ..CameraInvariants::default()
        };
        let named = |read, pin| CameraIdentity::from_read(read, pin).unique_id;
        assert_eq!(named(read(Some("read")), Some(&pin)).unwrap(), "read");
        assert_eq!(named(read(None), Some(&pin)).unwrap(), "pinned");
        assert_eq!(named(read(None), None), None);
    }

    #[tokio::test]
    async fn the_entry_of_the_camera_and_its_settings_is_found() {
        let dir = tempfile::tempdir().unwrap();
        let entry = mode("cam-1", "0.1.0");
        let published = holding(dir.path(), vec![mode("cam-2", "0.1.0"), entry.clone()]).await;
        let camera = camera(Some("cam-1"), Some("0.1.0"));
        assert_eq!(published.camera_mode(&camera, &settings()), Ok(entry));
    }

    #[tokio::test]
    async fn settings_left_open_find_the_only_entry_and_none_of_several() {
        let dir = tempfile::tempdir().unwrap();
        let entry = mode("cam-1", "0.1.0");
        let mut other_offset = entry.clone();
        other_offset.offset = Some(10);
        let mut binned = entry.clone();
        binned.binning = Binning { x: 2, y: 2 };
        let published = holding(dir.path(), vec![entry.clone(), other_offset, binned]).await;
        let camera = camera(Some("cam-1"), Some("0.1.0"));
        let open_offset = NamedSettings {
            offset: None,
            ..settings()
        };
        assert_eq!(
            published.camera_mode(&camera, &open_offset),
            Err(NoCameraMode::Several { matching: 2 })
        );
        let only_the_offset = NamedSettings {
            readout_mode: None,
            gain: None,
            ..settings()
        };
        assert_eq!(published.camera_mode(&camera, &only_the_offset), Ok(entry));
    }

    #[tokio::test]
    async fn an_exact_lookup_takes_an_unset_setting_as_one_the_camera_lacks() {
        let dir = tempfile::tempdir().unwrap();
        let entry = mode("cam-1", "0.1.0");
        let published = holding(dir.path(), vec![entry.clone()]).await;
        let camera = camera(Some("cam-1"), Some("0.1.0"));
        let without_offset = ModeKey {
            offset: None,
            ..entry.key()
        };
        assert_eq!(published.camera_mode_at(&camera, &without_offset), None);
        assert_eq!(published.camera_mode_at(&camera, &entry.key()), Some(entry));
    }

    #[tokio::test]
    async fn another_setting_camera_or_driver_version_has_no_entry() {
        let dir = tempfile::tempdir().unwrap();
        let entry = mode("cam-1", "0.1.0");
        let published = holding(dir.path(), vec![entry]).await;
        let named = settings();
        let same = camera(Some("cam-1"), Some("0.1.0"));
        for unmeasured in [
            NamedSettings {
                readout_mode: Some("Another Mode"),
                ..named
            },
            NamedSettings {
                gain: Some(0),
                ..named
            },
            NamedSettings {
                offset: Some(0),
                ..named
            },
            NamedSettings {
                binning: Binning { x: 2, y: 2 },
                ..named
            },
        ] {
            assert_eq!(
                published.camera_mode(&same, &unmeasured),
                Err(NoCameraMode::None),
                "{unmeasured:?}"
            );
        }
        for other in [
            camera(Some("cam-2"), Some("0.1.0")),
            camera(Some("cam-1"), Some("0.2.0")),
            camera(None, Some("0.1.0")),
        ] {
            assert_eq!(
                published.camera_mode(&other, &named),
                Err(NoCameraMode::None),
                "{other:?}"
            );
        }
    }

    /// A publication of one filter's sky, a typical dark level and one
    /// target's.
    fn sky() -> ExposureModel {
        let mode = serde_json::json!({
            "unique_id": "cam-1", "filter": "Ha", "readout_mode": "High Gain Mode 16BIT",
            "gain": 56, "offset": 30, "binning": "1x1"
        });
        let mut typical = mode.clone();
        typical["rate_e_per_s"] = serde_json::json!(0.017);
        typical["targets"] = serde_json::json!(6);
        let mut own = mode;
        own["target"] = serde_json::json!("vdb-34");
        own["rate_e_per_s"] = serde_json::json!(0.028);
        own["frames"] = serde_json::json!(41);
        serde_json::from_value(serde_json::json!({
            "fitted_at": NOON,
            "sky_filters": [{
                "unique_id": "cam-1", "filter": "Ha", "scale_e_per_s_per_nl": 0.0002,
                "extinction_mag_per_airmass": 0.061, "airmass_term": 0.37,
                "frames": 380, "moonlit_frames": 189, "fitted_at": NOON
            }],
            "typical_dark_levels": [typical],
            "target_dark_levels": [own]
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn the_sky_of_a_camera_is_found_whatever_its_driver_version() {
        let dir = tempfile::tempdir().unwrap();
        let published = PublishedExposureModel::load(dir.path());
        published.publish(sky(), at(NOON)).await.unwrap();
        let key = mode("cam-1", "0.1.0").key();
        let any = camera(Some("cam-1"), Some("9.9.9"));
        let filter = published.sky_filter(&any, Some("Ha")).unwrap();
        assert_eq!(filter.frames, 380);
        assert_eq!(published.sky_filter(&any, Some("OIII")), None);
        let level = |target| {
            let found = published.dark_level(&any, Some(target), Some("Ha"), &key);
            found.map(|found| found.level)
        };
        assert_eq!(level("vdb-34").unwrap().rate.get(), 0.028);
        assert_eq!(level("m31").unwrap().rate.get(), 0.017);
        assert_eq!(
            published
                .dark_level(&any, None, Some("Ha"), &key)
                .map(|found| found.level),
            level("m31")
        );
    }

    /// A publication of the highlight of each of `targets` in L.
    fn highlights(targets: &[(&str, f64)]) -> ExposureModel {
        let mut document = model(NOON, Vec::new());
        document.target_highlights = targets
            .iter()
            .map(|(target, peak)| {
                serde_json::from_value(serde_json::json!({
                    "unique_id": "cam-1", "target": target, "filter": "L",
                    "readout_mode": "PhotoGraphic DSO 16BIT", "gain": 30, "offset": 30,
                    "binning": "1x1", "peak_e_per_s": peak, "basis": "catalogue"
                }))
                .unwrap()
            })
            .collect();
        document
    }

    #[tokio::test]
    async fn a_panel_without_a_highlight_of_its_own_has_its_mosaics() {
        let dir = tempfile::tempdir().unwrap();
        let published = PublishedExposureModel::load(dir.path());
        let key = mode("cam-1", "0.1.0").key();
        let own = |peak: f64| Some((true, peak));
        let of_the_mosaic = |peak: f64| Some((false, peak));
        let peak = |unique_id: Option<&str>, target: &str| {
            let target = TargetSlug::new(target).unwrap();
            published
                .highlight(&camera(unique_id, None), &target, Some("L"), &key)
                .map(|highlight| match highlight {
                    PublishedHighlight::Own(entry) => (true, entry.peak_e_per_s.get()),
                    PublishedHighlight::OfTheMosaic(entry) => (false, entry.peak_e_per_s.get()),
                })
        };
        assert_eq!(peak(Some("cam-1"), "m31"), None);
        published
            .publish(highlights(&[("m31", 190.0), ("m31--p2", 129.0)]), at(NOON))
            .await
            .unwrap();
        assert_eq!(peak(Some("cam-1"), "m31"), own(190.0));
        assert_eq!(peak(Some("cam-1"), "m31--p1"), of_the_mosaic(190.0));
        assert_eq!(peak(Some("cam-1"), "m31--p2"), own(129.0));
        assert_eq!(peak(Some("cam-1"), "m33"), None);
        assert_eq!(peak(Some("cam-2"), "m31"), None);
        assert_eq!(peak(None, "m31"), None);
    }

    #[tokio::test]
    async fn another_or_unread_camera_and_no_publication_have_no_sky() {
        let dir = tempfile::tempdir().unwrap();
        let published = PublishedExposureModel::load(dir.path());
        let key = mode("cam-1", "0.1.0").key();
        let known = camera(Some("cam-1"), None);
        assert_eq!(published.sky_filter(&known, Some("Ha")), None);
        assert_eq!(
            published.dark_level(&known, Some("vdb-34"), Some("Ha"), &key),
            None
        );
        published.publish(sky(), at(NOON)).await.unwrap();
        for other in [camera(Some("cam-2"), None), camera(None, None)] {
            assert_eq!(published.sky_filter(&other, Some("Ha")), None);
            assert_eq!(
                published.dark_level(&other, Some("vdb-34"), Some("Ha"), &key),
                None
            );
        }
    }

    /// A frame of `cam-1` in [`mode`]'s settings.
    fn frame() -> ExposureDocument {
        ExposureDocument {
            camera_unique_id: Some("cam-1".to_owned()),
            camera_driver_version: Some("0.1.0".to_owned()),
            readout_mode_name: Some("High Gain Mode 16BIT".to_owned()),
            gain: Some(56),
            offset: Some(30),
            binning: Some(rp_vocabulary::Binning { x: 1, y: 1 }),
            ..ExposureDocument::default()
        }
    }

    #[tokio::test]
    async fn a_frame_s_usable_well_ends_above_the_bias_by_its_electrons() {
        let dir = tempfile::tempdir().unwrap();
        let published = holding(dir.path(), vec![mode("cam-1", "0.1.0")]).await;
        let level = published.usable_well_level(&frame()).unwrap();
        // 500 ADU of bias, and 20,000 e- at 0.5 e- per ADU.
        assert!((level.get() - 40_500.0).abs() < 1e-9, "{level:?}");
    }

    #[tokio::test]
    async fn a_frame_no_entry_applies_to_has_no_usable_well_level() {
        let dir = tempfile::tempdir().unwrap();
        let published = holding(dir.path(), vec![mode("cam-1", "0.1.0")]).await;
        let other_gain = ExposureDocument {
            gain: Some(0),
            ..frame()
        };
        let other_driver = ExposureDocument {
            camera_driver_version: Some("0.2.0".to_owned()),
            ..frame()
        };
        let unnamed_camera = ExposureDocument {
            camera_unique_id: None,
            ..frame()
        };
        let no_binning = ExposureDocument {
            binning: None,
            ..frame()
        };
        for document in [other_gain, other_driver, unnamed_camera, no_binning] {
            assert_eq!(published.usable_well_level(&document), None, "{document:?}");
        }
    }

    #[tokio::test]
    async fn a_driver_version_rp_could_not_read_is_not_another() {
        let dir = tempfile::tempdir().unwrap();
        let entry = mode("cam-1", "0.1.0");
        let published = holding(dir.path(), vec![entry.clone()]).await;
        let unread = camera(Some("cam-1"), None);
        assert_eq!(published.camera_mode(&unread, &settings()), Ok(entry));
    }

    #[tokio::test]
    async fn a_publication_survives_loading_again() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("not-there-yet");
        holding(&data, vec![mode("cam-1", "0.1.0")]).await;
        assert_eq!(
            *PublishedExposureModel::load(&data).current().unwrap(),
            model(NOON, vec![mode("cam-1", "0.1.0")])
        );
    }

    #[tokio::test]
    async fn a_file_that_cannot_be_used_counts_as_nothing_and_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        for body in ["not json", r#"{ "camera_modes": [] }"#] {
            std::fs::write(dir.path().join(FILE_NAME), body).unwrap();
            assert!(PublishedExposureModel::load(dir.path()).current().is_none());
        }
        let published = holding(dir.path(), Vec::new()).await;
        assert_eq!(published.current().unwrap().fitted_at, at(NOON));
    }

    #[tokio::test]
    async fn an_older_publication_is_refused_and_the_same_one_is_taken_again() {
        let dir = tempfile::tempdir().unwrap();
        let published = holding(dir.path(), vec![mode("cam-1", "0.1.0")]).await;
        let older = model("2026-12-28T11:59:59Z", Vec::new());
        let err = published.publish(older, at(LATER)).await.unwrap_err();
        assert!(
            err.to_string().contains("is older than the stored one"),
            "{err}"
        );
        assert_eq!(published.current().unwrap().camera_modes.len(), 1);
        published
            .publish(model(NOON, Vec::new()), at(LATER))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_publication_more_than_five_minutes_ahead_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let published = PublishedExposureModel::load(dir.path());
        published
            .publish(model("2026-12-28T12:05:00Z", Vec::new()), at(NOON))
            .await
            .unwrap();
        let err = published
            .publish(model("2026-12-28T12:05:01Z", Vec::new()), at(NOON))
            .await
            .unwrap_err();
        assert!(matches!(err, PublishError::FromTheFuture { .. }), "{err}");
    }

    #[tokio::test]
    async fn a_document_that_repeats_an_entry_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let published = PublishedExposureModel::load(dir.path());
        let twice = vec![mode("cam-1", "0.1.0"), mode("cam-1", "0.2.0")];
        let err = published
            .publish(model(NOON, twice), at(NOON))
            .await
            .unwrap_err();
        assert!(matches!(err, PublishError::Invalid(_)), "{err}");
        assert!(published.current().is_none());
    }

    /// The data directory is a file, so nothing can be written under it.
    #[tokio::test]
    async fn a_publication_that_cannot_be_written_is_not_used() {
        let dir = tempfile::tempdir().unwrap();
        let blocked = dir.path().join("a-file");
        std::fs::write(&blocked, "").unwrap();
        let published = PublishedExposureModel::load(&blocked);
        let err = published
            .publish(model(NOON, Vec::new()), at(NOON))
            .await
            .unwrap_err();
        assert!(err.to_string().starts_with("cannot write"), "{err}");
        assert!(published.current().is_none());
    }
}
