# The AP1100's GTO controller on VCP4-P02-22, read directly after its upgrade: stage A7's probe

> **Reads only, and one format switch.** The probes sent reads, `#`
> (which clears the controller's input buffer) and, at the owner's word,
> one `:U#`, which selects long format for the port it arrives on, until
> the controller's power is cycled as Astro-Physics' command language has it, and changes nothing about
> the mount. Nothing set, stopped, moved, parked or synced the mount, and
> no other client was connected to it.

Stage A7 of [the plan](../../plans/astro-physics-mount.md#staging)
upgrades the AP1100's controller to current firmware and runs A0's probe
on it, its first power-up on the new firmware capturing an uninitialized
controller's replies. The controller ran `VCP4-P02-08` before the
upgrade ([the 2026-12-08 record](../2026-12-08-ap-mount-ap1100-gto-p02-08-pier3/README.md));
it now runs `VCP4-P02-22`, the firmware rig2's controller runs. This
record keeps that firmware's replies, powered up and not initialized,
over TCP port 23, UDP port 23 and HTTP. The TCP and UDP replies are the
protocol crate's fixtures
`captured/vcp4-p02-22/2026-12-11-ap1100-uninitialized-tcp.replies` and
`…-udp.replies`
([its design, § Fixtures](../../crates/ap-gto-protocol.md#fixtures)),
and what they show is in
[the command language's notes](../../references/astro-physics-gto-command-set.md#gtocp4-vcp4-p02-22-the-ap1100-uninitialized).

This is the fourth kind of record [the index](../README.md) names: a check
a plan's stage asks for on a rig, its evidence the scripts as run and
their output.

## What is tested

| | |
|---|---|
| Rig | pier3: Proxmox VE 9 on an Intel NUC7i5BNB. `ap-gto-probe.ps1` runs in its Windows 11 Pro 25H2 guest (Windows PowerShell 5.1), `probe-tcp.py` on a Fedora Linux 44 host on the same network (Python 3) |
| Mount | Astro-Physics 1100GTO, GTOCP4 controller `CP4-1284` (`:G^N#` reads `1284`), firmware `VCP4-P02-22` (`:V#` over each path), powered up after the upgrade and not initialized, parked by Auto-Park. No APCC, AP V2 driver or `rusty-photon` service is connected to it |
| Links | TCP port 23, UDP port 23 and HTTP port 80 on the controller's wired Ethernet. The controller's USB port is not cabled |
| Tools | In the guest: rig2's A0 probe, [ap-gto-probe.ps1](../2026-12-01-ap-mount-a0-mach1-gto-rig2/ap-gto-probe.ps1) (SHA-256 `03b5a4fe…8a56fa`, which each `run.log` names), with its [test-fakes.ps1](../2026-12-01-ap-mount-a0-mach1-gto-rig2/test-fakes.ps1) (`8c6400a5…d0281`), each run as committed. On the Linux host: the 2026-12-08 record's [probe-tcp.py](../2026-12-08-ap-mount-ap1100-gto-p02-08-pier3/probe-tcp.py) (`9994f3bd…b1327d7a`), run as committed from the repository's checkout, which adds the reads the 2022 command language gives beyond the probe's list; and this record's [after-u.py](after-u.py) (`ff758570…1df963af` as committed, `ee2dffc7…88b6e95cd1766` as run, the two differing only in the controller's address, written into the script as run and taken as its argument as committed). No driver |
| Time | 2026-12-11, rig time (UTC−8): the snapshot at 14:38:07–14:38:40, `probe-tcp.py` at 14:39:30, the long-format run at 14:45:00–14:45:21, `after-u.py` at 15:05:22 |

## Procedure

1. `ap-gto-probe.ps1` and `test-fakes.ps1` are copied to the guest, with
   the A0 record's `apcc-log-extract.ps1` that `test-fakes.ps1` runs, and
   their SHA-256 checked against the commits above.
2. `test-fakes.ps1` runs against its loopback fakes: 93 of its 94 checks
   pass. The one that fails reads the host's APCC log, and this guest
   has no APCC.
3. A dry run of the probe over the three paths, which opens nothing.
4. The snapshot over TCP, UDP and HTTP, one after another:

   ```
   powershell -NoProfile -ExecutionPolicy Bypass -File .\ap-gto-probe.ps1 -TcpHost <mount> -UdpHost <mount> -HttpHost <mount> -ControllerNote "the AP1100 GTO" -Note "uninitialized after the firmware upgrade, no APCC" -RecordPath docs/validation/2026-12-11-ap-mount-a7-ap1100-pier3 -OutDir .\a7-uninit
   ```

5. `probe-tcp.py <mount> 23` from the Linux host: `#`, then its 31 reads
   on one connection, the same command list as on VCP4-P02-08.
6. At the owner's word, a TCP snapshot with the long-format switch,
   which sends `:U#` once after the snapshot's reads and reads `:GR#` and
   `:GD#` again:

   ```
   powershell -NoProfile -ExecutionPolicy Bypass -File .\ap-gto-probe.ps1 -TcpHost <mount> -AllowLongFormatSwitch -ControllerNote "the AP1100 GTO" -Note "uninitialized after the firmware upgrade, no APCC, with the long-format switch" -RecordPath docs/validation/2026-12-11-ap-mount-a7-ap1100-pier3 -OutDir .\a7-uswitch
   ```

7. From the Linux host, [after-u.py](after-u.py): `:GR#`, `:GD#` and
   `:GS#` each on a new TCP connection, the same three and `:V#` on one
   connection, and `:GR#` over HTTP, which shows whether step 6's `:U#`
   holds beyond its connection. Its output is [after-u.txt](after-u.txt).
   The script is kept as run but for the controller's address, which it
   now takes as its argument.

## Outputs

| Folder or file | What it is |
|---|---|
| [snapshot/](snapshot/) | Step 4: `run.log`, `exchanges.tsv` and a `.replies` file per path, in the formats [the A0 record § Outputs](../2026-12-01-ap-mount-a0-mach1-gto-rig2/README.md#outputs) gives |
| [tcp.txt](tcp.txt) | Step 5's output |
| [long-format-switch/](long-format-switch/) | Step 6: the same three files for one path, two snapshots |
| [after-u.txt](after-u.txt) | Step 7's output |

The probe names its `.replies` files `<date>-rig2-<state>-<path>`, and
their `source:` lines name the record's folder without the subfolder they
sit in here; the files are kept as written. The `state:` line reads
`parked`, the probe's reading of `:GOS#`; the crate's fixtures name the
state `uninitialized`, which the replies show.

## What the replies show

The probe's 24 reads answer on each of the three paths, the same but
for the clocks, which run between the reads, and `:GA#` over HTTP,
`-39*53:38.4#`, one tenth of an arcsecond from the `-39*53:38.3#` the TCP
and UDP reads give before it and the long-format run gives seven minutes
after it. The further reads of `probe-tcp.py` and `after-u.py` went over
TCP, and `after-u.py`'s `:GR#` over HTTP too.

| Read | Reply | What it shows |
|---|---|---|
| `:V#` | `VCP4-P02-22#` | The current firmware, as rig2's |
| `:G^N#` | `1284#` | The controller's serial number |
| `:GOS#` | `P29000232O000039#` | Sixteen characters, as rig2's VCP4-P02-22 reads at its power-up (`P29000272O000039#`): parked by Auto-Park, the RA tracking field `2` (sidereal) beside the parked state, as rig2's, no Dec motion, **guide rate 1.0×**, the GTOCP4's power-up default by the 2022 command language, centering rate 400–600× (rig2's read 1.0×), slew rate 1200×, PEM off, no fault. VCP4-P02-08 read fourteen (`P00000000O0000#`) |
| `:GR#`, `:GD#` | `00:00.0#`, `+90*00:00#` | The uninitialized signature; the right ascension in the short form before any `:U#` |
| `:GR#` after `:U#` | `00:00:00#` | **Long, whole seconds**, on that connection and, 20 minutes later, on new TCP connections and over HTTP (step 7): one `:U#` holds for its TCP connections and its HTTP interface, for 20 minutes on record with the power not cycled, and until the power is cycled as Astro-Physics' command language has it (UDP is not read after it), as rig2's `00:00:00#` after APCC's `:U#` reads. Before it, the connection's other reads already answer long (`:GD#` `+90*00:00#`, `:GA#`, `:GZ#`, `:GS#`, `:GL#` in high precision): only the uninitialized `:GR#` and the hour angle (`:GH#`, `:Gh#`) are short. Whether VCP4-P02-08's turns long after `:U#` is not on record. `:GD#` reads `+90*00:00#` either way, and `:U#` answers nothing |
| `:GH#`, `:Gh#` | `0:00.0#` | The hour angle, short |
| `:GA#`, `:GZ#` | `-39*53:38.3#`, `+270*00:00.0#` | Not the pole's altitude and azimuth at the latitude below, which are 0° and 0°: how the uninitialized controller derives these is not on record. VCP4-P02-08 read `+03*50:45.4#` and `+266*27:06.3#` |
| `:pS#` | `West#` | |
| `:GC#` | `0/0/0#` | The date not set, as rig2's VCP4-P02-22 reads it; VCP4-P02-08 read `1/1/0#` |
| `:GL#`, `:GS#` | `00:36:04.07#`, `09:15:43.89#` | The local time not set; the clock runs |
| `:Gt#`, `:Gg#`, `:GG#` | `+00*00:00.0#`, `+89*25:00.1#`, `08:00:00.00#` | No site: the latitude reads 0, where VCP4-P02-08 read `+42*38:00.0#`; the longitude is the one it read; the UTC offset reads 8 hours, where it read 5 |
| `:GM#` | `00:00:00.00#` | No meridian delay |
| `:GP#`, `:GPH#`, `:GPD#` | `00:00:00.00#`, `00:00:00.00#`, `+00*00:00.0#` | The safety timer not running; its park position not set |
| `:pG#` | `OFF#` | PEM off |
| `:Rr#`, `:Rd#` | `0#`, `0#` | No custom rates |
| `:HRG#`, `:HDG#` | `+14*57:17.0#`, `+00*00:59.9#` | The axes' gear angles, as on VCP4-P02-08 |
| `:L^R#`, `:L^D#` | `255#`, `2#` | As on VCP4-P02-08: the RA limit state a value no document gives |
| `:AI#` | `14.0#` | The input voltage, after the controller's blocking diode |
| `:ITP#`, `:IUP#` | `23#`, `23#` | The TCP and UDP command ports |
| `:ICp#`, `:ICI#` | `<mount-address>#`, `1#` | The Ethernet address and a live link |
| `:G_E#` | `0#` | A German mount without encoders, servo motors, no modeling |
| `:G^E#` | nothing in 2 s | As on VCP4-P02-08 |

Over TCP and UDP every reply is followed by `\x0a`; over HTTP every body
ends `#\x0a\x0d\x0a`, as rig2's does. No connection sent anything
unprompted.

## The privacy scrub

The probe writes the controller's address as `<mount>`. The controller's
address reads `<mount-address>` in two lines of [tcp.txt](tcp.txt) (the
connect line and `:ICp#`). The Windows outputs have LF line endings in
the repository; nothing else is changed.

## What this leaves

A7's probe on current firmware is done: the probe's 24 reads answered on
each network path, every further read but `:G^E#` over TCP, and the
uninitialized controller's replies are on record, the guide rate after
power-up (1.0×) among them in `:GOS#`. The controller's TCP connections
and HTTP interface answer the uninitialized `:GR#` in long format until
its power is next cycled, as Astro-Physics' command language has it. Left of A7:
A5 over the controller's USB port, with its USB identity read from the
host's bus, and A6 on sky.
