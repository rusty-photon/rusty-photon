//! The survey camera: a frame of the configured `sky-survey-camera`
//! instance pointed at a target (`docs/services/ui-htmx.md` § The survey
//! image).
//!
//! [`SurveyCamera`] is the seam the sky fragment renders through.
//! [`InstanceCamera`] takes a frame in the order the design gives — connect
//! the camera when it is not connected (a simulator: nothing physical
//! moves), point it at the centre with `POST /sky-survey/position` at
//! rotation 0, ask for the field with `POST /sky-survey/field` (the optics'
//! own for the survey image, four times its width for the framing view's
//! wider survey image), take a 1 s light exposure, wait for `ImageReady`,
//! read the frame, the plate scale and the survey's name and backend — one
//! frame at a time, since the camera has one pointing, one field and one
//! exposure in flight, within `survey_camera.timeout`.
//! [`AlpacaInstance`] is the instance itself, over the `ascom-alpaca`
//! client, which asks for `ImageArray` as `ImageBytes` as rp's reads of its
//! cameras do, and the `/sky-survey/` endpoints.

use std::sync::{Arc, PoisonError};
use std::time::Duration;

use ascom_alpaca::api::camera::CameraState;
use ascom_alpaca::api::{Camera, Devices};
use async_trait::async_trait;
use serde::de::DeserializeOwned;
use tracing::debug;

use crate::config::SurveyCameraConfig;
use crate::sky::{ImageProjection, SkyPoint};

/// The exposure asked of the camera. The simulator ignores the duration;
/// it sleeps no longer than it, so a short one keeps the frame quick.
const EXPOSURE: Duration = Duration::from_secs(1);

/// How often `ImageReady` is read while the exposure runs.
const READY_POLL: Duration = Duration::from_millis(250);

/// How long the TCP connect of a request may take: an address nothing
/// answers on fails here rather than at the frame's limit.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// A frame of the survey camera: `ImageArray` row 0 first, the frame's
/// northern edge, each row east to west, at the instance's plate scale.
#[derive(Debug, Clone, PartialEq)]
pub struct SurveyFrame {
    pub width_px: u32,
    pub height_px: u32,
    pub planes: Planes,
    /// Row-major: row 0 first, each row's pixels left to right; a colour
    /// frame's planes one after the other.
    pub pixels: Vec<i32>,
    pub arcsec_per_px_x: f64,
    pub arcsec_per_px_y: f64,
    /// The survey the frame shows, when the instance says.
    pub survey: Option<Survey>,
}

/// The planes of a frame's pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Planes {
    /// One, a black and white survey's.
    Grey,
    /// Red, green and blue, a colour survey's.
    Rgb,
}

impl Planes {
    /// How many there are.
    #[must_use]
    pub const fn count(self) -> usize {
        match self {
            Self::Grey => 1,
            Self::Rgb => 3,
        }
    }
}

/// The survey an instance renders, from `GET /sky-survey/survey`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct Survey {
    pub name: String,
    /// The service the instance asks for its cutouts: `hips2fits` or
    /// `skyview`.
    pub backend: String,
    /// The service to credit for the frames.
    pub credit: String,
}

impl Survey {
    /// The backend that answers a wide cutout in seconds, from which the
    /// framing view takes its wider survey image (target-framing.md D21).
    pub const HIPS2FITS: &'static str = "hips2fits";

    /// Whether the instance asks hips2fits for its cutouts.
    #[must_use]
    pub fn from_hips2fits(&self) -> bool {
        self.backend == Self::HIPS2FITS
    }
}

/// The field a frame is taken at, which the camera is asked for before its
/// exposure (`POST /sky-survey/field`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FrameField {
    /// The optics' own field: the survey image.
    Own,
    /// This many degrees along the sensor's width, at the sensor's pixel
    /// count: the framing view's wider survey image.
    Width(f64),
}

impl FrameField {
    /// `fov_x_deg` as the camera takes it: `null` for the optics' own.
    const fn fov_x_deg(self) -> Option<f64> {
        match self {
            Self::Own => None,
            Self::Width(width) => Some(width),
        }
    }
}

impl SurveyFrame {
    /// The frame's projection: the gnomonic image the camera renders at
    /// rotation 0, centred on the pointing it was taken at.
    #[must_use]
    pub const fn projection(&self, centre: SkyPoint) -> ImageProjection {
        ImageProjection {
            centre,
            width_px: self.width_px,
            height_px: self.height_px,
            arcsec_per_px_x: self.arcsec_per_px_x,
            arcsec_per_px_y: self.arcsec_per_px_y,
        }
    }
}

/// Why no survey image could be had, as the sky's caption says it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SurveyError {
    /// The instance did not answer, or its answer did not read.
    #[error("the survey camera is unreachable: {0}")]
    Unreachable(String),
    /// The instance's server lists no camera at the device number.
    #[error("the survey camera's server lists no camera at device number {0}")]
    NotListed(u32),
    /// The camera refused `Connected = true`.
    #[error("the survey camera refused to connect: {0}")]
    Connect(String),
    /// The camera refused the pointing.
    #[error("the survey camera refused the pointing: {0}")]
    Pointing(String),
    /// The camera refused the field.
    #[error("the survey camera refused the field: {0}")]
    Field(String),
    /// The camera refused the exposure.
    #[error("the survey camera refused the exposure: {0}")]
    Exposure(String),
    /// The exposure failed: the instance could not render the pointing,
    /// such as when the survey is unreachable from the rig.
    #[error("the survey camera's exposure failed: {0}")]
    Failed(String),
    /// No frame within `survey_camera.timeout`.
    #[error("the survey camera gave no frame within {}", humantime::format_duration(*.0))]
    Timeout(Duration),
    /// The frame came back in a shape the sky cannot be drawn on.
    #[error("the survey camera's frame cannot be drawn on: {0}")]
    Frame(String),
}

