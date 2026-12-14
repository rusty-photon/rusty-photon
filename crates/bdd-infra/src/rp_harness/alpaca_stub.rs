//! Restartable in-process stub of an ASCOM Alpaca device service.
//!
//! rp's session-recovery BDD scenarios (rp.md § Device Session Recovery)
//! need a downstream Alpaca service they can stop and bring back **on
//! the same port** with its server-side state gone — exactly what a
//! real device-service restart does, and something the shared `OmniSim`
//! instance must never do mid-run. The stub serves exactly one device
//! at device number 0 (a `SafetyMonitor`, a `Camera`, a `Focuser`, an
//! `ObservingConditions` device, or a `Telescope`)
//! with the wire shape rp's Alpaca client speaks: reads answer through
//! the Alpaca `{Value, ErrorNumber, ErrorMessage}` envelope, and any
//! device read issued before `Connected = true` answers ASCOM
//! `NOT_CONNECTED` (0x407) the way a real driver does.
//!
//! The focuser variant exists for rp's Focuser Temperature Watch
//! scenarios (rp.md § Focuser Temperature Watch): its `Temperature`
//! reading is scripted per scenario — a value, `NOT_IMPLEMENTED`, or a
//! fault — and every reading it serves is counted, so a scenario can
//! wait on "the watch has polled again" instead of sleeping.
//!
//! The observing-conditions variant exists for rp's
//! `get_observing_conditions` scenarios (rp.md § Observing Conditions
//! Tool Details): each ASCOM property answers what the scenario scripts
//! for it ([`SensorAnswer`]), and one it scripts nothing for answers
//! `NOT_IMPLEMENTED`, as a driver without that sensor does.
//! `TimeSinceLastUpdate` is scripted for the empty sensor name only,
//! the name rp asks with; any other name answers `INVALID_VALUE`.
//!
//! The telescope variant exists for rp's `get_park_state` scenario of a
//! driver that cannot answer `SupportedActions` (rp.md § Built-in
//! Tools): a parked mount whose `SupportedActions` answers the .NET
//! exception ASCOM Remote relays for a COM driver without that member,
//! as an Astro-Physics V2 driver served that way does.
//!
//! The hosted device's `UniqueID` is part of the incarnation too: a
//! restart can bring a *different* device back behind number 0
//! ([`AlpacaDeviceStub::restart_as`]), which is what a driver that
//! numbers its devices in USB enumeration order does after a power
//! cycle. rp's identity-pin scenarios (rp.md § Device Identity Pin) use
//! it, and wait on the count of `configureddevices` reads the current
//! incarnation has served instead of sleeping.
//!
//! The listening socket is bound once and held for the stub's whole
//! life, through every stop and restart (`held_port` says why).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use axum::extract::{Path, RawQuery};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::json;

use super::held_port::{self, SharedListener};

/// ASCOM `NOT_CONNECTED` error number (0x407), answered by device reads
/// while the stub's server-side `Connected` state is false.
const NOT_CONNECTED_ERROR_NUMBER: u32 = 0x407;
/// ASCOM `NOT_IMPLEMENTED` error number (0x400), answered by the
/// focuser's `Temperature` read when its probe is scripted absent.
const NOT_IMPLEMENTED_ERROR_NUMBER: u32 = 0x400;
/// ASCOM `INVALID_VALUE` error number (0x401), answered by the
/// observing-conditions variant's `TimeSinceLastUpdate` for a sensor
/// name other than the empty one.
const INVALID_VALUE_ERROR_NUMBER: u32 = 0x401;
/// ASCOM `UNSPECIFIED_ERROR` error number (0x500), answered by the
/// focuser's `Temperature` read when its probe is scripted faulty.
const UNSPECIFIED_ERROR_NUMBER: u32 = 0x500;
/// The error number ASCOM Remote answers with when the COM driver it
/// serves has no `SupportedActions` member: HRESULT 0x80131500 as a
/// signed 32-bit integer, outside ASCOM's 0x400..=0xFFF range.
const DOTNET_EXCEPTION_ERROR_NUMBER: i32 = -2_146_233_088;
/// The message ASCOM Remote sends with [`DOTNET_EXCEPTION_ERROR_NUMBER`].
const NO_SUPPORTED_ACTIONS_MESSAGE: &str =
    "'System.__ComObject' does not contain a definition for 'SupportedActions'";

/// Canned invariant sensor metadata served by the [`StubDevice::Camera`]
/// variant once connected, mirroring what rp's connect routine caches.
pub const STUB_CAMERA_MAX_ADU: u32 = 65_535;
/// Pixel pitch in microns for both axes.
pub const STUB_CAMERA_PIXEL_SIZE_UM: f64 = 3.76;
/// Sensor width in pixels.
pub const STUB_CAMERA_WIDTH_PX: u32 = 1920;
/// Sensor height in pixels.
pub const STUB_CAMERA_HEIGHT_PX: u32 = 1080;

/// The `UniqueID` a stub lists for its device unless a scenario names
/// another.
pub const STUB_DEFAULT_UNIQUE_ID: &str = "bdd-alpaca-recovery-stub-0";

/// Which single device the stub hosts at device number 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StubDevice {
    SafetyMonitor,
    Camera,
    Focuser,
    ObservingConditions,
    /// A parked mount whose driver cannot answer `SupportedActions`:
    /// `AtPark`, `CanPark` and `CanUnpark` answer `true`, and
    /// `SupportedActions` answers the .NET exception ASCOM Remote relays.
    Telescope,
}

