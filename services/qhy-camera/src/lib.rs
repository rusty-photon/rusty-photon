#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(
    test,
    allow(
        clippy::arithmetic_side_effects,
        clippy::as_conversions,
        clippy::indexing_slicing
    )
)]
//! qhy-camera — ASCOM Alpaca **Camera** (+ optional **`FilterWheel`**) driver for
//! real QHYCCD hardware, built natively on the published `qhyccd-rs` crate.
//!
//! With no `usb_devices` list, the service enumerates every connected QHY
//! camera (and any CFW the probe finds on it) at startup and registers each as
//! an ASCOM device on one port, with a serial-derived `UniqueID`. With a list it
//! registers the list, in number order: the camera the USB join placed on each
//! entry's port, or a placeholder that says why there is none, and the wheel
//! each entry declares, at its own number — and a start or reload opens no
//! camera at all (`docs/services/qhy-camera.md` U1-U10). See
//! `docs/services/qhy-camera.md`.
//!
//! **Native dependency:** `qhyccd-rs → libqhyccd-sys` links the proprietary QHYCCD
//! SDK (`static=qhyccd`) + `libusb-1.0`, so this package does not build without
//! the SDK installed unless `QHYCCD_SKIP_NATIVE_LINK=1` omits the link, which
//! only a `simulation` build may do. The `simulation` feature makes the backend
//! hardware-free (`Sdk::new()` fabricates a QHY178M-Simulated camera) and, on
//! its own, still links the SDK.

// Curated test-scope allow list — documented in the root Cargo.toml [workspace.lints] block.
#![cfg_attr(
    test,
    allow(
        clippy::needless_pass_by_ref_mut,
        clippy::needless_pass_by_value,
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        clippy::used_underscore_binding,
        clippy::significant_drop_tightening,
        clippy::significant_drop_in_scrutinee,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        clippy::cast_possible_wrap,
        clippy::suboptimal_flops,
        clippy::too_many_lines,
        clippy::option_if_let_else,
        clippy::match_same_arms,
        clippy::float_cmp,
        clippy::similar_names,
        clippy::struct_excessive_bools,
    )
)]

pub mod backend;
pub mod camera;
pub mod claims;
pub mod config;
pub mod doctor;
pub mod error;
pub mod filterwheel;
pub mod preflight;
pub mod sdk_library;
pub mod setup;

pub use camera::QhyCameraDevice;
pub use claims::UsbSource;
pub use config::{
    load_effective_config, read_effective_config, AlpacaServerConfig, CliOverrides, Config,
    DeviceOverride, UsbDeviceEntry,
};
pub use error::{QhyCameraError, Result};
pub use filterwheel::{PlaceholderFilterWheel, QhyFilterWheelDevice};
pub use rusty_photon_driver::claims::{serve_and_rebuild, Ended};
pub use sdk_library::SdkLibrary;
pub use setup::QhyCameraDriver;

use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use ascom_alpaca::api::{CargoServerInfo, Device};
use ascom_alpaca::Server;
use rusty_photon_doctor_checks::claims::{Claims, Resolution};
use rusty_photon_doctor_checks::UsbScan;
use rusty_photon_driver::claims::{ClaimsPages, PlacedCamera, Rescan, Served, ServedWheel};
use rusty_photon_service_lifecycle::{ReloadSignal, Restart};
use rusty_photon_setup::SetupPages;
use rusty_photon_tls::config::TlsConfig;
use tracing::{debug, error, info, warn};

use crate::backend::{
    CameraHandle, FilterWheelHandle, QhyCameraHandle, QhyFilterWheelHandle, SharedCameraConnection,
};

/// What every device this service registers answers for `DriverInfo`,
/// placeholders included.
pub const DRIVER_INFO: &str = "rusty-photon qhy-camera";

/// The errors `build` and `start` return.
type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Builder for the qhy-camera ASCOM Alpaca server.
///
/// On [`build`](ServerBuilder::build) it registers the devices this
/// configuration serves and binds the HTTP listener — returning a
/// [`BoundServer`] that keeps the SDK alive for the serve.
#[derive(Default)]
pub struct ServerBuilder {
    config: Config,
    config_path: Option<PathBuf>,
    overrides: CliOverrides,
    reload: Option<ReloadSignal>,
    /// The runner's restart handle; none, and the restart routes are not
    /// served.
    restart: Option<Restart>,
    /// SDK injected by `main` (the only use is the test-only simulation
    /// backends); when `None`, `build()` opens the SDK with `Sdk::try_new()`,
    /// waiting in `Sdk::new()` only while a re-scan's try holds one.
    injected_sdk: Option<qhyccd_rs::Sdk>,
    /// Where a `usb_devices` list's USB scan comes from (U7); `None` takes
    /// this driver's default ([`claims::default_usb_source`]).
    usb_source: Option<UsbSource>,
    /// Which a build takes first, its USB scan or its SDK: this platform's
    /// unless a test sets it.
    order: Order,
    /// The SDK's library, which a build loads before it opens the SDK (PF4).
    sdk_library: SdkLibrary,
    /// The setup pages, set by [`Self::build`] when there is a config
    /// source and a reload path.
    pages: Option<Pages>,
}

impl ServerBuilder {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn with_config(mut self, config: Config) -> Self {
        self.config = config;
        self
    }

    /// Set the config source (persist path + CLI overrides) the setup pages
    /// save to. Together with [`Self::with_reload_signal`], serves them.
    #[must_use]
    pub fn with_config_source(mut self, path: PathBuf, overrides: CliOverrides) -> Self {
        self.config_path = Some(path);
        self.overrides = overrides;
        self
    }

    /// Provide the reload trigger a setup-page save fires after its response
    /// flushes.
    #[must_use]
    pub fn with_reload_signal(mut self, reload: ReloadSignal) -> Self {
        self.reload = Some(reload);
        self
    }

    /// The runner's restart handle, which `POST /service/v1/restart`
    /// requests (docs/crates/rusty-photon-service-lifecycle.md § Restart on
    /// request). Without one the restart routes are not served.
    #[must_use]
    pub fn with_restart(mut self, restart: Restart) -> Self {
        self.restart = Some(restart);
        self
    }

    /// Inject a pre-constructed SDK (used to select a simulation backend).
    /// With a `usb_devices` list it is the SDK's side of the join, so an empty
    /// one leaves every listed port's record unplaced (U7).
    #[must_use]
    pub fn with_sdk(mut self, sdk: qhyccd_rs::Sdk) -> Self {
        self.injected_sdk = Some(sdk);
        self
    }

    /// Take a `usb_devices` list's USB scan from `source` (U7) — a staged
    /// document, in a simulation build. The default is the host in a release
    /// build and the simulated camera's record in a simulation build.
    #[cfg(feature = "simulation")]
    #[must_use]
    pub fn with_usb_source(mut self, source: UsbSource) -> Self {
        self.usb_source = Some(source);
        self
    }

    /// Take the SDK's library from `library` (PF5) — a staged one, in a
    /// simulation build. The default is this platform's.
    #[cfg(feature = "simulation")]
    #[must_use]
    pub fn with_sdk_library(mut self, library: SdkLibrary) -> Self {
        self.sdk_library = library;
        self
    }

