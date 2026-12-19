//! The night clock (docs/services/pier-cam.md § The night).
//!
//! The night is `session-runner`'s: dusk and dawn are the ends of the civil
//! twilight `rp`'s `get_twilight {date, kind: "civil"}` gives for the
//! night's date, moved by `night.dusk_offset` and `night.dawn_offset`, and
//! the night is named by that date. The clock asks at start and after each
//! dawn, writes the answer to `<data_dir>/<night>/night.json` with the
//! offsets applied, and publishes the window of the night ahead, or of the
//! night in progress, to the capture loop.

use std::collections::BTreeSet;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use jiff::civil::Date;
use jiff::tz::Offset;
use jiff::{Span, Timestamp};
use rp_mcp_client::{ClientAuthConfig, ConnectError, McpCallError, RpMcpClient};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use crate::config::NightConfig;
use crate::status::Board;
use crate::time::{until, Clock, RECHECK};

/// The file a night's window is kept in, in its directory.
pub const NIGHT_FILE: &str = "night.json";

/// The first wait after `rp` does not answer; it doubles up to
/// [`MAX_BACKOFF`].
pub const INITIAL_BACKOFF: Duration = Duration::from_secs(1);
pub const MAX_BACKOFF: Duration = Duration::from_secs(30);

/// How long after a tool error the twilight is asked for again, and after
/// an answer that holds no night with civil darkness.
pub const TWILIGHT_RETRY: Duration = Duration::from_hours(1);

/// How long one read of the twilight may take before it counts as `rp`
/// not answering.
const READ_DEADLINE: Duration = Duration::from_secs(30);

/// One night's dusk and dawn, offsets applied: what `night.json` holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct NightWindow {
    /// The date `get_twilight` was asked for, which names the night.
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

/// A night's two civil-twilight ends: the evening end, then the morning
/// end.
pub type CivilEnds = (Timestamp, Timestamp);

/// The two ends of a `get_twilight` answer: the evening end (`begin_utc`)
/// and the morning end (`end_utc`). `None` when the window lacks either,
/// at a site with no civil darkness that night.
///
/// # Errors
///
/// A message when the answer carries no such fields or a time that does
/// not parse.
pub fn civil_ends(answer: &Value) -> Result<Option<CivilEnds>, String> {
    let end = |key: &str| -> Result<Option<Timestamp>, String> {
        match answer.get(key) {
            Some(Value::Null) => Ok(None),
            Some(Value::String(text)) => text
                .parse()
                .map(Some)
                .map_err(|e| format!("get_twilight's {key} `{text}` is not a time: {e}")),
            _ => Err(format!("get_twilight answered without {key}: {answer}")),
        }
    };
    Ok(end("begin_utc")?.zip(end("end_utc")?))
}

/// The night's window: dusk and dawn are the civil ends moved by their
/// offsets. `None` only past jiff's range of years.
#[must_use]
pub fn window(
    night: Date,
    (evening, morning): CivilEnds,
    offsets: NightConfig,
) -> Option<NightWindow> {
    Some(NightWindow {
        night,
        dusk: evening.checked_add(offsets.dusk_offset.get()).ok()?,
        dawn: morning.checked_add(offsets.dawn_offset.get()).ok()?,
    })
}

/// The nights to read for `now`, earliest first, as `session-runner` reads
/// them.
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
            warn!(path = %path.display(), error = %e, "cannot read night.json; the night is asked of rp");
            return None;
        }
    };
    match serde_json::from_slice::<NightWindow>(&bytes) {
        Ok(window) if window.night == night => Some(window),
        Ok(window) => {
            warn!(path = %path.display(), night = %window.night, "night.json names another night; the night is asked of rp");
            None
        }
        Err(e) => {
            warn!(path = %path.display(), error = %e, "unreadable night.json; the night is asked of rp");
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

/// Why the twilight could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TwilightError {
    /// `rp` does not answer.
    #[error("rp does not answer: {0}")]
    Unavailable(String),
    /// `rp` answered with an error: it has no site configured, for one.
    #[error("{0}")]
    Tool(String),
}

/// Where the civil twilight comes from: `rp`, or a test's script.
pub trait Twilight: Send + Sync + 'static {
    /// `get_twilight {date, kind: "civil"}` for each of `nights`, in order.
    fn civil(
        &self,
        nights: &[Date],
    ) -> impl Future<Output = Result<Vec<Value>, TwilightError>> + Send;
}

