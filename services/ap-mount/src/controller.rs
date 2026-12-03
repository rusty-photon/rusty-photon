//! The controller as the driver knows it.
//!
//! The last reply to each read, stamped with the instant of its exchange,
//! the firmware the handshake read, and the verdict, initialized or
//! uninitialized, which latches. See `docs/services/ap-mount.md` § State and § Initialized and
//! uninitialized.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use ap_gto_protocol::{
    is_power_up_signature, Altitude, Azimuth, ControllerVersion, DateReading, Declination,
    FeatureMask, Latitude, LocalTime, Longitude, PierSide, Precision, Reading, Reply,
    RightAscension, SiderealTime, StatusString, SupportedController, UtcOffset,
};
use rusty_photon_shared_transport::Stamped;
use tokio::time::Instant;
use tracing::{debug, warn};

use crate::state_record::{StateRecord, Verdict};

/// The last reply to each read.
#[derive(Debug, Default)]
pub struct Readings {
    pub status: Stamped<StatusString>,
    pub right_ascension: Stamped<RightAscension>,
    pub declination: Stamped<Reading<Declination>>,
    pub altitude: Stamped<Altitude>,
    pub azimuth: Stamped<Azimuth>,
    pub sidereal_time: Stamped<SiderealTime>,
    pub pier_side: Stamped<PierSide>,
    pub latitude: Stamped<Latitude>,
    pub longitude: Stamped<Longitude>,
    pub local_time: Stamped<LocalTime>,
    pub date: Stamped<DateReading>,
    pub utc_offset: Stamped<UtcOffset>,
}

impl Readings {
    /// Stores `reply`, read at `read_at`, unless the value held was read
    /// later, and says whether it refused it so. A reply that carries no
    /// reading stores nothing and is not refused.
    pub fn store(&mut self, reply: &Reply, read_at: Instant) -> bool {
        match reply {
            Reply::Status(s) => !self.status.offer(s.clone(), read_at),
            Reply::RightAscension(r) => !self.right_ascension.offer(r.value, read_at),
            Reply::Declination(r) => !self.declination.offer(*r, read_at),
            Reply::Altitude(r) => !self.altitude.offer(r.value, read_at),
            Reply::Azimuth(r) => !self.azimuth.offer(r.value, read_at),
            Reply::SiderealTime(r) => !self.sidereal_time.offer(r.value, read_at),
            Reply::PierSide(s) => !self.pier_side.offer(*s, read_at),
            Reply::Latitude(r) => !self.latitude.offer(r.value, read_at),
            Reply::Longitude(r) => !self.longitude.offer(r.value, read_at),
            Reply::LocalTime(r) => !self.local_time.offer(r.value, read_at),
            Reply::Date(d) => !self.date.offer(*d, read_at),
            Reply::UtcOffset(r) => !self.utc_offset.offer(r.value, read_at),
            _ => false,
        }
    }

    /// Whether the readings show the power-up signature: a long-format
    /// declination of exactly ±90°, or the date not set. A short-format
    /// declination is never judged. Before any date is read, the
    /// declination is judged alone.
    #[must_use]
    pub fn show_signature(&self) -> bool {
        let long_dec = self
            .declination
            .value()
            .filter(|d| d.precision != Precision::Short);
        match (long_dec, self.date.value()) {
            (Some(dec), Some(date)) => is_power_up_signature(dec.value, date),
            (None, Some(date)) => date.is_not_set(),
            (Some(dec), None) => dec.value.deciarcseconds().unsigned_abs() == POLE_DECIARCSECONDS,
            (None, None) => false,
        }
    }
}

/// ±90°00′00.0″ in tenths of an arcsecond.
const POLE_DECIARCSECONDS: u32 = 3_240_000;

/// The controller's identity, as the handshake read it.
#[derive(Debug, Clone, Copy)]
pub struct Identity {
    pub version: ControllerVersion,
    pub firmware: SupportedController,
    pub features: Option<FeatureMask>,
}