impl StubDevice {
    const fn type_name(self) -> &'static str {
        match self {
            Self::SafetyMonitor => "SafetyMonitor",
            Self::Camera => "Camera",
            Self::Focuser => "Focuser",
            Self::ObservingConditions => "ObservingConditions",
            Self::Telescope => "Telescope",
        }
    }

    const fn api_path(self) -> &'static str {
        match self {
            Self::SafetyMonitor => "safetymonitor",
            Self::Camera => "camera",
            Self::Focuser => "focuser",
            Self::ObservingConditions => "observingconditions",
            Self::Telescope => "telescope",
        }
    }
}

/// What the focuser variant's `Temperature` property answers while
/// connected. Models the probe, not the process: it carries over a
/// [`AlpacaDeviceStub::restart`] like the safety monitor's reading.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FocuserProbe {
    /// A reading in °C.
    Reading(f64),
    /// No probe: ASCOM `NOT_IMPLEMENTED` (0x400), what a focuser
    /// without a temperature sensor answers.
    NotImplemented,
    /// A wired probe whose read fails: ASCOM `UNSPECIFIED_ERROR`
    /// (0x500).
    Fault,
}

/// What one ASCOM property of the observing-conditions variant answers
/// while connected. Models the sensor, not the process: the answers
/// carry over a [`AlpacaDeviceStub::restart`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SensorAnswer {
    /// A reading, in the property's ASCOM unit.
    Value(f64),
    /// No such sensor: ASCOM `NOT_IMPLEMENTED` (0x400). What a property
    /// the scenario scripts nothing for answers.
    NotImplemented,
    /// A sensor whose read fails: ASCOM `UNSPECIFIED_ERROR` (0x500).
    Fault,
    /// A bare HTTP 500 with a plain-text body and no Alpaca envelope.
    HttpError,
    /// No answer at all: the request is held open until the client
    /// gives up on it.
    NoAnswer,
}

/// Server-side state of one stub incarnation. A [`AlpacaDeviceStub::restart`]
/// replaces it wholesale, which is the point: the fresh incarnation has
/// `connected = false`, like a freshly restarted device service.
#[derive(Debug)]
struct StubState {
    connected: AtomicBool,
    is_safe: AtomicBool,
    probe: RwLock<FocuserProbe>,
    /// What `StepSize` answers: microns, or `NOT_IMPLEMENTED` when `None`.
    step_size_um: RwLock<Option<f64>>,
    /// The observing-conditions variant's scripted answers, keyed by the
    /// ASCOM property's lower-case path name.
    sensors: RwLock<BTreeMap<String, SensorAnswer>>,
    /// `Temperature` reads served while connected by this incarnation.
    temperature_reads: AtomicU32,
    /// The `UniqueID` this incarnation lists for its device.
    unique_id: String,
    /// `configureddevices` reads served by this incarnation.
    device_list_reads: AtomicU32,
    /// `Connected = true` requests this incarnation has taken.
    connect_requests: AtomicU32,
    /// `Connected = false` requests this incarnation has taken.
    disconnect_requests: AtomicU32,
    /// The process the restart routes name: a restart request replaces it
    /// once the stub has played its restart.
    instance: RwLock<String>,
    /// Restart requests this incarnation has taken.
    restart_requests: AtomicU32,
}

