# UPBv2 Driver

ASCOM Alpaca Switch and ObservingConditions driver for the Pegasus Astro
Ultimate Powerbox v2 (UPBv2).

## Overview

The UPBv2 is a 12 V power and USB distribution box with environmental
sensors and an onboard stepper driver. This service exposes it as an ASCOM
Alpaca **Switch** device (four 12 V outputs, three dew channels, six USB
ports, one variable-voltage output, plus per-channel current and
overcurrent telemetry) and an **ObservingConditions** device (temperature,
humidity, dewpoint).

It is a **separate service from [`ppba-driver`](ppba-driver.md)**, not a
second mode of it. The two devices share a vendor and a serial framing but
not a command language: `P3:`/`P4:` set *dew heaters* on the PPBA and *12 V
output ports* on the UPBv2, and `PS` means *power statistics* on the PPBA
but *boot power state* on the UPBv2 (statistics moved to `PC`). A shared
command enum would let a mis-identified unit energise a 12 V rail while the
driver believed it was setting a heater duty cycle — a tenet 2 hazard. The
reuse that matters is already factored out at crate level
(`rusty-photon-shared-transport`, `-server-config`, `-config`, `-driver`,
`-service-lifecycle`, `-tls`, `rp-auth`, `-i18n`, `-doctor-checks`).

A second, independent reason the models cannot share one binary: the
exposed ASCOM device set is fixed when `ServerBuilder::build()` registers
devices from `config.<device>.enabled`, *before* any handshake. A combined
binary could not detect the model and register the right device set; it
would need an operator-declared `"model"` key, at which point one binary
buys nothing over two.

## Device identity

| Property | Value |
|----------|-------|
| USB | FTDI `0403:6015` |
| USB product descriptor | `UPBv2 revA` |
| Serial settings | 9600 baud, 8N1, `\n`-terminated |
| Firmware baseline | >= 2.4 (Feb 2021) |

