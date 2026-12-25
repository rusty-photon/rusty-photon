//! The camera's power and its connection (docs/services/pier-cam.md § The
//! camera's power).
//!
//! The keeper has the camera powered and connected by night, and
//! disconnected and off by day. It is alone in switching the output the
//! `power` block names, in restarting the camera's driver service, and in
//! writing the camera's `Connected`. The configured schedule is the
//! operator's standing decision, so a start acts on it at once
//! (docs/workspace.md § Project Tenets, tenet 3). It reaches the output
//! and the service through [`PowerOutput`] and [`DriverService`], so the
//! unit tests script them.

use std::future::Future;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ascom_alpaca::api::{Devices, Switch};
use ascom_alpaca::Client;
use rusty_photon_restart_client::{
    await_restart, request_restart, service_of, RestartError, Restarted, RESTART_DEADLINE,
    RESTART_POLL,
};
use tokio::sync::watch;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::camera::{call, http_client, member, CallError, CameraDevice, CameraMonitor};
use crate::config::PowerOutputConfig;
use crate::error::{PierCamError, Result};
use crate::night::NightWindow;
use crate::status::Board;
use crate::time::{until, Clock};

/// How long after one restart of the camera's driver service a connect that
/// fails may ask for another.
pub const RESTART_EVERY: Duration = Duration::from_mins(10);

/// Why the output could not be read or switched.
#[derive(Debug, Clone, thiserror::Error)]
pub enum OutputError {
    #[error("{0}")]
    Call(#[from] CallError),
    #[error("the power box reports no output of that name; it reports: {0}")]
    Missing(String),
    #[error("the power box reports more than one output of that name")]
    Twice,
    #[error("the power box reports the output read-only")]
    ReadOnly,
}

/// The output that powers the camera.
pub trait PowerOutput: Send + Sync + 'static {
    /// Whether the output is on, the power box connected first when it reads
    /// not connected, which energises nothing.
    fn read(&self) -> impl Future<Output = std::result::Result<bool, OutputError>> + Send;
    /// Switch the output.
    fn switch(&self, on: bool)
        -> impl Future<Output = std::result::Result<(), OutputError>> + Send;
}

/// How a request to restart the camera's driver service ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestartOutcome {
    Restarted,
    /// It took the request, and no new process answered in time.
    TimedOut,
    /// The service has no restart route.
    Unsupported,
    NoAnswer(String),
    Refused(String),
}

/// The driver service that serves the camera.
pub trait DriverService: Send + Sync + 'static {
    /// Have the service restart, and wait for its new process.
    fn restart(&self) -> impl Future<Output = RestartOutcome> + Send;
}

/// The output on the power box at `power.alpaca_url`, through the Alpaca
/// client.
pub struct AlpacaOutput {
    client: Client,
    device_number: u32,
    name: String,
    /// The box's Switch and the output's index on it, as last found.
    found: Mutex<Option<(Arc<dyn Switch>, usize)>>,
}

impl AlpacaOutput {
    /// The output `power` names, trusting `ca_cert` alone for an `https://`
    /// address when it is set.
    ///
    /// # Errors
    ///
    /// Returns [`PierCamError::Client`] if the HTTP client cannot be built.
    pub fn new(power: PowerOutputConfig<'_>, ca_cert: Option<&Path>) -> Result<Self> {
        let url = power.alpaca_url.as_str();
        let failed = |message: String| {
            PierCamError::Client(format!("the power box's client for {url}: {message}"))
        };
        let http = http_client("power", url, power.auth, ca_cert).map_err(failed)?;
        Ok(Self {
            client: Client::new_with_client(url, http).map_err(|e| failed(e.to_string()))?,
            device_number: power.device_number,
            name: power.name.to_owned(),
            found: Mutex::new(None),
        })
    }

    fn keep(&self, found: Option<(Arc<dyn Switch>, usize)>) {
        *self.found.lock().unwrap_or_else(PoisonError::into_inner) = found;
    }