impl SurveyError {
    /// Whether asking again can help: not while the instance lists no
    /// camera at the number, or hands back a frame the sky cannot use,
    /// which only a change of configuration mends.
    #[must_use]
    pub const fn retry_helps(&self) -> bool {
        !matches!(self, Self::NotListed(_) | Self::Frame(_))
    }
}

/// The mockable seam: a frame of the configured instance pointed at
/// `centre`, at a field.
#[cfg_attr(test, mockall::automock)]
#[async_trait]
pub trait SurveyCamera: Send + Sync {
    /// A frame of the camera pointed at `centre` at `field`, one at a time.
    async fn frame(&self, centre: SkyPoint, field: FrameField) -> Result<SurveyFrame, SurveyError>;
    /// The survey the instance renders now, `GET /sky-survey/survey`,
    /// which takes no frame.
    async fn survey(&self) -> Result<Survey, SurveyError>;
}

/// A frame as the camera hands it back, before its plate scale is known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawFrame {
    pub width_px: u32,
    pub height_px: u32,
    pub planes: Planes,
    /// Row-major: row 0 first; a colour frame's planes one after the other.
    pub pixels: Vec<i32>,
}

/// The instance's derived optics, `GET /sky-survey/optics`.
#[derive(Debug, Clone, Copy, PartialEq, serde::Deserialize)]
pub struct Optics {
    pub plate_scale_x_arcsec: f64,
    pub plate_scale_y_arcsec: f64,
    pub width_px: u32,
    pub height_px: u32,
}

/// The calls a frame makes of the instance, in the order
/// [`InstanceCamera`] makes them.
#[async_trait]
pub trait Instance: Send + Sync {
    /// Whether the camera is connected.
    async fn connected(&self) -> Result<bool, SurveyError>;
    /// `Connected = true`.
    async fn connect(&self) -> Result<(), SurveyError>;
    /// Whether an exposure is still in flight: one a frame gave up on at
    /// its limit, still fetching its cutout.
    async fn exposing(&self) -> Result<bool, SurveyError>;
    /// `POST /sky-survey/position` at `centre`, rotation 0.
    async fn point(&self, centre: SkyPoint) -> Result<(), SurveyError>;
    /// `POST /sky-survey/field` of `field`.
    async fn set_field(&self, field: FrameField) -> Result<(), SurveyError>;
    /// `StartExposure` of a light frame.
    async fn start_exposure(&self, duration: Duration) -> Result<(), SurveyError>;
    /// Whether the frame is ready; [`SurveyError::Failed`] once the
    /// exposure has failed.
    async fn frame_ready(&self) -> Result<bool, SurveyError>;
    /// `ImageArray`.
    async fn read_frame(&self) -> Result<RawFrame, SurveyError>;
    /// `GET /sky-survey/optics`.
    async fn optics(&self) -> Result<Optics, SurveyError>;
    /// `GET /sky-survey/survey`.
    async fn survey(&self) -> Result<Survey, SurveyError>;
}

/// The survey camera over an [`Instance`]: one frame at a time, each
/// within `timeout`.
pub struct InstanceCamera<I> {
    instance: I,
    timeout: Duration,
    one_at_a_time: tokio::sync::Mutex<()>,
}

impl<I: Instance> InstanceCamera<I> {
    /// The camera over `instance`, a frame given `timeout` from pointing to
    /// reading.
    pub const fn new(instance: I, timeout: Duration) -> Self {
        Self {
            instance,
            timeout,
            one_at_a_time: tokio::sync::Mutex::const_new(()),
        }
    }

    async fn take(&self, centre: SkyPoint, field: FrameField) -> Result<SurveyFrame, SurveyError> {
        if !self.instance.connected().await? {
            debug!("connecting the survey camera");
            self.instance.connect().await?;
        }
        while self.instance.exposing().await? {
            debug!("waiting for the survey camera's exposure in flight");
            tokio::time::sleep(READY_POLL).await;
        }
        debug!(
            ra_deg = centre.ra_deg,
            dec_deg = centre.dec_deg,
            "pointing the survey camera"
        );
        self.instance.point(centre).await?;
        debug!(?field, "asking the survey camera for the field");
        self.instance.set_field(field).await?;
        self.instance.start_exposure(EXPOSURE).await?;
        while !self.instance.frame_ready().await? {
            tokio::time::sleep(READY_POLL).await;
        }
        let frame = self.instance.read_frame().await?;
        let optics = self.instance.optics().await?;
        if (frame.width_px, frame.height_px) != (optics.width_px, optics.height_px) {
            return Err(SurveyError::Frame(format!(
                "the frame is {} × {} px, not the {} × {} px of the camera's optics",
                frame.width_px, frame.height_px, optics.width_px, optics.height_px
            )));
        }
        // The caption alone needs the survey: a frame is worth drawing
        // without it.
        let survey = self
            .instance
            .survey()
            .await
            .inspect_err(|error| debug!(%error, "the survey camera names no survey"))
            .ok();
        debug!(
            width_px = frame.width_px,
            height_px = frame.height_px,
            "took a survey frame"
        );
        Ok(SurveyFrame {
            width_px: frame.width_px,
            height_px: frame.height_px,
            planes: frame.planes,
            pixels: frame.pixels,
            arcsec_per_px_x: optics.plate_scale_x_arcsec,
            arcsec_per_px_y: optics.plate_scale_y_arcsec,
            survey,
        })
    }
}

