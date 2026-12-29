//! A camera behind a flat panel, and a safety monitor, simulated in the
//! test's own process and served over Alpaca.
//!
//! The camera's frames follow from its exposure and the panel: light
//! arrives at a rate in proportion to the panel's brightness while the
//! cover is closed, a pixel at a binning of N collects N x N pixels' worth
//! of it, and the readout adds the mode's bias and read noise and stops at
//! the end of the range. Light carries its own noise, as many electrons'
//! worth as the square root of the light. A frame taken while the cover is
//! open is saturated by daylight. So a scenario knows the figures a
//! characterization must find.

use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ascom_alpaca::api::camera::{CameraState, ImageArray, SensorType};
use ascom_alpaca::api::cover_calibrator::{CalibratorStatus, CoverStatus};
use ascom_alpaca::api::{Camera, CargoServerInfo, CoverCalibrator, Device, SafetyMonitor};
use ascom_alpaca::{ASCOMError, ASCOMResult, Server};
use ndarray::Array2;
use parking_lot::Mutex;
use rand::rngs::SmallRng;
use rand::{RngExt as _, SeedableRng as _};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

/// The simulated sensor's width and height, unbinned.
const SENSOR_PX: u16 = 384;

/// The end of the simulated range.
const MAX_ADU: u16 = 65_535;

/// The electrons a second a pixel collects at each step of brightness.
/// At full brightness the quietest mode fills its range in 0.1 s.
const ELECTRONS_PER_SECOND_PER_STEP: f64 = 1_000.0;

/// The panel's highest level.
pub const MAX_BRIGHTNESS: u32 = 250;

/// How much of the response is left past the level a mode compresses at.
const COMPRESSED_SLOPE: f64 = 0.4;

const EXPOSURE_MIN: Duration = Duration::from_millis(1);
const EXPOSURE_MAX: Duration = Duration::from_secs(3600);

/// One readout mode of the simulated camera, at the one gain it has
/// figures for.
#[derive(Debug, Clone)]
pub struct SimMode {
    pub name: String,
    pub gain: i32,
    pub bias_adu: f64,
    pub e_per_adu: f64,
    pub read_noise_e: f64,
    /// The level the response bends at; `None` for a mode that is linear
    /// to the end of its range.
    pub compresses_from_adu: Option<f64>,
}

/// One frame the camera was asked for.
#[derive(Debug, Clone, Copy)]
pub struct Exposed {
    pub bin: u8,
    /// The panel's level while it was taken; 0 for a frame without light.
    pub brightness: u32,
    pub cover_open: bool,
}

#[derive(Debug, Default)]
struct Exposure {
    ready_at: Option<Instant>,
    image: Option<Array2<i32>>,
}

/// The rig's whole state.
#[derive(Debug)]
struct Rig {
    modes: Vec<SimMode>,
    driver_version: String,
    sensor_type: SensorType,
    camera_connected: bool,
    mode: usize,
    gain: i32,
    offset: i32,
    bin: u8,
    max_bin: u8,
    refused_bin: Option<u8>,
    subframe: [u32; 4],
    exposure: Exposure,
    exposed: Vec<Exposed>,
    rng: SmallRng,
    panel_connected: bool,
    cover_open: bool,
    brightness: u32,
    monitor_connected: bool,
    safe: bool,
}

/// The simulated devices, served until dropped.
#[derive(Debug)]
pub struct SimRig {
    rig: Arc<Mutex<Rig>>,
    url: String,
    shutdown: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
}