    /// Where this build's USB scan comes from.
    fn usb_source(&self) -> UsbSource {
        self.usb_source
            .clone()
            .unwrap_or_else(claims::default_usb_source)
    }

    /// Register the devices this configuration serves and bind the listener.
    ///
    /// With no `usb_devices` list, every camera the USB scan places, in port
    /// order, each probed for a CFW without `InitQHYCCD`, and only those: a
    /// camera the scan cannot place is never opened (see
    /// `register_enumerated`, U11). With a list, the list, opening nothing
    /// (see `register_list`). A camera's connect handshake happens later, on
    /// `set_connected(true)`; the device list is fixed at build, so a reload
    /// re-enumerates. Zero cameras is not a hard failure (C0).
    ///
    /// # Errors
    ///
    /// Returns [`QhyCameraError::Config`] if the list breaks a rule,
    /// [`QhyCameraError::Sdk`] if the SDK cannot be initialized or enumerate,
    /// [`QhyCameraError::Bind`] if the listener cannot be bound or its address
    /// read, and the responder's bind error if the config opts into discovery
    /// and that port is taken. A failed USB scan is not an error: it registers
    /// placeholders, or no camera without a list, and is retried (U6, U11).
    /// Nor is an SDK library that does not load: the server serves without
    /// the SDK, and the library is re-checked (PF4, PF6).
    pub async fn build(mut self) -> std::result::Result<BoundServer, BoxError> {
        // The load refuses a list that breaks a rule; checked again here
        // because registration depends on it — numbers 0..N-1 are what make
        // each entry's position its number — and a config built in code never
        // passed through a load.
        self.config.check_list().map_err(QhyCameraError::Config)?;
        let injected = self.injected_sdk.take();
        let mut server = Server::new(CargoServerInfo!());
        server.listen_addr = self.config.server.socket_addr();
        self.pages = self.setup_pages();
        let library = self.sdk_library.clone();
        // A check that panics has not loaded the library, like one that
        // errors: a re-check, never a failed start (PF4).
        let loaded = tokio::task::spawn_blocking(move || library.load())
            .await
            .unwrap_or_else(|error| Err(format!("the SDK library check did not finish: {error}")));
        let (registered, sdk) = match (loaded, &self.config.usb_devices) {
            (Err(reason), _) => (self.register_without_sdk(&mut server, &reason), None),
            (Ok(()), None) => self.register_enumerated(&mut server, injected).await?,
            (Ok(()), Some(list)) => self.register_list(&mut server, list, injected).await?,
        };
        if let Some(pages) = &self.pages {
            server.setup = Some(Arc::new(rusty_photon_driver::ServerPages(Arc::clone(
                &pages.setup,
            ))));
        }

        let tls = self.config.server.tls.clone();
        let router = rusty_photon_driver::restart::router(self.restart.clone())
            .fallback_service(server.into_service());

        // HTTP Basic Auth (config `server.auth`); absent means unauthenticated.
        let router = match &self.config.server.auth {
            Some(auth) => {
                if self.config.server.tls.is_none() {
                    warn!(
                        "Authentication is enabled but TLS is not. \
                         Credentials will be transmitted in cleartext. \
                         Consider enabling TLS (see `doctor --fix`)."
                    );
                }
                rp_auth::layer(router, auth)
            }
            None => router,
        };

        // The shared bind helper, as every service binds (docs/workspace.md
        // § Listening sockets): the in-process reload loop rebinds the same
        // port while a prior listener's connections linger in TIME_WAIT.
        let bind_addr = self.config.server.socket_addr();
        let listener = rusty_photon_tls::server::bind_dual_stack_tokio(bind_addr)
            .await
            .map_err(|source| QhyCameraError::Bind {
                port: self.config.server.port,
                source,
            })?;
        let local_addr = listener.local_addr().map_err(|e| QhyCameraError::Bind {
            port: self.config.server.port,
            source: e,
        })?;

        // Opt-in Alpaca UDP discovery responder (config `discovery_port`);
        // bound here so a taken port fails startup, run in start().
        let discovery =
            rusty_photon_driver::discovery::bind(local_addr, self.config.server.discovery_port)
                .await?;

        // Load-bearing: `bdd_infra::ServiceHandle` greps stdout for `bound_addr=`.
        // Console mode only: stdout is a dead handle under the Windows SCM,
        // and the only stdout consumer (bdd-infra's port parser) never runs
        // services with --service.
        if !rusty_photon_service_lifecycle::is_scm_service() {
            println!("Bound Alpaca server bound_addr={local_addr}");
        }
        info!(
            cameras = registered.cameras,
            filter_wheels = registered.filter_wheels,
            placeholders = registered.placeholders,
            "Service started successfully on {local_addr}"
        );

        Ok(BoundServer {
            listener,
            router,
            local_addr,
            tls,
            discovery,
            rescan: registered.rescan,
            sdk,
        })
    }

    /// The no-list default (U11): take the USB scan and the SDK, in this
    /// build's [`Order`], enumerate the SDK — each camera's id and model,
    /// before any open — place each SDK camera on a port, probe the placed
    /// cameras, and only those, for a CFW, and register them in port order,
    /// each with the wheel the probe found on it. A camera the join cannot
    /// place is never opened, and one the probe cannot open or close is not
    /// registered; both are logged. A failed scan keeps no SDK and registers
    /// nothing; it returns the re-scan to run instead (U6).
    async fn register_enumerated(
        &self,
        server: &mut Server,
        injected: Option<qhyccd_rs::Sdk>,
    ) -> std::result::Result<(Registered, Option<qhyccd_rs::Sdk>), BoxError> {
        let mut registered = Registered::default();
        let (scan, mut sdk, cameras) = match self.scan_and_enumerate(injected).await? {
            Ok(scanned) => scanned,
            Err(error) => {
                error!(
                    %error,
                    "the USB scan failed; no QHY camera is registered until a re-scan succeeds"
                );
                registered.rescan = Some(self.rescan());
                return Ok((registered, None));
            }
        };
        let seen = seen_ports(&scan);
        let models = self.config.usb_model_pairs();
        let claims = Claims::new(
            claims::normalizer(&models),
            claims::SERVICE,
            Ok(scan),
            claims::sdk_cameras(&cameras),
        );
        for note in claims.unplaced_notes() {
            warn!(%note, "without a usb_devices list, a camera the USB scan cannot place is not served");
        }
        // The join places only what the SDK enumerated, so every index is in
        // `cameras`; they, in port order, are the cameras to probe.
        let placed: Vec<(String, claims::Enumerated)> = claims
            .placed()
            .into_iter()
            .filter_map(|(index, port)| {
                let camera = cameras.get(index)?;
                debug!(camera = %camera.id, port, "a QHY camera is placed on a port");
                Some((port.to_string(), camera.clone()))
            })
            .collect();
        // The probe is SDK calls, a USB round trip each, so it runs on the
        // blocking pool.
        let probed: Vec<String> = placed.iter().map(|(_, camera)| camera.id.clone()).collect();
        let (sdk, unprobed) = tokio::task::spawn_blocking(move || {
            let unprobed = probe_cameras(&mut sdk, &probed);
            (sdk, unprobed)
        })
        .await?;
        self.record_placed(placed_without_list(&placed, &unprobed), Some(seen));

        // Ids of cameras that report a filter wheel (each CFW wraps a Camera with
        // the same SDK id). Every discovered CFW is registered — detection is the
        // source of truth, exactly as for cameras (no opt-in toggle). Used to pair
        // a camera with its CFW so both ASCOM devices share ONE physical
        // connection — disconnecting either device must not tear down the other's
        // handle (see SharedCameraConnection).
        let cfw_ids: std::collections::HashSet<String> =
            sdk.filter_wheels().map(|w| w.id().to_string()).collect();
        for (port, enumerated) in &placed {
            let id = &enumerated.id;
            if unprobed.contains(id) {
                continue;
            }
            let Some(camera) = sdk.cameras().find(|camera| camera.id() == id).cloned() else {
                continue;
            };
            let conn = self.register_camera(
                server,
                camera,
                port,
                &enumerated.model,
                self.config.devices.get(id),
                false,
            );
            registered.cameras = registered.cameras.saturating_add(1);
            if cfw_ids.contains(id) {
                // The CFW shares the camera's SDK id, so the per-serial override's
                // `name`/`description` belong to the camera, not the wheel — only
                // `filter_names` applies here. The wheel keeps its derived name.
                let filter_names = self
                    .config
                    .devices
                    .get(id)
                    .and_then(|d| d.filter_names.clone());
                self.register_wheel(server, conn, port, filter_names);
                registered.filter_wheels = registered.filter_wheels.saturating_add(1);
            }
        }
        if registered.cameras == 0 && unprobed.is_empty() {
            warn!("no QHY cameras registered; starting with no Camera devices");
        } else if registered.cameras == 0 {
            warn!(
                placed = unprobed.len(),
                "every QHY camera the USB scan placed failed its CFW probe (see the warnings \
                 above); starting with no Camera devices"
            );
        }
        Ok((registered, Some(sdk)))
    }

