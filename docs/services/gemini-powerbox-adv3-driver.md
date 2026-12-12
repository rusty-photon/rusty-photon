# Gemini Power & Data Hubs Advanced 3 Driver

ASCOM Alpaca Switch and ObservingConditions driver for the Gemini Astro
Power & Data Hubs Advanced 3 (the box identifies itself on the wire as
`GeminiPowerBoxPlusAdv3`; the vendor's ASCOM driver is named
`GeminiPowerAndDataHubAdv3`).

Everything this document states about the wire was either read from the
two open-source drivers named under [Sources](#sources) or measured against
the dev box's own unit (firmware 308), and the document says which.

## Overview

The Advanced 3 is a 12 V power and USB distribution box: five 12 V outputs
(one always on, four switched), two dew-heater channels with a PID
auto-dew mode, six switchable USB ports (two USB 3.2 Gen1, four USB 2.0),
an ambient temperature/humidity sensor and a lens-temperature probe, and
input-voltage / output-current / output-power telemetry. This service
exposes it as an ASCOM Alpaca **Switch** device (26 switches) and an
**ObservingConditions** device (temperature, humidity, dewpoint), in the
shape [`ppba-driver`](ppba-driver.md) and [`upbv2-driver`](upbv2-driver.md)
established: one serial port, the shared transport crate, a read-only
handshake, a poll loop into a cache, operator labels, setup pages.

It is a **separate service**, not a mode of either Pegasus driver and not a
"Gemini" driver for the whole product family. The command language is
Gemini's own `>X#` / `*X…#` family, which the vendor also uses on its flat
panels and its focuser — different devices with different command sets and
a different baud rate — and the PowerBox & Hub Mini v2, whose status frame
is unknown. The reasons [`upbv2-driver`](upbv2-driver.md#overview) gives
against one binary for two power boxes apply unchanged: a shared command
enum is a tenet 2 hazard, and `ServerBuilder::build()` registers the
device set before any handshake, so a binary cannot pick its devices by
model. The reuse that matters is at crate level
(`rusty-photon-shared-transport`, `-server-config`, `-config`, `-driver`,
`-rolling-stats`, `-service-lifecycle`, `-setup`, `-tls`, `rp-auth`, `-i18n`,
`-doctor-checks`).

## Hardware

What the vendor's product page states
(https://geminiastro.cc/products/powerbox-adv3), kept here because the
vendor publishes no manual:

| Item | Vendor statement |
|------|------------------|
| Input | 12 V DC, 10 A total across all channels |
| DC1 | always-on 12 V output behind an ideal diode (backflow protection) |
| DC2–DC5 | 12 V outputs, each switchable in software; overcurrent, undervoltage and over-temperature protection with automatic restart |
| DEW6, DEW7 | PWM outputs 0–100 %, each switchable to plain DC; automatic PID control from the two sensors |
| USB A, B | USB 3.2 Gen1 (5 Gbps), switchable |
| USB C–F | USB 2.0, switchable |
| USB power | 5 V / 8 A from a synchronous buck regulator |
| Sensors | AHT20 ambient temperature and humidity (±0.5 °C, ±3 % RH) on the "Temp" port; DS18B20 lens-surface probe on the "Dew Temp" port |
| Telemetry | input voltage, total output current, instantaneous power |
| Firmware | upgradeable over USB with the vendor's `FirmwareUpgradeTool` |

The two sensors work as a pair: the auto-dew mode is a PID loop that holds
the lens probe's temperature above the dew point the AHT20 yields. Auto
mode is only meaningful with both attached.

### Device identity

Transcribed from the dev box's bus on 2026-10-26 (sysfs `idVendor`,
`idProduct`, `manufacturer`, `product`, `serial`), as
[doctor](doctor.md#the-derived-catalog) requires — never from a protocol
reply:

| Property | Value |
|----------|-------|
| Control channel | QinHeng CH340 USB-serial bridge, `1a86:7523` |
| USB product descriptor | `USB Serial` (manufacturer string empty, **no serial number**) |
| Linux by-id link | `usb-1a86_USB_Serial-if00-port0` |
| Serial settings | 19200 baud, 8N1 |
| Firmware baseline | 308 (`3.0.8`). 309 fixes DS18B20 probe detection, but the vendor publishes no Advanced 3 image for its `FirmwareUpgradeTool` (checked 2026-10-26), so the dev box's unit stays on 308 and the driver treats 308 as the firmware there is |
| `pkg/doctor.toml` | `usb_vendor = "1a86"`, `usb_product = "7523"`, **no `usb_model`** |

The hub enumerates as several USB functions at once: a VIA Labs VL817 hub
(`2109:0817` on the USB 3 bus, `2109:2817` on the USB 2 bus), a second
`1a86:8091` hub, a VIA `2109:8817` billboard device, and the CH340. Only
the CH340 carries the control channel.

Two consequences of the CH340's stock descriptor:

- **doctor declares no `usb_model`.** `USB Serial` names the bridge chip,
  not the instrument — the same situation as `qhy-focuser`'s `GD32-CDC_ACM`
  and `star-adventurer-gti`'s `STM32 Virtual ComPort`
  ([doctor.md](doctor.md#the-derived-catalog)). The `hardware.usb-device`
  check therefore means "a CH340 is on the bus", which is the honest
  statement; the handshake below is what tells a Gemini hub from any other
  CH340 device.
- **The by-id link is not unit-specific.** Every CH340 without a serial
  number — the Gemini Motorized Flat Panel V3 and the Gemini focuser
  included — gets the same `usb-1a86_USB_Serial-if00-port0` name, and udev
  keeps only one of them. On a rig with one such device that link is the
  right `serial.port`, and the Linux default: it follows the hub when its
  USB side re-enumerates and the kernel hands it another `ttyUSBn`
  ([error behaviour](#error-behaviour)). A rig with two such devices
  configures a `/dev/serial/by-path/…` link (stable per physical USB port)
  instead — not the raw node, which is not found again after a
  re-enumeration.

On Windows the vendor's download page says the CH341SER driver "must be
installed first during initial setup"; the hub then appears as a COM port.
The driver does not bundle it.

## Device protocol

### Link and framing

| Item | Value | Source |
|------|-------|--------|
| Serial | 19200 baud, 8N1, DTR and RTS asserted. This driver sets neither line: Linux raises both as the port opens, Windows leaves both low, and the hub answers either way ([What the wire actually does](#what-the-wire-actually-does)) | both drivers; measured |
| Command | ASCII `>X…#` followed by `\n` | both drivers (the vendor's uses `SerialPort.WriteLine`; INDI sends `\r\n`); measured with `\n` |
| Reply | ASCII `*X…#` where `X` echoes the command letter; **no line ending after `#`** | measured: frames arrive back to back, `…P#*G…` |
| Frame terminator for `SerialFrameTransport` | `#` | follows from the above |
| Set commands | produce **no reply** | both drivers |

The box speaks 19200 only. The configuration has no `baud_rate` key: a
field whose single valid value is fixed by the firmware would be a trap, and
`deny_unknown_fields` makes the key a load error if someone adds it.

### Commands

| Command | Reply | Meaning |
|---------|-------|---------|
| `>H#` | `*HGeminiPowerBoxPlusAdv3#` | Identity. Compared verbatim. |
| `>V#` | `*V<nnn>#` | Firmware as a 3-digit integer: `308` is 3.0.8. |
| `>G#` | `*G<frame>#` | Full status frame ([layout](#status-frame-g)). |
| `>O<n>#` | none | Output `n` on, `n` = 1..11 ([numbering](#output-numbering)). |
| `>C<n>#` | none | Output `n` off. |
| `>X<pct>#` | none | DEW6 manual duty, 0..100. |
| `>Y<pct>#` | none | DEW7 manual duty, 0..100. |
| `>Z10#` / `>Z11#` | none | DEW6 disabled / enabled (acts in Auto and Switch modes). |
| `>Z20#` / `>Z21#` | none | DEW7 disabled / enabled. |
| `>M10#` / `>M11#` / `>M12#` | none | DEW6 mode Auto / Manual / Switch. |
| `>M20#` / `>M21#` / `>M22#` | none | DEW7 mode Auto / Manual / Switch. |

#### Output numbering

| `n` | Output |
|-----|--------|
| 1 | DC1 — always on. **Never sent** by this driver (see below). |
| 2–5 | DC2–DC5, 12 V switched |
| 6–11 | USB A–F |

The dew channels are numbered 6 and 7 on the box's panel and in the
vendor's names (`DEW6`, `DEW7`), but on the wire they are channel `1`
(`>Z1x#`, `>M1x#`, `>X`) and channel `2` (`>Z2x#`, `>M2x#`, `>Y`). Outputs
6–11 of `>O`/`>C` are the USB ports, not the dew channels. The protocol
module owns this mapping so no caller ever composes an output number.

#### Commands the driver never sends

| Command | Why |
|---------|-----|
| `>O1#`, `>C1#` | DC1 is sold as always-on and the vendor's own driver never addresses it. What the firmware does with output 1 is unknown, and nothing on the ASCOM surface needs it. |

### Status frame (`>G#`)

The reply to `>G#` is one frame of seventeen fields. Every field is a
number followed by a **suffix tag letter**; the numeric fields are
fixed-width with leading spaces. Tags repeat — `C` occurs three times
(fields 8, 9 and 15), `A`, `M`, `D` and `T` twice each — so the parser
consumes the fields **in order**, each up to its expected tag, the way the
INDI driver does, not by splitting on the tag alphabet or by looking a tag
up.

Captured from the dev box's unit (firmware 308) rather than copied from
either driver:

```
*G1111D111111U1A1T1A1M1B1M100C100C 23.25S 24.47T 67.76H 18.12D12.2V 0.02C  0.36P#
```

| # | Tag | Field | Value above | Notes |
|---|-----|-------|-------------|-------|
| 0 | `D` | DC2–DC5 state | `1111` | one digit per output, `1` = on |
| 1 | `U` | USB A–F state | `111111` | one digit per port |
| 2 | `A` | AHT20 attached | `1` | `0`/`1` |
| 3 | `T` | DS18B20 attached | `1` | `0`/`1` |
| 4 | `A` | DEW6 enabled | `1` | the `>Z1x#` flag |
| 5 | `M` | DEW6 mode | `1` | `0` Auto, `1` Manual, `2` Switch |
| 6 | `B` | DEW7 enabled | `1` | |
| 7 | `M` | DEW7 mode | `1` | |
| 8 | `C` | DEW6 duty | `100` | percent |
| 9 | `C` | DEW7 duty | `100` | percent |
| 10 | `S` | lens temperature | ` 23.25` | °C, DS18B20 |
| 11 | `T` | ambient temperature | ` 24.47` | °C, AHT20 |
| 12 | `H` | humidity | ` 67.76` | % RH, AHT20 |
| 13 | `D` | dew point | ` 18.12` | °C, computed by the hub |
| 14 | `V` | input voltage | `12.2` | V, one decimal |
| 15 | `C` | output current | ` 0.02` | A |
| 16 | `P` | output power | `  0.36` | W |

The frame is 81 bytes, which is 42 ms on the wire at 19200 baud — long
enough that it arrives from the kernel in several reads, and long enough to
matter for the write path below.

Sanity checks on the capture: 24.47 °C at 67.76 % RH gives a Magnus dew
point of 18.1 °C, which is what field 13 says, so the `T`/`H`/`D` trio is
the AHT20 and `S` is the probe. Current and power are *not* one
measurement in two units: this frame carries 0.02 A against 0.36 W, which
no 12.2 V supply reconciles, while later frames in the same run carry
0.03 A / 0.36 W, 0.04 A / 0.50 W and 0.06 A / 0.72 W, which do (about
12 W per ampere). The two fields are sampled or rounded separately, so the
driver publishes each as read and derives neither from the other.

### What the wire actually does

Measured on 2026-10-26 against the dev box's unit with a read-only probe
that sent only `>H#`, `>V#` and `>G#` (`/dev/ttyUSB0`, Linux `ch341`
driver, 19200 8N1, DTR and RTS raised). Everything in this section is an
observation; the drivers' claims it confirms or contradicts are named.

- **Identity and firmware.** `>H#` answered `*HGeminiPowerBoxPlusAdv3#`
  118 ms after the send; `>V#` answered `*V308#`. The dev box's unit runs
  the oldest firmware the vendor accepts.
- **A `>G#` is answered at once.** The frame's first byte arrived 21–67 ms
  after the send, on every attempt, with no echo of the command and no
  line ending.
- **The hub streams frames on its own once asked.** Nothing arrived during
  three seconds of silence after the open. After the first `>G#` reply the
  hub emitted a `*G` frame every **3.000 s**, unprompted, for as long as the
  probe listened — the behaviour AlpacaBridge found on firmware 309. A
  later `>G#` is answered immediately **and the periodic frame still comes
  on the old schedule**: the stream keeps one phase (every frame in the run
  landed at the same offset modulo 3 s) and a request does not re-phase it.
- **The CH340's DTR edge does not reset this unit.** Measured here:
  closing with DTR held and reopening, closing with DTR dropped and
  reopening — in all four open/close cycles the stream continued on its
  original phase, the next frame arriving within 0.5 s of the open. A
  reset would have stopped the stream (it needs a fresh `>G#` to arm) and
  the phase would have moved. The driver therefore does nothing special
  with DTR or `HUPCL`; the `>H#` retry below is the only concession to a
  unit that might behave differently.
- **The hub answers with DTR and RTS low.** Measured on 2026-11-18 on
  Windows 11, the dev box's unit's CH340 passed through to a virtual
  machine (WCH's CH341SER driver, 3.9.2024.9), where the port opens with
  both lines low: the startup handshake, every Switch and ObservingConditions
  read and 30 s of a connected client's polls all answered, with no error.
- **A command interrupts a periodic frame.** Measured when the driver
  first connected to the same unit, later on 2026-10-26, with the hub
  still streaming from the probe above: the first
  `>H#` was answered 118 ms later by one 89-byte chunk,
  `*G1111D…19.86D12*HGeminiPowerBoxPlusAdv3#` — the periodic frame the hub
  was sending stopped after 63 of its 81 bytes, and the identity reply
  followed in the same bytes with no terminator between them. A reply
  therefore begins at the **last** `*` of what the terminator delivers, and
  the codec parses from there; nothing a reply carries contains a `*`, so
  the rule is exact.
- **The driver against the same unit, 2026-10-26.** Read-only but for
  one write: the handshake took
  `>H#` in 118 ms (the glued chunk above, again), `>V#` in 176 ms with one
  streamed `*G` frame skipped under the budget before `*V308#`, and `>G#`
  in 49 ms. All 26 switches and the three sensor properties read as the
  frame said (26.08 °C, 70.46 % RH, 20.28 °C dew point, lens 24.50 °C,
  12.2 V, 0.04 A, 0.50 W). One write, `>X100#\n>G#\n` with DEW6 already
  Manual at 100 % — a no-op for the heater — was answered by one frame in
  200 ms with nothing skipped: the firmware takes the second command of a
  buffer, so the two-request fallback is not needed for the reply. Whether
  the set itself is applied is what a value change shows, which this write
  did not make and the write probe below does.
- **The write probe, 2026-10-26.** Sixteen sets to the same unit, each in
  one buffer with a `>G#` behind it, every byte timestamped
  ([record](../validation/2026-10-26-gemini-powerbox-adv3-driver-adv3-linux/README.md#the-write-probe)).
  A bare `>G#` drew its whole
  frame 49 ms after the send; a set with its `>G#` drew the frame 123–125
  ms after the send, which with the frame's 42 ms on the wire puts the
  hub's first byte about 80 ms after a set. `>C3#\n>G#\n` drew a frame
  with DC3 off and `>O3#\n>G#\n` one with it on again, so the second
  command of a buffer is applied before the frame is composed.
  `>X50#` and `>X100#` in Manual were each reflected in field 8 by the
  frame behind them; `>M12#`, `>M10#` and `>M11#` in field 5,
  `>Z10#`/`>Z11#` in field 4 in Switch, Auto and Manual alike, the duty
  field in Manual staying as it was.
  In Auto, field 8 kept the manual duty for some twenty seconds and then
  showed the loop's own output — `0`, the lens being 4 °C above the dew
  point — and a `>X30#` sent in Auto showed `30` for one frame before the
  loop overwrote it; switching back to Manual **left the duty at the
  loop's last value**, not at any duty written earlier. Three of the
  sixteen sets were followed first by a periodic frame showing the state
  *before* the set: each had gone out 104–109 ms before that frame's last
  byte, so the frame's first byte landed some 65 ms *after* the set, yet
  the frame predated it. The reply proper followed 85 ms behind, showing
  the set applied. The write path's second look exists for exactly this
  frame, and the window is about 110 ms per 3 s period — about one write
  in twenty-seven.
- **The hub's state when found.** DC2–DC5 all on, USB A–F all on, both
  sensors attached, both dew channels **Manual at 100 %**, 12.2 V in,
  0.02–0.06 A. AlpacaBridge reports the same dew state on power-up
  ("both dew channels came up Manual at 100 %"), which is the state both
  units were found in, not a default they return to: **the hub keeps every
  output and dew setting across a power cycle**. DC3 and USB A off, DEW6
  at 50 % in Switch mode and disabled, set before a 14 s cut, were all in
  the first frame after it, and the hub sent nothing on its own for the
  12 s before the first `>G#`: a power-up disarms the stream, which a
  port close does not
  ([power probe](../validation/2026-10-26-gemini-powerbox-adv3-driver-adv3-linux/README.md#item-5-output-state-across-a-power-cycle),
  2026-10-27). So **a heater
  plugged into DEW6 or DEW7 runs at whatever its channel last held — 100 %
  Manual on a unit nobody has changed — from the moment the hub powers up
  until some client changes it.** That is a property of the hub, not of
  this driver, and the operator needs to know it.
- **A frame that is not text, once.** At the driver's first start on
  2026-11-03, with the hub streaming since an earlier session, a chunk
  read while the first `>H#` waited carried a byte that is not UTF-8 at
  its third position. Its bytes were not logged; a start a moment later,
  on the same port with nothing else holding it, read every reply clean.
  Line noise as the port opens and a streamed frame the open garbled are
  the candidates, and neither has been reproduced deliberately. The
  handshake skips such a frame ([Handshake](#handshake)).

### Sources

Neither the vendor nor anyone else publishes a protocol document. Two
independent reverse-engineered drivers agree with each other and with the
capture above:

- **INDI**, `drivers/power/indi-gemini-pbh/` in `indilib/indi`, merged
  2026-08-30 ([INDI pull request 2469](https://github.com/indilib/indi/pull/2469)),
  GPL-2.0-or-later, validated on firmware 308 hardware. Its
  `parseStatusPayload` is the in-order, per-tag parser described above.
  Its usage guide carries the sensor-presence rule for Auto mode and the
  firmware gate (308 rejected below, 309 recommended for a DS18B20
  detection fix).
- **AlpacaBridge** (`open-astro/AlpacaBridge`),
  `AlpacaCore/external/Gemini/PowerDataHubAdv3-protocol.md`, a summary of
  the vendor's own Windows ASCOM driver
  (`ASCOM.GeminiPowerBoxPlusAdv3.Switch.dll` v2.6.0206, decompiled),
  confirmed on firmware 309 hardware on 2026-09-08. It is the source for
  the vendor's switch surface, the output numbering, and the vendor
  driver's own behaviours (2 s post-open sleep, exact identity compare,
  refusal below 308, fire-and-forget sets, forcing a channel to Manual
  when a sensor is missing).

No code is taken from either; the protocol is a wire format, and both
sources are cited so a later reader can check a claim against them.

## ASCOM device set

| Device | Status |
|--------|--------|
| Switch | MVP |
| ObservingConditions | MVP |

One serial port, one command stream, sensors reachable only through the
hub: the hardware forces the two devices into one service, exactly as
[`upbv2-driver`](upbv2-driver.md#ascom-device-set) argues for the two
Pegasus boxes.

## Switch mapping

**MaxSwitch = 26.** Ids are contiguous from zero and stable; the enum
variant order is not the id (`SwitchId::info().id` is), matching the
siblings. The table is ordered the way the box's panel is: DC outputs, USB
ports, dew channels, then telemetry.

### Writable (CanWrite = true, with the dew exceptions below)

| Id | Name | Command | Min | Max | Step | Notes |
|----|------|---------|-----|-----|------|-------|
| 0 | `DC1` | — | 0 | 1 | 1 | **Read-only, always 1.** The always-on rail; listed so the panel is complete and its connector can be labelled. |
| 1–4 | `DC2` … `DC5` | `>O2#`/`>C2#` … `>O5#`/`>C5#` | 0 | 1 | 1 | |
| 5–10 | `USB A` … `USB F` | `>O6#`/`>C6#` … `>O11#`/`>C11#` | 0 | 1 | 1 | A and B are the USB 3.2 ports |
| 11 | `DEW6 Duty` | `>X<pct>#` | 0 | 100 | 1 | writable in **Manual** mode only |
| 12 | `DEW7 Duty` | `>Y<pct>#` | 0 | 100 | 1 | writable in **Manual** mode only |
| 13 | `DEW6 Enabled` | `>Z10#`/`>Z11#` | 0 | 1 | 1 | writable in **Auto** and **Switch** modes only |
| 14 | `DEW7 Enabled` | `>Z20#`/`>Z21#` | 0 | 1 | 1 | writable in **Auto** and **Switch** modes only |
| 15 | `DEW6 Mode` | `>M10#`/`>M11#`/`>M12#` | 0 | 2 | 1 | `0` Auto, `1` Manual, `2` Switch |
| 16 | `DEW7 Mode` | `>M20#`/`>M21#`/`>M22#` | 0 | 2 | 1 | same |

### Read-only (CanWrite = false)

| Id | Name | Source | Min | Max | Step |
|----|------|--------|-----|-----|------|
| 17 | `Input Voltage` | frame 14 | 0 | 19 | 0.1 |
| 18 | `Output Current` | frame 15 | 0 | 15 | 0.01 |
| 19 | `Output Power` | frame 16 | 0 | 180 | 0.01 |
| 20 | `Temperature` | frame 11 (AHT20) | -127 | 85 | 0.01 |
| 21 | `Humidity` | frame 12 (AHT20) | 0 | 100 | 0.01 |
| 22 | `Dewpoint` | frame 13 | -127 | 85 | 0.01 |
| 23 | `Lens Temperature` | frame 10 (DS18B20) | -127 | 125 | 0.01 |
| 24 | `Ambient Sensor Attached` | frame 2 | 0 | 1 | 1 |
| 25 | `Lens Probe Attached` | frame 3 | 0 | 1 | 1 |

The voltage, current and power ceilings are the vendor driver's (19 V,
15 A, 180 W); the box is rated 10 A at 12 V. The temperature ceilings are
the sensors' own: 85 °C is the AHT20's operating maximum and 125 °C the
DS18B20's, so a probe strapped under a heater at full power — a channel left
at 100 % Manual, as both units were found — still reads inside its row. The voltage step is 0.1
because the frame carries one decimal there and two everywhere else.
Every row publishes what the frame carries: the parser neither clamps nor
range-checks, as [`ppba-driver`](ppba-driver.md#the-current-is-a-sense-count-not-amps)
decided for its sense count, so a reading outside a row's range — a 24 V
supply on the input, say — is an abnormal condition the operator sees
rather than a value hidden behind a clamp.

### Dew heaters: three switches per channel

Each dew channel has a mode, a manual duty and an enable flag on the wire,
and the mode decides which of the other two means anything:

| Mode | What the hub does | Duty switch | Enabled switch |
|------|-------------------|-------------|----------------|
| `0` Auto | PID loop holds the lens probe above the dew point | read-only: the loop's live duty, which the hub writes into the same field `>X`/`>Y` set (measured: `0` with the lens 4 °C above the dew point) | writable: `0` stops the loop, `1` runs it |
| `1` Manual | heater at the manual duty | writable, 0–100 | read-only |
| `2` Switch | heater as plain DC | read-only | writable: `0` off, `1` on |

The vendor folds duty and flag into one switch whose range changes with
the mode (0–100 in Manual, 0–1 otherwise). A switch whose
`MaxSwitchValue` moves at runtime is legal but a trap for every client
that caches metadata, so this driver keeps the three quantities as three
switches with fixed ranges and moves the *writability* instead — the
`CanWrite` pattern [`ppba-driver`](ppba-driver.md#auto-dew-behavior)
already uses for its auto-dew gate, and for the same reason: ASCOM ties
`SetSwitch`/`SetSwitchValue` to `CanWrite`, so a write to a switch that is
read-only in the current mode answers `NOT_IMPLEMENTED`, with a message
naming the mode switch to change first. The check reads the mode from the
cache and refreshes it first when the cache is empty, as the PPBA does.

Rules for the mode switch:

- A write of `0` (Auto) while either sensor's attached flag is `0` is
  refused with `INVALID_OPERATION` naming the missing sensor, and nothing
  is sent. The vendor's driver instead forces such a channel back to
  Manual behind the operator's back; an explicit refusal tells them why.
- A write is confirmed against the readback frame like every other write
  ([below](#writes-are-confirmed-against-a-fresh-frame)). If the firmware
  declines a mode — AlpacaBridge notes the vendor driver re-sends `>M10#`
  when the frame does not show Auto — the mismatch is reported, not hidden.
- **The mode is never persisted by this driver and never re-applied.** The
  vendor driver remembers the mode in its own settings and pushes it on
  every connect; that is actuation on connect
  ([tenet 3](../workspace.md#project-tenets)) and is exactly what this
  driver does not do. A hub power cycle keeps the mode, the flag and the
  duty each channel held when the power went
  ([What the wire actually does](#what-the-wire-actually-does)), and the
  driver reports what it finds.

`DEW6 Enabled` is deliberately not named "on": in Auto mode a `1` means
the loop is running, and the heater may well be at 0 % because the lens is
already warm enough.

A channel switched from Auto back to Manual keeps **the loop's last duty**,
not a duty written before Auto was entered (measured 2026-10-26: Manual
resumed at the `0` the loop had reached). The hub has one duty register
per channel and both the loop and `>X`/`>Y` write it, so an operator who
wants a particular manual duty writes the mode first and the duty after.

The enabled flag persists across modes the same way (measured 2026-10-27:
a channel disabled in Switch mode and then set to Manual read `Enabled 0`
in Manual, and the hub took a `>Z11#` there). `DEWn Enabled` stays
read-only in Manual all the same — a decision, not an oversight — so an
operator who finds a channel disabled in Manual sets the flag from
Switch or Auto and returns to Manual. Whether the flag gates the heater in
Manual was not measured: no heater was attached.

### Sensor presence and the absent-sensor sentinel

The frame says whether each sensor is attached (fields 2 and 3), and the
driver believes the flag over the number. When a flag is `0`:

- the ObservingConditions device receives **no sample** for that sensor's
  properties, and the first frame whose AHT20 flag reads `0` **clears**
  the three averaging windows, so ambient temperature, humidity and
  dewpoint read `VALUE_NOT_SET` from that poll on — not a mean of samples
  taken before the sensor went away, served for up to `AveragePeriod`
  longer. Sampling resumes, into empty windows, with the first frame whose
  flag is `1` again. Nothing in ObservingConditions follows the probe;
- the matching Switch rows read a **sentinel**: `-127` for the three
  temperature rows and `0` for humidity. A Switch has no "not set", so the
  row must carry some number. The sentinel is a value no working sensor
  produces in air — `-127` is below either sensor's range, and `0` % RH is
  the AHT20's floor — placed inside the row's declared range so a client
  that checks readings against `MinSwitchValue` does not reject it, and
  the flags (switches 24 and 25) are there so a client can tell it from a
  reading rather than chart it. This substitutes a value for a reading
  the frame does not carry; it is not a clamp of one it does, which the
  no-clamp rule under *Read-only* above forbids. `-127` is the DS18B20
  library convention for a disconnected probe, which is why the
  temperature rows declare `-127` as their minimum;
- that sensor's fields need not hold a number — and nor need they while
  the flag reads `1`, since 3.0.8 can misreport a probe as attached
  ([Device identity](#device-identity)). A sensor field (10–13) ends at
  its own tag rather than at the next upper-case letter, and whatever sits
  there that is not a finite number — `nan`, `NaN`, `ovf`, blanks — is a
  reading the frame does not carry, never a parse error, so no
  placeholder can fail every frame and with it the handshake. A field
  with no reading makes its Switch row read the sentinel and gives
  ObservingConditions no sample (the window ages out on its own if that
  persists); a finite number is kept, and the flag says what it means.
  The state and electrical fields stay strict.

What the firmware writes into fields 10–13 while a sensor is unplugged is
a bare `0`, no padding, in each field the sensor would fill, and nothing
else in the frame changes: `…C 24.06S0T0H0D…` with the AHT20 out,
`…C0S 25.13T 71.55H 19.63D…` with the probe out, `…C0S0T0H0D…` with both
out
([sensor probe](../validation/2026-10-26-gemini-powerbox-adv3-driver-adv3-linux/README.md#item-3-the-frame-with-a-sensor-unplugged),
2026-10-27). The AHT20's flag dropped in the same frame as its fields; the
probe's transitions were not seen in-stream, since its jack resets the
hub's USB side, which the AHT20's connector does not. The mock writes the
same. A `0` is a finite number — a working sensor gives it at 0 °C — so
the parser keeps it, and it is the flag that makes the rows read the
sentinel and the windows take no sample; the tolerance for non-numbers
stays for whatever 3.0.8 leaves in a field it misreports as attached.

### Operator labels

A port number is what the box knows; what is plugged into it is what the
operator knows. `switch.labels` carries that fact across, with the shape and
the three rules [`upbv2-driver`](upbv2-driver.md#operator-labels)
documents (keys are built-in names, a label needs content, the 26 names
stay unique) and the same shared `SwitchLabels` type.

```json
"switch": {
  "name": "Gemini Advanced 3 Switch",
  "labels": {
    "DC2": "Mount",
    "DC5": "Camera",
    "DEW6": "Guide scope heater",
    "USB A": "Imaging camera"
  }
}
```

The labellable names are the **connectors**: `DC1` … `DC5`, `DEW6`, `DEW7`,
`USB A` … `USB F`. A label follows its connector's rows: labelling `DEW6` as
`Guide scope heater` renames `DEW6 Duty`, `DEW6 Enabled` and `DEW6 Mode` to
`Guide scope heater Duty` / `Enabled` / `Mode`, the way a UPBv2 port label
renames the port's current and overcurrent rows. `DC1` is read-only but it
is a connector, so it takes a label. The telemetry and sensor rows keep
their names. `GetSwitchDescription` is untouched and still names the
physical connector.

Labels are edited in the file and applied by a reload; `SetSwitchName`
stays `NOT_IMPLEMENTED`, as in the siblings.

## Connect, handshake and polling

Tenet 3 (**no actuation on connect**) governs this box as directly as it
governs the UPBv2: almost every write it accepts is a power or heater
change. Therefore:

- The handshake is **read-only**: `>H#` → `>V#` → `>G#`. It validates the
  unit, gates the firmware, and seeds the cache. It re-runs on every
  reconnect after a serial glitch, so it must stay read-only by
  construction.
- A setup-page save never pushes output states or dew modes to the hub.
- No boot-state command exists in this protocol, so there is no path by
  which a configured state could reach the hardware; the dew mode is not
  stored by the driver at all ([above](#dew-heaters-three-switches-per-channel)).
- The DTR edge on open was measured harmless on the dev box's unit
  ([What the wire actually does](#what-the-wire-actually-does)).

The service runs that handshake once at startup, before it binds. A start
that fails — the port absent or held, a device the handshake refuses (a
flat panel, another Gemini power box, firmware below 308, no identity
reply), a malformed first frame — is logged as a warning naming the port
and the cause, and the service binds and serves both devices as not
connected: `Connected` reads `false`, every read and write answers
`NOT_CONNECTED`, and nothing retries in the background. A client's
`Connected = true` on either device runs the start again, through the
shared crate's `start_at_connect`, which serialises the starts: once the
hub is present and passes the handshake the transport serves as though the
boot start had succeeded, reconnect supervisor included, and while the
start still fails the connect answers `NOT_CONNECTED` naming the port and
the cause ([The device side](../crates/rusty-photon-shared-transport.md#the-device-side)).
The start a connect runs is the same read-only handshake, so a connect
switches nothing. The hub may be off whenever its rig is idle, and a
service that exited instead would be restarted every few seconds until it
answered.

A transport that has started is never started again by a connect: while it
reconnects to a hub that has gone, `Connected = true` is refused with
`NOT_CONNECTED` naming the port (the same `start_at_connect`), so a connect
that succeeds reads back as connected. A device that holds a session keeps
it, and reads connected again once the hub answers.

A hub that is powered with every output off is a normal, connectable
state; the driver reports it and changes nothing.

### Handshake

1. `>H#`. The reply must be `*HGeminiPowerBoxPlusAdv3#`, compared
   verbatim. Any other `*H…#` reply is returned to the handshake as an
   identity and refused by name: `*HGeminiPowerBox…#` as "a Gemini power
   box, but not the Advanced 3", `*HGeminiFlatPanel…#` as the vendor's
   flat panel, any other `*H` text quoted as it came. A device that
   answers without a `*H` prefix — another CH340 device on a shared by-id
   link, say — is not named: its frames are `Unrelated`, the request skips
   them, and the start fails as "no Gemini identity reply on `<port>`",
   with the skipped frames in the `wire recv` trace log. The guard matters
   because every Gemini CH340 device enumerates identically
   ([Device identity](#device-identity)).
   A frame that does not decode while `>H#` waits — a byte after its `*`
   that is not text, or a `*G` frame that does not parse — is skipped
   the same way, its bytes and the decode error in a `debug!` event.
   This is the first request after the port opens, so line noise as it
   opens, or a streamed frame the open garbled, lands here
   ([observed once](#what-the-wire-actually-does)). Skipping the frame
   lets the request read on to a reply behind it, and costs nothing when
   the garbled frame was the reply itself: the request then times out,
   and the timeout draws the retry below, as silence does. A frame that
   decodes as another device's identity is still refused by name.
   If no `*H` reply arrives within `serial.timeout`, the driver waits 2 s
   and sends `>H#` once more before failing — the vendor driver's flat 2 s
   post-open sleep, spent only when needed. The dev box's unit answers at
   once; the retry covers a unit that does reset on the DTR edge.
2. `>V#`. Below 308 the start is refused, naming the version read and
   the vendor's upgrade tool; the frame layout is only known for 3.0.8 and
   later and both open-source drivers refuse likewise. 308 connects with a
   `debug!` noting that 309 fixes DS18B20 detection — not a warning,
   because the vendor publishes no image to move to
   ([Hardware](#hardware)), so there is nothing for the operator to act
   on. The value is kept for `DriverInfo`.
3. `>G#`. The first frame seeds the cache. A reply that is not a parseable
   `*G` frame fails the start.

A refusal here fails the start as an absent hub does: at boot it is the
warning, and at a client's connect it is the `NOT_CONNECTED` answer, naming
the port with the refusal as its cause
([above](#connect-handshake-and-polling)).

### The poll loop lives with the stream

Once armed, the hub streams a frame every 3 s whether or not anyone reads
it. The driver **does not consume the stream as its poll**; it discards it
and asks for a fresh frame on its own cadence. The reason is the shared
transport's request model — one command, one lock, read until the matching
reply — which gives every sibling its cache-refresh semantics and its
write-then-readback guarantee. A streamed frame sitting in the kernel
buffer would otherwise be taken as the answer to a `>G#` sent seconds
later, and after a write it would show the state *before* the write.

So every request that expects a `*G` frame is preceded by a **discard of
the input buffer**: the codec's `discard_before_send` answers `true` for
`>G#` and for every set command, and the shared crate then drops what
is buffered on the input side right before the command goes out
([The command lock](../crates/rusty-photon-shared-transport.md#the-command-lock)).
`>H#` and `>V#` go out without one: neither reply can be mistaken for a
streamed frame, and the skip budget covers a frame that arrives first.
The BDD mock's discard drops its queued unsolicited frames.

What can still precede the real reply after a discard: the tail of a frame
that was mid-flight when the buffer was cleared (it does not start with
`*`), at most one whole periodic frame whose first byte landed after the
discard, and a frame the hub cut short to answer, which arrives glued to
the reply in one chunk ([measured](#what-the-wire-actually-does)). The
codec takes the reply from the last `*` in the chunk and sorts it by its
letter. Only the reply is read as text: the bytes ahead of that `*` — a
cut frame, or noise as the port opens — are never decoded, so a byte
there that is not text costs nothing. `*G`, `*H` and `*V` are parsed. A
reply with a byte after its `*` that is not text is an
`InvalidResponse`, and a `*G` frame that fails to parse — a tag out of
sequence, a wrong digit count, a bad number — is a `ParseError`. Either
way the request fails at once, the cache is untouched, and nothing
reconnects, because the shared crate treats a codec error as the
device's answer, not as a lost link
([Reconnect](../crates/rusty-photon-shared-transport.md#reconnect)).
The one exception is `>H#`, which skips such a frame instead
([Handshake](#handshake)): the codec names it
through `Codec::skip_undecodable`, whose default, off, every other
request keeps. Anything else — a frame without a leading `*`, whatever
its bytes, or a `*` with another letter — decodes into an `Unrelated`
response rather than an error, and `matches` rejects `Unrelated` and any
`*G` frame when the request was not for one, so the request loop skips
it. `max_skip` is 2.
A malformed reply therefore costs one failed request, never a 3 s wait
for the next periodic frame and the reconnect that a 2 s timeout would
bring.

The poll loop then is: every `serial.polling_interval` (default 5 s),
discard, `>G#`, parse, store in the shared `CachedState`. Reads are served
from the cache; a poll that fails to parse leaves the cache untouched and
logs at `debug!`; a poll that times out is a transport error and the
shared crate's supervisor reconnects, re-running the read-only handshake
([Reconnect](../crates/rusty-photon-shared-transport.md#reconnect)).

### The cache keeps the frame read last

Every frame is stored with the instant it was read off the wire
([Wire timing](../crates/rusty-photon-shared-transport.md#wire-timing))
in the shared crate's `Stamped<T>`, which refuses a frame read before the
one the cache holds
([Stamped values](../crates/rusty-photon-shared-transport.md#stamped-values)).
Such a frame is dropped whole, sensor samples included. Without the
stamp, a poll whose task is slow to run again — a loaded host — could
store the frame it read just before a write after the write's confirmed
frame, and a read straight after the confirmed write would report the
written switch at its old value until the next poll. The handshake, the
poll, a write's readback and its second look all store through this one
rule.

### Writes are confirmed against a fresh frame

Set commands get no acknowledgement, and the frame is the only evidence a
write took. Every write is therefore **one request carrying two commands**:
the set command and a `>G#`, encoded back to back in one buffer
(`>O3#\n>G#\n`), after a discard. The response is the frame the hub
produced after acting on the set, and the driver compares the field the
write addressed with what it asked for:

- a match stores the frame in the cache and the write succeeds — so a read
  straight after a write reflects the device, as in the siblings, and a
  poll that read its frame before the write cannot put the old value back
  ([The cache keeps the frame read last](#the-cache-keeps-the-frame-read-last));
- a mismatch is asked once more (discard, `>G#`) before it is believed,
  because a periodic frame the hub starts after the set went out can
  still predate it and is then the first whole frame read. Measured on
  the dev box's unit ([write probe](#what-the-wire-actually-does)): a
  periodic frame whose first byte landed some 65 ms after the set showed
  the state before it, so the window is about 110 ms per 3 s period —
  three of sixteen probe sets, roughly one write in twenty-seven, each a
  false failure at a 2 a.m. write without the second look, which costs
  one more 125 ms;
- a mismatch that survives the second look is reported as
  `INVALID_OPERATION`, naming the switch, the value asked for and the value
  the hub reports — a tripped output that the hub refuses to turn back on
  surfaces here, not as a silent success. The second look's frame is
  stored either way: it is the hub's state, and a read after the failure
  reports what the hub reports.

Which field confirms which write:

| Write | Confirmed by |
|-------|--------------|
| DC2–DC5, USB A–F | frame 0 / 1 digit |
| `DEWn Enabled` | frame 4 / 6 |
| `DEWn Mode` | frame 5 / 7 |
| `DEWn Duty` | frame 8 / 9 — confirmed on hardware 2026-10-26: in Manual the field shows the new duty in the frame behind the set. (The INDI driver classes the manual duty as *not confirmable*; what it may have met is Auto mode, where the loop overwrites the same field — and this driver refuses a duty write outside Manual.) |

The two-commands-in-one-buffer shape, which both open-source drivers
avoid by sending sets alone, holds on the dev box's unit: every one of
the write probe's sixteen sets drew a frame showing it applied
([write probe](../validation/2026-10-26-gemini-powerbox-adv3-driver-adv3-linux/README.md#the-write-probe)).
A unit whose firmware dropped the second command would need a set command
sent on its own followed by a `>G#` request — and a set sent alone draws
no reply, which the shared transport cannot express:
`Connection::request` always reads a frame after it writes one, and a
read that times out is a transport error that reconnects. That fallback
needs a codec hook the shared crate does not have,
`Codec::expects_reply(&cmd) -> bool`, default `true`, under which the
request returns a reply-less response without reading. The set would
then take one lock cycle and the readback another, and the readback's
discard-then-second-look rule would cover the gap between them. It is not
built.

### Synchronous switches only

Every switch reports `CanAsync = false`; `SetAsync`, `SetAsyncValue` and
`StateChangeComplete` answer `NOT_IMPLEMENTED`, `CancelAsync` succeeds as a
no-op, all four check the connection and the id first, and `DeviceState`
omits `StateChangeComplete{n}` — the ISwitchV3 shape
[`ppba-driver`](ppba-driver.md#architecture) documents under "Synchronous
switches only".

### Reload gives the port back before it takes it again

Identical to the siblings: a reload (setup-page save, `SIGHUP`, SCM
`ParamChange`) drains the server, closes the transport, and rebuilds with a
fresh handshake on the same port; `shutdown()`'s explicit close and
`open_serial_port`'s bounded reopen retry are what make that work, and
`tests/reload_port_release.rs` pins it
([upbv2-driver](upbv2-driver.md#reload-gives-the-port-back-before-it-takes-it-again)).
Because the stream survives a close, the first frame after a reopen can be
a stale one; the handshake's discard-before-`>G#` covers that like any
other request.

## ObservingConditions

`Temperature`, `Humidity` and `DewPoint` are the AHT20's three values from
the poll loop, each through the shared sliding-window mean of
[`rusty-photon-rolling-stats`](../crates/rusty-photon-rolling-stats.md).
`AveragePeriod`, the meaning of zero, the floor under a short period, the
`[0, 24]` hour range, the `NaN` rejection, the `MAX_AVERAGING_PERIOD`
constant shared by the device, the manager and the setup page, and the
staleness rule (an emptied window reads `VALUE_NOT_SET`) are exactly as
[`ppba-driver`](ppba-driver.md#averageperiod-staleness-and-the-meaning-of-zero)
specifies them, and the three drivers share the one implementation in
`rusty-photon-rolling-stats`; this document does not restate them.
`TimeSinceLastUpdate` counts from the instant the frame that carried the
newest sample was read off the wire, on the monotonic clock
([Values that carry their time](../workspace.md#values-that-carry-their-time)).
With an empty sensor name it is the freshest of the
three windows, and while all three are empty it answers what one empty
window answers — the no-data value, not zero. A sample is fed only while
the AHT20's attached flag is
`1`, and a frame with that flag at `0` clears the three windows
([Sensor presence](#sensor-presence-and-the-absent-sensor-sentinel)).

The lens probe has no ObservingConditions property; it is Switch row 23.
`DewPoint` is the hub's computation, not the driver's, as with the Pegasus
boxes.

## Configuration

```json
{
  "serial": {
    "port": "/dev/serial/by-id/usb-1a86_USB_Serial-if00-port0",
    "polling_interval": "5s",
    "timeout": "2s"
  },
  "server": { "port": 11132, "bind_address": "0.0.0.0", "tls": null, "auth": null },
  "switch": {
    "name": "Gemini Advanced 3 Switch",
    "unique_id": "",
    "description": "Gemini Astro Power & Data Hubs Advanced 3 Power Control",
    "enabled": true,
    "labels": { "DC2": "Mount" }
  },
  "observingconditions": {
    "name": "Gemini Advanced 3 Weather",
    "unique_id": "",
    "description": "Gemini Astro Power & Data Hubs Advanced 3 Environmental Sensors",
    "enabled": true,
    "averaging_period": "5m"
  }
}
```

Shape, defaults and semantics follow
[`ppba-driver`](ppba-driver.md#configuration): the shared
`AlpacaServerConfig`, `deny_unknown_fields` on every block, an
empty `unique_id` meaning "mint a UUIDv4 on first run" via
`rusty_photon_config::resolve_and_init`, humantime durations, the bootstrap
that fills in an absent device section and never writes a file the driver
would refuse. Two differences:

| Field | Here |
|-------|------|
| `serial.baud_rate` | **absent**. The hub speaks 19200 only ([Link and framing](#link-and-framing)). |
| `serial.port` default | `/dev/serial/by-id/usb-1a86_USB_Serial-if00-port0` on Linux — the link every Gemini CH340 gets, which follows the hub across a USB re-enumeration; `COM3` on Windows, a placeholder the operator edits, as on macOS. On a rig with a second CH340 device, a `by-path` link ([Device identity](#device-identity)). |

| Section | Field | Description | Default |
|---------|-------|-------------|---------|
| serial | port | Serial port path | the by-id link on Linux, a placeholder elsewhere; see above |
| serial | polling_interval | Status poll interval (humantime) | `"5s"` |
| serial | timeout | Reply timeout per request (humantime) | `"2s"` |
| server | port | HTTP server port | 11132 |
| server | bind_address | Interface to bind | `"0.0.0.0"` |
| server.auth | username / password_hash | HTTP Basic Auth (optional) | — |
| switch | name, unique_id, description, enabled, labels | as `ppba-driver` | `"Gemini Advanced 3 Switch"`, minted, as shown, `true`, absent |
| observingconditions | name, unique_id, description, enabled, averaging_period | as `ppba-driver` | `"Gemini Advanced 3 Weather"`, minted, as shown, `true`, `"5m"` |

### Setup pages

The three pages `ppba-driver` serves, with the same division of labour
between the driver and [`rusty-photon-setup`](../crates/rusty-photon-setup.md):

| Path | Holds |
|------|-------|
| `/setup` | `serial` (port, polling interval, timeout), `server`, the Security section, the device list |
| `/setup/v1/switch/0/setup` | the `switch` section; `labels` named as edited in the file |
| `/setup/v1/observingconditions/0/setup` | the `observingconditions` section |

Command-line flags pin `serial.port` (`--port`), `server.port`
(`--server-port`), `switch.enabled` (`--enable-switch`) and
`observingconditions.enabled` (`--enable-observingconditions`); a pinned
field shows disabled and is never persisted. A save never pushes anything
to the hub. The driver has no custom Actions.

#### Validation rules

| Field | Rule |
|-------|------|
| `serial.port` | non-empty (trimmed) |
| `serial.polling_interval` | `> 0` |
| `serial.timeout` | `> 0` |
| `observingconditions.averaging_period` | `<= 24h`; zero allowed |
| `switch.unique_id`, `observingconditions.unique_id` | non-empty |
| `switch.labels` | the three label rules, at deserialize |
| `server.auth` | a username needs a password, submitted or stored; the repeat must match |

The interval, timeout and averaging-period rules apply when the file is
**loaded** as well: a hand-edited config that breaks one is refused at
startup, on reload and by `doctor`, naming the field, rather than starting
a service whose poll task dies on a zero interval or whose `AveragePeriod`
reads back outside ASCOM's range. The port and the ids are the start
path's — `--port` may supply the port and the bootstrap mints the ids —
and the `server.auth` rules are the form's; none of those is checked at
load, so a shipped example config with empty ids passes `doctor` before
its first start.

## Error behaviour

| Condition | Result |
|-----------|--------|
| Serial port absent at startup | A warning names the port and the cause; the service binds and serves both devices as not connected, and nothing retries in the background ([Connect, handshake and polling](#connect-handshake-and-polling)). |
| Startup handshake fails (any refusal below, no answer, or a malformed first frame) | The same: a warning naming the port and the cause, both devices served as not connected. |
| `Connected = true` while the start has not succeeded | The connect runs the start again. Once the hub answers and passes the handshake, the device connects; otherwise `NOT_CONNECTED`, naming the port and the cause (the refusal below, or the port's error), and the next connect tries again. |
| `Connected = true` while the transport reconnects to a lost hub | `NOT_CONNECTED`, naming the port; the supervisor keeps reconnecting, and a device that holds a session reads connected again once the hub answers. |
| The DS18B20's jack pulled or inserted while the hub is powered | The hub's whole USB side — the VIA Labs hub that carries USB A–F, and the CH340 with it — drops off the bus and re-enumerates about three seconds later, so anything on the hub's USB ports disconnects too (measured with no port open, not with the driver holding one). The request in flight fails as a transport error and the shared supervisor retries every 5 s with the read-only handshake; the default `by-id` link, or a `by-path` one, is found again when it returns. A raw `/dev/ttyUSBn` in `serial.port` can come back under the next number while the driver still holds the old one, and then neither the retries nor a restart finds it: point `serial.port` at a link, or re-enumerate the hub with nothing holding the port. Plug the lens probe before powering the hub. |
| `>H#` answers another `*HGeminiPowerBox…#` | The start fails: "a Gemini power box, but not the Advanced 3". |
| `>H#` answers `*HGeminiFlatPanel…#` or another `*H` text | The start fails naming the identity that answered: the port holds another Gemini device. |
| `>H#` draws no `*H` reply — silence, or frames without the prefix | One retry after 2 s, then the start fails as "no Gemini identity reply on `<port>`"; whatever did arrive is in the trace log. |
| A frame that does not decode while `>H#` waits — a byte after its `*` that is not text, or a `*G` frame that does not parse | Skipped under the skip budget (2), its bytes and the decode error in a `debug!` event; the request reads on to its `*H` reply, or times out into the retry above. |
| A reply with a byte after its `*` that is not text while `>V#`, `>G#` or a set waits | `InvalidResponse`; the request fails at once, as a `*G` frame that does not parse does. |
| `>V#` below 308 | The start is refused, naming the version and the vendor's `FirmwareUpgradeTool`. |
| `>V#` is 308 | Connects; a `debug!` notes that 309 fixes DS18B20 detection. |
| `*G` frame with a tag out of sequence, a wrong digit count, or an unparseable number | `ParseError` naming the field; cache untouched; the request fails and the poll goes on. |
| Frame not starting with `*` (a discarded frame's tail, or noise as the port opens), whatever its bytes, or a `*G` frame when another reply was asked for | Skipped under the skip budget (2); the request waits for the next frame. |
| Skip budget exhausted | The request fails as a communication error; the cache is untouched. |
| `>G#` unanswered within `serial.timeout` | Transport timeout; the shared supervisor reconnects with the read-only handshake. |
| Write to `DC1` | `NOT_IMPLEMENTED` (CanWrite false). |
| Write to `DEWn Duty` outside Manual, or `DEWn Enabled` in Manual | `NOT_IMPLEMENTED`, naming `DEWn Mode` as the switch to change first; nothing sent. |
| `DEWn Mode` written to `0` while a sensor is absent | `INVALID_OPERATION` naming the missing sensor; nothing sent. |
| Any writable switch given a value outside its range, or not a number — `DEWn Mode` outside 0–2, `DEWn Duty` outside 0–100, `2` on an output | `INVALID_VALUE`; nothing sent. A value inside the range but between steps is rounded to the nearest step (half up) and taken: ConformU writes the quarter points of every range and expects them accepted. |
| Readback frame does not show the write, twice | `INVALID_OPERATION` naming the switch, the value asked and the value reported. |
| `SetAsync`, `SetAsyncValue`, `StateChangeComplete` on a valid id | `NOT_IMPLEMENTED`; nothing sent. `CancelAsync` succeeds as a no-op. |
| Any member with an id outside 0–25 | `INVALID_VALUE` (or `NOT_CONNECTED` while disconnected), checked before `NOT_IMPLEMENTED`. |
| `SetAveragePeriod` given `NaN` or a value outside `[0, 24]` hours | `INVALID_VALUE`; windows and the recorded period untouched. |
| Read before the first successful poll | `NOT_CONNECTED`. |
| Sensor read after the window has emptied, or after a frame has shown the AHT20 absent (that frame clears the windows) | `VALUE_NOT_SET`. |

## MVP scope

**In:** Switch (26 switches), ObservingConditions (temperature, humidity,
dewpoint through the shared window), the read-only handshake with the
model and firmware gates, the discard-then-poll loop, writes confirmed
against the readback frame, operator labels, setup pages, TLS/auth, doctor
metadata, Linux/macOS/Windows packaging in the siblings' shape, BDD against
a mock that streams, ConformU on the mock, and a real-hardware record on the
dev box's unit.

**Deferred:** the PowerBox & Hub Mini v2 (a separate service when a unit
exists; its frame is unknown); `>O1#`/`>C1#`; consuming the hub's stream as
the poll instead of discarding it (a receive-only request would hold the
transport lock across the 3 s cadence and delay writes — not worth it while
a `>G#` draws its whole frame in about 50 ms, measured on the dev box's
unit); any persistence of dew modes.

## Relationship to the daily power cycle plan

The [daily power cycle plan](../plans/daily-power-cycle.md) switches
outputs at dusk and dawn. This driver exposes the outputs; the decision to
flip one belongs to `session-runner`'s night schedule, a session-runner
document or an operator's tool call, never to any connect or
supervisory path here — the same boundary
[`upbv2-driver`](upbv2-driver.md#relationship-to-the-daily-power-cycle-plan)
draws.

**Restart on request.** The service serves `POST /service/v1/restart`
and `GET /service/v1/instance` beside the Alpaca API, behind the same
auth and TLS. A restart request stops the service as a shutdown does: it
closes its devices within 10 s and exits with code 75, which its service
manager restarts it on ([rusty-photon-service-lifecycle § Restart on
request](../crates/rusty-photon-service-lifecycle.md#restart-on-request)).

## Testing

Per [testing.md](../skills/testing.md) and the `ppba-driver` precedent:
feature files under `tests/features/`, steps under `tests/bdd/steps/`, the
binary spawned with `--features mock`, unit tests inline in `src/`.

### Feature files

| Design section | Feature file | Covers |
|----------------|--------------|--------|
| Handshake | `connection_lifecycle.feature` | connect/disconnect over HTTP; a hub unpowered at start served not connected, a connect refused naming the port, and a connect once it is powered connecting; identity mismatch (flat panel, other power box, a device with no `*H` at all), the devices served not connected and a connect refused by name; firmware 307 refused at a connect, 308 and 309 connect; `>H#` retry; line noise during `>H#` — bytes that are not text glued to the reply or framed on their own, a streamed frame that is not text or does not parse — leaves the start unharmed |
| Switch mapping | `switch_metadata.feature` | 26 names, descriptions, ranges, steps, `CanWrite` per dew mode, DC1 read-only |
| Writes | `switch_control.feature` | each writable switch round-trips through the readback frame; dew mode gates; Auto refused without sensors; a readback that predates the set, rescued by the second look |
| Error behaviour | `switch_errors.feature` | the table above, row by row |
| Status frame | `sensor_readings.feature` | the pinned frame's values read back exactly; a field outside its row's range (a 24 V input) published unclamped; sentinel rows with a sensor absent |
| ObservingConditions | `observing_conditions.feature` | the three means, `AveragePeriod`, `VALUE_NOT_SET` on an empty window and on an absent AHT20 |
| Labels | `switch_metadata.feature` | a `DEW6` label renames three rows; a bad key fails the load |
| Config, setup, auth, TLS, doctor, server registration, restart on request | as the siblings' files | |

### The mock's pinned frame

`src/mock.rs` serves the frame captured from the dev box's unit, so a
scaling or field-order regression fails `sensor_readings.feature`:

```
H   *HGeminiPowerBoxPlusAdv3#
V   *V308#
G   *G1111D111111U1A1T1A1M1B1M100C100C 23.25S 24.47T 67.76H 18.12D12.2V 0.02C  0.36P#
```

The mock **streams**: after the first `>G#` it queues a frame every 3 s of
wall-clock time, and when a knob says so it also queues two
already-streamed frames behind every reply, so the discard before a poll or
a write is load-bearing on every request rather than by chance — two, so
that a broken discard fails a write on both looks instead of being rescued
by the second. Its `discard_input` drops the queue; a scenario asserts
that a write's readback is the post-write frame with those frames queued
ahead of it. Set commands change the mock's state and produce no reply;
the mock applies `>X`/`>Y` to fields 8/9 at once, as the hub does in
Manual, and runs no Auto loop. Each refusal the handshake can give has a
knob too: the service then serves both devices not connected, and the
scenario reads the refusal off a connect's `NOT_CONNECTED` answer.

Knobs reaching state the driver cannot set:

| Environment variable | Effect |
|----------------------|--------|
| `GEMINI_MOCK_FIRMWARE` | the `>V#` reply, e.g. `307` |
| `GEMINI_MOCK_IDENTITY` | the `>H#` reply, for the mismatch scenarios; a value starting `raw:` goes on the wire verbatim, a device with no `*H` at all |
| `GEMINI_MOCK_SENSORS` | two flags, `10` = AHT20 only, for the sentinel and the Auto-refusal scenarios |
| `GEMINI_MOCK_DEW_MODES` | the two mode digits at start, e.g. `01` |
| `GEMINI_MOCK_INPUT_VOLTAGE` | the input voltage the frame carries, e.g. `24.0`, for the unclamped-reading scenario |
| `GEMINI_MOCK_STALE_FRAMES` | `1`: two already-streamed frames behind every reply once armed |
| `GEMINI_MOCK_IGNORE_FIRST_IDENTITY` | `1`: the first `>H#` draws no reply within the timeout, for the retry scenario |
| `GEMINI_MOCK_STUCK_OUTPUT` | a DC output number, 2–5, the hub never switches — a tripped output, for the unconfirmed-write scenario |
| `GEMINI_MOCK_STREAMING_AT_START` | `1`: the hub is streaming when the port opens, as a unit left armed by an earlier session is |
| `GEMINI_MOCK_CUT_FRAMES` | `1`: once armed, every reply arrives glued to a periodic frame cut short after 63 bytes, as measured |
| `GEMINI_MOCK_PRE_WRITE_FRAME` | `1`: every set is answered first by the frame the hub started before acting on it, then by the post-set frame — the second look's rescue |
| `GEMINI_MOCK_LINE_NOISE` | bytes on the line ahead of the hub's first reply, `%XX` for a byte given in hex — noise as the port opens, or a streamed frame the open garbled. They are framed at each `#` as the serial transport frames them, so bytes after the last `#` arrive glued to the front of the reply |
| `GEMINI_POWERBOX_ADV3_DRIVER_MOCK_POWER_FILE` | a file the hub is powered by: while it is absent every open fails as an absent port's does, and every frame sent on an open port fails as a port that has gone does — a hub off at startup, powered by writing the file |

Each is read once at mock construction; the in-process `with_…` builders
are the unit-test equivalents. The knobs fix the sensor flags for the run,
so the mid-session unplug — a full window, then a frame with the AHT20
flag at `0`, then `VALUE_NOT_SET` at once — is a unit test on the poll
loop over a scripted mock, not a scenario.

A poll's store landing after a write's is a unit test on the poll loop
too, because the gap it needs lies after the poll's turn on the wire,
inside the driver, where no knob on a subprocess's mock reaches: the
test transport holds a poll's reply, the test holds the cache while it
lets the reply go and writes behind it, stores the write's frame first,
and then reads the cache once the poll's next request shows the poll has
stored.

### ConformU

Two Switch passes on the mock, as `ppba-driver` runs: one with both
channels in Manual (ConformU drives the duty switches 0–100 and finds the
enable switches read-only), one with both in Auto (the reverse). Both
ObservingConditions suites once. Reduced delays via
`bdd_infra::FullRunSettings` as the siblings.

On real hardware ConformU **writes every writable switch**: it turns
DC2–DC5 and USB A–F off and on, drives both dew duties across 0–100, and
cycles both modes through Auto, Manual and Switch. Run it with both
sensors plugged in, or its Auto writes are refused, and with nothing on
the DC, USB and DEW ports that minds — a camera on a USB port loses its
link, a heater on a DEW port goes to full power in Switch mode
([hardware-validation.md](../skills/hardware-validation.md) says the same
of every powerbox).

### Real-hardware validation

[2026-10-26, the dev box's unit on Linux](../validation/2026-10-26-gemini-powerbox-adv3-driver-adv3-linux/README.md):
ConformU 4.5.3, both Switch suites with both channels in Manual and again
in Auto, both ObservingConditions suites, all clean; the write probe with
its log; and the sensor and power-cycle probes of 2026-10-27 with their
logs and the kernel's record of the USB re-enumeration.

The run settles what the two open-source drivers left open — the
numbered [hardware validation list](../plans/archive/gemini-powerbox-adv3-driver-validation-record-2026-10.md#hardware-validation)
that its record and its probes refer to — and each answer is stated
where the design rests on it. The hub applies the second
command of a buffer before it composes the frame, and every output, duty,
mode and flag write shows in the frame behind it
([Writes are confirmed against a fresh frame](#writes-are-confirmed-against-a-fresh-frame)).
In Auto the duty field is the loop's live duty, and a return to Manual
keeps the loop's last value
([Dew heaters](#dew-heaters-three-switches-per-channel)). An unplugged
sensor's fields read a bare `0`
([Sensor presence](#sensor-presence-and-the-absent-sensor-sentinel)), and
the DS18B20's jack resets the hub's USB side
([Error behaviour](#error-behaviour)). The hub keeps every output and dew
setting across a power cycle
([What the wire actually does](#what-the-wire-actually-does)).

## Open items

1. **A second Gemini CH340 device on the same rig** shares the by-id name;
   the design points operators at `by-path`. Whether doctor should warn
   when two `1a86:7523` devices are present is a doctor question, and an
   open one.

## Dependencies

- `ascom-alpaca` — Alpaca server, Switch and ObservingConditions traits
- `rusty-photon-shared-transport` — refcounted transport, `open_serial_port`, and the input discard before a command (`Codec::discard_before_send`)
- `rusty-photon-rolling-stats` — the sensor means
- `rusty-photon-config`, `-server-config`, `-setup`, `-driver`, `-service-lifecycle`, `-tls`, `rp-auth`, `-i18n`, `-doctor-checks` — as the siblings
- `tokio`, `serde`/`serde_json`, `clap`, `tracing`, `thiserror`, `strum`
