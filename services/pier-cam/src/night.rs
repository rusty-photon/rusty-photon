//! The night clock (docs/services/pier-cam.md § The night).
//!
//! Dusk is the sunset at the configured site and dawn the sunrise after it,
//! moved by `night.dusk_offset` and `night.dawn_offset`, and the night is
//! named by the date its sunset is computed for. The clock computes the
//! night ahead, or the night in progress, when it is made and after each
//! dawn, publishes its window, and writes it to
//! `<data_dir>/<night>/night.json` with the offsets applied.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use jiff::civil::Date;
use jiff::tz::Offset;
use jiff::{Span, Timestamp};
use rp_ephemeris::{ErfarsEphemeris, Site, SunsetSunrise};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use crate::config::{NightConfig, SiteConfig};
use crate::error::{PierCamError, Result};
use crate::status::Board;
use crate::time::{until, Clock, RECHECK};

/// The file a night's window is kept in, in its directory.
pub const NIGHT_FILE: &str = "night.json";

/// How long after a look that found no night with a sunset and a sunrise the
/// clock looks again.
pub const RETRY: Duration = Duration::from_hours(1);

/// One night's dusk and dawn, offsets applied: what `night.json` holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct NightWindow {
    /// The date its sunset is computed for, which names the night.
    pub night: Date,
    pub dusk: Timestamp,
    pub dawn: Timestamp,
}

impl NightWindow {
    /// Whether `now` lies between the night's dusk and its dawn.
    #[must_use]
    pub fn holds(&self, now: Timestamp) -> bool {
        self.dusk <= now && now < self.dawn
    }
}

/// The night's window: sunset and sunrise moved by their offsets. `None`
/// only past jiff's range of years.
#[must_use]
pub fn window(night: Date, sun: SunsetSunrise, offsets: NightConfig) -> Option<NightWindow> {
    Some(NightWindow {
        night,
        dusk: sun.sunset_utc.checked_add(offsets.dusk_offset.get()).ok()?,
        dawn: sun
            .sunrise_utc
            .checked_add(offsets.dawn_offset.get())
            .ok()?,
    })
}

/// The nights to look at for `now`, earliest first.
///
/// A night's window lies between the local noons either side of it,
/// at most half a day from its date's UTC midnight at any longitude, and
/// the offsets move each end by at most 6 h, so the night whose dawn is the
/// first still ahead is among these five.
#[must_use]
pub fn candidate_nights(now: Timestamp) -> Vec<Date> {
    let today = Offset::UTC.to_datetime(now).date();
    let Ok(first) = today.checked_sub(Span::new().days(2)) else {
        return Vec::new();
    };
    first.series(Span::new().days(1)).take(5).collect()
}

/// `<data_dir>/<night>`: the night's directory.
#[must_use]
pub fn night_dir(data_dir: &Path, night: Date) -> PathBuf {
    data_dir.join(night.to_string())
}

/// The window kept in `night`'s directory, when one is kept and reads.
pub async fn read_window(data_dir: &Path, night: Date) -> Option<NightWindow> {
    let path = night_dir(data_dir, night).join(NIGHT_FILE);
    let bytes = match tokio::fs::read(&path).await {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            warn!(path = %path.display(), error = %e, "cannot read night.json; it is written again");
            return None;
        }
    };
    match serde_json::from_slice::<NightWindow>(&bytes) {
        Ok(window) if window.night == night => Some(window),
        Ok(window) => {
            warn!(path = %path.display(), night = %window.night, "night.json names another night; it is written again");
            None
        }
        Err(e) => {
            warn!(path = %path.display(), error = %e, "unreadable night.json; it is written again");
            None
        }
    }
}

/// Write `window` to its night's `night.json`, whole.
///
/// # Errors
///
/// The serialization or I/O error.
pub async fn write_window(data_dir: &Path, window: &NightWindow) -> std::io::Result<()> {
    let path = night_dir(data_dir, window.night).join(NIGHT_FILE);
    let bytes = serde_json::to_vec_pretty(window).map_err(std::io::Error::other)?;
    tokio::task::spawn_blocking(move || rusty_photon_atomic_file::write(&path, &bytes))
        .await
        .map_err(std::io::Error::other)?
}

/// Where the sunset and sunrise come from: the site, or a test's script.
pub trait Sun: Send + Sync + 'static {
    /// The sunset of `night`'s date and the sunrise after it; `None` on a
    /// date the Sun does not both set and rise.
    fn sets_and_rises(&self, night: Date) -> Option<SunsetSunrise>;
}

/// The Sun at the configured site.
#[derive(Debug, Clone, Copy)]
pub struct SiteSun {
    site: Site,
    ephemeris: ErfarsEphemeris,
}