    /// A `usb_devices` list: take the USB scan and the SDK, in this build's
    /// [`Order`], enumerate the SDK — each camera's id and model, before any
    /// open — place each SDK camera on a port, and register the list: each
    /// entry in number order as the camera placed on its port (U5) or a
    /// placeholder that says why there is none (U4), then each declared wheel
    /// in wheel-number order, on its camera's connection or as a placeholder
    /// with its camera's reason (U10). Nothing is opened, and a camera on an
    /// unlisted port is never registered (U1). Returns what was registered,
    /// the re-scan to run when the scan failed (U6), and the SDK, which a
    /// failed scan never keeps.
    async fn register_list(
        &self,
        server: &mut Server,
        list: &[UsbDeviceEntry],
        injected: Option<qhyccd_rs::Sdk>,
    ) -> std::result::Result<(Registered, Option<qhyccd_rs::Sdk>), BoxError> {
        if list.is_empty() {
            warn!(
                "usb_devices is an empty list: no QHY camera is registered, every one is left \
                 to other applications"
            );
            return Ok((Registered::default(), None));
        }
        let (scan, sdk, cameras) = match self.scan_and_enumerate(injected).await? {
            Ok((scan, sdk, cameras)) => (Ok::<UsbScan, String>(scan), Some(sdk), cameras),
            Err(error) => {
                error!(
                    %error,
                    "the USB scan failed; every listed number is a placeholder until a re-scan \
                     succeeds"
                );
                (Err(error), None, Vec::new())
            }
        };
        let seen = scan.as_ref().ok().map(seen_ports);
        let models = self.config.usb_model_pairs();
        let claims = Claims::new(
            claims::normalizer(&models),
            claims::SERVICE,
            scan,
            claims::sdk_cameras(&cameras),
        );
        for (index, port) in claims.placed() {
            if !list.iter().any(|e| e.usb_port == port) {
                debug!(
                    camera = cameras.get(index).map_or("", |c| c.id.as_str()),
                    port, "a QHY camera on an unlisted port is neither opened nor served"
                );
            }
        }

        let mut registered = Registered::default();
        let mut wheels = Vec::new();
        for (entry, outcome) in resolve_list(&claims, list) {
            let camera = outcome.and_then(|index| {
                let model = cameras.get(index).map_or_default(|c| c.model.clone());
                sdk.as_ref()
                    .and_then(|sdk| sdk.cameras().nth(index).cloned())
                    .map(|camera| (camera, model))
                    .ok_or_else(|| {
                        format!("the join placed SDK camera {index}, which is not enumerated")
                    })
            });
            let wheel = match camera {
                Ok((camera, model)) => {
                    debug!(
                        device = entry.device_number,
                        port = %entry.usb_port,
                        camera = %camera.id(),
                        "a listed port holds a QHY camera"
                    );
                    let conn = self.register_camera(
                        server,
                        camera,
                        &entry.usb_port,
                        &model,
                        Some(&DeviceOverride::from(&entry)),
                        true,
                    );
                    registered.cameras = registered.cameras.saturating_add(1);
                    Ok(conn)
                }
                Err(reason) => {
                    self.register_placeholder(server, &entry, &reason);
                    registered.placeholders = registered.placeholders.saturating_add(1);
                    Err(reason)
                }
            };
            if let Some(number) = entry.filter_wheel_number {
                wheels.push((number, entry, wheel));
            }
        }
        self.record_placed(placed_with_list(&claims, &cameras), seen);
        self.register_declared_wheels(server, wheels, &mut registered);
        if claims.scan_error().is_some() {
            registered.rescan = Some(self.rescan());
        }
        Ok((registered, sdk))
    }

    /// Without the SDK's library (PF4): with no list register no camera, and
    /// with a list a placeholder at every listed number and declared wheel,
    /// in number order, naming `reason`. Nothing is scanned or opened. The
    /// returned registration carries the re-check that rebuilds the server
    /// once the library loads (PF6).
    fn register_without_sdk(&self, server: &mut Server, reason: &str) -> Registered {
        let mut registered = Registered::default();
        match &self.config.usb_devices {
            None => debug!("no QHY camera is registered until the SDK library loads"),
            Some(list) => {
                let mut entries = list.clone();
                entries.sort_by_key(|e| e.device_number);
                let mut wheels = Vec::new();
                for entry in entries {
                    self.register_placeholder(server, &entry, reason);
                    registered.placeholders = registered.placeholders.saturating_add(1);
                    if let Some(number) = entry.filter_wheel_number {
                        wheels.push((number, entry, Err(reason.to_string())));
                    }
                }
                self.register_declared_wheels(server, wheels, &mut registered);
            }
        }
        registered.rescan = Some(self.library_rescan());
        registered
    }

    /// Register the placeholder that holds `entry`'s camera number for
    /// `reason` (U4), with its setup page.
    fn register_placeholder(&self, server: &mut Server, entry: &UsbDeviceEntry, reason: &str) {
        warn!(
            device = entry.device_number,
            port = %entry.usb_port,
            %reason,
            "a listed number is held by a placeholder"
        );
        let mut placeholder = claims::placeholder(entry, reason.to_string());
        if let Some(pages) = &self.pages {
            let number = pages.claims.register(
                placeholder.static_name(),
                Served::Placeholder {
                    port: entry.usb_port.clone(),
                    reason: reason.to_string(),
                },
            );
            placeholder = placeholder.with_setup_pages(Arc::clone(&pages.setup), number);
        }
        server.devices.register(placeholder);
    }

