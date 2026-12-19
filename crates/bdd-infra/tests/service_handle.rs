//! Integration tests for `ServiceHandle` using the `test_service` binary.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::unreachable,
    clippy::panic
)]
// Curated test-scope allow list — documented in the root Cargo.toml [workspace.lints] block.
#![allow(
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
    clippy::struct_excessive_bools
)]

use bdd_infra::ServiceHandle;
use std::sync::Once;

/// Point `TEST_SERVICE_BINARY` at the `test_service` binary exactly once.
///
/// Under Cargo, `option_env!("CARGO_BIN_EXE_test_service")` resolves at
/// compile time to the path of the `test_service` binary that Cargo builds
/// alongside these integration tests. Under Bazel it may not be defined at
/// compile time (depending on `rules_rust`'s data-dep propagation) — that's
/// why we use `option_env!` rather than `env!`. Bazel instead sets
/// `TEST_SERVICE_BINARY` to the runfiles path of `:test_service` via the
/// `rust_test.env` attribute, so the init is a no-op there.
/// `ServiceHandle::start("test-service", …)` derives `TEST_SERVICE_BINARY`
/// from the package name in both cases.
fn init_test_binary_env() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        if std::env::var_os("TEST_SERVICE_BINARY").is_none() {
            if let Some(path) = option_env!("CARGO_BIN_EXE_test_service") {
                std::env::set_var("TEST_SERVICE_BINARY", path);
            }
        }
    });
}

fn empty_config() -> tempfile::NamedTempFile {
    tempfile::NamedTempFile::new().unwrap()
}

/// Write a config file containing "fail" to trigger `test_service` exit.
fn fail_config() -> tempfile::NamedTempFile {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), "fail").unwrap();
    file
}

#[tokio::test]
async fn test_start_discovers_port_and_base_url() {
    init_test_binary_env();
    let config = empty_config();

    let mut handle = ServiceHandle::start("test-service", config.path().to_str().unwrap()).await;

    assert!(handle.port() > 0);
    assert_eq!(
        handle.base_url(),
        format!("http://127.0.0.1:{}", handle.port())
    );

    handle.stop().await;
}

#[tokio::test]
async fn test_is_running_reflects_process_state() {
    init_test_binary_env();
    let config = empty_config();

    let mut handle = ServiceHandle::start("test-service", config.path().to_str().unwrap()).await;

    assert!(handle.is_running());
    handle.stop().await;
    assert!(!handle.is_running());
}

#[tokio::test]
async fn test_stop_is_idempotent() {
    init_test_binary_env();
    let config = empty_config();

    let mut handle = ServiceHandle::start("test-service", config.path().to_str().unwrap()).await;

    handle.stop().await;
    // Second stop should not panic
    handle.stop().await;
    assert!(!handle.is_running());
}

#[tokio::test]
async fn test_start_with_args_discovers_port() {
    init_test_binary_env();
    let config = empty_config();

    let mut handle = ServiceHandle::start_with_args(
        "test-service",
        &["--config", config.path().to_str().unwrap()],
    )
    .await;

    assert!(handle.port() > 0);
    assert_eq!(
        handle.base_url(),
        format!("http://127.0.0.1:{}", handle.port())
    );
    handle.stop().await;
}

#[tokio::test]
async fn test_try_start_with_args_passes_arguments_through() {
    init_test_binary_env();
    let config = empty_config();

    // The extra `fail` argument makes test_service exit before binding, which
    // is only observable if the argument vector actually reaches the process.
    let result = ServiceHandle::try_start_with_args(
        "test-service",
        &["--config", config.path().to_str().unwrap(), "fail"],
    )
    .await;

    let err = result.unwrap_err();
    assert!(
        err.contains("exited without binding"),
        "unexpected error: {err}"
    );
}

#[tokio::test]
async fn test_try_start_with_env_passes_environment_through() {
    init_test_binary_env();
    let config = empty_config();

    // `TEST_SERVICE_FAIL` makes test_service exit before binding, which is
    // only observable if the environment actually reaches the process.
    let result = ServiceHandle::try_start_with_env(
        "test-service",
        &["--config", config.path().to_str().unwrap()],
        &[("TEST_SERVICE_FAIL", "1")],
    )
    .await;

    let err = result.unwrap_err();
    assert!(
        err.contains("exited without binding"),
        "unexpected error: {err}"
    );
}

