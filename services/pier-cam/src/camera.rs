//! The camera and its connection (docs/services/pier-cam.md § Alpaca
//! members used and § The camera and its connection).
//!
//! pier-cam is a client of one Alpaca Camera. The camera's keeper
//! ([`crate::power`]) polls `Connected` every `camera_poll` and is alone in
//! writing it; the capture loop reads it before every exposure. On the first read that finds the camera
//! connected, and whenever it comes back, it reads the camera's static
//! properties and the `UniqueID` its server lists for it. The capture loop
//! reaches the camera through [`CameraDevice`], so the unit tests script
//! it.

use std::fmt::Display;
use std::future::Future;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ascom_alpaca::api::camera::{CameraState, ImageArray, SensorType};
use ascom_alpaca::api::{Camera, Devices};
use ascom_alpaca::{ASCOMError, ASCOMErrorCode, ASCOMResult, Client};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use tokio::sync::watch;
use tracing::{debug, warn};

use crate::config::CameraConfig;
use crate::error::{PierCamError, Result};
use crate::status::Board;

/// How long a call to the camera may go without an answer before it has
/// failed. The download of a frame is bounded by the frame's own backstop
/// instead.
pub const CALL_DEADLINE: Duration = Duration::from_secs(10);

/// How long the TCP connect of a call may take: a refused or black-holed
/// host fails here rather than at the deadline.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Why a call to the camera failed.
#[derive(Debug, Clone, thiserror::Error)]
pub enum CallError {
    /// No answer within [`CALL_DEADLINE`].
    #[error("no answer within {}", humantime::format_duration(CALL_DEADLINE))]
    Deadline,
    /// The camera answered with an error.
    #[error("{0}")]
    Device(ASCOMError),
    /// The server answers and lists no such device at the device number.
    #[error("the server lists no such device at device number {0}")]
    NotListed(u32),
    /// The call could not be made, or its answer did not read.
    #[error("{0}")]
    Failed(String),
}

impl CallError {
    /// Whether the camera does not implement the member.
    #[must_use]
    pub fn not_implemented(&self) -> bool {
        matches!(self, Self::Device(error) if error.code == ASCOMErrorCode::NOT_IMPLEMENTED)
    }
}

/// `call` held to [`CALL_DEADLINE`].
pub(crate) async fn call<T, E: Display>(
    call: impl Future<Output = std::result::Result<T, E>>,
) -> std::result::Result<T, CallError> {
    match tokio::time::timeout(CALL_DEADLINE, call).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => Err(CallError::Failed(error.to_string())),
        Err(_) => Err(CallError::Deadline),
    }
}

/// A device member's `call` held to [`CALL_DEADLINE`], with the device's
/// error kept so a member it does not implement can be told apart.
pub(crate) async fn member<T>(
    call: impl Future<Output = ASCOMResult<T>>,
) -> std::result::Result<T, CallError> {
    match tokio::time::timeout(CALL_DEADLINE, call).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => Err(CallError::Device(error)),
        Err(_) => Err(CallError::Deadline),
    }
}

/// The camera's static properties.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sensor {
    /// `CameraXSize`.
    pub width: u32,
    /// `CameraYSize`.
    pub height: u32,
    /// The full scale the mean is held against.
    pub max_adu: u32,
    pub sensor_type: SensorType,
    /// `BayerOffsetX` and `BayerOffsetY`, read for an RGGB sensor only.
    pub bayer_offset: Option<(u8, u8)>,
    /// `ExposureMin` and `ExposureMax`.
    pub exposure_range: (Duration, Duration),
    /// `GainMin` and `GainMax`; `None` for a camera that implements
    /// neither, whose frames exposure alone holds.
    pub gain_range: Option<(i32, i32)>,
}

/// How pier-cam renders a sensor's frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rendering {
    Monochrome,
    /// An RGGB mosaic whose red pixel is at these offsets, each 0 or 1.
    Rggb {
        x: u8,
        y: u8,
    },
}

impl Sensor {
    /// How the sensor's frames are rendered: monochrome, or one of the four
    /// RGGB orderings.
    ///
    /// # Errors
    ///
    /// A message naming the sensor type, or the Bayer offsets, pier-cam
    /// does not render.
    pub fn rendering(&self) -> std::result::Result<Rendering, String> {
        match (self.sensor_type, self.bayer_offset) {
            (SensorType::Monochrome, _) => Ok(Rendering::Monochrome),
            (SensorType::RGGB, Some((x, y))) if x <= 1 && y <= 1 => Ok(Rendering::Rggb { x, y }),
            (SensorType::RGGB, offsets) => Err(format!(
                "an RGGB sensor with the Bayer offsets {offsets:?}, which are not each 0 or 1"
            )),
            (other, _) => Err(format!("the sensor type {other:?}")),
        }
    }
}

