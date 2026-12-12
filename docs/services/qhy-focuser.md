# QHY Q-Focuser Service

## Overview

The `qhy-focuser` service is an ASCOM Alpaca Focuser driver for the QHY Q-Focuser (EAF - Electronic Auto Focuser). It communicates with the focuser hardware over a USB-CDC serial port using a JSON-based command/response protocol.

The Q-Focuser is a standalone USB serial device - it does **not** use the QHYCCD camera SDK. It has its own USB connection and protocol independent of any QHY camera.

## Architecture

The service is built on
[`rusty-photon-shared-transport`](../crates/rusty-photon-shared-transport.md).
The shared crate owns the refcount, slot, command-lock, and poll-task
lifetime; this service contributes the protocol-specific pieces:

- **Codec**: `QhyCodec` translates `Command` ↔ JSON bytes, dispatches
  decoded responses by `idx`, and matches replies to requests via
  `cmd_id == idx`. The codec sets `max_skip = 5` so the request layer
  can discard up to five unsolicited position frames before erroring
  (the device emits these mid-move). See `src/codec.rs`.
- **Transport factory**: `QhyTransportFactory` opens the port through
  the shared crate's
  [`open_serial_port`](../crates/rusty-photon-shared-transport.md#opening-a-serial-port)
  and wraps the stream in a
  `SerialFrameTransport` with `b'}'` as the frame terminator (responses
  are flat JSON objects terminated by the closing brace). See
  `src/serial.rs`.
- **Manager**: `FocuserManager` wraps `Arc<SharedTransport<QhyCodec>>`
  plus the cached state, and constructs the
  `Hooks { handshake, on_last_disconnect, shutdown, while_open }` that
  the shared transport runs across the connection lifecycle. The
  handshake seeds firmware, position, and temperature; the `while_open`
  poll loop refreshes position + temperature on the configured interval.
  Each reading is stored with the instant it was read off the wire, and
  one read before the cached reading is dropped
  ([stamped values](../crates/rusty-photon-shared-transport.md#stamped-values)):
  a poll's position read on the way to a
  target cannot replace the one `IsMoving`'s refresh read at the target,
  which would report the focuser stopped short of where it says it
  arrived. The instant the device last answered a move is kept beside
  the move, and only a position read from then on ends it
  ([Connection Lifecycle](#connection-lifecycle), step 5). See
  `src/manager.rs`.
- **Protocol layer**: JSON command serialization and value-level
  response parsers (`src/protocol.rs`).
- **ASCOM device**: `QhyFocuserDevice` holds an
  `Arc<RwLock<Option<Session<QhyCodec>>>>` — the session existing **is**
  the "Connected" state, so no separate flag can disagree with it.
  Implements `Device` + `Focuser` traits (`src/focuser_device.rs`).
- **Mock mode**: `MockQhyTransportFactory` implements `TransportFactory`
  directly and runs an in-memory Q-Focuser state machine. Feature-gated
  on `mock` for binaries, and `#[cfg(any(feature = "mock", test))]` so
  unit and BDD tests can both drive the canonical mock. With
  `QHY_FOCUSER_MOCK_POWER_FILE` set, the mock binary's Q-Focuser is
  powered only while the file it names exists: every open fails as an
  absent port's does while it is missing, which is how the BDD suite
  starts the service with the device off. See `src/mock.rs`.
- **Server builder**: Configures the factory, builds the manager, runs
  the eager startup handshake (`FocuserManager::start()`, which serves
  the focuser as not connected when it fails), and starts the ASCOM
  Alpaca server (`src/lib.rs`).

## Hardware Constraints

- **Connection**: USB (presents as a virtual serial/COM port via USB-CDC)
- **USB identity**: GigaDevice `28e9:018a`, product descriptor
  `GD32-CDC_ACM`, manufacturer `GigaDevice`. The board is a GD32
  microcontroller and publishes the MCU's stock CDC descriptor, so **nothing
  on the bus says QHY** — `1618` is QHY's camera vendor id and never appears
  for this device. `pkg/doctor.toml` therefore declares the VID:PID and
  **no** `usb_model`: matching a substring of `GD32-CDC_ACM` would narrow
  nothing while looking like it did. Measured on a Q-Focuser reporting
  firmware `20231207`, board `208`.
- **Receive buffer**: 128 bytes (`USB_CDC_RX_LEN`) — commands must stay within this limit
- **Stepper motor** with configurable hold current and power-down mode
- **Position range**: -64,000 to +64,000 (max configurable up to 2,000,000)
- **Speed scale**: 0 (fastest) to 8 (slowest)
- **Sensors**: External temperature, chip temperature, input voltage
- **Voltage threshold**: 11.5V — hold force settings are only available above this voltage

## Protocol Reference

The Q-Focuser uses JSON objects over serial. Commands include a `cmd_id` field; responses echo the ID in an `idx` field.

| cmd_id | Command | Parameters | Response Fields | Notes |
|--------|---------|------------|-----------------|-------|
| 1 | GetVersion | — | firmware_version, board_version | |
| 2 | RelativeMove | dir, step | — | dir: 1=inward, -1=outward |
| 3 | Abort | — | — | Stops current movement |
| 4 | ReadTemperature | — | o_t, c_t (÷1000→°C), c_r (÷10→V) | |
| 5 | GetPosition | — | pos | Returns current position |
| 6 | AbsoluteMove | tar | — | Moves to absolute position |
| 7 | SetReverse | rev (0/1) | — | Reverses motor direction |
| 11 | SyncPosition | init_val | — | Sets position counter without moving |
| 13 | SetSpeed | speed (0-8) | — | 0 = fastest |
| 16 | SetHoldCurrent | ihold, irun | — | Motor current (0-31 each) |
| 19 | SetPdnMode | pdn_d | — | Motor power-down mode |

**Not implemented:** cmd_id 12 (SetHoldForce) controls motor holding torque when idle. It exists in the INDI reference driver; this service does not implement it.

Responses are JSON objects terminated by `}` (no newline). Commands are sent as raw JSON without any terminator.

## ASCOM Focuser Mapping

| ASCOM Property/Method | Implementation |
|------------------------|----------------|
| Absolute | `true` (always) |
| IsMoving | Cached state, detected via position polling |
| MaxIncrement | From config `max_step` |
| MaxStep | From config `max_step` |
| Position | Cached from polling (checked i64 → i32 conversion; a position beyond the i32 range is an error, never wrapped) |
| StepSize | NOT_IMPLEMENTED |
| TempComp | `false` (not supported) |
| TempCompAvailable | `false` |
| Temperature | Outer temperature from polling |
| Halt | Sends Abort command (cmd 3) |
| Move | Validates 0..max_step, sends AbsoluteMove (cmd 6) |

## Configuration

```json
{
  "serial": {
    "port": "/dev/ttyACM0",
    "baud_rate": 9600,
    "polling_interval": "1s",
    "timeout": "2s"
  },
  "server": {
    "port": 11113,
    "bind_address": "0.0.0.0",
    "auth": {
      "username": "observatory",
      "password_hash": "$argon2id$v=19$m=19456,t=2,p=1$..."
    }
  },
  "focuser": {
    "name": "QHY Q-Focuser",
    "unique_id": "",
    "description": "QHY Q-Focuser (EAF) Stepper Motor Controller",
    "enabled": true,
    "max_step": 64000,
    "speed": 0,
    "reverse": false
  }
}
```

`unique_id` is optional and may be omitted or left empty: the service mints
a UUIDv4 on first run and persists it (see [Device identity
(UniqueID)](#device-identity-uniqueid) below).

The `server` block is the shared `AlpacaServerConfig` from
`crates/rusty-photon-server-config`: `port`, `bind_address`
(default `0.0.0.0`), optional `discovery_port`, and optional `tls`/`auth`.
Absent `tls`/`auth` means plain, unauthenticated HTTP.

Every block (`Config` and each nested config struct) rejects unknown keys at
deserialize (`deny_unknown_fields`), so a typo or a key removed by a schema
change fails loudly at load instead of being silently ignored.

### Device identity (UniqueID)

The focuser's ASCOM `UniqueID` is **minted on first run** rather than shipped
as a hardcoded literal. On startup the service resolves the config path (the
`--config` path if given, otherwise the platform default — e.g.
`~/.config/rusty-photon/qhy-focuser.json` on Linux,
`%PROGRAMDATA%\rusty-photon\qhy-focuser.json` on Windows) via
`rusty_photon_config::resolve_and_init` — the shared bootstrap, called with
the identity pointer `/focuser/unique_id`. That bootstrap:

- mints a spec-compliant UUIDv4 for the `unique_id` if it is absent, empty, or
  not a string, and **never overwrites** an id that already holds a non-empty
  value (so the identity is stable across restarts);
- persists the result atomically, operating on the on-disk file only — a
  transient `--port` / `--server-port` override is never baked into the file;
- **writes the config file if it is absent**, scaffolding it from the defaults
  before minting the id. First run therefore creates the config file at the
  resolved path when none exists;
- fills in a `focuser` section the file leaves out, copying it from the
  defaults so it arrives with its `name` and `description`;
- writes the file **only when the result loads**: a file the driver would refuse
  (an unknown key, a section missing a required field) is left byte for byte as
  it was, and the start fails with
  `config file <path> is valid JSON but not a valid configuration: <detail>`
  (see [docs/crates/rusty-photon-config.md](../crates/rusty-photon-config.md)).

Because the id is durable once written, set an explicit `unique_id` in the
config only when you need to pin a known value (e.g. migrating an existing
installation); otherwise leave it empty and let the service generate one.

### CLI Arguments

| Argument | Description |
|----------|-------------|
| `-c, --config` | Path to configuration file |
| `--port` | Serial port path (overrides config) |
| `--server-port` | Server port (overrides config) |
| `-l, --log-level` | Log level: trace, debug, info, warn, error |
| `--service` | Hidden: run as a Windows service (passed by the Windows service control manager; no-op on other platforms) |

`qhy-focuser doctor [--config <file>] [--json]` diagnoses this service's own
config read-only without starting it — see
[doctor.md §Per-service doctors](doctor.md). Top-level flags cannot be
combined with the subcommand (the mixed form would silently ignore them).

### Setup pages

The driver configures itself through the HTML pages the Alpaca Management
API defines, served by the driver itself behind its own TLS and Basic Auth:

| Path | Holds |
|------|-------|
| `/setup` | The server page: the `serial` section, the `server` section (port, bind address, discovery port; `tls` is file-only), the **Security** section (username, password, repeat → `server.auth`), and the device list linking to each device's page. |
| `/setup/v1/focuser/0/setup` | The device page: the `focuser` section alone — name, description, `enabled`, `max_step`, `speed`, `reverse`, and `unique_id` under a collapsed Identity disclosure. |

Both answer `GET` with the form and `POST` with the save. The pages are
rendered and saved by the shared
[`rusty-photon-setup`](../crates/rusty-photon-setup.md) crate, which
[`dsd-fp2.md`](dsd-fp2.md) "Setup Pages" describes in full (what a page
shows, the save, the in-process reload); this driver supplies only its
config type, its validation and normalization, which section each device
edits (`device_sections` in `setup.rs`), its one secret
(`server.auth.password_hash`), and which fields its command-line flags pin
(`serial.port` by `--port`, `server.port` by `--server-port`). A pinned
field shows the running value, disabled, and a save never persists it. A
save of one page never alters another page's section. The pages work
whether or not the device is `Connected`.

The driver has no custom Actions: `SupportedActions` is empty and every
`Action` answers `ACTION_NOT_IMPLEMENTED`.

#### Validation rules

| Field | Rule |
|-------|------|
| `serial.port` | non-empty (trimmed by `normalize`) |
| `serial.baud_rate` | `> 0` |
| `serial.polling_interval` | `> 0` |
| `serial.timeout` | `> 0` |
| `focuser.max_step` | `> 0` |
| `focuser.unique_id` | non-empty (the device's stable ASCOM `UniqueID`) |
| `server.auth` | a username needs a password, submitted or already stored; the repeat must match |

A save that changes a field persists atomically and fires the in-process
reload (`main.rs` runs under
`ServiceRunner::with_reload().run_with_reload(...)`): the loop tears the old
server down — draining HTTP and releasing the serial port — and rebuilds from the
freshly-persisted file, rebinding the same port.

## Module Structure

| Module | Description |
|--------|-------------|
| `codec.rs` | `QhyCodec` (frame ↔ typed response) + error mapping |
| `config.rs` | Configuration types, loading, `CliOverrides`, `load_effective_config` |
| `error.rs` | Error types with ASCOM error mapping |
| `focuser_device.rs` | ASCOM Device + Focuser trait implementation; the device's setup page (`setup_request`) |
| `lib.rs` | Module declarations, ServerBuilder (config source + reload signal) |
| `main.rs` | CLI entry point; `run_with_reload` loop owned by `rusty-photon-service-lifecycle::ServiceRunner` |
| `manager.rs` | `FocuserManager` + handshake / poll-loop hooks |
| `mock.rs` | Mock transport (feature-gated for binaries; always on under `cfg(test)`) |
| `protocol.rs` | JSON command serialization + response parsers |
| `serial.rs` | `QhyTransportFactory` over the shared `open_serial_port` |
| `setup.rs` | `ConfigurableDriver` impl behind the setup pages: validation, the secret, the focuser's `device_sections` |

## Testing

- **Unit tests**: Protocol serialization, config, `setup` validation, error
  types, response parsing, codec encode/decode/matches, manager behaviour
  through the mock transport factory (in `src/` as `#[cfg(test)]` modules).
  Race / refcount / rollback / while-open lifecycle invariants are tested
  once for everyone in `rusty-photon-shared-transport`'s own integration
  test suite — they are not duplicated here.
- **BDD tests** (cucumber-rs): Device connection lifecycle (a Q-Focuser
  unpowered at start included), metadata, readings, movement control,
  background polling, setup pages, auth, and TLS — all driving the
  spawned `--features mock` binary
- **Server tests**: Server startup with mock feature (`test_lib.rs`,
  feature-gated)
- **ConformU**: ASCOM Alpaca compliance testing (requires ConformU
  installation)

```bash
# Run all tests
bazel test //services/qhy-focuser/...

# Run BDD tests specifically
bazel test --test_tag_filters=bdd //services/qhy-focuser/...

# Run server tests (mock-feature server startup)
bazel test //services/qhy-focuser:test_lib

# Run ConformU compliance tests
bazel test //services/qhy-focuser:conformu_integration

# Run in mock mode
cargo run -p qhy-focuser --features mock
```

## Connection Lifecycle

1. ASCOM client calls `set_connected(true)`. The device first calls
   `FocuserManager::ensure_serving()`, the shared crate's
   `start_at_connect`
   ([The device side](../crates/rusty-photon-shared-transport.md#the-device-side)):
   on a transport no start has published (the start at service start
   failed) it runs the start again, serialised with any other connect's.
   Once the Q-Focuser is present the transport serves as though the boot
   start had succeeded, reconnect supervisor included; while it stays
   away the connect answers `NOT_CONNECTED` naming the port and the
   cause, and the next connect tries again. A transport that has started
   is never started again by a connect: while it reconnects to a focuser
   that has gone, the connect is refused with `NOT_CONNECTED` naming the
   port, so a connect that succeeds reads back as connected; a device
   that holds a session keeps it, and reads connected again once the
   focuser answers.
2. The device acquires a `Session<QhyCodec>` from `SharedTransport`,
   which is a refcount bump. The serial port was opened via
   `QhyTransportFactory`, handshaken and given its `while_open` poll
   task at service start — `ServerBuilder::build()` calls
   `FocuserManager::start()` before binding — or by the connect of
   step 1, and stays open until shutdown.
3. Handshake, at service start, at a connect that runs the start, and
   on every reconnect: GetVersion →
   SetSpeed → GetPosition → ReadTemperature, all issued through the
   handshake's `Connection` (`request_timed` for the two readings it
   dates) so they take the same
   [command lock](../crates/rusty-photon-shared-transport.md#the-command-lock)
   as steady-state commands.
4. Background polling refreshes position + temperature at the configured
   interval.
5. Move detection: polling compares position to target and clears
   `is_moving` when reached (`is_moving` also force-refreshes position
   on the device's session so the ASCOM property doesn't have to wait
   up to one polling interval). The position that ends a move is one
   read after the device answered that move. Requests take turns on the
   wire, but each reader stores its position after its turn, so a
   position read before a move was sent can be stored after it. When
   it equals the new target (a poll's reading held up on a loaded host
   while a client sends the focuser to that very step) it says where
   the focuser was, not that it has arrived: it is stored as the
   position and ends nothing. While a move is sent and not yet
   answered, no position ends it. A move whose client stopped waiting
   before the answer came no longer counts as unanswered, so it cannot
   hold `IsMoving` at true: the next position at its target ends it.
6. On disconnect, the device calls `Session::close().await`. In
   `ServiceLifetime` mode that is a refcount release and the
   last-disconnect hook, which sends nothing — the poll task keeps running
   and the serial port stays open, ready for the next client. Only
   `transport().shutdown()`, at service stop or between the two runs
   of a reload, cancels the poll task and closes the port.

**Failure recovery.** If `factory.open()` or the handshake hook errors
during the start at service start (the port absent or held, a device
that does not answer as a Q-Focuser, a malformed answer or none), the
failure is logged as a warning naming the port and the cause, and the
service binds and serves the focuser as not connected: `Connected`
reads `false`, `Position`, `IsMoving`, `Temperature`, `Move` and `Halt`
answer `NOT_CONNECTED`, and nothing retries in the background until a
client's connect runs the start (step 1). The Q-Focuser may be off
whenever its rig is idle, and a service that exited instead would be
restarted every few seconds until it answered. Once the transport has
started, a transport error puts the
[reconnect supervisor](../crates/rusty-photon-shared-transport.md#reconnect)
into recovery, and it re-attempts open + handshake at the shared
crate's reconnect cadence — the device does not wedge on a transient
failure (unplugged USB during handshake, slow-to-boot firmware, etc.).

**Restart on request.** The service serves `POST /service/v1/restart`
and `GET /service/v1/instance` beside the Alpaca API, behind the same
auth and TLS. A restart request stops the service as a shutdown does: it
closes its devices within 10 s and exits with code 75, which its service
manager restarts it on ([rusty-photon-service-lifecycle § Restart on
request](../crates/rusty-photon-service-lifecycle.md#restart-on-request)).

## References

- **INDI QHY Focuser Driver** (reference implementation used for protocol reverse-engineering): [qhy_focuser.cpp](https://github.com/indilib/indi-3rdparty/blob/master/indi-qhy/qhy_focuser.cpp), [qhy_focuser.h](https://github.com/indilib/indi-3rdparty/blob/master/indi-qhy/qhy_focuser.h)
- **Q-Focuser Product Page**: [qhyccd.com/q-focuser](https://www.qhyccd.com/q-focuser/)

**Note:** The QHYCCD camera SDK functions `SetQHYCCDFocusSetting()` and `QHYCCD_3A_AUTOFOCUS` (control ID 40) are camera-side autofocus features — they control the camera's focus ROI for autofocus algorithms, not the physical Q-Focuser motor. The Q-Focuser is architecturally independent from any QHY camera.