/// In-process Alpaca device service that can be stopped and brought
/// back on the same port. Hold the handle alive for the scenario;
/// dropping it shuts the listener down best-effort.
#[derive(Debug)]
pub struct AlpacaDeviceStub {
    port: u16,
    device: StubDevice,
    state: Arc<StubState>,
    /// The one socket the stub ever listens on; shared with whichever
    /// task currently owns the port — the server, or the refuser that
    /// stands in for a stopped service.
    listener: Arc<tokio::net::TcpListener>,
    /// Ends the current task (server or refuser).
    shutdown_tx: Option<tokio::sync::oneshot::Sender<()>>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl AlpacaDeviceStub {
    /// Spawn the stub on an OS-assigned loopback port, with the device
    /// disconnected (as a freshly started service would be) and — for
    /// the safety-monitor variant — reporting safe once connected.
    ///
    /// # Panics
    ///
    /// Panics if no loopback port can be bound.
    #[must_use]
    pub fn start(device: StubDevice) -> Self {
        Self::start_as(device, STUB_DEFAULT_UNIQUE_ID)
    }

    /// [`Self::start`], listing the device under `unique_id`.
    ///
    /// # Panics
    ///
    /// Panics if no loopback port can be bound.
    #[must_use]
    pub fn start_as(device: StubDevice, unique_id: &str) -> Self {
        let listener = held_port::bind_loopback().expect("failed to bind Alpaca stub");
        let port = listener
            .local_addr()
            .expect("stub has no local addr")
            .port();
        let mut stub = Self {
            port,
            device,
            state: fresh_state(
                true,
                FocuserProbe::NotImplemented,
                BTreeMap::new(),
                unique_id,
            ),
            listener: Arc::new(listener),
            shutdown_tx: None,
            task: None,
        };
        stub.serve();
        stub
    }

    /// Allocate a port and return with the service **not** running —
    /// the "device service was down when rp started" opening position.
    /// Bring it up later with [`Self::restart`].
    ///
    /// # Panics
    ///
    /// Panics if no loopback port can be bound.
    pub async fn start_stopped(device: StubDevice) -> Self {
        let mut stub = Self::start(device);
        stub.stop().await;
        stub
    }

    /// The base URL rp's `alpaca_url` config should point at. Stable
    /// across [`Self::stop`] / [`Self::restart`].
    #[must_use]
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// Stop the service: every request from now on fails at the
    /// transport (the connection is accepted and dropped unanswered),
    /// as against a service that is down — but the port stays bound,
    /// so nothing else can take it before [`Self::restart`].
    pub async fn stop(&mut self) {
        self.halt().await;
        self.refuse();
    }

    /// Bring the service back on the same port with fresh server-side
    /// state — `Connected` is false again, exactly like a restarted
    /// device service. The configured `is_safe` reading, the focuser
    /// probe and the observing-conditions answers carry over (they model
    /// the weather and the sensors, not the process); the read counter
    /// starts from zero.
    pub async fn restart(&mut self) {
        let unique_id = self.state.unique_id.clone();
        self.restart_as(&unique_id).await;
    }

    /// [`Self::restart`] with a different device behind number 0: the
    /// fresh incarnation lists its device under `unique_id`. What a
    /// driver that numbers devices in USB enumeration order does when a
    /// power cycle reorders them.
    pub async fn restart_as(&mut self, unique_id: &str) {
        self.restart_with(unique_id, false).await;
    }

    /// [`Self::restart_as`], with the fresh incarnation's device already
    /// switched on, as another client of the service would leave it: a
    /// client polling `Connected` reads true from the first request on,
    /// although the device behind number 0 is a different one.
    pub async fn restart_as_switched_on(&mut self, unique_id: &str) {
        self.restart_with(unique_id, true).await;
    }

    async fn restart_with(&mut self, unique_id: &str, connected: bool) {
        self.halt().await;
        self.state = fresh_state(
            self.state.is_safe.load(Ordering::SeqCst),
            self.focuser_probe(),
            self.sensor_answers(),
            unique_id,
        );
        self.state.connected.store(connected, Ordering::SeqCst);
        self.serve();
    }

    /// How many `configureddevices` reads the current incarnation has
    /// served. Resets to zero on a restart. A scenario waits on this to
    /// know rp has looked the device up again.
    #[must_use]
    pub fn device_list_reads(&self) -> u32 {
        self.state.device_list_reads.load(Ordering::SeqCst)
    }

    /// How many `Connected = true` requests the current incarnation has
    /// taken. Resets to zero on a restart.
    #[must_use]
    pub fn connect_requests(&self) -> u32 {
        self.state.connect_requests.load(Ordering::SeqCst)
    }

    /// How many `Connected = false` requests the current incarnation has
    /// taken. Resets to zero on a restart.
    #[must_use]
    pub fn disconnect_requests(&self) -> u32 {
        self.state.disconnect_requests.load(Ordering::SeqCst)
    }

    /// How many restart requests (`POST /service/v1/restart`) the current
    /// incarnation has taken. Resets to zero on [`Self::restart`]; the
    /// restart a request plays does not reset it.
    #[must_use]
    pub fn restart_requests(&self) -> u32 {
        self.state.restart_requests.load(Ordering::SeqCst)
    }

    /// Set the reading the safety-monitor variant reports while
    /// connected.
    pub fn set_is_safe(&self, is_safe: bool) {
        self.state.is_safe.store(is_safe, Ordering::SeqCst);
    }

    /// Whether a client has issued `Connected = true` to the current
    /// incarnation.
    #[must_use]
    pub fn is_connected(&self) -> bool {
        self.state.connected.load(Ordering::SeqCst)
    }

    /// Script what the focuser variant's `Temperature` read answers
    /// from now on. Takes effect on the next read, stopped or running.
    ///
    /// # Panics
    ///
    /// Panics if the probe lock was poisoned by a panicking request
    /// handler — a stub bug, not a scenario condition.
    pub fn set_focuser_probe(&self, probe: FocuserProbe) {
        *self.state.probe.write().expect("stub probe lock poisoned") = probe;
    }

    /// Script what the focuser variant's `StepSize` read answers:
    /// `Some(microns)` is the value, `None` ASCOM `NOT_IMPLEMENTED`,
    /// what a driver without the property answers. Fresh stubs answer
    /// `NOT_IMPLEMENTED`.
    ///
    /// # Panics
    ///
    /// Panics if the lock was poisoned by a panicking request handler.
    pub fn set_focuser_step_size(&self, microns: Option<f64>) {
        *self
            .state
            .step_size_um
            .write()
            .expect("stub step-size lock poisoned") = microns;
    }

    /// The focuser variant's scripted probe.
    ///
    /// # Panics
    ///
    /// Panics if the probe lock was poisoned (see
    /// [`Self::set_focuser_probe`]).
    #[must_use]
    pub fn focuser_probe(&self) -> FocuserProbe {
        *self.state.probe.read().expect("stub probe lock poisoned")
    }

    /// How many `Temperature` reads the current incarnation has served
    /// while connected — reads refused as `NOT_CONNECTED` do not count.
    /// Resets to zero on [`Self::restart`]. A scenario waits on this
    /// to know rp's temperature watch has polled again.
    #[must_use]
    pub fn focuser_probe_reads(&self) -> u32 {
        self.state.temperature_reads.load(Ordering::SeqCst)
    }

    /// Script what the observing-conditions variant answers for the
    /// ASCOM property `property` (any case, e.g. `"Temperature"`, or
    /// `"TimeSinceLastUpdate"` for the empty sensor name) from now on.
    ///
    /// # Panics
    ///
    /// Panics if the sensors lock was poisoned by a panicking request
    /// handler — a stub bug, not a scenario condition.
    pub fn set_sensor(&self, property: &str, answer: SensorAnswer) {
        self.state
            .sensors
            .write()
            .expect("stub sensors lock poisoned")
            .insert(property.to_ascii_lowercase(), answer);
    }

    /// The observing-conditions variant's scripted answers.
    fn sensor_answers(&self) -> BTreeMap<String, SensorAnswer> {
        self.state
            .sensors
            .read()
            .expect("stub sensors lock poisoned")
            .clone()
    }

    /// End whichever task holds the port (server or refuser) and wait
    /// for it, so the next task is the socket's only user.
    async fn halt(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }

    /// Serve the device on the shared socket.
    fn serve(&mut self) {
        let app = router(self.device, self.state.clone());
        let listener = SharedListener(self.listener.clone());
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = shutdown_rx.await;
                })
                .await
                .expect("Alpaca device stub failed");
        });
        self.shutdown_tx = Some(shutdown_tx);
        self.task = Some(task);
    }

    /// Stand in for a stopped service, keeping the port bound.
    fn refuse(&mut self) {
        let (shutdown_tx, task) = held_port::refuse(self.listener.clone());
        self.shutdown_tx = Some(shutdown_tx);
        self.task = Some(task);
    }
}

