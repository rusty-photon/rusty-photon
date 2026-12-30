# Moonlight and the Night Sky

What the Moon does to a deep-sky frame, what that depends on, how
other schedulers keep their filters away from it, and the values
`rp`'s planner is set up with. `rp`'s rule itself is specified in
[rp.md § Moon Avoidance](../services/rp.md#moon-avoidance); this page
is the reasoning behind it.

## What moonlight costs a frame

Moonlight is sunlight scattered by the lunar surface and then by the
air: a broad continuum that adds to the sky background of every frame
taken while the Moon is up. It costs a frame in two ways.

- **Signal-to-noise.** Once the sky dominates a frame's noise, which a
  broadband frame's sky does at any dark site, the time a target needs
  to reach a given signal-to-noise grows in proportion to the sky's
  brightness. Moonlight that adds as much again as the dark sky
  doubles it; moonlight at twenty times the dark sky costs twenty-one
  times the integration for the same result.
- **Gradients and glare.** The moonlit sky brightens toward the Moon,
  so a frame near it carries a gradient whose removal leaves its
  photon noise behind. Moonlight that reaches the objective or the
  corrector directly scatters inside the tube and gives glare and
  reflections, through any filter.

## The model

The standard model of the moonlit sky is Krisciunas & Schaefer (1991,
PASP 103, 1033). It gives the V-band surface brightness that scattered
moonlight adds at a point of the sky, from five inputs: the Moon's
phase angle α (0° at full Moon, 180° at new), the Moon's zenith
distance Z<sub>m</sub>, the sky point's zenith distance Z, their
angular separation ρ, and the extinction coefficient k (mag per
airmass). As [specsim implements
it](https://specsim.readthedocs.io/en/latest/_modules/specsim/atmosphere.html):

```text
m_moon(α) = −12.73 + 0.026·|α| + 4×10⁻⁹·α⁴          (Moon's V magnitude)
I*        = 10^(−0.4·(m_moon + 16.57))              (illuminance, foot-candles)
f(ρ)      = 10^5.36·(1.06 + cos²ρ) + 10^(6.15 − ρ/40)   (Rayleigh + Mie, ρ in degrees)
X(Z)      = (1 − 0.96·sin²Z)^(−1/2)                 (scattering airmass)
B_moon    = f(ρ)·I*·10^(−0.4·k·X(Z_m))·(1 − 10^(−0.4·k·X(Z)))   (nanoLamberts)
μ_V       = (20.7233 − ln(B_moon / 34.08)) / 0.92104   (mag/arcsec²)
```

The model was fitted to V-band data alone. Its authors give an
accuracy of 8–23 %, and it is least reliable with the Moon below about
10° altitude ([Winkler 2022](https://arxiv.org/abs/2205.07773), which
also finds its aerosol term fits measurements worst 10–20° from the
Moon). It describes clear air; haze and thin cloud brighten the sky
near the Moon well beyond it. Its airmass never exceeds 5, so near the
horizon it dims the Moon's own light too little: at 5° altitude the
true airmass is about 10, at 2° about 19. This page's low-Moon figures
dim the Moon's light by the true airmass (Kasten & Young 1989) instead.

The figures below come from this model, for the Moon at 35° altitude
and the target at 45°, in clear air (k = 0.15), unless a row says
otherwise.

## What the cost depends on

### The Moon's phase

The Moon's brightness falls much faster than its lit fraction, because
its rough surface brightens sharply toward full, where it casts no
shadows we can see:

| Moon | Phase angle | Lit fraction | Brightness, full Moon = 1 |
|---|---|---|---|
| Full | 0° | 1.00 | 1 |
| 3 days from full | 37° | 0.90 | 0.41 |
| 5 days from full | 61° | 0.74 | 0.22 |
| Quarter | 90° | 0.50 | 0.09 |
| 4 days from new | 130° | 0.18 | 0.016 |
| 2 days from new | 155° | 0.05 | 0.003 |

A quarter Moon is half lit and a tenth as bright as a full one, so a
limit on the lit fraction is a poor stand-in for the Moon's brightness.
A rule that follows the days from full Moon follows the brightness far
more closely.

### Whether the Moon is up

A Moon below the horizon adds nothing. Above it, a low Moon helps
less than it seems to. A full Moon 60° from the target, as a multiple
of a dark site's sky (21.7 mag/arcsec²):

| Moon's altitude | 60° | 25° | 15° | 10° | 5° | 2° |
|---|---|---|---|---|---|---|
| Moonlight ÷ dark sky | 21 | 18 | 15 | 11 | 5.9 | 1.7 |

Only in its last few degrees above the horizon does the Moon fall to
the dark sky's own level, which it crosses in minutes as it rises or
sets. Hazy air dims a low Moon more, and brightens the sky near it
more too.

### The separation

Scattered light falls steeply over the first 30° from the Moon, where
aerosols scatter it forward, and hardly at all beyond 60°. It is
least near 90°, and grows again toward the anti-Moon point, where air
molecules scatter it back:

| Separation | 10° | 20° | 30° | 45° | 60° | 90° | 120° | 150° | 180° |
|---|---|---|---|---|---|---|---|---|---|
| Scattered light, 90° = 1 | 5.0 | 3.6 | 2.7 | 1.9 | 1.4 | 1.0 | 1.2 | 1.7 | 1.9 |

Going from 30° to 90° gains less than a factor of three; going from a
full to a quarter Moon gains eleven. ESO makes the same observation
from Paranal: for B to R the sky can be darker 60–70° from the Moon
than 120° from it ([ESO, observing
conditions](https://www.eso.org/sci/observing/phase2/ObsConditions.html)).
So a large required separation does not buy a darker sky by distance.
It holds the frame back until the Moon is low on the far side of the
sky, or down, and a required separation above 90° at full Moon means
that and nothing more.

### How dark the site is

Moonlight adds to the dark sky, so what a frame loses is their ratio.
The darker the site, the larger the ratio and the stricter the rule
it needs. Moonlight as a multiple of the dark sky (sky-limited
integration time grows by 1 + this):

| Moon | Dark sky 21.7 mag/arcsec² (30° / 60° / 90°) | 20.8 (30° / 60° / 90°) | 19.5, suburban (30° / 60° / 90°) |
|---|---|---|---|
| Full | 38 / 19 / 14 | 16 / 8.5 / 6.2 | 5.0 / 2.6 / 1.9 |
| 5 days from full | 8.3 / 4.3 / 3.1 | 3.6 / 1.9 / 1.4 | 1.1 / 0.57 / 0.41 |
| Quarter | 3.4 / 1.8 / 1.3 | 1.5 / 0.77 / 0.56 | 0.45 / 0.23 / 0.17 |
| 4 days from new | 0.58 / 0.30 / 0.22 | 0.26 / 0.13 / 0.10 | 0.08 / 0.04 / 0.03 |

At a dark site a broadband frame taken with a full Moon up costs about
twenty times its dark-sky integration 60° from the Moon. While the
Moon stands 10° or more above the horizon it costs at least about seven
times: that is the best the sky allows, with the Moon at 10° and the
target near the zenith, 88° from it. A crescent a few days from new
costs little anywhere.

### Transparency and the target's altitude

Hazier air scatters more moonlight: at k = 0.25 instead of 0.15 the
moonlit sky is about 0.3 mag brighter, and aerosols widen the bright
region around the Moon far more than that average suggests. A lower
target looks through more of the lit air: a full Moon 60° away lights
the sky 0.85 mag brighter at 20° altitude than at 70°.

### The filter's wavelength

Air molecules scatter light in proportion to λ⁻⁴ (Rayleigh). At OIII's
501 nm they scatter about three times as much moonlight as at Hα's
656 nm; aerosols depend on wavelength far less. Among broadband
filters L and B suffer most and R least, and among narrowband filters
OIII suffers more than Hα and SII. Rubin's survey schedules by this:
its u filter is in the camera only while the Moon is less than 40 %
lit, and z takes its place otherwise ([Rubin community
forum](https://community.lsst.org/t/u-band-filter-swap-time/3802)).

### The filter's bandwidth and the camera's noise

A narrowband filter cuts moonlight and the dark-sky continuum by the
same factor, so it does not change their ratio. What it changes is
whether the sky dominates the frame's noise. A short narrowband
frame at a dark site collects a sky of a few electrons per pixel,
comparable to the camera's read noise, so moonlight that stays below
that floor costs little. A broadband frame's sky is far above it, and
it pays in full.

For a rig2-like train (106 mm aperture at f/5, 3.76 µm pixels,
1.46″/px; read noise 1.5 e⁻, dark current 0.002 e⁻/s, quantum
efficiency × throughput 0.64; a dark-sky continuum of 21.7
mag/arcsec² at every wavelength), the integration time a frame needs
for the same signal-to-noise, when moonlight adds 1, 3 or 10 times the
dark sky in the filter's band:

| Filter, frame | Dark sky per pixel | +1× | +3× | +10× |
|---|---|---|---|---|
| L (300 nm), 120 s | 91 e⁻ | ×2.0 | ×3.9 | ×10.7 |
| Hα 7 nm, 300 s | 5.3 e⁻ | ×1.7 | ×3.0 | ×7.5 |
| Hα 3 nm, 300 s | 2.3 e⁻ | ×1.4 | ×2.3 | ×5.4 |

The figures are an order-of-magnitude sketch, not a measurement. They
show the shape of it: the narrower the filter and the darker the site,
the more moonlight a narrowband frame absorbs before it pays in full.
Narrowband under a bright Moon is cheaper than broadband, not free. At
a light-polluted site, where even a narrowband frame is sky-limited,
the advantage shrinks.

### The target's brightness

A bright target whose own photon noise dominates a frame (the core of
a bright Hα region) loses little to moonlight; a faint one (an OIII
shell, a galaxy's halo, faint dust) is background-limited and pays the
full ratio. SII is faint in most targets, so it is usually held to a
stricter rule than its wavelength alone asks for.

### The optics

Moonlight on the objective or corrector gives glare and reflections
through any filter, at separations that depend on the dew shield and
baffles. A rule that allows a bright Moon within 10–20° of the target
invites it.

## How other schedulers do it

Most robotic schedulers use the **Moon-avoidance Lorentzian**,
formulated by the Berkeley Automated Imaging Telescope team and taken
up by ACP and N.I.N.A.'s Target Scheduler:

```text
required separation = D / (1 + (t / W)²)
```

where t is the days from full Moon, D the separation required at full
Moon, and W the width in days: the requirement is D at full Moon and
D/2 at W days from full.

| Scheduler | Moon rule |
|---|---|
| ACP Scheduler | Lorentzian per observation; its editor suggests D = 120°, W = 14 days; any separation is allowed while the Moon is down ([ACP Scheduler constraints](http://solo.dc3.com/ar/RefDocs/HelpFiles/ACPScheduler81Help/Constraints.htm)) |
| N.I.N.A. Target Scheduler | Lorentzian per exposure template, that is per filter; its documentation pairs a strict Luminance template with looser narrowband ones and works D = 60°, W = 7 days (30° at a quarter Moon) as its narrowband example. Optional relaxation as the Moon nears the horizon (between −15° and +5° by default), a "Moon must be down" switch, and a "moon aversion score" that gives the strictest filters the dark hours ([exposure templates](https://tcpalmer.github.io/nina-scheduler/target-management/exposure-templates.html)) |
| Exosky Astro Tools | Lorentzian: broadband 120° / 14 days, narrowband 60° / 7 days; no limit while the Moon is down ([guide](https://astrophotos.space/tools/guide.html)) |
| KStars Ekos | One minimum separation per job, off by default ([Ekos scheduler](https://kstars-docs.kde.org/ja/user_manual/ekos-scheduler.html)) |
| ESO (Paranal) | Lunar illumination (0 while the Moon is down) plus a minimum Moon distance; advises 60–70° for optical work and calls more than 50° needlessly limiting in I ([observing conditions](https://www.eso.org/sci/observing/phase2/ObsConditions.html)) |
| Rubin (LSST) | A 30° mask around the Moon, and the filter swap by illumination above ([PSTN-051 draft](https://pstn-051.lsst.io/v/u-yoachim-draft/PSTN-051.pdf)) |
| APF, CARMENES | 15–25° rising linearly with phase ([APF scheduler](https://apf.ucolick.org/scheduler.html)); 20° at full Moon ([CARMENES](https://arxiv.org/abs/1707.06052)) — spectroscopy, which tolerates a brighter sky than deep imaging |

The amateur practice and the physics agree on the shape: shoot
broadband with the Moon down or a thin crescent, Hα under any Moon
that is not close to the target, and OIII and SII in between.

## Values for rusty-photon rigs

`rp`'s planner applies the Lorentzian per filter, and where a sky model
fitted to the rig's own frames is published it can hold a filter to a
budget of integration time instead ([rp.md § Moon
Avoidance](../services/rp.md#moon-avoidance)). These are the values to start a dark-site rig with:

| Filters | D | W | At full | 3 days from full | Quarter | 4 days from new | New |
|---|---|---|---|---|---|---|---|
| L, G, B | 120° | 14 d | 120° | 115° | 94° | 75° | 57° |
| R, OIII, SII | 90° | 10 d | 90° | 83° | 58° | 42° | 28° |
| Hα | 60° | 7 d | 60° | 51° | 28° | 18° | 11° |

- **L, G, B at 120° / 14 days** is ACP's suggestion. With a bright
  Moon up it leaves these filters only the part of the sky that puts
  the Moon low on the far side, which is where they lose least; with
  the Moon down nothing holds them back.
- **Hα at 60° / 7 days** is the narrowband pair that Exosky ships and
  Target Scheduler's documentation works through. It keeps Hα a
  quadrant away from a full Moon and lets it close to about 30° at
  quarter.
- **R, OIII and SII at 90° / 10 days** sit between the two, for the
  reasons above: R is the broadband filter moonlight hurts least, OIII
  scatters three times Hα's moonlight, and SII is faint. This pair is
  rusty-photon's, not a published one.

A suburban rig, whose dark sky is already bright, can loosen every
row. A rig's own frames settle it: each light frame's sidecar records
its `background_mean`, and the background per second of exposure,
filter by filter, across a lunation shows what the Moon costs each
filter at that site.

## Sources

- Krisciunas, K. & Schaefer, B. E. 1991, *A Model of the Brightness of
  Moonlight*, PASP 103, 1033, as implemented in
  [specsim](https://specsim.readthedocs.io/en/latest/_modules/specsim/atmosphere.html)
- Kasten, F. & Young, A. T. 1989, *Revised optical air mass tables and
  approximation formula*, Applied Optics 28, 4735
- Winkler, H. 2022, *A revised simplified scattering model for the
  moonlit sky brightness profile based on photometry at SAAO*,
  [arXiv:2205.07773](https://arxiv.org/abs/2205.07773)
- ESO, [Observing conditions:
  definitions](https://www.eso.org/sci/observing/phase2/ObsConditions.html)
- N.I.N.A. Target Scheduler, [Exposure
  Templates](https://tcpalmer.github.io/nina-scheduler/target-management/exposure-templates.html)
  and [Planning
  Engine](https://tcpalmer.github.io/nina-scheduler/concepts/planning-engine.html)
- ACP Scheduler, [Schedule
  Constraints](http://solo.dc3.com/ar/RefDocs/HelpFiles/ACPScheduler81Help/Constraints.htm)
  and [release
  notes](http://solo.dc3.com/ar/RefDocs/HelpFiles/ACPScheduler81Help/RelNotes.htm)
- Exosky Astro Tools, [user guide](https://astrophotos.space/tools/guide.html)
- Rubin Observatory, [u-band filter swap
  discussion](https://community.lsst.org/t/u-band-filter-swap-time/3802)
  and [PSTN-051](https://pstn-051.lsst.io/v/u-yoachim-draft/PSTN-051.pdf)
