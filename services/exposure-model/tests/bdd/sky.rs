//! A made sky, and the light frames `rp` would have recorded under it:
//! the exposure documents `list_frames` reads, each beside an empty FITS
//! file.
//!
//! The brightness of the moonlit sky is worked out here from
//! docs/references/moonlight.md's formulas, not by the crate under test.

use std::path::Path;
use std::sync::LazyLock;

use jiff::civil::date;
use jiff::{SignedDuration, Timestamp, ToSpan as _};
use rand::rngs::SmallRng;
use rand::{RngExt as _, SeedableRng as _};
use rp_ephemeris::{Ephemeris as _, ErfarsEphemeris, IcrsCoord, Site};
use serde_json::{json, Value};

/// The site `world.rs` configures `rp` with.
static SITE: LazyLock<Site> = LazyLock::new(|| Site::new(47.6062, -122.3321).expect("a site"));
const EXPOSURE: SignedDuration = SignedDuration::from_mins(5);
/// The end of the camera's range, where a frame's peak stops.
const MAX_ADU: f64 = 65_535.0;
/// The half-flux radius of a frame's stars, in pixels.
const HFR: f64 = 1.4;
/// The scatter of a frame's background.
const NOISE: f64 = 0.03;

/// The camera mode the frames are taken in.
#[derive(Debug, Clone)]
pub struct Mode {
    pub name: String,
    pub gain: i32,
    pub bias_adu: f64,
    pub e_per_adu: f64,
}

/// One target in one filter.
#[derive(Debug, Clone)]
pub struct Field {
    pub target: String,
    pub coord: IcrsCoord,
    pub filter: String,
    /// The dark sky at the zenith, in e⁻/s.
    pub dark: f64,
    /// Whether only frames with the Moon up are taken of it.
    pub moonlit_only: bool,
    /// What its brightest region collects over the sky, in e⁻/s; `None`
    /// for a target `rp` measured no highlight of.
    pub peak: Option<f64>,
}

/// The sky the frames are taken under.
#[derive(Debug, Clone)]
pub struct Sky {
    pub airmass_term: f64,
    pub extinction: f64,
    /// Per filter, the e⁻/s a nanoLambert of moonlit sky adds.
    pub scales: Vec<(String, f64)>,
    pub fields: Vec<Field>,
    /// The brightest region of a target in a filter, in e⁻/s over the sky.
    pub peaks: Vec<(String, String, f64)>,
}

/// Kasten & Young's airmass.
fn airmass(altitude: f64) -> f64 {
    1.0 / (altitude.to_radians().sin() + 0.50572 * (altitude + 6.07995).powf(-1.6364))
}

/// The moonlit sky in nanoLamberts at `altitude`, with the Moon at
/// `moon_altitude`, `separation` away and `phase_angle` from full.
fn moonlit(altitude: f64, moon_altitude: f64, separation: f64, phase_angle: f64, k: f64) -> f64 {
    if moon_altitude <= 0.0 {
        return 0.0;
    }
    let ten = |power: f64| 10_f64.powf(power);
    let magnitude = -12.73 + 0.026 * phase_angle.abs() + 4e-9 * phase_angle.powi(4);
    let scatter =
        ten(5.36) * (1.06 + separation.to_radians().cos().powi(2)) + ten(6.15 - separation / 40.0);
    let zenith_distance = (90.0 - altitude).to_radians();
    let column = (1.0 - 0.96 * zenith_distance.sin().powi(2)).powf(-0.5);
    scatter
        * ten(-0.4 * (magnitude + 16.57))
        * ten(-0.4 * k * airmass(moon_altitude))
        * (1.0 - ten(-0.4 * k * column))
}

impl Sky {
    fn scale(&self, filter: &str) -> f64 {
        self.scales
            .iter()
            .find(|(name, _)| name == filter)
            .map_or_else(|| panic!("no moonlight scale for {filter}"), |(_, s)| *s)
    }

    /// What a pixel collects a second, over a dark level of `dark`.
    pub fn rate(&self, coord: IcrsCoord, filter: &str, dark: f64, at: Timestamp) -> f64 {
        let altitude = altitude(coord, at);
        let moon = ErfarsEphemeris.moon_position(&SITE, at);
        let light = moonlit(
            altitude,
            moon.alt_az.altitude_degrees,
            ErfarsEphemeris.moon_separation(coord, at),
            180.0 - moon.phase_degrees,
            self.extinction,
        );
        dark * (1.0 + self.airmass_term * (airmass(altitude) - 1.0)) + self.scale(filter) * light
    }