impl Drop for AlpacaDeviceStub {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

fn fresh_state(
    is_safe: bool,
    probe: FocuserProbe,
    sensors: BTreeMap<String, SensorAnswer>,
    unique_id: &str,
) -> Arc<StubState> {
    Arc::new(StubState {
        connected: AtomicBool::new(false),
        is_safe: AtomicBool::new(is_safe),
        probe: RwLock::new(probe),
        step_size_um: RwLock::new(None),
        sensors: RwLock::new(sensors),
        temperature_reads: AtomicU32::new(0),
        unique_id: unique_id.to_string(),
        device_list_reads: AtomicU32::new(0),
        connect_requests: AtomicU32::new(0),
        disconnect_requests: AtomicU32::new(0),
        instance: RwLock::new(next_instance()),
        restart_requests: AtomicU32::new(0),
    })
}

/// A process id no stub process has named before.
fn next_instance() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    format!("stub-process-{}", NEXT.fetch_add(1, Ordering::SeqCst))
}

/// How long a stub asked to restart takes to come back as a new process:
/// long enough that a client sees the old process first.
const STUB_RESTART_DELAY: Duration = Duration::from_millis(300);

fn router(device: StubDevice, state: Arc<StubState>) -> Router {
    let connected_path = format!("/api/v1/{}/0/connected", device.api_path());

    let devices_body = json!({
        "Value": [{
            "DeviceName": "Recovery Stub",
            "DeviceType": device.type_name(),
            "DeviceNumber": 0,
            "UniqueID": state.unique_id
        }],
        "ErrorNumber": 0,
        "ErrorMessage": ""
    });

    let devices_state = state.clone();
    let get_connected_state = state.clone();
    let put_connected_state = state.clone();
    let app = Router::new()
        .route(
            "/management/v1/configureddevices",
            get(move || {
                let body = devices_body.clone();
                let state = devices_state.clone();
                async move {
                    state.device_list_reads.fetch_add(1, Ordering::SeqCst);
                    Json(body)
                }
            }),
        )
        .route(
            &connected_path,
            // `Connected` itself is readable while disconnected — it is
            // how a client finds out.
            get(move || {
                let state = get_connected_state.clone();
                async move { value_response(&json!(state.connected.load(Ordering::SeqCst))) }
            })
            .put(move |form: axum::Form<Vec<(String, String)>>| {
                let state = put_connected_state.clone();
                async move {
                    let requested = form
                        .0
                        .iter()
                        .find(|(k, _)| k == "Connected")
                        .is_some_and(|(_, v)| v.eq_ignore_ascii_case("true"));
                    state.connected.store(requested, Ordering::SeqCst);
                    let counter = if requested {
                        &state.connect_requests
                    } else {
                        &state.disconnect_requests
                    };
                    counter.fetch_add(1, Ordering::SeqCst);
                    Json(json!({ "ErrorNumber": 0, "ErrorMessage": "" }))
                }
            }),
        );

    let app = restart_routes(app, &state);
    match device {
        StubDevice::SafetyMonitor => safety_monitor_routes(app, state),
        StubDevice::Camera => camera_routes(app, &state),
        StubDevice::Focuser => focuser_routes(app, state),
        StubDevice::ObservingConditions => observing_conditions_routes(app, state),
        StubDevice::Telescope => telescope_routes(app, &state),
    }
}

