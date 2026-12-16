//! The dark library: the master darks a client sends, kept in `darks/` in
//! the state directory, and the master that serves a loop.
//!
//! Each master is a file of its own, written whole through a temporary
//! file that then takes its name. It holds the master's record, its
//! defects and its pixels: the record and the defects are read when the
//! service starts, and the pixels when a loop that the master serves
//! starts, so the guider holds one master's pixels at a time. A file the
//! guider cannot read when it starts is set aside, and the library goes on
//! without that master (docs/services/guider.md § Darks,
//! § `PUT /api/v1/darks/{exposure}`).

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use ndarray::Array2;
use parking_lot::Mutex;
use rp_guiding::{Dark, SensorType};
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::config::MaxDefectFraction;

/// The library's directory in the state directory.
const DIR: &str = "darks";

/// The extension of a master's file.
const EXTENSION: &str = "dark";

/// What a master's file starts with.
const MAGIC: &[u8; 8] = b"RPDARK01";

/// The fewest darks a master is the mean of.
pub const MIN_FRAMES: u32 = 3;

/// The largest body `PUT /api/v1/darks/{exposure}` reads.
pub const MAX_BODY_BYTES: usize = 128 * 1024 * 1024;

/// A sensor type a master is taken with, as the API names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SensorName {
    Monochrome,
    Rggb,
}

impl SensorName {
    const fn sensor(self) -> SensorType {
        match self {
            Self::Monochrome => SensorType::Monochrome,
            Self::Rggb => SensorType::Rggb,
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Monochrome => "monochrome",
            Self::Rggb => "rggb",
        }
    }
}

/// What a master was taken with, as its record says it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TakenWith {
    pub unique_id: String,
    /// `CameraXSize` and `CameraYSize`.
    pub width: u32,
    pub height: u32,
    pub sensor_type: SensorName,
    /// The binning the guider reads the camera at.
    pub binning: u8,
    pub gain: Option<i32>,
    pub offset: Option<i32>,
    /// The index into `ReadoutModes`.
    pub readout_mode: Option<usize>,
}

impl TakenWith {
    /// The dimensions of the master's pixels: the sensor at the binning,
    /// rounded down, as `(rows, columns)`.
    fn dim(&self) -> (usize, usize) {
        let bin = u32::from(self.binning.max(1));
        let pixels =
            |len: u32| usize::try_from(len.checked_div(bin).unwrap_or(0)).unwrap_or(usize::MAX);
        (pixels(self.height), pixels(self.width))
    }
}

/// A master's record on the wire and in its file, as a client sends it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordBody {
    pub exposure: String,
    pub made_at: String,
    pub frames: u32,
    pub noise_adu: f64,
    pub camera: TakenWith,
    pub documents: Vec<String>,
}

/// A master's record.
#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    pub exposure: Duration,
    pub made_at: SystemTime,
    pub frames: u32,
    pub noise_adu: f64,
    pub camera: TakenWith,
    pub documents: Vec<String>,
}

impl Record {
    /// The record `body` describes, checked against the shape the API
    /// takes.
    ///
    /// # Errors
    ///
    /// A message naming the field that does not have that shape.
    pub fn from_body(body: RecordBody) -> Result<Self, String> {
        let exposure = humantime::parse_duration(&body.exposure)
            .map_err(|e| format!("the exposure {:?}: {e}", body.exposure))?;
        let made_at = humantime::parse_rfc3339(&body.made_at)
            .map_err(|e| format!("made_at {:?}: {e}", body.made_at))?;
        if body.frames < MIN_FRAMES {
            return Err(format!(
                "frames is {}, and a master is the mean of at least {MIN_FRAMES}",
                body.frames
            ));
        }
        if !(body.noise_adu.is_finite() && body.noise_adu > 0.0) {
            return Err(format!(
                "noise_adu is {}, and must be a positive number",
                body.noise_adu
            ));
        }
        if body.camera.binning == 0 {
            return Err("camera.binning is 0, and must be at least 1".to_owned());
        }
        Ok(Self {
            exposure,
            made_at,
            frames: body.frames,
            noise_adu: body.noise_adu,
            camera: body.camera,
            documents: body.documents,
        })
    }