/// What the driver knows of the controller.
#[derive(Debug)]
pub struct Controller {
    pub identity: Option<Identity>,
    pub readings: Readings,
    verdict: Verdict,
}

/// The controller, shared by the hooks, the poll and the device.
#[derive(Debug, Clone)]
pub struct ControllerCell {
    inner: Arc<Mutex<Controller>>,
    record: Arc<StateRecord>,
}

impl ControllerCell {
    /// A controller whose verdict starts from `record`: uninitialized when
    /// it says so, as a record that does not parse does.
    #[must_use]
    pub fn new(record: Arc<StateRecord>) -> Self {
        let latched = record.verdict() == Some(Verdict::Uninitialized);
        let verdict = if latched {
            Verdict::Uninitialized
        } else {
            Verdict::Initialized
        };
        Self {
            inner: Arc::new(Mutex::new(Controller {
                identity: None,
                readings: Readings::default(),
                verdict,
            })),
            record,
        }
    }

    /// The controller, locked for the length of a read or a store; never
    /// held across an await.
    pub fn lock(&self) -> MutexGuard<'_, Controller> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The verdict.
    #[must_use]
    pub fn verdict(&self) -> Verdict {
        self.lock().verdict
    }

    /// The state record the verdict is written to, which also holds the
    /// park record.
    #[must_use]
    pub const fn record(&self) -> &Arc<StateRecord> {
        &self.record
    }

    /// Clears the verdict, in memory and in the state record: the end of an
    /// initialization or a resume the driver ran.
    pub fn clear_verdict(&self) {
        let mut c = self.lock();
        self.record.set_verdict(Verdict::Initialized);
        c.verdict = Verdict::Initialized;
        drop(c);
        debug!("the verdict is cleared: the controller is initialized");
    }

    /// Judges the controller from what it has read: a signature latches
    /// the verdict uninitialized, logged once at `warn!`; nothing here
    /// clears it. The verdict is recorded in the state record under the
    /// controller's lock, so a clear and a judgement record in the order
    /// they take it.
    pub fn judge(&self) -> Verdict {
        let (verdict, newly) = {
            let mut c = self.lock();
            let shows = c.readings.show_signature();
            let newly = shows && c.verdict == Verdict::Initialized;
            if newly {
                c.verdict = Verdict::Uninitialized;
            }
            debug!(signature = shows, verdict = ?c.verdict, "judged the controller");
            self.record.set_verdict(c.verdict);
            (c.verdict, newly)
        };
        if newly {
            warn!(
                "the controller reads uninitialized (a declination of exactly ±90° or no date \
                 since a power-up): it is refused motion until it is initialized from the \
                 controller page or the InitializeController Action, or, where it is \
                 initialized, the operator declares it so on the controller page"
            );
        }
        verdict
    }
}

#[cfg(test)]
mod tests {
    use ap_gto_protocol::{CalendarDate, Command, Read, Received};

    use super::*;

    fn reply(read: Read, bytes: &[u8]) -> Reply {
        Command::Read(read)
            .decode_reply(Received::Bytes(bytes))
            .unwrap()
    }

    fn readings(dec: &[u8], date: &[u8]) -> Readings {
        let mut r = Readings::default();
        let now = Instant::now();
        assert!(!r.store(&reply(Read::Declination, dec), now));
        assert!(!r.store(&reply(Read::Date, date), now));
        r
    }

    #[test]
    fn test_readings_long_pole_declination_shows_the_signature() {
        assert!(readings(b"+90*00:00#", b"11/29/26#").show_signature());
    }

    #[test]
    fn test_readings_south_pole_declination_shows_the_signature() {
        assert!(readings(b"-90*00:00.0#", b"11/29/26#").show_signature());
    }

    #[test]
    fn test_readings_unset_date_alone_shows_the_signature() {
        assert!(readings(b"+45*00:00.0#", b"0/0/0#").show_signature());
    }

    #[test]
    fn test_readings_short_pole_declination_is_never_judged() {
        assert!(!readings(b"+90*00#", b"11/29/26#").show_signature());
    }