    /// Register the wheels a list declares, in wheel-number order: each on
    /// its camera's connection, or as a placeholder with its camera's
    /// reason (U10).
    fn register_declared_wheels(
        &self,
        server: &mut Server,
        mut wheels: Vec<(u32, UsbDeviceEntry, DeclaredWheel)>,
        registered: &mut Registered,
    ) {
        wheels.sort_by_key(|(number, _, _)| *number);
        for (number, entry, wheel) in wheels {
            match wheel {
                Ok(conn) => {
                    debug!(filter_wheel = number, port = %entry.usb_port, "a declared filter wheel is served on its camera's connection");
                    self.register_wheel(server, conn, &entry.usb_port, entry.filter_names);
                    registered.filter_wheels = registered.filter_wheels.saturating_add(1);
                }
                Err(reason) => {
                    debug!(filter_wheel = number, port = %entry.usb_port, "a declared filter wheel is held by a placeholder, as its camera is");
                    let mut placeholder = claims::placeholder_wheel(&entry, reason.clone());
                    if let Some(pages) = &self.pages {
                        let number = pages.claims.register_wheel(
                            placeholder.static_name(),
                            ServedWheel::Placeholder {
                                port: entry.usb_port.clone(),
                                reason,
                            },
                        );
                        placeholder =
                            placeholder.with_setup_pages(Arc::clone(&pages.setup), number);
                    }
                    server.devices.register(placeholder);
                    registered.placeholders = registered.placeholders.saturating_add(1);
                }
            }
        }
    }

    /// This build's USB scan and the SDK, opened, taken in this build's
    /// [`Order`] (C0), and the SDK's cameras' ids and models, read before any
    /// open (U1). A failed scan keeps no SDK (U6).
    async fn scan_and_enumerate(
        &self,
        injected: Option<qhyccd_rs::Sdk>,
    ) -> std::result::Result<Scanned, BoxError> {
        let source = self.usb_source();
        // A collector that panics has failed to scan, like one that errors:
        // a re-scan, never a failed start (U6).
        let scan = async move {
            tokio::task::spawn_blocking(move || source.scan())
                .await
                .unwrap_or_else(|error| Err(format!("the USB scan did not finish: {error}")))
        };
        let open = async move {
            Ok::<_, BoxError>(tokio::task::spawn_blocking(move || take_sdk(injected)).await??)
        };
        let rescan = |sdk: qhyccd_rs::Sdk| async move {
            Ok::<_, BoxError>(tokio::task::spawn_blocking(move || rescan_sdk(sdk)).await?)
        };
        let (scan, sdk) = match take_in_order(self.order, open, scan, rescan).await? {
            Ok(taken) => taken,
            Err(error) => return Ok(Err(error)),
        };
        let (sdk, cameras) = tokio::task::spawn_blocking(move || {
            let cameras = claims::enumerate(&sdk);
            (sdk, cameras)
        })
        .await?;
        Ok(Ok((scan, sdk, cameras)))
    }

    /// Register `camera`, of `model` and placed on `port`, with its display
    /// overrides — `listed` when a `usb_devices` entry lists it — and return
    /// the physical connection a wheel on it shares.
    fn register_camera(
        &self,
        server: &mut Server,
        camera: qhyccd_rs::Camera,
        port: &str,
        model: &str,
        overrides: Option<&DeviceOverride>,
        listed: bool,
    ) -> Arc<SharedCameraConnection> {
        let id = camera.id().to_string();
        // One shared physical connection per camera; the Camera device and (if
        // present) the CFW device both hold it and refcount open/close.
        let conn = SharedCameraConnection::new(camera);
        let handle: Arc<dyn CameraHandle> = Arc::new(QhyCameraHandle::new(Arc::clone(&conn)));
        let mut device = QhyCameraDevice::new(handle, overrides);
        if let Some(pages) = &self.pages {
            // A QHY camera's `devices` override is keyed by its SDK id, which
            // is its `UniqueID` too.
            let number = pages.claims.register(
                device.static_name(),
                Served::Camera {
                    port: port.to_string(),
                    model: model.to_string(),
                    unique_id: device.unique_id().to_string(),
                    override_key: id.clone(),
                    listed,
                },
            );
            device = device.with_setup_pages(Arc::clone(&pages.setup), number);
        }
        server.devices.register(device);
        debug!(camera = %id, "registered Camera device");
        conn
    }

    /// Register a `FilterWheel` on `conn`, the physical connection of the
    /// camera placed on `port` it hangs off.
    fn register_wheel(
        &self,
        server: &mut Server,
        conn: Arc<SharedCameraConnection>,
        port: &str,
        filter_names: Option<Vec<String>>,
    ) {
        let id = conn.camera().id().to_string();
        let handle: Arc<dyn FilterWheelHandle> = Arc::new(QhyFilterWheelHandle::new(conn));
        let mut device = QhyFilterWheelDevice::new(handle, filter_names, None);
        if let Some(pages) = &self.pages {
            let number = pages.claims.register_wheel(
                device.static_name(),
                ServedWheel::Wheel {
                    port: port.to_string(),
                    unique_id: device.unique_id().to_string(),
                    override_key: id.clone(),
                },
            );
            device = device.with_setup_pages(Arc::clone(&pages.setup), number);
        }
        server.devices.register(device);
        debug!(filter_wheel = %id, "registered FilterWheel device");
    }

    /// The setup pages this build serves, when the builder has a config
    /// source and a reload path: the shared handler, saving to the file and
    /// rendering what this build runs, and the camera drivers' own part of
    /// the pages, with the wheels this driver's entries declare, which
    /// registration fills.
    fn setup_pages(&self) -> Option<Pages> {
        let (path, reload) = (self.config_path.clone()?, self.reload.clone()?);
        let claims = Arc::new(
            ClaimsPages::new(
                claims::SDK_NAME,
                claims::scan_cameras(self.usb_source()),
                rusty_photon_doctor_checks::claims::compare_ports,
            )
            .with_wheels(),
        );
        let setup = SetupPages::<QhyCameraDriver>::new(
            claims::SERVICE,
            self.config.clone(),
            path,
            self.overrides.clone(),
        )
        .with_reload(reload)
        .with_https(self.config.server.tls.is_some())
        .with_driver_pages(Arc::<ClaimsPages>::clone(&claims));
        Some(Pages {
            setup: Arc::new(setup),
            claims,
        })
    }

    /// Tell the pages the cameras the join `placed`, in port order, and the
    /// ports the scan `seen` records on. A failed scan (`seen` is `None`)
    /// tells nothing.
    fn record_placed(&self, placed: Vec<PlacedCamera>, seen: Option<Vec<String>>) {
        if let (Some(pages), Some(seen)) = (&self.pages, seen) {
            pages.claims.placed(placed, seen);
        }
    }

