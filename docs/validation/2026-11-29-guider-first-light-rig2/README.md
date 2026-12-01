# rig2's native guider: first light under `rp`, 2026-11-29 to 2026-12-01

The native guider's stage G7
([the plan](../../plans/native-guider.md#staging)) takes rig2 on sky
under `rp` in four steps, each recorded with any fix it turns up. The
first, the bring-up, is
[its own record](../2026-11-28-guider-bring-up-rig2/README.md). This
record holds the second: first light, a calibration and guiding on sky
that settle `mount.min_pulse` and the control values for the Mach 1.
The bring-up's night, 2026-11-28 at the rig, is night 1. Night 2 is
2026-11-29 at the rig, and night 3 is 2026-12-01 UTC, the rig's night of
2026-11-30.

**First light passes.** On 2026-11-29 at the rig, `rp`'s `start_guiding`
calibrated the Mach 1 through
[G7a's bridge](../2026-11-27-mount-bridge-mach1-gto-rig2/README.md) on
the east pier side and guided. Ten minutes measured 0.45″ total RMS.
The guider then kept guiding through guided subs on the QHY600M, a focus
run and 42 clear minutes of an hour in Hα, at 0.60″ to 0.61″. On
2026-12-01 UTC it guided an hour in Hα of the Rosette Nebula at 0.47″
over 1,339 frames, with no star lost.

**The Mach 1 guides on the defaults.** `mount.min_pulse` stays at 20 ms
and every control value at `guider.md`'s default (§ The values for the
Mach 1). No setting of the guider changed through this record, except
`stars.max` for one test run, put back after it.

**Cloud found a defect, now fixed and tested on sky.** When cloud came
over on night 2, the guider steered on light that did not move with
the mount and pushed the mount 4.7′ off in RA
([#1990](https://github.com/rusty-photon/rusty-photon/issues/1990)).
The fix ([#1993](https://github.com/rusty-photon/rusty-photon/pull/1993))
holds a star whose flux falls under a tenth of its brightest reference
as lost, unless the other stars place it. On night 3 a test dimming the
stars 16 to 23 times did what the fix says: with two stars the run
waited out the dimming with no pulse sent, and with eight it kept
guiding (§ Night 3).

This is the fourth kind of record [the index](../README.md) names: a
check a plan's stage asks for on a rig. Its evidence:

- [nights.txt](nights.txt): the two nights through `rp`, call by call,
  with `rp`'s answers;
- [guiding.txt](guiding.txt): the stored calibration, and the guiding
  statistics of each part of each night, from the guide logs;
- the guider's guide logs, as it wrote them on rig2:
  [night 2](PHD2_GuideLog_2026-11-29_195852.txt), and night 3's three,
  one for each start of the service:
  [run A](PHD2_GuideLog_2026-12-01_031640.txt),
  [run B](PHD2_GuideLog_2026-12-01_032157.txt) and
  [the Rosette hour](PHD2_GuideLog_2026-12-01_033333.txt);
- [guide-stats.py](guide-stats.py): the script that reads guiding.txt's
  statistics out of the logs;
- [dim-run.sh](dim-run.sh), with [guidecam-gain.ps1](guidecam-gain.ps1)
  and [guider.ps1](guider.ps1) that it runs on the rig: night 3's
  dimming test. The rig's user name in dim-run.sh's script path, line 4,
  is replaced by `<user>`;
- [guider-frames.txt](guider-frames.txt): the guider's per-frame debug
  line, with each frame's HFD, on night 3;
- [star-shapes.txt](star-shapes.txt) and
  [star-shapes.py](star-shapes.py): the QHY600M's stars, by `rp`'s
  `measure_stars`, across six frames.

## What was tested

| | |
|---|---|
| Rig | rig2: Windows 11 Pro 25H2 x64 (build 26200), as in G7a's record |
| Mount | Astro-Physics Mach 1 GTO, firmware `VCP4-P02-22`, through G7a's bridge: Telescope 0 on `http://127.0.0.1:11190`, UniqueID `7159159E-BEFF-4370-A997-AF8F43FBCC45`. Guide rates 1.0× sidereal on both axes |
| Guide camera | QHY5III678M, `QHY5III678M-4a94be45b27d3aa79`, `qhy-camera`'s device 1, on the off-axis guider behind the main focuser, binned 2 × 2: 1928 × 1090 frames at 1.5567″/px, 2 s exposures, gain 30 |
| Guider configuration | As the bring-up record's configuration.txt § 2 holds it, unchanged: every value of `mount`, `control`, `stars`, `calibration` and `settling` at its default |
| Main train | QHY600M, `QHY600M-3b1ea54688eb9f9d7`, `qhy-camera`'s device 0, at −10 °C, gain 30 and offset 30, 9576 × 6384 at 1.463″/px; its filter wheel's L and H (Hα); the FocusLynx, which the guide camera shares |
| Night 2 | 2026-11-29 at the rig (CST, UTC−6), 2026-11-30 01:15 to 03:56 UTC. Nightly `g534d682` (`main` at `534d682d`), installed 2026-11-29 |
| Night 3 | 2026-12-01 09:11 to 10:48 UTC. Nightly `g62c1fa5` (`main` at `62c1fa59`, with #1993), installed at 09:11 from the build's MSI, with `RUST_LOG=info,guider=debug` set on the guider's service |

## Night 2: the calibration and guiding

In order, from [nights.txt](nights.txt) and the night's guide log. Times
are UTC unless marked as the rig's.

1. **The bridge.** The bridge's start task was run by hand at 19:15:11
   at the rig, with the mount parked, as G7a holds it.
2. **Pointing.** `rp`'s `unpark` and `set_tracking`, then `slew` to the
   field at RA 22h50m, Dec +5° (J2000), on target in 26 s at 01:57:35:
   east pier side, altitude 59.6°, about an hour west of the meridian.
   `rp`'s `open_cover` opened the cover in 6.1 s, and only then did the
   guider's loop start. It selected 8 stars.
3. **The calibration.** `rp`'s `start_guiding` at 01:58:46 found no
   stored calibration, so the guider calibrated first, from 19:58:52 to
   20:01:32 at the rig. Its record, as the guider stores it (guiding.txt
   § 1):

   | | Angle | Rate | Against 1.0× sidereal | Steps |
   |---|---|---|---|---|
   | RA | 185.7° | 8.33 px/s at the equator | 86 % of 9.66 px/s | 14 of 216 ms |
   | Dec | 93.7° | 9.76 px/s | 101 % of 9.66 px/s | 12 of 215 ms |

   The axes are 2.0° from orthogonal, Dec's backlash measured 884 ms,
   and the guider raised no warning. Its rate check warns at 20 %
   ([guider.md § Calibration](../../services/guider.md#calibration)).
   The East leg ended 4.5 px past where the West leg began, so the field
   drifted about 2.3 px in RA over each leg of about 40 s. A drift
   against the West leg lowers the rate it measures. Taken out of both
   legs, it leaves 9.1 px/s, 94 % of the guide rate's. The bring-up's
   West leg, cut short at Dec +10.15°, measured 10 % above it.
4. **Run 1.** `start_guiding` answered after 183.6 s, settled at 0.69″
   over 7 frames. The run measured 0.57″ over 116 steps, until
   `stop_guiding` at 02:06:46 stopped it, so that `qhy-camera` could
   restart and serve the QHY600M, powered on just after.
5. **Run 2.** `start_guiding` at 02:08:42 guided on the stored
   calibration and settled in 19.1 s. Its first 10 minutes measured
   0.45″ total RMS (RA 0.35″, Dec 0.28″) over 230 steps, with no star
   lost (guiding.txt § 2b).
6. **Guided subs.** On the QHY600M in L, a 5-minute and a 15-minute sub,
   from 02:25:40 to 02:45:45, guided at 0.60″ over 444 steps. The first
   attempt at the 5-minute sub was lost (§ Found on the nights).
7. **Focus.** focus-model's `focus_train` on the main train in H paused
   the guider's corrections from 02:46:24 to 02:48:16 and moved the
   FocusLynx from 29440 to 29340, a fit of R² 0.991. Its check frame
   measured 0.86 px HFR. The first step after the pause found the guide
   stars 3.9 px off in RA, the image moved by the focuser. Two
   corrections, of 287 ms and 80 ms West with 162 ms and 69 ms North,
   brought them within 0.3 px by the third frame.
8. **An hour in Hα.** The hour began at 02:49:24. Until cloud came over
   at 03:31:40, the guider held 0.61″ over 929 steps, at RA 0.49″ and
   Dec 0.37″, its stars at signal-to-noise 125 to 341.
9. **The cloud.** From 03:31:40 to the stop at 03:52:41 there were 196
   star-lost frames and 247 steps at 4.34″. Between the star-lost frames,
   the guider kept one "star" whose position did not move with the mount,
   and sent it the same East correction frame after frame
   ([#1990](https://github.com/rusty-photon/rusty-photon/issues/1990)).
   At the stop, by hand, the mount read RA 22.8613 h and Dec +5.1521°,
   4.7′ in RA and 34″ in Dec from where the slew had put it. The hour's
   frame has sharp cores from the clear minutes, and trails about 190 px
   (4.6′) long from the cloud.

## Night 3: the fix on sky, and an hour guided

On `g62c1fa5`, with the fix from #1993 and the guider logging each
frame's HFD at debug level.

**The fix, tested.** On a field at RA 6.25 h, Dec +10°, the guider
guided with the guide camera's gain at 90. Then the gain went to 0 for
about 65 s and back to 90. Gain 0 cuts the guide stars' flux 16 to 23
times, under the tenth of their brightest reference that the fix
refuses. In run A the dimmed stars still measured signal-to-noise 62 to
70, so they were found and judged by their flux. Two runs, driven by
[dim-run.sh](dim-run.sh), from [nights.txt](nights.txt) § 22 and § 24
and their guide logs:

| Run | `stars.max` | Through the dimming | When the gain came back |
|---|---|---|---|
| A | 8 | The median flux fell from 797,000 to 35,000 at frame 46, and every frame stayed a guide step: 0.45″ over the 25 dimmed frames, 46 to 70, at signal-to-noise 62 to 70, and 0 star-lost. The stars place one another, which keeps them usable at any flux | 0.43″ |
| B | 2 | Frames 29 to 54 were 26 star-lost frames in a row, and no pulse was sent. Two stars cannot place each other, so the flux test alone judges them | Frame 55, 6 s after the gain was set back, was a guide step, at flux 865,000, back at the reference from before. Its correction, 50 ms West and 41 ms North, took out the 0.75 px the field drifted in 70 s unguided |

Before #1993, run B's tenth dimmed frame would have started the
reference again at the dimmed level, and the run guided on.

Two things this test does not show. The dimming is uniform, as cloud
is, but cuts the noise with the signal, so the stars stay well found.
And run A's guiding through a 23-fold dimming is the designed exception
for stars that place one another; the fix leaves it as it was.

**The Rosette hour.** At RA 6h32m, Dec +5° (J2000), east pier side:

- `focus_train` on the main train in H moved the FocusLynx from 29340
  to 29353, a fit of R² 0.999 over 8 samples, at 1.03 px HFR.
- `start_guiding` guided on the stored calibration, taken at Dec +5.1°
  on night 2, and settled at 0.64″ over 10 frames.
- The hour, from 09:34:31 to 10:34:31, guided at **0.47″ total RMS**
  (RA 0.39″, Dec 0.26″) over 1,339 steps, with no star lost. The
  corrections were 378 in RA (183 West, 195 East) and 162 in Dec (104
  North, 58 South), none longer than 72 ms. The guide stars held
  signal-to-noise 356 to 485 (guiding.txt § 3c).
- The guider's debug line gave an HFD for each of the 1,339 frames. The
  median eased from 3.11 px in the first 10 minutes to 2.83 px in the
  last (guider-frames.txt § 2).
- The frame holds 16,624 stars at a median FWHM of 3.6″, with no trail
  (star-shapes.txt).

## The values for the Mach 1

What first light settles, from the guiding of both nights' clear
minutes:

| Setting | Value | What the nights show |
|---|---|---|
| `mount.min_pulse` | 20 ms, the default | The corrections run from 20 ms to under 100 ms, their medians 27 to 31 ms on RA and 30 to 39 ms on Dec. A correction of 20 to 30 ms moves the stars 0.3″ to 0.45″, inside the seeing, so the guide log cannot show whether the Mach 1 delivers each one in full. Nothing shows one lost: through APCC the driver passes each pulse to the mount as a length in milliseconds (the bring-up record's APCC lines, `:Mw219#`) |
| `control.ra.aggression`, `control.ra.hysteresis` | 0.7 and 0.1, the defaults | RA held 0.35″ to 0.49″ RMS, correcting both ways. A frame's RA error carries into the next by a correlation of +0.04 to +0.43: corrections that overshoot would make it negative. The stored RA rate, 14 % under the guide rate's, lengthens each correction by about 16 %, as an aggression of 0.81 would, still under 1 |
| `control.dec.aggression`, `control.dec.reversal_frames` | 1.0 and 3, the defaults | Dec held 0.26″ to 0.41″ RMS. A frame's Dec error carries into the next by +0.34 to +0.52, as Dec waits three frames before it reverses |
| `control.min_move_px` | Unset: 0.251 px by the formula | — |
| `settling` | 0.5 px for 10 s, within 1 min, the defaults | Run 2 settled in 19 s on the stored calibration, and the Rosette's start in 10 frames. Run A, at gain 90, did not settle within the minute: at that gain the star jitter crossed 0.5 px every few frames, on top of a steady 0.3 px in RA, and guiding went on |

The correlations are guiding.txt's, made by
[guide-stats.py](guide-stats.py) over the clear windows of § 2 and § 3c.

## Found on the nights

- **Cloud steered the guider**
  ([#1990](https://github.com/rusty-photon/rusty-photon/issues/1990),
  closed by [#1993](https://github.com/rusty-photon/rusty-photon/pull/1993)).
  Above, night 2 item 9, and the test on night 3.
- **A capture checked its target only after the exposure**
  ([#1980](https://github.com/rusty-photon/rusty-photon/issues/1980),
  closed by [#1999](https://github.com/rusty-photon/rusty-photon/pull/1999)).
  The first 5-minute sub named a target the store did not hold yet. It
  ran its five minutes, then answered `unknown target` and kept nothing.
- **The QHY600M's cooler ran before anything commanded it**
  ([#1981](https://github.com/rusty-photon/rusty-photon/issues/1981),
  open). On night 2, `rp`'s `get_camera_info` read the sensor at −7.1 °C
  with the cooler on in the second `start_cooldown` began. On night 3,
  before `rp`'s cooldown, it read −6.5 °C with the cooler off.
- **After a restart of the mount's controller, APCC's start unparks the
  Mach 1 and sets it tracking**
  ([#1982](https://github.com/rusty-photon/rusty-photon/issues/1982),
  open). This happened at 18:05 on 2026-11-29 at the rig, with the
  bridge down. The owner parked it at 19:14. G7a's hold rests on a
  parked mount staying parked through APCC's start.
- **`dsd-fp2` would not come up while its panel was unpowered**
  ([#1983](https://github.com/rusty-photon/rusty-photon/issues/1983),
  closed by [#1992](https://github.com/rusty-photon/rusty-photon/pull/1992),
  which reached `main` after night 3's build).
- **focus-model focuses only when asked directly**
  ([#1984](https://github.com/rusty-photon/rusty-photon/issues/1984),
  open, deferred by the owner). `rp`'s own `auto_focus` sweeps a guiding
  train only, so the main train was focused through focus-model's
  `focus_train`.
- **The hour's stars are longer than the short frames'** (star-shapes.txt).
  The Rosette hour's median eccentricity is 0.61, against 0.35 and 0.44
  in two focus-sweep frames of the same night, field and filter, whose
  stars are a little sharper, 2.0 and 2.1 px FWHM against the hour's
  2.4 px. Night 2's focus check reads 0.43. In the hour it runs from 0.38
  at the top centre to 0.77 at the bottom left, so the elongation builds
  up through the exposure. A field turning slowly about the guide star,
  which sits beyond the main sensor's edge, as a polar axis a few
  arcminutes off turns it, fits that pattern. The guide log shows such a
  drift in Dec, and does not show the turn. Guiding about the main
  sensor's centre is
  [#2005](https://github.com/rusty-photon/rusty-photon/issues/2005).
- **The best focus differs across the main sensor** (star-shapes.txt).
  At 29365, 12 steps past the best focus, the right third's stars are
  13 % to 25 % wider in FWHM than the left third's. At 29343, 10 steps
  short of it, they are 11 % to 17 % narrower. In the Rosette hour, at 29353, they are
  17 % to 19 % wider. That is how a sensor tilted against the focal
  plane reads, and it changes star size more than shape.

## What this leaves

- **The evaluation session** of the plan's § 9: guided subs at the
  rig's usual exposure and short exposures of the same field in the same
  hour, with a dither and its settle. rig2 has not dithered yet.
- **The unattended night** of § 9. It needs `session-runner`'s
  configuration on rig2, which it does not have, and the bridge up all
  night in the owner's session. Its limit is a median eccentricity of at
  most 0.6, which rig2 sets no other value for. The Rosette hour's 0.61
  is just over it, and short frames are well under it, so the night's
  sub length matters.
