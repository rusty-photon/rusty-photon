# Skill: Service Lifecycle

## When to Read This

- When scaffolding a new long-running service binary
- When touching a service's `main.rs` or top-level shutdown handling
- When wiring a new entry point that needs SIGINT/SIGTERM, SIGHUP-on-reload,
  a restart on request, or Windows Service Control Manager dispatch
- When you see a hand-rolled `tokio::signal::ctrl_c` / `signal(SignalKind::terminate())`
  pair in a service and wonder whether it should be there

## Prerequisites

- Read the crate design: [`docs/crates/rusty-photon-service-lifecycle.md`](../crates/rusty-photon-service-lifecycle.md)
  — that's the authoritative reference for the public API, behavior,
  and SCM internals.

---

## Why this exists

Every long-running binary in the workspace needs the same three things:
a tokio runtime, OS signal handlers for graceful shutdown, and a way to
propagate "time to stop" to its workers. `rusty-photon-service-lifecycle`
provides them once, for every service: one signal-install path, one
propagation primitive ([`tokio_util::sync::CancellationToken`]), one
handle (`Shutdown`), optional SCM behind a cargo feature.

The one `Shutdown` handle is what makes a stop dependable. The runner
installs the handlers once, before the run closure starts, and a handler
that fails to install costs a warning, not a panic. The server's stop
path, every worker and every clone of the token then see the same
cancellation, whether a signal, an SCM Stop or a restart request fired
it. Without the shared handle, each service would install its own
handlers, each its own way, and a server raced in `main` against a
second signal future would be dropped mid-flight when that signal
fired, before its graceful drain had run.

---

## The standard pattern

For any new service binary, this is the shape:

```rust
use rusty_photon_service_lifecycle::{init_service_tracing, ServiceResult, ServiceRunner};

fn main() -> ServiceResult {
    let args = Args::parse();
    // stderr in console mode; a rolling file in Windows SCM service mode.
    // Hold the guard until process exit (see the SCM section below).
    let _tracing_guard = init_service_tracing("my-service", args.log_level, args.service);

    ServiceRunner::new("my-service")
        .scm_mode(args.service)
        .run(move |shutdown| async move {
            let bound = ServerBuilder::new()
                .with_config(args.config)
                .build()
                .await?;
            bound.start(shutdown.cancelled()).await?;
            Ok(())
        })
}
```

Key points:

- `main` is **plain `fn`**, not `#[tokio::main]`. The runner owns the
  tokio runtime, so wrapping it with `#[tokio::main]` would nest two
  runtimes.
- Initialization that doesn't need async (clap parse, tracing init)
  stays outside the closure. Everything async — building the server,
  loading config that needs awaitable IO — lives inside.
- `shutdown.cancelled()` returns a `'static + Send` future. Hand it to
  any API that takes a shutdown future (`axum::serve(...).with_graceful_shutdown(...)`,
  the shared-transport `BoundServer::start(shutdown)`, …).