    /// The background re-scan after a failed USB scan (U6): each try takes
    /// this build's scan and, once that runs, checks the SDK enumerates; on
    /// the first try both pass,
    /// it ends its own server, which the caller rebuilds from the
    /// configuration it was serving ([`Ended::Rescanned`]), placing the
    /// cameras afresh, listed or not.
    fn rescan(&self) -> Rescan {
        let source = self.usb_source();
        Rescan::new(
            claims::SDK_NAME,
            move || source.scan().map(drop),
            || {
                // A failed scan's server holds no SDK, so another `Sdk` alive
                // in this process is the next server's, this try having
                // outlived its own, or the SDK check of a try that outlived
                // an earlier server: `try_new` answers rather than waits.
                qhyccd_rs::Sdk::try_new()
                    .map(drop)
                    .map_err(|e| format!("{e:#}"))
            },
        )
    }

    /// The background re-check after the SDK's library did not load (PF6):
    /// each try loads it and, once it loads, waits for a QHY camera working
    /// on the bus, then checks that the SDK opens; on the first try all
    /// pass, it ends its own server, which the caller rebuilds from the
    /// configuration it was serving ([`Ended::Rescanned`]).
    fn library_rescan(&self) -> Rescan {
        let library = self.sdk_library.clone();
        let source = self.usb_source();
        Rescan::after_missing_library(
            claims::SDK_NAME,
            move || library.try_load(),
            move || {
                // The SDK's first initialisation in this process: on Windows
                // a later one lists no camera that arrived after it (C9), so
                // it waits for a camera the pack's driver has bound.
                camera_on_the_bus(source.scan())?;
                // A server without the library holds no SDK, so another
                // `Sdk` alive in this process is a later server's or an
                // outlived try's, as for the failed scan's re-scan.
                qhyccd_rs::Sdk::try_new()
                    .map(drop)
                    .map_err(|e| format!("{e:#}"))
            },
        )
    }
}

/// Whether `scan`, a USB scan, holds a QHY camera that is working, which the
/// SDK's first initialisation waits for (PF6), and why not.
fn camera_on_the_bus(
    scan: std::result::Result<UsbScan, String>,
) -> std::result::Result<(), String> {
    if claims::bus_cameras(&scan?).is_empty() {
        return Err("no QHY camera is working on the bus yet".to_string());
    }
    Ok(())
}

/// Every port `scan` holds a record on that can be a QHY camera, placed or
/// not.
fn seen_ports(scan: &UsbScan) -> Vec<String> {
    claims::bus_cameras(scan)
        .into_iter()
        .map(|c| c.port)
        .collect()
}

/// Every camera the no-list default `placed`, in port order, keyed by its
/// SDK id, which the enumeration reads without an open. One the CFW probe
/// could not open or close — in `unprobed` — is served nowhere, and is
/// served by the reload only if its probe succeeds then (*Setup pages*).
fn placed_without_list(
    placed: &[(String, claims::Enumerated)],
    unprobed: &std::collections::HashSet<String>,
) -> Vec<PlacedCamera> {
    placed
        .iter()
        .map(|(port, camera)| PlacedCamera {
            port: port.clone(),
            override_key: Some(camera.id.clone()),
            served_if_opens: unprobed.contains(&camera.id),
        })
        .collect()
}

/// Every camera the join placed with a list, in port order, keyed by its SDK
/// id. A list's start opens none of them, listed or not, but the no-list
/// reload's CFW probe opens each, and the QHY SDK does not refuse an open of
/// a camera another application holds — measured, U11 — so each is taken as
/// served by that reload: an unlisted one too, with no wheel while another
/// application holds it (*Setup pages*).
fn placed_with_list(claims: &Claims<'_>, cameras: &[claims::Enumerated]) -> Vec<PlacedCamera> {
    claims
        .placed()
        .into_iter()
        .filter_map(|(index, port)| {
            let camera = cameras.get(index)?;
            Some(PlacedCamera {
                port: port.to_string(),
                override_key: Some(camera.id.clone()),
                served_if_opens: false,
            })
        })
        .collect()
}

/// The setup pages one build serves: the shared handler, and the camera
/// drivers' own part of them, which registration fills.
#[derive(Clone)]
struct Pages {
    setup: Arc<SetupPages<QhyCameraDriver>>,
    claims: Arc<ClaimsPages>,
}

/// Each entry of `list`, in number order, with the SDK camera the join placed
/// on its port — by its enumeration index — or the reason a placeholder holds
/// its number (U4).
fn resolve_list(
    claims: &Claims<'_>,
    list: &[UsbDeviceEntry],
) -> Vec<(UsbDeviceEntry, std::result::Result<usize, String>)> {
    let mut entries = list.to_vec();
    entries.sort_by_key(|e| e.device_number);
    entries
        .into_iter()
        .map(|entry| {
            let outcome = match claims.resolve(&entry.usb_port) {
                Resolution::Camera(index) => Ok(index),
                Resolution::Placeholder(reason) => Err(reason),
            };
            (entry, outcome)
        })
        .collect()
}

/// A build's USB scan with the SDK it opened and the cameras that SDK
/// enumerated, or why the scan could not run — in which case no SDK was
/// opened.
type Scanned = std::result::Result<
    (
        rusty_photon_doctor_checks::UsbScan,
        qhyccd_rs::Sdk,
        Vec<claims::Enumerated>,
    ),
    String,
>;

/// A declared wheel's camera connection, or the reason its camera is a
/// placeholder.
type DeclaredWheel = std::result::Result<Arc<SharedCameraConnection>, String>;

/// What a build registered, and the re-scan to run when the USB scan failed
/// or the SDK's library did not load.
#[derive(Default)]
struct Registered {
    cameras: usize,
    filter_wheels: usize,
    placeholders: usize,
    rescan: Option<Rescan>,
}

/// Which a build takes first, its USB scan or its SDK (C0).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Order {
    /// The scan, then the SDK. A cold camera's firmware is loaded outside
    /// this process — by udev and `fxload` on Linux, by QHY's driver on
    /// Windows — so what the scan sees does not wait on the SDK.
    ScanFirst,
    /// The SDK, then the scan, then the SDK's scan again. On macOS the SDK's
    /// first initialisation in a process is what loads a cold camera's
    /// firmware; until then the camera is on the bus as its loader, which the
    /// join places no camera on (U2). The second SDK scan lists a camera that
    /// came back from its loader after the first, so a camera the USB scan
    /// saw is one the SDK lists.
    SdkFirst,
}

impl Default for Order {
    /// This platform's: [`Order::SdkFirst`] on macOS, [`Order::ScanFirst`]
    /// elsewhere.
    fn default() -> Self {
        if cfg!(target_os = "macos") {
            Self::SdkFirst
        } else {
            Self::ScanFirst
        }
    }
}