impl SimRig {
    /// Serve a camera with `modes`, in the first of them at its gain and
    /// offset 0, a closed cover with its panel off, and a safe monitor.
    pub async fn start(modes: Vec<SimMode>) -> Self {
        let rig = Arc::new(Mutex::new(Rig {
            gain: modes[0].gain,
            modes,
            driver_version: "1.0.0".to_owned(),
            sensor_type: SensorType::Monochrome,
            camera_connected: false,
            mode: 0,
            offset: 0,
            bin: 1,
            max_bin: 1,
            refused_bin: None,
            subframe: [0, 0, u32::from(SENSOR_PX), u32::from(SENSOR_PX)],
            exposure: Exposure::default(),
            exposed: Vec::new(),
            // A fixed seed: a scenario's frames are the same every run.
            rng: SmallRng::seed_from_u64(11_175),
            panel_connected: false,
            cover_open: false,
            brightness: 0,
            monitor_connected: false,
            safe: true,
        }));
        let mut server = Server::new(CargoServerInfo!());
        server.devices.register(SimCamera(Arc::clone(&rig)));
        server.devices.register(SimPanel(Arc::clone(&rig)));
        server.devices.register(SimMonitor(Arc::clone(&rig)));
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("bind the simulated devices' server");
        let addr = listener.local_addr().expect("the server's address");
        let app = axum::Router::new().fallback_service(server.into_service());
        let (shutdown, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    stopped.await.ok();
                })
                .await
                .expect("the simulated devices' server");
        });
        Self {
            rig,
            url: format!("http://{addr}"),
            shutdown: Some(shutdown),
            task,
        }
    }

    /// The first of the camera's modes.
    pub fn first_mode(&self) -> SimMode {
        self.modes().remove(0)
    }

    pub fn modes(&self) -> Vec<SimMode> {
        self.rig.lock().modes.clone()
    }

    /// The `alpaca_url` of every simulated device.
    pub fn url(&self) -> String {
        self.url.clone()
    }

    pub fn set_max_bin(&self, max_bin: u8) {
        self.rig.lock().max_bin = max_bin;
    }

    pub fn refuse_bin(&self, bin: u8) {
        self.rig.lock().refused_bin = Some(bin);
    }

    pub fn set_driver_version(&self, version: String) {
        self.rig.lock().driver_version = version;
    }

    /// Make the camera a one-shot colour one.
    pub fn set_colour(&self) {
        self.rig.lock().sensor_type = SensorType::RGGB;
    }

    pub fn set_cover_open(&self, open: bool) {
        self.rig.lock().cover_open = open;
    }

    pub fn set_safe(&self, safe: bool) {
        self.rig.lock().safe = safe;
    }

    pub fn set_settings(&self, mode: &str, gain: i32, offset: i32) {
        let mut rig = self.rig.lock();
        rig.mode = rig
            .modes
            .iter()
            .position(|listed| listed.name == mode)
            .unwrap_or_else(|| panic!("the simulated camera has no mode {mode:?}"));
        rig.gain = gain;
        rig.offset = offset;
    }

    /// The readout mode's name, the gain and the offset the camera is at.
    pub fn settings(&self) -> (String, i32, i32) {
        let rig = self.rig.lock();
        (rig.modes[rig.mode].name.clone(), rig.gain, rig.offset)
    }

    pub fn cover_open(&self) -> bool {
        self.rig.lock().cover_open
    }

    pub fn brightness(&self) -> u32 {
        self.rig.lock().brightness
    }

    /// Every frame the camera was asked for, the earliest first.
    pub fn exposed(&self) -> Vec<Exposed> {
        self.rig.lock().exposed.clone()
    }
}

impl Drop for SimRig {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            shutdown.send(()).ok();
        }
        self.task.abort();
    }
}

impl Rig {
    /// The camera's state, refused when it is not connected.
    const fn camera(&mut self) -> ASCOMResult<&mut Self> {
        if self.camera_connected {
            Ok(self)
        } else {
            Err(ASCOMError::NOT_CONNECTED)
        }
    }

    /// A normally distributed number, by Box and Muller.
    fn normal(&mut self) -> f64 {
        let radius: f64 = 1.0 - self.rng.random::<f64>();
        let turn: f64 = self.rng.random::<f64>() * std::f64::consts::TAU;
        (-2.0 * radius.ln()).sqrt() * turn.cos()
    }

    /// The frame an exposure of `duration` gives now.
    fn render(&mut self, duration: Duration) -> Array2<i32> {
        let mode = self.modes[self.mode].clone();
        let added = f64::from(u32::from(self.bin) * u32::from(self.bin));
        let light = ELECTRONS_PER_SECOND_PER_STEP
            * f64::from(self.brightness)
            * duration.as_secs_f64()
            * added;
        let read_noise = mode.read_noise_e * f64::from(self.bin);
        let side = usize::from(SENSOR_PX / u16::from(self.bin));
        let open = self.cover_open;
        Array2::from_shape_simple_fn((side, side), || {
            if open {
                return i32::from(MAX_ADU);
            }
            let electrons = light + light.sqrt() * self.normal() + read_noise * self.normal();
            let mut level = mode.bias_adu + electrons / mode.e_per_adu;
            if let Some(bend) = mode.compresses_from_adu.filter(|bend| level > *bend) {
                level = bend + (level - bend) * COMPRESSED_SLOPE;
            }
            level.round().clamp(0.0, f64::from(MAX_ADU)) as i32
        })
    }

    fn start(&mut self, duration: Duration) -> ASCOMResult<()> {
        if self.refused_bin == Some(self.bin) {
            return Err(ASCOMError::invalid_value("the camera cannot bin by this"));
        }
        let image = self.render(duration);
        self.exposed.push(Exposed {
            bin: self.bin,
            brightness: self.brightness,
            cover_open: self.cover_open,
        });
        self.exposure = Exposure {
            ready_at: Some(Instant::now() + duration),
            image: Some(image),
        };
        Ok(())
    }

    fn ready(&self) -> bool {
        self.exposure
            .ready_at
            .is_some_and(|ready| ready <= Instant::now())
    }
}

