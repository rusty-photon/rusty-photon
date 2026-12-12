# `ap-mount` on the AP1100's controller over its USB port: stage A7's A5

> **Nothing moved.** The service sent reads only, the mount was parked
> and not initialized throughout, and its status, position and park
> state read the same before and after.

Stage A7 of [the plan](../../plans/astro-physics-mount.md#staging) runs
A5 on the AP1100 over the controller's USB port, with the port's USB
identity read from the host's bus. This record is that run: the
controller's USB identity, `ap-mount` started on it, read over Alpaca,
connected and disconnected, and stopped. At the owner's word the run
on the development host, from the repository's checkout, counts as A5
for the AP1100, and the identity is recorded here and in the docs but
not declared in `services/ap-mount/pkg/doctor.toml`
([§ What this leaves](#what-this-leaves)).

This is the fourth kind of record [the index](../README.md) names: a
check a plan's stage asks for on a rig, its evidence the script as run,
the service's log and their output.

## What is tested

| | |
|---|---|
| Host | Fedora Linux 44 x86_64, the development host. A USB cable from the controller's own USB socket to the host |
| Mount | Astro-Physics 1100GTO, GTOCP4 `CP4-1284`, firmware `VCP4-P02-22`, powered up and not initialized, parked by Auto-Park, as [the A7 probe](../2026-12-11-ap-mount-a7-ap1100-pier3/README.md) left it. No other client |
| Service | `ap-mount` at `a7d0e4fb`, `cargo run -p ap-mount -- -c ap-mount.json`, no features, configuration [ap-mount.json](ap-mount.json) as it stands after the start minted `unique_id`: `kind: "serial"` on the port's `by-id` path at 9600, Alpaca on loopback, watchdog off, `resume_after_power_cut` false, a placeholder site |
| Script | [usb-id-check.py](usb-id-check.py) (SHA-256 `5c0d9dd4…eb4a3171`): `#`, then the reads it is given, each answered or timed out; its first run sent its default `:V#` and `:G^N#` with a 2 s wait, before the script took commands as arguments and waited 5 s |
| Time | 2026-12-11, UTC−8: plugged in 17:36:52; identity reads 17:42:22 and 17:42:30; a debug-level start 17:44:06–17:44:18; reads before 17:44:26; the trace-level run 17:44:35–17:44:54; reads after 17:45:00 |

## The controller's USB port

[usb-device.txt](usb-device.txt): the port is an **FTDI FT232R**, USB
`0403:6001`, manufacturer `FTDI`, product `FT232R USB UART`, serial
`A10K4L8G`, `bcdDevice` 6.00, bound by Linux's `ftdi_sio` as a serial
port, `/dev/serial/by-id/usb-FTDI_FT232R_USB_UART_A10K4L8G-if00-port0`.
Nothing in its descriptors names Astro-Physics: they are FTDI's defaults
for the chip, the same as a USB-to-RS-232 cable built on it (the
2026-12-08 record's, serial `A9BPAGFK`, has the same identity but for
the serial).

[id-check.txt](id-check.txt): at 9600 8N1, `:V#` answers
`VCP4-P02-22#`, so the port is the controller's. `:G^N#`, which answers
`1284#` over TCP, is not answered within 2 s or 5 s. Replies carry no
line feed.

## The service's run

[service-debug.log](service-debug.log) is a first start at debug level,
which logs no wire frames; its colour codes are stripped and nothing
else is changed. [service-trace.log](service-trace.log) is the run this
record rests on, at trace level, which logs every frame.

- **The start** sent `#`, `:V#`, `:GR#`, `:GD#`, `:GOS#`, `:G_E#`,
  `:GS#`, `:pS#`, `:GA#`, `:GZ#`, `:Gt#`, `:Gg#`, `:GC#`, `:GL#` and
  `:GG#`, read the controller as uninitialized (`:GD#` `+90*00:00#`,
  `:GC#` `0/0/0#`), the verdict the debug-level start had latched and
  logged at `warn!` (refused motion until initialized), and logged at
  `warn!` that the controller's site differs from the configured one,
  with nothing written. `:GR#` answered `00:00:00#`, long, so no `:U#`
  was sent. The debug-level start sent none either: it logs
  `the connection answers in short format; sending :U#` before every
  `:U#`, and its log has no such line. So the USB port's first `:GR#`
  read long with no `:U#` sent on it, after the
  [`:U#` over TCP](../2026-12-11-ap-mount-a7-ap1100-pier3/README.md)
  at 14:45.
- **The poll** sent `:GOS#`, `:GR#`, `:GD#`, `:GS#`, `:pS#`, `:GA#` and
  `:GZ#` each second. [wire-commands.txt](wire-commands.txt) counts every
  frame of the run: reads and `#` only.
- **Alpaca** ([alpaca-reads.txt](alpaca-reads.txt)): before a connect,
  the device's name, versions, capabilities and Actions, and
  `NOT_CONNECTED` (1031) for the mount's state. `Connected = true`,
  which sends nothing; then `AtPark` true, `Slewing` false,
  `RightAscension` 0, `Declination` 90, `SideOfPier` West (1),
  `SiteLatitude` 0, `UTCDate` refused (1035, the date not set), both
  guide rates 0.004178°/s (1.0× sidereal, as `:GOS#` reads),
  `ParkMatchesPowerUpPose` with no park record; `Connected = false`,
  which sends nothing. `Tracking` reads true: `:GOS#` carries the
  sidereal rate in its RA field beside the parked state.
- **Before and after** ([before.txt](before.txt),
  [after.txt](after.txt)): `:GOS#` `P29000232O000039#`, `:GR#`
  `00:00:00#`, `:GD#` `+90*00:00#`, `:GZ#` `+270*00:00.0#`, `:pS#`
  `West#` and `:GC#` `0/0/0#` read the same; `:GA#` moves 0.2″
  (`-39*53:37.9#`, `-39*53:37.7#`) between reads, as it moves in the A7
  probe.
- **Shutdown** on Ctrl+C sent nothing.

The commands: [alpaca-reads.sh](alpaca-reads.sh) made
[alpaca-reads.txt](alpaca-reads.txt);
`python3 -I usb-id-check.py <by-id path> 9600 ':GOS#' ':GR#' ':GD#' ':GA#' ':GZ#' ':pS#' ':GC#'`
made [before.txt](before.txt) and [after.txt](after.txt); and
`grep 'wire send' service-trace.log | sed -E 's/.*bytes=//' | sort | uniq -c | sort -rn`
made [wire-commands.txt](wire-commands.txt).

`ap-mount doctor --config ap-mount.json` passes (`config.full-shape`
ok, exit 0). Central doctor's checks for an installed service do not
apply to a run from the checkout.

## What this leaves

A5 is done for the AP1100: the service serves the parked, uninitialized
controller over its USB port and sends it only reads. The controller's
USB identity is FTDI's generic `0403:6001` with FTDI's own descriptors,
so `pkg/doctor.toml` declares none: a declared identity would take any
FT232R cable for the controller, and would fail a controller served
through its RS-232 port by an adapter built on another chip. Doctor
checks the configured serial node: a Linux `by-id` path names the
chip's serial, a `COMn` or `/dev/ttyUSB0` only a port that is present.
A5 ran from the checkout, not an install: plain HTTP on loopback, the
watchdog off, no `doctor --fix`. Left of A7: A6 on sky.