    /// The record as the API answers it.
    #[must_use]
    pub fn body(&self) -> RecordBody {
        RecordBody {
            exposure: exposure_text(self.exposure),
            made_at: humantime::format_rfc3339_seconds(self.made_at).to_string(),
            frames: self.frames,
            noise_adu: self.noise_adu,
            camera: self.camera.clone(),
            documents: self.documents.clone(),
        }
    }
}

/// An exposure as the API writes it.
#[must_use]
pub fn exposure_text(exposure: Duration) -> String {
    humantime::format_duration(exposure).to_string()
}

/// A master's record as the library lists it: the record, and the number
/// of its defects.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Listed {
    #[serde(flatten)]
    pub record: RecordBody,
    pub defects: usize,
}

/// A master's record with its defects, each `[x, y]` of the measured
/// frame in row-major order.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Detail {
    #[serde(flatten)]
    pub record: RecordBody,
    pub defects: usize,
    pub defect_pixels: Vec<[usize; 2]>,
}

/// The master the running loop takes from its frames, as `stats` reports
/// it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InUse {
    pub exposure: String,
    pub made_at: String,
    pub defects: usize,
}

/// Why a master was not stored.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum StoreError {
    /// Its defects hold more of the measured frame's pixels than
    /// `darks.max_defect_fraction` allows.
    #[error(
        "the master's defect map holds {defects} pixels, {percent:.2} % of the frame's, more than \
         darks.max_defect_fraction ({limit}) allows: frames that were not dark, or a camera too \
         warm for the limit"
    )]
    TooManyDefects {
        defects: usize,
        percent: f64,
        limit: f64,
    },
    /// Its file could not be written.
    #[error("{0}")]
    Write(String),
}

/// What the guider found of its camera when it left `idle`, against which
/// a master serves or not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CameraNow {
    pub exposure: Duration,
    pub unique_id: Option<String>,
    pub width: u32,
    pub height: u32,
    pub sensor_type: SensorName,
    pub binning: u8,
    pub gain: Option<i32>,
    pub offset: Option<i32>,
    pub readout_mode: Option<usize>,
}

/// The first value in which a master differs from the camera, as a
/// message; `None` when it serves the camera.
#[must_use]
pub fn differs(record: &Record, camera: &CameraNow) -> Option<String> {
    let taken = &record.camera;
    let optional = |value: Option<i64>| value.map_or_else(|| "none".to_owned(), |v| v.to_string());
    let index = |value: Option<usize>| value.and_then(|v| i64::try_from(v).ok());
    let checks: [(&str, String, String); 8] = [
        (
            "exposure",
            exposure_text(record.exposure),
            exposure_text(camera.exposure),
        ),
        (
            "UniqueID",
            taken.unique_id.clone(),
            camera
                .unique_id
                .clone()
                .unwrap_or_else(|| "none".to_owned()),
        ),
        (
            "sensor size",
            format!("{} × {}", taken.width, taken.height),
            format!("{} × {}", camera.width, camera.height),
        ),
        (
            "sensor type",
            taken.sensor_type.as_str().to_owned(),
            camera.sensor_type.as_str().to_owned(),
        ),
        (
            "binning",
            taken.binning.to_string(),
            camera.binning.to_string(),
        ),
        (
            "gain",
            optional(taken.gain.map(i64::from)),
            optional(camera.gain.map(i64::from)),
        ),
        (
            "offset",
            optional(taken.offset.map(i64::from)),
            optional(camera.offset.map(i64::from)),
        ),
        (
            "readout mode",
            optional(index(taken.readout_mode)),
            optional(index(camera.readout_mode)),
        ),
    ];
    checks
        .into_iter()
        .find(|(_, master, now)| master != now)
        .map(|(what, master, now)| {
            format!("the master's {what} is {master}, and the camera's {now}")
        })
}

/// The master that serves a loop.
#[derive(Debug, Clone)]
pub struct Serving {
    pub dark: Arc<Dark>,
    pub in_use: InUse,
}