- `shutdown.token()` returns a `CancellationToken` clone for code that
  prefers tokens over futures (`tokio::select! { _ = token.cancelled() => ... }`,
  or APIs like sentinel's `with_cancellation_token`).
- Return type from the closure is `Result<(), Box<dyn std::error::Error + Send + Sync>>`
  (the crate's `RunResult`); `?` works on typed `thiserror` errors and boxed
  helpers alike. `main` returns the crate's `ServiceResult`: the runner
  converts the closure's error into a `color_eyre::Report`, so startup
  failures print the full `source()` chain, and it installs the `color-eyre`
  panic hook once per process (formatted panic reports with span context).
  Never add `color-eyre`/`eyre` to a service or library crate; errors below
  the binary boundary stay `thiserror`-typed ([crate design §
  Scope](../crates/rusty-photon-service-lifecycle.md#scope)). For a rare
  fallible step *before* `ServiceRunner::run` whose helper returns a boxed
  error, convert with `rusty_photon_service_lifecycle::report_from_boxed`.
- Bootstrap the config file **before** the runner with
  `rusty_photon_config::resolve_and_init::<Config>(name, args.config, &default, identity_pointers)`:
  it resolves the path, materializes the serialized default config at the
  platform-default path on first start (same-host consumers — sentinel's
  health-probe derivation, doctor — read that file), and mints ASCOM
  `UniqueID`s into the given JSON pointers. A device section the file leaves
  out is filled in from `default` first. The file is written only when the
  result loads as `Config`, so a start that fails never edits the operator's
  file. `Config` implements `rusty_photon_config::ConfigFile`, with `check()`
  holding any rule the parse cannot express. Pass `&[]` when identities are
  hardware-derived or the service has no devices — declining minting must
  never silently drop the first-start materialization. Only services whose
  config is deliberately operator-provided (the `ConditionPathExists`-gated
  ones, `session-runner` among them) skip this and call `resolve_config_path`
  directly. They hand the path to the runner as well, with
  `.condition_path_exists(&config_path)`, and load the config inside the
  closure: under the Windows SCM the runner stops such a service cleanly,
  before the closure runs, while the file is absent — the MSI starts it at
  boot like every other ([crate design § SCM
  mode](../crates/rusty-photon-service-lifecycle.md#scm-mode-cfgallwindows-feature--scm)).
  Read the file with `rusty_photon_config::load_file::<Config>`: it tells a
  JSON syntax error apart from a file that is JSON but not a valid
  configuration. See
  [docs/crates/rusty-photon-config.md](../crates/rusty-photon-config.md).

---

## Plugging into a server

### Shared-transport ASCOM driver (`BoundServer::start(shutdown)`)

A shared-transport driver's `BoundServer::start` takes the shutdown
future:

```rust
bound.start(shutdown.cancelled()).await?;
```

This is the only signal source — there is **no outer `tokio::select!`**
in `main` racing the server against another signal future. Such a race
would drop `start`'s future mid-flight when the other signal fired:
axum's graceful drain and the transport teardown that `start` runs after
serving would never happen. The drivers' reload loops compose one
future that ends on a shutdown or a reload, and pass it in whole.

### Plain axum service

`axum::serve` accepts a shutdown future directly. Inside your closure:

```rust
axum::serve(listener, app)
    .with_graceful_shutdown(shutdown.cancelled())
    .await?;
```

### Code that takes a `CancellationToken`

Some library code (e.g. `sentinel`'s engine) takes a `CancellationToken`
in its builder so workers can race against it. Use `shutdown.token()`:

```rust
SentinelBuilder::new(config)
    .with_cancellation_token(shutdown.token())
    .build()
    .await?
    .start()
    .await?;
```

The token is cloned cheaply and propagates to every clone — no
per-task wake-up cost.

### Long-running loops with multiple await points

When you have a `tokio::select!` already (e.g., a CLI's monitor mode
racing a receiver against a stop signal), bind the token once and race
on `token.cancelled()`:

```rust
let token = shutdown.token();
loop {
    tokio::select! {
        event = receiver.recv() => { ... }
        _ = token.cancelled() => break,
    }
}
```

`token.cancelled()` is cheap to re-await in a loop; each iteration
constructs a fresh future that observes the same cancellation.

---

## Reload (SIGHUP / SCM ParamChange)

Reload-capable services (the drivers whose setup pages reload them)
enable it with `.with_reload()` and use
`run_with_reload`:

```rust
ServiceRunner::new("my-service")
    .with_reload()
    .run_with_reload(|shutdown, reload| async move {
        loop {
            let config = load_config()?;
            tokio::select! {
                result = serve(config, shutdown.cancelled()) => return result,
                () = reload.recv() => continue,  // reload triggers config re-read
            }
        }
    })
```

`ReloadSignal::recv()` fires on Unix when SIGHUP is delivered, or when
SCM sends `ParamChange` in Windows service mode. On Windows console
mode there is no SIGHUP equivalent; `reload.recv()` returns a never-
resolving future.

A reload like this ends every client's connection to the rebuilt
devices. A safety monitor keeps its clients instead, because `rp` parks
on a monitor it cannot read. While the address and `server.tls` are
unchanged, `filemonitor`'s `run_server_loop` keeps accepting and closes
no connection. Each request is answered by the router current when it
arrives, and the reload makes the rebuilt server's router current after
connecting its device, when the old one was connected
([rusty-photon-setup § A reload that keeps its
clients](../crates/rusty-photon-setup.md#a-reload-that-keeps-its-clients)).

---

## Restart on request (driver services)

Every ASCOM driver service restarts when a client asks it to
([crate design § Restart on
request](../crates/rusty-photon-service-lifecycle.md#restart-on-request)).
Take the restart handle from the runner's `Shutdown` once, and hand it
to the server on every build:

```rust
.run_with_reload(move |shutdown, reload| async move {
    let restart = shutdown.restart();
    loop {
        let bound = ServerBuilder::new(config)
            .with_restart(restart.clone())
            // ...
```

The builder keeps it as an `Option`, so a test that builds the server
without one gets a server without the routes:

```rust
pub struct ServerBuilder {
    // ...
    restart: Option<Restart>,
}

#[must_use]
pub fn with_restart(mut self, restart: Restart) -> Self {
    self.restart = Some(restart);
    self
}
```

`build()` puts the Alpaca service behind the driver crate's restart
router, as its fallback, before the auth layer wraps the whole:

```rust
let router = rusty_photon_driver::restart::router(self.restart.clone())
    .fallback_service(server.into_service());
let router = match &self.config.server.auth {
    Some(auth) => rp_auth::layer(router, auth),
    None => router,
};
```

Nothing else changes. The request cancels the token a shutdown signal
cancels, so the stop path the service already has stops serving and
closes its devices, and the runner turns the closure's return into the
restart's exit code. A close that hangs past the deadline is the
runner's to end, not the service's.

---

## Windows Service Control Manager mode

SCM dispatch is opt-in per service via the `scm` cargo feature, and is
a no-op on non-Windows targets. **Every long-running service in
`services/` has it.** The uniform shape:

```toml
# services/<name>/Cargo.toml
# Enable the Windows Service Control Manager dispatch only on Windows;
# on Unix the `scm` feature would pull in `tracing-appender` and
# `rusty-photon-config` for no runtime benefit.
[target.'cfg(windows)'.dependencies]
rusty-photon-service-lifecycle = { workspace = true, features = ["scm"] }
```

```rust
// services/<name>/src/main.rs
#[derive(Parser)]
struct Args {
    // ... existing args ...

    /// Run as a Windows service (used by the service control manager).
    /// No-op on non-Windows targets.
    #[arg(long, hide = true)]
    service: bool,
}

fn main() -> ServiceResult {
    let args = Args::parse();
    // SCM mode logs to a rolling file (%PROGRAMDATA%\rusty-photon\logs\);
    // console mode logs to stderr unchanged. Hold the guard until process
    // exit so the final lines flush on SCM Stop.
    let _tracing_guard = rusty_photon_service_lifecycle::init_service_tracing(
        "my-service",
        args.log_level,
        args.service,
    );

    ServiceRunner::new("my-service")
        .scm_mode(args.service)   // no-op on non-Windows targets
        .run(|shutdown| async move {
            // ... same closure as console mode ...
        })
}
```

The `scm_mode` builder is always available; the `cfg(windows)` /
feature check happens inside the crate. (The `--service` flag itself is
*not* `#[cfg(windows)]`-gated — it parses everywhere and is a
documented no-op off Windows, keeping the CLI surface identical across
platforms.) The user closure runs identically under SCM and console
mode — that's the whole point. Service binaries call
`init_service_tracing` (not plain `init_tracing`) and bind the returned
guard as `let _tracing_guard = ...` — a bare `let _ =` drops it
immediately and loses the buffered final log lines.

**No raw std-handle writes on the service path.** Under SCM both std
handles are dead — output there is lost. Diagnostics and errors go
through `tracing` (never `eprintln!`; in console mode the subscriber
writes to stderr anyway, in SCM mode the rolling file gets them). The
one legitimate stdout write — the `bound_addr=` handshake `bdd-infra`'s
port parser reads — must be gated:

```rust
// Console mode only: stdout is a dead handle under the Windows SCM,
// and the only stdout consumer (bdd-infra's port parser) never runs
// services with --service.
if !rusty_photon_service_lifecycle::is_scm_service() {
    println!("Bound Alpaca server bound_addr={local_addr}");
}
```

`is_scm_service()` is a sticky process-global set when SCM mode
engages; it is always `false` in console mode and off Windows, so the
BDD harness contract (port discovery via stdout) is untouched.

No special Bazel wiring is needed in the service's `BUILD.bazel` — just
the plain `//crates/rusty-photon-service-lifecycle` dep. The lifecycle
library target itself enables the `scm` feature via a `crate_features`
`select()` on Windows, so every consumer — direct or transitive (e.g.
via `rusty-photon-driver`) — shares one crate instantiation per
platform. Do not add a per-consumer feature variant: two instantiations
of the crate in one binary's graph stop its types (`ReloadSignal`,
`Shutdown`) from unifying (E0308).

On a run-closure error under SCM, or a start that fails before the
closure runs, the runner reports `SERVICE_STOPPED` with a non-zero exit
code so SCM (with the installer-configured failure
actions + failure-actions flag) counts the stop as a failure and
restarts the service — the Windows translation of systemd's
`Restart=on-failure` that the serial drivers' eager-validation exits
rely on. Details in the
[crate design](../crates/rusty-photon-service-lifecycle.md).

The worked example is [`services/filemonitor`](../services/filemonitor.md);
its `main.rs` is the canonical reference for what an SCM-enabled
binary looks like.

---

## What the runner does NOT do

These are deliberate boundaries (see the crate design's "Out of scope"
section for the full list):

- **Initialize logging automatically.** The runner never calls
  `init_tracing` / `init_service_tracing` itself. The crate *provides*
  the shared subscriber (`init_service_tracing` — stderr in console mode,
  a rolling file in SCM mode; `RUST_LOG`/fallback filtering, `ErrorLayer`
  for span context in panic reports), but the service binary must call it,
  before the runner, passing its own `--log-level` and `--service` values.
- **Parse CLI arguments.** Services keep `clap`. The runner takes a
  static name and a closure, nothing else.
- **Define what graceful shutdown means for your server.** It just
  produces the *signal*. Composing it into the server's stop path
  (axum's `with_graceful_shutdown`, a `tokio::select!`, etc.) is
  the caller's job.

---

## Common pitfalls

- **Don't install your own signal handler downstream.** If you find
  yourself writing `tokio::signal::ctrl_c().await` inside a service
  that already runs under `ServiceRunner`, you're recreating the second
  signal source the runner exists to prevent ([above](#why-this-exists)).
  Use `shutdown.cancelled()` or `shutdown.token()` instead. The only
  exception is one-off CLI tools that don't (and shouldn't) use the
  runner.
- **Don't wrap `ServiceRunner` inside `#[tokio::main]`.** The runner
  builds its own runtime; nesting will either fail at startup or
  produce a confusing two-runtime situation.
- **Don't pass non-`'static` borrows into the closure.** The runner
  requires `Fut: 'static` because the SCM dispatch path type-erases
  the future. `move` ownership into the closure (which is the natural
  shape anyway) and you're fine.
- **`Fut: Send` is not required.** `Runtime::block_on` polls on the
  calling thread; intermediate state inside your closure doesn't need
  `Send` bounds. Only the *closure itself* is `Send + 'static`. The
  closure's *returned error* is the exception: it must be
  `Send + Sync` (the crate's `RunError`), because the runner wraps it
  in a `color_eyre::Report`.

---

## References

- [Crate design](../crates/rusty-photon-service-lifecycle.md) — public
  API, behavior, SCM dispatch internals, testing strategy.
- [`services/filemonitor`](../services/filemonitor.md) — worked example
  for reload + SCM. Its `main.rs` is the canonical reference for an
  SCM-enabled binary.
- [`services/sentinel`](../services/sentinel.md) — worked example for
  the `with_cancellation_token` pattern, where library code already
  takes a token in its builder.