#[tokio::test]
async fn test_try_start_succeeds_with_valid_binary() {
    init_test_binary_env();
    let config = empty_config();

    let result = ServiceHandle::try_start("test-service", config.path().to_str().unwrap()).await;

    let mut handle = result.unwrap();
    assert!(handle.port() > 0);
    assert!(handle.is_running());
    handle.stop().await;
}

#[tokio::test]
async fn test_try_start_returns_error_when_binary_exits_without_binding() {
    init_test_binary_env();
    let config = fail_config();

    let result = ServiceHandle::try_start("test-service", config.path().to_str().unwrap()).await;

    let err = result.unwrap_err();
    assert!(
        err.contains("exited without binding"),
        "unexpected error: {err}"
    );
}

/// A service that bound every interface is refused, even by a `try_start`,
/// as a setup fault: on macOS another process's listener on `127.0.0.1`
/// can share its port and answer in its place (docs/skills/testing.md
/// §5.17). A refusal returned as an error would read, to a caller that
/// falls back on a failed start, as a service that would not start.
#[tokio::test]
#[should_panic(expected = "every interface")]
async fn test_try_start_panics_on_a_bind_to_every_interface() {
    init_test_binary_env();
    let config = empty_config();

    let _ = ServiceHandle::try_start_with_args(
        "test-service",
        &[
            "--config",
            config.path().to_str().unwrap(),
            "--bind",
            "0.0.0.0",
        ],
    )
    .await;
}

/// A config serialised from a service's own `Config` names the default
/// `0.0.0.0` whether or not the test chose it, so naming it opts nothing
/// in.
#[tokio::test]
#[should_panic(expected = "every interface")]
async fn test_start_panics_on_a_bind_to_every_interface_its_config_names() {
    init_test_binary_env();
    let config = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(
        config.path(),
        r#"{ "server": { "port": 0, "bind_address": "0.0.0.0" } }"#,
    )
    .unwrap();

    ServiceHandle::start_with_args(
        "test-service",
        &[
            "--config",
            config.path().to_str().unwrap(),
            "--bind",
            "0.0.0.0",
        ],
    )
    .await;
}

#[tokio::test]
#[should_panic(expected = "every interface")]
async fn test_start_panics_on_a_bind_to_every_interface() {
    init_test_binary_env();
    let config = empty_config();

    ServiceHandle::start_with_args(
        "test-service",
        &[
            "--config",
            config.path().to_str().unwrap(),
            "--bind",
            "0.0.0.0",
        ],
    )
    .await;
}

/// A scenario about binding every interface starts its service so, and
/// dials it at `[::1]`: an IPv6 bind answers there, and an IPv4 listener
/// sharing its port on `127.0.0.1` cannot (docs/skills/testing.md §5.17).
#[tokio::test]
async fn test_start_on_every_interface_accepts_a_bind_to_every_interface() {
    init_test_binary_env();
    let config = empty_config();

    let mut handle = ServiceHandle::start_on_every_interface(
        "test-service",
        &["--config", config.path().to_str().unwrap(), "--bind", "::"],
        &[],
    )
    .await;

    assert!(handle.is_running());
    assert_eq!(handle.loopback(), "[::1]");
    assert_eq!(handle.base_url(), format!("http://[::1]:{}", handle.port()));
    tokio::net::TcpStream::connect(("::1", handle.port()))
        .await
        .unwrap();
    handle.stop().await;
}

/// How long the port may still answer after the handle drops before the
/// child is considered not to have been taken down. Far above any real
/// teardown; it bounds a hang, it does not measure one.
const DROP_CLEANUP_DEADLINE: std::time::Duration = std::time::Duration::from_secs(15);