/// The identity part every simulated device shares.
macro_rules! sim_device {
    ($device:ident, $name:literal, $unique_id:literal, $connected:ident) => {
        #[derive(Debug, Clone)]
        struct $device(Arc<Mutex<Rig>>);

        #[async_trait::async_trait]
        impl Device for $device {
            fn static_name(&self) -> &'static str {
                $name
            }

            fn unique_id(&self) -> &str {
                $unique_id
            }

            async fn connected(&self) -> ASCOMResult<bool> {
                Ok(self.0.lock().$connected)
            }

            async fn set_connected(&self, connected: bool) -> ASCOMResult<()> {
                self.0.lock().$connected = connected;
                Ok(())
            }

            async fn description(&self) -> ASCOMResult<String> {
                Ok($name.to_owned())
            }

            async fn driver_info(&self) -> ASCOMResult<String> {
                Ok($name.to_owned())
            }

            async fn driver_version(&self) -> ASCOMResult<String> {
                Ok(self.0.lock().driver_version.clone())
            }
        }
    };
}

sim_device!(
    SimCamera,
    "simulated camera",
    "sim-camera-1",
    camera_connected
);
sim_device!(
    SimPanel,
    "simulated flat panel",
    "sim-panel-1",
    panel_connected
);
sim_device!(
    SimMonitor,
    "simulated safety monitor",
    "sim-monitor-1",
    monitor_connected
);

#[async_trait::async_trait]
impl SafetyMonitor for SimMonitor {
    async fn is_safe(&self) -> ASCOMResult<bool> {
        Ok(self.0.lock().safe)
    }
}

#[async_trait::async_trait]
impl CoverCalibrator for SimPanel {
    async fn brightness(&self) -> ASCOMResult<u32> {
        Ok(self.0.lock().brightness)
    }

    async fn calibrator_state(&self) -> ASCOMResult<CalibratorStatus> {
        Ok(if self.0.lock().brightness == 0 {
            CalibratorStatus::Off
        } else {
            CalibratorStatus::Ready
        })
    }

    async fn cover_state(&self) -> ASCOMResult<CoverStatus> {
        Ok(if self.0.lock().cover_open {
            CoverStatus::Open
        } else {
            CoverStatus::Closed
        })
    }

    async fn max_brightness(&self) -> ASCOMResult<u32> {
        Ok(MAX_BRIGHTNESS)
    }

    async fn calibrator_off(&self) -> ASCOMResult<()> {
        self.0.lock().brightness = 0;
        Ok(())
    }

    async fn calibrator_on(&self, brightness: u32) -> ASCOMResult<()> {
        if !(1..=MAX_BRIGHTNESS).contains(&brightness) {
            return Err(ASCOMError::invalid_value("outside the panel's levels"));
        }
        self.0.lock().brightness = brightness;
        Ok(())
    }

    async fn close_cover(&self) -> ASCOMResult<()> {
        self.0.lock().cover_open = false;
        Ok(())
    }

    async fn open_cover(&self) -> ASCOMResult<()> {
        self.0.lock().cover_open = true;
        Ok(())
    }
}

#[async_trait::async_trait]
impl Camera for SimCamera {
    async fn camera_x_size(&self) -> ASCOMResult<u32> {
        Ok(u32::from(SENSOR_PX))
    }

    async fn camera_y_size(&self) -> ASCOMResult<u32> {
        Ok(u32::from(SENSOR_PX))
    }

    async fn pixel_size_x(&self) -> ASCOMResult<f64> {
        Ok(3.76)
    }

    async fn pixel_size_y(&self) -> ASCOMResult<f64> {
        Ok(3.76)
    }

    async fn sensor_type(&self) -> ASCOMResult<SensorType> {
        Ok(self.0.lock().sensor_type)
    }

    async fn max_adu(&self) -> ASCOMResult<u32> {
        Ok(u32::from(MAX_ADU))
    }

    async fn max_bin_x(&self) -> ASCOMResult<u8> {
        Ok(self.0.lock().max_bin)
    }

    async fn max_bin_y(&self) -> ASCOMResult<u8> {
        self.max_bin_x().await
    }

    async fn can_asymmetric_bin(&self) -> ASCOMResult<bool> {
        Ok(false)
    }

    async fn bin_x(&self) -> ASCOMResult<u8> {
        Ok(self.0.lock().bin)
    }

    async fn set_bin_x(&self, bin_x: u8) -> ASCOMResult<()> {
        let mut rig = self.0.lock();
        let rig = rig.camera()?;
        if !(1..=rig.max_bin).contains(&bin_x) {
            return Err(ASCOMError::invalid_value("outside the camera's binnings"));
        }
        rig.bin = bin_x;
        Ok(())
    }

