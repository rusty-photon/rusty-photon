//! Mock PPBA transport for testing without real hardware.
//!
//! Provides a [`TransportFactory`] that hands out a [`FrameTransport`]
//! backed by an in-memory PPBA state machine. Persists state across
//! reconnects so tests can disconnect/reconnect and still observe their
//! prior writes (matches the behaviour of real hardware that doesn't
//! lose its settings when an ASCOM client cycles `Connected`).

// `#[cfg(any(feature = "mock", test))]`-gated test-helper infrastructure
// that never ships in production builds. Excluded from coverage so the
// workspace coverage number reflects only production-shipped code —
// counting these never-shipped mock lines would produce false coverage
// figures.
#![cfg_attr(coverage_nightly, coverage(off))]

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rusty_photon_shared_transport::{FrameTransport, TransportError, TransportFactory};
use tokio::sync::Mutex;
use tracing::debug;

use crate::protocol::PpbaSwitches;

/// In-memory PPBA device state, plus a queue of responses each accepted
/// command appended.
#[derive(Debug, Default)]
struct MockState {
    response_queue: VecDeque<Vec<u8>>,
    device_state: MockDeviceState,
    /// Every command received, in order, so a unit test can assert what the
    /// driver did not send.
    #[cfg(test)]
    received: Vec<String>,
}

#[derive(Debug, Clone)]
struct MockDeviceState {
    /// The `P1`/`P2`/`PD` switch states echoed in `PA`, held as the
    /// same struct the parser produces so the wire fields line up.
    switches: PpbaSwitches,
    dew_a: u8,
    dew_b: u8,
    usb_hub: bool,
    voltage: f64,
    /// `PA`'s current field as the device sends it: an integer sense count,
    /// never Amps. A decimal here would be a frame no PPBA can produce.
    current_sense: u16,
    temperature: f64,
    humidity: f64,
    dewpoint: f64,
    power_warning: bool,
    average_amps: f64,
    amp_hours: f64,
    watt_hours: f64,
    uptime: Duration,
}

impl Default for MockDeviceState {
    fn default() -> Self {
        Self {
            switches: PpbaSwitches {
                quad_12v: true,
                adjustable_output: false,
                // Auto-dew OFF by default so ConformU drives the dew-heater
                // writes; its auto-dew pass turns it on through switch 5.
                auto_dew: false,
            },
            dew_a: 128,
            dew_b: 64,
            usb_hub: false,
            voltage: 12.5,
            // 130 / 65 = 2.0 A. A reading that skipped the divisor would be
            // 130 A, far outside the switch's published range.
            current_sense: 130,
            temperature: 25.0,
            humidity: 60.0,
            dewpoint: 15.5,
            power_warning: false,
            average_amps: 2.5,
            amp_hours: 10.5,
            watt_hours: 126.0,
            uptime: Duration::from_hours(1),
        }
    }
}

impl MockDeviceState {
    fn status_response(&self) -> String {
        format!(
            "PPBA:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}",
            self.voltage,
            self.current_sense,
            self.temperature,
            // Integer percent on the wire, as the box sends it: `trunc`
            // drops the fraction.
            self.humidity.trunc().clamp(0.0, 255.0),
            self.dewpoint,
            i32::from(self.switches.quad_12v),
            i32::from(self.switches.adjustable_output),
            self.dew_a,
            self.dew_b,
            i32::from(self.switches.auto_dew),
            i32::from(self.power_warning),
            0 // power adjust
        )
    }

    fn power_stats_response(&self) -> String {
        format!(
            "PS:{}:{}:{}:{}",
            self.average_amps,
            self.amp_hours,
            self.watt_hours,
            self.uptime.as_millis()
        )
    }
}

impl MockState {
    fn process_command(&mut self, command_bytes: &[u8]) {
        let command = std::str::from_utf8(command_bytes)
            .unwrap_or_default()
            .trim();
        debug!(
            command,
            quad_12v = self.device_state.switches.quad_12v,
            adjustable = self.device_state.switches.adjustable_output,
            dew_a = self.device_state.dew_a,
            dew_b = self.device_state.dew_b,
            auto_dew = self.device_state.switches.auto_dew,
            "mock processing command"
        );
        #[cfg(test)]
        self.received.push(command.to_string());

        let response = if command == "P#" {
            "PPBA_OK".to_string()
        } else if command == "PA" {
            self.device_state.status_response()
        } else if command == "PS" {
            self.device_state.power_stats_response()
        } else if command == "PV" {
            "1.0.0".to_string()
        } else if let Some(value) = command.strip_prefix("P1:") {
            let state = value == "1";
            self.device_state.switches.quad_12v = state;
            format!("P1:{}", i32::from(state))
        } else if let Some(value) = command.strip_prefix("P2:") {
            let state = value == "1";
            self.device_state.switches.adjustable_output = state;
            format!("P2:{}", i32::from(state))
        } else if let Some(value) = command.strip_prefix("P3:") {
            if let Ok(pwm) = value.parse::<u8>() {
                self.device_state.dew_a = pwm;
                format!("P3:{pwm}")
            } else {
                "ERR".to_string()
            }
        } else if let Some(value) = command.strip_prefix("P4:") {
            if let Ok(pwm) = value.parse::<u8>() {
                self.device_state.dew_b = pwm;
                format!("P4:{pwm}")
            } else {
                "ERR".to_string()
            }
        } else if let Some(value) = command.strip_prefix("PU:") {
            let state = value == "1";
            self.device_state.usb_hub = state;
            format!("PU:{}", i32::from(state))
        } else if let Some(value) = command.strip_prefix("PD:") {
            let state = value == "1";
            self.device_state.switches.auto_dew = state;
            format!("PD:{}", i32::from(state))
        } else {
            debug!(command, "mock: unknown command");
            "ERR".to_string()
        };

        let mut frame = response.into_bytes();
        frame.push(b'\n');
        self.response_queue.push_back(frame);
    }
}