    /// The box, connected, and the output's index on it. An index found
    /// before is used while its switch still has the output's name, so an
    /// output that moved is never mistaken for another.
    async fn find(&self) -> std::result::Result<(Arc<dyn Switch>, usize), OutputError> {
        let kept = self
            .found
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some((switch, index)) = kept {
            connect(&*switch).await?;
            if member(switch.get_switch_name(index)).await? == self.name {
                self.keep(Some((Arc::clone(&switch), index)));
                return Ok((switch, index));
            }
            debug!(output = self.name, "the output is no longer at its index");
        }
        let devices = call(self.client.get_devices()).await?.collect::<Devices>();
        let switch = devices
            .get::<dyn Switch>(usize::try_from(self.device_number).unwrap_or(usize::MAX))
            .ok_or(CallError::NotListed(self.device_number))?;
        connect(&*switch).await?;
        let count = member(switch.max_switch()).await?;
        let mut names = Vec::with_capacity(count);
        for index in 0..count {
            names.push(member(switch.get_switch_name(index)).await?);
        }
        let mut matches = names
            .iter()
            .enumerate()
            .filter(|(_, name)| **name == self.name);
        let index = match (matches.next(), matches.next()) {
            (Some((index, _)), None) => index,
            (Some(_), Some(_)) => return Err(OutputError::Twice),
            (None, _) => return Err(OutputError::Missing(names.join(", "))),
        };
        if !member(switch.can_write(index)).await? {
            return Err(OutputError::ReadOnly);
        }
        debug!(output = self.name, index, "the output is found");
        self.keep(Some((Arc::clone(&switch), index)));
        Ok((switch, index))
    }
}

/// Connect the power box when it reads not connected. Other clients share
/// it, so nothing here disconnects it.
async fn connect(switch: &dyn Switch) -> std::result::Result<(), CallError> {
    if !member(switch.connected()).await? {
        member(switch.set_connected(true)).await?;
        debug!("the power box is connected");
    }
    Ok(())
}

impl PowerOutput for AlpacaOutput {
    async fn read(&self) -> std::result::Result<bool, OutputError> {
        let (switch, index) = self.find().await?;
        Ok(member(switch.get_switch(index)).await?)
    }

    async fn switch(&self, on: bool) -> std::result::Result<(), OutputError> {
        let (switch, index) = self.find().await?;
        Ok(member(switch.set_switch(index, on)).await?)
    }
}

/// The service at the camera's address, asked over HTTP.
#[derive(Debug, Clone)]
pub struct HttpService {
    client: reqwest::Client,
    service: String,
}

impl HttpService {
    /// The service `camera_url` names, asked through `client`, the camera's
    /// own, with its credential and the CA it trusts.
    ///
    /// # Errors
    ///
    /// Returns [`PierCamError::Client`] for an address that names no host.
    pub fn new(camera_url: &str, client: reqwest::Client) -> Result<Self> {
        Ok(Self {
            client,
            service: service_of(camera_url).map_err(PierCamError::Client)?,
        })
    }
}

impl DriverService for HttpService {
    async fn restart(&self) -> RestartOutcome {
        let old = match request_restart(&self.client, &self.service).await {
            Ok(old) => old,
            Err(RestartError::Unsupported { .. }) => return RestartOutcome::Unsupported,
            Err(error @ RestartError::NoAnswer { .. }) => {
                return RestartOutcome::NoAnswer(error.to_string())
            }
            Err(error) => return RestartOutcome::Refused(error.to_string()),
        };
        match await_restart(
            &self.client,
            &self.service,
            &old,
            RESTART_POLL,
            RESTART_DEADLINE,
        )
        .await
        {
            Restarted::Restarted => RestartOutcome::Restarted,
            Restarted::TimedOut => RestartOutcome::TimedOut,
        }
    }
}

/// The output that powers the camera, and what follows its going on.
#[derive(Debug)]
pub struct Power<O, S> {
    pub output: O,
    /// The output's name, for the log.
    pub name: String,
    pub service: S,
    /// How long the camera gets between its output's going on and its
    /// service's restart.
    pub settle: Duration,
}