    async fn bin_y(&self) -> ASCOMResult<u8> {
        self.bin_x().await
    }

    async fn set_bin_y(&self, bin_y: u8) -> ASCOMResult<()> {
        self.set_bin_x(bin_y).await
    }

    async fn start_x(&self) -> ASCOMResult<u32> {
        Ok(self.0.lock().subframe[0])
    }

    async fn set_start_x(&self, start_x: u32) -> ASCOMResult<()> {
        self.0.lock().subframe[0] = start_x;
        Ok(())
    }

    async fn start_y(&self) -> ASCOMResult<u32> {
        Ok(self.0.lock().subframe[1])
    }

    async fn set_start_y(&self, start_y: u32) -> ASCOMResult<()> {
        self.0.lock().subframe[1] = start_y;
        Ok(())
    }

    async fn num_x(&self) -> ASCOMResult<u32> {
        Ok(self.0.lock().subframe[2])
    }

    async fn set_num_x(&self, num_x: u32) -> ASCOMResult<()> {
        self.0.lock().subframe[2] = num_x;
        Ok(())
    }

    async fn num_y(&self) -> ASCOMResult<u32> {
        Ok(self.0.lock().subframe[3])
    }

    async fn set_num_y(&self, num_y: u32) -> ASCOMResult<()> {
        self.0.lock().subframe[3] = num_y;
        Ok(())
    }

    async fn gain(&self) -> ASCOMResult<i32> {
        Ok(self.0.lock().gain)
    }

    async fn set_gain(&self, gain: i32) -> ASCOMResult<()> {
        self.0.lock().camera()?.gain = gain;
        Ok(())
    }

    async fn gain_min(&self) -> ASCOMResult<i32> {
        Ok(0)
    }

    async fn gain_max(&self) -> ASCOMResult<i32> {
        Ok(100)
    }

    async fn offset(&self) -> ASCOMResult<i32> {
        Ok(self.0.lock().offset)
    }

    async fn set_offset(&self, offset: i32) -> ASCOMResult<()> {
        self.0.lock().camera()?.offset = offset;
        Ok(())
    }

    async fn offset_min(&self) -> ASCOMResult<i32> {
        Ok(0)
    }

    async fn offset_max(&self) -> ASCOMResult<i32> {
        Ok(100)
    }

    async fn readout_modes(&self) -> ASCOMResult<Vec<String>> {
        let rig = self.0.lock();
        Ok(rig.modes.iter().map(|mode| mode.name.clone()).collect())
    }

    async fn readout_mode(&self) -> ASCOMResult<usize> {
        Ok(self.0.lock().mode)
    }

    async fn set_readout_mode(&self, readout_mode: usize) -> ASCOMResult<()> {
        let mut rig = self.0.lock();
        let rig = rig.camera()?;
        if readout_mode >= rig.modes.len() {
            return Err(ASCOMError::invalid_value("no such readout mode"));
        }
        rig.mode = readout_mode;
        Ok(())
    }

    async fn exposure_min(&self) -> ASCOMResult<Duration> {
        Ok(EXPOSURE_MIN)
    }

    async fn exposure_max(&self) -> ASCOMResult<Duration> {
        Ok(EXPOSURE_MAX)
    }

    async fn exposure_resolution(&self) -> ASCOMResult<Duration> {
        Ok(Duration::from_micros(1))
    }

    async fn has_shutter(&self) -> ASCOMResult<bool> {
        Ok(false)
    }

    async fn can_abort_exposure(&self) -> ASCOMResult<bool> {
        Ok(true)
    }

    async fn abort_exposure(&self) -> ASCOMResult<()> {
        self.0.lock().exposure = Exposure::default();
        Ok(())
    }

    async fn camera_state(&self) -> ASCOMResult<CameraState> {
        let rig = self.0.lock();
        Ok(if rig.exposure.ready_at.is_some() && !rig.ready() {
            CameraState::Exposing
        } else {
            CameraState::Idle
        })
    }

    async fn image_ready(&self) -> ASCOMResult<bool> {
        Ok(self.0.lock().ready())
    }

    async fn image_array(&self) -> ASCOMResult<ImageArray> {
        let rig = self.0.lock();
        rig.exposure
            .image
            .clone()
            .filter(|_| rig.ready())
            // Alpaca's arrays are indexed column first.
            .map(|image| ImageArray::from(image.reversed_axes()))
            .ok_or_else(|| ASCOMError::invalid_operation("no image is ready"))
    }

    async fn last_exposure_duration(&self) -> ASCOMResult<Duration> {
        Err(ASCOMError::NOT_IMPLEMENTED)
    }

    async fn start_exposure(&self, duration: Duration, _light: bool) -> ASCOMResult<()> {
        self.0.lock().camera()?.start(duration)
    }
}
