# `rp-exposure-model` Crate Design

## Overview

`rp-exposure-model` is the document the
[`exposure-model`](../services/exposure-model.md) provider publishes to
[`rp`](../services/rp.md#published-exposure-model), and the physical
units its numbers are in. The provider builds the document and `rp`
stores it, so both hold one definition of its shape and of what makes it
valid.

The crate does no I/O, keeps no clock and measures nothing: the
measurement is the provider's, the store and the lookup by camera are
`rp`'s.

## Units

Each quantity is a newtype over `f64`. None converts to another
implicitly, so an ADU level cannot be passed where electrons are meant.

| Type | Holds | Valid |
|------|-------|-------|
| `Adu` | A level or a noise in the camera's own counts | finite, 0 or more |
| `Electrons` | A number of electrons in one output pixel, or a noise in electrons | finite, 0 or more |
| `ElectronsPerAdu` | A conversion gain | finite, above 0 |

`TryFrom<f64>` is the one constructor, and serde goes through it, so a
document that names a negative noise, a zero gain or a value that is not
a number does not parse. The conversion gain is the one way between the
other two: `ElectronsPerAdu::electrons` takes an `Adu` to `Electrons`,
and `ElectronsPerAdu::adu` takes it back.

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
  ]
}
```

- `ExposureModel` is the whole publication. `fitted_at` is when the
  provider fitted what it holds. The document is a set of sections, one
  per kind of parameter, and `camera_modes` is the first. A section a
  document lacks reads as empty and one a reader does not know is
  ignored, so the provider and `rp` can hold different sets of sections:
  the sky model per filter, the typical dark level per filter and mode,
  and the levels per target, filter and mode are sections of the same
  document
  ([the plan § The published model](../plans/exposure-model.md#the-published-model)).
- `CameraMode` is one camera at one readout mode, gain, offset and
  binning. `readout_mode`, `gain` and `offset` are `null` only for a
  camera without that property. Every figure is per output pixel at the
  entry's binning.
- `CameraMode::saturation_level()` is the level in ADU where the usable
  well ends: `bias + usable_well ÷ conversion_gain`.
- `ModeKey` is the four settings an entry is looked up by.
- `ExposureModel::check()` refuses a document with two entries for one
  camera and `ModeKey`, and one with a blank `unique_id` or
  `driver_version`, naming the entry.

## Feature flags

`schema` derives `JsonSchema`, for the parameters of the tool `rp`
serves. It is off by default.
