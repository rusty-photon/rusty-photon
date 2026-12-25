//! A camera the unit tests script: what it answers, how each exposure
//! ends, and every call it was sent, on tokio's clock.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ascom_alpaca::api::camera::{CameraState, ImageArray, SensorType};
use tokio::time::Instant;

use crate::camera::{CallError, CameraDevice, Sensor};

/// A call the camera was sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Call {
    Connected,
    SetConnected(bool),
    Identify,
    Sensor,
    Gain,
    SetGain(i32),
    Start(Duration),
    ImageReady,
    CameraState,
    ImageArray,
    Abort,
}

/// How an exposure ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exposure {
    /// Ready when its exposure ends.
    Ready,
    /// Ready this long after its exposure ends.
    ReadyAfter(Duration),
    /// Never ready.
    Never,
    /// `CameraState` reads `Error`, and it is never ready.
    Error,
    /// `StartExposure` answers an error.
    StartFails,
}

/// What the camera answers.
#[derive(Debug)]
pub struct Script {
    /// `Connected`; `None` is a camera that does not answer.
    pub connected: Option<bool>,
    /// Whether a write of `Connected` true takes; a placeholder's does not.
    pub connects: bool,
    /// Whether a write of `Connected` never answers.
    pub hangs: bool,
    pub listed: bool,
    pub unique_id: String,
    pub sensor: Sensor,
    /// Reads of the static properties that fail before one answers.
    pub sensor_failures: u32,
    pub gain: i32,
    /// How each exposure ends, in turn; the last stays.
    pub exposures: VecDeque<Exposure>,
    /// The value of every pixel of a frame.
    pub pixel: u16,
    /// The value of every pixel of a frame of this exposure at this gain,
    /// when set, in place of `pixel`.
    pub sky: Option<fn(Duration, i32) -> u16>,
    /// The exposure under way: when it started, how long, how it ends.
    pub exposing: Option<(Instant, Duration, Exposure)>,
    /// Where each write of `Connected` is noted, when a test follows its
    /// order among others.
    pub journal: Option<Arc<Mutex<Vec<String>>>>,
    /// Every call, with when it was sent.
    pub calls: Vec<(Instant, Call)>,
}

/// A monochrome sensor of 4 × 3 pixels, full scale 1000, exposures from
/// 1 µs to an hour, gain 0 to 450.
pub fn sensor() -> Sensor {
    Sensor {
        width: 4,
        height: 3,
        max_adu: 1000,
        sensor_type: SensorType::Monochrome,
        bayer_offset: None,
        exposure_range: (Duration::from_micros(1), Duration::from_hours(1)),
        gain_range: Some((0, 450)),
    }
}

/// The scripted camera.
#[derive(Debug)]
pub struct ScriptedCamera {
    pub script: Mutex<Script>,
}

impl ScriptedCamera {
    /// A connected camera, listed as `cam-1`, whose every exposure is ready
    /// when it ends with a frame at half of full scale.
    pub fn new() -> Self {
        Self {
            script: Mutex::new(Script {
                connected: Some(true),
                connects: true,
                hangs: false,
                listed: true,
                unique_id: " cam-1 ".to_owned(),
                sensor: sensor(),
                sensor_failures: 0,
                gain: 0,
                exposures: VecDeque::from([Exposure::Ready]),
                pixel: 500,
                sky: None,
                exposing: None,
                journal: None,
                calls: Vec::new(),
            }),
        }
    }

    /// Change the script.
    pub fn with(&self, change: impl FnOnce(&mut Script)) {
        change(&mut self.script.lock().unwrap());
    }

    /// Every call sent, with when.
    pub fn calls(&self) -> Vec<(Instant, Call)> {
        self.script.lock().unwrap().calls.clone()
    }

    /// When each call matching `wanted` was sent.
    pub fn sent(&self, wanted: impl Fn(Call) -> bool) -> Vec<Instant> {
        self.calls()
            .into_iter()
            .filter(|(_, call)| wanted(*call))
            .map(|(at, _)| at)
            .collect()
    }

    /// How many times `call` was sent.
    pub fn count(&self, call: Call) -> usize {
        self.sent(|sent| sent == call).len()
    }

    /// The exposures started, with when.
    pub fn starts(&self) -> Vec<(Instant, Duration)> {
        self.calls()
            .into_iter()
            .filter_map(|(at, call)| match call {
                Call::Start(exposure) => Some((at, exposure)),
                _ => None,
            })
            .collect()
    }