#[async_trait]
impl<I: Instance> SurveyCamera for InstanceCamera<I> {
    /// A frame given up on at the limit is left to finish, and the next
    /// frame waits for it within its own limit before pointing the camera,
    /// which takes no second exposure while one is in flight. The cutout it
    /// fetches lands in the instance's cache, where the next frame of the
    /// pointing finds it.
    async fn frame(&self, centre: SkyPoint, field: FrameField) -> Result<SurveyFrame, SurveyError> {
        let _turn = self.one_at_a_time.lock().await;
        tokio::time::timeout(self.timeout, self.take(centre, field))
            .await
            .unwrap_or(Err(SurveyError::Timeout(self.timeout)))
    }

    async fn survey(&self) -> Result<Survey, SurveyError> {
        self.instance.survey().await
    }
}

/// How many frames [`KeptFrames`] keeps: about 4 MB each for a
/// 1200 × 800 instance, 12 MB (some 370 MB in all) for one in colour.
pub const KEPT_FRAMES: usize = 32;

/// A survey camera that keeps the last frames it took, by their pointing
/// and field.
///
/// The targets list's thumbnails, the review page's sky and the framing
/// view draw a pointing's frame once taken without a second exposure
/// (`docs/services/ui-htmx.md` § The survey image, *Keeping frames*),
/// while the instance renders the survey the frame shows. The frame used
/// longest ago goes when one more than `capacity` comes; a frame that
/// fails is not kept.
pub struct KeptFrames<C> {
    camera: C,
    capacity: usize,
    /// The frames kept, by their pointing and field, the one used most
    /// recently last.
    kept: std::sync::Mutex<Vec<(FrameKey, SurveyFrame)>>,
    /// Held while a frame the BFF does not hold is taken, so a second ask
    /// for the same pointing and field waits for it and is answered with it.
    taking: tokio::sync::Mutex<()>,
}

/// A pointing and a field as [`KeptFrames`] tells them from another: the
/// coordinates' bits and the width's, `None` for the optics' own, since a
/// frame is used again only for the very pointing and field it was taken
/// at.
type FrameKey = (u64, u64, Option<u64>);

fn frame_key(centre: SkyPoint, field: FrameField) -> FrameKey {
    (
        centre.ra_deg.to_bits(),
        centre.dec_deg.to_bits(),
        field.fov_x_deg().map(f64::to_bits),
    )
}

impl<C> KeptFrames<C> {
    /// `camera`, keeping its last `capacity` frames.
    pub const fn new(camera: C, capacity: usize) -> Self {
        Self {
            camera,
            capacity,
            kept: std::sync::Mutex::new(Vec::new()),
            taking: tokio::sync::Mutex::const_new(()),
        }
    }

    /// The frame kept for `key`, made the one used most recently.
    fn kept(&self, key: FrameKey) -> Option<SurveyFrame> {
        let mut kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        let index = kept.iter().position(|(held, _)| *held == key)?;
        let entry = kept.remove(index);
        let frame = entry.1.clone();
        kept.push(entry);
        drop(kept);
        Some(frame)
    }

    /// Keep `frame` for `key`, in place of any frame kept for it, letting
    /// the frame used longest ago go past the capacity.
    fn keep(&self, key: FrameKey, frame: SurveyFrame) {
        let mut kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        kept.retain(|(held, _)| *held != key);
        kept.push((key, frame));
        let over = kept.len().saturating_sub(self.capacity);
        kept.drain(..over);
    }
}

impl<C: SurveyCamera> KeptFrames<C> {
    /// The frame kept for `key` while the instance renders the survey it
    /// shows; `None` when none is kept, or the instance now renders
    /// another survey, which lets the kept frame go. A frame stands while
    /// the instance cannot say which survey it renders.
    async fn kept_current(&self, key: FrameKey) -> Option<SurveyFrame> {
        let frame = self.kept(key)?;
        match self.camera.survey().await {
            Ok(now) if frame.survey.as_ref() != Some(&now) => {
                debug!(survey = %now.name, "the instance renders another survey; the kept frame goes");
                self.kept
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .retain(|(held, _)| *held != key);
                None
            }
            _ => Some(frame),
        }
    }
}

#[async_trait]
impl<C: SurveyCamera> SurveyCamera for KeptFrames<C> {
    async fn survey(&self) -> Result<Survey, SurveyError> {
        self.camera.survey().await
    }

    async fn frame(&self, centre: SkyPoint, field: FrameField) -> Result<SurveyFrame, SurveyError> {
        let key = frame_key(centre, field);
        if let Some(frame) = self.kept_current(key).await {
            debug!(
                ra_deg = centre.ra_deg,
                dec_deg = centre.dec_deg,
                ?field,
                "a kept survey frame"
            );
            return Ok(frame);
        }
        let _taking = self.taking.lock().await;
        if let Some(frame) = self.kept_current(key).await {
            return Ok(frame);
        }
        let frame = self.camera.frame(centre, field).await?;
        self.keep(key, frame.clone());
        Ok(frame)
    }
}

/// The survey camera the configuration names, or `None` when it names
/// none.
///
/// # Errors
///
/// A message naming `survey_camera` when its HTTP client cannot be built:
/// a CA file that does not read, for one.
pub fn from_config(config: &SurveyCameraConfig) -> Result<Option<Arc<dyn SurveyCamera>>, String> {
    let Some(url) = &config.url else {
        return Ok(None);
    };
    let instance = AlpacaInstance::new(config, url.base())
        .map_err(|e| format!("survey_camera: the camera's client: {e}"))?;
    Ok(Some(Arc::new(KeptFrames::new(
        InstanceCamera::new(instance, config.timeout.duration()),
        KEPT_FRAMES,
    ))))
}