/// Dropping the handle must take the child down with it.
///
/// The observable effect is the port closing; *how fast* the OS gets there
/// is not part of the contract and is not what this test guards, so it polls
/// to a deadline instead of sleeping a fixed budget and asserting once. A
/// fixed budget measures runner load: `Drop` only sends the signal, and on a
/// contended Windows runner a hard-killed child can release its listener
/// later than a 200 ms sleep allows, which fails the test for a reason the
/// test does not test (docs/skills/testing.md §5.10).
#[tokio::test]
async fn test_drop_cleans_up_process() {
    init_test_binary_env();
    let config = empty_config();

    let handle = ServiceHandle::start("test-service", config.path().to_str().unwrap()).await;

    let port = handle.port();

    // Drop the handle — kills the child
    drop(handle);

    let deadline = std::time::Instant::now() + DROP_CLEANUP_DEADLINE;
    while std::time::Instant::now() < deadline {
        if tokio::net::TcpStream::connect(format!("127.0.0.1:{port}"))
            .await
            .is_err()
        {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }

    panic!("port {port} still accepted a connection {DROP_CLEANUP_DEADLINE:?} after drop");
}

#[tokio::test]
async fn test_port_is_actually_listening() {
    init_test_binary_env();
    let config = empty_config();

    let mut handle = ServiceHandle::start("test-service", config.path().to_str().unwrap()).await;

    // The test_service binary binds a TcpListener, so we should be able to connect
    let result = tokio::net::TcpStream::connect(format!("127.0.0.1:{}", handle.port())).await;
    assert!(result.is_ok(), "should be able to connect to the service");

    handle.stop().await;
}

/// Did the probe child record a broken stdout pipe? The probe (see
/// `test_service`'s `--epipe-probe`) writes `EPIPE` to the marker only if one of
/// its stdout writes failed with `BrokenPipe`.
///
/// The marker is a pre-created temp file, so it normally exists and is empty
/// unless the probe wrote to it. We deliberately do *not* swallow arbitrary I/O
/// errors: an absent marker is unambiguously "no broken pipe", but any other
/// read failure is a test-infra problem and must fail loudly rather than pass.
#[cfg(unix)]
fn probe_observed_broken_pipe(marker: &std::path::Path) -> bool {
    match std::fs::read_to_string(marker) {
        Ok(contents) => contents.contains("EPIPE"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => panic!("failed to read probe marker {}: {e}", marker.display()),
    }
}

/// Regression guard for the stdout-drain shutdown race, which floods BDD/CI
/// logs with "[tracing-subscriber] Unable to write an event ... Broken pipe".
///
/// `stop()` must keep draining the child's stdout until the child has exited.
/// The probe child (`test_service` `--epipe-probe`) installs a SIGTERM handler and
/// keeps writing to stdout through its shutdown window; if `stop()` aborts the
/// drain *before* the child exits, those writes hit a broken pipe and the
/// child records it. A correct `stop()` leaves the marker empty.
///
/// Unix-gated because the probe relies on a SIGTERM handler to keep writing
/// during shutdown; multi-threaded to match the runtime `bdd_main!` builds
/// for a BDD suite, where an aborted drain is dropped on another worker
/// promptly.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_stop_does_not_break_child_stdout_pipe() {
    init_test_binary_env();
    let config = empty_config();
    let marker = tempfile::NamedTempFile::new().unwrap();
    let marker_path = marker.path().to_path_buf();

    let mut handle = ServiceHandle::start_with_args(
        "test-service",
        &[
            "--config",
            config.path().to_str().unwrap(),
            "--epipe-probe",
            marker_path.to_str().unwrap(),
        ],
    )
    .await;

    // Let the probe reach steady state (the harness draining its stdout).
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    handle.stop().await;

    // Allow any late probe write to land before we read the marker.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    assert!(
        !probe_observed_broken_pipe(&marker_path),
        "child saw a broken stdout pipe during stop() — the drain was aborted \
         before the child exited (regressing the broken-pipe-log fix)"
    );
}

