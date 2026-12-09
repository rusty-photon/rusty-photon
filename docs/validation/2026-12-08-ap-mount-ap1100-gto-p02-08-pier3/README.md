# The AP1100's GTO controller on VCP4-P02-08, read directly before its upgrade

> **Reads only.** The probes sent `#`, which clears the controller's input
> buffer, and reads; nothing set, stopped, moved, parked or synced the
> mount, and no other client was connected to it.

pier3, the AP1100's rig, carries the controller that the
[plan's](../../plans/astro-physics-mount.md#staging) stage A7 upgrades to
current firmware, after the one-time firmware load Astro-Physics applies
to this controller first. Until then the controller runs `VCP4-P02-08`,
which no other record holds and the upgrade replaces. This record keeps
that firmware's replies, powered up and not initialized, over the
controller's top RS-232 port and over TCP. They are the protocol crate's
fixtures `captured/vcp4-p02-08/2026-12-08-ap1100-uninitialized-serial.replies`
and `…-tcp.replies` ([its design, § Fixtures](../../crates/ap-gto-protocol.md#fixtures)),
and what they show is in
[the command language's notes](../../references/astro-physics-gto-command-set.md#gtocp4-vcp4-p02-08-the-ap1100-uninitialized).

This is the fourth kind of record [the index](../README.md) names: a check
on a rig, its evidence the scripts as run and their output.

## What is tested

| | |
|---|---|
| Rig | pier3: Proxmox VE 9.3 on an Intel NUC7i5BNB. The serial probe runs in its Windows 11 Pro 25H2 guest (Windows PowerShell 5.1, .NET `System.IO.Ports.SerialPort`), the TCP probe on a Fedora Linux 44 host on the same network (Python 3) |
| Mount | Astro-Physics 1100GTO, GTOCP4 controller `CP4-1284` (`:G^N#` reads `1284`), firmware `VCP4-P02-08` (`:V#`), powered up and not initialized, parked by Auto-Park. No APCC, AP V2 driver or `rusty-photon` service was running: the guest's `rusty-photon` services were stopped and disabled |
| Links | Serial: an FTDI FT232R USB-to-RS-232 cable (USB `0403:6001`) in the controller's top RS-232 port, passed through to the guest as `COM3`, at 9600 8N1 with no flow control. TCP: port 23 on the controller's wired Ethernet |
| Tools | [probe-serial.ps1](probe-serial.ps1) (SHA-256 `cbd2434c…78b6205`), [probe-serial-features.ps1](probe-serial-features.ps1) (`17846077…52bab0`) and [probe-tcp.py](probe-tcp.py) (`9994f3bd…b1327d7a`), at this record's commit, run as committed; no driver |
| Time | Serial reads at 11:56:59 UTC on 2026-12-08, TCP reads at 12:09:05 UTC, the serial features read at 12:09:40 UTC |

## The probes

`probe-serial.ps1` and `probe-tcp.py` each open one connection, wait
300 ms and report anything the controller sent unprompted, send `#`, and
then send one read at a time, reading its reply up to `#` within 2 s.
Both serial probes refuse to run while any `rusty-photon` service is up. Every command is a read; the
`<cntl>` reads send the control character itself (`:G\x05E#` and so on).
`probe-tcp.py` waits a further 150 ms after each `#` for the line feed the
controller adds on the network, so its times are that wait plus the
reply's. `probe-serial-features.ps1` sends `:G_E#` and then `:G\x05E#`
over serial, after the TCP run had shown the two forms answering
differently.

The outputs are [serial.txt](serial.txt),
[serial-features.txt](serial-features.txt) and [tcp.txt](tcp.txt), each
reply escaped (`\xNN` for a byte outside printable ASCII).

## What the replies show

Both paths give the same replies, but for the clocks, which moved on
between the runs, and the line feed TCP adds.

| Read | Reply | What it shows |
|---|---|---|
| `:V#` | `VCP4-P02-08#` | A GTOCP4 on the P02 line |
| `:G^N#` | `1284#` | The controller's serial number |
| `:GOS#` | `P00000000O0000#` | Fourteen characters: parked, the RA and Dec tracking and every rate field `0`, PEM off, no fault, no button reversal, rate table 0 |
| `:GR#`, `:GD#` | `00:00.0#`, `+90*00:00#` | The uninitialized signature; the right ascension in the short form |
| `:GH#` | `0:00.0#` | The hour angle, short |
| `:GA#`, `:GZ#` | `+03*50:45.4#`, `+266*27:06.3#` | Computed from the uninitialized position |
| `:pS#` | `West#` | |
| `:GC#` | `1/1/0#` | **The date not set.** VCP4-P02-22 reads `0/0/0#` in the same state ([the A0 record](../2026-12-01-ap-mount-a0-mach1-gto-rig2/README.md)) |
| `:GL#`, `:GS#` | `17:09:53.09#`, `22:55:43.85#` | The local time is not set; the clock runs (12 min 5 s on between the serial and TCP runs, as on the host) |
| `:Gt#`, `:Gg#`, `:GG#` | `+42*38:00.0#`, `+89*25:00.0#`, `05:00:00.00#` | A site in northern Illinois at UTC−5, not pier3's: the controller has not been given this rig's site |
| `:GM#` | `00:00:00.00#` | No meridian delay |
| `:GP#`, `:GPH#`, `:GPD#` | `00:00:00.00#`, `00:00:00.00#`, `+00*00:00.0#` | The safety timer not running; its park position not set |
| `:pG#` | `OFF#` | PEM off |
| `:HRG#`, `:HDG#` | `+14*57:17.0#`, `+00*00:59.8#` | The axes' gear angles |
| `:L^R#`, `:L^D#` | `255#`, `2#` | The RA limit state reads `255`, which no document gives (they give 0, 1 and 2); the Dec limit on |
| `:AI#` | `14.0#` | The input voltage, after the controller's blocking diode |
| `:ITP#`, `:IUP#` | `23#`, `23#` | The TCP and UDP command ports |
| `:ICp#`, `:ICI#` | `<mount-address>#`, `1#` | The Ethernet address and a live link |
| `:G_E#` | `0#` | A German mount without encoders, servo motors, no modeling |
| `:G^E#` | nothing in 2 s | The control-character form of the same read is not answered, over either path; the other control-character reads (`:G^N#`, `:L^R#`, `:L^D#`) are |

On TCP every reply is followed by `\x0a`; on serial none is. Neither path
sent anything unprompted.

## The privacy scrub

The controller's address on the local network reads `<mount-address>` in
two lines of [tcp.txt](tcp.txt) (the connect line and `:ICp#`) and one of
[serial.txt](serial.txt) (`:ICp#`). The two Windows outputs have LF line
endings in the repository; nothing else is changed.

## What this leaves

Stage A7 itself: the one-time firmware load, the upgrade to current
firmware, and then A0's probe on the new firmware, its first power-up
capturing an uninitialized controller's replies on that firmware.