/// How far the keeper has taken the camera down since the last night.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Down {
    /// Not at all: it is night, or the service has just started.
    No,
    /// Disconnected, its output not yet seen off.
    Disconnected,
    /// Done: the output is the operator's until dusk.
    Done,
}

/// What a [`Keeper`] is made of.
pub struct KeeperParts<C, O, S, K> {
    pub camera: Arc<C>,
    pub monitor: Arc<CameraMonitor<C>>,
    /// `None` for a camera powered by other means.
    pub power: Option<Power<O, S>>,
    pub night: watch::Receiver<Option<NightWindow>>,
    /// Whether the capture loop may be using the camera.
    pub recording: watch::Receiver<bool>,
    pub clock: K,
    pub board: Board,
    /// `camera_poll`.
    pub poll: Duration,
}

/// The camera's keeper.
pub struct Keeper<C, O, S, K> {
    camera: Arc<C>,
    monitor: Arc<CameraMonitor<C>>,
    power: Option<Power<O, S>>,
    night: watch::Receiver<Option<NightWindow>>,
    recording: watch::Receiver<bool>,
    clock: K,
    board: Board,
    poll: Duration,
    down: Down,
    /// When the driver service last answered a restart request.
    restarted: Option<Instant>,
    /// The kind of the output's failure last logged at `warn!`, so a repeat
    /// is not.
    logged: Option<std::mem::Discriminant<OutputError>>,
}

impl<C: CameraDevice, O: PowerOutput, S: DriverService, K: Clock> Keeper<C, O, S, K> {
    #[must_use]
    pub fn new(parts: KeeperParts<C, O, S, K>) -> Self {
        let KeeperParts {
            camera,
            monitor,
            power,
            night,
            recording,
            clock,
            board,
            poll,
        } = parts;
        Self {
            camera,
            monitor,
            power,
            night,
            recording,
            clock,
            board,
            poll,
            down: Down::No,
            restarted: None,
            logged: None,
        }
    }

    /// Keep the camera until `stop`: at once, then every `camera_poll` and at
    /// each dusk and dawn. A stop leaves the output and the connection as
    /// they are.
    pub async fn run(mut self, stop: CancellationToken) {
        loop {
            tokio::select! {
                () = stop.cancelled() => break,
                () = self.pass() => {}
            }
            tokio::select! {
                () = stop.cancelled() => break,
                () = tokio::time::sleep(self.pause()) => {}
            }
        }
        debug!("the camera's keeper stopped");
    }

    /// One look at the camera and its output, and what the night or the day
    /// asks of them.
    async fn pass(&mut self) {
        let now = self.clock.now();
        let window = *self.night.borrow();
        match window.filter(|window| window.holds(now)) {
            Some(window) => {
                self.down = Down::No;
                self.bring_up(window).await;
            }
            None => self.take_down().await,
        }
    }

    /// How long until the next pass: `camera_poll`, or less when dusk or
    /// dawn comes first.
    fn pause(&self) -> Duration {
        let now = self.clock.now();
        let window = *self.night.borrow();
        window
            .into_iter()
            .flat_map(|window| [window.dusk, window.dawn])
            .filter(|end| *end > now)
            .map(|end| until(now, end))
            .fold(self.poll, Duration::min)
    }

    /// Have the camera powered and connected: its output on, its service
    /// restarted when the output was off, and `Connected` true.
    async fn bring_up(&mut self, window: NightWindow) {
        let mut on = self.read_output().await;
        if on == Some(false) {
            on = self.switch_on(window).await;
            if on != Some(true) {
                return;
            }
        }
        if self.monitor.poll().await {
            return;
        }
        match self.camera.set_connected(true).await {
            Ok(()) if self.monitor.poll().await => {
                info!("the camera is connected");
                return;
            }
            Ok(()) => debug!("the camera took the connect and reads not connected"),
            Err(error) => debug!(%error, "the camera does not connect"),
        }
        // The service may have started while the camera was off, and serve a
        // placeholder that never connects.
        let due = self
            .restarted
            .is_none_or(|last| last.elapsed() >= RESTART_EVERY);
        if on == Some(true) && due {
            self.restart().await;
        }
    }