/// The camera, as the capture loop and the keeper use it. Every member only
/// reads but the writes of `Connected` and `Gain`, the exposure and its
/// abort.
pub trait CameraDevice: Send + Sync + 'static {
    /// `Connected`, of the camera the server's device list last gave; the
    /// list is read first while it has given none.
    fn connected(&self) -> impl Future<Output = std::result::Result<bool, CallError>> + Send;
    /// Write `Connected`, of the camera [`Self::connected`] reads.
    fn set_connected(
        &self,
        connected: bool,
    ) -> impl Future<Output = std::result::Result<(), CallError>> + Send;
    /// The server's device list read afresh: the camera at the device
    /// number, and the `UniqueID` it lists for it, stripped of the
    /// whitespace around it.
    fn identify(&self) -> impl Future<Output = std::result::Result<String, CallError>> + Send;
    /// The static properties.
    fn sensor(&self) -> impl Future<Output = std::result::Result<Sensor, CallError>> + Send;
    /// `Gain`.
    fn gain(&self) -> impl Future<Output = std::result::Result<i32, CallError>> + Send;
    /// Write `Gain`.
    fn set_gain(
        &self,
        gain: i32,
    ) -> impl Future<Output = std::result::Result<(), CallError>> + Send;
    /// `StartExposure` of a light frame.
    fn start_exposure(
        &self,
        exposure: Duration,
    ) -> impl Future<Output = std::result::Result<(), CallError>> + Send;
    /// `ImageReady`.
    fn image_ready(&self) -> impl Future<Output = std::result::Result<bool, CallError>> + Send;
    /// `CameraState`.
    fn camera_state(
        &self,
    ) -> impl Future<Output = std::result::Result<CameraState, CallError>> + Send;
    /// `ImageArray`, which the client asks for as `ImageBytes`. Not held to
    /// [`CALL_DEADLINE`]: the frame's backstop bounds it.
    fn image_array(
        &self,
    ) -> impl Future<Output = std::result::Result<ImageArray, CallError>> + Send;
    /// `AbortExposure`, a stop-class command.
    fn abort_exposure(&self) -> impl Future<Output = std::result::Result<(), CallError>> + Send;
}

/// The camera at `camera.alpaca_url`, through the Alpaca client.
pub struct AlpacaCamera {
    client: Client,
    http: reqwest::Client,
    device_number: u32,
    /// The camera as its server listed it at the last read that found it.
    device: Mutex<Option<Arc<dyn Camera>>>,
}

impl std::fmt::Debug for AlpacaCamera {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AlpacaCamera")
            .field("device_number", &self.device_number)
            .finish_non_exhaustive()
    }
}

impl AlpacaCamera {
    /// A client of `camera`, trusting `ca_cert` alone for an `https://`
    /// address when it is set, and presenting `camera.auth` only over
    /// HTTPS.
    ///
    /// # Errors
    ///
    /// Returns [`PierCamError::Client`] if the HTTP client cannot be built:
    /// a CA file that does not read, for one.
    pub fn new(camera: &CameraConfig, ca_cert: Option<&Path>) -> Result<Self> {
        let url = camera.alpaca_url.as_str();
        let failed = |message: String| {
            PierCamError::Client(format!("the camera's client for {url}: {message}"))
        };
        let http = http_client("camera", url, camera.auth.as_ref(), ca_cert).map_err(failed)?;
        let client =
            Client::new_with_client(url, http.clone()).map_err(|e| failed(e.to_string()))?;
        Ok(Self {
            client,
            http,
            device_number: camera.device_number,
            device: Mutex::new(None),
        })
    }

    /// The HTTP client the camera's server is asked through.
    #[must_use]
    pub fn http_client(&self) -> reqwest::Client {
        self.http.clone()
    }

    fn device(&self) -> std::result::Result<Arc<dyn Camera>, CallError> {
        self.device
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .ok_or_else(|| CallError::Failed("the camera's server has not listed it".to_owned()))
    }

    fn keep(&self, device: Option<Arc<dyn Camera>>) {
        *self.device.lock().unwrap_or_else(PoisonError::into_inner) = device;
    }

