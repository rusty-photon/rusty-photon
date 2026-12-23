# Plan: a sky-brightness model for Moon avoidance

## Goal

`rp`'s planner holds a goal back from the Moon by a fixed rule per
filter: a required separation that shrinks with the days from full
Moon ([rp.md § Moon Avoidance](../services/rp.md#moon-avoidance)). The
rule stands in for the question it cannot ask: how much longer must
this frame integrate, in this filter, at this target, tonight, for the
signal-to-noise it would reach under a dark sky? This plan replaces the
stand-in with the answer:
- a model of the moonlit sky, calibrated per filter against the
  backgrounds rig2's frames already record;
- a planner that allows and ranks goals by the integration time the
  model predicts;
- a live correction from the frame being taken, which sees the haze no
  model can.

| Step | What | Status |
|---|---|---|
| 1 | Study: fit the model to rig2's frames and test whether it predicts them | Done 2026-12-22 (below) |
| 2 | Calibration frames: moonlit broadband frames, moon-down O and S frames | Proposed |
| 3 | Planner: allow and rank goals by predicted integration time | Proposed, after step 2 |
| 4 | Live correction from the measured background of the frame being taken | Proposed, after step 3 |

## Step 1: the study

### The data

rig2's light frames from the nights of 2026-12-06 to 2026-12-20, read
from a mirror of its data directory:
- 1,100 frames on disk, all through the imaging train `main`: the
  QHY600M behind a 106 mm f/5 refractor, 1.46″/px;
- 637 of them carry `image_analysis`, the sigma-clipped background
  `rp` measures as it writes a frame ([rp.md § Capture Tool
  Details](../services/rp.md#capture-tool-details), Measuring the frame);
- 615 of those under a clear sky, which this study takes to be a site
  sky temperature at or below −20 °C; a warmer sky reads cloud.

Every frame's record holds what the fit needs: filter, exposure,
readout mode, gain, offset, pointing, altitude, airmass, time and site.
The Moon's and the Sun's positions come from `rp-ephemeris`, the
planner's own ephemeris; its altitudes agree with the recorded ones to
0.7° or better. Every frame was taken with the Sun below −17.7°.

| Filter | Clear frames, Moon below −5° | Clear frames, Moon above 5° |
|---|---:|---:|
| L | 108 | 0 |
| R | 11 | 3 |
| G | 20 | 7 |
| B | 24 | 4 |
| H | 154 | 213 |
| O | 7 | 5 |
| S | 8 | 6 |

The moonlit frames span 14–81 % illumination, 56–96° separation from
the Moon, and the Moon from the horizon to 70° up. Few broadband frames
are moonlit, because the Moon rule held broadband goals back once it
went live on 2026-12-18.

### The camera

Three facts the conversion to electrons and to integration time needs,
measured from rig2's own calibration frames:

| Readout mode, gain, offset 30 | Bias (sigma-clipped mean, ADU) | e⁻/ADU (pairs of flats) | Read noise (bias spread × gain) |
|---|---:|---:|---:|
| High Gain Mode 16BIT, 56 | 487.3 | 0.337 | 1.3 e⁻ |
| PhotoGraphic DSO 16BIT, 30 | 489.6 | 0.377 | 2.4 e⁻ |
| Extend Fullwell 2CMS, 26 | 495.5 | 0.974 | 5.1 e⁻ |
| Extend Fullwell 2CMS, 0 | 490.1 | 1.296 | 5.4 e⁻ |

The gain is the textbook photon transfer: the variance of the
difference of two flats of one filter and exposure, at about half the
full well, against their mean above bias. Each mode's pairs, two to
four of them, agree to within 0.003 e⁻/ADU. The read noise includes the bias's fixed pattern.
The frames' own background noise gives a gain up to half as large, because
stars, gradients and nebulosity add variance that is not shot noise.

There are no imaging-camera darks. A frame's background above bias is
therefore sky plus dark current, and the fit folds the dark current
into each target's dark level. That is right for the cost: dark
current is noise a frame pays with or without the Moon.

### The model

For each frame, the background above bias, per second, in electrons:

```text
rate = b[target, filter, mode] × (1 + c × (X − 1)) + s[filter] × B_moon(k)
```

- `b` is the target's dark level in that filter and mode: the dark
  sky, any nebulosity in the target's background, and dark current.
- `X` is the target's airmass (Kasten & Young 1989). `c` is how fast
  the dark sky brightens toward the horizon: airglow, and the glow of
  towns low on the horizon.
- `B_moon` is Krisciunas & Schaefer 1991, in nanoLamberts, as
  [moonlight.md § The model](../references/moonlight.md#the-model)
  writes it out. The Moon's own light is dimmed by its true airmass
  (Kasten & Young), not the model's capped one, and its zenith
  distance, the target's, their separation and the Moon's phase come
  from the ephemeris. `B_moon` is 0 with the Moon below the horizon.
- `s` converts the V-band model to each filter's electrons per second
  per pixel, the filter's bandwidth and throughput included. `k` is
  the extinction, one value for every filter.

The fit is least squares on the logarithm of the rate, with a robust
loss (soft L1, scale 0.05) so a satellite trail or a frame under thin
cloud does not steer it. A target, filter and mode with fewer than 3
moon-down frames is left out, since its dark level and its moonlight
cannot be told apart: L on M31, H on Ced 55a, O on J0401+3627 and S on
NGC 2264. That leaves 567 frames, 206 of them moonlit, in 18 groups. The numbers
below come from these formulas applied to the frames' records, with
SciPy's least squares; the scripts are not part of the repository.

### Results

**The model predicts the moonlit sky to a few percent.** Fitted to every
night but one and asked for that night's moonlit frames, it predicts
them with a median error of 2.8 %, and 90 % of them within 9 %, over
203 frames on six nights. Fitted to all of them, the residual is 4.5 %
rms (natural log), 5.1 % on the moonlit frames.

| Night left out | Moonlit frames | Median error | Spread (rms, natural log) |
|---|---:|---:|---:|
| 2026-12-12 | 4 | −9.1 % | 0.11 |
| 2026-12-14 | 25 | −5.8 % | 0.33 |
| 2026-12-16 | 28 | +4.4 % | 0.05 |
| 2026-12-17 | 57 | +2.2 % | 0.06 |
| 2026-12-18 | 61 | +0.4 % | 0.03 |
| 2026-12-19 | 28 | −6.2 % | 0.06 |

**Haze is what it cannot see.** The worst moonlit frame the cloud
screen kept is an M31 G frame at 01:25 UTC on 2026-12-15: 52 % above
the model, with 11,800 stars against the 14,000–17,000 of the frames
before it, while the sky temperature rose from −32 to −27 °C. Six
minutes later a B frame read 136 % above the model with 4,300 stars,
under a third of the 14,000–15,000 later that night, at −19.8 °C, just
outside the screen. Thin cloud lit by the Moon brightens the sky far
beyond what clear air scatters, and the sky temperature catches it only
once it thickens.

**Extinction k = 0.061 mag/airmass**, low, as red light's is at a
clear site. H frames dominate the fit; a single `k` for every filter is
a simplification step 3 drops. The dark sky brightens by 37 % per unit
of airmass (`c` = 0.37), and faster near the horizon: M31's moon-down
R frames at airmass 2.3–3.1 read up to twice its frames at airmass 1.0.
That is why R cannot be calibrated from these frames: its 3 moonlit
frames had a crescent low in the west, and the low frames' extra glow
outweighs their moonlight.

**What moonlight costs, per filter.** The moonlit sky as a multiple of
each target's dark level, with the Moon 35° and the target 45° up:

| Filter (target, mode) | Full Moon, 60° away | Full Moon, 90° away | 7 days from full, 90° away |
|---|---:|---:|---:|
| B (M31, PhotoGraphic DSO) | 28.7 | 20.9 | 2.2 |
| G (M31, PhotoGraphic DSO) | 17.6 | 12.8 | 1.4 |
| H (J0401+3627, High Gain Mode) | 4.1 | 3.0 | 0.3 |

G agrees with moonlight.md's 19× for a dark site of 21.7 mag/arcsec²
at full Moon and 60°. Blue scatters more, as Rayleigh's λ⁻⁴ predicts.
The B and G scales rest on 4 and 7 moonlit frames respectively, and
stand as indications, not calibrations.

A multiple of the sky is not yet a cost: a frame whose noise is mostly
read noise pays little for a brighter sky. The integration time a
faint target needs for the same signal-to-noise grows by

```text
time factor = (dark + moon + RN²) / (dark + RN²)
```

in electrons per frame, where `dark` is the frame's dark level, `moon`
the moonlight, and `RN` its read noise. A 300 s H frame in High Gain
Mode collects about 5 e⁻ of dark level against a read noise of 1.3 e⁻,
so read noise softens its cost a little. A 120 s B or G frame in
PhotoGraphic DSO collects 24–30 e⁻ against 2.4 e⁻, and pays almost in
full.

**The fixed rule does not hold the cost steady.** rig2's 188 clear H
frames in High Gain Mode with the Moon up all lie inside what rig2's
rule for H allows (60°, 7 days), those taken before the rule went live
included, and they cost a median 1.42× the integration, 1.62× at
the 90th percentile, 1.84× at most. The model's cost at the edge of the
rule, with the Moon 35° and the target 45° up:

| Days from full | H: rule's separation, time factor | G: rule's separation, time factor | B: rule's separation, time factor |
|---:|---|---|---|
| 0 | 60°, ×4.2 | 120°, ×14 | 120°, ×22 |
| 2 | 55°, ×3.0 | 118°, ×8.1 | 118°, ×12 |
| 4 | 45°, ×2.3 | 111°, ×4.6 | 111°, ×6.7 |
| 7 | 30°, ×1.7 | 96°, ×2.2 | 96°, ×2.8 |
| 10 | 20°, ×1.2 | 80°, ×1.3 | 80°, ×1.4 |

Near full Moon the rule lets through H frames that cost four times
their integration and broadband frames that cost fourteen to
twenty-two times. Ten days from full it keeps broadband goals 80° from
a Moon whose light costs them little. The smallest separation at which
a frame costs at most twice its integration, by the same model:

| Days from full | H | G | B |
|---:|---|---|---|
| 0–2 | none | none | none |
| 4 | 60° | none | none |
| 7 | 17° | none | none |
| 10 | any (10° or more) | 18° | 34° |
| 12 | any (10° or more) | any (10° or more) | any (10° or more) |

With the Moon 15° up instead of 35° the separations shrink by only a
few degrees, since this site's extinction is low.

### Limits

- **Broadband is barely sampled moonlit.** L has no moonlit frame, R's 3
  carry too little moonlight to stand out from the glow of its low
  moon-down frames, and B and G have 4 and 7. Step 2 exists for this.
- **O and S have no moon-down baseline** on the targets they were
  taken on, so their moonlight cannot be told from their dark level.
- **The separation dependence is tested only from 56° to 96°**, and the
  phase only from 14 % to 81 % illumination. Outside those ranges the
  model's shape is Krisciunas & Schaefer's, not this site's measurement.
- **One extinction for every filter.** Blue light dims more than red,
  so `k` belongs per filter once broadband frames can constrain it.
- **A nebula's light counts as dark level.** On H targets in emission
  nebulae (vdB 34, NGC 2264, the Rosette) the background includes the
  nebula, which makes the Moon's relative cost there smaller than on an
  empty field. That is the cost the frame actually pays.
- **Clear air only.** The sky temperature screens out cloud but not
  thin haze (the M31 frames above). Step 4 is for this.

## Step 2: calibration frames

What the study lacks, the rule itself prevents: it holds broadband goals
back from a bright Moon, so rig2 takes no moonlit broadband frames.
Calibration frames come from a target that opts out of Moon avoidance
(`scheduling.avoid_moon: false`, [rp.md § A target that opts
out](../services/rp.md#a-target-that-opts-out)):
- on clear nights from first quarter through last quarter, short
  frames through L, R, G, B, O and S on two or three empty fields chosen
  at different separations from the Moon (about 40°, 70° and 110°), for
  an hour or two after moonrise or before moonset, so the Moon's
  altitude changes across the set;
- the same fields again on a moonless night, for their dark levels;
- frames above airmass 2 left out, or taken toward several azimuths, so
  town glow does not pose as moonlight.

A few dozen frames per filter fix each filter's scale and, with the
Moon's altitude varying, its extinction.

## Step 3: the planner

`planner.moon_avoidance` gains a model form beside the rule. Each
filter carries the fitted scale and extinction, and a budget: the
largest time factor a goal may cost. The planner predicts a goal's
cost from the model, the target's dark level, and the frame's
exposure, read noise and conversion gain. It allows the goal while the
cost stays within the budget, and prefers the cheapest. A target's dark
level comes from its own moon-down frames when it has them, and
otherwise from the filter's typical dark level at the target's airmass.

## Step 4: live correction

The frame being taken measures the real sky where the telescope points:
`frame_measured` carries its background. Against the model's prediction
for that frame, the ratio is tonight's haze, and the planner applies it
to every candidate in the same filter until the next frame says
otherwise. A frame whose background jumps beyond the budget holds its
target back at the next pass, as the HFR rule refocuses on soft stars.
A sky-quality meter at the zenith would give the same correction for
the whole sky at once. rig2's weather station reports no sky quality,
and its sky brightness in lux reads 0–1 all night, too coarse to use.