`0403:6015` is FTDI's generic bridge chip, shared with other Pegasus Astro
serial devices on the fleet, so VID:PID identifies the *family*, and the
configured port path (or the `by-id` / FTDI serial string) identifies the
*unit*. `pkg/doctor.toml` carries `usb_model = "UPBv2"` on that
understanding: doctor matches it as a substring of the descriptor this box
publishes on the bus (sysfs `product` on Linux,
`DEVPKEY_Device_BusReportedDeviceDesc` on Windows).
[doctor](doctor.md#the-derived-catalog) carries the descriptor table for
every service that declares a model; each driver document states its own.

The descriptor is **not** the handshake reply. `UPB2_OK` is what `P#` answers
over the serial link: the driver reads it as payload on an open port, and it
is never published as the product string this box declares while enumerating,
which is `UPBv2 revA`. A `usb_model` copied from the protocol table rather
than read off a bus is a value no descriptor can ever match, and doctor's
only way to say so is to report a plugged-in, powered, actively driven box as
missing.

## Device Protocol

### Commands the driver uses

| Command | Description | Response |
|---------|-------------|----------|
| `P#` | Ping / status check | `UPB2_OK` |
| `PV` | Firmware version | `n.n` |
| `PA` | Full status and sensor readings | 21 colon-separated tokens (below) |
| `PC` | Power consumption counters | `avgAmps:ampHours:wattHours:uptime_ms` |
| `PS` | Boot power state + variable-voltage setting | `PS:bbbb:nn` documented; `PS:110:6` on the wire — see below |
| `P1:b` … `P4:b` | 12 V output 1-4 on/off | `Pn:b` |
| `P5:nnn` … `P7:nnn` | Dew channel A/B/C PWM duty, 0-255 | `Pn:nnn` |
| `P8:nn` | Variable output voltage, 3-12 V | `P8:nn` |
| `U1:b` … `U6:b` | USB port 1-6 on/off (1-4 USB3, 5-6 USB2) | `Un:b` |

`PS` is read for one field only — the variable-voltage setpoint, which `PA`
does not report. Its boot-state field is parsed and discarded.

### Commands the driver deliberately does not send

These stay with the Pegasus Astro desktop software. Excluding them is a
scope decision, not an oversight; each has a reason to stay out.

| Command | Why excluded |
|---------|--------------|
| `PE:bbbb` | Sets the power-on-boot state. Out of scope. |
| `US:bbbbbb` | Sets the USB-on-boot state. Out of scope. |
| `PD:b` | Sets auto-dew. Out of scope as a *write*; the state is still **read** from `PA` (see [Auto-dew interaction](#auto-dew-interaction)). |
| `DA` | Reports auto-dew aggressiveness — only meaningful alongside the `PD:` write path. |
| `PL:b` | LED indicator. The vendor command table warns that on PCB revision C and later the LED signal pin doubles as the stepper driver's sleep line: **`PL:0` puts the motor to sleep.** Never sent. |
| `PZ:b` | Master on/off for all four outputs plus dew heaters. A single ASCOM switch whose write silently changes seven other switches' states is a non-orthogonal table; the individual switches cover the same ground. *Open item — see below.* |
| `PF` | Reboots the device. |
| `PI`, `PR` | I²C reset and connected-device list. `PR` is diagnostically interesting (it names the environmental sensor as `DHT` or `HDC` and reports whether an external motor controller is present) but is not switch state. Candidate for a handshake-time `debug!` only. |
| `SC:`, `SS:`, `SR:`, `SB:`, `SJ:` | Stepper configuration (sync position, max speed, reverse, backlash, acceleration). All EEPROM-stored, none maps to a standard ASCOM Focuser property. Same rationale: Pegasus software owns them. |
| `XS:*` | External motor controller pass-through. No such hardware in the fleet. |

### `PA` response layout

Captured from rig2's unit rather than copied from the vendor table:

```
UPB2:12.7:0.0:0:40.9:32:20.9:0010:110001:0:0:0:0:0:0:0:0:0:0:0000000:1
```

| # | Field | Notes |
|---|-------|-------|
| 0 | prefix | `UPB2:` on the wire. The vendor table's example line says `UPB:` and its own field legend says `UPB2:`; the parser accepts both. |
| 1 | voltage | Volts, decimal |
| 2 | current | Amps, decimal — total draw |
| 3 | power | Watts, integer |
| 4 | temperature | °C, decimal |
| 5 | humidity | % RH, decimal |
| 6 | dewpoint | °C, decimal |
| 7 | port status | 4 chars, one per 12 V output |
| 8 | usb status | 6 chars, one per USB port |
| 9-11 | dew1-3 duty | 0-255 |
| 12-15 | port 1-4 current | raw; **÷ 480** for Amps |
| 16-17 | dew A/B current | raw; **÷ 480** for Amps |
| 18 | dew C current | raw; **÷ 700** for Amps (different MOSFET) |
| 19 | overcurrent | 7 chars: outputs 1-4 then dew A-C; `1` = tripped |
| 20 | auto-dew mask | 0-7, see below |

The scaling divisors live in the parser, so the switch table and the ASCOM
surface only ever see Amps.

Because `PA` reports the USB port states directly, this driver needs **no
shadow state** for them — unlike `ppba-driver`, whose `PA` omits the USB hub
and which therefore tracks it locally after every write.

## ASCOM device set

| Device | Status |
|--------|--------|
| Switch | MVP |
| ObservingConditions | MVP |
| Focuser | **Deferred** — see below |

Bundling Switch and ObservingConditions into one service is correct under
[ADR-014](../decisions/014-zwo-per-device-services-and-link-features.md)'s
"one service per independently usable device, bundled only when the hardware
forces it": there is one serial port and one command stream, and the sensors
are reachable only through the powerbox.

### Why the Focuser is deferred

The UPBv2 has an onboard stepper driver (`SA`, `SP`, `SM:`, `SG:`, `SH`,
`SI`, `ST`) that maps cleanly onto an absolute ASCOM Focuser with a
temperature probe and no onboard temperature compensation. It is deferred
from the MVP for one reason: **there is no motor on the UPBv2 in the fleet
to validate against.** rig2's focuser is an Optec FocusLynx on its own
serial port, exposed through the Optec Alpaca driver. A device path is
never shipped on mock evidence alone: a mock written from the vendor table
agrees with the driver on everything the table gets wrong, as the `PS`
field under [What the wire actually does](#what-the-wire-actually-does)
shows.

The Focuser belongs in *this* service (same serial port, same command
stream), config-gated `focuser.enabled` defaulting to `false`, with `SA`
joining the poll loop only when enabled.

## Switch mapping

**MaxSwitch = 39.** Ids are contiguous from zero and stable; the enum
variant order is not the id (`SwitchId::info().id` is), matching
`ppba-driver`'s convention.

### Writable (CanWrite = true)

| Id | Name | Command | Min | Max | Step |
|----|------|---------|-----|-----|------|
| 0-3 | 12V Output 1-4 | `P1:b`-`P4:b` | 0 | 1 | 1 |
| 4-6 | Dew Heater A/B/C | `P5:nnn`-`P7:nnn` | 0 | 255 | 1 |
| 7 | Variable Output Voltage | `P8:nn` | 3 | 12 | 1 |
| 8-13 | USB Port 1-6 | `U1:b`-`U6:b` | 0 | 1 | 1 |

Switch 7 is the one write that persists to EEPROM. It is never written
speculatively — only on an explicit `SetSwitchValue`.

Dew heaters 4-6 are dynamically read-only while their channel is under
auto-dew control; see below.

### Read-only (CanWrite = false)

| Id | Name | Source | Min | Max | Step |
|----|------|--------|-----|-----|------|
| 14 | Input Voltage | `PA[1]` | 0 | 15 | 0.1 |
| 15 | Total Current | `PA[2]` | 0 | 25 | 0.01 |
| 16 | Power Draw | `PA[3]` | 0 | 300 | 1 |
| 17 | Temperature | `PA[4]` | -40 | 60 | 0.1 |
| 18 | Humidity | `PA[5]` | 0 | 100 | 1 |
| 19 | Dewpoint | `PA[6]` | -40 | 60 | 0.1 |
| 20-23 | Output 1-4 Current | `PA[12..15] / 480` | 0 | 10 | 0.01 |
| 24-25 | Dew A/B Current | `PA[16..17] / 480` | 0 | 5 | 0.01 |
| 26 | Dew C Current | `PA[18] / 700` | 0 | 5 | 0.01 |
| 27-30 | Output 1-4 Overcurrent | `PA[19]` chars 0-3 | 0 | 1 | 1 |
| 31-33 | Dew A/B/C Overcurrent | `PA[19]` chars 4-6 | 0 | 1 | 1 |
| 34 | Auto-Dew Channels | `PA[20]` | 0 | 7 | 1 |
| 35 | Average Current | `PC[0]` | 0 | 25 | 0.01 |
| 36 | Amp Hours | `PC[1]` | 0 | 9999 | 0.01 |
| 37 | Watt Hours | `PC[2]` | 0 | 99999 | 0.1 |
| 38 | Uptime | `PC[3]`, ms → hours | 0 | 99999 | 0.01 |

The overcurrent flags are exposed individually rather than as one aggregate
warning: when a rail trips at 2 a.m. the useful fact is *which* one. The
device shuts the affected port down on its own when it trips.

### Operator labels

A port number is what the box knows; what is plugged into it is what the
operator knows. `switch.labels` carries that fact across: it replaces the
built-in name of any switch that corresponds to a connector. An absent or
empty block leaves every name exactly as the tables above list them.

```json
"switch": {
  "name": "Pegasus UPBv2 Switch",
  "labels": {
    "12V Output 1": "QHY600",
    "12V Output 2": "Flat Panel",
    "12V Output 4": "Focuser",
    "USB Port 5": "COM3 Focuser"
  }
}
```

Two things to know about the shape:

- **Keys are built-in names, not ids.** `"12V Output 1"`, not `"0"`. The file
  is then readable without the id table open, and a key naming no labellable
  switch is rejected — which is what makes a typo loud instead of silently
  inert.
- **A label follows its port's telemetry.** Labelling `12V Output 1` as
  `QHY600` also renames that port's current reading (id 20) and its
  overcurrent flag (id 27). The switch table already argues that the useful
  fact when a rail trips at 2 a.m. is *which* rail; a port number is not that
  fact, and a label that stopped at id 0 would leave the alarm row still
  speaking in port numbers.

Three rules, all enforced when the config is **deserialized** rather than by a
separate validation pass, so a bad map fails at startup — and fails a
reload — with the offending entry named:

1. **Only ids 0-13 may be labelled**: the four 12 V outputs, the three dew
   channels, the variable output and the six USB ports. Those are the
   switches an operator plugs equipment into. The read-only rows are
   physical quantities and keep their names — a client that saw `Humidity`
   renamed would have no way to know what it was reading.
2. **A label needs non-whitespace content.** Removing the entry is how a
   switch goes back to its built-in name. `""` or a run of spaces is
   *rejected* rather than quietly meaning the same thing, so a half-finished
   edit fails loudly instead of passing for a deliberate reset.
3. **The 39 names stay unique.** ASCOM clients key on the name, so a label
   that collides — with another label, or with the built-in name of a switch
   left unlabelled — is rejected.

`GetSwitchDescription` is untouched. The description already names the
physical port, so the port stays identifiable after the name is replaced:

| Id | `GetSwitchName` | `GetSwitchDescription` |
|----|-----------------|------------------------|
| 0 | `QHY600` | Switches the 12V output on port 1 |
| 20 | `QHY600 Current` | Current draw of this 12V output in Amps |
| 27 | `QHY600 Overcurrent` | Overcurrent or short-circuit flag for this 12V output. The device shuts the port down when it trips |

Labels are a map, which the setup pages cannot edit: the switch's page
names `switch.labels` as edited in the configuration file, and a save leaves
the map as the file has it. Edit the file and reload the service (`SIGHUP`,
or SCM `ParamChange` on Windows), and it comes up on the new names.
`SetSwitchName` stays `NOT_IMPLEMENTED`:
a name written over the wire would not survive a restart, and the config file
is the one place the mapping is recorded.

Pegasus Unity keeps the operator's own labels in its private SQLite database
(`%APPDATA%\PegasusAstroUnityPlatform\Production\Server\DB.sqlite`, table
`KeyValueStorage`, keys `PowerHubControl.btne_<n>` for the 12 V outputs and
`USBHubControl.btne_<n>` for the USB ports). This driver deliberately does
not read it: another vendor's private storage, Windows-only, and a schema
this project does not control. Copy the labels across once.

The label map itself is `SwitchLabels` from
`crates/rusty-photon-server-config`, shared with
[`ppba-driver`](ppba-driver.md#operator-labels) — the two configs stay
parallel because they are the same type, parameterised by each driver's own
switch table.

## Auto-dew interaction

Auto-dew is **readable but not settable** by this driver. `PA[20]` carries a
channel mask the driver reads every poll; `PD:` is never sent.

| Mask | Channels under auto-dew control |
|------|--------------------------------|
| 0 | none |
| 1 | A, B, C |
| 2 | A |
| 3 | B |
| 4 | C |
| 5 | A, B |
| 6 | A, C |
| 7 | B, C |

`CanWrite` for dew switches 4-6 is computed **per channel** from that mask:
a channel the device is driving reports `CanWrite = false`, and a write to
it fails `NOT_IMPLEMENTED` with a message naming the Pegasus software as
the place to turn auto-dew off. `NOT_IMPLEMENTED` rather than the more
descriptive `INVALID_OPERATION` because ASCOM couples the two: a switch
reporting `CanWrite = false` must raise `MethodNotImplemented` from
`SetSwitch` / `SetSwitchValue`, and ConformU checks that pairing. This is
strictly better than
`ppba-driver`'s all-or-nothing gate, and it costs nothing — the field is in
a reply the driver already parses.

The same value is surfaced as read-only switch 34 so a client can *explain*
a false `CanWrite` rather than just observe it.

**ConformU consequence:** as with the PPBA, ConformU passes in either
auto-dew state. A channel under auto-dew control is found read-only and its
`SetSwitch` / `SetSwitchValue` are checked for `NotImplemented`; only a
channel the device is not driving has its duty written across 0-255.
Turning auto-dew off, to have every heater written, is done in the Pegasus
software, since the driver never sends `PD:`.

## Connect, handshake and polling

Tenet 3 (**no actuation on connect**) governs this device more directly than
most: nearly every write it accepts is a power toggle, which the tenet names
explicitly. Therefore:

- The handshake is **read-only**: `P#` → `PV` → `PA` → `PC` → `PS`. It
  seeds the cache and validates the unit is a UPBv2 (`UPB2_OK`). It re-runs
  on every reconnect after a serial glitch, so it must stay read-only by
  construction.
- The poll loop refreshes `PA` + `PC` + `PS` every `polling_interval`
  (default 5 s) into the shared cache. Reads are served from cache; a write
  refreshes on demand. Each frame is stored with the instant it was read
  off the wire, and one read before the cached frame is dropped, so a
  poll's `PA` or `PS` read just before a write cannot land after the
  write's refresh and put an output or the variable-output setpoint back
  ([the shared pattern](../workspace.md#serial-based-services)).
- A setup-page save never pushes output states to hardware.
- The excluded `PE:`/`US:` boot-state commands would have been the one place
  a config-driven output state could leak onto the hardware. Their exclusion
  removes that path entirely.

The service runs that handshake once at startup, before it binds. A start
that fails — the port absent or held, a box that does not answer `UPB2_OK`
(a PPBA on the port included), a malformed answer or none — is logged as a
warning naming the port and the cause, and the service binds and serves both
devices as not connected: `Connected` reads `false`, every read and write
answers `NOT_CONNECTED`, and nothing retries in the background. A client's
`Connected = true` on either device runs the start again, through the shared
crate's `start_at_connect`, which serialises the starts: once the unit is
present the transport serves as though the boot start had succeeded,
reconnect supervisor included, and while it stays away the connect answers
`NOT_CONNECTED` naming the port and the cause
([The device side](../crates/rusty-photon-shared-transport.md#the-device-side)).
The start a connect runs is the same read-only handshake, so a connect
energises nothing. The UPBv2 may be off whenever its rig is idle, and a
service that exited instead would be restarted every few seconds until it
answered.

A transport that has started is never started again by a connect: while it
reconnects to a unit that has gone, `Connected = true` is refused with
`NOT_CONNECTED` naming the port (the same `start_at_connect`), so a connect
that succeeds reads back as connected. A device that holds a session keeps
it, and reads connected again once the unit answers.

A UPBv2 that is powered but has all outputs off is a normal, connectable
state — the driver reports it and changes nothing.

### Reload gives the port back before it takes it again

A reload (a setup-page save, `SIGHUP`, or SCM `ParamChange`) re-runs the service
body in the live process: the old server drains, the transport shuts down, and
the loop rebuilds — including a fresh eager handshake on the same serial port.
The port therefore has to be released before the rebuild asks for it, which is
what `shutdown()`'s explicit close guarantees, and the re-open has to tolerate a
handle Windows has not finished closing, which is what
`rusty_photon_shared_transport::open_serial_port`'s bounded retry covers
([Lifecycles](../crates/rusty-photon-shared-transport.md#lifecycles),
[Opening a serial port](../crates/rusty-photon-shared-transport.md#opening-a-serial-port)).
The reload itself is described in [dsd-fp2's In-process reload
section](dsd-fp2.md#in-process-reload); every serial driver shares the shape.
`tests/reload_port_release.rs` drives build → serve → rebuild against a factory
that refuses a second concurrent open, which is the property the BDD mock does
not have.

## Configuration

```json
{
  "serial": {
    "port": "COM5",
    "baud_rate": 9600,
    "polling_interval": "5s",
    "timeout": "2s"
  },
  "server": { "port": 11127, "bind_address": "0.0.0.0", "tls": null, "auth": null },
  "switch": {
    "name": "Pegasus UPBv2 Switch",
    "unique_id": "",
    "description": "Pegasus Astro Ultimate Powerbox v2 Power Control",
    "enabled": true,
    "labels": { "12V Output 1": "QHY600" }
  },
  "observingconditions": {
    "name": "Pegasus UPBv2 Weather",
    "unique_id": "",
    "description": "Pegasus Astro Ultimate Powerbox v2 Environmental Sensors",
    "enabled": true,
    "averaging_period": "5m"
  }
}
```

Shape, defaults and semantics follow [`ppba-driver`](ppba-driver.md#configuration)
exactly: the shared `AlpacaServerConfig` from `rusty-photon-server-config`,
`deny_unknown_fields` on every block, empty `unique_id` meaning
"mint a UUIDv4 on first run" via `rusty_photon_config::resolve_and_init`,
and humantime durations. That includes the bootstrap: a `switch` or
`observingconditions` section left out of the file is filled in from the
defaults, and a file the driver would refuse is never written (see
[docs/crates/rusty-photon-config.md](../crates/rusty-photon-config.md)). The platform default serial port stays the repo's
placeholder convention (`/dev/ttyUSB0` / `COM3`), which the operator edits.

### `AveragePeriod` and the meaning of zero

ASCOM reads `AveragePeriod = 0` as "the device is not averaging — give me the
most recent value". The three sensor means here are window-based and have no
unaveraged mode, and `get_mean` applies its window on *read*, so a literal
zero-length window would answer `VALUE_NOT_SET` at every read. An unbounded
window is no better: it would report an hours-old sample from a stalled poll
loop as current, which is the staleness the read-side window exists to
prevent.

Zero therefore maps to the shortest window that still always holds the newest
sample under healthy polling: `max(3 × serial.polling_interval, 10s)`, the
*instantaneous window*. Three intervals tolerates two missed polls before
readings degrade to `VALUE_NOT_SET` — the honest answer once the device has
been quiet that long — and the 10 s floor keeps a fast poll cadence from
making the window shorter than one client round trip.

**No period maps to a window shorter than that.** A positive period below
the instantaneous window would, applied on read, hold no sample for part of
every poll cycle, and the three readings would answer `VALUE_NOT_SET`
between polls while the sensor is healthy. Such a period is served with the
instantaneous window; the period itself is still what `AveragePeriod` reads
back (below).

The period a client sets is stored verbatim and read back as-is, rather than
inferred from the resulting window. Inferring it cannot represent zero (the
window is never zero) and makes a genuine average whose length happens to
equal the instantaneous window indistinguishable from "not averaging".

`SetAveragePeriod` accepts a finite value in `[0, 24]` hours and rejects
everything else with `INVALID_VALUE` — including `NaN`, which an Alpaca client
can send because `f64::from_str` parses `"NaN"`. The check is one range test
rather than a pair of ordered comparisons on purpose: every ordered comparison
against `NaN` is false, so `NaN` would otherwise pass validation and reach the
manager, which leaves its state untouched for a period outside the range: the
client would be told its `NaN` was accepted while nothing changed.

The manager holds the same line for callers that do not come through the
device: `set_averaging_period` leaves every sensor window *and* the recorded
period untouched when handed a period outside `[0, 24]` hours. Half-applying
such a period would be worse than rejecting it — the windows would fall back
while `AveragePeriod` read back the value they never used. The
seconds-to-`Duration` conversion underneath is fallible too, so no path
through this code can panic.

All three checks — the device, the manager, and the setup page's bound
below — read the ceiling from one `MAX_AVERAGING_PERIOD` constant, so the
runtime range and the persisted range cannot drift apart.

`TimeSinceLastUpdate` counts from the instant the status frame that carried
the newest sample was read off the wire, on the monotonic clock, so a step
of the wall clock does not move it
([Values that carry their time](../workspace.md#values-that-carry-their-time)).
With an empty sensor name it is the freshest of the three
windows. While all three are empty it answers what one empty window
answers, the no-data value, not zero: a client asking whether the readings
are fresh must not be told "updated just now" when there are none.

A setup-page save validates `averaging_period` against the same bounds the
device enforces on `SetAveragePeriod`: no lower bound (zero is meaningful), and a 24
hour ceiling, which is ASCOM's. The two must agree — a period a client can
select at runtime but not persist, or persist but not select, is a trap either
way.

The rolling-mean implementation, and the whole of the policy above — the
ceiling, the range, the instantaneous window, the mapping and the
empty-name `TimeSinceLastUpdate` — is the `observing_conditions` module of
[`rusty-photon-rolling-stats`](../crates/rusty-photon-rolling-stats.md),
shared verbatim with `ppba-driver` and `gemini-powerbox-adv3-driver`, so a
change to the policy reaches all three drivers at once.

### Setup pages

The driver configures itself through the HTML pages the Alpaca Management
API defines, served by the driver itself behind its own TLS and Basic Auth:

| Path | Holds |
|------|-------|
| `/setup` | The server page: the `serial` section, the `server` section (port, bind address, discovery port; `tls` is file-only), the **Security** section (username, password, repeat → `server.auth`), and the device list linking to each device's page. |
| `/setup/v1/switch/0/setup` | The switch's page: the `switch` section alone — name, description, `enabled`, `unique_id` under a collapsed Identity disclosure, and `labels` named as edited in the configuration file ([Operator labels](#operator-labels)). |
| `/setup/v1/observingconditions/0/setup` | The observing conditions' page: the `observingconditions` section alone — name, description, `enabled`, `averaging_period`, and `unique_id` under the Identity disclosure. |

Both answer `GET` with the form and `POST` with the save. The pages are
rendered and saved by the shared
[`rusty-photon-setup`](../crates/rusty-photon-setup.md) crate, which
[`dsd-fp2.md`](dsd-fp2.md) "Setup Pages" describes in full (what a page
shows, the save, the in-process reload); this driver supplies only its
config type, its validation and normalization, which section each device
edits (`device_sections` in `setup.rs`), its one secret
(`server.auth.password_hash`), and which fields its command-line flags pin
(`serial.port` by `--port`, `server.port` by `--server-port`, `switch.enabled` by `--enable-switch`, `observingconditions.enabled` by `--enable-observingconditions`). A pinned field shows the running value, disabled, and a save
never persists it. A save of one page never alters another page's
section. The pages work whether or not a device is `Connected`.

The driver has no custom Actions: `SupportedActions` is empty on every
device and every `Action` answers `ACTION_NOT_IMPLEMENTED`.

#### Validation rules

| Field | Rule |
|-------|------|
| `serial.port` | non-empty (trimmed by `normalize`) |
| `serial.baud_rate` | `> 0` |
| `serial.polling_interval` | `> 0` |
| `serial.timeout` | `> 0` |
| `observingconditions.averaging_period` | `<= 24h`, the ASCOM `AveragePeriod` ceiling; zero allowed |
| `switch.unique_id`, `observingconditions.unique_id` | non-empty (each device's stable ASCOM `UniqueID`) |
| `server.auth` | a username needs a password, submitted or already stored; the repeat must match |

The baud-rate, interval, timeout and averaging-period rules apply when the
file is **loaded** as well: a hand-edited config that breaks one is refused at
startup, on reload and by `doctor`, naming the field, rather than starting
a service whose poll task dies on a zero interval or whose `AveragePeriod`
reads back outside ASCOM's range. The port and the ids are the start
path's — `--port` may supply the port and the bootstrap mints the ids —
and the `server.auth` rules are the form's; none of those is checked at
load, so a shipped example config with empty ids passes `doctor` before
its first start.

## Error behavior

| Condition | Result |
|-----------|--------|
| Serial port absent at startup | A warning names the port and the cause; the service binds and serves both devices as not connected, and nothing retries in the background ([Connect, handshake and polling](#connect-handshake-and-polling)). |
| Startup handshake fails (no answer, a malformed one, or a box that is not a UPBv2) | The same: a warning naming the port and the cause, both devices served as not connected. |
| `Connected = true` while the start has not succeeded | The connect runs the start again. Once the box answers, the device connects; otherwise `NOT_CONNECTED`, naming the port and the cause, and the next connect tries again. |
| `Connected = true` while the transport reconnects to a lost box | `NOT_CONNECTED`, naming the port; the supervisor keeps reconnecting, and a device that holds a session reads connected again once the box answers. |
| `P#` answers `PPBA_OK` | The start fails, at boot or at a connect, with a message naming `ppba-driver` as the right service, which a connect's `NOT_CONNECTED` carries. The prefix check is the model guard. |
| `PA` token count != 21 | `InvalidResponse` naming the count; cache untouched. |
| Any field unparseable | `ParseError` naming the wire field; cache untouched. |
| A reply that does not match its request (a set's echo for another command, a frame of another kind) | A communication error, `device returned non-matching response`; cache untouched. |
| Any of the three rows above, followed by the next request | The first request after the line has gone quiet reads its own reply, the next poll at the latest: the shared transport discards whatever waits on the line before each command goes out. A request sent straight after the failed one can still read a frame of the garbled reply that was arriving as it went out, and fail the same way ([A reply can arrive garbled](#what-the-wire-actually-does)). Nothing reconnects, and the frame that failed the request is logged with its bytes at `debug`. |
| Write to an auto-dew-controlled channel | `NOT_IMPLEMENTED` naming the channel and the Pegasus software — the classification ASCOM requires of a switch whose `CanWrite` is false. |
| Switch 7 written outside 3-12 | `INVALID_VALUE`; nothing sent to the device. |
| `SetAsync`, `SetAsyncValue` or `StateChangeComplete` on a valid id | `NOT_IMPLEMENTED`; nothing sent to the device. Every switch reports `CanAsync = false`, and ISwitchV3 requires `MethodNotImplemented` from these members for such a switch. Use `SetSwitch` / `SetSwitchValue`. `DeviceState` therefore omits `StateChangeComplete{n}`; ConformU notes each omission as `INFO`. |
| `CancelAsync` on a valid id | Succeeds as a no-op. ISwitchV3 makes it mandatory: it must not raise `MethodNotImplemented`. |
| Any async member with an id outside 0-38 | `INVALID_VALUE` (or `NOT_CONNECTED` while disconnected), checked before `NOT_IMPLEMENTED`, as ConformU requires. |
| `SetAveragePeriod` given `NaN`, or a value outside `[0, 24]` hours | `INVALID_VALUE`; the windows and the recorded period are both left as they were. `NaN` is called out because it passes an ordered range comparison — see [`AveragePeriod`](#averageperiod-and-the-meaning-of-zero). |
| Read before first successful poll | `NOT_CONNECTED`. |
| Sensor read after the averaging window has emptied | `VALUE_NOT_SET`. The window is applied on read, so a stalled poll loop degrades to "no value" rather than reporting an aged-out mean as current. |

## MVP scope

**In:** Switch (39 switches), ObservingConditions (temp / humidity /
dewpoint with the shared sliding-window mean), the read-only handshake and
poll loop, setup pages, TLS/auth, doctor, packaging, BDD and ConformU.

**Deferred:** the Focuser device (no motor to validate against); `PZ:`
master off; auto-dew *writes*; boot-state (`PE:`/`US:`) configuration; the
`XS:` external motor controller.

## Relationship to the daily power cycle plan

The [daily power cycle plan](../plans/archive/daily-power-cycle.md) switches
outputs at dusk and dawn through rp's switch tools. This driver
*exposes* the outputs; deciding to flip one at dusk is a workflow decision
that belongs to `session-runner`'s night schedule, a session-runner
document or an operator's tool call, not to any connect or supervisory
path here (tenet 3).

**Restart on request.** The service serves `POST /service/v1/restart`
and `GET /service/v1/instance` beside the Alpaca API, behind the same
auth and TLS. A restart request stops the service as a shutdown does: it
closes its devices within 10 s and exits with code 75, which its service
manager restarts it on ([rusty-photon-service-lifecycle § Restart on
request](../crates/rusty-photon-service-lifecycle.md#restart-on-request)).

## What the wire actually does

Measured with a read-only probe of rig2's unit
(`FTDIBUS\VID_0403+PID_6015+UPB248E11MA`, firmware `2.4`) sending only
`P#`, `PV`, `PA`, `PC` and `PS`.

**`PA` prefix is `UPB2:`.** The vendor table contradicts itself — its
example line says `UPB:`, its field legend says `UPB2:` — so the parser
accepts both. The box emits `UPB2:`.

**`PC` does not echo.** The reply is the bare tuple
`0.17:14.56:184.93:305389357`, with no `PC:` prefix, so the codec
recognises it structurally: exactly four colon-separated tokens that all
parse as numbers.

**`PS` omits leading zeros, and the vendor table does not say so.** It is
documented as `PS:bbbb:nn` and exampled as `PS:1111:8`, but the box answers
`PS:110:6` — three characters for four outputs. `PA`'s port-status field is
zero-padded (`0010`) in the same exchange, so the two fields go through
different formatting paths in the firmware and only this one loses leading
zeros. The field is therefore read **right-aligned**: `110` is `0110`, `1`
is `0001`, `0` is `0000` — the only reading consistent with the flags being
printed as a number.

A fixed-width parse of that field fails the handshake on the real device,
so the driver cannot connect at all, and a mock written from the same
vendor table agrees with that parse. The mock therefore reproduces the
firmware's formatting rather than the table's.

**Replies are CRLF-terminated**, though the table documents LF. The frame
transport splits on `\n` and the codec trims, so the trailing `\r` costs
nothing — but a future parser that compares untrimmed bytes would break.

**A reply can arrive garbled, with a frame behind it.** rig2's box has
answered a `PS` with boot flags of `13`, which do not parse, and with one
frame more than it was asked for. The box sends nothing unasked, so
anything waiting before a command is left over from an earlier reply, and
the driver keeps the shared transport's discard of the input before every
command
([Codec contract](../crates/rusty-photon-shared-transport.md#codec-contract)).
The garbled reply fails its own request. The discard drops only what has
arrived, so a frame of that reply still arriving when the next request goes
out, as a poll's `PC` follows its `PA` at once, answers that request and
fails it, and requests sent back to back can fail so in turn. The first
request after the line has gone quiet, the next poll at the latest, reads
its own reply. Without the discard, the frame left behind would answer the next request and every
request after it would read the reply before its own, with a frame always
waiting, so no read would time out to end it.

**No DTR handshake is needed.** The box answers identically with DTR
asserted and not, unlike the `dsd-fp2`, so the serial layer does not set it.

## Hardware validation

Run against rig2's UPBv2 (`UPB248E11MA`, firmware `2.4`) with the service
binary from the packaged MSI, unpacked with `msiexec /a` and run from a
temporary directory — nothing installed.

The connect handshake succeeds, both devices register, and every Alpaca read
agrees with the raw frames: 12.7 V in, outputs and USB ports matching the
`PA` bit fields, and the variable-output setpoint of 6 V, which is carried
only by `PS` — the frame a fixed-width parse fails on
([What the wire actually does](#what-the-wire-actually-does)).

All four ConformU suites pass with **zero errors, issues or alerts**:

| Suite | Device | Result |
|-------|--------|--------|
| `conformance` | `ObservingConditions` | clean |
| `alpacaprotocol` | `ObservingConditions` | clean |
| `conformance` | `Switch`, writes enabled | clean |
| `alpacaprotocol` | `Switch` | clean |

Two results are worth keeping:

- The **auto-dew gate is confirmed on hardware.** rig2's box runs auto-dew
  mask `1`, so all three dew channels report `CanWrite = false`, and
  ConformU records `SetSwitch`/`SetSwitchValue` correctly raising
  `NotImplemented` for each. The mock's default has auto-dew off, so
  under ConformU on the mock this path runs only in the pass that gates
  channels deliberately — on the real box it is the *only* path.
- **Writes round-trip through a real 5 s poll interval.** Every set is
  followed by a cache refresh, so a read straight after a write reflects the
  device rather than the last poll.

Every controllable value — four outputs, three dew duties, six USB ports,
the variable-output setpoint and the auto-dew mask — was captured before the
write pass and compared after: identical. Only the sensors and the energy
counters moved.

## Open items

1. **`PZ:b`.** Excluded above on table-orthogonality grounds. If an operator
   wants a single "everything off" control, the alternative is to expose it
   and document that it mutates seven other switches. Decision pending.

## Testing

Per [testing.md](../skills/testing.md) and the `ppba-driver` precedent:
feature files under `tests/features/`, steps under `tests/bdd/steps/`, the
binary spawned with `--features mock`, unit tests inline in `src/`.

### The mock's pinned frame

`src/mock.rs` serves one fixed frame, and `sensor_readings.feature` asserts
its values exactly — a scaling or field-order regression has to fail there:

```
PA  UPB2:12.5:2.4:30:25.0:60:16.5:1101:111101:128:64:0:480:960:0:240:240:96:350:0000000:0
PC  1.85:0.42:5.1:3600000          (bare tuple, no prefix)
PS  PS:110:12                      (boot flags unpadded, as the firmware prints them)
```

The current fields are raw sense counts, so output 1 reads 1.0 A (480/480)
and dew C reads 0.5 A (350/**700**) — the two divisors are covered by
separate scenarios.

Two knobs reach state the driver cannot set, since it never writes `PD:`:

| Environment variable | Effect |
|----------------------|--------|
| `UPBV2_MOCK_AUTO_DEW` | Raw 0-7 auto-dew mask. The BDD suite uses 3 (channel B only) and 1 (all channels) to exercise both sides of the per-channel `CanWrite` gate. |
| `UPBV2_MOCK_OVERCURRENT` | The 7-character overcurrent field, verbatim. |

Both are read once at mock construction and fall back to the default frame
on an unparseable value. `MockUpbv2TransportFactory::with_auto_dew` /
`with_overcurrent` are the in-process equivalents for unit tests, which must
not mutate process-global environment.

A third variable, `UPBV2_DRIVER_MOCK_POWER_FILE`, names a file the simulated
box is powered by: while the file is absent every open fails as an absent
port's does, and every frame sent on an open port fails as a port that has
gone does. `connection_lifecycle.feature` starts the binary with the file
absent, to cover a box off at startup, and writes it to power the box
before a connect. `with_power_file` is its in-process twin.

ConformU runs against both devices on the mock, the Switch twice: once
with auto-dew off, so every dew channel is writable, and once with auto-dew
on channels A and B (`UPBV2_MOCK_AUTO_DEW=5`), so one run covers both sides
of the per-channel `CanWrite` gate. On rig2's box, whose auto-dew drives
all three channels, it passes clean
([Hardware validation](#hardware-validation)).