/// The `scan`, and the SDK `open` yields, taken in `order`: under
/// [`Order::SdkFirst`] the SDK is opened before the scan, and `rescan` runs on
/// it after. A failed scan answers its reason and keeps no SDK — under
/// [`Order::ScanFirst`] none is opened, under [`Order::SdkFirst`] the one
/// opened is dropped — so a failed scan's server holds none (U6).
async fn take_in_order<S, E, R>(
    order: Order,
    open: impl Future<Output = std::result::Result<S, E>>,
    scan: impl Future<Output = std::result::Result<UsbScan, String>>,
    rescan: impl FnOnce(S) -> R,
) -> std::result::Result<std::result::Result<(UsbScan, S), String>, E>
where
    R: Future<Output = std::result::Result<S, E>>,
{
    match order {
        Order::ScanFirst => match scan.await {
            Ok(scan) => Ok(Ok((scan, open.await?))),
            Err(error) => Ok(Err(error)),
        },
        Order::SdkFirst => {
            let sdk = open.await?;
            match scan.await {
                Ok(scan) => Ok(Ok((scan, rescan(sdk).await?))),
                Err(error) => {
                    drop(sdk);
                    Ok(Err(error))
                }
            }
        }
    }
}

/// `sdk` after its scan again ([`Order::SdkFirst`]). A scan that fails
/// leaves the cameras the SDK listed when it opened — those a build without
/// it would have had — and is logged at `warn!`. Blocking.
fn rescan_sdk(mut sdk: qhyccd_rs::Sdk) -> qhyccd_rs::Sdk {
    if let Err(error) = sdk.rescan() {
        warn!(
            %error,
            "the QHY SDK could not scan again after the USB scan; \
             serving the cameras it listed when it opened"
        );
    }
    sdk
}

/// The SDK a server's devices run on: `injected`, or the SDK opened —
/// waiting, if a re-scan's try has one alive (`qhyccd-rs` makes one `Sdk` at a
/// time in a process), for that try to finish. Blocking.
fn take_sdk(
    injected: Option<qhyccd_rs::Sdk>,
) -> std::result::Result<qhyccd_rs::Sdk, QhyCameraError> {
    if let Some(sdk) = injected {
        return Ok(sdk);
    }
    let sdk = match qhyccd_rs::Sdk::try_new() {
        Err(qhyccd_rs::QHYError::SdkInUse) => {
            // Only a re-scan can hold it here: a try that outlived its
            // server, still in its SDK check (U6, PF6).
            warn!("waiting for a re-scan's QHY SDK check to finish before opening the SDK");
            qhyccd_rs::Sdk::new()
        }
        tried => tried,
    };
    sdk.map_err(|e| QhyCameraError::Sdk(format!("{e:#}")))
}

/// Probe the cameras `ids` names — the ones the join placed — for a CFW, and
/// no other. Returns the ids of the cameras the probe could not open or close,
/// which are not registered.
///
/// A camera whose close failed keeps its handle, so this process holds it
/// without serving it until the SDK is released — on reload or shutdown, when
/// `Sdk`'s drop closes it again. `still_open` in the warning says which case it
/// was.
fn probe_cameras(sdk: &mut qhyccd_rs::Sdk, ids: &[String]) -> std::collections::HashSet<String> {
    let mut unprobed = std::collections::HashSet::new();
    for (id, outcome) in sdk.probe_filter_wheels(ids) {
        if matches!(outcome, Ok(false)) {
            // A wheel the plug query misses three times is not registered;
            // a usb_devices entry declaring it is the remedy (U10).
            debug!(camera = %id, "the CFW probe found no filter wheel on this camera");
        }
        if let Err(error) = outcome {
            let still_open = sdk
                .cameras()
                .any(|camera| camera.id() == id && matches!(camera.is_open(), Ok(true)));
            warn!(
                camera = %id,
                %error,
                still_open,
                "camera not registered: the CFW probe could not open or close it \
                 (one still open is held until the service reloads or stops)"
            );
            unprobed.insert(id);
        }
    }
    unprobed
}

/// A fully bound qhy-camera server ready to accept connections.
pub struct BoundServer {
    listener: tokio::net::TcpListener,
    router: axum::Router,
    local_addr: SocketAddr,
    /// TLS settings (config `server.tls`); `None` serves plain HTTP.
    tls: Option<TlsConfig>,
    /// Alpaca UDP discovery responder, when the config opts in. Runs inside
    /// `start()`'s select so its socket closes when serving ends (reload).
    discovery: Option<ascom_alpaca::discovery::BoundDiscoveryServer>,
    /// The re-scan of a failed USB scan (U6), or the re-check of an SDK
    /// library that did not load (PF6), run while this server serves.
    rescan: Option<Rescan>,
    /// Held so the SDK is released (its `Drop` calls `ReleaseQHYCCDResource` on
    /// real hardware) only after the HTTP server stops — on shutdown *and*
    /// reload. `None` when a failed scan, or an empty list, opened none.
    sdk: Option<qhyccd_rs::Sdk>,
}