/// The `sky-survey-camera` instance, through the `ascom-alpaca` client and
/// the `/sky-survey/` endpoints.
pub struct AlpacaInstance {
    client: ascom_alpaca::Client,
    http: reqwest::Client,
    base: reqwest::Url,
    device_number: u32,
    /// The camera as its server listed it at the frame's first call.
    camera: std::sync::Mutex<Option<Arc<dyn Camera>>>,
}

impl AlpacaInstance {
    /// A client of the instance at `base`, trusting `ca_cert_path` alone
    /// when it is set, presenting `auth` only over verified HTTPS, as
    /// `rp-mcp-client` presents a credential.
    fn new(config: &SurveyCameraConfig, base: &reqwest::Url) -> Result<Self, String> {
        let ca = config.ca_cert_path.as_deref();
        let auth = config
            .auth
            .as_ref()
            .map(|auth| rp_mcp_client::ClientAuthConfig {
                username: auth.username.clone(),
                password: auth.password.clone(),
            });
        let mut builder = rusty_photon_tls::client::client_builder(ca)
            .map_err(|e| e.to_string())?
            .user_agent("rusty-photon-ui-htmx")
            .connect_timeout(CONNECT_TIMEOUT);
        if let Some(header) = rp_mcp_client::basic_authorization(base.as_str(), auth.as_ref(), ca)
            .map_err(|e| e.to_string())?
        {
            let mut headers = reqwest::header::HeaderMap::new();
            headers.insert(reqwest::header::AUTHORIZATION, header);
            builder = builder.default_headers(headers);
        }
        let http = builder.build().map_err(|e| e.to_string())?;
        let client = ascom_alpaca::Client::new_with_client(base.clone(), http.clone())
            .map_err(|e| e.to_string())?;
        Ok(Self {
            client,
            http,
            base: base.clone(),
            device_number: config.device_number,
            camera: std::sync::Mutex::new(None),
        })
    }

    fn camera(&self) -> Result<Arc<dyn Camera>, SurveyError> {
        self.camera
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .ok_or_else(|| SurveyError::Unreachable("its server has not listed it".to_string()))
    }

    /// The camera at the device number in the server's list, kept for the
    /// frame's other calls.
    async fn list(&self) -> Result<Arc<dyn Camera>, SurveyError> {
        let devices = self
            .client
            .get_devices()
            .await
            .map_err(|e| SurveyError::Unreachable(format!("{e:#}")))?
            .collect::<Devices>();
        let index = usize::try_from(self.device_number).unwrap_or(usize::MAX);
        let camera = devices
            .get::<dyn Camera>(index)
            .ok_or(SurveyError::NotListed(self.device_number))?;
        *self.camera.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&camera));
        Ok(camera)
    }

    fn endpoint(&self, path: &str) -> Result<reqwest::Url, SurveyError> {
        self.base
            .join(path)
            .map_err(|e| SurveyError::Unreachable(e.to_string()))
    }

    /// The JSON the instance answers `GET` of `path` with; `what` names it
    /// where it does not read.
    async fn get<T: DeserializeOwned>(&self, path: &str, what: &str) -> Result<T, SurveyError> {
        let response = self
            .http
            .get(self.endpoint(path)?)
            .send()
            .await
            .map_err(|e| SurveyError::Unreachable(e.to_string()))?
            .error_for_status()
            .map_err(|e| SurveyError::Unreachable(e.to_string()))?;
        response
            .json::<T>()
            .await
            .map_err(|e| SurveyError::Unreachable(format!("its {what} does not read: {e}")))
    }
}

#[async_trait]
impl Instance for AlpacaInstance {
    async fn connected(&self) -> Result<bool, SurveyError> {
        self.list()
            .await?
            .connected()
            .await
            .map_err(|e| SurveyError::Unreachable(e.to_string()))
    }

    async fn connect(&self) -> Result<(), SurveyError> {
        self.camera()?
            .set_connected(true)
            .await
            .map_err(|e| SurveyError::Connect(e.to_string()))
    }

    async fn exposing(&self) -> Result<bool, SurveyError> {
        self.camera()?
            .camera_state()
            .await
            .map(|state| state == CameraState::Exposing)
            .map_err(|e| SurveyError::Unreachable(e.to_string()))
    }

    async fn point(&self, centre: SkyPoint) -> Result<(), SurveyError> {
        let response = self
            .http
            .post(self.endpoint("sky-survey/position")?)
            .json(&serde_json::json!({
                "ra": centre.ra_deg,
                "dec": centre.dec_deg,
                "rotation": 0.0
            }))
            .send()
            .await
            .map_err(|e| SurveyError::Unreachable(e.to_string()))?;
        let status = response.status();
        if status.is_success() {
            return Ok(());
        }
        let body = response.text().await.unwrap_or_default();
        Err(SurveyError::Pointing(format!("{status}: {}", body.trim())))
    }

    async fn set_field(&self, field: FrameField) -> Result<(), SurveyError> {
        let response = self
            .http
            .post(self.endpoint("sky-survey/field")?)
            .json(&serde_json::json!({ "fov_x_deg": field.fov_x_deg() }))
            .send()
            .await
            .map_err(|e| SurveyError::Unreachable(e.to_string()))?;
        let status = response.status();
        if status.is_success() {
            return Ok(());
        }
        let body = response.text().await.unwrap_or_default();
        Err(SurveyError::Field(format!("{status}: {}", body.trim())))
    }

    async fn start_exposure(&self, duration: Duration) -> Result<(), SurveyError> {
        self.camera()?
            .start_exposure(duration, true)
            .await
            .map_err(|e| SurveyError::Exposure(e.to_string()))
    }

