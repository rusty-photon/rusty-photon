#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(
    test,
    allow(
        clippy::arithmetic_side_effects,
        clippy::as_conversions,
        clippy::indexing_slicing
    )
)]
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

//! pier-cam: the night time-lapse of the camera at the pier
//! (docs/services/pier-cam.md). An Alpaca client of one Camera and of
//! the Switch that powers it, serving its page, its API, its setup page and
//! `/health` on its own listener.

pub mod camera;
pub mod capture;
pub mod config;
pub mod doctor;
pub mod error;
pub mod exposure;
pub mod frames;
pub mod night;
pub mod nights;
pub mod page;
pub mod pipeline;
pub mod power;
pub mod retention;
pub mod routes;
pub mod saved;
pub mod setup;
pub mod status;
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod test_camera;
pub mod time;
pub mod video;

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info};

use crate::camera::{AlpacaCamera, CameraDevice, CameraMonitor};
use crate::capture::{FrameSink, Parts, Recorder};
use crate::config::Config;
use crate::error::{PierCamError, Result};
use crate::frames::{FrameWriter, VolumeSpace};
use crate::night::{NightClock, SiteSun, Sun};
use crate::page::PageSettings;
use crate::power::{
    AlpacaOutput, DriverService, HttpService, Keeper, KeeperParts, Power, PowerOutput,
};
use crate::retention::Retention;
use crate::saved::Saved;
use crate::status::Board;
use crate::time::{Clock, SystemClock};
use crate::video::h264::H264;
use crate::video::{Videos, VideosParts};

/// The night clock, the camera's keeper, the capture loop and the videos'
/// maker, wired to one another and to the status board.
pub struct Recording<T, C, O, D, S, K> {
    clock: NightClock<T, K>,
    keeper: Keeper<C, O, D, K>,
    recorder: Recorder<C, S, K>,
    videos: Videos<H264, K>,
}

impl<T: Sun, C: CameraDevice, O: PowerOutput, D: DriverService, S: FrameSink, K: Clock + Clone>
    Recording<T, C, O, D, S, K>
{
    /// The nights of `sun` and the frames of `camera`, kept under
    /// `data_dir` and reported on `board`, handed to `sink`.
    #[must_use]
    pub fn new(parts: RecordingParts<T, C, O, D, S, K>) -> Self {
        let RecordingParts {
            config,
            data_dir,
            sun,
            camera,
            power,
            sink,
            clock,
            board,
            saved,
        } = parts;
        let (videos, ended) = Videos::new(VideosParts {
            encoder: H264,
            data_dir: data_dir.clone(),
            video: config.video,
            retention: Retention::new(data_dir.clone(), config.retention),
            board: board.clone(),
            clock: clock.clone(),
        });
        let (night_clock, night) = NightClock::new(
            sun,
            clock.clone(),
            config.night,
            data_dir.clone(),
            board.clone(),
        );
        let (monitor, view) = CameraMonitor::new(Arc::clone(&camera), board.clone());
        let monitor = Arc::new(monitor);
        let (recording, in_use) = watch::channel(false);
        let keeper = Keeper::new(KeeperParts {
            camera: Arc::clone(&camera),
            monitor: Arc::clone(&monitor),
            power,
            night: night.clone(),
            recording: in_use,
            clock: clock.clone(),
            board: board.clone(),
            poll: config.camera_poll.get(),
        });
        let recorder = Recorder::new(Parts {
            camera,
            monitor,
            view,
            night,
            board,
            sink,
            clock,
            capture: config.capture,
            data_dir,
            saved,
            ended,
            recording,
        });
        Self {
            clock: night_clock,
            keeper,
            recorder,
            videos,
        }
    }

    /// Run the night clock, the camera's keeper, the capture loop and the
    /// videos' maker until `stop`; each returns once it is cancelled, the
    /// capture loop after it has aborted its exposure in flight, and the
    /// videos' maker once the video in the making, left for the next start,
    /// has seen the stop. The maker sweeps retention at start, makes the
    /// videos of the past nights still without one, then the video of each
    /// night at its dawn.
    pub fn spawn(self, stop: &CancellationToken) -> JoinSet<()> {
        let Self {
            clock,
            keeper,
            recorder,
            videos,
        } = self;
        let mut tasks = JoinSet::new();
        tasks.spawn(videos.run(stop.clone()));
        tasks.spawn(clock.run(stop.clone()));
        tasks.spawn(keeper.run(stop.clone()));
        tasks.spawn(recorder.run(stop.clone()));
        tasks
    }
}