impl BoundServer {
    pub const fn listen_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Serve until `shutdown` resolves — or, after a failed USB scan, until
    /// the re-scan finds a rebuild would serve the list (U6) — then release
    /// the SDK.
    ///
    /// Returns which of the two ended it: on [`Ended::Rescanned`] the caller
    /// rebuilds the server, as for a reload.
    ///
    /// # Errors
    ///
    /// Returns [`QhyCameraError::Server`] if the TLS material cannot be loaded
    /// or the serve loop fails.
    pub async fn start(
        self,
        shutdown: impl Future<Output = ()> + Send + 'static,
    ) -> std::result::Result<Ended, BoxError> {
        let Self {
            listener,
            router,
            local_addr: _,
            tls,
            discovery,
            rescan,
            sdk,
        } = self;
        // The re-scan's success ends this server and no other: it arrives on
        // this server's own channel rather than on the service-wide reload
        // signal, so a success landing after another reload has already
        // stopped this server reaches nobody and cannot stop the next one.
        let (shutdown, cause) = rusty_photon_driver::claims::stop_or_rescanned(shutdown, rescan);
        let serve = async {
            let result = if let Some(ref tls_config) = tls {
                debug!("serving over TLS");
                rusty_photon_tls::server::serve_tls(listener, router, tls_config, shutdown).await
            } else {
                debug!("serving plain HTTP");
                rusty_photon_tls::server::serve_plain(listener, router, shutdown).await
            };
            result.map_err(|e| QhyCameraError::Server(e.to_string()))
        };
        let result = rusty_photon_driver::discovery::serve_with(discovery, serve).await;
        debug!("qhy-camera shut down");
        // The SDK is released after serving completes.
        drop(sdk);
        result?;
        Ok(cause.ended())
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod list_tests {
    use super::*;
    use rusty_photon_doctor_checks::{UsbDevice, UsbScan};

    fn record(product: &str, port: &str) -> UsbDevice {
        UsbDevice {
            vendor: "1618".to_string(),
            product: product.to_string(),
            model: None,
            port: Some(port.to_string()),
            serial: None,
        }
    }

    fn entry(device_number: u32, usb_port: &str) -> UsbDeviceEntry {
        UsbDeviceEntry {
            device_number,
            usb_port: usb_port.to_string(),
            name: None,
            description: None,
            filter_wheel_number: None,
            filter_names: None,
        }
    }

    /// The pairs read on the dev box and on rig2 (2026-10-11), as an operator
    /// configures them in `usb_models`.
    const TEST_MODELS: &[(&str, &str)] = &[
        ("QHY178M", "c179"),
        ("QHY600M", "c601"),
        ("QHY5III678M", "0679"),
    ];

    fn joined(scan: std::result::Result<UsbScan, String>, models: &[&str]) -> Claims<'static> {
        let cameras: Vec<claims::Enumerated> = models
            .iter()
            .map(|model| claims::Enumerated {
                id: format!("{model}-1"),
                model: (*model).to_string(),
            })
            .collect();
        Claims::new(
            claims::normalizer(TEST_MODELS),
            claims::SERVICE,
            scan,
            claims::sdk_cameras(&cameras),
        )
    }

    #[test]
    fn entries_resolve_in_number_order_to_the_camera_placed_on_their_port() {
        let claims = joined(
            Ok(UsbScan {
                devices: vec![record("c601", "p1"), record("0679", "p2")],
                faults: Vec::new(),
            }),
            &["QHY5III678M", "QHY600M"],
        );
        let resolved = resolve_list(&claims, &[entry(1, "p2"), entry(0, "p1")]);
        let outcomes: Vec<(u32, std::result::Result<usize, String>)> = resolved
            .into_iter()
            .map(|(e, outcome)| (e.device_number, outcome))
            .collect();
        assert_eq!(outcomes, vec![(0, Ok(1)), (1, Ok(0))]);
    }

    #[test]
    fn an_entry_whose_port_holds_no_camera_resolves_to_its_placeholders_reason() {
        let claims = joined(
            Ok(UsbScan {
                devices: vec![record("c601", "p1")],
                faults: Vec::new(),
            }),
            &["QHY600M"],
        );
        let resolved = resolve_list(&claims, &[entry(0, "p9")]);
        let reason = resolved[0].1.clone().unwrap_err();
        assert!(
            reason.starts_with("no working camera is enumerated on p9"),
            "{reason}"
        );
        assert!(reason.contains("fixed, restart qhy-camera"), "{reason}");
    }

    #[test]
    fn the_sdks_first_initialisation_waits_for_a_working_camera_on_the_bus() {
        camera_on_the_bus(Ok(UsbScan {
            devices: vec![record("c601", "p1")],
            faults: Vec::new(),
        }))
        .unwrap();
        assert_eq!(
            camera_on_the_bus(Ok(UsbScan::default())),
            Err("no QHY camera is working on the bus yet".to_string())
        );
        assert_eq!(
            camera_on_the_bus(Err("powershell.exe timed out".to_string())),
            Err("powershell.exe timed out".to_string())
        );
    }

    fn enumerated(id: &str, model: &str) -> claims::Enumerated {
        claims::Enumerated {
            id: id.to_string(),
            model: model.to_string(),
        }
    }

    fn placed(port: &str, key: &str, served_if_opens: bool) -> PlacedCamera {
        PlacedCamera {
            port: port.to_string(),
            override_key: Some(key.to_string()),
            served_if_opens,
        }
    }

    #[test]
    fn with_a_list_every_placed_camera_is_keyed_and_taken_as_served_without_one() {
        let cameras = vec![
            enumerated("QHY5III678M-1", "QHY5III678M"),
            enumerated("QHY600M-1", "QHY600M"),
        ];
        let claims = Claims::new(
            claims::normalizer(TEST_MODELS),
            claims::SERVICE,
            Ok(UsbScan {
                devices: vec![record("c601", "p1"), record("0679", "p2")],
                faults: Vec::new(),
            }),
            claims::sdk_cameras(&cameras),
        );
        // Whichever the list serves, the guide camera on p2 too: the probe's
        // open of a camera another application holds succeeds.
        assert_eq!(
            placed_with_list(&claims, &cameras),
            vec![
                placed("p1", "QHY600M-1", false),
                placed("p2", "QHY5III678M-1", false)
            ]
        );
    }

    #[test]
    fn without_a_list_a_camera_the_probe_could_not_open_is_served_only_if_it_opens() {
        let placed_cameras = vec![
            ("p1".to_string(), enumerated("QHY600M-1", "QHY600M")),
            ("p2".to_string(), enumerated("QHY5III678M-1", "QHY5III678M")),
        ];
        let unprobed: std::collections::HashSet<String> =
            std::iter::once("QHY5III678M-1".to_string()).collect();
        assert_eq!(
            placed_without_list(&placed_cameras, &unprobed),
            vec![
                placed("p1", "QHY600M-1", false),
                placed("p2", "QHY5III678M-1", true)
            ]
        );
    }

    #[test]
    fn every_entry_of_a_failed_scan_resolves_to_its_error() {
        let claims = joined(Err("powershell.exe did not answer".to_string()), &[]);
        let resolved = resolve_list(&claims, &[entry(0, "p1"), entry(1, "p2")]);
        for (_, outcome) in resolved {
            let reason = outcome.unwrap_err();
            assert!(
                reason.starts_with("the USB scan failed: powershell.exe did not answer"),
                "{reason}"
            );
        }
    }
}

/// A server's build and an `Sdk` still alive in the process (U6): a re-scan
/// try that outlived its server.
#[cfg(all(test, feature = "simulation"))]
#[cfg_attr(coverage_nightly, coverage(off))]
mod take_sdk_tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn a_build_waits_for_a_live_sdk_to_drop_before_opening_its_own() {
        let try_sdk = qhyccd_rs::Sdk::new().unwrap();
        let (taken_tx, taken) = mpsc::channel();
        let build = std::thread::spawn(move || {
            let sdk = take_sdk(None).unwrap();
            taken_tx.send(()).unwrap();
            drop(sdk);
        });
        assert_eq!(
            taken.recv_timeout(Duration::from_millis(100)),
            Err(mpsc::RecvTimeoutError::Timeout),
            "the build opened an SDK beside a live one"
        );
        drop(try_sdk);
        taken.recv_timeout(Duration::from_secs(30)).unwrap();
        build.join().unwrap();
    }

    #[test]
    fn an_injected_sdk_is_taken_as_it_is() {
        let mut injected = qhyccd_rs::Sdk::new_simulated();
        injected.add_simulated_camera(
            qhyccd_rs::simulation::SimulatedCameraConfig::default().with_id("INJECTED"),
        );
        let sdk = take_sdk(Some(injected)).unwrap();
        let ids: Vec<&str> = sdk.cameras().map(qhyccd_rs::Camera::id).collect();
        assert_eq!(ids, ["INJECTED"]);
    }
}