/// A driver service's restart routes
/// (docs/crates/rusty-photon-service-lifecycle.md § Restart on request).
/// A request is answered with the current process, which the stub
/// replaces [`STUB_RESTART_DELAY`] later with a new one whose device is
/// disconnected, as a restarted service's is.
fn restart_routes(app: Router, state: &Arc<StubState>) -> Router {
    let instance_state = Arc::clone(state);
    let restart_state = Arc::clone(state);
    app.route(
        "/service/v1/instance",
        get(move || {
            let state = Arc::clone(&instance_state);
            async move { Json(json!({ "instance": *state.instance.read().expect("stub instance lock poisoned") })) }
        }),
    )
    .route(
        "/service/v1/restart",
        axum::routing::post(move |_: Json<serde_json::Value>| {
            let state = Arc::clone(&restart_state);
            async move {
                state.restart_requests.fetch_add(1, Ordering::SeqCst);
                let current = state.instance.read().expect("stub instance lock poisoned").clone();
                tokio::spawn(async move {
                    tokio::time::sleep(STUB_RESTART_DELAY).await;
                    state.connected.store(false, Ordering::SeqCst);
                    *state.instance.write().expect("stub instance lock poisoned") = next_instance();
                });
                (
                    axum::http::StatusCode::ACCEPTED,
                    Json(json!({ "instance": current })),
                )
            }
        }),
    )
}

/// `IsSafe`, gated on `Connected`.
fn safety_monitor_routes(app: Router, state: Arc<StubState>) -> Router {
    app.route(
        "/api/v1/safetymonitor/0/issafe",
        get(move || {
            let state = state.clone();
            async move {
                if state.connected.load(Ordering::SeqCst) {
                    value_response(&json!(state.is_safe.load(Ordering::SeqCst)))
                } else {
                    not_connected_response()
                }
            }
        }),
    )
}

/// The connect-time property cache rp reads, gated on `Connected`.
fn camera_routes(app: Router, state: &Arc<StubState>) -> Router {
    let mut with_metadata = app;
    for (path, value) in [
        ("/api/v1/camera/0/maxadu", json!(STUB_CAMERA_MAX_ADU)),
        (
            "/api/v1/camera/0/pixelsizex",
            json!(STUB_CAMERA_PIXEL_SIZE_UM),
        ),
        (
            "/api/v1/camera/0/pixelsizey",
            json!(STUB_CAMERA_PIXEL_SIZE_UM),
        ),
        ("/api/v1/camera/0/cameraxsize", json!(STUB_CAMERA_WIDTH_PX)),
        ("/api/v1/camera/0/cameraysize", json!(STUB_CAMERA_HEIGHT_PX)),
    ] {
        let route_state = state.clone();
        with_metadata = with_metadata.route(
            path,
            get(move || {
                let state = route_state.clone();
                async move {
                    if state.connected.load(Ordering::SeqCst) {
                        value_response(&value)
                    } else {
                        not_connected_response()
                    }
                }
            }),
        );
    }
    with_metadata
}

/// `Temperature`, gated on `Connected`, answering the scripted probe
/// and counting every read it serves; `StepSize`, gated the same way,
/// answering the scripted microns or `NOT_IMPLEMENTED`.
fn focuser_routes(app: Router, state: Arc<StubState>) -> Router {
    let step_state = state.clone();
    app.route(
        "/api/v1/focuser/0/stepsize",
        get(move || {
            let state = step_state.clone();
            async move {
                if !state.connected.load(Ordering::SeqCst) {
                    return not_connected_response();
                }
                let microns = *state
                    .step_size_um
                    .read()
                    .expect("stub step-size lock poisoned");
                microns.map_or_else(
                    || {
                        error_response(
                            NOT_IMPLEMENTED_ERROR_NUMBER,
                            "NOT_IMPLEMENTED: StepSize is not implemented",
                        )
                    },
                    |value| value_response(&json!(value)),
                )
            }
        }),
    )
    .route(
        "/api/v1/focuser/0/temperature",
        get(move || {
            let state = state.clone();
            async move {
                if !state.connected.load(Ordering::SeqCst) {
                    return not_connected_response();
                }
                state.temperature_reads.fetch_add(1, Ordering::SeqCst);
                let probe = *state.probe.read().expect("stub probe lock poisoned");
                match probe {
                    FocuserProbe::Reading(value) => value_response(&json!(value)),
                    FocuserProbe::NotImplemented => error_response(
                        NOT_IMPLEMENTED_ERROR_NUMBER,
                        "NOT_IMPLEMENTED: Temperature is not implemented",
                    ),
                    FocuserProbe::Fault => error_response(
                        UNSPECIFIED_ERROR_NUMBER,
                        "UNSPECIFIED_ERROR: the temperature probe did not answer",
                    ),
                }
            }
        }),
    )
}

/// `AtPark`, `CanPark` and `CanUnpark` answering `true` and
/// `SupportedActions` answering the .NET exception, all gated on
/// `Connected`.
fn telescope_routes(app: Router, state: &Arc<StubState>) -> Router {
    let mut parked = app;
    for path in [
        "/api/v1/telescope/0/atpark",
        "/api/v1/telescope/0/canpark",
        "/api/v1/telescope/0/canunpark",
    ] {
        let route_state = state.clone();
        parked = parked.route(
            path,
            get(move || {
                let state = route_state.clone();
                async move {
                    if state.connected.load(Ordering::SeqCst) {
                        value_response(&json!(true))
                    } else {
                        not_connected_response()
                    }
                }
            }),
        );
    }
    let actions_state = state.clone();
    parked.route(
        "/api/v1/telescope/0/supportedactions",
        get(move || {
            let state = actions_state.clone();
            async move {
                if !state.connected.load(Ordering::SeqCst) {
                    return not_connected_response();
                }
                Json(json!({
                    "ErrorNumber": DOTNET_EXCEPTION_ERROR_NUMBER,
                    "ErrorMessage": NO_SUPPORTED_ACTIONS_MESSAGE,
                }))
            }
        }),
    )
}