    #[test]
    fn test_readings_near_pole_declination_with_a_date_does_not_show_it() {
        assert!(!readings(b"+89*59:58.9#", b"11/29/26#").show_signature());
    }

    #[test]
    fn test_readings_declination_alone_is_judged_on_its_half() {
        let mut r = Readings::default();
        assert!(!r.store(&reply(Read::Declination, b"+45*00:00.0#"), Instant::now()));
        assert!(!r.show_signature());
        assert!(!r.store(&reply(Read::Declination, b"+90*00:00.0#"), Instant::now()));
        assert!(r.show_signature());
    }

    #[test]
    fn test_readings_older_reply_does_not_replace_a_newer_one() {
        let mut r = Readings::default();
        let later = Instant::now();
        let earlier = later
            .checked_sub(std::time::Duration::from_millis(5))
            .unwrap();
        assert!(!r.store(&reply(Read::Date, b"11/29/26#"), later));
        assert!(r.store(&reply(Read::Date, b"0/0/0#"), earlier));
        assert_eq!(
            r.date.value(),
            Some(DateReading::Set(
                CalendarDate::from_ymd(2026, 11, 29).unwrap()
            ))
        );
    }

    fn cell(dir: &tempfile::TempDir) -> ControllerCell {
        let (record, _) = StateRecord::open(dir.path().join("r.json"));
        ControllerCell::new(Arc::new(record))
    }

    #[test]
    fn test_verdict_latches_once_the_signature_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let c = cell(&dir);
        c.lock().readings = readings(b"+90*00:00#", b"0/0/0#");
        assert_eq!(c.judge(), Verdict::Uninitialized);
        let later = Instant::now() + std::time::Duration::from_secs(1);
        assert!(!c
            .lock()
            .readings
            .store(&reply(Read::Declination, b"+45*00:00.0#"), later));
        assert!(!c
            .lock()
            .readings
            .store(&reply(Read::Date, b"11/29/26#"), later));
        assert_eq!(c.judge(), Verdict::Uninitialized);
    }

    #[test]
    fn test_verdict_is_written_to_the_record() {
        let dir = tempfile::tempdir().unwrap();
        let c = cell(&dir);
        c.lock().readings = readings(b"+45*00:00.0#", b"11/29/26#");
        assert_eq!(c.judge(), Verdict::Initialized);
        let path = dir.path().join("r.json");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let text = loop {
            if let Ok(text) = std::fs::read_to_string(&path) {
                break text;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the verdict was never written"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert!(text.contains("\"initialized\""), "{text}");
    }

    #[test]
    fn test_verdict_record_saying_uninitialized_keeps_the_verdict() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r.json");
        std::fs::write(&path, r#"{"verdict": "uninitialized"}"#).unwrap();
        let (record, _) = StateRecord::open(path);
        let c = ControllerCell::new(Arc::new(record));
        c.lock().readings = readings(b"+45*00:00.0#", b"11/29/26#");
        assert_eq!(c.judge(), Verdict::Uninitialized);
    }

    #[test]
    fn test_verdict_unreadable_record_reads_uninitialized() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r.json");
        std::fs::write(&path, "{not json").unwrap();
        let (record, _) = StateRecord::open(path);
        let c = ControllerCell::new(Arc::new(record));
        assert_eq!(c.verdict(), Verdict::Uninitialized);
    }

    #[test]
    fn test_verdict_cleared_is_written_and_a_later_signature_latches_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r.json");
        std::fs::write(&path, r#"{"verdict": "uninitialized"}"#).unwrap();
        let (record, _) = StateRecord::open(path);
        let c = ControllerCell::new(Arc::new(record));
        c.clear_verdict();
        assert_eq!(c.verdict(), Verdict::Initialized);
        assert_eq!(c.record().verdict(), Some(Verdict::Initialized));
        c.lock().readings = readings(b"+90*00:00#", b"0/0/0#");
        assert_eq!(c.judge(), Verdict::Uninitialized);
        assert_eq!(c.record().verdict(), Some(Verdict::Uninitialized));
    }
}