    /// A frame not yet ready is read with the camera's state: `Error` is a
    /// failed exposure, whose reason `ImageArray` gives.
    async fn frame_ready(&self) -> Result<bool, SurveyError> {
        let camera = self.camera()?;
        if camera
            .image_ready()
            .await
            .map_err(|e| SurveyError::Failed(e.to_string()))?
        {
            return Ok(true);
        }
        match camera.camera_state().await {
            Ok(CameraState::Error) => Err(SurveyError::Failed(match camera.image_array().await {
                Err(e) => e.to_string(),
                Ok(_) => "the camera reports an error".to_string(),
            })),
            Ok(_) => Ok(false),
            Err(e) => Err(SurveyError::Failed(e.to_string())),
        }
    }

    async fn read_frame(&self) -> Result<RawFrame, SurveyError> {
        let image = self
            .camera()?
            .image_array()
            .await
            .map_err(|e| SurveyError::Failed(e.to_string()))?;
        let (width, height, planes) = image.dim();
        let planes = match planes {
            1 => Planes::Grey,
            3 => Planes::Rgb,
            _ => {
                return Err(SurveyError::Frame(format!(
                    "the frame has {planes} planes, neither one nor three"
                )))
            }
        };
        let (Ok(width_px), Ok(height_px)) = (u32::try_from(width), u32::try_from(height)) else {
            return Err(SurveyError::Frame(format!(
                "the frame is {width} × {height} px"
            )));
        };
        // `ImageArray` is indexed `[x][y][plane]`; its axes turned over put
        // the plane outermost, then `y`, so its elements come plane by
        // plane, each in row order, row 0 first.
        let pixels = image.t().iter().copied().collect();
        Ok(RawFrame {
            width_px,
            height_px,
            planes,
            pixels,
        })
    }

    async fn optics(&self) -> Result<Optics, SurveyError> {
        self.get("sky-survey/optics", "geometry").await
    }