/// One master of the library, without its pixels.
#[derive(Debug, Clone)]
struct Entry {
    record: Record,
    /// `(row, column)` of the measured frame, in row-major order.
    defects: Arc<[(usize, usize)]>,
    file: PathBuf,
}

/// What a master's file holds before its pixels.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileHeader {
    record: RecordBody,
    /// `[x, y]` of the measured frame.
    defects: Vec<[usize; 2]>,
}

/// The dark library.
#[derive(Debug)]
pub struct DarkLibrary {
    dir: PathBuf,
    entries: Mutex<BTreeMap<Duration, Entry>>,
    /// Held by a store or a clear while it writes, so that two never
    /// write at once.
    writing: Mutex<()>,
}

impl DarkLibrary {
    /// The library of the state directory `state_dir`: the masters its
    /// `darks/` holds, each file the guider cannot read set aside first.
    #[must_use]
    pub fn open(state_dir: &Path) -> Self {
        let dir = state_dir.join(DIR);
        let mut entries = BTreeMap::new();
        match std::fs::read_dir(&dir) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => warn!(
                dir = %dir.display(),
                %error,
                "the dark library could not be read; it starts empty"
            ),
            Ok(listing) => {
                let mut files: Vec<PathBuf> = listing
                    .filter_map(|entry| entry.ok().map(|entry| entry.path()))
                    .filter(|path| path.extension().is_some_and(|ext| ext == EXTENSION))
                    .collect();
                files.sort();
                for file in files {
                    match read_header(&file) {
                        Ok((record, defects)) if !entries.contains_key(&record.exposure) => {
                            debug!(file = %file.display(), "master dark read");
                            entries.insert(
                                record.exposure,
                                Entry {
                                    record,
                                    defects: defects.into(),
                                    file,
                                },
                            );
                        }
                        Ok((record, _)) => warn!(
                            file = %file.display(),
                            exposure = %exposure_text(record.exposure),
                            "a second master of the same exposure is left out of the library"
                        ),
                        Err(why) => set_aside(&file, &why),
                    }
                }
            }
        }
        Self {
            dir,
            entries: Mutex::new(entries),
            writing: Mutex::new(()),
        }
    }

    /// Every master's record, shortest exposure first.
    #[must_use]
    pub fn list(&self) -> Vec<Listed> {
        self.entries
            .lock()
            .values()
            .map(|entry| Listed {
                record: entry.record.body(),
                defects: entry.defects.len(),
            })
            .collect()
    }

    /// The master of `exposure`'s record and its defects.
    #[must_use]
    pub fn detail(&self, exposure: Duration) -> Option<Detail> {
        let entry = self.entries.lock().get(&exposure).cloned()?;
        Some(Detail {
            record: entry.record.body(),
            defects: entry.defects.len(),
            defect_pixels: entry.defects.iter().map(|&(row, col)| [col, row]).collect(),
        })
    }

    /// Map the defects of `pixels`, the master `record` describes, and
    /// keep it in place of the library's master of its exposure. Blocks:
    /// the map reads every pixel, and the file is written whole.
    ///
    /// # Errors
    ///
    /// [`StoreError::TooManyDefects`] for a map of more than `limit` of
    /// the frame's pixels, and [`StoreError::Write`] when the file cannot
    /// be written. The library then keeps what it held.
    pub fn store(
        &self,
        record: Record,
        pixels: Array2<i32>,
        limit: MaxDefectFraction,
    ) -> Result<Listed, StoreError> {
        let dark = Dark::new(pixels, record.camera.sensor_type.sensor(), record.noise_adu);
        let fraction = dark.defect_fraction();
        let defects = dark.defects().len();
        debug!(
            exposure = %exposure_text(record.exposure),
            defects,
            fraction,
            "master dark mapped"
        );
        if fraction > limit.get() {
            return Err(StoreError::TooManyDefects {
                defects,
                percent: fraction * 100.0,
                limit: limit.get(),
            });
        }
        let _writing = self.writing.lock();
        let file = self.dir.join(file_name(record.exposure));
        write_file(&self.dir, &file, &record, &dark).map_err(StoreError::Write)?;
        let listed = Listed {
            record: record.body(),
            defects,
        };
        info!(
            exposure = %listed.record.exposure,
            defects,
            "master dark stored"
        );
        self.entries.lock().insert(
            record.exposure,
            Entry {
                record,
                defects: dark.defects().into(),
                file,
            },
        );
        Ok(listed)
    }

    /// Empty the library.
    ///
    /// # Errors
    ///
    /// A message naming each file that could not be removed; the library
    /// keeps the masters of those.
    pub fn clear(&self) -> Result<(), String> {
        let _writing = self.writing.lock();
        let files: Vec<(Duration, PathBuf)> = self
            .entries
            .lock()
            .iter()
            .map(|(exposure, entry)| (*exposure, entry.file.clone()))
            .collect();
        let mut failures = Vec::new();
        for (exposure, file) in files {
            match std::fs::remove_file(&file) {
                Ok(()) => {
                    self.entries.lock().remove(&exposure);
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    self.entries.lock().remove(&exposure);
                }
                Err(error) => failures.push(format!("removing {} failed: {error}", file.display())),
            }
        }
        if failures.is_empty() {
            info!("dark library cleared");
            Ok(())
        } else {
            Err(failures.join("; "))
        }
    }

    /// The master that serves a loop started on `camera`, with its pixels
    /// read from its file; `None` when none does. Logs why the master of
    /// the loop's exposure does not serve. Blocks: the pixels are read
    /// from disk.
    #[must_use]
    pub fn serving(&self, camera: &CameraNow) -> Option<Serving> {
        let entry = self.entries.lock().get(&camera.exposure).cloned();
        let Some(entry) = entry else {
            debug!(
                exposure = %exposure_text(camera.exposure),
                "the dark library holds no master of the loop's exposure"
            );
            return None;
        };
        if let Some(why) = differs(&entry.record, camera) {
            info!(%why, "the master dark of the loop's exposure does not serve its frames");
            return None;
        }
        let (record, dark) = match read_file(&entry.file) {
            Ok(read) => read,
            Err(why) => {
                warn!(file = %entry.file.display(), %why, "the master dark could not be read; the loop takes no dark");
                return None;
            }
        };
        // A master stored since the entry was read replaced its file:
        // the file's own record says whether it serves.
        if let Some(why) = differs(&record, camera) {
            info!(%why, "the master dark of the loop's exposure does not serve its frames");
            return None;
        }
        let in_use = InUse {
            exposure: exposure_text(record.exposure),
            made_at: humantime::format_rfc3339_seconds(record.made_at).to_string(),
            defects: dark.defects().len(),
        };
        info!(
            exposure = %in_use.exposure,
            defects = in_use.defects,
            "the loop takes the master dark of its exposure from its frames"
        );
        Some(Serving {
            dark: Arc::new(dark),
            in_use,
        })
    }
}