/// One open mock transport. Shares state with the factory so persistent
/// device settings survive a reconnect cycle.
struct MockFrameTransport {
    state: Arc<Mutex<MockState>>,
    /// The factory's power file, read again at every frame sent.
    power_file: Option<PathBuf>,
}

#[async_trait]
impl FrameTransport for MockFrameTransport {
    async fn send_frame(&mut self, bytes: &[u8]) -> Result<(), TransportError> {
        if let Some(unpowered) = unpowered(self.power_file.as_ref()) {
            return Err(TransportError::Io(unpowered));
        }
        self.state.lock().await.process_command(bytes);
        Ok(())
    }

    async fn recv_frame(&mut self, buf: &mut Vec<u8>) -> Result<(), TransportError> {
        let frame = self
            .state
            .lock()
            .await
            .response_queue
            .pop_front()
            .ok_or(TransportError::Eof)?;
        buf.clear();
        buf.extend_from_slice(&frame);
        Ok(())
    }
}

/// The environment variable naming the mock binary's power file
/// ([`MockPpbaTransportFactory::from_env`]).
pub const POWER_FILE_ENV: &str = "PPBA_DRIVER_MOCK_POWER_FILE";

/// Mock factory for the PPBA transport.
///
/// Maintains persistent device state across multiple open/close cycles so
/// tests can power-cycle the connection without losing the simulated
/// device's settings — matching the behaviour of real hardware.
///
/// With a power file, the simulated PPBA is powered only while that file
/// exists. While it is absent every `open` fails as an absent port's does,
/// and every frame sent on a transport already open fails as a port that
/// has gone does, which is how a test cuts the PPBA's power before or
/// during a session. Without one the PPBA is always powered.
#[derive(Clone, Default)]
pub struct MockPpbaTransportFactory {
    state: Arc<Mutex<MockState>>,
    power_file: Option<PathBuf>,
}

impl MockPpbaTransportFactory {
    /// The mock binary's factory: powered by the file [`POWER_FILE_ENV`]
    /// names, or always powered when the variable is unset. A test of the
    /// spawned binary has no in-process handle, so the variable is how it
    /// reaches the PPBA's power.
    #[must_use]
    pub fn from_env() -> Self {
        Self {
            power_file: std::env::var_os(POWER_FILE_ENV).map(PathBuf::from),
            ..Self::default()
        }
    }

    /// Power the simulated PPBA by `file`: opens fail until it exists.
    #[must_use]
    pub fn with_power_file(mut self, file: impl Into<PathBuf>) -> Self {
        self.power_file = Some(file.into());
        self
    }
}

/// The error an unpowered PPBA's port gives, or `None` while the PPBA is
/// powered: always, without a power file.
fn unpowered(power_file: Option<&PathBuf>) -> Option<std::io::Error> {
    power_file.filter(|file| !file.exists()).map(|file| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!(
                "the simulated PPBA is unpowered ({} is absent)",
                file.display()
            ),
        )
    })
}

#[cfg(test)]
impl MockPpbaTransportFactory {
    /// Drain the commands received since the last call.
    pub(crate) async fn take_received(&self) -> Vec<String> {
        std::mem::take(&mut self.state.lock().await.received)
    }
}