/// Every observing-conditions property, gated on `Connected`, answering
/// its scripted [`SensorAnswer`]; `TimeSinceLastUpdate` answers its
/// script for the empty sensor name only.
fn observing_conditions_routes(app: Router, state: Arc<StubState>) -> Router {
    app.route(
        "/api/v1/observingconditions/0/{property}",
        get(
            move |Path(property): Path<String>, RawQuery(query): RawQuery| {
                let state = state.clone();
                async move {
                    if !state.connected.load(Ordering::SeqCst) {
                        return not_connected_response().into_response();
                    }
                    let property = property.to_ascii_lowercase();
                    if property == "timesincelastupdate" && !names_no_sensor(query.as_deref()) {
                        return error_response(
                            INVALID_VALUE_ERROR_NUMBER,
                            "INVALID_VALUE: the stub scripts TimeSinceLastUpdate for the empty sensor name only",
                        )
                        .into_response();
                    }
                    let answer = state
                        .sensors
                        .read()
                        .expect("stub sensors lock poisoned")
                        .get(&property)
                        .copied()
                        .unwrap_or(SensorAnswer::NotImplemented);
                    sensor_response(&property, answer).await
                }
            },
        ),
    )
}

/// Whether a request's query names the empty sensor: its `SensorName`
/// parameter (any case, as Alpaca parameter names are) is absent or
/// empty.
fn names_no_sensor(query: Option<&str>) -> bool {
    query.unwrap_or_default().split('&').all(|pair| {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        !key.eq_ignore_ascii_case("SensorName") || value.is_empty()
    })
}

async fn sensor_response(property: &str, answer: SensorAnswer) -> Response {
    match answer {
        SensorAnswer::Value(value) => value_response(&json!(value)).into_response(),
        SensorAnswer::NotImplemented => error_response(
            NOT_IMPLEMENTED_ERROR_NUMBER,
            &format!("NOT_IMPLEMENTED: {property} is not implemented"),
        )
        .into_response(),
        SensorAnswer::Fault => error_response(
            UNSPECIFIED_ERROR_NUMBER,
            &format!("UNSPECIFIED_ERROR: the {property} sensor did not answer"),
        )
        .into_response(),
        SensorAnswer::HttpError => (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            "Internal Server Error",
        )
            .into_response(),
        SensorAnswer::NoAnswer => std::future::pending().await,
    }
}

fn value_response(value: &serde_json::Value) -> Json<serde_json::Value> {
    Json(json!({ "Value": value, "ErrorNumber": 0, "ErrorMessage": "" }))
}

fn not_connected_response() -> Json<serde_json::Value> {
    error_response(
        NOT_CONNECTED_ERROR_NUMBER,
        "NOT_CONNECTED: the device is not connected",
    )
}

