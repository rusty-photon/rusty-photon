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
| 2 | Calibration frames: moonlit broadband frames, moon-down O and S frames | Under way: full-Moon frames taken 2026-12-24 (below); the same fields with the Moon down due around new Moon, 2027-01-07 to 01-10 |
| — | Interim: rig2's broadband rule set from the study | Done 2026-12-24 (below) |
| 3 | Planner: allow and rank goals by predicted integration time | Continues as stage E3 of [exposure-model.md](exposure-model.md) |
| 4 | Live correction from the measured background of the frame being taken | Continues as stage E6 of [exposure-model.md](exposure-model.md) |

## Step 1: the study

### The data

rig2's light frames from the nights of 2026-12-06 to 2026-12-20, read
from a mirror of its data directory:
- 1,100 frames on disk, all through the imaging train `main`: the
  QHY600M behind a 106 mm f/5 refractor, 1.46″/px;
- 637 of them carry `image_analysis`, the sigma-clipped background
  `rp` measures as it writes a frame ([rp.md § Capture Tool
  Details](../services/rp.md#capture-tool-details), Measuring the frame);
- 615 of those under a clear sky, in a readout mode whose bias and
  gain were measured (below). A clear sky is taken here to be a site sky
  temperature at or below −20 °C; a warmer sky reads cloud.

Every frame's record holds what the fit needs: filter, exposure,
readout mode, gain, offset, pointing, altitude, airmass, time and site.
The Moon's and the Sun's positions come from `rp-ephemeris`, the
planner's own ephemeris; its altitudes agree with the recorded ones to
0.7° or better. Every frame was taken with the Sun below −17.7°.

A frame is moonlit when the Moon is above the horizon at mid-exposure;
the model's moonlight is zero below it.

| Filter | Clear frames, Moon down | Clear frames, moonlit |
|---|---:|---:|
| L | 126 | 0 |
| R | 11 | 4 |
| G | 23 | 7 |
| B | 28 | 4 |
| H | 160 | 223 |
| O | 7 | 5 |
| S | 8 | 9 |

The moonlit frames span 14–81 % illumination, 56–96° separation from
the Moon, and the Moon from the horizon to 70° up. Few broadband frames
are moonlit: on the nights before 2026-12-18 most were taken after the
waxing Moon had set, and from 2026-12-18 the Moon rule held broadband
goals back.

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
cloud does not steer it. A target, filter and mode needs at least 3
clear frames with the Moon 5° or more below the horizon, or its dark
level cannot be fixed apart from its moonlight. L on M31, H on Ced 55a,
O on J0401+3627 and S on NGC 2264 have fewer and are left out. That
leaves 567 frames, 206 of them moonlit, in 18 groups. The numbers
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
That is why R cannot be calibrated from these frames: its 4 moonlit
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
The B and G scales rest on 4 and 7 moonlit frames respectively, all on
M31, and stand as indications, not calibrations. M31's disc fills much
of the 3.9° × 2.6° field, so its light is part of M31's dark level: on
an empty field the same moonlight is a larger multiple of a darker sky,
and B and G cost more than these tables say.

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
rule, with the target 45° up and the Moon as high as the separation
lets it stand, at most 35°. Two points of the sky at altitudes 45° and
h are at most 135° − h apart, so the rule's 111–120° leaves the Moon
15–24° up at most.

| Days from full | H: rule's separation, Moon's altitude, time factor | G: same | B: same |
|---:|---|---|---|
| 0 | 60°, 35°, ×4.3 | 120°, 15°, ×13 | 120°, 15°, ×19 |
| 2 | 55°, 35°, ×3.0 | 118°, 17°, ×7.5 | 118°, 17°, ×11 |
| 4 | 45°, 35°, ×2.3 | 111°, 24°, ×4.5 | 111°, 24°, ×6.5 |
| 7 | 30°, 35°, ×1.7 | 96°, 35°, ×2.2 | 96°, 35°, ×2.8 |
| 10 | 20°, 35°, ×1.2 | 80°, 35°, ×1.3 | 80°, 35°, ×1.4 |

Near full Moon the rule lets through H frames that cost four times
their integration and broadband frames that cost thirteen to nineteen
times. Ten days from full it keeps broadband goals 80° from a Moon
whose light costs them little. The smallest separation at which a frame
costs at most twice its integration, with the Moon 35° and the target
45° up, where no two points are more than 100° apart:

| Days from full | H | G | B |
|---:|---|---|---|
| 0–2 | none | none | none |
| 4 | 60° | none | none |
| 7 | 17° | none | none |
| 10 | any (10° or more) | 18° | 34° |
| 12 | any (10° or more) | any (10° or more) | any (10° or more) |

With the Moon 15° up instead of 35° the separations shrink by only a
few degrees under the fitted extinction. That extinction is H's, the
fit's dominant filter; blue light dims more, so a low Moon costs
broadband goals less than these figures say.

### Limits

- **Broadband is barely sampled moonlit.** L has no moonlit frame, R's 4
  carry too little moonlight to stand out from the glow of its low
  moon-down frames, and B and G have 4 and 7. Step 2 exists for this.
- **O and S have no moon-down baseline** on the targets they were
  taken on, so their moonlight cannot be told from their dark level.
- **The separation dependence is tested only from 56° to 96°**, and the
  phase only from 14 % to 81 % illumination. Outside those ranges the
  model's shape is Krisciunas & Schaefer's, not this site's measurement.
- **One extinction for every filter.** Blue light dims more than red,
  so `k` belongs per filter once broadband frames can constrain it.
- **A nebula's or a galaxy's light counts as dark level.** On H
  targets in emission nebulae (vdB 34, NGC 2264, the Rosette) and on
  M31 in broadband, the background includes the object, which makes the
  Moon's relative cost there smaller than on an empty field. That is
  the cost those frames pay, and it understates an empty field's.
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

### The first full-Moon frames, 2026-12-24

Three targets that opt out of Moon avoidance, each with 3 frames in L
(60 s), R, G and B (120 s) in PhotoGraphic DSO, and 2 in H, O and S
(300 s) in High Gain Mode, the settings of rig2's existing frames:

| Target | Frames (UTC) | Moon from it | Moon's altitude | Target's altitude |
|---|---|---:|---|---|
| J0637+1005, the field of rig2's target of that name | 02:24–03:20 | 18° | 34–45° | 22–34° |
| An M81 field | 03:26–04:24 | 52–53° | 47–59° | 24–29° |
| The Leo Triplet | 06:56–07:52 | 69–70° | 76–85° | 21–33° |

The Moon was full, 100 % lit, and deep_sky took all 54 frames by
itself: the Moon rule held back every other goal. They depart from
the protocol above: deep_sky took each field soon after it cleared the
planner's 20° floor, so the targets stood at airmass 1.8–2.8, and the
M81 and Leo fields hold galaxies. Each is still compared only with
moon-down frames of its own field, whose light sits in its dark level,
and the fit carries the difference in airmass, town glow included,
through `c`. The next calibration nights catch the fields higher.

**The full-Moon prediction holds for H.** J0637 has moon-down frames in
L and H in these settings. Fitted to every other night, the model
predicted the two H frames' backgrounds to +7.2 % and +7.5 %, 18° from
a full Moon: past the 56–96° and 81 % the study had sampled, and in
the forward-scattering region where Krisciunas & Schaefer fits worst.
Moonlight there is 10.7 times the dark level, and a frame costs ten
times its integration.

**L has its first scale.** Its moonlight was 41.6 times the dark level.
moonlight.md's figures for a 21.7 mag/arcsec² sky, its 38× at 30° from
a full Moon scaled by its separation table, give about 55× at 18°, so
rig2's L sky stands about a quarter below the reference there. Its
fitted scale is about 2.7 times G's, as L's wider passband predicts.
One geometry fixes the scale but tests nothing else. With it, L at the
edge of rig2's rule (120°, 14 days), the target 45° up and the Moon as
high as the separation allows, at most 35°:

| Days from full | Rule's separation, Moon's altitude, time factor | Smallest separation for at most ×2, Moon 35° up |
|---:|---|---|
| 0 | 120°, 15°, ×11 | none |
| 4 | 111°, 24°, ×3.9 | none |
| 7 | 96°, 35°, ×2.0 | 85° |
| 10 | 80°, 35°, ×1.2 | 13° |

**Still to come.** J0637's R, G, B, O and S, and every filter on the
M81 and Leo fields, need moon-down frames of the same fields in the
same settings: the revisit around new Moon, 2027-01-07 to 01-10.

## Interim: rig2's broadband rule

The study's costs are firm enough for one change before step 3. On
2026-12-24 rig2's `planner.moon_avoidance.default`, the rule L, G and B
take there, went from 120°/14 days to 180°/7 days. With the target 45°
up and the Moon as high as the separation allows, at most 35°:

| Days from full | 120°/14 days: separation, broadband time factor | 180°/7 days: separation, broadband time factor |
|---:|---|---|
| 0–3 | 115–120°, ×5–19 | 152–180°: from a target 45° up, the Moon is down |
| 4 | 111°, ×3.9–6.5 | 136°: from a target 45° up, the Moon is down |
| 5 | 106°, ×3–5 | 119°, ×3–5 |
| 6 | 101°, ×2.5–3.7 | 104°, ×2.5–3.7 |
| 7 | 96°, ×2.0–2.8 | 90°, ×2.0–2.8 |
| 10 | 80°, ×1.2–1.4 | 59°, ×1.3–1.6 |
| 12 | 69°, ×1.1 | 46°, ×1.1–1.2 |

Near full Moon, broadband now waits for moonset. How long depends on
the target's altitude: a Moon above the horizon is at most 180° minus
the target's altitude from it, so the rule holds a target at the 20°
floor for about 2.5 days either side of full, one 45° up for about 4,
one 60° up for about 5 and one near the zenith for 7. The old rule held
only targets above 60°, one near the zenith for about 8 days. At the
old rule's edge, the frames the new rule gives up cost eleven to
nineteen times their integration at full Moon and still two and a half
to nearly four times at 6 days, just before the two rules meet at
about 6.3 days; those it takes after moonset cost none extra.
From about a week out it takes targets far closer to the Moon, where
moonlight costs it little. B's and G's scales come from M31, whose
light understates an empty field's cost, so an empty field costs
somewhat more than the table says: near full Moon, where the change
gives frames up, that makes it more cautious still, and at 10 and 12
days, where it takes frames closer to the Moon, they cost somewhat
more than shown. Those two scales come from frames 64–65° from the
Moon. The table's 59° and 46° at 10 and 12 days rest on the model's
fall-off with separation, which the study tested on H from 56° to 96°
and at 18° from a full Moon, and nowhere between 18° and 56°.

The width is 7 days, not less, because the planner ranks goals by the
separation their rules require at the call's time, the Moon up or not
(rp.md § What the planner does with it). At 7 days the broadband rule
requires more than R's, O's and S's 90°/10 days at every phase, by
4.7° at least, so moonless hours still go to broadband first. A width
of 6 days would fall below 90°/10 days from about 11.3 days after full,
and hand the week around new Moon to narrowband. H (60°, 7 days) and R,
O and S (90°, 10 days) stay as they were until the moon-down revisit
calibrates them.

## Step 3: the planner

This step continues as stage E3 of [exposure-model.md](exposure-model.md), where the fitted parameters come from the provider's publication in `rp`'s store rather than from `planner.moon_avoidance` (its D2), and the per-filter budget below stays configured.

`planner.moon_avoidance` gains a model form beside the rule. Each
filter carries the fitted scale and extinction, and a budget: the
largest time factor a goal may cost. The planner predicts a goal's
cost from the model, the target's dark level, and the frame's
exposure, read noise and conversion gain. It allows the goal while the
cost stays within the budget. A target's dark level comes from its own
moon-down frames when it has them, and otherwise from the filter's
typical dark level at the target's airmass.

Which allowed goal goes first keeps the rule's logic, and its measure
stays one figure per filter, as the rule's required separation is: the
filter's cost under a reference Moon, full and 60° away, on the
filter's typical dark level at airmass 1. Within a target, the goal
whose filter scores highest goes first while the Moon allows it. With
the Moon down every goal costs 1×, and the ranking that gives dark
hours to the goals the Moon hurts most (rp.md § What the planner does
with it) ranks by the same per-filter figure, so goals in one filter
tie and the tie-breaks rp.md gives (a target in the transit band, then
progress, then hour angle) decide between them. A per-target cost would
almost never tie and would leave those tie-breaks nothing to decide.
The dark-sky reach around the zenith stays as it is.

The conversion needs three facts per camera mode: the bias level, the
conversion gain and the read noise. `rp` records a driver's electrons
per ADU on each frame when the driver reports one, and rig2's QHY600M
reports none; the bias level and the read noise it records nowhere.
rig2's figures are in the camera table above. Whether the planner takes
them from configuration or measures them from calibration frames is for
this step's design.

## Step 4: live correction

This step continues as stage E6 of [exposure-model.md](exposure-model.md).

The frame being taken measures the real sky where the telescope points:
`frame_measured` carries its background for a capture that asks for
the measurement, as deep_sky's light frames do. Against the model's
prediction for that frame, the ratio is the haze there. Haze lit by
the Moon is patchy and brightest near the Moon, so the ratio corrects
the target being imaged, not the whole sky: a frame whose background
jumps beyond the budget holds its target back at the next pass, as the
HFR rule refocuses on soft stars, and the other candidates keep the
model's clear-air cost. A sky-quality meter at the zenith would add a
measure of the whole sky's clarity, though not of its patches. rig2's
weather station reports no sky quality, and its sky brightness in lux
reads 0–1 all night, too coarse to use.
