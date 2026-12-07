# Filemonitor Service Design

## Overview

The filemonitor service implements an ASCOM Alpaca compatible SafetyMonitor device. It monitors a clear text file and determines safety status based on configurable parsing rules.

**Cross-Platform Support:** The service runs natively on Linux, macOS, and Windows with no platform-specific dependencies.

## Implementation Framework

The service uses the `ascom-alpaca` crate [https://crates.io/crates/ascom-alpaca](https://crates.io/crates/ascom-alpaca) which provides:

- `SafetyMonitor` trait with required `async fn is_safe(&self) -> ASCOMResult<bool>` method
- `Device` trait for common ASCOM functionality (device name, unique ID, etc.)
- `Server` struct for ASCOM Alpaca protocol handling
- Auto-discovery mechanism for network clients
- Built on async/await with tokio runtime
- Cross-platform compatibility (Linux, macOS, Windows)

## Configuration

The service uses a JSON configuration file with the following format:

```json
{
  "device": {
    "name": "File Safety Monitor",
    "unique_id": "filemonitor-001",
    "description": "ASCOM Alpaca SafetyMonitor that monitors file content"
  },
  "file": {
    "path": "/path/to/RoofStatusFile.txt",
    "polling_interval": "60s"
  },
  "parsing": {
    "rules": [
      {
        "type": "contains",
        "pattern": "CLOSED",
        "safe": false
      },
      {
        "type": "regex",
        "pattern": "Status:\\s*OPEN\\b",
        "safe": true
      },
      {
        "type": "regex",
        "pattern": "Status:\\s*(SAFE|OK)",
        "safe": true
      }
    ],
    "case_sensitive": false
  },
  "server": {
    "port": 11111,
    "bind_address": "0.0.0.0",
    "auth": {
      "username": "observatory",
      "password_hash": "$argon2id$v=19$m=19456,t=2,p=1$..."
    }
  }
}
```

Configuration sections:

- **device**: ASCOM device metadata (name, unique ID, description)
- **file**: Path to monitor and polling interval (humantime string, e.g. `"60s"`). Twice the interval is how long the content last read stands for the file ([Content that is out of date](#connection-management)). When a read returns, the content it replaces is up to one interval plus that read's time old, so the interval is set longer than the file's slowest read
- **parsing**: Multiple rule types (contains, regex) with safe/unsafe outcomes
- **server**: ASCOM Alpaca server configuration (port, bind address, optional TLS/auth)
- **server.auth**: Optional HTTP Basic Auth credentials (username, Argon2id password_hash).

The `server` block is the shared `AlpacaServerConfig` from
`crates/rusty-photon-server-config`: `port`, `bind_address`
(default `0.0.0.0`), optional `discovery_port`, and optional `tls`/`auth`.
Absent `tls`/`auth` means plain, unauthenticated HTTP.

The parsing rules are evaluated in order, with the first match determining safety status. If no rules match, the device defaults to unsafe (`false`) for safety reasons. The rules above are also the default the service writes on first start. They check for CLOSED first and read a roof open only from `Status:` followed by the whole word `OPEN`, so a roof still opening (`Status: OPENING`), an error such as `could not open COM3`, or a line that also says CLOSED reads unsafe. Rule 3 reads `Status: SAFE` and `Status: OK` safe. With `case_sensitive` false, a `contains` rule compares the lowercased text and a `regex` rule is compiled under `(?i)` (`ParsingConfig::compile_regex`, the one compile behind the evaluation and the rule check below).

Every block (`Config` and each nested config struct — `DeviceConfig`, `FileConfig`, `ParsingConfig`, `ParsingRule`, and the shared `AlpacaServerConfig`) rejects unknown keys at deserialize (`deny_unknown_fields`), so a typo or a key removed by a schema change fails loudly at load instead of being silently ignored.

The load then applies the rules the setup page's save applies (`ConfigFile::check`, the one `FileMonitorDriver::validate` behind both): `device.unique_id` and `file.path` non-empty, `file.polling_interval` greater than zero, and every `regex`-type rule's `pattern` compiling as the evaluation compiles it — under `(?i)` when `case_sensitive` is false, which widens a character class, so a pattern that fits the regex size limit only as written is refused rather than left to never match. A file that breaks one does not start the service, is refused by a reload, and is named by `doctor` with the rule — the same answer the page gives a save of it. The first-start scaffold (`Config::default()`) is held to the same rules before it is written.

## Setup pages

filemonitor configures itself on the two HTML pages the Alpaca Management
API defines, served by the service itself behind its own TLS and Basic
Auth: `/setup` for the whole server and
`/setup/v1/safetymonitor/0/setup` for the device. The pages are the shared
[`rusty-photon-setup`](../crates/rusty-photon-setup.md) crate's — the
render, the save, the cross-site check, the Security section and the
reload wait — and `setup.rs` supplies the driver-specific half
(`ConfigurableDriver for FileMonitorDriver`): its `Config`, validation,
its one secret, and which section the device's page edits. The binary has
no command-line overrides beyond `--config` / `--log-level`, so
`Overrides = ()` and no field is ever pinned. The device's
`SupportedActions` is empty, and any `Action` answers
`ActionNotImplemented`.

A save that changes something reloads the service. `rp` reads a
monitor it cannot read as unsafe, and its unsafe transition cancels
in-flight sky work, aborts the exposures that need the sky, stops
guiding, **parks the mount** and closes the covers, whatever is
running. So the reload
keeps its clients: it keeps their connections, and reconnects its
rebuilt device when the old one was connected. A read made during the
reload is answered, with the old configuration's reading until the
rebuilt server is ready and the new one's after
([setup crate § A reload that keeps its clients](../crates/rusty-photon-setup.md#a-reload-that-keeps-its-clients)).
Only a monitor that then reads unsafe, or that `rp` can no longer read,
sets off the transition. A new `file.path` that does not exist does that,
and so does a changed address, credential or `unique_id` that `rp`'s
roster entry does not match.

| Page | Section | Fields |
|------|---------|--------|
| `/setup` | `file` | `path`, `polling_interval` (a humantime string, shown as humantime spells it: the file's `60s` as `1m`) |
| | `parsing` | `case_sensitive`; the `rules` list is named as edited in the configuration file — a list of objects is not a form control |
| | `server` | `port`, `bind_address`, `discovery_port`; `tls` is named as file-only (doctor writes it); `auth` is the Security section |
| `/setup/v1/safetymonitor/0/setup` | `device` | `name`, `description`, and `unique_id` under the Identity disclosure |

- **Secret:** `/server/auth/password_hash` — edited through the Security
  section, never shown.
- **Validation** on every save, of the whole file as the save would leave
  it: `device.unique_id` and `file.path` must be non-empty,
  `file.polling_interval` must be greater than zero, and every
  `regex`-type parsing rule's `pattern` must compile as the evaluation
  compiles it (under `(?i)` when `case_sensitive` is false) — a bad
  pattern otherwise fails silently as a non-match at evaluation time (see
  [Operation](#operation)). These are the load's rules too (above), so a
  file the page would refuse never starts the service. The rules are
  edited in the file, so a rule that does not compile, put into a running
  service's file by hand, refuses every save, named by its index above the
  form (`parsing.rules.0.pattern`), until the file is fixed by hand.

A save that changes a field persists atomically, answers that the service
is reloading, and fires the in-process reload after the response has
flushed: `main.rs` runs under
`ServiceRunner::with_reload().run_with_reload(...)`, whose loop
(`run_server_loop`) rebuilds the server from the freshly-persisted file.
A reload that keeps the address and `server.tls` does not stop the
server. The loop builds the new server, connects its device when the old
one was connected, and makes its router the one every connection answers
with. A connection looks its router up for each request, so a client's
next request reaches the rebuilt server and the new configuration, never
the old server's in-memory state. The old device stays connected until
the requests the old router took are answered, and is then disconnected.
A changed address or `server.tls` stops the accepting: the old
connections close once their in-flight requests are answered, and the
loop accepts again, on the same listener when only `server.tls` changed.
On shutdown the loop closes the listener and waits for every connection
to finish. A save that changes nothing says so and fires no reload.

## Operation

The service parses the monitored file according to the configured rules, yielding either:

- `true` - Safe condition
- `false` - Unsafe condition or any errors/unresolvable conflicts

The `is_safe()` method contains the core file monitoring and parsing logic, called by ASCOM clients. When the device is not connected, it returns a `NotConnected` error, aligning with the ASCOM spec so clients can distinguish "genuinely unsafe" from "device not connected."

### Connection Management

The `set_connected()` method controls the monitoring behavior:

- **When set to `true`**:
  - Immediately reloads the monitored file to get current content
  - Initiates background polling according to the configured `polling_interval` (humantime string, e.g. `"60s"`); the first poll comes one interval after this read
  - Caches file content for use by `is_safe()` calls
  - Returns error if file cannot be read

- **When set to `false`**:
  - Stops the background polling task
  - `is_safe()` returns a `NotConnected` error when called

A reload keeps the device connected for its clients: when it was
connected, the rebuilt device is connected before the rebuilt server
serves, which re-reads the file as above
([Setup pages](#setup-pages)).

The polling runs in a background task that periodically reads the file and updates the cached content, so `is_safe()` answers from the content last read and never waits on file I/O.

**A read that stalls.** Every read of the file, the poll's and the
connect's, runs on tokio's blocking pool, not on a runtime worker. A
file on a network share can take seconds to read while the share
reconnects, and a runtime worker blocked in that read would hold up the
requests the server answers meanwhile: a client's `is_safe()` would get
no answer, and a client such as `rp` treats a safety monitor it cannot
read as unsafe. So while a poll's read is outstanding, `is_safe()`
answers at once from the content last read, and every other request is
answered as usual. A connect waits for its own read, and the device
reads disconnected until that read has returned.

**Content that is out of date.** The content last read stands for the
file for twice `polling_interval` after the read that returned it
returned. Older content, from a poll's read that has not returned or
from polls whose reads fail, no longer says what the file says, and
`is_safe()` answers `false` (unsafe) until a read returns again. A share
that reconnects within a poll's interval leaves the monitor reading as
the file does; a share that stays out longer, or a file that can no
longer be read, reads unsafe, as a safety monitor nobody can read is
unsafe to its clients.

**Restart on request.** The service serves `POST /service/v1/restart`
and `GET /service/v1/instance` beside the Alpaca API, behind the same
auth and TLS. A restart request stops the service as a shutdown does: it
closes its devices within 10 s and exits with code 75, which its service
manager restarts it on ([rusty-photon-service-lifecycle § Restart on
request](../crates/rusty-photon-service-lifecycle.md#restart-on-request)).

## Architecture

```mermaid
graph TD;
    A[ASCOM Client] --> B[ASCOM Alpaca Server];
    B --> C[FileMonitorDevice];
    C --> D[File Parser];
    D --> E[Monitored File];
    
    C --> F[Connection State];
    C --> G[Cached Content];
    C --> H[Background Polling Task];
    H --> E;
    H --> G;
    
    I[is_safe called] --> J{Connected?};
    J -->|No| K[Return NotConnected error];
    J -->|Yes| L{Cached Content?};
    L -->|Yes| P{Read longer ago than twice polling_interval?};
    P -->|No| M[Evaluate Safety Rules];
    P -->|Yes| Q[Return false unsafe];
    L -->|No| N[Return false unsafe];
    M --> O[Return Safe/Unsafe];
```

## Implementation Components

1. **FileMonitorDevice**: Struct implementing `Device` and `SafetyMonitor` traits
2. **Configuration**: JSON-based config for file path, parsing rules, and device metadata
3. **File Parser**: Logic to read and parse monitored file according to rules
4. **ASCOM Server**: Uses `ascom-alpaca::Server` to expose device over network

## Example

An example monitored file `RoofStatusFile.txt` might contain:

```
???2025-12-15 01:20:13AM Roof Status: CLOSED
```

This would cause the safety monitor to evaluate to `false` (unsafe), as the roof is closed and the telescope might be in danger of colliding with the roof.

## Cross-Platform Support

The filemonitor service is designed to run natively on multiple platforms:

### Supported Platforms
- **Linux** (x86_64, ARM64) - Primary development platform; `.deb` and `.rpm` for both
- **macOS** (Apple Silicon) - the Homebrew formula's arm64 build
- **Windows** (x86_64) - the suite `.msi`, which is x64 only

### Platform-Specific Considerations

#### File Paths
The service uses Rust's `PathBuf` for cross-platform path handling:
- **Linux/macOS**: `/home/user/observatory/RoofStatusFile.txt`
- **Windows**: `C:\Observatory\RoofStatusFile.txt` or `\\server\share\RoofStatusFile.txt`

#### Network Binding
- All platforms bind to `0.0.0.0` (all interfaces) by default; configurable via `server.bind_address`
- IPv6 dual-stack support available on all platforms
- Windows Firewall may require configuration for network access

#### File Monitoring
- Reads the file with `tokio::fs::read_to_string`, the standard read run on tokio's blocking pool ([A read that stalls](#connection-management))
- Polling-based approach works consistently across all platforms
- No platform-specific file watching dependencies

### Installation

#### Linux (Debian/Ubuntu) — `.deb` package
```bash
sudo apt-get install ./rusty-photon-filemonitor_*.deb
```

`apt-get install ./<file>`, not `dpkg -i`, so that the package's runtime
dependencies resolve. This installs the binary to `/usr/bin/rusty-photon-filemonitor`, enables and
starts the `rusty-photon-filemonitor` systemd unit, and creates the shared
`rusty-photon` system user. The package
ships **no config file**: the service self-creates its config with defaults
on first start at `/var/lib/rusty-photon/.config/rusty-photon/filemonitor.json`
(also reachable via the `/etc/rusty-photon` symlink). Edit it to point at
your monitored file, then `systemctl reload rusty-photon-filemonitor`.
Upgrades never touch the config; package purge removes it.

#### Linux (Fedora/RHEL) — `.rpm` package
```bash
sudo dnf install ./rusty-photon-filemonitor-*.rpm
sudo systemctl start rusty-photon-filemonitor
```

Same layout and config behavior as the `.deb` package, with two
differences: the rpm enables the unit without starting it (the Fedora
convention), hence the `systemctl start`; and rpm has no purge, so erasing
the package keeps the config, which you delete by hand to clean up. The
signed apt and dnf repositories, upgrades and downgrades are in
[docs/packaging.md](../packaging.md).

#### macOS — Homebrew
```bash
brew tap rusty-photon/rusty-photon
brew install rusty-photon-filemonitor
brew services start rusty-photon-filemonitor   # nothing runs until started
```

The formula's `service do` block makes it a launchd service; see
[docs/packaging-macos.md](../packaging-macos.md).

#### Windows — suite `.msi` installer
filemonitor ships as a feature of the family-wide
`rusty-photon-<version>-x64.msi` — select it under **Drivers** in
the installer UI, or silently with
`msiexec /qn /i rusty-photon-<version>-x64.msi ADDLOCAL=Core,Filemonitor`.
It installs as the auto-start Windows service `rusty-photon-filemonitor`
with crash-restart failure actions and a firewall exception on its port.
See [docs/packaging-windows.md](../packaging-windows.md).

#### From source (all platforms)
```bash
cargo build --release -p filemonitor
./target/release/filemonitor -c config.json   # Linux/macOS
.\target\release\filemonitor.exe -c config.json  # Windows
```

### Service Integration

#### Linux (systemd)
A hardened systemd unit is provided at `pkg/rusty-photon-filemonitor.service`
(the network-only service class). The `.deb` package enables and
starts the unit on install; the `.rpm` package enables it, and it starts at
the next boot or with `systemctl start`. Manual setup:

```bash
sudo cp pkg/rusty-photon-filemonitor.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now rusty-photon-filemonitor
```

The service runs as the shared `rusty-photon` system user, created
automatically during package installation.

#### macOS / Windows
**Runtime support:** The filemonitor binary accepts a hidden `--service`
flag and, when invoked with it under the Windows Service Control Manager,
dispatches via the shared `rusty-photon-service-lifecycle` crate (see
[`docs/crates/rusty-photon-service-lifecycle.md`](../crates/rusty-photon-service-lifecycle.md)).
SCM `Stop` is translated to graceful shutdown; `ParamChange` is translated
to a reload signal that re-reads the config file without restarting the
process. SIGHUP on Unix triggers the same reload path. In SCM mode logs go
to a rolling file `%PROGRAMDATA%\rusty-photon\logs\filemonitor.<date>.log`
(daily rotation, 14 files retained) instead of the dead stderr handle;
console mode logs to stderr unchanged.

**Installer-side registration:** On Windows the suite MSI registers the
`rusty-photon-filemonitor` service (LocalSystem, auto-start, restart-on-
failure actions) — see [docs/packaging-windows.md](../packaging-windows.md).
On macOS the Homebrew formula's `service do` block makes it a launchd
service, which `brew services start rusty-photon-filemonitor` registers,
and launchd respawns it if it exits — see
[docs/packaging-macos.md](../packaging-macos.md).

### Monorepo Structure

The filemonitor service is located in `services/filemonitor/` within the rusty-photon monorepo.

#### Building
```bash
# From repository root
cargo build --release -p filemonitor
```

#### Running
```bash
# From repository root
./target/release/filemonitor -c config.json
```

`filemonitor doctor [--config <file>] [--json]` diagnoses this service's own
config read-only without starting it — see
[doctor.md §Per-service doctors](doctor.md). Top-level flags cannot be
combined with the subcommand (the mixed form would silently ignore them).