/// The file name of the master of `exposure`.
fn file_name(exposure: Duration) -> String {
    format!("{}.{EXTENSION}", exposure_text(exposure).replace(' ', ""))
}

/// Write the master `record` describes, `dark`, to `file` whole: staged
/// and synced beside it, then renamed into place, so a crash or power cut
/// leaves no partial master under the file's name.
fn write_file(dir: &Path, file: &Path, record: &Record, dark: &Dark) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("creating {} failed: {e}", dir.display()))?;
    let header = FileHeader {
        record: record.body(),
        defects: dark
            .defects()
            .iter()
            .map(|&(row, col)| [col, row])
            .collect(),
    };
    let header = serde_json::to_vec(&header)
        .map_err(|e| format!("encoding the master's record failed: {e}"))?;
    let pixels = dark.pixels();
    let header_len = u64::try_from(header.len()).unwrap_or(u64::MAX);
    let mut bytes = Vec::with_capacity(
        MAGIC
            .len()
            .saturating_add(8)
            .saturating_add(header.len())
            .saturating_add(pixels.len().saturating_mul(4)),
    );
    bytes.extend_from_slice(MAGIC);
    bytes.extend_from_slice(&header_len.to_le_bytes());
    bytes.extend_from_slice(&header);
    for value in &pixels {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    rusty_photon_atomic_file::write(file, &bytes)
        .map_err(|e| format!("writing {} failed: {e}", file.display()))?;
    debug!(file = %file.display(), "master dark written");
    Ok(())
}