    async fn survey(&self) -> Result<Survey, SurveyError> {
        self.get("sky-survey/survey", "survey").await
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    use super::*;

    /// How the stub's exposure ends.
    #[derive(Debug, Clone)]
    enum Ending {
        /// Ready after this many reads of `ImageReady` that find it not.
        ReadyAfter(usize),
        /// Never ready.
        Never,
        /// Failed with this reason.
        Fails(String),
    }

    /// A scripted instance that records the calls a frame makes of it.
    struct StubInstance {
        connected: bool,
        pointing: Result<(), SurveyError>,
        field: Result<(), SurveyError>,
        exposure: Result<(), SurveyError>,
        ending: Ending,
        frame_px: (u32, u32),
        optics_px: (u32, u32),
        survey: Result<Survey, SurveyError>,
        /// How long the exposure's start takes, so two frames would
        /// overlap if nothing held them apart.
        start_takes: Duration,
        /// How many reads of the camera's state find an exposure in
        /// flight before it ends.
        exposing_for: usize,
        exposing_reads: AtomicUsize,
        calls: Mutex<Vec<String>>,
        polls: AtomicUsize,
        in_flight: AtomicUsize,
        most_in_flight: AtomicUsize,
    }

    impl StubInstance {
        fn new() -> Self {
            Self {
                connected: true,
                pointing: Ok(()),
                field: Ok(()),
                exposure: Ok(()),
                ending: Ending::ReadyAfter(2),
                frame_px: (4, 3),
                optics_px: (4, 3),
                survey: Ok(dss2()),
                start_takes: Duration::ZERO,
                exposing_for: 0,
                exposing_reads: AtomicUsize::new(0),
                calls: Mutex::new(Vec::new()),
                polls: AtomicUsize::new(0),
                in_flight: AtomicUsize::new(0),
                most_in_flight: AtomicUsize::new(0),
            }
        }

        fn call(&self, name: &str) {
            self.calls.lock().unwrap().push(name.to_string());
        }
    }

    #[async_trait]
    impl Instance for StubInstance {
        async fn connected(&self) -> Result<bool, SurveyError> {
            self.call("connected");
            let now = self
                .in_flight
                .fetch_add(1, Ordering::SeqCst)
                .checked_add(1)
                .unwrap();
            self.most_in_flight.fetch_max(now, Ordering::SeqCst);
            Ok(self.connected)
        }

        async fn connect(&self) -> Result<(), SurveyError> {
            self.call("connect");
            Ok(())
        }

        async fn exposing(&self) -> Result<bool, SurveyError> {
            self.call("exposing");
            Ok(self.exposing_reads.fetch_add(1, Ordering::SeqCst) < self.exposing_for)
        }

        async fn point(&self, centre: SkyPoint) -> Result<(), SurveyError> {
            self.call(&format!("point {} {}", centre.ra_deg, centre.dec_deg));
            self.pointing.clone()
        }

        async fn set_field(&self, field: FrameField) -> Result<(), SurveyError> {
            self.call(&match field {
                FrameField::Own => "field null".to_string(),
                FrameField::Width(width) => format!("field {width}"),
            });
            self.field.clone()
        }

        async fn start_exposure(&self, duration: Duration) -> Result<(), SurveyError> {
            self.call(&format!("start_exposure {}", duration.as_secs_f64()));
            tokio::time::sleep(self.start_takes).await;
            self.exposure.clone()
        }

        async fn frame_ready(&self) -> Result<bool, SurveyError> {
            let polls = self.polls.fetch_add(1, Ordering::SeqCst);
            match &self.ending {
                Ending::ReadyAfter(not_ready) => Ok(polls >= *not_ready),
                Ending::Never => Ok(false),
                Ending::Fails(reason) => Err(SurveyError::Failed(reason.clone())),
            }
        }

        async fn read_frame(&self) -> Result<RawFrame, SurveyError> {
            self.call("read_frame");
            let (width_px, height_px) = self.frame_px;
            Ok(RawFrame {
                width_px,
                height_px,
                planes: Planes::Grey,
                pixels: (0..i32::try_from(width_px.checked_mul(height_px).unwrap()).unwrap())
                    .collect(),
            })
        }

        async fn optics(&self) -> Result<Optics, SurveyError> {
            self.call("optics");
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
            Ok(Optics {
                plate_scale_x_arcsec: 48.0,
                plate_scale_y_arcsec: 47.5,
                width_px: self.optics_px.0,
                height_px: self.optics_px.1,
            })
        }

        async fn survey(&self) -> Result<Survey, SurveyError> {
            self.call("survey");
            self.survey.clone()
        }
    }

    fn dss2() -> Survey {
        Survey {
            name: "CDS/P/DSS2/color".to_string(),
            backend: "hips2fits".to_string(),
            credit: "CDS hips2fits".to_string(),
        }
    }

    const CENTRE: SkyPoint = SkyPoint {
        ra_deg: 10.5,
        dec_deg: 41.25,
    };

    fn camera(instance: StubInstance) -> InstanceCamera<StubInstance> {
        InstanceCamera::new(instance, Duration::from_secs(30))
    }

    fn calls(camera: &InstanceCamera<StubInstance>) -> Vec<String> {
        camera.instance.calls.lock().unwrap().clone()
    }

    #[tokio::test(start_paused = true)]
    async fn the_pointing_is_sent_before_the_exposure_and_the_frame_read_after() {
        let camera = camera(StubInstance::new());
        let frame = camera.frame(CENTRE, FrameField::Own).await.unwrap();
        assert_eq!(
            calls(&camera),
            [
                "connected",
                "exposing",
                "point 10.5 41.25",
                "field null",
                "start_exposure 1",
                "read_frame",
                "optics",
                "survey"
            ]
        );
        assert_eq!((frame.width_px, frame.height_px), (4, 3));
        assert_eq!(frame.pixels, (0..12).collect::<Vec<i32>>());
        assert_eq!((frame.arcsec_per_px_x, frame.arcsec_per_px_y), (48.0, 47.5));
        assert_eq!(frame.survey, Some(dss2()));
    }

    #[tokio::test(start_paused = true)]
    async fn a_frame_whose_survey_cannot_be_read_is_kept() {
        let camera = camera(StubInstance {
            survey: Err(SurveyError::Unreachable("404 Not Found".to_string())),
            ..StubInstance::new()
        });
        let frame = camera.frame(CENTRE, FrameField::Own).await.unwrap();
        assert_eq!(frame.survey, None);
        assert_eq!(frame.pixels.len(), 12);
    }

    #[tokio::test(start_paused = true)]
    async fn a_camera_not_connected_is_connected_first() {
        let camera = camera(StubInstance {
            connected: false,
            ..StubInstance::new()
        });
        camera.frame(CENTRE, FrameField::Own).await.unwrap();
        assert_eq!(
            calls(&camera)[..4],
            ["connected", "connect", "exposing", "point 10.5 41.25"]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_exposure_still_in_flight_is_waited_for_before_pointing() {
        let camera = camera(StubInstance {
            exposing_for: 2,
            ..StubInstance::new()
        });
        camera.frame(CENTRE, FrameField::Own).await.unwrap();
        assert_eq!(
            calls(&camera)[..7],
            [
                "connected",
                "exposing",
                "exposing",
                "exposing",
                "point 10.5 41.25",
                "field null",
                "start_exposure 1"
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_exposure_in_flight_past_the_limit_is_a_timeout_with_no_pointing() {
        let camera = camera(StubInstance {
            exposing_for: usize::MAX,
            ..StubInstance::new()
        });
        let error = camera.frame(CENTRE, FrameField::Own).await.unwrap_err();
        assert_eq!(error, SurveyError::Timeout(Duration::from_secs(30)));
        assert!(
            !calls(&camera).iter().any(|c| c.starts_with("point")),
            "{:?}",
            calls(&camera)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_pointing_takes_no_exposure_and_says_so() {
        let camera = camera(StubInstance {
            pointing: Err(SurveyError::Pointing(
                "409 Conflict: not connected".to_string(),
            )),
            ..StubInstance::new()
        });
        let error = camera.frame(CENTRE, FrameField::Own).await.unwrap_err();
        assert_eq!(
            error.to_string(),
            "the survey camera refused the pointing: 409 Conflict: not connected"
        );
        assert!(error.retry_helps());
        assert!(
            !calls(&camera)
                .iter()
                .any(|c| c.starts_with("start_exposure")),
            "{:?}",
            calls(&camera)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_wider_frame_asks_for_its_width_before_the_exposure() {
        let camera = camera(StubInstance::new());
        camera
            .frame(CENTRE, FrameField::Width(63.96))
            .await
            .unwrap();
        assert_eq!(
            calls(&camera)[2..5],
            ["point 10.5 41.25", "field 63.96", "start_exposure 1"]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_field_takes_no_exposure_and_says_so() {
        let camera = camera(StubInstance {
            field: Err(SurveyError::Field(
                "400 Bad Request: fov_x_deg 190 is not a field in (0, 180] degrees".to_string(),
            )),
            ..StubInstance::new()
        });
        let error = camera
            .frame(CENTRE, FrameField::Width(190.0))
            .await
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "the survey camera refused the field: 400 Bad Request: fov_x_deg 190 is not a field in (0, 180] degrees"
        );
        assert!(error.retry_helps());
        assert!(
            !calls(&camera)
                .iter()
                .any(|c| c.starts_with("start_exposure")),
            "{:?}",
            calls(&camera)
        );
    }

    #[test]
    fn a_survey_reads_its_backend_and_says_whether_it_is_hips2fits() {
        let survey: Survey = serde_json::from_str(
            r#"{"name": "DSS2 Red", "backend": "skyview", "color": false, "credit": "NASA SkyView"}"#,
        )
        .unwrap();
        assert!(!survey.from_hips2fits());
        assert!(dss2().from_hips2fits());
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_exposure_says_so() {
        let camera = camera(StubInstance {
            exposure: Err(SurveyError::Exposure("exposure in flight".to_string())),
            ..StubInstance::new()
        });
        let error = camera.frame(CENTRE, FrameField::Own).await.unwrap_err();
        assert_eq!(
            error.to_string(),
            "the survey camera refused the exposure: exposure in flight"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_exposure_says_why() {
        let camera = camera(StubInstance {
            ending: Ending::Fails("survey returned status 503".to_string()),
            ..StubInstance::new()
        });
        let error = camera.frame(CENTRE, FrameField::Own).await.unwrap_err();
        assert_eq!(
            error.to_string(),
            "the survey camera's exposure failed: survey returned status 503"
        );
        assert!(error.retry_helps());
    }

    #[tokio::test(start_paused = true)]
    async fn a_frame_not_ready_within_the_limit_is_a_timeout() {
        let camera = camera(StubInstance {
            ending: Ending::Never,
            ..StubInstance::new()
        });
        let error = camera.frame(CENTRE, FrameField::Own).await.unwrap_err();
        assert_eq!(error, SurveyError::Timeout(Duration::from_secs(30)));
        assert_eq!(
            error.to_string(),
            "the survey camera gave no frame within 30s"
        );
        assert!(error.retry_helps());
    }

    #[tokio::test(start_paused = true)]
    async fn a_frame_that_is_not_the_optics_size_cannot_be_drawn_on() {
        let camera = camera(StubInstance {
            frame_px: (2, 3),
            ..StubInstance::new()
        });
        let error = camera.frame(CENTRE, FrameField::Own).await.unwrap_err();
        assert!(
            matches!(&error, SurveyError::Frame(why) if why.contains("2 × 3 px")),
            "{error:?}"
        );
        assert!(!error.retry_helps());
    }

    #[tokio::test(start_paused = true)]
    async fn frames_are_taken_one_at_a_time() {
        let camera = camera(StubInstance {
            start_takes: Duration::from_secs(1),
            ..StubInstance::new()
        });
        let (first, second) = tokio::join!(
            camera.frame(CENTRE, FrameField::Own),
            camera.frame(CENTRE, FrameField::Own)
        );
        first.unwrap();
        second.unwrap();
        assert_eq!(camera.instance.most_in_flight.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn asking_again_cannot_help_a_camera_the_server_does_not_list() {
        assert!(!SurveyError::NotListed(1).retry_helps());
        assert!(SurveyError::Unreachable("refused".to_string()).retry_helps());
        assert!(SurveyError::Connect("no".to_string()).retry_helps());
    }

    #[test]
    fn a_configuration_naming_no_instance_has_no_survey_camera() {
        assert!(from_config(&SurveyCameraConfig::default())
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn an_instance_nothing_answers_at_is_unreachable() {
        // Port 1 refuses deterministically, the repo's unreachable-target
        // convention.
        let config: SurveyCameraConfig =
            serde_json::from_value(serde_json::json!({ "url": "http://127.0.0.1:1" })).unwrap();
        let camera = from_config(&config).unwrap().unwrap();
        let error = camera.frame(CENTRE, FrameField::Own).await.unwrap_err();
        assert!(matches!(error, SurveyError::Unreachable(_)), "{error:?}");
    }

    /// A camera that answers a pointing, after `takes`, with a frame of one
    /// pixel holding how many frames it has taken, or fails for the
    /// pointing `fails` names; `asked` counts every ask, and `fields` keeps
    /// the field of each.
    struct CountingCamera {
        asked: AtomicUsize,
        taken: AtomicUsize,
        takes: Duration,
        fails: Option<SkyPoint>,
        /// The survey the instance says it renders, `None` when it cannot
        /// say.
        renders: Mutex<Option<Survey>>,
        fields: Mutex<Vec<FrameField>>,
    }

    impl CountingCamera {
        fn new(takes: Duration, fails: Option<SkyPoint>) -> Self {
            Self {
                asked: AtomicUsize::new(0),
                taken: AtomicUsize::new(0),
                takes,
                fails,
                renders: Mutex::new(Some(survey_named("DSS2 Red"))),
                fields: Mutex::new(Vec::new()),
            }
        }

        fn renders(&self) -> Option<Survey> {
            self.renders.lock().unwrap().clone()
        }
    }

    fn survey_named(name: &str) -> Survey {
        Survey {
            name: name.to_string(),
            backend: "skyview".to_string(),
            credit: "NASA SkyView".to_string(),
        }
    }

    #[async_trait]
    impl SurveyCamera for CountingCamera {
        async fn frame(
            &self,
            centre: SkyPoint,
            field: FrameField,
        ) -> Result<SurveyFrame, SurveyError> {
            self.asked.fetch_add(1, Ordering::SeqCst);
            self.fields.lock().unwrap().push(field);
            tokio::time::sleep(self.takes).await;
            if self.fails == Some(centre) {
                return Err(SurveyError::Unreachable("down".to_string()));
            }
            let taken = self.taken.fetch_add(1, Ordering::SeqCst) + 1;
            Ok(SurveyFrame {
                width_px: 1,
                height_px: 1,
                pixels: vec![i32::try_from(taken).unwrap()],
                planes: Planes::Grey,
                survey: self.renders(),
                arcsec_per_px_x: 48.0,
                arcsec_per_px_y: 48.0,
            })
        }

        async fn survey(&self) -> Result<Survey, SurveyError> {
            self.renders()
                .ok_or_else(|| SurveyError::Unreachable("no survey".to_string()))
        }
    }

    fn pointing(ra_deg: f64) -> SkyPoint {
        SkyPoint {
            ra_deg,
            dec_deg: 41.25,
        }
    }

    /// The number the counting camera wrote into a frame: which frame it was.
    fn which(frame: &SurveyFrame) -> i32 {
        frame.pixels[0]
    }

    #[tokio::test]
    async fn a_kept_pointing_takes_no_second_frame() {
        let kept = KeptFrames::new(CountingCamera::new(Duration::ZERO, None), 2);
        let first = kept.frame(pointing(10.0), FrameField::Own).await.unwrap();
        let again = kept.frame(pointing(10.0), FrameField::Own).await.unwrap();
        assert_eq!((which(&first), which(&again)), (1, 1));
        assert_eq!(kept.camera.taken.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn the_frame_used_longest_ago_goes_past_the_capacity() {
        let kept = KeptFrames::new(CountingCamera::new(Duration::ZERO, None), 2);
        for ra_deg in [10.0, 20.0, 10.0, 30.0] {
            kept.frame(pointing(ra_deg), FrameField::Own).await.unwrap();
        }
        // 10 was used after 20, so 20 went when 30 came.
        assert_eq!(
            which(&kept.frame(pointing(10.0), FrameField::Own).await.unwrap()),
            1
        );
        assert_eq!(
            which(&kept.frame(pointing(30.0), FrameField::Own).await.unwrap()),
            3
        );
        assert_eq!(
            which(&kept.frame(pointing(20.0), FrameField::Own).await.unwrap()),
            4
        );
    }

    #[tokio::test]
    async fn a_failed_frame_is_not_kept() {
        let kept = KeptFrames::new(CountingCamera::new(Duration::ZERO, Some(pointing(10.0))), 2);
        kept.frame(pointing(10.0), FrameField::Own)
            .await
            .unwrap_err();
        kept.frame(pointing(10.0), FrameField::Own)
            .await
            .unwrap_err();
        assert_eq!(kept.camera.asked.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn two_asks_for_one_pointing_take_one_frame() {
        let kept = KeptFrames::new(CountingCamera::new(Duration::from_millis(50), None), 2);
        let (first, second) = tokio::join!(
            kept.frame(pointing(10.0), FrameField::Own),
            kept.frame(pointing(10.0), FrameField::Own)
        );
        assert_eq!((which(&first.unwrap()), which(&second.unwrap())), (1, 1));
        assert_eq!(kept.camera.asked.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_wider_frame_of_a_pointing_is_kept_apart_from_its_survey_image() {
        let kept = KeptFrames::new(CountingCamera::new(Duration::ZERO, None), 4);
        let wider = FrameField::Width(63.96);
        let own = kept.frame(pointing(10.0), FrameField::Own).await.unwrap();
        let far = kept.frame(pointing(10.0), wider).await.unwrap();
        assert_eq!((which(&own), which(&far)), (1, 2));
        assert_eq!(which(&kept.frame(pointing(10.0), wider).await.unwrap()), 2);
        assert_eq!(
            which(&kept.frame(pointing(10.0), FrameField::Own).await.unwrap()),
            1
        );
        assert_eq!(
            *kept.camera.fields.lock().unwrap(),
            [FrameField::Own, wider]
        );
        let other = kept
            .frame(pointing(10.0), FrameField::Width(60.0))
            .await
            .unwrap();
        assert_eq!(which(&other), 3);
    }

    #[tokio::test]
    async fn two_asks_for_one_pointing_and_field_take_one_frame() {
        let kept = KeptFrames::new(CountingCamera::new(Duration::from_millis(50), None), 2);
        let wider = FrameField::Width(63.96);
        let (first, second) = tokio::join!(
            kept.frame(pointing(10.0), wider),
            kept.frame(pointing(10.0), wider)
        );
        assert_eq!((which(&first.unwrap()), which(&second.unwrap())), (1, 1));
        assert_eq!(kept.camera.asked.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_kept_frame_goes_once_the_instance_renders_another_survey() {
        let kept = KeptFrames::new(CountingCamera::new(Duration::ZERO, None), 2);
        assert_eq!(
            which(&kept.frame(pointing(10.0), FrameField::Own).await.unwrap()),
            1
        );
        assert_eq!(
            which(&kept.frame(pointing(10.0), FrameField::Own).await.unwrap()),
            1
        );
        *kept.camera.renders.lock().unwrap() = Some(survey_named("DSS2 colour"));
        let anew = kept.frame(pointing(10.0), FrameField::Own).await.unwrap();
        assert_eq!(
            (which(&anew), anew.survey),
            (2, Some(survey_named("DSS2 colour")))
        );
        assert_eq!(
            which(&kept.frame(pointing(10.0), FrameField::Own).await.unwrap()),
            2
        );
    }

    #[tokio::test]
    async fn a_kept_frame_stands_while_the_instance_cannot_say_its_survey() {
        let kept = KeptFrames::new(CountingCamera::new(Duration::ZERO, None), 2);
        kept.frame(pointing(10.0), FrameField::Own).await.unwrap();
        *kept.camera.renders.lock().unwrap() = None;
        assert_eq!(
            which(&kept.frame(pointing(10.0), FrameField::Own).await.unwrap()),
            1
        );
        assert_eq!(kept.camera.taken.load(Ordering::SeqCst), 1);
    }
}