    fn record(&self, call: Call) -> std::sync::MutexGuard<'_, Script> {
        let mut script = self.script.lock().unwrap();
        script.calls.push((Instant::now(), call));
        script
    }

    fn answering(script: &Script) -> Result<(), CallError> {
        match script.connected {
            Some(_) => Ok(()),
            None => Err(CallError::Failed("connection refused".to_owned())),
        }
    }
}

impl CameraDevice for ScriptedCamera {
    async fn connected(&self) -> Result<bool, CallError> {
        let script = self.record(Call::Connected);
        if !script.listed {
            return Err(CallError::NotListed(0));
        }
        script
            .connected
            .ok_or_else(|| CallError::Failed("connection refused".to_owned()))
    }

    async fn set_connected(&self, connected: bool) -> Result<(), CallError> {
        let hangs = {
            let mut script = self.record(Call::SetConnected(connected));
            Self::answering(&script)?;
            if let Some(journal) = &script.journal {
                let step = if connected { "connect" } else { "disconnect" };
                journal.lock().unwrap().push(step.to_owned());
            }
            if connected && !script.connects {
                return Err(CallError::Failed("a placeholder".to_owned()));
            }
            if !script.hangs {
                script.connected = Some(connected);
            }
            script.hangs
        };
        if hangs {
            tokio::time::sleep(crate::camera::CALL_DEADLINE).await;
            return Err(CallError::Deadline);
        }
        Ok(())
    }

    async fn identify(&self) -> Result<String, CallError> {
        let script = self.record(Call::Identify);
        Self::answering(&script)?;
        if script.listed {
            Ok(script.unique_id.trim().to_owned())
        } else {
            Err(CallError::NotListed(0))
        }
    }

    async fn sensor(&self) -> Result<Sensor, CallError> {
        let mut script = self.record(Call::Sensor);
        Self::answering(&script)?;
        if script.sensor_failures > 0 {
            script.sensor_failures -= 1;
            return Err(CallError::Failed("not now".to_owned()));
        }
        Ok(script.sensor)
    }

    async fn gain(&self) -> Result<i32, CallError> {
        let script = self.record(Call::Gain);
        Self::answering(&script)?;
        Ok(script.gain)
    }

    async fn set_gain(&self, gain: i32) -> Result<(), CallError> {
        let mut script = self.record(Call::SetGain(gain));
        Self::answering(&script)?;
        script.gain = gain;
        Ok(())
    }

    async fn start_exposure(&self, exposure: Duration) -> Result<(), CallError> {
        let mut script = self.record(Call::Start(exposure));
        Self::answering(&script)?;
        let ends = if script.exposures.len() > 1 {
            script.exposures.pop_front().unwrap()
        } else {
            *script.exposures.front().unwrap()
        };
        if ends == Exposure::StartFails {
            return Err(CallError::Failed("the exposure did not start".to_owned()));
        }
        script.exposing = Some((Instant::now(), exposure, ends));
        Ok(())
    }

    async fn image_ready(&self) -> Result<bool, CallError> {
        let script = self.record(Call::ImageReady);
        Self::answering(&script)?;
        Ok(match script.exposing {
            Some((started, exposure, Exposure::Ready)) => Instant::now() >= started + exposure,
            Some((started, exposure, Exposure::ReadyAfter(after))) => {
                Instant::now() >= started + exposure + after
            }
            _ => false,
        })
    }

    async fn camera_state(&self) -> Result<CameraState, CallError> {
        let script = self.record(Call::CameraState);
        Self::answering(&script)?;
        Ok(match script.exposing {
            Some((_, _, Exposure::Error)) => CameraState::Error,
            Some(_) => CameraState::Exposing,
            None => CameraState::Idle,
        })
    }

    async fn image_array(&self) -> Result<ImageArray, CallError> {
        let mut script = self.record(Call::ImageArray);
        Self::answering(&script)?;
        let exposure = script.exposing.take().map(|(_, exposure, _)| exposure);
        let pixel = match (script.sky, exposure) {
            (Some(sky), Some(exposure)) => sky(exposure, script.gain),
            _ => script.pixel,
        };
        let (width, height) = (script.sensor.width as usize, script.sensor.height as usize);
        Ok(ImageArray::from(ndarray::Array3::<u16>::from_elem(
            (width, height, 1),
            pixel,
        )))
    }

    async fn abort_exposure(&self) -> Result<(), CallError> {
        let mut script = self.record(Call::Abort);
        Self::answering(&script)?;
        script.exposing = None;
        Ok(())
    }
}