    /// Switch the output on, let the camera settle, and restart its service.
    /// Returns what the output reads then; `None` when it could not be
    /// switched, or dawn came first.
    async fn switch_on(&mut self, window: NightWindow) -> Option<bool> {
        self.switch(true).await?;
        // Whatever session the driver held, it was with a camera that has
        // since lost its power.
        self.monitor.lost();
        let settle = self.power.as_ref()?.settle;
        let left = until(self.clock.now(), window.dawn);
        tokio::time::sleep(settle.min(left)).await;
        if left <= settle {
            return None;
        }
        let on = self.read_output().await;
        if on == Some(true) {
            self.restart().await;
        }
        on
    }

    /// Have the camera disconnected and its output off, once the capture
    /// loop is done with it.
    async fn take_down(&mut self) {
        // An error is a capture loop that has ended.
        let _ = self.recording.wait_for(|recording| !recording).await;
        if self.down == Down::No {
            self.disconnect().await;
            self.down = Down::Disconnected;
        }
        let on = self.read_output().await;
        if self.down == Down::Disconnected {
            let off = match on {
                Some(true) => {
                    self.switch(false).await.is_some() && self.read_output().await == Some(false)
                }
                Some(false) => true,
                None => self.power.is_none(),
            };
            if off {
                self.down = Down::Done;
            }
        }
        self.monitor.poll().await;
    }

    /// Disconnect the camera when it reads connected. A close that fails
    /// holds nothing up.
    async fn disconnect(&self) {
        match self.camera.connected().await {
            Ok(true) => match self.camera.set_connected(false).await {
                Ok(()) => info!("the camera is disconnected"),
                Err(error) => debug!(%error, "the camera did not disconnect"),
            },
            Ok(false) => {}
            Err(error) => debug!(%error, "the camera does not answer, so it is not disconnected"),
        }
    }

    /// Whether the output is on, reported on the board; `None` without a
    /// `power` block, or when it does not read.
    async fn read_output(&mut self) -> Option<bool> {
        let power = self.power.as_ref()?;
        let on = match power.output.read().await {
            Ok(on) => {
                if self.logged.take().is_some() {
                    info!(output = power.name, "the camera's output reads again");
                }
                Some(on)
            }
            Err(error) => {
                self.output_failed(&error);
                None
            }
        };
        self.board.update(|status| status.power = on);
        on
    }

    /// Write the output; `None` when the write fails.
    async fn switch(&mut self, on: bool) -> Option<()> {
        let power = self.power.as_ref()?;
        match power.output.switch(on).await {
            Ok(()) => {
                info!(output = power.name, on, "the camera's output is switched");
                Some(())
            }
            Err(error) => {
                self.output_failed(&error);
                None
            }
        }
    }

    /// Log the output's failure: the first of its kind at `warn!`.
    fn output_failed(&mut self, error: &OutputError) {
        let kind = std::mem::discriminant(error);
        let output = self.power.as_ref().map(|power| power.name.as_str());
        if self.logged.replace(kind) == Some(kind) {
            debug!(output, %error, "the camera's output still cannot be read or switched");
        } else {
            warn!(output, %error, "the camera's output cannot be read or switched; it is tried again every camera_poll");
        }
    }

    /// Restart the camera's driver service, and forget the session it held.
    async fn restart(&mut self) {
        let Some(power) = &self.power else { return };
        match power.service.restart().await {
            RestartOutcome::Restarted => info!("the camera's driver service restarted"),
            RestartOutcome::TimedOut => {
                warn!("the camera's driver service took the restart, and no new process answered in time");
            }
            RestartOutcome::Unsupported => {
                debug!("the camera's driver service takes no restart requests");
            }
            RestartOutcome::Refused(error) => {
                warn!(error, "the camera's driver service did not restart");
            }
            // Nothing took the request, so the next failed connect asks again.
            RestartOutcome::NoAnswer(error) => {
                debug!(error, "the camera's driver service does not answer");
                return;
            }
        }
        self.restarted = Some(Instant::now());
        self.monitor.lost();
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