/// What a [`Recording`] is made of.
pub struct RecordingParts<T, C, O, D, S, K> {
    pub config: Config,
    pub data_dir: std::path::PathBuf,
    pub sun: T,
    pub camera: Arc<C>,
    /// `None` for a camera powered by other means.
    pub power: Option<Power<O, D>>,
    pub sink: S,
    pub clock: K,
    pub board: Board,
    pub saved: Saved,
}

/// The service's recording: the Sun at the configured site, the camera and
/// its output through their Alpaca clients, and the frames written under the
/// data directory.
type ServiceRecording = Recording<
    SiteSun,
    AlpacaCamera,
    AlpacaOutput,
    HttpService,
    FrameWriter<VolumeSpace>,
    SystemClock,
>;

/// Builder for the pier-cam server.
pub struct ServerBuilder {
    config: Option<Config>,
    setup: Option<setup::Pages>,
}

impl ServerBuilder {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            config: None,
            setup: None,
        }
    }

    #[must_use]
    pub fn with_config(mut self, config: Config) -> Self {
        self.config = Some(config);
        self
    }

    /// Serve the setup page at `/setup`, behind the listener's TLS and
    /// Basic Auth.
    #[must_use]
    pub fn with_setup_pages(mut self, pages: setup::Pages) -> Self {
        self.setup = Some(pages);
        self
    }

    /// Consume the builder: create the data directory, read `state.json`,
    /// build the clients of the camera and its power box, assemble the router
    /// and bind the configured listen address. Nothing here calls either: the
    /// recording starts with [`BoundServer::start`].
    ///
    /// # Errors
    ///
    /// Returns [`Config`](PierCamError::Config) if no config was supplied
    /// or the platform state directory cannot be resolved,
    /// [`DataDir`](PierCamError::DataDir) if the data directory cannot be
    /// created or written, [`Client`](PierCamError::Client) if a
    /// client cannot be built, or [`Io`](PierCamError::Io) if the
    /// listener cannot be bound or its address read.
    pub async fn build(self) -> Result<BoundServer> {
        let config = self.config.ok_or_else(|| {
            PierCamError::Config(
                "ServerBuilder::build: config is required \u{2014} call .with_config(...) first"
                    .to_owned(),
            )
        })?;

        let data_dir = config.data_dir()?;
        prepare_data_dir(&data_dir)?;
        debug!(path = %data_dir.display(), "data directory ready");

        let board = Board::new();
        take_up_latest(&data_dir, &board).await;
        let camera = Arc::new(AlpacaCamera::new(&config.camera, config.ca_cert_path())?);
        let sun = SiteSun::new(config.site)?;
        let power = config
            .power
            .output()
            .map(|output| -> Result<_> {
                Ok(Power {
                    output: AlpacaOutput::new(output, config.ca_cert_path())?,
                    name: output.name.to_owned(),
                    service: HttpService::new(
                        config.camera.alpaca_url.as_str(),
                        camera.http_client(),
                    )?,
                    settle: output.settle,
                })
            })
            .transpose()?;
        let saved = Saved::load(&data_dir).await;
        let server = config.server.clone();
        let page = PageSettings {
            interval: config.capture.interval.get(),
            fps: config.video.fps.get(),
        };
        let sink = FrameWriter::new(
            data_dir.clone(),
            config.image,
            config.min_free_disk,
            VolumeSpace,
        );
        let recording = Recording::new(RecordingParts {
            config,
            data_dir: data_dir.clone(),
            sun,
            camera,
            power,
            sink,
            clock: SystemClock,
            board: board.clone(),
            saved,
        });

        let router = routes::build_router(routes::Routes {
            board,
            data_dir,
            page,
        });
        let router = match self.setup {
            Some(pages) => router.merge(setup::router(pages)),
            None => router,
        };
        // Layer HTTP Basic Auth when configured (server.auth): it guards
        // the setup page and /health alike.
        let router = match &server.auth {
            Some(auth) => {
                if server.tls.is_none() {
                    tracing::warn!(
                        "Authentication is enabled but TLS is not. Credentials will be \
                         transmitted in cleartext. Consider enabling TLS (see `doctor --fix`)."
                    );
                }
                rp_auth::layer(router, auth)
            }
            None => router,
        };

        let listener =
            rusty_photon_tls::server::bind_dual_stack_tokio(server.socket_addr()).await?;
        let local_addr = listener.local_addr()?;

        // This println is parsed by BDD tests to discover the bound port.
        // Console mode only: stdout is a dead handle under the Windows SCM,
        // and the only stdout consumer (bdd-infra's port parser) never runs
        // services with --service.
        if !rusty_photon_service_lifecycle::is_scm_service() {
            println!("Bound pier-cam server bound_addr={local_addr}");
        }
        info!("pier-cam service bound on {}", local_addr);

        Ok(BoundServer {
            listener,
            router,
            local_addr,
            tls: server.tls,
            recording,
        })
    }
}