/// Read a master's file up to its pixels: its record, its defects and the
/// length its pixels take, checked against the file's.
fn read_header(file: &Path) -> Result<(Record, Vec<(usize, usize)>), String> {
    let mut reader = BufReader::new(File::open(file).map_err(|e| e.to_string())?);
    let Header {
        record,
        defects,
        start,
    } = header_of(&mut reader)?;
    let (rows, cols) = record.camera.dim();
    let pixels = u64::try_from(rows.saturating_mul(cols).saturating_mul(4)).unwrap_or(u64::MAX);
    let expected = start.saturating_add(pixels);
    let len = std::fs::metadata(file).map_err(|e| e.to_string())?.len();
    if len != expected {
        return Err(format!(
            "the file holds {len} bytes, and its record calls for {expected}"
        ));
    }
    Ok((record, defects))
}

/// Read a master's whole file: its record, and the master with its
/// defects.
fn read_file(file: &Path) -> Result<(Record, Dark), String> {
    let mut reader = BufReader::new(File::open(file).map_err(|e| e.to_string())?);
    let Header {
        record, defects, ..
    } = header_of(&mut reader)?;
    let (rows, cols) = record.camera.dim();
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    let expected = rows.saturating_mul(cols).saturating_mul(4);
    if bytes.len() != expected {
        return Err(format!(
            "the pixels take {} bytes, and the record calls for {expected}",
            bytes.len()
        ));
    }
    let values: Vec<i32> = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|word| i32::from_le_bytes(*word))
        .collect();
    let pixels = Array2::from_shape_vec((rows, cols), values).map_err(|e| e.to_string())?;
    let dark = Dark::with_defects(pixels, record.camera.sensor_type.sensor(), defects);
    Ok((record, dark))
}

/// What a master's file holds before its pixels.
struct Header {
    record: Record,
    /// `(row, column)` of the measured frame.
    defects: Vec<(usize, usize)>,
    /// Where the pixels start.
    start: u64,
}

/// The record and the defects at the start of a master's file, and where
/// its pixels start.
fn header_of(reader: &mut impl Read) -> Result<Header, String> {
    let mut magic = [0_u8; 8];
    reader
        .read_exact(&mut magic)
        .map_err(|e| format!("the file ends before its header: {e}"))?;
    if &magic != MAGIC {
        return Err("the file is no master dark".to_owned());
    }
    let mut len = [0_u8; 8];
    reader
        .read_exact(&mut len)
        .map_err(|e| format!("the file ends before its header: {e}"))?;
    let len = usize::try_from(u64::from_le_bytes(len)).map_err(|e| e.to_string())?;
    if len > MAX_BODY_BYTES {
        return Err(format!("the header claims {len} bytes"));
    }
    let mut header = vec![0_u8; len];
    reader
        .read_exact(&mut header)
        .map_err(|e| format!("the file ends inside its header: {e}"))?;
    let start = MAGIC.len().saturating_add(8).saturating_add(header.len());
    let header: FileHeader = serde_json::from_slice(&header).map_err(|e| e.to_string())?;
    let record = Record::from_body(header.record)?;
    let defects = header.defects.into_iter().map(|[x, y]| (y, x)).collect();
    Ok(Header {
        record,
        defects,
        start: u64::try_from(start).unwrap_or(u64::MAX),
    })
}