    /// Take a frame of each field every hour of January 2026's nights that
    /// it stands 20° or more up, and write the documents under `data_dir`.
    pub fn take_a_month_of_frames(&self, data_dir: &Path, mode: &Mode) {
        let mut rng = SmallRng::seed_from_u64(0x5b1);
        let mut frames = 0_u32;
        let mut start: Timestamp = "2026-01-02T01:00:00Z".parse().expect("a time");
        let end: Timestamp = "2026-02-01T00:00:00Z".parse().expect("a time");
        while start < end {
            for (index, field) in self.fields.iter().enumerate() {
                let started = start + SignedDuration::from_mins(6 * index as i64);
                let middle = started + EXPOSURE / 2;
                let is_dark = ErfarsEphemeris
                    .sun_position(&SITE, middle)
                    .alt_az
                    .altitude_degrees
                    < -18.0;
                if !is_dark || altitude(field.coord, middle) < 20.0 {
                    continue;
                }
                let moon = ErfarsEphemeris.moon_position(&SITE, middle).alt_az;
                if field.moonlit_only && moon.altitude_degrees <= 0.0 {
                    continue;
                }
                let radius = 1.0 - rng.random::<f64>();
                let turn = rng.random::<f64>() * std::f64::consts::TAU;
                let scatter = NOISE * (-2.0 * radius.ln()).sqrt() * turn.cos();
                let mut rate =
                    self.rate(field.coord, &field.filter, field.dark, middle) * scatter.exp();
                frames += 1;
                if frames.is_multiple_of(25) {
                    rate *= 1.6;
                }
                let background = mode.bias_adu + rate * EXPOSURE.as_secs_f64() / mode.e_per_adu;
                let document = document(field, mode, started, background);
                write(data_dir, &field.target, frames, &document);
            }
            start += 1.hour();
        }
    }

    /// Write a frame of `target` in `filter` for each of `numbers`, an hour
    /// apart from `from` on where it stands 30° or more up in the dark,
    /// under a sky `factor` times as bright as the made one.
    pub fn take_later_frames(
        &self,
        data_dir: &Path,
        mode: &Mode,
        (target, filter): (&str, &str),
        numbers: std::ops::Range<u32>,
        from: Timestamp,
        factor: f64,
    ) {
        let field = self.field(target, filter);
        let mut started = from;
        for number in numbers {
            let middle = loop {
                started += SignedDuration::from_hours(1);
                let middle = started + EXPOSURE / 2;
                let sun = ErfarsEphemeris.sun_position(&SITE, middle).alt_az;
                if sun.altitude_degrees < -18.0 && altitude(field.coord, middle) >= 30.0 {
                    break middle;
                }
            };
            let rate = factor * self.rate(field.coord, filter, field.dark, middle);
            let background = mode.bias_adu + rate * EXPOSURE.as_secs_f64() / mode.e_per_adu;
            let document = document(field, mode, started, background);
            write(data_dir, target, number, &document);
        }
    }

    fn field(&self, target: &str, filter: &str) -> &Field {
        self.fields
            .iter()
            .find(|field| field.target == target && field.filter == filter)
            .unwrap_or_else(|| panic!("no field {target} in {filter}"))
    }

    /// Write a document for each of `numbers`, of `target` in `filter`,
    /// taken one after the other on a dark night, each under a sky
    /// `factor` of its place in the row times as bright as the made one.
    pub fn take_a_run(
        &self,
        data_dir: &Path,
        mode: &Mode,
        of: (&str, &str),
        numbers: std::ops::Range<u32>,
        factor: impl Fn(u32) -> f64,
    ) {
        let first = numbers.start;
        for number in numbers {
            let place = number - first;
            self.take_odd_frame(data_dir, mode, of, (place, number), factor(place), |_| {});
        }
    }

    /// Write a document for each of `numbers`, of `target` in `filter`,
    /// taken on a dark night and changed by `change`.
    pub fn take_odd_frames(
        &self,
        data_dir: &Path,
        mode: &Mode,
        of: (&str, &str),
        numbers: std::ops::Range<u32>,
        change: impl Fn(&mut Value),
    ) {
        for (place, number) in (0..).zip(numbers) {
            self.take_odd_frame(data_dir, mode, of, (place, number), 1.0, &change);
        }
    }