impl Default for ServerBuilder {
    fn default() -> Self {
        Self::new()
    }
}

/// Create the data directory and prove it can be written to.
fn prepare_data_dir(path: &Path) -> Result<()> {
    let failed = |message: String| PierCamError::DataDir {
        path: path.to_path_buf(),
        message,
    };
    std::fs::create_dir_all(path).map_err(|e| failed(format!("cannot be created: {e}")))?;
    probe_write(path).map_err(|e| failed(format!("cannot be written: {e}")))
}

/// Put the latest frame kept on `board` as its last frame: the frame
/// `latest.jpg` holds, so a restart reports it, and the page shows its
/// facts, until the next frame is taken.
async fn take_up_latest(data_dir: &Path, board: &Board) {
    let dir = data_dir.to_path_buf();
    let Ok(Some(record)) = tokio::task::spawn_blocking(move || nights::latest_kept(&dir)).await
    else {
        debug!("no frame is kept: the last frame waits for the first taken");
        return;
    };
    let Ok(exposure) = Duration::try_from_secs_f64(record.exposure_s) else {
        debug!(
            file = record.file,
            exposure_s = record.exposure_s,
            "the latest frame kept has no exposure that reads"
        );
        return;
    };
    debug!(time = %record.time, file = record.file, "the latest frame kept is the last frame");
    board.frame_taken(
        record.time,
        exposure::Setting {
            exposure,
            gain: record.gain,
        },
        record.mean,
        Some(record.file),
    );
}

/// Whether [`prepare_data_dir`] could create the data directory and write
/// to it, without creating anything: the directory itself when it exists,
/// else the nearest directory above it that does, is proved writable by a
/// probe file written and removed again.
pub(crate) fn check_data_dir(path: &Path) -> Result<()> {
    let failed = |message: String| PierCamError::DataDir {
        path: path.to_path_buf(),
        message,
    };
    let mut existing = path;
    loop {
        match std::fs::metadata(existing) {
            Ok(meta) if meta.is_dir() => break,
            Ok(_) => {
                return Err(failed(format!(
                    "cannot be created: {} is not a directory",
                    existing.display()
                )))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                existing = match existing.parent() {
                    Some(parent) if parent.as_os_str().is_empty() => Path::new("."),
                    Some(parent) => parent,
                    None => return Err(failed(format!("cannot be created: {e}"))),
                };
            }
            Err(e) => return Err(failed(format!("cannot be created: {e}"))),
        }
    }
    let verb = if existing == path {
        "written"
    } else {
        "created"
    };
    probe_write(existing).map_err(|e| failed(format!("cannot be {verb}: {e}")))
}

/// Write a probe file into `dir` and remove it again.
fn probe_write(dir: &Path) -> std::io::Result<()> {
    let probe = dir.join(format!(".pier-cam-write-check-{}", std::process::id()));
    std::fs::write(&probe, b"")?;
    std::fs::remove_file(&probe)
}

/// A fully bound pier-cam server ready to accept connections.
pub struct BoundServer {
    listener: tokio::net::TcpListener,
    router: axum::Router,
    local_addr: SocketAddr,
    tls: Option<rusty_photon_tls::config::TlsConfig>,
    recording: ServiceRecording,
}