impl SiteSun {
    /// The Sun at `site`.
    ///
    /// # Errors
    ///
    /// Returns [`PierCamError::Config`] for a coordinate out of its range,
    /// which the configuration's load refuses first.
    pub fn new(site: SiteConfig) -> Result<Self> {
        Ok(Self {
            site: Site::new(site.latitude_degrees.get(), site.longitude_degrees.get())
                .map_err(|e| PierCamError::Config(format!("site: {e}")))?,
            ephemeris: ErfarsEphemeris::new(),
        })
    }
}

impl Sun for SiteSun {
    fn sets_and_rises(&self, night: Date) -> Option<SunsetSunrise> {
        self.ephemeris.sunset_sunrise(&self.site, night)
    }
}

/// The night clock: what it publishes, and what it has logged.
pub struct NightClock<S, K> {
    sun: S,
    clock: K,
    offsets: NightConfig,
    data_dir: PathBuf,
    published: watch::Sender<Option<NightWindow>>,
    board: Board,
    /// The nights without a sunset and a sunrise already logged.
    logged_sunless: BTreeSet<Date>,
    /// The window last written to, or found in, its `night.json`.
    kept: Option<NightWindow>,
}

impl<S: Sun, K: Clock> NightClock<S, K> {
    /// A clock of the nights `sun` gives, moved by `offsets` and kept under
    /// `data_dir`, publishing to the returned receiver and `board`.
    ///
    /// The window is computed and published here, before anything reads it:
    /// "no window" always means that no night is in reach, never that the
    /// clock has yet to look, so a start in the middle of a night is never
    /// taken for one by day.
    pub fn new(
        sun: S,
        clock: K,
        offsets: NightConfig,
        data_dir: PathBuf,
        board: Board,
    ) -> (Self, watch::Receiver<Option<NightWindow>>) {
        let (published, receiver) = watch::channel(None);
        let mut night = Self {
            sun,
            clock,
            offsets,
            data_dir,
            published,
            board,
            logged_sunless: BTreeSet::new(),
            kept: None,
        };
        let ahead = night.ahead(night.clock.now());
        night.publish(ahead);
        (night, receiver)
    }

    /// Compute the night ahead, publish it and keep it. Returns when to look
    /// next: at the night's dawn, or in an hour when no night in reach has a
    /// sunset and a sunrise.
    pub async fn tick(&mut self) -> Timestamp {
        let now = self.clock.now();
        let ahead = self.ahead(now);
        self.publish(ahead);
        if let Some(ahead) = ahead {
            self.keep(ahead).await;
            return ahead.dawn;
        }
        debug!("no night in reach has a sunset and a sunrise; looking again in an hour");
        now.checked_add(RETRY).unwrap_or(now)
    }

    /// Run the clock until `stop`: a look at start and after each dawn.
    pub async fn run(mut self, stop: CancellationToken) {
        loop {
            let next = tokio::select! {
                () = stop.cancelled() => break,
                next = self.tick() => next,
            };
            loop {
                let now = self.clock.now();
                if now >= next {
                    break;
                }
                let wait = until(now, next).min(RECHECK);
                tokio::select! {
                    () = stop.cancelled() => {
                        debug!("night clock stopped");
                        return;
                    }
                    () = tokio::time::sleep(wait) => {}
                }
            }
        }
        debug!("night clock stopped");
    }

    /// The first night around `now` whose dawn is still ahead, skipping a
    /// night without a sunset and a sunrise; `None` when no night in reach
    /// has both.
    fn ahead(&mut self, now: Timestamp) -> Option<NightWindow> {
        for night in candidate_nights(now) {
            let Some(sun) = self.sun.sets_and_rises(night) else {
                if self.logged_sunless.insert(night) {
                    warn!(%night, "the Sun does not both set and rise, so the night has no recording");
                }
                continue;
            };
            if let Some(window) = window(night, sun, self.offsets) {
                if window.dawn > now {
                    return Some(window);
                }
            }
        }
        None
    }

    /// Keep `window` in its `night.json` unless the file holds it.
    async fn keep(&mut self, window: NightWindow) {
        if self.kept == Some(window) {
            return;
        }
        if read_window(&self.data_dir, window.night).await == Some(window) {
            debug!(night = %window.night, "night.json already holds the night's window");
        } else if let Err(e) = write_window(&self.data_dir, &window).await {
            warn!(night = %window.night, error = %e, "cannot write night.json; the night carries on from memory");
        } else {
            debug!(night = %window.night, dusk = %window.dusk, dawn = %window.dawn, "night.json written");
        }
        self.kept = Some(window);
    }

    fn publish(&self, window: Option<NightWindow>) {
        self.published.send_if_modified(|published| {
            let changed = *published != window;
            *published = window;
            changed
        });
        self.board.update(|status| status.window = window);
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