/// The order a build takes its USB scan and its SDK in (C0), on an SDK
/// stand-in that logs what is done to it.
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod order_tests {
    use super::*;
    use std::sync::Mutex;

    /// What a take did, in the order it did it.
    type Log = Arc<Mutex<Vec<&'static str>>>;

    /// An SDK that logs its drop.
    #[derive(Debug)]
    struct LoggedSdk(Log);

    impl Drop for LoggedSdk {
        fn drop(&mut self) {
            self.0.lock().unwrap().push("drop");
        }
    }

    type Taken = std::result::Result<std::result::Result<(UsbScan, LoggedSdk), String>, String>;

    /// Take in `order` a scan that answers `scan` and an SDK that opens
    /// when `opens`, logging each step.
    async fn take(
        order: Order,
        scan: std::result::Result<UsbScan, String>,
        opens: bool,
    ) -> (Log, Taken) {
        let log = Log::default();
        let open = {
            let log = Arc::clone(&log);
            async move {
                log.lock().unwrap().push("open");
                if opens {
                    Ok(LoggedSdk(log))
                } else {
                    Err("the SDK did not open".to_string())
                }
            }
        };
        let scanned = {
            let log = Arc::clone(&log);
            async move {
                log.lock().unwrap().push("scan");
                scan
            }
        };
        let rescan = {
            let log = Arc::clone(&log);
            move |sdk| async move {
                log.lock().unwrap().push("rescan");
                Ok(sdk)
            }
        };
        let taken = take_in_order(order, open, scanned, rescan).await;
        (log, taken)
    }

    fn logged(log: &Log) -> Vec<&'static str> {
        log.lock().unwrap().clone()
    }

    #[tokio::test]
    async fn sdk_first_opens_the_sdk_before_the_scan_and_scans_it_again_after() {
        let (log, taken) = take(Order::SdkFirst, Ok(UsbScan::default()), true).await;
        let _kept = taken.unwrap().unwrap();
        assert_eq!(logged(&log), ["open", "scan", "rescan"]);
    }

    #[tokio::test]
    async fn sdk_first_drops_the_sdk_when_the_scan_fails() {
        let (log, taken) = take(Order::SdkFirst, Err("no scan".to_string()), true).await;
        assert_eq!(taken.unwrap().unwrap_err(), "no scan");
        assert_eq!(logged(&log), ["open", "scan", "drop"]);
    }

    #[tokio::test]
    async fn sdk_first_takes_no_scan_when_the_sdk_does_not_open() {
        let (log, taken) = take(Order::SdkFirst, Ok(UsbScan::default()), false).await;
        assert_eq!(taken.unwrap_err(), "the SDK did not open");
        assert_eq!(logged(&log), ["open"]);
    }

    #[tokio::test]
    async fn scan_first_opens_the_sdk_after_the_scan_and_scans_it_once() {
        let (log, taken) = take(Order::ScanFirst, Ok(UsbScan::default()), true).await;
        let _kept = taken.unwrap().unwrap();
        assert_eq!(logged(&log), ["scan", "open"]);
    }

    #[tokio::test]
    async fn scan_first_opens_no_sdk_when_the_scan_fails() {
        let (log, taken) = take(Order::ScanFirst, Err("no scan".to_string()), true).await;
        assert_eq!(taken.unwrap().unwrap_err(), "no scan");
        assert_eq!(logged(&log), ["scan"]);
    }

    #[test]
    fn the_sdk_comes_first_on_macos_only() {
        let expected = if cfg!(target_os = "macos") {
            Order::SdkFirst
        } else {
            Order::ScanFirst
        };
        assert_eq!(Order::default(), expected);
    }
}

#[cfg(all(test, feature = "simulation"))]
#[cfg_attr(coverage_nightly, coverage(off))]
mod no_list_tests {
    use super::*;
    use qhyccd_rs::simulation::SimulatedCameraConfig;
    use rusty_photon_doctor_checks::{UsbDevice, UsbScan};

    /// The simulated camera's record, on the port the default scan gives it.
    fn record() -> UsbDevice {
        UsbDevice {
            vendor: "1618".to_string(),
            product: "f178".to_string(),
            model: Some("QHY178M-Simulated".to_string()),
            port: Some("simulated-usbv3-0:1".to_string()),
            serial: None,
        }
    }

    /// Without a list, only the cameras the join placed are probed (U11): a
    /// QHY600M with no record on the bus is never opened. Its close always
    /// fails, so a probe that opened it would have left it open.
    #[tokio::test]
    async fn a_camera_the_join_cannot_place_is_never_probed() {
        let closes = tempfile::tempdir().unwrap();
        let close_failure = closes.path().join("close-fails");
        std::fs::write(&close_failure, "").unwrap();
        let mut sdk = qhyccd_rs::Sdk::new_simulated();
        sdk.add_simulated_camera(
            SimulatedCameraConfig::default()
                .with_id("PLACED")
                .with_model("QHY178M-Simulated"),
        );
        sdk.add_simulated_camera(
            SimulatedCameraConfig::default()
                .with_id("UNPLACED")
                .with_model("QHY600M")
                .with_close_failure_file(&close_failure),
        );
        // Two cameras beside one record: elimination cannot pair them, so the
        // configured model table places the simulated one.
        let mut config = Config::default();
        config.usb_models.insert(
            "QHY178M-Simulated".to_string(),
            config::UsbProductId::try_from("f178".to_string()).unwrap(),
        );
        let builder =
            ServerBuilder::new()
                .with_config(config)
                .with_usb_source(UsbSource::Simulated(UsbScan {
                    devices: vec![record()],
                    faults: Vec::new(),
                }));
        let mut server = Server::new(CargoServerInfo!());

        let (registered, sdk) = builder
            .register_enumerated(&mut server, Some(sdk))
            .await
            .unwrap();

        assert_eq!(registered.cameras, 1, "only the placed camera is served");
        let sdk = sdk.expect("a scan that ran keeps its SDK");
        let unplaced = sdk.cameras().find(|c| c.id() == "UNPLACED").unwrap();
        assert!(
            !unplaced.is_open().unwrap(),
            "the probe opened the camera the join could not place"
        );
    }

    /// With the SDK first (C0), a camera that comes back from its loader
    /// after the SDK's first scan, and whose record the USB scan shows, is
    /// served by the first build: the SDK's scan after the USB scan lists it.
    #[tokio::test]
    async fn with_the_sdk_first_a_camera_back_from_its_loader_is_served() {
        let mut sdk = qhyccd_rs::Sdk::new_simulated();
        sdk.add_simulated_camera_on_rescan(
            SimulatedCameraConfig::default()
                .with_id("WARM")
                .with_model("QHY178M-Simulated"),
        );
        let mut builder = ServerBuilder::new().with_usb_source(UsbSource::Simulated(UsbScan {
            devices: vec![record()],
            faults: Vec::new(),
        }));
        builder.order = Order::SdkFirst;
        let mut server = Server::new(CargoServerInfo!());

        let (registered, _sdk) = builder
            .register_enumerated(&mut server, Some(sdk))
            .await
            .unwrap();

        assert_eq!(
            registered.cameras, 1,
            "the camera back from its loader is served"
        );
    }

    /// Without a list, a failed scan keeps no SDK and registers nothing; it
    /// schedules the re-scan (U6).
    #[tokio::test]
    async fn a_failed_scan_opens_nothing_and_is_retried() {
        let staged = tempfile::tempdir().unwrap();
        let path = staged.path().join("usb-inventory.json");
        std::fs::write(&path, r#"{"usb_unavailable": "powershell.exe timed out"}"#).unwrap();
        let builder = ServerBuilder::new().with_usb_source(UsbSource::Staged(path));
        let mut server = Server::new(CargoServerInfo!());

        let (registered, sdk) = builder
            .register_enumerated(&mut server, None)
            .await
            .unwrap();

        assert_eq!(registered.cameras, 0);
        assert!(sdk.is_none(), "a failed scan keeps no SDK");
        registered
            .rescan
            .expect("a failed scan schedules a re-scan");
    }
}