fn error_response(number: u32, message: &str) -> Json<serde_json::Value> {
    Json(json!({ "ErrorNumber": number, "ErrorMessage": message }))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    async fn get_json(url: &str) -> serde_json::Value {
        reqwest::Client::new()
            .get(url)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    async fn put_connected(base: &str, path: &str, connected: bool) {
        let resp: serde_json::Value = reqwest::Client::new()
            .put(format!("{base}{path}"))
            .form(&[("Connected", if connected { "True" } else { "False" })])
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(resp["ErrorNumber"], 0, "PUT connected failed: {resp}");
    }

    #[tokio::test]
    async fn safety_monitor_reads_not_connected_until_connected() {
        let stub = AlpacaDeviceStub::start(StubDevice::SafetyMonitor);
        let base = stub.url();

        let devices = get_json(&format!("{base}/management/v1/configureddevices")).await;
        assert_eq!(devices["Value"][0]["DeviceType"], "SafetyMonitor");

        let before = get_json(&format!("{base}/api/v1/safetymonitor/0/issafe")).await;
        assert_eq!(
            before["ErrorNumber"], NOT_CONNECTED_ERROR_NUMBER,
            "a disconnected monitor must answer NOT_CONNECTED, got: {before}"
        );

        put_connected(&base, "/api/v1/safetymonitor/0/connected", true).await;
        let after = get_json(&format!("{base}/api/v1/safetymonitor/0/issafe")).await;
        assert_eq!(
            after["Value"], true,
            "connected monitor reads safe: {after}"
        );

        stub.set_is_safe(false);
        let unsafe_reading = get_json(&format!("{base}/api/v1/safetymonitor/0/issafe")).await;
        assert_eq!(
            unsafe_reading["Value"], false,
            "set_is_safe must flip the reading: {unsafe_reading}"
        );
    }

    /// The port is never released: while the stub is stopped nothing
    /// else can bind it, so a concurrent shard's server can never sit
    /// where rp expects the stopped device.
    #[tokio::test]
    async fn the_port_stays_bound_while_stopped() {
        let mut stub = AlpacaDeviceStub::start(StubDevice::SafetyMonitor);
        let base = stub.url();
        stub.stop().await;

        let addr = base.trim_start_matches("http://").to_owned();
        let taken = std::net::TcpListener::bind(&addr).map(|_| ());
        assert!(
            taken.is_err(),
            "a stopped stub must keep its port bound, but a second bind succeeded"
        );

        stub.restart().await;
        let connected = get_json(&format!("{base}/api/v1/safetymonitor/0/connected")).await;
        assert_eq!(
            connected["Value"], false,
            "the restarted stub must serve on the original port: {connected}"
        );
    }

    #[tokio::test]
    async fn restart_rebinds_the_same_port_and_forgets_connected() {
        let mut stub = AlpacaDeviceStub::start(StubDevice::SafetyMonitor);
        let base = stub.url();
        put_connected(&base, "/api/v1/safetymonitor/0/connected", true).await;
        assert!(stub.is_connected());

        stub.restart().await;
        assert_eq!(stub.url(), base, "restart must keep the port");
        let connected = get_json(&format!("{base}/api/v1/safetymonitor/0/connected")).await;
        assert_eq!(
            connected["Value"], false,
            "a restarted service forgets Connected: {connected}"
        );
    }

    #[tokio::test]
    async fn stopped_stub_refuses_connections() {
        let mut stub = AlpacaDeviceStub::start(StubDevice::Camera);
        let base = stub.url();
        stub.stop().await;
        let err = reqwest::Client::new()
            .get(format!("{base}/api/v1/camera/0/connected"))
            .send()
            .await;
        assert!(err.is_err(), "a stopped stub must refuse connections");

        // And again after a stop that follows a restart: the refuser
        // takes the socket back from the server.
        stub.restart().await;
        stub.stop().await;
        let err = reqwest::Client::new()
            .get(format!("{base}/api/v1/camera/0/connected"))
            .send()
            .await;
        assert!(err.is_err(), "a re-stopped stub must refuse connections");
    }

    #[tokio::test]
    async fn camera_metadata_gated_on_connected() {
        let stub = AlpacaDeviceStub::start(StubDevice::Camera);
        let base = stub.url();
        let before = get_json(&format!("{base}/api/v1/camera/0/maxadu")).await;
        assert_eq!(before["ErrorNumber"], NOT_CONNECTED_ERROR_NUMBER);

        put_connected(&base, "/api/v1/camera/0/connected", true).await;
        let after = get_json(&format!("{base}/api/v1/camera/0/maxadu")).await;
        assert_eq!(after["Value"], STUB_CAMERA_MAX_ADU);
    }

    /// A restart can bring a different device back behind number 0;
    /// the device-list read count belongs to the incarnation.
    #[tokio::test]
    async fn restart_as_lists_another_device_and_resets_the_read_count() {
        let mut stub = AlpacaDeviceStub::start_as(StubDevice::Camera, "QHY600M-imaging");
        let base = stub.url();
        let devices = get_json(&format!("{base}/management/v1/configureddevices")).await;
        assert_eq!(devices["Value"][0]["UniqueID"], "QHY600M-imaging");
        assert_eq!(stub.device_list_reads(), 1);

        stub.restart_as("QHY5III678M-guiding").await;
        assert_eq!(stub.device_list_reads(), 0);
        let devices = get_json(&format!("{base}/management/v1/configureddevices")).await;
        assert_eq!(devices["Value"][0]["UniqueID"], "QHY5III678M-guiding");
        assert_eq!(stub.device_list_reads(), 1);

        stub.restart().await;
        let devices = get_json(&format!("{base}/management/v1/configureddevices")).await;
        assert_eq!(
            devices["Value"][0]["UniqueID"], "QHY5III678M-guiding",
            "a plain restart keeps the device the last incarnation hosted"
        );
    }

    /// A device another client switched on reads connected from the
    /// fresh incarnation's first request.
    #[tokio::test]
    async fn restart_as_switched_on_serves_a_connected_device() {
        let mut stub = AlpacaDeviceStub::start_as(StubDevice::Camera, "QHY600M-imaging");
        let base = stub.url();
        stub.restart_as_switched_on("QHY5III678M-guiding").await;
        assert!(stub.is_connected());
        let connected = get_json(&format!("{base}/api/v1/camera/0/connected")).await;
        assert_eq!(connected["Value"], true);
        let devices = get_json(&format!("{base}/management/v1/configureddevices")).await;
        assert_eq!(devices["Value"][0]["UniqueID"], "QHY5III678M-guiding");
    }

    /// A disconnected focuser answers `NOT_CONNECTED` without counting
    /// the read; connected, each scripted probe state maps to its wire
    /// answer and every served read is counted.
    #[tokio::test]
    async fn focuser_temperature_follows_the_scripted_probe_and_counts_reads() {
        let stub = AlpacaDeviceStub::start(StubDevice::Focuser);
        let base = stub.url();
        let temperature = format!("{base}/api/v1/focuser/0/temperature");

        let devices = get_json(&format!("{base}/management/v1/configureddevices")).await;
        assert_eq!(devices["Value"][0]["DeviceType"], "Focuser");

        let before = get_json(&temperature).await;
        assert_eq!(before["ErrorNumber"], NOT_CONNECTED_ERROR_NUMBER);
        assert_eq!(
            stub.focuser_probe_reads(),
            0,
            "a refused read is not counted"
        );

        put_connected(&base, "/api/v1/focuser/0/connected", true).await;
        let absent = get_json(&temperature).await;
        assert_eq!(absent["ErrorNumber"], NOT_IMPLEMENTED_ERROR_NUMBER);

        stub.set_focuser_probe(FocuserProbe::Reading(10.5));
        let reading = get_json(&temperature).await;
        assert_eq!(reading["Value"], 10.5);

        stub.set_focuser_probe(FocuserProbe::Fault);
        let fault = get_json(&temperature).await;
        assert_eq!(fault["ErrorNumber"], UNSPECIFIED_ERROR_NUMBER);

        assert_eq!(stub.focuser_probe_reads(), 3);
    }

    /// A disconnected mount answers `NOT_CONNECTED`; connected, it reads
    /// parked and able to park and unpark, and `SupportedActions`
    /// answers the .NET exception's error number and message.
    #[tokio::test]
    async fn telescope_reads_parked_and_cannot_list_its_actions() {
        let stub = AlpacaDeviceStub::start(StubDevice::Telescope);
        let base = stub.url();
        let member = |name: &str| format!("{base}/api/v1/telescope/0/{name}");

        let devices = get_json(&format!("{base}/management/v1/configureddevices")).await;
        assert_eq!(devices["Value"][0]["DeviceType"], "Telescope");
        let before = get_json(&member("atpark")).await;
        assert_eq!(before["ErrorNumber"], NOT_CONNECTED_ERROR_NUMBER);

        put_connected(&base, "/api/v1/telescope/0/connected", true).await;
        for name in ["atpark", "canpark", "canunpark"] {
            let answer = get_json(&member(name)).await;
            assert_eq!(answer["Value"], true, "{name}");
            assert_eq!(answer["ErrorNumber"], 0, "{name}");
        }
        let actions = get_json(&member("supportedactions")).await;
        assert_eq!(actions["ErrorNumber"], DOTNET_EXCEPTION_ERROR_NUMBER);
        assert_eq!(actions["ErrorMessage"], NO_SUPPORTED_ACTIONS_MESSAGE);
    }

    /// A disconnected device answers `NOT_CONNECTED`; connected, each
    /// property answers its script, one with none answers
    /// `NOT_IMPLEMENTED`, and `TimeSinceLastUpdate` answers its script
    /// for the empty sensor name only.
    #[tokio::test]
    async fn observing_conditions_answer_each_property_as_scripted() {
        let stub = AlpacaDeviceStub::start(StubDevice::ObservingConditions);
        let base = stub.url();
        let property = |name: &str| format!("{base}/api/v1/observingconditions/0/{name}");

        let devices = get_json(&format!("{base}/management/v1/configureddevices")).await;
        assert_eq!(devices["Value"][0]["DeviceType"], "ObservingConditions");

        stub.set_sensor("Temperature", SensorAnswer::Value(18.7));
        stub.set_sensor("Humidity", SensorAnswer::Fault);
        stub.set_sensor("TimeSinceLastUpdate", SensorAnswer::Value(4.0));
        let before = get_json(&property("temperature")).await;
        assert_eq!(before["ErrorNumber"], NOT_CONNECTED_ERROR_NUMBER);

        put_connected(&base, "/api/v1/observingconditions/0/connected", true).await;
        assert_eq!(get_json(&property("temperature")).await["Value"], 18.7);
        assert_eq!(
            get_json(&property("humidity")).await["ErrorNumber"],
            UNSPECIFIED_ERROR_NUMBER
        );
        assert_eq!(
            get_json(&property("cloudcover")).await["ErrorNumber"],
            NOT_IMPLEMENTED_ERROR_NUMBER
        );
        let since_any = get_json(&property("timesincelastupdate?SensorName=&ClientID=1")).await;
        assert_eq!(since_any["Value"], 4.0);
        let since_one = get_json(&property(
            "timesincelastupdate?sensorname=Temperature&ClientID=1",
        ))
        .await;
        assert_eq!(since_one["ErrorNumber"], INVALID_VALUE_ERROR_NUMBER);

        stub.set_sensor("Pressure", SensorAnswer::HttpError);
        let bare = reqwest::get(property("pressure")).await.unwrap();
        assert_eq!(bare.status(), reqwest::StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(bare.text().await.unwrap(), "Internal Server Error");

        stub.set_sensor("WindGust", SensorAnswer::NoAnswer);
        let held = reqwest::Client::new()
            .get(property("windgust"))
            .timeout(Duration::from_millis(200))
            .send()
            .await;
        assert!(
            held.unwrap_err().is_timeout(),
            "a property scripted to give no answer must hold the request open"
        );
    }

    /// The probe models the sensor, so it survives a restart; the read
    /// counter belongs to the incarnation, so it does not.
    #[tokio::test]
    async fn focuser_restart_keeps_the_probe_and_resets_the_read_count() {
        let mut stub = AlpacaDeviceStub::start(StubDevice::Focuser);
        let base = stub.url();
        stub.set_focuser_probe(FocuserProbe::Reading(4.0));
        put_connected(&base, "/api/v1/focuser/0/connected", true).await;
        let _ = get_json(&format!("{base}/api/v1/focuser/0/temperature")).await;
        assert_eq!(stub.focuser_probe_reads(), 1);

        stub.restart().await;
        assert_eq!(stub.focuser_probe(), FocuserProbe::Reading(4.0));
        assert_eq!(stub.focuser_probe_reads(), 0);
        put_connected(&base, "/api/v1/focuser/0/connected", true).await;
        let reading = get_json(&format!("{base}/api/v1/focuser/0/temperature")).await;
        assert_eq!(reading["Value"], 4.0);
    }
}