    fn take_odd_frame(
        &self,
        data_dir: &Path,
        mode: &Mode,
        (target, filter): (&str, &str),
        (place, number): (u32, u32),
        factor: f64,
        change: impl Fn(&mut Value),
    ) {
        let field = self.field(target, filter);
        let night: Timestamp = "2026-01-18T03:30:00Z".parse().expect("a time");
        let started = night + EXPOSURE * i32::try_from(place).expect("a short run");
        let middle = started + EXPOSURE / 2;
        let rate = factor * self.rate(field.coord, filter, field.dark, middle);
        let background = mode.bias_adu + rate * EXPOSURE.as_secs_f64() / mode.e_per_adu;
        let mut document = document(field, mode, started, background);
        change(&mut document);
        write(data_dir, target, number, &document);
    }
}

fn altitude(coord: IcrsCoord, at: Timestamp) -> f64 {
    ErfarsEphemeris
        .alt_az(&SITE, coord, at)
        .expect("the ephemeris places a target")
        .altitude_degrees
}

fn document(field: &Field, mode: &Mode, started: Timestamp, background: f64) -> Value {
    let highlight = field.peak.map(|peak| {
        let level = background + peak * EXPOSURE.as_secs_f64() / mode.e_per_adu;
        json!({
            "peak_adu": level.min(MAX_ADU), "clip_level_adu": MAX_ADU,
            "footprint_pixels": 40_000_000, "star_radius_px": 1.4
        })
    });
    json!({
        "frame_type": "Light", "train_id": "main", "camera_id": "main-cam",
        "exposure_started_at": started, "captured_at": started + EXPOSURE,
        "duration": "5m", "binning": "1x1", "width": 9576, "height": 6384,
        "filter": field.filter,
        "readout_mode": 0, "readout_mode_name": mode.name, "gain": mode.gain, "offset": 30,
        "target": {
            "slug": field.target,
            "ra_hours": field.coord.ra_hours, "dec_degrees": field.coord.dec_degrees
        },
        "site": {
            "latitude_degrees": SITE.latitude_degrees,
            "longitude_degrees": SITE.longitude_degrees
        },
        "observing_conditions": [{ "id": "weather", "sky_temperature_c": -31.5 }],
        "sections": { "image_analysis": {
            "background_mean": background, "star_count": 5000, "hfr": HFR,
            "saturated_star_count": 60, "target_highlight": highlight
        } }
    })
}

/// A FITS header that names `document_id`, with the cards `capture` reserves
/// for a light frame's grade, and no pixels: `rp` writes a section beside a
/// frame that says whose it is.
fn header(document_id: &str) -> String {
    let cards = [
        format!("{:<8}= {:>20}", "SIMPLE", "T"),
        format!("{:<8}= {:>20}", "BITPIX", 16),
        format!("{:<8}= {:>20}", "NAXIS", 0),
        format!("{:<8}= '{document_id}'", "DOC_ID"),
        "RPGRADE = 'ungraded'".to_owned(),
        "RPREASON=".to_owned(),
        "RPTRANSP=".to_owned(),
        "RPHFRREL=".to_owned(),
        "RPWORTH =".to_owned(),
        "END".to_owned(),
    ];
    let cards = cards.map(|card| format!("{card:<80}")).concat();
    format!("{cards:<2880}")
}

/// File the document where `rp`'s default naming files its frame.
fn write(data_dir: &Path, target: &str, number: u32, document: &Value) {
    let started: Timestamp = document["exposure_started_at"]
        .as_str()
        .and_then(|text| text.parse().ok())
        .expect("a document names its start");
    let night = SITE.night_date(started);
    assert!(night >= date(2026, 1, 1), "{night}");
    let directory = data_dir.join(target).join(night.to_string()).join("Light");
    std::fs::create_dir_all(&directory).expect("create a frame directory");
    let filter = document["filter"].as_str().expect("a filter");
    let frame = directory.join(format!(
        "{target}_{filter}_1x1_{number:04}_5m_fpos_0_-10C_{number:08x}.fits"
    ));
    let id = format!("{number:08x}-0000-4000-8000-000000000000");
    std::fs::write(&frame, header(&id)).expect("write a frame");
    let mut document = document.clone();
    document["id"] = json!(id);
    document["file_path"] = json!(frame);
    std::fs::write(frame.with_extension("json"), document.to_string()).expect("write a document");
}