/// Regression guard for the analogous stderr-forwarder shutdown race: the
/// labeled stderr forwarding reads stderr through a pipe too, so it has the
/// same piped-drain shutdown hazard as stdout (see
/// `test_stop_does_not_break_child_stdout_pipe`). Same probe binary, same
/// invariant, `--epipe-probe-stderr` instead of `--epipe-probe`.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_stop_does_not_break_child_stderr_pipe() {
    init_test_binary_env();
    let config = empty_config();
    let marker = tempfile::NamedTempFile::new().unwrap();
    let marker_path = marker.path().to_path_buf();

    let mut handle = ServiceHandle::start_with_args(
        "test-service",
        &[
            "--config",
            config.path().to_str().unwrap(),
            "--epipe-probe-stderr",
            marker_path.to_str().unwrap(),
        ],
    )
    .await;

    // Let the probe reach steady state (the harness forwarding its stderr).
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    handle.stop().await;

    // Allow any late probe write to land before we read the marker.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    assert!(
        !probe_observed_broken_pipe(&marker_path),
        "child saw a broken stderr pipe during stop() — the forwarder was aborted \
         before the child exited"
    );
}

// Note: the `Drop` path shares the same "don't abort the drain before the child
// exits" invariant, and `Drop`'s no-abort logic is what enforces it there. We
// deliberately do not add a `Drop` analogue of the probe test: `Drop` SIGKILLs
// the child at once, with no SIGTERM to start a shutdown burst, so the probe
// cannot deterministically observe the broken pipe under an abort-first
// ordering — such a test passes under both orderings and would be a vacuous
// guard. `test_drop_cleans_up_process` covers
// `Drop`'s process teardown; the `stop()` probes above guard the broken-pipe
// invariant.

/// `stop()` must leave the service's own shutdown path *run*, not merely leave
/// the process dead.
///
/// The probe child (`test_service` `--graceful-probe`) shuts down through the
/// real `ServiceRunner` and writes `GRACEFUL` to the marker from inside its
/// run closure, after the shutdown token fires. If the platform's stop event
/// is not handled, the OS kills the process instead and the marker stays
/// empty.
///
/// This is the guard `test_stop_completes_via_graceful_signal` below cannot
/// be: an unhandled Windows `CTRL_BREAK` also terminates the child *promptly*,
/// so a timing budget passes either way. Only observing an effect the
/// shutdown path itself produces can tell the two apart — hence a marker
/// written by the child, and hence no platform gate on this test.
///
/// `stop()` awaits the child's exit before returning, so the marker is
/// already on disk when we read it; no settling sleep is needed.
#[tokio::test]
async fn test_stop_runs_the_service_shutdown_path() {
    init_test_binary_env();
    let config = empty_config();
    let marker = tempfile::NamedTempFile::new().unwrap();
    let marker_path = marker.path().to_path_buf();

    let mut handle = ServiceHandle::start_with_args(
        "test-service",
        &[
            "--config",
            config.path().to_str().unwrap(),
            "--graceful-probe",
            marker_path.to_str().unwrap(),
        ],
    )
    .await;

    handle.stop().await;

    let recorded = std::fs::read_to_string(&marker_path).unwrap();
    assert_eq!(
        recorded, "GRACEFUL",
        "the service never reached its shutdown path — stop()'s signal was not \
         handled and the OS terminated the process instead"
    );
}

/// Graceful shutdown must complete well under the 5-second SIGKILL fallback
/// timeout. If the shutdown signal is not delivered (e.g. a no-op
/// `send_sigterm`), `stop()` would wait the full 5 seconds before hard-killing.
/// A 2-second budget catches such regressions on any platform while leaving
/// generous margin for slow CI runners.
///
/// Timing only — see `test_stop_runs_the_service_shutdown_path` for the guard
/// that the shutdown path actually ran.
#[tokio::test]
async fn test_stop_completes_via_graceful_signal() {
    init_test_binary_env();
    let config = empty_config();

    let mut handle = ServiceHandle::start("test-service", config.path().to_str().unwrap()).await;

    let start = std::time::Instant::now();
    handle.stop().await;
    let elapsed = start.elapsed();

    assert!(
        elapsed < std::time::Duration::from_secs(2),
        "stop() took {elapsed:?}, expected < 2s — graceful shutdown signal may not be working"
    );
}