    /// The camera at the device number in the server's list, kept for the
    /// calls that follow.
    async fn list(&self) -> std::result::Result<Arc<dyn Camera>, CallError> {
        let devices = call(self.client.get_devices()).await?.collect::<Devices>();
        let index = usize::try_from(self.device_number).unwrap_or(usize::MAX);
        let camera = devices.get::<dyn Camera>(index);
        self.keep(camera.clone());
        camera.ok_or(CallError::NotListed(self.device_number))
    }
}

impl CameraDevice for AlpacaCamera {
    async fn connected(&self) -> std::result::Result<bool, CallError> {
        let camera = match self.device() {
            Ok(camera) => camera,
            Err(_) => self.list().await?,
        };
        member(camera.connected()).await
    }

    async fn set_connected(&self, connected: bool) -> std::result::Result<(), CallError> {
        let camera = match self.device() {
            Ok(camera) => camera,
            Err(_) => self.list().await?,
        };
        member(camera.set_connected(connected)).await
    }

    async fn identify(&self) -> std::result::Result<String, CallError> {
        Ok(self.list().await?.unique_id().trim().to_owned())
    }

    async fn sensor(&self) -> std::result::Result<Sensor, CallError> {
        let camera = self.device()?;
        let (width, height, max_adu, sensor_type, exposure_min, exposure_max) = tokio::try_join!(
            member(camera.camera_x_size()),
            member(camera.camera_y_size()),
            member(camera.max_adu()),
            member(camera.sensor_type()),
            member(camera.exposure_min()),
            member(camera.exposure_max()),
        )?;
        let gain_range = match tokio::join!(member(camera.gain_min()), member(camera.gain_max())) {
            (Ok(min), Ok(max)) => Some((min, max)),
            (Err(error), _) | (_, Err(error)) if error.not_implemented() => None,
            (Err(error), _) | (_, Err(error)) => return Err(error),
        };
        // A driver may answer NOT_IMPLEMENTED for both on a camera that is
        // not RGGB, as zwo-camera does on a monochrome one.
        let bayer_offset = if sensor_type == SensorType::RGGB {
            Some(tokio::try_join!(
                member(camera.bayer_offset_x()),
                member(camera.bayer_offset_y()),
            )?)
        } else {
            None
        };
        Ok(Sensor {
            width,
            height,
            max_adu,
            sensor_type,
            bayer_offset,
            exposure_range: (exposure_min, exposure_max),
            gain_range,
        })
    }

    async fn gain(&self) -> std::result::Result<i32, CallError> {
        member(self.device()?.gain()).await
    }

    async fn set_gain(&self, gain: i32) -> std::result::Result<(), CallError> {
        member(self.device()?.set_gain(gain)).await
    }

    async fn start_exposure(&self, exposure: Duration) -> std::result::Result<(), CallError> {
        member(self.device()?.start_exposure(exposure, true)).await
    }

    async fn image_ready(&self) -> std::result::Result<bool, CallError> {
        member(self.device()?.image_ready()).await
    }

    async fn camera_state(&self) -> std::result::Result<CameraState, CallError> {
        member(self.device()?.camera_state()).await
    }

    async fn image_array(&self) -> std::result::Result<ImageArray, CallError> {
        self.device()?
            .image_array()
            .await
            .map_err(CallError::Device)
    }

    async fn abort_exposure(&self) -> std::result::Result<(), CallError> {
        member(self.device()?.abort_exposure()).await
    }
}

/// The HTTP client of the server the configuration's `block` names.
///
/// It has the service's user agent, the connect timeout, trust in `ca_cert` alone when it is set,
/// and the server's Basic Auth credential over HTTPS only. A credential
/// configured for an `http://` address is not sent.
pub(crate) fn http_client(
    block: &str,
    url: &str,
    auth: Option<&rp_auth::config::ClientAuthConfig>,
    ca_cert: Option<&Path>,
) -> std::result::Result<reqwest::Client, String> {
    let mut builder = rusty_photon_tls::client::client_builder(ca_cert)
        .map_err(|e| e.to_string())?
        .user_agent("rusty-photon-pier-cam")
        .connect_timeout(CONNECT_TIMEOUT);
    match auth {
        Some(_) if !url.starts_with("https://") => {
            warn!(
                url,
                "{block}.auth is set but {block}.alpaca_url is not https: the server is asked \
                 without it, since a credential is sent only over verified HTTPS"
            );
        }
        Some(auth) => {
            let encoded = BASE64.encode(format!("{}:{}", auth.username, auth.password));
            // Sensitive keeps the credential out of the client's `Debug`,
            // which prints its default headers.
            let mut value: reqwest::header::HeaderValue = format!("Basic {encoded}")
                .parse()
                .map_err(|e: reqwest::header::InvalidHeaderValue| e.to_string())?;
            value.set_sensitive(true);
            let mut headers = reqwest::header::HeaderMap::new();
            headers.insert(reqwest::header::AUTHORIZATION, value);
            builder = builder.default_headers(headers);
        }
        None => {}
    }
    builder.build().map_err(|e| e.to_string())
}

