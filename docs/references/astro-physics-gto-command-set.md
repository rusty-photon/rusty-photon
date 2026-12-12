# Astro-Physics GTO Command Language — Engineering Notes

**Canonical specification:** Astro-Physics, "RS-232 Command Language,
GTOCP3 and GTOCP4 Servo Control Boxes", text modified 2019-04-26
([CMD], <https://astro-physics.info/tech_support/mounts/protocol-cp3-cp4.pdf>).
Astro-Physics keeps the commands the current firmware added (the status
string `:GOS#` and the feature mask `:G_E#` among them) in a newer
document it does not publish: its GTOCP4 manual says the command set is
"removed to a separate document" on its support pages ([CP4M]).

This file is **not** a copy of that document. It holds the project's
engineering notes on the command language as `ap-mount` uses it: each
command the driver sends, the shape and format of its reply, what it
does to a parked mount, the sign conventions, the status string field
by field, the gotchas the codec isolates, and what has been verified on
each controller. Every fact names its source. A fact that rests on a
source other than a capture from one of our controllers awaits stage A0
of [the plan](../plans/astro-physics-mount.md#staging), which captures
the controller's replies on rig2 and lands them as fixtures.

## What this protocol is

The ASCII command language of Astro-Physics' GTO servo controllers,
descended from Meade's LX200 set and grown well past it ([CP4M] p. 30).
Used by:

- The [`ap-mount`](../services/ap-mount.md) ASCOM Telescope driver.
- The `ap-gto-protocol` crate ([its design](../crates/ap-gto-protocol.md)):
  the command set, its classification, the reply parsers and the wire
  newtypes; no I/O.

A command starts with `:` and ends with `#`. The commands are case
sensitive, and "nothing is sent to any ports unless you send a request"
([CMD]). The same commands run over RS-232 at 9600 8N1 with no flow
control, over USB through an FTDI serial chip (the AP1100's GTOCP4 has an
FT232R, `0403:6001`, below), and over Ethernet or
Wi-Fi ([CMD]; [CP4M] p. 12). The controller's ports are independent for
the reply format (`:U#`, below), and several clients can talk to it at
once; how it arbitrates between them is not published.

## Sources

| Key | Source |
|---|---|
| [CMD] | The canonical specification above |
| [FW] | GTOCP4/GTOCP5 firmware version history, updated 2026-03-13: <https://www.astro-physics.info/tech_support/mounts/cp4-update/cp4-cp5-ver-hist.pdf> |
| [CP3REV] | "Revisions to ROM Chip of GTOCP3", updated 2017-07-13: <https://www.astro-physics.info/tech_support/mounts/servo/cp3-rev-servo.pdf> |
| [CP4M], [CP5M] | GTOCP4 manual (2024-01-10) and GTOCP5 manual (2025-11-19), linked from [the plan](../plans/astro-physics-mount.md#what-astro-physics-documents) |
| [PARK], [PIER] | "Park Positions Defined" and Astro-Physics' pier-side diagram, linked from the plan |
| [V2H], [V2M] | The AP V2 ASCOM driver's version history and its 5.70 manual, linked from the plan |
| [APCC] | The APCC Pro manual, linked from the plan |
| [GTOU] | AP GTO Utilities' manual (VAP-06) and Astro-Physics' network finder `FindMounts.zip` (`FindMounts_VFM-04.jar`, read without running it: its string constants and bytecode), linked from the plan |
| INDI | <https://github.com/indilib/indi> at `a12061d2cd8b6dd47713cdb71d8ad1b71eec76d0`: `drivers/telescope/lx200ap_v2.cpp`, `lx200apdriver.cpp`, `lx200apdriver.h`, `lx200driver.cpp`, and `libs/indicore/indicom.c` |
| INDIGO | <https://github.com/indigo-astronomy/indigo> at `46e4fe72`: `indigo_drivers/mount_lx200/PROTOCOL.md` and `indigo_mount_lx200.c` |
| N.I.N.A. | Astro-Physics Tools, <https://github.com/daleghent/nina-astro-physics-tools> at `45e087a3128277c716929313902b2040b30bca65`: `ApPark/ApPark.cs` |
| G7a | rig2's mount bridge record, [`docs/validation/2026-11-27-mount-bridge-mach1-gto-rig2/`](../validation/2026-11-27-mount-bridge-mach1-gto-rig2/README.md): `mount-snapshots.txt` (replies over the controller's HTTP interface), `apcc-commands.txt` and `park-windows.txt` (what APCC sent), `driver-connect.txt` (the AP V2 driver's connect) |

`ap-mount` is a clean implementation (the plan's decision 11): INDI,
INDIGO and N.I.N.A. are read for their behaviour, described here in our
own words, and none of their code is copied.

## Controllers and firmware

`:V#` names the controller and its firmware.

| Reply | Controller | `ap-mount` |
|---|---|---|
| `VCP4-P02-yy#`, `VCP5-P02-yy#`, `VCP6-P02-yy#` | GTOCP4, GTOCP5, GTOCP6 on the P02 line, one firmware for all three ([FW]; INDI: the GTOCP6 has "same command set as the GTOCP5") | Served (decision 3) |
| `VCP4-P01-yy#` | GTOCP4 on the P01 line, which ends at P01-14 ([FW]) | Refused |
| A letter, or a letter and a digit (`V2`, `S1`) | GTOCP3 ROM chip revisions ([CP3REV]; INDI takes a reply of one or two characters as a chip letter) | Refused |

rig2's controller answers `VCP4-P02-22` (APCC's log, after its upgrade);
the G7a record, made before it, has `VCP4-P02-17` (`driver-connect.txt`,
as the AP V2 driver logs it). INDIGO takes the generation from the digit
after `VCP` and the revision from the text after the first `-`, and
compares revisions as text (`P02-08` and later have the King rate).

The P02 line changes the protocol in four ways this driver meets ([FW],
P02-01; Astro-Physics' `:GOS#` text, quoted in INDI): replies carry more
precision (`HH:MM:SS.ss#`, `sDD*MM:SS.s#`); the status string gains a
fourteenth character and new fault letters; the King rate arrives as
`:RT8#`; and the timer that parks the mount can park to a pose or home
as well as in place. P02-18 and P02-19 fix the
timer's unintended parks and a hang of the HTTP interface, and P02-18
fixes a sign reversal in reading back custom rates.

## Framing and the five reply shapes

A reply comes in one of five shapes, decided by the command, not by
anything in the reply:

| Shape | What arrives | Commands |
|---|---|---|
| 1. One frame | Text up to and including `#` | Every read; `:CM#`, `:CMR#` |
| 2. Two frames | Two `#`-terminated frames | `:SC` (32 spaces and `#`, twice) |
| 3. One character | One byte, no terminator | `:Sr`, `:Sd`, `:Sh`, `:SL`, `:SG`, `:St`, `:Sg` (`1`) |
| 4. Nothing | — | `#`, `:U#`, `:Q#`, `:RTn#`, timed moves, `:KA#`, `:PO#`, `:pP#`, `:p#` |
| 5. First character decides | `0` alone; `1` then text up to `#`; or nothing | `:MS#` |

A reader that waits for `#` after `:Sr` waits forever, and one that
reads a frame after `:MS#` reads the next command's reply as the end of
a refusal. Silence is an answer in two places: shape 4 always, and
shape 5 when the controller refuses a goto without saying why. The
shared transport reads them as `Frames(1)`, `Frames(2)`, `Bytes(1)`,
`Nothing` and `FirstDecides { alone: "0" }` with silence an answer
([its reply shapes](../crates/rusty-photon-shared-transport.md#reply-shapes)),
and `ap-gto-protocol` names each command's.

**A line feed after `#` on the network.** INDI notes that over TCP "the
GTOCP4 adds trailing LF to response" and, on a TCP or UDP connection,
discards a line feed found as the first byte of any read (`indicom.c`),
which is where a line feed left behind by the previous reply lands.
Astro-Physics' own FindMounts splits the replies to its UDP query on
`#\n`. A reader that splits on `#` alone therefore finds a stray line
feed at the start of the next reply, and a one-character reply (shape
3) read as one byte can be that line feed. Whether a line feed follows a
one-character reply is not recorded. Over serial, no source reports one.

**Several commands in one write.** The controller takes several
commands in one write: FindMounts sends its fourteen commands in one
UDP datagram, and APCC sends its status poll as one batch
(`:GOS#:GR#:GD#:pS#:GH#:Gh#:GS#:GM#:HRG#:HDG#:Rr#:Rd#`, G7a
`apcc-commands.txt`). `ap-mount` sends one command per exchange.

**`#` clears the input buffer**, "advisable ... before sending the very
first command on power up" ([CMD]). INDI prefixes its Astro-Physics
commands with `#`.

## Sexagesimal fields

Positions, times and the site travel as sexagesimal text in three
precisions. `:U#` selects long format for the port it arrives on, and
the P02 line adds digits to long format.

| Field | Short | Long ([CMD]) | High (P02, [FW] P02-01) |
|---|---|---|---|
| Hours (`:GR#`, `:GS#`, `:GL#`, `:GG#`) | `HH:MM.M#` | `HH:MM:SS.S#` | `HH:MM:SS.SS#` |
| Degrees (`:GD#`, `:GA#`, `:GZ#`, `:Gt#`) | `sDD*MM#` | `sDD*MM:SS#` | `sDD*MM:SS.S#` |
| Longitude (`:Gg#`) | `+DD*MM#` or `+DDD*MM#` | `+DD*MM:SS#` or `+DDD*MM:SS#` | the same with `.S`, by the AP V2 driver's log on rig2 (below) |

- rig2's controller, over its HTTP interface, answers `:GR#` with
  `07:31:35.64#`, `:GL#` with `21:40:51.40#`, `:GD#` with
  `+89*59:58.9#`, `:GA#` with `+31*32:50.9#` and `:GZ#` with
  `+00*02:39.0#` (G7a, `mount-snapshots.txt`). The AP V2 driver's
  connect there logs `Precision: RA=2, Dec=1, AltAz=1, LatLong=1`
  (`driver-connect.txt`): hundredths of a second for the hour fields and
  tenths of an arcsecond for the degree fields, latitude and longitude
  included. `:GS#` and `:GG#` in high precision are not recorded.
- `:GZ#` carries a sign and two degree digits at a small azimuth on
  rig2 (`+00*02:39.0#`). Its form above 99° is not recorded; a parser
  takes two or three degree digits.
- [CMD]'s long degree format has no fraction (`sDD*MM:SS#`); its long
  hour format has tenths. An hours reply in whole seconds, Meade's
  `HH:MM:SS#`, is on record for one read: an uninitialized VCP4-P02-22
  that has received a `:U#` answers `:GR#` with `00:00:00#` while the
  same batch answers `:GS#` with `22:03:06.66#` (rig2 after a power-up,
  APCC's log, 2026-11-29; the AP1100's reads after its `:U#` agree,
  2026-12-11; § Verified on each controller); before any `:U#` it
  answers `00:00.0#` beside high-precision reads, so the precision of a reply belongs to the field, not the port. The same batch answers `:GH#` and `:Gh#` with `0:00.0#`,
  one hour digit, and `:HDG#` with `+239*21:18.4#`, three signed degree
  digits. A parser takes one or two hour digits and the whole-seconds
  form.
- P01-07 fixed seconds fields that rounded up to `60` ([FW]); a P02
  reply never carries a `60`, and a parser rejects one.
- The writes take any precision "regardless of whether long format has
  been selected" ([CMD]). `ap-mount` writes targets at high precision:
  the AP V2 driver sends right ascension to hundredths of a second and
  declination to tenths of an arcsecond on a GTOCP4 from P01-04 ([V2M];
  [V2H] 5.09.10), as INDIGO does, and APCC sends `:Sr`, `:Sh`, `:Sd`,
  `:Sz`, `:Sa`, `:St` and `:SM` at higher precision from the same
  firmware ([APCC], version history 1.5.1.0). The GTOCP3 takes no command
  longer than 16 characters ([V2H] 5.10.00), one reason it is out of
  scope.
- [CMD] prints a space after the command letters (`:Sr HH:MM:SS#`).
  INDIGO, N.I.N.A., APCC (`:SPC00:05:00.0#`) and FindMounts (`:SC`,
  `:SL`, `:SG`) send none, INDI sends one for its Astro-Physics setters,
  and both are accepted. `ap-mount` sends none.

## Sign conventions

These are the conversions [ADR-006](../decisions/006-typed-physical-quantities-for-mount-pointing.md)'s
newtypes exist for; `ap-gto-protocol` names each one.

| Quantity | On the wire | ASCOM's convention | Sources |
|---|---|---|---|
| Longitude (`:Sg`, `:Gg#`) | Degrees **west**-positive, 0 to 360: 99°23′ W is `099*23`, 10° E is `350*00` | East-positive, −180 to +180 | INDI sends `360 − longitude` (east-positive 0–360 in); INDIGO sends 0–359 "positive to the west"; INDI's source records Lima, 77° W, answering `:Gg#` with `+77*01:42#` |
| UTC offset (`:SG`, `:GG#`) | Hours **added to local time to give UTC**: the ISO offset negated, so US Central Standard Time (UTC−6) is `+06` | The ISO offset | INDI negates the offset it is given, and its source records Lima, UTC−5, as `:SG05:00:00#`; INDIGO sends the negated offset as `:SG±HH#` |
| UTC offset, read form | [CMD]: `:GG#` returns "standard 24 hour format"; `:SG` takes 0–23 unsigned or −12 to +12 signed. INDI: the controller takes east-of-Greenwich offsets as −12 to −0 or as 12 to 24 | — | A read above 12 is folded to a negative offset; a site at UTC+13 or +14 cannot be told from one at UTC−11 or −10 in that form, and cannot be written in the signed range |
| Date (`:SC`, `:GC#`) | Month, day, two-digit year. "year fields equal to or larger than 97 are assumed to be 20th century" ([CMD]), so `97`–`99` are 1997–1999 and `00`–`96` are 2000–2096 | A UTC instant | — |
| Pier side (`:pS#`) | `East#` or `West#`, the pointing state: Astro-Physics reports the side "normal" for the side of the pole the declination is on, so below the pole (counterweight up) the reported side is the opposite of the physical one ([PIER]; [CP4M] p. 32) | `SideOfPier` is the pointing state | [CP4M] p. 32 calls these conventions "standard through the industry and ... mandated by ASCOM as well", and gives Park 1 (scope physically west of the pier, reported `East`) as the case that confuses people |
| Hour angle (`:Sh`) | Signed `HH:MM:SS.SS`, the sign optional for a positive value (N.I.N.A. sends `:Sh11:59:59.80` and `:Sh-11:59:59.80`) | — | N.I.N.A. |

The controller keeps local time, the local date and the offset; the
site and the offset are "remembered through a power cycle and
automatically re-applied on the next powerup" ([CMD]), the time and the
date are not ("The mount's servo does not have an internal battery to
maintain time between power-ups", [CP4M] p. 40).

## The commands the first version sends

The table lists each command as `ap-gto-protocol` encodes it. "Parked"
says what the command does to a parked mount and where that comes from.
[CMD] names what ends a park: the mount "will remain parked, even if
power is cycled, until a move, quit, calibrate, or park-off command is
issued" (at `:KA#`).

| Command | Shape | Reply | Parked | Notes and sources |
|---|---|---|---|---|
| `#` | 4 | ∅ | Stays parked: [CMD]'s initialization sequence sends it first; rig2's parked mount stays parked through the AP V2 driver's `#:U#` (G7a) | Clears the input buffer |
| `:U#` | 4 | ∅ | Stays parked, as `#` | Long format for this port only, one way: "Only the first occurrence of :U# acts upon the port in question" and it "cannot be deselected without powering down the unit" ([CMD]) |
| `:V#` | 1 | `VCPn-Pxx-yy#` | Read | § Controllers and firmware |
| `:GOS#` | 1 | Status string | Read | § `:GOS#` |
| `:G_E#` | 1 | Decimal integer, `#` | Read | § `:G_E#`. The GTOCP3 needs control-E (`:G` 0x05 `#`); the GTOCP4 and later also take `_` (Astro-Physics' text, quoted in INDI's `lx200apdriver.cpp`). The AP V2 driver sends `:G_E#` on rig2 |
| `:GR#` | 1 | Hours | Read | Right ascension |
| `:GD#` | 1 | Degrees | Read | Declination |
| `:GA#`, `:GZ#` | 1 | Degrees | Read | Altitude, azimuth (azimuth 0–360) |
| `:GS#` | 1 | Hours | Read | Sidereal time |
| `:GL#` | 1 | Hours | Read | Local time, 24-hour; "Overflows from 23:59:59 to 00:00:00. Updates calendar day on overflow" ([CMD]) |
| `:GC#` | 1 | Date | Read | [CMD] and INDIGO's table give `MM:DD:YY#`; rig2 answers `11/27/26#` (G7a). [CMD]: "Leading zero appears only in the year field". A parser takes `/` or `:` and one or two digits for month and day |
| `:Gt#` | 1 | Degrees | Read | Latitude |
| `:Gg#` | 1 | Longitude | Read | West-positive |
| `:GG#` | 1 | Hours | Read | UTC offset, negated |
| `:pS#` | 1 | `East#` or `West#` | Read | rig2's mount at Park 3 answers `West#` (G7a) |
| `:Rr#`, `:Rd#` | 1 | A signed integer: `0#`, `-54148#` (rig2, VCP4-P02-22) | Read | The custom RA and Dec rates, offsets from sidereal (Astro-Physics' `:GOS#` text, quoted in INDI). The write form is `:RR sxxx.xxxx#` ([CMD]) and P02-18 fixed a sign reversal reading them back ([FW]); rig2 answers a bare integer, whose units are not recorded |
| `:SrHH:MM:SS.SS#` | 3 | `1` | Not in [CMD]'s list of what ends a park; not observed | The target right ascension; "automatically selects RA-DEC mode" ([CMD]) |
| `:Sd±DD*MM:SS.S#` | 3 | `1` | As `:Sr` | The target declination |
| `:Sh±HH:MM:SS.SS#` | 3 (provisional) | Not recorded | As `:Sr` | The target hour angle, converted to right ascension inside the controller, "the appropriate choice for parking" on a stopped mount ([CP3REV], Rev T). § The park sequence |
| `:MS#` | 5 | `0`; `1Object is below horizon        #`; ∅ | Ends the park (a move) | "(none) if command not accepted" ([CMD]); the `1` text only with the horizon check (`:ho#`) on and the target below 0° altitude. [CMD] gives the text twice: at `:MS#` with eight trailing spaces, "32 total characters plus #", and at `:ho#` as `1Object is below horizon.`, with a period |
| `:CMR#` | 1 | `Coordinates     matched.        #` | Ends the park (a calibrate) | Recalibrate on the target, keeping the pier side "since the most recent :CM# or :MS#"; "ignored if slewing is in progress" ([CMD]), with what it answers then not recorded |
| `:CM#` | 1 | `Coordinates     matched.        #` | Ends the park (a calibrate) | Calibrate on the target, taking the pier side from where the mount is ([CMD]). Five spaces after `Coordinates`, eight before `#`, 32 characters |
| `:Q#` | 4 | ∅ | **Ends the park** (a quit), and the mount tracks (Astro-Physics' older command page, quoted in the plan's § What the controller does on its own) | "Motion in both axes is stopped, regardless of how the motion was invoked" ([CMD]). The AP V2 driver sends no `:Q#` when tracking is turned off on a parked mount ([V2H] 5.10.01) |
| `:RT9#` | 4 | ∅ | Not in [CMD]'s list; not observed. [V2H] 5.10.01, above, says nothing of `:RT9#` itself | Zero tracking rate |
| `:RT2#`, `:RT0#`, `:RT1#` | 4 | ∅ | Not in [CMD]'s list; not observed | Sidereal (the default), lunar, solar ([CMD]) |
| `:RT8#`, `:RT3#` | 4 | ∅ | As `:RT2#` | King rate ([FW] P02-01 names `:RT8#`). INDIGO switches the King correction on with `:RT8#` then `:RT2#`, and off with `:RT3#` before `:RT2#`, from P02-08 (as [V2H] adds King for P02.08 and later); the AP V2 driver's connect to rig2's tracking mount sends `:RT3#` while restoring a tracking state (G7a README). P02-21: "Zero tracking rate now disables King Rate" |
| `:MnNNN#`, `:MsNNN#`, `:MeNNN#`, `:MwNNN#` | 4 | ∅ | Ends the park (a move) | Motion "for xxx milliseconds ... at the currently selected guide rate. If xxx has a value of zero, motion is continuous and requires a quit command to terminate. Otherwise a quit command will not terminate" ([CMD]). § Pulses |
| `:SLHH:MM:SS#` | 3 | `1` | Stays parked: [CMD]'s initialization sends it before `:PO#`, and rig2's parked mount stays parked through APCC's `:SL` and `:SC` (G7a) | Local time |
| `:SCMM/DD/YY#` | 2 | 32 spaces and `#`, twice | Stays parked, as `:SL` | The local date. [CMD]'s `:PO#` paragraph writes "`:SC dd/mm/yy#`", contrary to the command's own definition; INDI, INDIGO and FindMounts send month first |
| `:SG±HH:MM:SS#` | 3 | `1` | Stays parked: [CMD]'s initialization sends it before `:PO#` | UTC offset, negated; remembered through a power cycle |
| `:St±DD*MM:SS#` | 3 | `1` | As `:SG` | Latitude; remembered through a power cycle |
| `:SgDDD*MM:SS#` | 3 | `1` | As `:SG` | Longitude, west-positive; remembered through a power cycle |
| `:KA#` | 4 | ∅ | Not recorded: whether a `:KA#` to a parked mount stores a new park position | "The tracking stops and the motors are de-energized when slewing has completed" ([CMD]): a `:KA#` during a slew parks at its end |
| `:PO#` | 4 | ∅ | **Ends the park** (park-off) and restores the stored calibration | "the mount must receive date and time ... prior to receiving the Park-off command. If park-off is received when the mount is not actually parked ... calibration error will be introduced" ([CMD]). That it starts tracking is implied by every source, stated by none |
| `:pP#`, `:p#` | 4 | ∅ | Not in [CMD]'s list; not observed | PEM playback on, off. "If :p# or :pP# is received during record, it will be ignored"; playback pauses during a slew and resumes at its end ([CMD]) |

**For stage A0's probe**, two reads the driver does not send:

| Command | Shape | Reply | Notes |
|---|---|---|---|
| `:ITP#`, `:IUP#` | 1 | Decimal integer, `#` | The TCP and UDP command ports. FindMounts stores them as `t_port` and `u_port`, parsing each with `Integer.parseInt` |

**Commands rig2's software sends that `ap-mount` does not**, with what
is known of them: `:RG2#` (guide rate 1.0×, [CMD]; the AP V2 driver
sends it at connect, G7a); `:Rc#` (the custom centering rate, read when
`:GOS#`'s eighth character is `C`, Astro-Physics' text quoted in INDI);
`:G_S#` (INDIGO reads `160` on a GTOCP4 as "firmware parks"); `:B1#`
(not published; [CMD] has only `:B+#` and `:B-#`, the reticle);
`:GH#`, `:Gh#`, `:GM#`, `:GP#`, `:HRG#`, `:HDG#` (APCC's status batch;
not published, § Open questions); `:SPC00:05:00.0#`, `:SP#`, `:SPh#`,
`:SPd#`, `:LR#`, `:LD#`, `:K#`, `:G_N#` (APCC at connect and, for
`:SPC`, every few seconds; not published, the watchdog's commands among
them by the plan's reading); `:*TIMESYNC,1#`, `:APCC#`, `:*APCCVERSION#`
(the AP V2 driver to APCC, answered by APCC, not the controller).

### Pulses

A timed move is a guide pulse at the guide rate. Two properties make it
unlike the others: `NNN` = `000` is an open-ended move that only a quit
ends, and a timed move of any other length cannot be quit. How many
digits it takes is where the sources disagree:

- [CMD] writes three (`xxx`).
- INDI clamps every pulse to 999 ms (`MAX_LX200AP_PULSE_LEN`) and says
  in `lx200ap_v2.cpp` that its workaround for longer pulses did not work
  and that it sends none longer "since CP3 controllers don't support
  that".
- INDIGO sends at least three digits and up to 99999 ms to a GTOCP4 or
  later, 999 to earlier boxes (`indigo_mount_lx200.c`; its PROTOCOL.md
  marks this as from the driver, not a document).
- The AP V2 driver "Allow[s] PulseGuide Moves up to 99.999 seconds for
  GTOCP4 controllers" ([V2H] 5.09.11; [V2M]), without saying how it
  sends them.

Whether a P02 controller takes more than three digits, and whether a
pulse shows in `:GOS#`'s moving fields, are not recorded.

### The park sequence

`ap-mount` parks by hour angle and declination, as N.I.N.A.'s
Astro-Physics park does and as [CP3REV] recommends for a stopped mount:
`:Sd` and `:Sh` for the pose, `:MS#`, and at the slew's end `:RT9#` and
`:KA#` (the plan's C3).

N.I.N.A.'s park (`ApPark.cs`) sends these through `CommandString`,
unterminated, to a driver whose name contains "AstroPhysics":

1. For Park 1 to 5: `:Q`, `:RD0.00000`, `:RT9`, `:SM0:00`, the
   declination (`:Sd…`), the hour angle (`:Sh…`), `:MS`; then it polls
   ASCOM `Slewing` every 3.5 s until it reads false.
2. For every park, Park 0 (in place) included: `:RT9`, `:Q`, `:Q`, `:KA`.

The poses it sends north of the equator; south of it, it mirrors each
declination and keeps the hour angles:

| Park | Declination | Hour angle |
|---|---|---|
| 1 | 90° − latitude, through N.I.N.A.'s DMS formatter | `:Sh11:59:59.80` |
| 2 | `:Sd+00*00:00.0` | `:Sh-06:00:00.00` |
| 3 | `:Sd+89*59:59.0` | `:Sh-06:00:00.00` |
| 4 | latitude − 90° | `:Sh+00:00:00.20` |
| 5 | 90° − latitude | `:Sh-11:59:59.80` |

So N.I.N.A.'s first command, `:Q`, ends the park of a parked mount
before anything else; `:RD0.00000` zeroes a custom Dec rate (five
decimals, where [CMD] writes four); `:SM0:00` is, by the reading below,
a zero meridian delay; Park 0 is a quit and a park where the mount
stands; and N.I.N.A. reads none of the replies. Park 3 sits 1″ from the
pole, where rig2's mount parked at Park 3 reads `+89*59:58.9#` to
`+89*59:59.0#` (G7a).

INDI parks by altitude and azimuth instead (`:Sz`, `:Sa`, `:MS#`, then
`:KA#` once `:GOS#` reads no slew), and INDIGO uses the controller's
firmware parks (`:Q#`, `:RD0#`, `:RT9#`, `$Kn#`) where it has them.

## `:GOS#`, field by field

The status string, from Astro-Physics' text that INDI's
`lx200apdriver.cpp` quotes, with INDIGO's additions. The GTOCP3 Rev S
answers the first 11 characters; Rev T through VCP4-P01-14 answer 13
(A–M); VCPx-P02 adds the fourteenth (N). rig2's controller answers 16,
on VCP4-P02-17 (`P99000261P000039#` in every snapshot of the G7a
record) and on VCP4-P02-22 (`199000271P000039#` in APCC's log).

| # | Field | Values | rig2 |
|---|---|---|---|
| 1 A | Park | `P` parked, `0` not parked, `1` not parked with Auto-Park on (Astro-Physics: "auto-park - ON") | `P` |
| 2 B | RA tracking | `0` lunar, `1` solar, `2` sidereal, `9` stopped, `C` custom (read it with `:Rr#`); INDIGO adds `T` King and `c` custom | `9` |
| 3 C | Dec tracking | `9` no motion, `C` custom (read it with `:Rd#`) | `9` |
| 4 D | Slewing (goto) | `S` slewing, `0` not | `0` |
| 5 E | RA axis moving | `E` east, `W` west, `0` not; "via a Move command/Slew/ST4 Port signal" | `0` |
| 6 F | Dec axis moving | `N` north (counter-clockwise), `S` south (clockwise), `0` not | `0` |
| 7 G | Guide rate | `0` 0.25×, `1` 0.5×, `2` 1.0× | `2` |
| 8 H | Centering rate (P02) | `0` 12×, `1` 64×, `2` 200×, `3` 400–600×, `4` 600–1200×, `5` 0.25×, `6` 0.5×, `7` 1.0×, `C` custom (read it with `:Rc#`). Before P02: `0` 12×, `1` 64×, `2` 600×, `3` 1200× | `6` |
| 9 I | Slew rate | `0` 600×, `1` 900×, `2` 1200×, `C` custom (read it with `:Rs#`); scaled on some mounts | `1` |
| 10 J | PEM | `O` off, `P` playback, `R` recording, `E` encoder | `P` |
| 11 K | Mount status (P02) | `0` normal, `Z` stalled, `Y` low supply voltage, `X` servo fault, `N` counter-clockwise Dec limit, `S` clockwise Dec limit, `E` east RA limit, `W` west RA limit (each "or AE Limit"), `z` kill function issued. GTOCP3: `1` stalled, `2` low supply, `4` servo fault, `8` reserved | `0` |
| 12 L | E–W button reversal | `0` normal, `1` reversed | `0` |
| 13 M | N–S button reversal | `0` normal, `1` reversed | `0` |
| 14 N | Button and slew rate table (P02) | `0` normal, `1` about 75% slower, `2` about 50% slower, `3` Mach2GTO high speed | `0` |
| 15 | Not published | — | `3` |
| 16 | Not published | — | `9` |

So rig2's mount reads: parked, RA tracking stopped, no Dec motion, no
slew, no axis moving, guide rate 1.0×, centering rate 0.5×, slew rate
900×, PEM playback, normal, buttons not reversed, normal rate table.

- **The slewing test differs.** INDI counts any character but `0` in D
  as a slew; INDIGO counts only `S`. Fail-safe is INDI's.
- **Rates mean different things before and after P02** in H, and the
  fault letters in K replace the GTOCP3's digits; a parser for P02
  controllers reads the P02 tables and accepts the digits as their
  equivalents.
- **The fifteenth and sixteenth characters are not explained by any
  source.** [FW] P02-11 adds "two more characters to the encoder status
  string" and P02-13 reports axis oscillation "in 9th and 10th $GOS#
  response characters": the encoder status string is `$GOS#`, a
  different command, so neither note explains `:GOS#`.
- INDI reads `:GOS#` again after 50 ms and after 250 ms when a read
  fails ("I seem to get intermittent failures").

## `:G_E#`

The feature mask, a decimal integer (INDI and INDIGO parse it as one),
from Astro-Physics' text that INDI quotes:

| Bit | Weight | Meaning |
|---|---|---|
| 0 | 1 | Mount type: 0 equatorial, 1 fork |
| 1 | 2 | Slew scaling on the standard rates; "eliminated beginning P02-01, in favor of the rate tables" |
| 2 | 4 | Encoders supported |
| 3–5 | 8–32 | The encoder types supported, bit-encoded |
| 6 | 64 | Motor type: 0 servo, 64 stepper |
| 7 | 128 | Encoder reference: 0 clutch-dependent, 128 clutch-independent (the Mach2GTO); "only meaningful if bit 2 is set" |
| 8 | 256 | Modeling enabled; meaningful only in the GTOCP4 |
| 9–31 | | Reserved |

INDIGO reads bit 7 as "firmware park positions" on a GTOCP3 or GTOCP4,
which Astro-Physics' text does not say; on a Mach2GTO the two coincide.
rig2's reply is not recorded; the AP V2 driver concludes from it, or
from `:G_S#`, that rig2's controller has no firmware parks
(`driver-connect.txt`).

## The power-up signature

A powered-up controller that has not been initialized reads right
ascension 0 and declination +90. No command that reports the state
directly is published. The sources:

- [V2M], Telescope Setup (Default Park/Unpark positions, Initialization
  Setup): "the mount returns Right Ascension =0 and Declination = 90",
  and the AP V2 driver initializes the mount only then.
- FindMounts (VFM-04) calls a controller uninitialized when `:GR#`
  answers `00:00.0` **and** `:GD#` answers `+90*00:00`, each compared
  as a string for equality, and it never sends `:U#`. By the table
  above those are two different precisions: `00:00.0` is the short
  right ascension, and `+90*00:00` is the long declination, where the
  short one is `+90*00`. So either a port that has had no `:U#` answers
  the declination with seconds, or FindMounts' declination test can
  never match a short reply. Which precision a fresh connection answers
  in is A0's to record.
- INDI's `isAPInitialized` reads `:GR#` alone, in its handshake before
  it sends `:U#`, and calls the controller uninitialized when it answers
  `00:00.0` or `00:00:00.0` (the second marked in its source as "not
  sure about this one--high precision 0"). It never reads declination.
  Its long-format string cannot match a P02 controller's long format,
  `HH:MM:SS.SS`.
- [FW] P01-09: "Both hour angle commands now return 0:00.0 if mount has
  not been initialized". The commands are not named; APCC's status
  batch reads `:GH#` and `:Gh#` (G7a), and an uninitialized VCP4-P02-22
  answers both with `0:00.0#`.
- **rig2's VCP4-P02-22 after a power-up** (APCC's log of its first start
  after the firmware upgrade, 2026-11-29, over HTTP, before APCC's
  `:PO#`): `:GR#` `00:00:00#`, `:GD#` `+90*00:00#`, `:GH#` and `:Gh#`
  `0:00.0#`, and `:GC#` `0/0/0#` until APCC wrote the date with `:SC`.
  Its `:GOS#` reads `P29000272O000039#`: parked, and tracking sidereal.
  So a fresh HTTP connection answers the declination with whole
  arcseconds, the string FindMounts compares against, and the date is a
  second sign: the controller keeps no date through a power cycle
  ([CP4M] p. 40). `ap-mount` counts a controller as uninitialized when
  its declination reads exactly ±90° **or** its date reads not set,
  `0/0/0` or `1/1/0` (`ap-gto-protocol`'s `is_power_up_signature`).
  After APCC's `:PO#`,
  `:RT3#`, `:RT2#` and `:RT9#`, the same controller reads
  `199000271P000039#`, `:GR#` `04:03:09.11#`, `:GD#` `+89*59:59.0#` and
  `:GH#` `-06:00:00.34#`.
- **The AP1100's VCP4-P02-08, powered up and not initialized**
  ([the pier3 record](../validation/2026-12-08-ap-mount-ap1100-gto-p02-08-pier3/README.md),
  2026-12-08, over serial and TCP, no `:PO#` sent): `:GR#` `00:00.0#`,
  in the short format FindMounts compares against, on a port whose other
  reads answer long, `:GD#` `+90*00:00#`, `:GH#` `0:00.0#`, and `:GC#`
  `1/1/0#` where VCP4-P02-22 reads `0/0/0#`. Its `:GOS#` reads
  `P00000000O0000#`: parked, the tracking and rate fields `0`. No `:U#`
  was sent, so whether its `:GR#` stays short after one is not on
  record; a short `:GR#` beside a long `:GD#` is the controller's, not a
  short port's, and `ap-mount`'s open tells the two apart by the
  declination it reads next ([its design, § Start](../services/ap-mount.md#start)).
- **The AP1100's VCP4-P02-22, powered up and not initialized**
  ([the A7 record](../validation/2026-12-11-ap-mount-a7-ap1100-pier3/README.md),
  2026-12-11): the same `00:00.0#` beside a long `+90*00:00#` until the
  controller receives a `:U#`, and `00:00:00#` after it, on new TCP connections
  and over HTTP; `:GC#` `0/0/0#`.

How near the pole
an initialized mount reads as the signature depends on the declination's
precision, and on whether the controller rounds, as it once rounded
seconds up to `60`, or truncates:

- **[CMD]'s short format** (`sDD*MM`): a declination within 30″ of the
  pole reads `+90*00` if the controller rounds, so a mount parked at
  Park 3, 1″ from the pole, reads as the declination signature, and,
  since a right ascension within six seconds of 0h reads `00:00.0`, as
  FindMounts' whole signature for a few seconds each day. A truncating
  controller reads `+89*59` there.
- **Whole arcseconds** (`sDD*MM:SS`, FindMounts' declination string):
  within 0.5″ of the pole if it rounds, so the same mount reads
  `+89*59:59` and never matches.
- **High precision** (`sDD*MM:SS.S`): within 0.05″, and 10 ms of right
  ascension.

## Implementation gotchas

1. **A quit ends a park.** `:Q#`, a move or pulse, a calibrate and
   park-off all end it ([CMD]), and the mount tracks. This is the one
   place a stop-class command is unsafe.
2. **`:MnNNN#` with `000` is an open-ended move**, and a timed move of
   any other length cannot be quit ([CMD]). A pulse type that cannot
   hold zero removes the first; the second means an abort leaves a pulse
   in flight to run out.
3. **One letter's case turns a goto into an open-ended move.** `:MS#`
   slews; `:Ms#` moves south until a quit. Likewise `:Rr#` reads and
   `:RR` writes the RA rate, `:Rd#` and `:RD`, `:Rs` and `:RS`, `:Rc`
   and `:RC`.
4. **The same letters mean different things in other dialects.** In
   Meade's, `:Sh` sets an altitude limit; in Astro-Physics', it sets the
   hour-angle target. `:U#` toggles on a Meade and selects long format
   one way here; `:FM#` is a focuser command elsewhere and "no meridian
   flip" here (INDIGO PROTOCOL.md, § Commands whose meaning depends on
   the dialect).
5. **Five reply shapes, and silence is an answer** (§ Framing). A
   refused goto can answer nothing at all.
6. **A line feed after `#` on the network** (§ Framing): skip line
   feeds at the start of a reply, and never take a line feed as a
   one-character reply. `ap-mount`'s transport drops them as reply
   filler ([`rusty-photon-shared-transport` § Reply shapes](../crates/rusty-photon-shared-transport.md#reply-shapes)),
   so its decoders see the same bytes over TCP and serial.
7. **The reply precision depends on the port's history.** `:U#` acts
   once per port and cannot be undone. rig2's HTTP interface answers in
   long format before anything in the G7a record sends `:U#`, and a
   fresh TCP connection to rig2's or the AP1100's VCP4-P02-22 answers
   long too, but for an uninitialized controller's `:GR#` before any
   `:U#`, which reads short. On the AP1100's, one `:U#` on a TCP connection turns the
   uninitialized `:GR#` long on new TCP connections and over HTTP
   ([the A7 record](../validation/2026-12-11-ap-mount-a7-ap1100-pier3/README.md)),
   so its TCP connections and its HTTP interface share one port; UDP is
   not read after a `:U#`. Parse every
   precision, and compare positions as values, not strings.
8. **`:GC#`'s separator.** [CMD] and INDIGO's table give `MM:DD:YY#`;
   rig2 answers `MM/DD/YY#`. Month and day may have one digit.
9. **Two-digit years** wrap at 97.
10. **Longitude west-positive, offset negated** (§ Sign conventions).
11. **`:pS#` follows the pointing state**, not the physical side (§ Sign
    conventions).
12. **`:CM#` redefines the pier side; `:CMR#` keeps it.** A sync from
    the wrong side with `:CM#` sends the next slews into the pier
    (INDIGO's comment on its sync). Astro-Physics' software uses `:CMR#`
    for every sync but the initialization at a reference park ([CP4M]
    p. 40).
13. **The targets are shared.** "Move and calibrate commands operate on
    the most recently defined RA" ([CMD]), whichever port defined it.
14. **`:SC`'s reply has no leading `1`** in [CMD] (32 spaces and `#`,
    twice), and INDIGO's table agrees; INDIGO's code checks the first
    character of the reply for `1`, which [CMD]'s reply would fail, and
    INDI rejects only a leading `0`. A decoder that needs both frames and
    accepts spaces with or without a leading `1` serves all three.
15. **No `60` in a seconds field** on P02 ([FW] P01-07).
16. **Stray fault characters.** [CP3REV] Rev U describes the GTOCP3's
    servo transmitting a fault character, `X`, `Y` or `Z`, on its lower
    COM port. Whether a GTOCP4 sends one unasked is not recorded; if it
    does, a reader takes the stray byte as the start of the next reply.
17. **The open-source drivers write on connect.** INDI's handshake sends
    backlash (`#:Br00:00:00#`) and tracking off (`:RT9#`), and its
    initialization after it sends the site, when it has one, and the
    selected tracking mode's `:RTn#` (sidereal by default) with the
    centering and slew rates, so an INDI connect leaves an unparked
    mount tracking (`lx200ap_v2.cpp`). INDIGO's connect sends `#`, `:U#`
    and backlash (`:Br 00:00:00#`, `indigo_mount_lx200.c`). `ap-mount`'s
    connect writes none of them (the plan's C1).

## Open questions and what the sources show

| Question | What the sources show |
|---|---|
| The reply of `:Sh` | No source shows it. N.I.N.A. sends `:Sh` through `CommandString` and ignores what comes back; INDI and INDIGO never send it; [CP3REV] introduces the hour-angle commands without their syntax; APCC lists `:Sh` among the commands it sends at higher precision. `1` with no `#`, as `:Sr` and `:Sd` answer, is the likely reply, and stage A6's park records it |
| N.I.N.A.'s Astro-Physics park | § The park sequence |
| Pulse digits on a GTOCP4 and later | § Pulses: three per [CMD] and INDI, up to five per INDIGO, up to 99.999 s per the AP V2 driver; the wire form of a long pulse is not recorded |
| The meridian delay's command | N.I.N.A. sends `:SM0:00`; APCC sends `:SM` at higher precision from P01-04 and CP3 Rev V; [FW] gives its range, ±11:59:59 (P01-04), and a power cycle clears it. No source gives `:SM`'s reply. A read exists: the AP V2 driver reads the delay before setting it on Rev S and later ([V2H]); APCC's status batch reads `:GM#`, the likely read, unconfirmed |
| `:ITP#` and `:IUP#` | Decimal integers, the TCP and UDP command ports (FindMounts). FindMounts broadcasts its query, in one datagram, to UDP port 23 on every interface's broadcast address and waits 1 s for replies |
| `:Rr#` and `:Rd#` | A bare signed integer on rig2 (`0#`, `-54148#`; § Verified on each controller); its units are not recorded |
| The uninitialized signature | § The power-up signature |
| Whether an uninitialized controller keeps the signature once its tracking is stopped | Not recorded; no source says |
| What `:PO#` does to tracking | Not stated in [CMD]; INDI follows `:PO#` with `:Q#` and then sets tracking; [CMD]'s own initialization sequence ends `:PO#`, `:Q#`; AP GTO Utilities' Initialize Mount button sends `:SC`, `:SL` and `:PO#` alone ([GTOU]) |

## Verified on each controller

### GTOCP4, VCP4-P02-17 (rig2, Mach 1 GTO)

From the G7a record, over the controller's HTTP interface
(`GET http://<mount>/cmd.cgi?CMD=<command>`, which `ap-mount` does not
use), with the mount initialized and parked at Park 3, APCC connected or
not:

- `:GR#` `07:31:35.64#`, advancing with the clock: not tracking.
- `:GD#` `+89*59:58.9#` and `+89*59:59.0#`.
- `:GA#` `+31*32:50.9#`, `+31*32:51.0#`: the latitude, at the pole.
- `:GZ#` `+00*02:39.0#`, `+00*00:08.7#`, `+00*00:08.2#`.
- `:pS#` `West#`.
- `:GOS#` `P99000261P000039#`.
- `:GL#` `21:40:51.40#`.
- `:GC#` `11/27/26#`.
- `:V#` reads `VCP4-P02-17`, as the AP V2 driver logs it (not a raw
  capture).
- The parked mount stays parked through `#`, `:U#`, `:RG2#`, `:G_E#`,
  `:G_S#`, `:Rc#`, `:pS#`, `:GOS#` and `:B1#` from the AP V2 driver, and
  through APCC's three starts, each of which sends `:U#`, `:SP`, `:SPh`,
  `:SPd`, `:LR`, `:LD`, `:K`, `:G_N`, `:RG` and then `:SPC` every few
  seconds, and two of which set the time and date (`:SL`, `:SC`;
  `apcc-commands.txt` counts each command with its digits dropped).

Everything else in this file about this controller rests on the
sources it names, and awaits stage A0.

### GTOCP4, VCP4-P02-22 (rig2 after its upgrade)

rig2's controller runs this firmware (APCC's log: `Mount Version
received: VCP4-P02-22`). APCC's status batch reads `199000271P000039#`:
not parked with Auto-Park on, tracking stopped, guide rate 1.0×,
centering rate 1.0×, PEM playback.

From APCC Pro's command log on rig2, its first start after the firmware
upgrade (2026-11-29, 18:05:05 to 18:05:08 CST), over the controller's
HTTP interface; the redacted lines are the crate's fixtures
`captured/vcp4-p02-22/2026-11-29-rig2-power-up-http.replies` and
`…-still-http.replies`. APCC's log separates a batch's replies with `#`
and a line feed.

- `:V#` `VCP4-P02-22#`.
- Uninitialized, before APCC's `:SC`: `:GC#` `0/0/0#`.
- Uninitialized, APCC's status batch
  (`:GOS#:GR#:GD#:pS#:GH#:Gh#:GS#:GM#:HRG#:HDG#:Rr#:Rd#`), twice:
  `P29000272O000039#`, `00:00:00#`, `+90*00:00#`, `West#`, `0:00.0#`,
  `0:00.0#`, `22:03:06.66#` (then `22:03:07.03#`), `00:00:00.00#`,
  `-69*31:38.1#`, `+239*21:18.4#`, `0#`, `0#`.
- After APCC's `:SL` and `:SC`, still uninitialized: `:GL#:GG#:GC#:GP#`
  `18:05:05.95#`, `06:00:00.00#` (UTC−6 negated), `11/29/26#`,
  `00:04:59.63#`.
- After APCC's `:PO#`, `:RT3#`, `:RT2#` and `:RT9#`: the status batch
  reads `199000271P000039#`, `04:03:09.11#`, `+89*59:59.0#`, `West#`,
  `-06:00:00.34#`, `-06:00:00.34#`, `22:03:08.77#`, `00:00:00.00#`,
  `-69*31:38.1#`, `+239*21:18.4#`, `-54148#`, `0#`.
- `:Rr#` answers a bare signed integer, `0#` uninitialized and `-54148#`
  after the park-off with tracking off; its units, and so a decoder, wait
  for a read at a known custom rate (A0).

A0 captures every read of the first version over each network path and
USB.

### GTOCP4, VCP4-P02-08 (the AP1100, uninitialized)

The AP1100's controller is a GTOCP4, `CP4-1284`, on `VCP4-P02-08`, read
directly over its top RS-232 port (9600 8N1) and over TCP port 23
before the upgrade stage A7 begins with
([the pier3 record](../validation/2026-12-08-ap-mount-ap1100-gto-p02-08-pier3/README.md);
the crate's fixtures `captured/vcp4-p02-08/2026-12-08-ap1100-uninitialized-serial.replies`
and `…-tcp.replies`). Powered up, not initialized and parked by
Auto-Park, with no other client:

- `:V#` `VCP4-P02-08#`; `:G^N#` `1284#`; `:G_E#` `0#`, while the same
  read with the control character itself (`0x05`) is not answered within
  2 s on either path, though `:G^N#`, `:L^R#` and `:L^D#` sent that way
  are.
- `:GOS#` `P00000000O0000#`, fourteen characters; `:GR#` `00:00.0#`
  (short); `:GD#` `+90*00:00#`; `:GH#` `0:00.0#`; `:pS#` `West#`.
- `:GC#` `1/1/0#`, the date not set; `:GL#` the controller's own running
  clock, not the host's; `:Gt#` `+42*38:00.0#`, `:Gg#` `+89*25:00.0#`
  and `:GG#` `05:00:00.00#`, a site that is not pier3's.
- `:GM#` `00:00:00.00#`; `:GP#`, `:GPH#` `00:00:00.00#` and `:GPD#`
  `+00*00:00.0#`; `:pG#` `OFF#`; `:L^R#` `255#`, a value no document
  gives, and `:L^D#` `2#`; `:AI#` `14.0#`; `:ITP#` and `:IUP#` `23#`.
- Over TCP every reply is followed by a line feed; over serial none is,
  and neither path sends anything unprompted. The two paths answer the
  same but for the clocks.

### GTOCP4, VCP4-P02-22 (the AP1100, uninitialized)

The same controller, `CP4-1284`, after its upgrade to `VCP4-P02-22`,
read directly: the probe's 24 reads over TCP port 23, UDP port 23 and
HTTP, and the further reads below (`:G^N#`, `:G^E#`, `:GPH#`, `:GPD#`,
`:pG#`, `:L^R#`, `:L^D#`, `:AI#`) over TCP
([the A7 record](../validation/2026-12-11-ap-mount-a7-ap1100-pier3/README.md);
the crate's fixtures `captured/vcp4-p02-22/2026-12-11-ap1100-uninitialized-tcp.replies`
and `…-udp.replies`). Powered up, not initialized and parked by
Auto-Park, with no other client:

- `:V#` `VCP4-P02-22#`; `:G^N#` `1284#`; `:G_E#` `0#`, and `:G^E#`
  unanswered within 2 s, as on VCP4-P02-08.
- `:GOS#` `P29000232O000039#`, sixteen characters as on rig2's
  VCP4-P02-22 at its power-up: parked, the RA tracking field `2` beside
  the parked state, guide rate 1.0×, centering rate 400–600×, slew rate
  1200×, PEM off.
- `:GR#` `00:00.0#`, short, on a connection whose other reads answer
  long (`:GD#` `+90*00:00#`, `:GA#`, `:GZ#`, `:GS#` and `:GL#` in high
  precision), until the controller receives a `:U#`; after one `:U#`,
  `00:00:00#` on that connection, on new TCP connections and over HTTP,
  20 minutes later with the power not cycled ([CMD] has it hold until
  the power is cycled). rig2's `00:00:00#` in APCC's log follows
  APCC's `:U#`. Whether VCP4-P02-08's short `:GR#` turns long after
  `:U#` is not on record. `:GD#` `+90*00:00#` either way; `:GH#` and
  `:Gh#` `0:00.0#`; `:pS#` `West#`.
- `:GC#` `0/0/0#`, the date not set, as on rig2's VCP4-P02-22; `:GL#`
  the controller's own running clock; `:Gt#` `+00*00:00.0#`, `:Gg#`
  `+89*25:00.1#` and `:GG#` `08:00:00.00#`: the latitude reads 0 where
  VCP4-P02-08 read `+42*38:00.0#`, and the UTC offset 8 where it read 5.
- `:GM#` `00:00:00.00#`; `:GP#`, `:GPH#` `00:00:00.00#` and `:GPD#`
  `+00*00:00.0#`; `:pG#` `OFF#`; `:Rr#` and `:Rd#` `0#`; `:L^R#` `255#`
  and `:L^D#` `2#`; `:AI#` `14.0#`; `:ITP#` and `:IUP#` `23#`.
- Over TCP and UDP every reply is followed by a line feed; over HTTP
  every body ends `#\x0a\x0d\x0a`. The three paths answer the same but
  for the clocks and one tenth of an arcsecond in `:GA#` over HTTP.
- Over the controller's own USB port
  ([the A7 USB record](../validation/2026-12-11-ap-mount-a7-a5-ap1100-usb/README.md)):
  an FTDI FT232R, `0403:6001`, with FTDI's default descriptors
  (`FTDI`, `FT232R USB UART`) and nothing naming Astro-Physics, at 9600
  8N1. `:V#` `VCP4-P02-22#`; `:G^N#` unanswered within 5 s; `:GR#`
  `00:00:00#` beside `:GD#` `+90*00:00#` with no `:U#` sent on the port,
  after the `:U#` over TCP: either that `:U#` reaches this port too, or
  the USB port answers the uninitialized `:GR#` long on its own, and
  these reads do not tell which; no line feed after a reply.

### The AP1100's controller

A GTOCP4 that ran `VCP4-P02-08` and now runs `VCP4-P02-22`, the firmware
rig2's controller runs (both above).

### GTOCP5 and GTOCP6

Nothing: no rig of ours has one. The P02 line is one firmware and one
command language for the three ([FW]), so the driver serves them on the
sources above.

## See also

- [The plan](../plans/astro-physics-mount.md): what the controller does
  on its own, the commitments C1–C7, and § Not verified.
- [`ap-gto-protocol`'s design](../crates/ap-gto-protocol.md): the typed
  command set, its classification and the parsers built on these notes.
- [`ap-mount`'s design](../services/ap-mount.md): the behaviour built on
  them.
- [`rusty-photon-shared-transport`](../crates/rusty-photon-shared-transport.md):
  the reply kinds the five shapes map onto.
