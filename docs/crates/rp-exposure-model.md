# `rp-exposure-model` Crate Design

## Overview

`rp-exposure-model` is the document the
[`exposure-model`](../services/exposure-model.md) provider publishes to
[`rp`](../services/rp.md#published-exposure-model), the physical units
its numbers are in, and the functions that turn its sky parameters into
the sky of a frame, and a sky and a camera mode into the length of a sub. The provider builds the document and `rp` stores it,
so both hold one definition of its shape, of what makes it valid and of
what it says.

The crate does no I/O, keeps no clock, and measures and fits nothing: the
measurement and the fit are the provider's, the store and the lookup by
camera are `rp`'s.

## Units

Each quantity is a newtype over `f64`. None converts to another
implicitly, so an ADU level cannot be passed where electrons are meant.

| Type | Holds | Valid |
|------|-------|-------|
| `Adu` | A level or a noise in the camera's own counts | finite, 0 or more |
| `Electrons` | A number of electrons in one output pixel, or a noise in electrons | finite, 0 or more |
| `ElectronsPerAdu` | A conversion gain | finite, above 0 |
| `ElectronsPerSecond` | A rate in electrons per second in one pixel | finite, 0 or more |
| `NanoLamberts` | A surface brightness of the sky | finite, 0 or more |
| `MoonlightScale` | Electrons per second in one unbinned pixel for each nanoLambert | finite, above 0 |
| `Extinction` | Magnitudes per airmass | finite, 0 or more |
| `Airmass` | A path through the air | finite, 1 or more |
| `AirmassTerm` | The fraction the dark sky gains for each airmass past the zenith's | finite, 0 or more |
| `SwampFactor` | A frame's sky electrons over its read noise squared | finite, 0 or more |
| `HalfFluxRadius` | The half-flux radius of a frame's stars, in pixels | finite, above 0 |
| `PixelScale` | What one pixel sees along its side, in arcseconds | finite, above 0 |

`TryFrom<f64>` is the one constructor, and serde goes through it, so a
document that names a negative noise, a zero gain or a value that is not
a number does not parse. The conversion gain is the one way between
`Adu` and `Electrons`: `ElectronsPerAdu::electrons` takes a level to
electrons, and `ElectronsPerAdu::adu` takes it back. The moonlight scale
is the one way from `NanoLamberts` to `ElectronsPerSecond`.

## The document

```jsonc
{
  "fitted_at": "2026-12-28T17:42:10Z",
  "camera_modes": [
    {
      "unique_id": "QHY600M-…",
      "driver_version": "0.1.0",
      "readout_mode": "High Gain Mode 16BIT",
      "gain": 56,
      "offset": 30,
      "binning": "1x1",
      "bias_adu": 487.3,
      "conversion_gain_e_per_adu": 0.337,
      "read_noise_e": 1.3,
      "usable_well_e": 21900.0,
      "measured_at": "2026-12-28T17:20:03Z"
    }
  ],
  "sky_filters": [
    {
      "unique_id": "QHY600M-…",
      "filter": "Ha",
      "scale_e_per_s_per_nl": 0.00021,
      "extinction_mag_per_airmass": 0.061,
      "airmass_term": 0.37,
      "frames": 380,
      "moonlit_frames": 189,
      "fitted_at": "2026-12-28T17:40:00Z"
    }
  ],
  "typical_dark_levels": [
    {
      "unique_id": "QHY600M-…",
      "filter": "Ha",
      "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30, "binning": "1x1",
      "rate_e_per_s": 0.017,
      "targets": 6
    }
  ],
  "target_dark_levels": [
    {
      "unique_id": "QHY600M-…",
      "target": "vdb-34",
      "filter": "Ha",
      "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30, "binning": "1x1",
      "rate_e_per_s": 0.028,
      "frames": 41
    }
  ],
  "target_highlights": [
    {
      "unique_id": "QHY600M-…",
      "target": "m31",
      "filter": "L",
      "readout_mode": "PhotoGraphic DSO 16BIT", "gain": 30, "offset": 30, "binning": "1x1",
      "peak_e_per_s": 129.0,
      "basis": "measured", "frames": 40, "at_least": false
    },
    {
      "unique_id": "QHY600M-…",
      "target": "m81",
      "filter": "L",
      "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30, "binning": "1x1",
      "peak_e_per_s": 212.0,
      "basis": "catalogue"
    }
  ]
}
```

- `ExposureModel` is the whole publication. `fitted_at` is when the
  provider fitted what it holds. The document is a set of sections, one
  per kind of parameter. A section a document lacks reads as empty and one
  a reader does not know is ignored, so the provider and `rp` can hold
  different sets of sections.
- `CameraMode` is one camera at one readout mode, gain, offset and
  binning. `readout_mode`, `gain` and `offset` are `null` only for a
  camera without that property. Every figure is per output pixel at the
  entry's binning.
- `CameraMode::saturation_level()` is the level in ADU where the usable
  well ends: `bias + usable_well ÷ conversion_gain`.
- `ModeKey` is the four settings an entry is looked up by.
- `FilterSky` is what the sky model holds of one filter of one camera:
  the moonlight scale `s`, the extinction `k` and the airmass term `c`.
  `filter` is `null` for a train without a filter wheel.
  `scale_e_per_s_per_nl` is `null` for a filter with too few moonlit
  frames to fix it, whose sky is known with the Moon down only.
- `TargetDarkLevel` is the dark level `b` of one target in one filter and
  mode, at airmass 1, per output pixel at the mode's binning. `target` is
  the slug the frames carry, a mosaic panel's own for a panel.
- `TypicalDarkLevel` is the median of the filter's and mode's
  `TargetDarkLevel`s, over `targets` of them.
- `TargetHighlight` is how bright the brightest region of one target is
  in one filter and mode: the electrons a second one output pixel
  collects of it **over the sky around it**, so the sky of the pass is
  added to it before it is held against a well. `target` is as in
  `TargetDarkLevel`. Its `HighlightBasis` is one of two:
  - `measured`, from `frames` of the target's frames. With `at_least` the
    target clipped in every one of them, and is at least that bright.
  - `catalogue`, a cautious estimate from its catalogue magnitude and
    size, for a target without frames.
- `ExposureModel::highlight(unique_id, target, filter, &mode)` looks one
  up. The figure is in electrons over the sky and does not depend on the
  mode, so every entry at the same binning serves: the largest measured
  one is taken, `at_least` or not, and without one the largest estimate.
  Of equals it is the mode's own. `exposure-model` publishes one figure
  under every mode a target was measured in, resting on the frames of them
  all, so what is left to choose between is a measurement and an estimate,
  and the mode's own entry and another's. Of a document whose measured
  entries differ, the largest is right as far as seeing, focus, haze, a
  full well or a mosaic panel beside the bright region make one too small.
  An entry of another binning never serves.
- `ExposureModel::check()` refuses a document with two entries for one
  camera and `ModeKey`, for one camera's filter, for one dark level, or
  for one highlight;
  one with a blank `unique_id`, `driver_version`, `filter` or `target`;
  and one with a dark level whose filter has no `sky_filters` entry,
  naming the entry.

## The sky

```text
rate = b × (1 + c × (X − 1)) + s × A × B_moon(k)
```

([exposure-model.md § The sky
model](../services/exposure-model.md#the-sky-model) defines each term.)
The evaluation takes three steps:

1. `SkyGeometry::at(&ephemeris, &site, target, time)` places the target
   and the Moon: the target's airmass, and the Moon's altitude,
   separation and elongation while it is above the horizon.
   `SkyGeometry::from_positions` takes the same from positions the caller
   holds already. A target below the horizon, and a body the ephemeris
   cannot place, are errors.
2. `ExposureModel::filter_sky(unique_id, filter)` and
   `ExposureModel::dark_level(unique_id, target, filter, &mode)` look the
   parameters up. A `DarkLevel` says whether it is the target's own or
   the typical one it falls back to. Both are looked up in the mode
   itself.
   `ExposureModel::nearest_dark_level(unique_id, target, filter, &mode)`
   crosses modes, since a rate in electrons changes with neither the
   readout mode nor the gain: the target's own level in the mode, its own
   in another, the typical one in the mode, the typical one in another.
   Of several other modes the one with the most frames, or targets, is
   taken, and a level of another binning is scaled by the pixels' area.
   The `NearestDarkLevel` it answers names the mode the level was measured
   in when it is another. Without a `target` it answers the typical one.
3. `FilterSky::rate(dark_level, binning, &geometry)` answers a `SkyRate`:
   the dark sky and the moonlight, apart, because a caller that weighs
   the Moon's cost needs both. It is an error with the Moon up and no
   moonlight scale.

`SkyGeometry::moonlight(extinction)` is `B_moon`, Krisciunas & Schaefer
1991 as [moonlight.md § The model](../references/moonlight.md#the-model)
writes it out, with the Moon's own light dimmed by Kasten & Young's
airmass, not the model's capped one. The Moon's phase angle is taken as
180° less its elongation, and its separation is the geocentric one, up to
1° from the one seen at the site.

The positions come from `rp-ephemeris`, the planner's own.

## The sub

```text
F = sky × t ÷ read_noise²        the swamp factor
√(1 + 1/F) − 1                   what the read noise adds to a frame's noise
(peak + sky) × t ÷ usable_well   how much of the well the brightest pixel fills
```

([The plan § The rules](../plans/exposure-model.md#the-rules) gives the
reasons.) The methods are `CameraMode`'s, since the read noise and the
well are one mode's, at one binning:

- `swamp_factor(sky, sub)` answers a `SwampFactor`, whose
  `read_noise_adds()` is the second line.
- `well_fill(peak, sky, sub)` is the third; at 1 or less the target does
  not clip.
- `rung(ladder, sky, peak, target)` is the shortest rung that does not
  clip and whose swamp factor reaches `target`, or the longest that does
  not clip when none reaches it. `None` when every rung clips. The `Rung`
  carries its swamp factor. With `peak` `None` nothing clips. The rung a
  pass that is already under way stays at is the planner's to decide
  ([rp.md § The Sub Length](../services/rp.md#the-sub-length)).

## The target's peak

What `rp` measured of a target on its frames becomes how bright the target
is in three steps, which the provider takes for the highlights it
publishes and `rp`'s planner for tonight's frames
([exposure-model.md § Measured](../services/exposure-model.md#measured)
gives the rules and their reasons):

1. `PeakRecord::complete()` answers the `FramePeak` a frame's
   `target_highlight` and background give, or a `NoPeak` saying what is
   missing: no peak, no background, or no star radius, since the peak may
   then be a star's. So it may on a frame whose stars are trailed or that
   the solver found no solution of, and those give a `NoPeak` too.
   `trailed(&frames)` says which of several frames are trailed, by the
   half-flux radii of those like each other.
2. `CameraMode::read_peak(&frame_peak, exposure)` answers a `PeakReading`:
   `Shown`, a peak over the sky, with whether it clipped and what it proves
   at the least; or `Lost` in the frame's noise, with the most the target
   can collect and not show.
3. `TargetPeak::of(&shown)` answers what the shown peaks of one target,
   filter and mode say together: their bright end, or with `at_least` what
   the clipped ones give. `rests_on(&shown)` says which of them it is from.

What a lost peak means is the caller's to decide: the provider leaves the
frame out, and the planner takes the limit
([rp.md § The Sub Length](../services/rp.md#the-sub-length)).

## Feature flags

`schema` derives `JsonSchema`, for the parameters of the tool `rp`
serves. It is off by default.