impl BoundServer {
    #[must_use]
    pub const fn listen_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Record the nights and serve the bound listener until `shutdown` is
    /// cancelled. The recording stops with the server, and an exposure in
    /// flight is aborted before this returns.
    ///
    /// # Errors
    ///
    /// Returns [`Server`](PierCamError::Server) if the TLS material cannot
    /// be loaded or the serve loop fails.
    pub async fn start(self, shutdown: CancellationToken) -> Result<()> {
        info!("pier-cam service started on {}", self.local_addr);
        let stop = shutdown.child_token();
        let mut recording = self.recording.spawn(&stop);

        let served = match self.tls {
            Some(ref tls) => rusty_photon_tls::server::serve_tls(
                self.listener,
                self.router,
                tls,
                shutdown.cancelled_owned(),
            )
            .await
            .map_err(|e| PierCamError::Server(e.to_string())),
            None => axum::serve(self.listener, self.router)
                .with_graceful_shutdown(shutdown.cancelled_owned())
                .await
                .map_err(|e| PierCamError::Server(e.to_string())),
        };

        stop.cancel();
        while let Some(joined) = recording.join_next().await {
            if let Err(error) = joined {
                debug!(%error, "a recording task ended abnormally");
            }
        }
        debug!("pier-cam service shut down");
        served
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use serde_json::json;

    use super::*;

    fn config(data_dir: &Path) -> Config {
        serde_json::from_value(json!({
            "server": { "port": 0, "bind_address": "127.0.0.1" },
            "site": { "latitude_degrees": 47.6062, "longitude_degrees": -122.3321 },
            "camera": { "alpaca_url": "http://127.0.0.1:1" },
            "data_dir": data_dir,
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn the_build_creates_the_data_directory_and_binds() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("nights").join("pier-cam");
        let bound = ServerBuilder::new()
            .with_config(config(&data_dir))
            .build()
            .await
            .unwrap();
        assert!(data_dir.is_dir());
        assert_ne!(bound.listen_addr().port(), 0);
    }

    #[tokio::test]
    async fn a_data_directory_that_cannot_be_created_fails_the_build_naming_it() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, b"").unwrap();
        let Err(error) = ServerBuilder::new()
            .with_config(config(&file.join("data")))
            .build()
            .await
        else {
            panic!("a data directory under a file must fail the build");
        };
        let message = error.to_string();
        assert!(message.starts_with("data_dir "), "{message}");
        assert!(message.contains("cannot be created"), "{message}");
    }

    #[tokio::test]
    async fn a_build_without_a_config_is_refused() {
        let Err(error) = ServerBuilder::default().build().await else {
            panic!("a build without a config must fail");
        };
        assert!(error.to_string().contains("config is required"), "{error}");
    }

    /// A data directory keeping the night 2026-12-15 with frames.jsonl
    /// holding `lines`.
    fn kept_night(lines: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let night = dir.path().join("2026-12-15");
        std::fs::create_dir_all(&night).unwrap();
        std::fs::write(night.join("night.json"), b"{}").unwrap();
        std::fs::write(night.join("frames.jsonl"), lines.join("\n")).unwrap();
        dir
    }

    #[tokio::test]
    async fn at_start_the_latest_frame_kept_is_the_last_frame() {
        let dir = kept_night(&[
            r#"{"time":"2026-12-16T03:00:00.000Z","exposure_s":50.0,"gain":270,"mean":0.4,"file":"20261216T030000Z.jpg"}"#,
            r#"{"time":"2026-12-16T03:01:00.000Z","exposure_s":55.0,"gain":300,"mean":0.5,"file":"20261216T030100Z.jpg"}"#,
        ]);
        let board = Board::new();
        take_up_latest(dir.path(), &board).await;
        let last = board.snapshot().last_frame.unwrap();
        assert_eq!(last.time, "2026-12-16T03:01:00Z".parse().unwrap());
        assert_eq!(
            last.setting,
            exposure::Setting {
                exposure: Duration::from_secs(55),
                gain: Some(300),
            }
        );
        assert_eq!(last.mean, 0.5);
        assert_eq!(last.file.as_deref(), Some("20261216T030100Z.jpg"));
    }

    #[tokio::test]
    async fn the_built_server_reports_the_latest_frame_kept_before_it_records() {
        use tower::ServiceExt as _;

        let dir = kept_night(&[
            r#"{"time":"2026-12-16T03:01:00.000Z","exposure_s":55.0,"gain":300,"mean":0.5,"file":"20261216T030100Z.jpg"}"#,
        ]);
        let bound = ServerBuilder::new()
            .with_config(config(dir.path()))
            .build()
            .await
            .unwrap();
        let request = axum::http::Request::get("/api/status")
            .body(axum::body::Body::empty())
            .unwrap();
        let response = bound.router.oneshot(request).await.unwrap();
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let status: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(status["last_frame"]["file"], "20261216T030100Z.jpg");
    }

    #[tokio::test]
    async fn with_no_frame_kept_the_last_frame_waits_for_the_first_taken() {
        let dir = kept_night(&[]);
        let board = Board::new();
        take_up_latest(dir.path(), &board).await;
        assert_eq!(board.snapshot().last_frame, None);
    }

    #[tokio::test]
    async fn a_frame_kept_whose_exposure_does_not_read_is_not_taken_up() {
        let dir = kept_night(&[
            r#"{"time":"2026-12-16T03:00:00.000Z","exposure_s":-1.0,"gain":270,"mean":0.4,"file":"20261216T030000Z.jpg"}"#,
        ]);
        let board = Board::new();
        take_up_latest(dir.path(), &board).await;
        assert_eq!(board.snapshot().last_frame, None);
    }

    #[test]
    fn an_existing_writable_directory_is_valid() {
        let dir = tempfile::tempdir().unwrap();
        check_data_dir(dir.path()).unwrap();
    }

    #[test]
    fn a_directory_two_levels_below_a_writable_one_is_valid_and_not_created() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("a").join("b");
        check_data_dir(&data_dir).unwrap();
        assert!(!dir.path().join("a").exists());
    }
}
