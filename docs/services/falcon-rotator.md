# pa-falcon-rotator Driver

ASCOM Alpaca Rotator driver for the Pegasus Astro Falcon Rotator.

## Overview

The `pa-falcon-rotator` service exposes the Pegasus Astro Falcon Rotator (firmware ≥ v1.3) as **two** ASCOM Alpaca devices on a single server:

1. An ASCOM **Rotator** device implementing the standard `IRotatorV4` surface: `Position`, `MechanicalPosition`, `TargetPosition`, `IsMoving`, `Reverse`, `Move` / `MoveAbsolute` / `MoveMechanical` / `Sync` / `Halt`.
2. An ASCOM **Switch** device with two read-only switches: `0` = input-voltage reading from `VS` (raw ADC count, no scale factor applied), `1` = limit-hit indicator from `FA.limit_detect`. See [Status Switch Device](#status-switch-device).

The service borrows the **layering** from `ppba-driver` / `qhy-focuser` but deliberately **omits the cached / background-polled state machine** those services carry. Every ASCOM property read maps to a serial command. See [Why no cache](#why-no-cache) for the trade-offs.

- **Codec** (`codec.rs`) — `FalconCodec` implements `rusty_photon_shared_transport::Codec`: `encode` appends `\n`, `decode` dispatches by reply prefix into the `FalconResponse` enum, `matches` enforces variant-shape pairing.
- **Transport factory** (`serial.rs`, `mock.rs`) — `FalconTransportFactory` opens the port through the shared crate's [`open_serial_port`](../crates/rusty-photon-shared-transport.md#opening-a-serial-port) and builds a `SerialFrameTransport` with `\n` framing; `MockFalconTransportFactory` (feature-gated under `mock`) hands out an in-memory state machine for tests.
- **Protocol layer** (`protocol.rs`) — command serialisation, response parsing, and the `validate_echo` helper (used by the manager to confirm echo-bearing replies match the issued command).
- **Manager** (`manager.rs`) — `FalconManager` wraps an `Arc<SharedTransport<FalconCodec>>` plus the three small pieces of driver-side state pinned by the [Sync semantics](#sync-semantics--why-driver-side-not-sd) and [`limit_detect` handling](#limit_detect-handling) sections (`sync_offset`, `target_position`, `last_limit_detected`), the [sync-offset record](#the-sync-offset-record) it keeps beside the config file, and the count of clients connected across both devices. Constructs `Hooks { handshake, on_last_disconnect, shutdown, while_open: None }` — there is no background poll loop, so the while-open slot is empty. Exposes the protocol API (`read_status`, `read_voltage_raw`, `move_mechanical`, `halt`, `set_reverse`, `sync`) that the device types call through a `&Session<FalconCodec>`, and the `acquire` / `release` pair they connect and disconnect through.
- **ASCOM devices** (`rotator_device.rs`, `switch_device.rs`) — `Device` + `Rotator` / `Device` + `Switch` trait implementations. Each device holds its own `Option<Session<FalconCodec>>`; `set_connected(true)` obtains one through `FalconManager::acquire` and `set_connected(false)` hands it back through `FalconManager::release`, which closes it. Before it takes a session, `set_connected(true)` runs `FalconManager::ensure_serving`, which starts a transport the service start left unstarted (see [Connection Lifecycle](#connection-lifecycle)). The two devices share one `Arc<FalconManager>` and therefore one underlying transport, which `ServerBuilder::build()` opens at service start, or the first client's connect when the Falcon was absent then; refcounting is what lets both devices hold a session on the one port, not what decides when it opens.
- **Server builder** (`lib.rs`) — binds the ASCOM Alpaca server and registers both devices.

## Architecture

```
+-------------------+        FH/FA/MD/SD/...        +----------------------+
|                   |  ASCII over 9600-8N1 serial   |                      |
| pa-falcon-rotator |  ───────────────────────────► |  Falcon Rotator      |
|  (Alpaca server)  |  ◄─────────────────────────── |  (firmware ≥ 1.3)    |
|                   |   FR_OK / FD:.. / FR:.. etc.  |                      |
+--------▲----------+                               +----------------------+
         │ HTTP (port 11118)
         │ /api/v1/rotator/0/...
+--------┴----------+
|  Alpaca client    |
|  (NINA, SGPro,…)  |
+-------------------+
```

A single serial connection is shared by both registered devices and all of their clients. The `FalconManager` wraps a `SharedTransport<FalconCodec>` from `rusty-photon-shared-transport`; `ServerBuilder::build()` calls `FalconManager::start()` before binding, so the port is opened and handshaken at service start and stays open until shutdown (the shared crate's `ServiceLifetime` [lifecycle](../crates/rusty-photon-shared-transport.md#lifecycles)); a Falcon absent then is served as not connected, and a client's connect runs the same start ([Connection Lifecycle](#connection-lifecycle)). Refcounting on that transport is what lets both devices share it, not what decides when it opens. The transport's [command lock](../crates/rusty-photon-shared-transport.md#the-command-lock) serialises every device-bound encode → `send_frame` → `recv_frame` → decode pair so concurrent property reads queue cleanly on the one physical port. The `FalconManager` also holds three small pieces of driver-side state: `sync_offset` (sky-vs-mechanical correction), `target_position` (the last requested target in **sky** coordinates), and `last_limit_detected` (used for `limit_detect` edge logging — see [`limit_detect` handling](#limit_detect-handling)). The transport's `Hooks::handshake` runs the documented `F# → FV → DR:0 → FA → VS` sequence atomically — if any step fails at a start the transport stays unstarted and both devices read not connected, and if it fails on a [reconnect](../crates/rusty-photon-shared-transport.md#reconnect) the attempt is reported as failed and retried, so a half-connected state can't escape either way.

### Why no cache

Every other driver on the shared transport — `ppba-driver`, `qhy-focuser` and `star-adventurer-gti` among them — caches device state that a background poller keeps up to date. `pa-falcon-rotator` does not, by design.

The benefit a cache would add — sub-millisecond property reads — matters when many concurrent ASCOM clients hit the same server. We don't expect that here: observatory rotators are typically driven by exactly one session at a time. The costs are real: a polling task with its own lifecycle, a state-completion detector, an "active refresh" patch for `is_moving()` to defeat staleness during moves, and a second source of truth that drifts when the device is mutated out of band by the Pegasus Unity app.

A no-cache design pays one ~10–30 ms serial roundtrip per property read in exchange for always-fresh reads, drift-free state, and `Hooks::while_open = None` on the shared transport (versus the poll loop the other drivers configure there). The trade-off is reversible: if production load shows contention, we can layer a TTL cache on top later — and the device-trait implementations need not change, because every property reads through the same `FalconManager` API.

## Hardware Constraints

| Property | Value | Source |
|---|---|---|
| Transport | USB-CDC virtual serial port | vendor |
| USB id | FTDI `0403:6015` | observed on the bus |
| USB product descriptor | `Falcon Rotator` | observed on the bus |
| Baud rate | 9600 | PDF |
| Framing | 8N1 | PDF |
| Line terminator | LF (`\n`) on both directions | PDF (literal "/n" read as typo) |
| Command-set firmware | Falcon v1, firmware ≥ v1.3 (Sep 2020 review) | PDF |
| Angular unit (driver-facing) | degrees, two decimal places (`MD:nn.nn`) | PDF |
| Angular unit (internal device) | steps (integer); `FA` reports both | PDF |
| Steps per degree | 86.6 | <https://pegasusastro.com/products/falcon-rotator/> |
| Steps per revolution | 31,192 | <https://pegasusastro.com/products/falcon-rotator/> |
| Angular resolution | ~0.01155° per motor step | derived from `1.0 / 86.6` |
| Soft rotation limit | Clockwise rotation refused beyond 220°; the device automatically takes the anti-clockwise path | <https://pegasusastro.com/products/falcon-rotator/> |

Note: the vendor's "86.6 steps/°" and "31,192 steps/revolution" are mutually inconsistent by ~16 steps (`86.6 × 360 = 31,176`). The 0.011541° value (`360 / 31192`) is closer to the truth; 0.01155° is a clean published figure and is what the driver reports. The difference is irrelevant at ASCOM client UI precision.

The Falcon is a **finite-rotation device with mechanical end stops** and an additional firmware-enforced soft limit at 220° CW. Drivers issuing `MD:<deg>` with any value in `[0, 360)` are safe: the Falcon picks the path itself. The `FA.limit_detect` flag fires only on a physical limit hit (mechanical jam or end-stop) — not as part of normal direction selection.

## Protocol Reference

All commands are ASCII, newline-terminated. The PDF's footer literally reads "/n", which we treat as a typo for `\n` (LF). All responses are line-terminated by the device.

### Command Table

| Command | Description | Response |
|---|---|---|
| `F#` | Ping / status check | `FR_OK` |
| `FA` | Full status (see below) | `FR_OK:steps:deg:moving:limit:derot:reverse` |
| `FV` | Firmware version | `FV:n.n` |
| `FD` | Current position in degrees | `FD:nn.nn` |
| `FP` | Current position in steps | `FP:n..` |
| `VS` | Input voltage (raw / unscaled) | `VS:n..` |
| `DR:<ms>` | Enable de-rotation at `<ms>` ms/step; `DR:0` disables | `DR:<ms>` |
| `SD:<deg>` | **Device-side** sync: rewrite the Falcon's stored position counter to `<deg>` *without moving* | `SD:<deg>` |
| `MD:<deg>` | Move to absolute degrees | `MD:<deg>` |
| `MS:<steps>` | Move to absolute steps | `MS:<steps>` |
| `FH` | Halt | `FH:1` |
| `FR` | Is running (`1` = moving, `0` = idle) | `FR:1` or `FR:0` |
| `FN:<b>` | Set motor reverse (1 reverse / 0 normal). **Persisted in EEPROM.** | `FN:1` or `FN:0` |
| `FF` | Reload firmware | *(no response)* |

### `FA` response format

```
FR_OK:position_in_steps:position_in_deg:is_moving:limit_detect:do_derotation:motor_reverse
```

Example: `FR_OK:4332:50.00:0:0:0:0` → 4332 steps, 50.00°, idle, no limit, derotation off, reverse off.

Field types:

| Field | Type | Notes |
|---|---|---|
| `position_in_steps` | **signed** integer (`i32`) | Step counter relative to the 0° home; **negative for positions CCW of home**. Informational only — the driver derives all positions from `position_in_deg`. |
| `position_in_deg` | `f64`, two decimals | Authoritative for `MechanicalPosition`; always wrapped to `[0, 360)` |
| `is_moving` | `0` / `1` | Drives `IsMoving` |
| `limit_detect` | `0` / `1` | Driver logs `warn!` on edge transitions, does not raise |
| `do_derotation` | `0` / `1` | The handshake forces this to `0` (see [De-rotation](#de-rotation)) |
| `motor_reverse` | `0` / `1` | Drives `Reverse` |

> **Signed step counter (seen on real hardware, firmware 1.5, under ConformU).**
> A target beyond the 220° CW limit is reached the long way round — CCW past the
> 0° home — where `position_in_steps` goes **negative** (e.g. `FR_OK:-2838:327.24:1:0:0:0`)
> while `position_in_deg` stays wrapped to `[0, 360)`. The driver parses the step
> field as `i32`; parsed as unsigned, every status read in that region would fail
> with `INVALID_OPERATION: FA position_steps: invalid digit found in string`. The
> degree field is unaffected, so positions stay correct.

### Commands the driver does **not** send

- **`FF`** — firmware reload is a maintenance operation with no response and unknown post-conditions. The driver never issues it, and excludes it from `SupportedActions` so ASCOM clients cannot trigger it via the `Action` endpoint either. Operators perform firmware updates via the vendor tool.

## ASCOM Rotator Mapping

The Falcon has a single physical-angle concept. ASCOM's `IRotatorV3+` separates *mechanical* angle from *sky* angle joined by a `Sync` offset. The driver implements that separation in software.

The two frames and their bridge are distinct types in `units.rs` — `MechanicalDegrees`, `SkyDegrees`, and the `SyncOffset` that joins them — so the offset arithmetic in the table below is checked at compile time rather than by convention. The whole algebra is three operators plus one rotation:

| Relation | Typed form |
|---|---|
| `Position` = mech + offset | `MechanicalDegrees + SyncOffset → SkyDegrees` |
| `MoveAbsolute`: mech = sky − offset | `SkyDegrees − SyncOffset → MechanicalDegrees` |
| `Sync`: offset = sky − mech | `SkyDegrees − MechanicalDegrees → SyncOffset` |
| `Move(delta)`: mech.rotate(delta) | relative rotation, stays mechanical |

A sky angle therefore can't be used where a mechanical one is expected, and the offset can't be silently dropped, without a compile error. All three angle types normalise to `[0, 360)` on construction (see [Position normalisation](#position-normalisation)); non-finite inputs are rejected at the ASCOM boundary before a value is constructed. `Steps` (the signed `FA`/`FP` counter) is a fourth type, but since the driver derives every position from the degree field it is informational on the wire — only the mock converts between `Steps` and `MechanicalDegrees` (× 86.6).

| ASCOM Property/Method | Implementation |
|---|---|
| `CanReverse` | `true` (always) |
| `IsMoving` | Issues `FA`, returns `FA.is_moving == 1`. Always fresh from the device. |
| `Position` | Issues `FA`, returns `(FA.position_in_deg + sync_offset) mod 360`, rounded to the device's 1/100° (see [Position normalisation](#position-normalisation)). |
| `MechanicalPosition` | Issues `FA`, returns `FA.position_in_deg` exactly as the device reports it, already in `[0, 360)`. |
| `TargetPosition` | If a target is stored, returns it: the sky-coordinate target of the last `Move*`, held in `FalconManager::target_position: Mutex<Option<SkyDegrees>>` and kept after the move completes (see [Move target storage](#move-target-storage)). Otherwise (no move requested yet, or the last one was halted) returns the current `Position`. Treating "where I am" as the implicit target when no target is stored keeps ConformU happy and matches the dominant convention among ASCOM rotator drivers. |
| `Reverse` (get) | Issues `FA`, returns `FA.motor_reverse`. |
| `Reverse` (set) | EEPROM-wear-aware: issues `FA` first, only writes `FN:b` if the requested value differs from the device's current value. See [Reverse semantics](#reverse-semantics--eeprom-persistence). |
| `StepSize` | `0.01155` (constant). Per the vendor product page, the Falcon does 86.6 steps per degree → `1.0 / 86.6 ≈ 0.01155 °/step`. Reported as `f64` even though the `MD:nn.nn` wire format limits commandable values to 0.01° precision; ASCOM clients that round move targets to `StepSize` will land within one motor step of the requested angle. |
| `Halt()` | `FH`. Clears the stored target on success, so `TargetPosition` reads the current `Position` again; `IsMoving` keeps reading the device. |
| `Move(delta)` | Relative move: issues `FA`, then `MD:<(MechanicalPosition + delta) mod 360>`. ASCOM defines `Move` in **sky** coordinates; the sky angle is the mechanical one plus `sync_offset`, so moving it by `delta` moves the mechanical angle by the same `delta` and the offset cancels. |
| `MoveAbsolute(skyDeg)` | `target_mechanical = (skyDeg - sync_offset) mod 360`, then `MD:<target_mechanical>`. |
| `MoveMechanical(mechDeg)` | Wire command: `MD:<mechDeg mod 360>` directly — `sync_offset` is **not** applied to the wire value. Internal `target_position` is still stored in sky coordinates (`mechDeg + sync_offset`) so subsequent `TargetPosition` reads stay in the same frame regardless of which `Move*` variant set them. |
| `Sync(skyDeg)` | `sync_offset = (skyDeg - MechanicalPosition) mod 360`, rounded to 1/100° (see [Position normalisation](#position-normalisation)). **Driver-side only.** The Falcon's `SD` command is *not* used here: ASCOM Sync must leave `MechanicalPosition` unchanged, but `SD` rewrites the device's stored counter. |

All command issuance flows through the device's held `Session<FalconCodec>` — devices borrow it via an internal `with_session` helper, which short-circuits to `NotConnected` if the session slot is empty.

### Sync semantics — why driver-side, not `SD`

ASCOM's `Sync(skyAngle)` is specified as: *the value reported by `Position` becomes `skyAngle`, the value reported by `MechanicalPosition` is unchanged*. The Falcon's `SD:<deg>` command rewrites the device's stored counter, which would change `MechanicalPosition` on the next `FA` read and break the ASCOM contract. The driver therefore tracks the offset in software as `FalconManager::sync_offset: Mutex<SyncOffset>` and never issues `SD`.

#### The sync-offset record

ASCOM also requires that "the sync offset must persist across driver starts and device reboots" (Rotator.Sync in the [ASCOM interface documentation](https://ascom-standards.org/newdocs/rotator.html)): it is a mechanical offset, not a session setting. The driver therefore keeps it in a record beside its config file, named after it: `pa-falcon-rotator.sync-offset.json` next to `pa-falcon-rotator.json`. The service's `pkg/doctor.toml` declares it as its `state_file`, so doctor counts it as the service's own file and never suggests renaming or removing it as a misnamed config.

```json
{
  "sync_offset_deg": 254.2
}
```

- **`Sync` writes the record before it returns.** `Sync` computes the new offset, replaces the record atomically (a synced temp file renamed over it) and only then puts the offset in force. A write that fails fails the `Sync` with `INVALID_OPERATION`, naming the file, and leaves the offset in force as it was: `Position` never reports an offset that a restart would lose. Reads never wait on the write: they report the offset in force until the assignment, and a second `Sync` waits for the first to finish.
- **Start and reload read it,** rounding the offset to 1/100° as `Sync` does, so a record written with finer digits reads back at the device's precision. No record means no `Sync` yet: the offset is zero and `Position` equals `MechanicalPosition`. A record that cannot be read or does not parse is logged at `warn!` and the offset starts at zero; the record stays as it is until the next `Sync` replaces it.
- **Only `Sync` changes the offset.** A disconnect, a reconnect or a reload leaves it alone.
- **The record belongs to the config file, not to the rotator.** A different Falcon run on the same config file starts with the offset the last one was synced to, until a `Sync` sets it afresh.

The binary always resolves a config file, so it always keeps the record. A library caller that builds the server without one, as the in-process tests do, keeps the offset in memory only.

### Move target storage

`FalconManager` holds `target_position: Mutex<Option<SkyDegrees>>` storing the **sky-coordinate** target (so `TargetPosition` reads don't need to re-apply the offset). Lifecycle:

1. `Move(delta)` / `MoveAbsolute(skyDeg)` / `MoveMechanical(mechDeg)` each compute the mechanical target, issue `MD:<mech>`, and once the echo validates write `target_position = Some(sky_target)`, the sky angle of the wire-quantised value sent (see [Move Lifecycle](#move-lifecycle)).
2. While the move is in progress, `is_moving()` reads `FA.is_moving` directly from the device on every call. There is no driver-side "is the move done?" flag — the device is the authoritative source.
3. `TargetPosition` reads return the stored sky target if `Some`; otherwise they return the current `Position` (one fresh `FA` read).
4. `target_position` is cleared (`None`) on `Halt` and when a disconnect leaves no client on either device (see [Connection Lifecycle](#connection-lifecycle)), and replaced on the *next* `Move*` (the new target overwrites; this is a momentary transition, not a clear-then-set). A **successful move does not clear `target_position`** — the stored target remains readable so clients can verify "did I land where I asked?" by comparing `Position` to `TargetPosition` after `IsMoving` falls false.

The Falcon's `is_moving` flag is the authoritative completion signal. We deliberately do **not** compare `FA.position_in_deg` to `target_position` for completion — angular comparison would have to handle backlash, overshoot, and wraparound, and the device already tells us the answer.

> **Note on storage frame.** Storing the **sky** target (not mechanical) means `TargetPosition` reads are stable across mid-flight syncs (rare in practice, but possible if a client misbehaves). The driver applies the `sync_offset` once at write time to compute the mechanical `MD:` argument. Reads don't re-apply the offset, so the value the client gets back is the value it asked for, to the device's 1/100°: a `MoveAbsolute(147.84)` reads back `147.84` exactly, and a `MoveAbsolute(180.004)` reads back `180.0`, the target the device was sent.

### Reverse semantics — EEPROM persistence

`FN:b` is documented as "One off setting — stored in EEPROM". The driver therefore protects the EEPROM by reading before writing:

1. `Reverse` get → single `FA`, returns `motor_reverse`. Operator changes via the Pegasus Unity app are visible on the very next get.
2. `Reverse` set → `FA` first; if the device already reports the requested value, the driver returns success without writing. Only if the values differ does the driver issue `FN:b` and validate the echo.

The extra `FA` per set is a one-roundtrip cost (~30 ms), paid only when an ASCOM client calls `setreverse`, which is rare.

### Position normalisation

All angles exposed to ASCOM clients are normalised to `[0.0, 360.0)` and are exact at the device's 1/100°: each is the double nearest its two-decimal value, with no floating-point residue. ASCOM sets no precision for a rotator's angles (they are degrees, as doubles), so the driver reports the precision the device has — the `FA` degree field carries two decimals and `MD:` takes two.

- **An angle already in range is kept as it is,** except that a negative zero becomes plain zero, so a `MoveAbsolute(-0.0)` sends `MD:0.00`, not `MD:-0.00`. Only one outside `[0, 360)` — a negative delta from `Move(delta < 0)`, a `sky − mech` that goes negative, a sum past 360 — goes through the standard `((x % 360.0) + 360.0) % 360.0`. Applied to every value, that rule perturbs in-range ones: adding 360 and taking it off again is not exact in binary, and turns the device's `147.84` into `147.84000000000003`. So `MechanicalPosition` is the `FA` reading itself, and before any `Sync`, `Position` equals it exactly, as ASCOM requires ("If Sync() has never been called, Position must be equal to MechanicalPosition").
- **The sync offset is held at 1/100°.** `Sync` rounds `skyDeg − MechanicalPosition` to a hundredth, and so does reading the record. The mechanical angle is two-decimal, so with a two-decimal offset every sky angle and every mechanical target derived from one is two-decimal too, up to binary residue far below a hundredth. Each then rounds back to the value it came from: `MoveAbsolute` to the `Position` read commands the mechanical angle the rotator is at, and `TargetPosition` reads back the angle asked for. An offset with finer digits would round twice on that round trip, and one whose sub-hundredth part is a tie at 0.005 (a `Sync(112.345)` at `100.00`) would send `MD:100.01` and read back `112.36`. The cost: a `Sync(100.004)` reads back as `100.00`, a third of a motor step (`StepSize` is `0.01155`) from the value synced to.
- **A sky angle is rounded to 1/100°.** `Position` and `TargetPosition` are the mechanical angle plus the sync offset, wrapped into range and then rounded, which clears the residue of adding two decimal fractions in binary; one that rounds up to `360.00` reads `0.00`. Wrapping comes before rounding, because a wrap applied after it brings the residue back.
- **A mechanical target is quantised to the `MD:nn.nn` wire precision** before it is sent, and the stored `TargetPosition` is the sky angle of that quantised target (see [Move target storage](#move-target-storage)).

### `limit_detect` handling

`FA.limit_detect == 1` indicates the rotator hit a mechanical end stop on the most recent move. The driver surfaces this two ways:

1. **`warn!` log on the rising edge.** `FalconManager` holds `last_limit_detected: Mutex<Option<bool>>`. Every `FA` response parsed via `FalconManager::read_status` runs the edge check — the rule itself lives in the pure `is_limit_detect_rising_edge(previous, current)` helper — and on a `false → true` (or `None → true`) transition the driver logs `warn!("Falcon reported limit_detect after move toward {:?}", target_position)`. The state is initialised to `None` by the handshake hook, which runs at every start and on every reconnect, so a fresh connection whose very first observation reports `limit_detect = 1` still logs — the `None → true` arm exists precisely so that case is not swallowed while waiting for a `false → true` transition that may never come. A fresh connection reporting `limit_detect = 0` logs nothing.
2. **Read-only Switch ID `1`.** The Status Switch device exposes `limit_detect` as a boolean switch (`MinSwitchValue = 0`, `MaxSwitchValue = 1`, `SwitchStep = 1`). `GetSwitch(1)` and `GetSwitchValue(1)` each issue a fresh `FA` and return the value verbatim. Operator dashboards (sentinel, custom monitors) can poll this switch to alert on limit hits.

The driver does **not**:

- Raise an ASCOM error from `Move*` when a limit was hit (the call returned `Ok` long before the device stopped).
- Pre-validate move targets against any soft range — the Falcon owns its own travel limits.
- Latch `limit_detect` itself — we mirror whatever the device currently reports. If the Falcon clears the flag on the next successful move, the Switch clears too.

## De-rotation

The Falcon's `DR:<ms>` enables a free-running rotation intended for alt-az field derotation. ASCOM's `IRotator` has no derotation concept and assumes discrete moves to a target.

The driver issues `DR:0` in its handshake — at every start, whether the service's or a client's connect after a start that failed, and on every reconnect — to guarantee a known idle state. The driver does **not** expose any way to *enable* derotation. The `FA` field is parsed but not surfaced over Alpaca.

`DR:0` is a write, and the handshake it sits in runs at a client's connect when the start at service start failed and re-runs on every reconnect, so why [tenet 3](../workspace.md#project-tenets) permits it is worth stating rather than leaving to be re-derived. The tenet forbids a connect path *starting* motion and always permits stopping it. `DR:0` can only stop: it disables a free-running rotation and has no form that begins one, which puts it in the same class as the halt the mount's reconnect replays on its own fresh link. The corollary that handshakes stay read-only is there to stop a reconnect commanding the device somewhere — and a reconnect that instead left an out-of-band de-rotation running, under a driver with no way to represent it or to stop it, would be the less safe reading of the same rule.

The designs that would expose it are listed under [Follow-ups](#follow-ups).

## Status Switch Device

The Falcon reports two non-rotator state values that fall outside the ASCOM Rotator surface: an input-voltage reading (`VS`, "raw format" per the PDF) and a limit-detect flag (`FA.limit_detect`). Both are exposed as read-only switches on a second ASCOM device registered on the same Alpaca server.

ASCOM `IObservingConditions` does not fit voltage: its standard properties are strictly weather data (`Temperature`, `Humidity`, `Pressure`, `DewPoint`, `CloudCover`, etc.) and voltage is not in that set. ConformU would flag an `ObservingConditions` device that exposed only voltage. `ppba-driver` reaches the same conclusion — its `Switch` device carries voltage (switch `10`), and its `ObservingConditions` device carries only the temp/humidity/dewpoint trio.

### Switch layout

| ID | Name | Type | Min | Max | Step | Source | Notes |
|---|---|---|---|---|---|---|---|
| 0 | Input Voltage (raw) | Numeric | 0 | 1023 | 1 | `VS` | Raw ADC count. Scale factor is **not** applied — see [Scale calibration](#scale-calibration). |
| 1 | Limit Hit | Boolean | 0 | 1 | 1 | `FA.limit_detect` | Mirrors the device's current limit-detect flag. See [`limit_detect` handling](#limit_detect-handling). |

`MaxSwitch = 2`. `CanWrite(0) = false`, `CanWrite(1) = false`.

- `GetSwitch(0)` returns `true` if `voltage_raw > 0` (per ASCOM's "false at MinSwitchValue, true otherwise" rule).
- `GetSwitch(1)` returns `true` iff a limit is currently detected.
- `GetSwitchValue(0)` issues `VS` and returns the parsed raw ADC count as `f64`.
- `GetSwitchValue(1)` issues `FA` and returns `0.0` or `1.0`.

`Min = 0`, `Max = 1023` for switch 0 assumes a 10-bit ADC on the Falcon's MCU. A wider ADC (12-bit / 16-bit), should a bench measurement find one, widens `Max` (see [Follow-ups](#follow-ups)); the field is hard-coded rather than configurable to keep the ASCOM metadata stable across deployments.

#### Write surface (read-only device)

Because both switches are read-only, the write surface is a capability gap rather than a state-dependent rejection:

- `SetSwitch`, `SetSwitchValue`, `SetSwitchName` return `NOT_IMPLEMENTED` (`0x400` / 1024) for any valid id. ConformU treats `INVALID_OPERATION` (`0x40B` / 1035) as the wrong code here — that code is for "the device is in a state where this operation isn't allowed", not for "this device fundamentally doesn't support this operation".
- The ISwitchV3 async surface follows what the spec requires of a switch whose `CanAsync` is false. Every member validates the id first, so out-of-range ids return `INVALID_VALUE` (1025) on every async method.
  - `CanAsync(valid_id)` returns `false`.
  - `SetAsync`, `SetAsyncValue` and `StateChangeComplete` return `NOT_IMPLEMENTED`.
  - `CancelAsync` succeeds as a no-op, since ISwitchV3 makes it mandatory ("must not throw a MethodNotImplementedException"). The crate's default for it is `NOT_IMPLEMENTED`, which is off-spec.
  - With `StateChangeComplete` unavailable, `DeviceState` omits `StateChangeComplete{n}`, as ASCOM's read-all rules require. ConformU notes each omission as `INFO`.
- Every write method still runs the `ensure_connected!` guard first, so a disconnected client always sees `NOT_CONNECTED` (1031) regardless of id or method.

### Scale calibration

The switch reports the raw count, with no raw-to-volts conversion: the PDF gives no scale factor, and there is no schematic for the input divider. Two designs fit once the Falcon has been bench-measured:

1. Replace the raw-ADC switch with a calibrated `Input Voltage (V)` switch using a hard-coded scale derived from the bench measurement. Simplest if the conversion is firmware-stable.
2. Add `voltage_scale: f64` and `voltage_offset: f64` to the rotator config and report `volts = raw * scale + offset`. Lets the operator re-calibrate without a code change.

### Reads

`VS` is issued on demand inside `GetSwitchValue(0)`. `FA` is issued on demand inside `GetSwitch(1)` / `GetSwitchValue(1)` and shares its parse path with `Rotator.IsMoving` — both route through `FalconManager::read_status()`, and the `last_limit_detected` edge tracker fires from there regardless of which device initiated the read.

## Configuration

```json
{
  "serial": {
    "port": "/dev/ttyUSB0",
    "baud_rate": 9600,
    "timeout": "2s"
  },
  "server": {
    "port": 11118,
    "bind_address": "0.0.0.0",
    "auth": {
      "username": "observatory",
      "password_hash": "$argon2id$v=19$m=19456,t=2,p=1$..."
    }
  },
  "rotator": {
    "name": "Pegasus Falcon Rotator",
    "unique_id": "",
    "description": "Pegasus Astro Falcon Rotator (firmware >= 1.3)",
    "enabled": true
  },
  "switch": {
    "name": "Pegasus Falcon Status",
    "unique_id": "",
    "description": "Pegasus Falcon Rotator status sensors (voltage + limit-hit)",
    "enabled": true
  }
}
```

| Section | Field | Description | Default |
|---|---|---|---|
| `serial` | `port` | Serial port path | `"/dev/ttyUSB0"` on Unix, `"COM3"` on Windows (placeholder — edit to the real port) |
| `serial` | `baud_rate` | Baud rate | `9600` |
| `serial` | `timeout` | Serial read/write timeout (`humantime`) | `"2s"` |
| `server` | `port` | HTTP server port | `11118` |
| `server` | `bind_address` | Interface to bind (`0.0.0.0` listens on all interfaces) | `"0.0.0.0"` |
| `server` | `discovery_port` | Alpaca UDP discovery responder port (opt-in; normally `32227`). Absent/`null` disables discovery — many rusty-photon servers on one host would collide on the shared port | _absent_ (disabled) |
| `server` | `tls` | Optional `rusty-photon-tls` block | none |
| `server` | `auth` | Optional `rp-auth` block | none |
| `rotator` | `name` | ASCOM device name | `"Pegasus Falcon Rotator"` |
| `rotator` | `unique_id` | Stable ASCOM UniqueID (see [Device identity](#device-identity-uniqueid)) | _minted UUIDv4 on first run_ |
| `rotator` | `description` | Device description | `"Pegasus Astro Falcon Rotator (firmware >= 1.3)"` |
| `rotator` | `enabled` | Whether to register the Rotator device | `true` |
| `switch` | `name` | ASCOM device name for the Switch | `"Pegasus Falcon Status"` |
| `switch` | `unique_id` | Stable ASCOM UniqueID for the Switch (see [Device identity](#device-identity-uniqueid)) | _minted UUIDv4 on first run_ |
| `switch` | `description` | Switch description | `"Pegasus Falcon Rotator status sensors (voltage + limit-hit)"` |
| `switch` | `enabled` | Whether to register the Switch device | `true` |

The `server` block is the shared `AlpacaServerConfig` from
`crates/rusty-photon-server-config`: `port`, `bind_address`
(default `0.0.0.0`), optional `discovery_port`, and optional `tls`/`auth`.
Absent `tls`/`auth` means plain, unauthenticated HTTP.

Every block (`Config` and each nested config struct) rejects unknown keys at deserialize (`deny_unknown_fields`), so a typo or a key removed by a schema change fails loudly at load instead of being silently ignored.

### Device identity (UniqueID)

Each device's `unique_id` is its stable ASCOM **UniqueID**. The driver mints a
fresh **UUIDv4** for the rotator and for the status switch on first run (via the
shared `rusty-photon-config` crate), persists them to the resolved config file,
and **never overwrites** an existing id — so identities are globally unique and
stable across restarts, as the ASCOM spec requires. First run **creates the
config file** (at `--config`, else the platform default —
`~/.config/rusty-photon/pa-falcon-rotator.json` on Linux,
`%PROGRAMDATA%\rusty-photon\pa-falcon-rotator.json` on Windows) if it is
absent. Leave `unique_id` empty (or omit it) to have one
minted; set it explicitly only to migrate a known id.

If the file leaves out the `rotator` or `switch` section entirely, the bootstrap copies it in from
the defaults before minting, so it arrives with its `name` and `description`.
The bootstrap writes the file only when the result loads. A file the driver
would refuse (an unknown key, a section missing a required field) is left byte
for byte as it was, and the start fails with
`config file <path> is valid JSON but not a valid configuration: <detail>`. See
[docs/crates/rusty-photon-config.md](../crates/rusty-photon-config.md).

### CLI Arguments

| Argument | Description |
|---|---|
| `-c, --config` | Path to configuration file |
| `--port` | Serial port path (overrides config) |
| `--server-port` | Server port (overrides config) |
| `-l, --log-level` | Log level: `trace`, `debug`, `info`, `warn`, `error` |
| `--service` | Hidden: run as a Windows service (passed by the Windows service control manager; no-op on other platforms) |

`pa-falcon-rotator doctor [--config <file>] [--json]` diagnoses this service's
own config read-only without starting it — see
[doctor.md §Per-service doctors](doctor.md). Top-level flags cannot be
combined with the subcommand (the mixed form would silently ignore them).

### Setup pages

The driver configures itself through the HTML pages the Alpaca Management
API defines, served by the driver itself behind its own TLS and Basic Auth:

| Path | Holds |
|------|-------|
| `/setup` | The server page: the `serial` section, the `server` section (port, bind address, discovery port; `tls` is file-only), the **Security** section (username, password, repeat → `server.auth`), and the device list linking to each device's page. |
| `/setup/v1/rotator/0/setup` | The rotator's page: the `rotator` section alone — name, description, `enabled`, and `unique_id` under a collapsed Identity disclosure. |
| `/setup/v1/switch/0/setup` | The status switch's page: the `switch` section alone, the same fields. |

Both answer `GET` with the form and `POST` with the save. The pages are
rendered and saved by the shared
[`rusty-photon-setup`](../crates/rusty-photon-setup.md) crate, which
[`dsd-fp2.md`](dsd-fp2.md) "Setup Pages" describes in full (what a page
shows, the save, the in-process reload); this driver supplies only its
config type, its validation and normalization, which section each device
edits (`device_sections` in `setup.rs`), its one secret
(`server.auth.password_hash`), and which fields its command-line flags pin
(`serial.port` by `--port`, `server.port` by `--server-port`). A pinned field shows the running value, disabled, and a save
never persists it. A save of one page never alters another page's
section. The pages work whether or not a device is `Connected`.

The driver has no custom Actions: `SupportedActions` is empty on every
device and every `Action` answers `ACTION_NOT_IMPLEMENTED`.

#### Validation rules

| Field | Rule |
|-------|------|
| `serial.port` | non-empty (trimmed by `normalize`) |
| `serial.baud_rate` | `> 0` |
| `serial.timeout` | `> 0` |
| `rotator.unique_id`, `switch.unique_id` | non-empty (each device's stable ASCOM `UniqueID`) |
| `server.auth` | a username needs a password, submitted or already stored; the repeat must match |

A save that changes a field persists atomically and fires the one in-process
reload, whichever page it came from; `main.rs` runs under
`ServiceRunner::with_reload().run_with_reload(...)`, which tears the old server
down (releasing the shared serial port) and rebuilds from the freshly-persisted
file. The BDD suite runs the server in-process, which cannot reload itself,
so `setup_pages.feature` spawns the mock-feature binary instead.
`restart.feature` and `auth.feature` spawn it too: the restart routes exist
only where `main.rs` wires them.

## Module Structure

```
services/pa-falcon-rotator/
├── src/
│   ├── lib.rs              # ServerBuilder, BoundServer
│   ├── main.rs             # CLI entry point; lifecycle owned by `rusty-photon-service-lifecycle::ServiceRunner`
│   ├── config.rs           # Config types + JSON loading
│   ├── error.rs            # FalconRotatorError (via rusty_photon_driver::driver_error!)
│   ├── setup.rs            # ConfigurableDriver impl behind the setup pages (validation, device_sections)
│   ├── rotator_device.rs   # ASCOM Device + Rotator trait impl + its setup page
│   ├── switch_device.rs    # ASCOM Device + Switch trait impl (voltage + limit) + its setup page
│   ├── codec.rs            # FalconCodec + FalconResponse + FalconCodecError
│   ├── serial.rs           # FalconTransportFactory (TransportFactory over open_serial_port)
│   ├── mock.rs             # MockFalconTransportFactory (feature = "mock")
│   ├── protocol.rs         # Command enum + response parsers + validate_echo
│   ├── manager.rs          # FalconManager wrapping SharedTransport<FalconCodec> + driver-side state
│   ├── sync_record.rs      # The sync-offset record beside the config file
│   └── units.rs            # SkyDegrees / MechanicalDegrees / SyncOffset / Steps + frame algebra
├── tests/
│   ├── bdd.rs              # cucumber entry point (harness = false)
│   ├── bdd/
│   │   ├── world.rs        # FalconWorld
│   │   └── steps/
│   │       ├── mod.rs
│   │       ├── connection_steps.rs
│   │       ├── metadata_steps.rs
│   │       ├── position_steps.rs
│   │       ├── movement_steps.rs
│   │       ├── halt_steps.rs
│   │       ├── reverse_steps.rs
│   │       ├── sync_steps.rs
│   │       └── status_switch_steps.rs
│   ├── features/
│   │   ├── connection_lifecycle.feature
│   │   ├── metadata.feature
│   │   ├── position_reads.feature
│   │   ├── movement.feature
│   │   ├── halt.feature
│   │   ├── reverse.feature
│   │   ├── sync_offset.feature
│   │   └── status_switch.feature
│   ├── property_tests.rs         # proptest round-trip on FalconStatus wire format
│   └── conformu_integration.rs   # ASCOM Rotator + Switch conformance (self-skips without CONFORMU_PATH)
└── examples/
    ├── config-linux.json
    ├── config-macos.json
    └── config-windows.json
```

## Connection Lifecycle

**A Falcon absent at service start.** `ServerBuilder::build()` runs the start before it binds. A start that fails — the port absent or held by another process, a device on it that does not answer the handshake as a Falcon, a malformed answer or none — is logged as a warning naming the port and the cause, and the service binds and serves both devices as not connected: `Connected` reads `false`, every read and write answers `NOT_CONNECTED`, and nothing retries in the background. The Falcon may be unplugged or unpowered whenever its rig is idle, and a service that exited instead would be restarted every few seconds until it answered. The service reads the [sync-offset record](#the-sync-offset-record) when it builds its manager, before the start and whatever the device does, and neither a start nor a connect writes it or sends anything for it: the offset is in force from the first connect.

1. Client `PUT /connected?Connected=true` on either device.
2. The device's `set_connected(true)` first runs `FalconManager::ensure_serving`, which calls the shared crate's `start_at_connect` ([The device side](../crates/rusty-photon-shared-transport.md#the-device-side)). On a transport no start has published it runs the start the service start runs: `FalconTransportFactory::open` (through the shared `open_serial_port`, wrapped in a `SerialFrameTransport` with `\n` framing), the handshake below, and the reconnect supervisor, so once the Falcon is present the transport serves as though the start at service start had succeeded. While the Falcon stays away the connect answers `NOT_CONNECTED` — `the Falcon on <port> is unavailable: <cause>` — the transport stays unstarted, and the next connect tries again. `start_at_connect` serialises the starts, so two devices connecting at once run one start between them. A transport that has started is never started again by a connect: while it reconnects to a rotator that has gone, `set_connected(true)` is refused with `NOT_CONNECTED` naming the port, so a connect that succeeds reads back as connected. Otherwise the device's `set_connected(true)` takes the device's session-slot write lock and (if the slot is currently empty) calls `FalconManager::acquire`, which takes a session from `transport().acquire()` and counts the client.
3. `SharedTransport::acquire()` bumps the refcount and hands back a session. It does **not** open the port: the start has opened it. The port stays open for the life of the service, and only a reconnect runs the handshake again.
4. The handshake below is what ran at the start — the service's, or the connect's that started the transport — and runs again on each reconnect, not on every connect. Sequential, and a failure at a start leaves the transport unstarted rather than half-connected. It reads, and its one write, `DR:0`, only stops: no start sends a move, a sync of the device's counter or an EEPROM write. A start also runs the last-disconnect hook on the fresh port, which sends nothing:
   - `F#` → expect `FR_OK` ack.
   - `FV` → log firmware version at `info!`.
   - `DR:0` → force derotation off (known state regardless of how the device was last left; stop-class, which is why it is allowed on a path that re-runs on every glitch — see [De-rotation](#de-rotation)).
   - `FA` → smoke-test the response shape (parsed but not stored — there is no cache).
   - `VS` → smoke-test the voltage response shape.
   - Initialises `last_limit_detected` to `None` so the first `read_status` after the handshake triggers the rising-edge log if `limit_detect` is high.
5. The device's session slot stores the returned `Session<FalconCodec>`. `Connected` reads true while the slot holds a session and the transport reports `is_available()`.
6. A `set_connected(true)` call on the *other* device bumps the shared refcount without re-running the handshake; a repeated call on a device already connected does nothing. A device that holds a session through a reconnect keeps it, and reads connected again once the rotator answers.
7. `set_connected(false)` takes the slot lock and calls `FalconManager::release`, which closes the session (`session.close().await`) and propagates any error. On the 1→0 transition `SharedTransport` runs the last-disconnect hook, which sends nothing and asserts the [no-client state](../crates/rusty-photon-shared-transport.md#the-no-client-state) at once; the port stays open until the service stops.
8. A release that leaves no client on either device clears `target_position` and resets the `last_limit_detected` edge tracker, whatever the state of the link. The count and the reset happen under one lock that `acquire` also takes, so a client connecting at the same moment starts after the reset, with no stored target. A disconnect that leaves the other device connected clears nothing: that client still reads both. The sync offset is never reset here ([The sync-offset record](#the-sync-offset-record)). Every handshake, at every start and on each reconnect, also resets the edge tracker.

**Restart on request.** The service serves `POST /service/v1/restart`
and `GET /service/v1/instance` beside the Alpaca API, behind the same
auth and TLS. A restart request stops the service as a shutdown does: it
closes its devices within 10 s and exits with code 75, which its service
manager restarts it on ([rusty-photon-service-lifecycle § Restart on
request](../crates/rusty-photon-service-lifecycle.md#restart-on-request)).

## Move Lifecycle

For each of `Move(delta)`, `MoveAbsolute(skyDeg)`, `MoveMechanical(mechDeg)`:

1. Reject with `NOT_CONNECTED` if `connected() == false`.
2. For `Move(delta)`, the driver issues `FA` (through `FalconManager::read_status`) first to read the current `position_in_deg` so the relative move can be computed against the live mechanical angle. `MoveAbsolute` / `MoveMechanical` need no read.
3. Compute the mechanical target (per the [mapping table](#ascom-rotator-mapping)).
4. Quantise to the `MD:nn.nn` wire precision and normalise into `[0.0, 360.0)`.
5. Through the held `Session<FalconCodec>` (whose request holds the shared transport's [command lock](../crates/rusty-photon-shared-transport.md#the-command-lock) for the exchange), issue `MD:<wire>` and validate the echo (`MD:<wire>`).
6. Store the **wire-quantised** sky-coordinate target via `FalconManager::set_target_position` (a near-boundary input like `359.999` lands on the wire as `MD:0.00`, so the stored target tracks what the device was actually told to reach — not the raw input).
7. Return `Ok(())` to the client (ASCOM `Move*` returns immediately; the move is asynchronous).
8. Move completion is reported by `IsMoving` reads — each one issues a fresh `FA`. `target_position` survives completion so `TargetPosition` reads stay populated until `Halt`, the next `Move*`, or a disconnect that leaves no client on either device.

`Halt()` issues `FH`, validates the `FH:1` echo, then clears `target_position`.

## Error Model

Matches the qhy-focuser / ppba-driver precedent for cross-driver consistency: only the error variants ASCOM clients actually distinguish on get their own codes; everything else collapses to `INVALID_OPERATION`.

| Driver error variant | ASCOM error code | Triggering conditions |
|---|---|---|
| `NotConnected` | `NOT_CONNECTED` (`0x407`) | Any property/method called while `connected() == false` |
| `Unavailable { port, source }` | `NOT_CONNECTED` (`0x407`) | `Connected = true` when the start it runs fails (the port absent or held, a device that does not answer the handshake as a Falcon), or while the transport reconnects to a lost Falcon. The message names the port and carries the cause: `the Falcon on <port> is unavailable: <source>` |
| `InvalidValue(msg)` | `INVALID_VALUE` (`0x401`) | Client supplied `NaN` / non-finite angle to `Move*` / `Sync`; switch id ≥ `MaxSwitch` on any Switch method |
| n/a (Switch capability gap) | `NOT_IMPLEMENTED` (`0x400`) | `SetSwitch` / `SetSwitchValue` / `SetSwitchName`, and `SetAsync` / `SetAsyncValue` / `StateChangeComplete` (every switch has `CanAsync = false`), on the read-only Status Switch device. `CancelAsync` is mandatory and succeeds — see [Write surface](#write-surface-read-only-device) |
| All others | `INVALID_OPERATION` (`0x40B`) | `ConnectionFailed`, `SerialPort`, `Timeout`, `Io`, `InvalidResponse`, `ParseError`, `Communication`, `SyncNotSaved` (`Sync` could not write [the sync-offset record](#the-sync-offset-record)) |

## MVP Scope

In scope:

- Connect / disconnect, and the handshake (`F# → FV → DR:0 → FA → VS`) at service start — or at a client's connect when the Falcon was absent then — and on every reconnect.
- `Position`, `MechanicalPosition`, `IsMoving`, `Reverse`, `TargetPosition` reads on the Rotator device — each backed by a live serial command.
- `MoveAbsolute`, `Move`, `MoveMechanical`, `Halt`.
- `Sync` as a driver-side offset, kept in [a record](#the-sync-offset-record) beside the config file so it survives a restart.
- `Reverse` writes via `FN:b` with EEPROM-wear protection (read-then-write-if-different).
- Status Switch device: two read-only switches (voltage raw ADC + limit-hit boolean), each read on demand.
- ConformU compliance for both `IRotatorV4` and `ISwitchV3`.
- BDD scenarios mirroring each feature area listed in [Module Structure](#module-structure).

Not implemented (see [Follow-ups](#follow-ups)):

- De-rotation (no ASCOM mapping; it needs a Custom Action or a derotator-flavoured device).
- Voltage raw-to-volts scale calibration (the Switch reports the raw ADC count; see [Scale calibration](#scale-calibration)).
- Internationalisation of the CLI, which `ppba-driver` has through `rusty-photon-i18n`.

## Testing

Per [`docs/skills/testing.md`](../skills/testing.md):

- **BDD** (cucumber-rs, primary): one feature file per concern in `tests/features/`. Most scenarios run the `ServerBuilder` **in-process** on an ephemeral port and drive the registered devices through Alpaca HTTP clients (`AlpacaClient::get_devices`). The world holds an `Arc<MockFalconTransportFactory>` shared with the `SharedTransport`, which lets step bodies (a) seed mock state — reported mechanical position, voltage, `motor_reverse`, `limit_detect` — and (b) assert on the wire-level `command_log` for contracts like "F# is the first command" or "no SD was issued". The setup-page, restart and auth scenarios spawn the mock-feature binary through `ServiceHandle` instead, and so do the scenarios that start the service with its Falcon unpowered: the mock is powered only while the file `PA_FALCON_ROTATOR_MOCK_POWER_FILE` names exists, so the `tests/bdd.rs` entry point is the `bdd_infra::bdd_main!` macro (see [`testing.md` §5.2](../skills/testing.md#52-entry-point-structure)). Tag any in-flight scenario with `@wip` while its implementation lands; strip the tag in the same commit that turns the scenario green.
- **Unit tests** (`#[cfg(test)]` in `src/`): protocol serialisation, `FA` response parsing (happy path + every failure mode in the [error table](#error-model)), config defaults, sync-offset arithmetic, the sync-offset record (its name, reading and writing), normalisation rules, and the `limit_detect` rising-edge rule (`is_limit_detect_rising_edge`, exhaustive over all six `previous × current` combinations). The `warn!` the edge drives is deliberately **not** asserted via a captured-event subscriber — see [`testing.md` §6.8](../skills/testing.md#68-do-not-assert-on-captured-tracing-events); the mock-backed tests assert the `last_limit_detected` tracker instead.
- **Property tests** (`proptest`): `FalconStatus` wire-format round-trip — serialise a randomly-generated status with `format!`, parse the result back through `FalconStatus`'s `FromStr` impl, and assert field-by-field equality. Pins the parser against any future format-string drift.
- **Server tests** (`#[cfg(feature = "mock")]`, `tests/test_lib.rs`): bind the `ServerBuilder` on `127.0.0.1:0` with the `MockFalconTransportFactory` and assert the management surface — `/management/v1/description` responds, `/management/v1/configureddevices` lists both Rotator and Switch when enabled, and disabling `switch` registers only the Rotator. Each test sets `discovery_port = None` and binds its own OS-assigned port, so the tests share nothing and run in parallel.
- **ConformU** (`tests/conformu_integration.rs`; self-skips unless `CONFORMU_PATH` names a ConformU binary, so it is inert in the ordinary suites and runs in the nightly `conformu.yml` rotation): runs ConformU's **full** test set against the binary with the `mock` feature through `bdd_infra::run_conformu`, mirroring `ppba-driver` / `qhy-focuser`. Each test passes a `bdd_infra::FullRunSettings` of timeouts only — the rotator run lowers `RotatorTimeout` to 30 s, the switch run lowers `SwitchReadDelay` / `SwitchWriteDelay` to 50 / 100 ms — so the Switch run includes ConformU's switch **write** tests (`SetFullTest()` forces `SwitchEnableSet` on). Registered under `[package.metadata.conformu]`.

## Follow-ups

What the driver deliberately leaves undone — not open design questions — and the shape each would take.

1. **Voltage scale calibration.** Switch `0` exposes the raw ADC count. Once the Falcon has been bench-measured against a known supply rail, replace the raw-count switch with a calibrated `Input Voltage (V)` switch using either a hard-coded scale or `voltage_scale` / `voltage_offset` config fields.
2. **ADC width.** Switch `0`'s `MaxSwitchValue = 1023` assumes a 10-bit ADC. If hardware characterisation finds a wider range (12-bit / 16-bit), widen the metadata.
3. **De-rotation surface.** `DR` is forced off by the handshake and never exposed. If a real demand emerges, the natural designs are a Custom ASCOM `Action` ("StartDerotation"/"StopDerotation"), an additional read/write Switch, or a separate device alongside the existing two.
4. **Falcon Rotator v2.** This design targets the discontinued v1 hardware. If a v2 ever lands on this codebase, expect a fresh PDF + a partial protocol divergence.

## References

- **Pegasus Astro Falcon Serial Command Table** (firmware ≥ v1.3, Sep 2020): `https://pegasusastro.com/wp-content/uploads/2022/05/Falcon_Serial_Command_Table.pdf`
- **Falcon Rotator product page**: `https://pegasusastro.com/products/falcon-rotator/`
- **ASCOM IRotatorV4 spec**: <https://ascom-standards.org/newdocs/rotator.html>
- **`ppba-driver` design doc**: [`ppba-driver.md`](ppba-driver.md) — the architectural template.
- **`qhy-focuser` design doc**: [`qhy-focuser.md`](qhy-focuser.md) — the closest behavioural analogue (single moving device with `IsMoving` + `Position`).