/// What the poll knows of the camera.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CameraView {
    /// Whether the last read found the camera connected.
    pub connected: bool,
    /// The `UniqueID` its server lists for it, stripped of the whitespace
    /// around it, once read.
    pub unique_id: Option<String>,
    /// The sensor read since the camera last came back, when pier-cam
    /// renders it: the loop records only with one.
    pub sensor: Option<Sensor>,
}

impl CameraView {
    /// The sensor to record with, while the camera reads connected and its
    /// sensor, read since it came back, is one pier-cam renders.
    #[must_use]
    pub fn ready(&self) -> Option<Sensor> {
        self.sensor.filter(|_| self.connected)
    }
}

/// The poll of the camera, and the view it publishes.
pub struct CameraMonitor<C> {
    camera: Arc<C>,
    view: watch::Sender<CameraView>,
    board: Board,
    /// Whether the static properties were read since the camera last came
    /// back.
    fresh: AtomicBool,
}

impl<C: CameraDevice> CameraMonitor<C> {
    /// A poll of `camera`, publishing to the returned receiver and to
    /// `board`.
    pub fn new(camera: Arc<C>, board: Board) -> (Self, watch::Receiver<CameraView>) {
        let (view, receiver) = watch::channel(CameraView::default());
        (
            Self {
                camera,
                view,
                board,
                fresh: AtomicBool::new(false),
            },
            receiver,
        )
    }

    /// Read the camera's `Connected` once; on the first read that finds it
    /// connected, and on the first after it came back, read the `UniqueID`
    /// its server lists for it and its static properties. Publish what was
    /// read, and return whether the camera reads connected.
    pub async fn poll(&self) -> bool {
        let before = self.view.borrow().clone();
        let mut view = before.clone();
        view.connected = match self.camera.connected().await {
            Ok(connected) => connected,
            Err(error @ CallError::NotListed(_)) => {
                debug!(%error, "the camera is not listed");
                view.unique_id = None;
                false
            }
            Err(error) => {
                debug!(%error, "the camera does not answer");
                false
            }
        };
        if !view.connected {
            self.fresh.store(false, Ordering::SeqCst);
            view.sensor = None;
        } else if !self.fresh.load(Ordering::SeqCst) {
            match self.camera.identify().await {
                Ok(unique_id) => {
                    view.unique_id = Some(unique_id);
                    view.sensor = self.read_sensor().await;
                }
                Err(error @ CallError::NotListed(_)) => {
                    debug!(%error, "the camera is not listed");
                    view.connected = false;
                    view.unique_id = None;
                    view.sensor = None;
                }
                Err(error) => {
                    debug!(%error, "the camera's server list does not read; the next poll reads it again");
                    view.sensor = None;
                }
            }
        }
        if view.connected != before.connected {
            debug!(
                connected = view.connected,
                "the camera's connection changed"
            );
        }
        self.board.update(|status| {
            status.camera_connected = view.connected;
            status.unique_id.clone_from(&view.unique_id);
        });
        let connected = view.connected;
        self.view.send_replace(view);
        connected
    }

    /// The camera's sensor, read afresh: `None` when the read fails, to be
    /// tried again at the next poll, or when pier-cam does not render it,
    /// which is logged once each time the camera comes back.
    async fn read_sensor(&self) -> Option<Sensor> {
        match self.camera.sensor().await {
            Ok(sensor) => {
                self.fresh.store(true, Ordering::SeqCst);
                debug!(?sensor, "the camera's static properties read");
                match sensor.rendering() {
                    Ok(_) => Some(sensor),
                    Err(what) => {
                        warn!("the camera has {what}, which pier-cam does not render; no frame is taken until a camera it renders comes back");
                        None
                    }
                }
            }
            Err(error) => {
                debug!(%error, "the camera's static properties could not be read; the next poll reads them again");
                None
            }
        }
    }

    /// The capture loop found the camera not connected, or not answering,
    /// before an exposure: the loop waits for the poll to find it connected
    /// again, and the poll reads its static properties then.
    pub fn lost(&self) {
        self.fresh.store(false, Ordering::SeqCst);
        self.view.send_modify(|view| {
            view.connected = false;
            view.sensor = None;
        });
        self.board.update(|status| status.camera_connected = false);
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