/// `rp`'s `get_twilight`, over a connection made for each read and dropped
/// after it: a read is a handful of calls once a day, and a standing
/// connection would hold `rp`'s graceful stop.
#[derive(Debug, Clone)]
pub struct RpTwilight {
    url: String,
    service_auth: Option<ClientAuthConfig>,
    ca_cert: Option<PathBuf>,
}

impl RpTwilight {
    /// `rp` at `url`, presented `service_auth` only over HTTPS, trusting
    /// `ca_cert` when it is set.
    #[must_use]
    pub fn new(url: &str, service_auth: Option<&ClientAuthConfig>, ca_cert: Option<&Path>) -> Self {
        let service_auth = match service_auth {
            Some(_) if !url.starts_with("https://") => {
                warn!(
                    url,
                    "service_auth is set but mcp_server_url is not https: rp is asked without \
                     it, since a credential is sent only over verified HTTPS"
                );
                None
            }
            other => other.cloned(),
        };
        Self {
            url: url.to_owned(),
            service_auth,
            ca_cert: ca_cert.map(Path::to_path_buf),
        }
    }

    #[expect(
        clippy::significant_drop_tightening,
        reason = "clippy counts a held rmcp Peer as a lock guard: its channel's messages can carry a tokio OwnedSemaphorePermit; holding a Peer holds no lock"
    )]
    async fn read(&self, nights: &[Date]) -> Result<Vec<Value>, TwilightError> {
        let client = RpMcpClient::connect(
            &self.url,
            self.service_auth.as_ref(),
            self.ca_cert.as_deref(),
        )
        .await
        .map_err(|error| match error {
            ConnectError::Connect { .. } => TwilightError::Unavailable(error.to_string()),
            // The client could not be built: a CA file that does not read.
            ConnectError::Http(_) | ConnectError::Header(_) => {
                TwilightError::Tool(error.to_string())
            }
        })?;
        let mut answers = Vec::with_capacity(nights.len());
        for night in nights {
            let mut args = Map::new();
            args.insert("date".to_owned(), json!(night.to_string()));
            args.insert("kind".to_owned(), json!("civil"));
            let answer =
                client
                    .call_tool("get_twilight", args)
                    .await
                    .map_err(|error| match error {
                        McpCallError::Request(message) => TwilightError::Unavailable(message),
                        other => TwilightError::Tool(other.to_string()),
                    })?;
            answers.push(answer);
        }
        Ok(answers)
    }
}

impl Twilight for RpTwilight {
    async fn civil(&self, nights: &[Date]) -> Result<Vec<Value>, TwilightError> {
        tokio::time::timeout(READ_DEADLINE, self.read(nights))
            .await
            .unwrap_or_else(|_| {
                Err(TwilightError::Unavailable(format!(
                    "no answer within {}",
                    humantime::format_duration(READ_DEADLINE)
                )))
            })
    }
}

/// The night clock: what it publishes, and what it has logged.
pub struct NightClock<T, K> {
    twilight: T,
    clock: K,
    offsets: NightConfig,
    data_dir: PathBuf,
    published: watch::Sender<Option<NightWindow>>,
    board: Board,
    backoff: Duration,
    /// The last tool error logged at `warn!`, so a repeat is not.
    logged_tool_error: Option<String>,
    /// The nights without civil darkness already logged.
    logged_dark_less: BTreeSet<Date>,
    /// The window last written to, or found in, its `night.json`.
    kept: Option<NightWindow>,
}

impl<T: Twilight, K: Clock> NightClock<T, K> {
    /// A clock of the nights `twilight` gives, moved by `offsets` and kept
    /// under `data_dir`, publishing to the returned receiver and `board`.
    pub fn new(
        twilight: T,
        clock: K,
        offsets: NightConfig,
        data_dir: PathBuf,
        board: Board,
    ) -> (Self, watch::Receiver<Option<NightWindow>>) {
        let (published, receiver) = watch::channel(None);
        (
            Self {
                twilight,
                clock,
                offsets,
                data_dir,
                published,
                board,
                backoff: INITIAL_BACKOFF,
                logged_tool_error: None,
                logged_dark_less: BTreeSet::new(),
                kept: None,
            },
            receiver,
        )
    }