/// Set the unreadable master's file at `file` aside under a name of its
/// own.
fn set_aside(file: &Path, why: &str) {
    let stamp = humantime::format_rfc3339_seconds(SystemTime::now())
        .to_string()
        .replace(['-', ':'], "");
    let name = file
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    let aside = file.with_file_name(format!("{name}.unreadable-{stamp}"));
    match std::fs::rename(file, &aside) {
        Ok(()) => info!(
            file = %file.display(),
            aside = %aside.display(),
            %why,
            "a master dark could not be read; set aside, and the library goes on without it"
        ),
        Err(error) => warn!(
            file = %file.display(),
            %why,
            %error,
            "a master dark could not be read nor set aside; the library goes on without it"
        ),
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn taken() -> TakenWith {
        TakenWith {
            unique_id: "cam".to_owned(),
            width: 64,
            height: 48,
            sensor_type: SensorName::Monochrome,
            binning: 2,
            gain: Some(30),
            offset: None,
            readout_mode: Some(0),
        }
    }

    fn body() -> RecordBody {
        RecordBody {
            exposure: "2s".to_owned(),
            made_at: "2026-12-02T01:02:03Z".to_owned(),
            frames: 5,
            noise_adu: 3.0,
            camera: taken(),
            documents: vec!["doc-1".to_owned()],
        }
    }

    fn record() -> Record {
        Record::from_body(body()).unwrap()
    }

    /// The default `darks.max_defect_fraction`.
    fn limit() -> MaxDefectFraction {
        crate::config::DarksConfig::default().max_defect_fraction
    }

    fn limit_of(fraction: f64) -> MaxDefectFraction {
        MaxDefectFraction::try_from(fraction).unwrap()
    }

    /// A 32 × 24 master, the camera's at binning 2, at 500 ADU with a
    /// hot pixel at x 10, y 5.
    fn pixels() -> Array2<i32> {
        let mut pixels = Array2::from_shape_fn((24, 32), |(row, col)| {
            500 + i32::try_from((row * 7 + col * 3) % 5).unwrap() - 2
        });
        pixels[[5, 10]] = 2_000;
        pixels
    }

    fn now(record: &Record) -> CameraNow {
        let taken = &record.camera;
        CameraNow {
            exposure: record.exposure,
            unique_id: Some(taken.unique_id.clone()),
            width: taken.width,
            height: taken.height,
            sensor_type: taken.sensor_type,
            binning: taken.binning,
            gain: taken.gain,
            offset: taken.offset,
            readout_mode: taken.readout_mode,
        }
    }

    #[test]
    fn a_record_reads_back_as_it_was_sent() {
        assert_eq!(record().body(), body());
    }

    #[test]
    fn a_record_that_does_not_have_the_shape_of_the_api_is_refused() {
        let refused = |edit: fn(&mut RecordBody), naming: &str| {
            let mut body = body();
            edit(&mut body);
            let error = Record::from_body(body).unwrap_err();
            assert!(error.contains(naming), "{error}");
        };
        refused(|body| body.exposure = "soon".to_owned(), "exposure");
        refused(|body| body.made_at = "yesterday".to_owned(), "made_at");
        refused(|body| body.frames = 2, "frames");
        refused(|body| body.noise_adu = 0.0, "noise_adu");
        refused(|body| body.noise_adu = f64::NAN, "noise_adu");
        refused(|body| body.camera.binning = 0, "binning");
    }

    #[test]
    fn a_master_serves_a_camera_that_matches_it_in_everything() {
        let record = record();
        assert_eq!(differs(&record, &now(&record)), None);
    }

    #[test]
    fn the_first_value_a_master_differs_in_is_named() {
        let record = record();
        let differ = |edit: fn(&mut CameraNow)| {
            let mut camera = now(&record);
            edit(&mut camera);
            differs(&record, &camera).unwrap()
        };
        assert_eq!(
            differ(|camera| camera.exposure = Duration::from_secs(1)),
            "the master's exposure is 2s, and the camera's 1s"
        );
        assert_eq!(
            differ(|camera| camera.unique_id = None),
            "the master's UniqueID is cam, and the camera's none"
        );
        assert_eq!(
            differ(|camera| camera.width = 65),
            "the master's sensor size is 64 × 48, and the camera's 65 × 48"
        );
        assert_eq!(
            differ(|camera| camera.sensor_type = SensorName::Rggb),
            "the master's sensor type is monochrome, and the camera's rggb"
        );
        assert_eq!(
            differ(|camera| camera.binning = 1),
            "the master's binning is 2, and the camera's 1"
        );
        assert_eq!(
            differ(|camera| camera.gain = None),
            "the master's gain is 30, and the camera's none"
        );
        assert_eq!(
            differ(|camera| camera.offset = Some(10)),
            "the master's offset is none, and the camera's 10"
        );
        assert_eq!(
            differ(|camera| camera.readout_mode = Some(1)),
            "the master's readout mode is 0, and the camera's 1"
        );
        assert_eq!(
            differ(|camera| {
                camera.gain = Some(1);
                camera.binning = 1;
            }),
            "the master's binning is 2, and the camera's 1"
        );
    }

    #[test]
    fn a_stored_master_is_listed_with_its_defects_and_detailed_with_each() {
        let dir = tempfile::tempdir().unwrap();
        let library = DarkLibrary::open(dir.path());
        let listed = library.store(record(), pixels(), limit()).unwrap();
        assert_eq!(listed.defects, 1);
        assert_eq!(library.list(), [listed]);
        let detail = library.detail(Duration::from_secs(2)).unwrap();
        assert_eq!(detail.defect_pixels, [[10, 5]]);
        assert!(library.detail(Duration::from_secs(1)).is_none());
    }

    #[test]
    fn a_new_master_of_an_exposure_replaces_the_old_one() {
        let dir = tempfile::tempdir().unwrap();
        let library = DarkLibrary::open(dir.path());
        library.store(record(), pixels(), limit()).unwrap();
        let mut newer = record();
        newer.made_at = humantime::parse_rfc3339("2026-12-03T00:00:00Z").unwrap();
        library.store(newer.clone(), pixels(), limit()).unwrap();
        let listed = library.list();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].record, newer.body());
    }

    #[test]
    fn the_library_reads_back_its_masters_with_their_pixels() {
        let dir = tempfile::tempdir().unwrap();
        DarkLibrary::open(dir.path())
            .store(record(), pixels(), limit())
            .unwrap();
        let library = DarkLibrary::open(dir.path());
        assert_eq!(library.list().len(), 1);
        let serving = library.serving(&now(&record())).unwrap();
        assert_eq!(serving.dark.pixels(), pixels());
        assert_eq!(serving.dark.defects(), [(5, 10)]);
        assert_eq!(
            serving.in_use,
            InUse {
                exposure: "2s".to_owned(),
                made_at: "2026-12-02T01:02:03Z".to_owned(),
                defects: 1,
            }
        );
    }

    #[test]
    fn a_master_that_does_not_match_the_camera_serves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let library = DarkLibrary::open(dir.path());
        library.store(record(), pixels(), limit()).unwrap();
        let mut camera = now(&record());
        camera.gain = Some(31);
        assert!(library.serving(&camera).is_none());
        camera.gain = Some(30);
        camera.exposure = Duration::from_secs(3);
        assert!(library.serving(&camera).is_none());
    }

    /// `pixels()` with every 40th pixel 1000 ADU up: 21 defects of 768
    /// pixels, 2.7 % of the frame.
    fn warm() -> Array2<i32> {
        let mut warm = pixels();
        for value in warm.iter_mut().step_by(40) {
            *value += 1_000;
        }
        warm
    }

    #[test]
    fn a_master_with_more_defects_than_the_limit_is_refused_and_the_library_keeps_what_it_held() {
        let dir = tempfile::tempdir().unwrap();
        let library = DarkLibrary::open(dir.path());
        library.store(record(), pixels(), limit()).unwrap();
        let mut other = record();
        other.made_at = humantime::parse_rfc3339("2026-12-03T00:00:00Z").unwrap();
        let error = library.store(other, warm(), limit_of(0.01)).unwrap_err();
        let StoreError::TooManyDefects {
            defects,
            percent,
            limit,
        } = error
        else {
            panic!("{error:?}");
        };
        assert_eq!(defects, 21);
        assert!((percent - 2.734_375).abs() < 1e-9, "{percent}");
        assert!((limit - 0.01).abs() < f64::EPSILON, "{limit}");
        assert_eq!(library.list()[0].record, record().body());
    }

    #[test]
    fn the_refusal_names_the_setting_and_its_value() {
        let error = DarkLibrary::open(tempfile::tempdir().unwrap().path())
            .store(record(), warm(), limit_of(0.01))
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "the master's defect map holds 21 pixels, 2.73 % of the frame's, more than \
             darks.max_defect_fraction (0.01) allows: frames that were not dark, or a camera too \
             warm for the limit"
        );
    }

    #[test]
    fn the_default_limit_stores_a_master_of_2_7_percent() {
        let dir = tempfile::tempdir().unwrap();
        let listed = DarkLibrary::open(dir.path())
            .store(record(), warm(), limit())
            .unwrap();
        assert_eq!(listed.defects, 21);
    }

    #[test]
    fn a_map_that_holds_the_limit_exactly_is_stored() {
        let dir = tempfile::tempdir().unwrap();
        let library = DarkLibrary::open(dir.path());
        let exactly = limit_of(1.0 / 768.0);
        assert_eq!(
            library.store(record(), pixels(), exactly).unwrap().defects,
            1
        );
        let below = limit_of(0.999 / 768.0);
        assert!(matches!(
            library.store(record(), pixels(), below),
            Err(StoreError::TooManyDefects { defects: 1, .. })
        ));
    }

    #[test]
    fn clearing_removes_every_master_and_its_file() {
        let dir = tempfile::tempdir().unwrap();
        let library = DarkLibrary::open(dir.path());
        library.store(record(), pixels(), limit()).unwrap();
        library.clear().unwrap();
        assert_eq!(library.list(), Vec::<Listed>::new());
        assert_eq!(DarkLibrary::open(dir.path()).list(), Vec::<Listed>::new());
    }

    #[test]
    fn a_file_the_guider_cannot_read_is_set_aside() {
        let dir = tempfile::tempdir().unwrap();
        let darks = dir.path().join(DIR);
        std::fs::create_dir_all(&darks).unwrap();
        std::fs::write(darks.join("2s.dark"), b"not a master").unwrap();
        let library = DarkLibrary::open(dir.path());
        assert_eq!(library.list(), Vec::<Listed>::new());
        let names: Vec<String> = std::fs::read_dir(&darks)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names.len(), 1);
        assert!(names[0].starts_with("2s.dark.unreadable-"), "{names:?}");
    }

    #[test]
    fn a_file_cut_short_is_set_aside() {
        let dir = tempfile::tempdir().unwrap();
        DarkLibrary::open(dir.path())
            .store(record(), pixels(), limit())
            .unwrap();
        let file = dir.path().join(DIR).join("2s.dark");
        let bytes = std::fs::read(&file).unwrap();
        std::fs::write(&file, &bytes[..bytes.len() - 4]).unwrap();
        assert_eq!(DarkLibrary::open(dir.path()).list(), Vec::<Listed>::new());
        assert!(!file.exists());
    }

    #[test]
    fn files_that_are_not_masters_are_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let darks = dir.path().join(DIR);
        std::fs::create_dir_all(&darks).unwrap();
        std::fs::write(darks.join("notes.txt"), b"kept").unwrap();
        assert_eq!(DarkLibrary::open(dir.path()).list(), Vec::<Listed>::new());
        assert!(darks.join("notes.txt").exists());
    }

    #[test]
    fn a_master_whose_file_is_gone_serves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let library = DarkLibrary::open(dir.path());
        library.store(record(), pixels(), limit()).unwrap();
        std::fs::remove_file(dir.path().join(DIR).join("2s.dark")).unwrap();
        assert!(library.serving(&now(&record())).is_none());
    }

    #[test]
    fn a_masters_file_is_named_for_its_exposure() {
        assert_eq!(file_name(Duration::from_millis(1_500)), "1s500ms.dark");
        assert_eq!(file_name(Duration::from_secs(2)), "2s.dark");
    }
}