#[async_trait]
impl TransportFactory for MockPpbaTransportFactory {
    async fn open(&self) -> Result<Box<dyn FrameTransport>, TransportError> {
        if let Some(unpowered) = unpowered(self.power_file.as_ref()) {
            return Err(TransportError::Open(unpowered));
        }
        debug!("mock PPBA transport opened");
        Ok(Box::new(MockFrameTransport {
            state: Arc::clone(&self.state),
            power_file: self.power_file.clone(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn open(factory: &MockPpbaTransportFactory) -> Box<dyn FrameTransport> {
        factory.open().await.unwrap()
    }

    #[tokio::test]
    async fn an_unpowered_ppba_fails_its_open_as_an_absent_port() {
        let dir = tempfile::tempdir().unwrap();
        let power = dir.path().join("power");
        let factory = MockPpbaTransportFactory::default().with_power_file(&power);
        let Err(TransportError::Open(e)) = factory.open().await else {
            panic!("an open of an unpowered PPBA must fail as an absent port");
        };
        assert_eq!(e.kind(), std::io::ErrorKind::NotFound);

        std::fs::write(&power, "").unwrap();
        open(&factory).await;
    }

    #[tokio::test]
    async fn a_ppba_that_loses_its_power_fails_the_next_frame_sent() {
        let dir = tempfile::tempdir().unwrap();
        let power = dir.path().join("power");
        std::fs::write(&power, "").unwrap();
        let factory = MockPpbaTransportFactory::default().with_power_file(&power);
        let mut t = open(&factory).await;

        std::fs::remove_file(&power).unwrap();
        let err = t.send_frame(b"P#\n").await.unwrap_err();
        assert!(matches!(err, TransportError::Io(_)), "got {err:?}");
    }

    #[tokio::test]
    async fn ping_round_trip() {
        let factory = MockPpbaTransportFactory::default();
        let mut t = open(&factory).await;
        t.send_frame(b"P#\n").await.unwrap();
        let mut buf = Vec::new();
        t.recv_frame(&mut buf).await.unwrap();
        assert_eq!(&buf, b"PPBA_OK\n");
    }

    #[tokio::test]
    async fn status_round_trip() {
        let factory = MockPpbaTransportFactory::default();
        let mut t = open(&factory).await;
        t.send_frame(b"PA\n").await.unwrap();
        let mut buf = Vec::new();
        t.recv_frame(&mut buf).await.unwrap();
        assert!(buf.starts_with(b"PPBA:"));
        assert!(buf.ends_with(b"\n"));
    }

    #[tokio::test]
    async fn status_frame_carries_the_current_as_an_integer_count() {
        let factory = MockPpbaTransportFactory::default();
        let mut t = open(&factory).await;
        t.send_frame(b"PA\n").await.unwrap();
        let mut buf = Vec::new();
        t.recv_frame(&mut buf).await.unwrap();
        let text = std::str::from_utf8(&buf).unwrap().trim();
        let parts: Vec<&str> = text.split(':').collect();
        assert_eq!(parts[2], "130", "current field: {text}");

        let status = text.parse::<crate::protocol::PpbaStatus>().unwrap();
        assert_eq!(status.current, 2.0);
    }

    #[tokio::test]
    async fn power_stats_round_trip() {
        let factory = MockPpbaTransportFactory::default();
        let mut t = open(&factory).await;
        t.send_frame(b"PS\n").await.unwrap();
        let mut buf = Vec::new();
        t.recv_frame(&mut buf).await.unwrap();
        assert!(buf.starts_with(b"PS:"));
        assert!(buf.ends_with(b"\n"));
    }

    #[tokio::test]
    async fn set_command_echoes_and_mutates_state() {
        let factory = MockPpbaTransportFactory::default();
        let mut t = open(&factory).await;
        t.send_frame(b"P1:0\n").await.unwrap();
        let mut buf = Vec::new();
        t.recv_frame(&mut buf).await.unwrap();
        assert_eq!(&buf, b"P1:0\n");

        t.send_frame(b"PA\n").await.unwrap();
        t.recv_frame(&mut buf).await.unwrap();
        let text = std::str::from_utf8(&buf).unwrap().trim();
        let parts: Vec<&str> = text.split(':').collect();
        assert_eq!(parts[6], "0", "quad_12v should now be off: {text}");
    }

    #[tokio::test]
    async fn state_persists_across_reopens() {
        let factory = MockPpbaTransportFactory::default();
        {
            let mut t = open(&factory).await;
            t.send_frame(b"P1:0\n").await.unwrap();
            let mut buf = Vec::new();
            t.recv_frame(&mut buf).await.unwrap();
        }
        let mut t = open(&factory).await;
        t.send_frame(b"PA\n").await.unwrap();
        let mut buf = Vec::new();
        t.recv_frame(&mut buf).await.unwrap();
        let text = std::str::from_utf8(&buf).unwrap().trim();
        let parts: Vec<&str> = text.split(':').collect();
        assert_eq!(parts[6], "0");
    }

    #[tokio::test]
    async fn empty_queue_returns_eof() {
        let factory = MockPpbaTransportFactory::default();
        let mut t = open(&factory).await;
        let mut buf = Vec::new();
        let err = t.recv_frame(&mut buf).await.unwrap_err();
        assert!(matches!(err, TransportError::Eof));
    }
}