    /// Publish the window kept on disk for the night ahead of now, or the
    /// night in progress, when one is kept: a restart in the middle of the
    /// night knows its dawn before `rp` answers, or while it does not.
    pub async fn take_up_kept(&mut self) {
        let now = self.clock.now();
        for night in candidate_nights(now) {
            if let Some(window) = read_window(&self.data_dir, night).await {
                if window.dawn > now {
                    debug!(night = %window.night, dusk = %window.dusk, dawn = %window.dawn, "the night's window is kept on disk");
                    self.kept = Some(window);
                    self.publish(Some(window));
                    return;
                }
            }
        }
        debug!("no window is kept on disk for the night ahead");
    }

    /// Ask for the night ahead once. Returns when to ask next: at the
    /// night's dawn, after the backoff while `rp` does not answer, or in an
    /// hour after a tool error or an answer with no civil darkness in reach.
    pub async fn tick(&mut self) -> Timestamp {
        let now = self.clock.now();
        let wait = match self.read(now).await {
            Ok(Some(ahead)) => {
                self.backoff = INITIAL_BACKOFF;
                self.logged_tool_error = None;
                self.keep(ahead).await;
                return ahead.dawn;
            }
            Ok(None) => {
                self.backoff = INITIAL_BACKOFF;
                self.logged_tool_error = None;
                debug!("no night with civil darkness in reach; asking again in an hour");
                self.publish(None);
                TWILIGHT_RETRY
            }
            Err(TwilightError::Unavailable(message)) => {
                let wait = self.backoff;
                debug!(error = %message, ?wait, "rp does not answer; asking for the twilight again");
                self.backoff = self.backoff.saturating_mul(2).min(MAX_BACKOFF);
                wait
            }
            Err(TwilightError::Tool(message)) => {
                self.backoff = INITIAL_BACKOFF;
                if self.logged_tool_error.as_deref() == Some(message.as_str()) {
                    debug!(error = %message, "get_twilight still fails; asking again in an hour");
                } else {
                    warn!(error = %message, "get_twilight failed; no night is known until it answers, and it is asked again every hour");
                    self.logged_tool_error = Some(message);
                }
                TWILIGHT_RETRY
            }
        };
        now.checked_add(wait).unwrap_or(now)
    }

    /// Run the clock until `stop`: the kept window first, then an ask at
    /// start and after each dawn.
    pub async fn run(mut self, stop: CancellationToken) {
        self.take_up_kept().await;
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
    /// night without civil darkness; `None` when no night in reach has
    /// one.
    async fn read(&mut self, now: Timestamp) -> Result<Option<NightWindow>, TwilightError> {
        let nights = candidate_nights(now);
        let answers = self.twilight.civil(&nights).await?;
        for (night, answer) in nights.into_iter().zip(answers) {
            let Some(ends) = civil_ends(&answer).map_err(TwilightError::Tool)? else {
                if self.logged_dark_less.insert(night) {
                    warn!(%night, "the night has no civil darkness, so no recording");
                }
                continue;
            };
            let Some(window) = window(night, ends, self.offsets) else {
                continue;
            };
            if window.dawn > now {
                return Ok(Some(window));
            }
        }
        Ok(None)
    }

    /// Keep `window` in its `night.json` unless the file holds it, and
    /// publish it.
    async fn keep(&mut self, window: NightWindow) {
        if self.kept != Some(window) {
            if read_window(&self.data_dir, window.night).await == Some(window) {
                debug!(night = %window.night, "night.json already holds the night's window");
            } else if let Err(e) = write_window(&self.data_dir, &window).await {
                warn!(night = %window.night, error = %e, "cannot write night.json; the night carries on from memory");
            } else {
                debug!(night = %window.night, dusk = %window.dusk, dawn = %window.dawn, "night.json written");
            }
            self.kept = Some(window);
        }
        self.publish(Some(window));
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
