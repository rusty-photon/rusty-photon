# `rp-frame-grading` Crate Design

## Overview

`rp-frame-grading` measures each light frame of a night against the
frames taken with it: how clear the sky was, how sharp the stars are,
how many there are, and what the frame is worth in a stack. The
[`exposure-model`](../services/exposure-model.md) provider hands it the
frames [`rp`](../services/rp.md) lists of a train and records the grades
it answers.

The crate does no I/O and keeps no clock. It gives no verdict either:
`rp` judges the figures against each target's thresholds
([rp-targets.md](rp-targets.md)), so a threshold that changes later
changes which stored frames count, with no new grade. It depends on
nothing of the sky model, so a fault in the model's arithmetic cannot
change which frames are taken again.

What each figure rests on, measured on rig2's nights, is in
[the plan](../plans/frame-grader.md).

## What goes in

`grade(frames, settings)` takes the frames `rp` lists of a train and two
settings, and answers a `Grade` for each frame, in the order given. A
caller that records the grades of some nights only hands in the others
too: a frame's star count is held against every night among the frames
([The star count](#the-star-count)).

A `Frame` is what a grade rests on, taken from a frame's record:

| Field | From | Absent when |
|---|---|---|
| `document_id` | the frame's document | |
| `night` | the night `rp` files the frame under | |
| `exposure_started_at` | the start of the exposure | |
| `target`, `filter`, `exposure_secs`, `readout_mode`, `gain`, `offset`, `binning` | what the frame was taken of and with | the train has no filter wheel; the camera has no such setting |
| `airmass` | the mount's altitude at the exposure | the mount could not be read |
| `hfr`, `star_count`, `background_adu` | `rp`'s image analysis | the frame was not measured |
| `bias_adu` | the camera table's entry for the frame's settings | the provider has not measured that mode |
| `guide_flux` | the `guiding` block: the mean relative flux over the exposure, and the selection of guide stars it belongs to (the guider's `epoch` and its count of selections) | no guide frame of the exposure had a flux, or the selection changed during it |
| `solution` | the plate solution's centre, in degrees | the frame has no solution |
| `offset_arcsec` | the field's distance from the target | no solution, or a target without a position |
| `guided_throughout` | the `guiding` block | the guider was not read |

A figure that is not a finite number, or an HFR, an airmass or a flux
that is not above zero, is read as absent.

`Settings` holds what a rig configures:

| Setting | Default | Valid |
|---|---|---|
| `extinction`: what a star loses for each airmass, in magnitudes | 0.15 | finite, 0 or more |
| `field_step`: how far a field may move between two frames and still be the same field, in arcseconds | 30 | finite, above 0 |

Each is a type of its own with `TryFrom<f64>` as its one constructor,
and serde goes through it, so a configuration that names a negative
extinction does not parse.

## The run

A frame's **kind** is its target, filter, exposure, readout mode, gain,
offset and binning. Its **run** is the frames of its kind taken in its
night, in the order their exposures began, whatever order they are
handed in. Every figure but the star count's reference is measured
within the run.

## The transparency

How much of a clear sky's starlight reached the frame, from 0 to 1.

1. The run's frames that have a guide flux, a plate solution and an
   airmass form **groups**, in the order taken. A frame joins the group
   of the one before it when the two belong to one selection of guide
   stars and the field stayed in its place between them, and begins a
   new group otherwise. The field has left its place when a frame of the
   run, with a guide flux or without, lies more than `field_step` from
   the last frame solved before it, and when a frame has no plate
   solution. A frame that lacks a guide flux or an airmass is passed
   over in every other respect.
2. Each frame's flux is corrected for the air it was taken through:
   `flux × 10^(0.4 × extinction × (airmass − 1))`.
3. The **clear level** at a frame is the second highest corrected flux
   among the frames of its group within half an airmass of it, itself
   among them. The highest alone would follow one frame's noise.
4. The transparency is the frame's corrected flux over its clear level,
   and 1 at most.

A group ends where the field may have moved, and is never joined again.
After a slip the guider measures what lies at the places of the stars it
selected, so a field back in its place can have other stars under them
on the same selection, and the two spells are not one measurement. A
frame with no plate solution ends its group for that reason: nothing
says where its field was, and the frame that a slip trails often has
none. The frames on each side of it are held apart, also where the field
did not move: a frame is rejected on evidence, and a shorter group gives
less of it.

A frame has no transparency, and the grade says why, in this order:

| `no_transparency` | The frame |
|---|---|
| `no_guide_flux` | has no guide flux |
| `unsolved` | has no plate solution |
| `no_airmass` | records no airmass |
| `short_run` | has fewer than five frames, itself among them, to take its clear level from |

## The star count

`star_count_ratio` is the frame's star count over the **clear count**
of its kind: the highest median star count among the night-runs of that
kind, in every night handed in, the frame's own among them. A night-run
with fewer than three frames that have a star count gives no median. A
frame whose kind has no median has no ratio.

The reference is a whole run's median and not that of the frames around
the frame, which a spell of thick cloud fills with its own. It is the
best night's and not only the frame's own, so that a run under thick
cloud from its first frame to its last is held against a clear one.

## The sharpness

`hfr_ratio` is the frame's HFR over the median HFR of the frames around
it that show at least half as many stars as it does. The frames around
it are the twelve before it and the twelve after it in its run, with
itself: 25 in the middle of a run and fewer at its ends. Those without
an HFR or a star count are left out. A frame with fewer than three such
frames, itself among them, has no ratio, nor has a frame without a star
count.

Thick cloud halves the HFR and leaves few stars, so a clear frame held
against such neighbours would read as soft. The half keeps them out.

## The background

`background_rise` is the frame's background above the bias over that of
the darker frames around it. On each side of the frame, before it and
after it, the darker figure is the second lowest background above the
bias among its run's frames within two hours of it. The rise is the
frame's own figure over the higher of the two.

- Cloud lit from the ground or by the Moon brightens the sky for
  minutes, so the frame stands above both sides.
- A clear sky that only brightens or only fades through a night has its
  darker frames on one side, and the rise stays at 1 or under.
- The second lowest and not the lowest, so one frame that reads too
  dark raises none of its neighbours.

A frame has no rise with fewer than two such frames on either side, or
without a bias. A background less than 3 ADU above the bias is left out
on both sides of the ratio: there the bias's own drift shows.

`background_rises` is the same arithmetic on a run's backgrounds alone,
each a `BackgroundSample` of a time and a background above the bias, for
a caller that screens frames by the rise without grading them.

## The worth

What the frame weighs in a stack against a clear frame of its run, for
a sub whose sky swamps the read noise:

    worth = transparency² ÷ background ratio

The background ratio is the frame's background above the bias over the
second lowest such background among the frames its clear level is taken
from, and 1 at least. A frame has no worth without a transparency,
without a background above its bias, or with fewer than two such
backgrounds among those frames.

## The grade

```jsonc
{
  "hfr": 2.61,                  // the frame's own, for rp's absolute thresholds
  "star_count": 26632,
  "hfr_ratio": 1.02,
  "star_count_ratio": 0.98,
  "background_rise": 1.09,
  "bias_adu": 491.09,           // what the rise and the worth are measured against
  "transparency": 0.87,
  "no_transparency": null,      // or "no_guide_flux", "unsolved", "no_airmass", "short_run"
  "worth": 0.70,
  "guided_throughout": true,
  "offset_arcsec": 15.4
}
```

Exactly one of `transparency` and `no_transparency` has a value. Every
other figure is `null` where the frame has none. `bias_adu`,
`guided_throughout` and `offset_arcsec` are the frame's own, recorded and
not measured against anything: a grade without a bias says that its rise
and its worth are missing for want of one. When the grade was made is
the recorder's to add.

## What the crate does not do

- It does not judge: it holds no threshold and answers no verdict.
- It does not see cloud that leaves no clear frame in reach. A run
  under thin cloud from end to end reads a transparency and a
  background rise near 1. The first night of a kind has no other night
  for its star count.
- It does not know a train whose telescope or camera changed: the
  caller hands in only the nights whose star counts belong together.
- It does not tell why a frame is soft. A trailed frame and one out of
  focus both read a high `hfr_ratio`.

## Testing

Unit tests cover each figure on small made-up runs. An integration test,
`tests/nights.rs`, grades rig2's nights of 2026-12-26, 12-27, 12-28 and
12-30 and the opening of the run of 2026-12-31 as one train, and holds
the result against the counts the plan gives for them: two clear nights
that lose only their soft frames, a field that moves across a frame with
no plate solution, 78 frames dimmed by thin cloud after a meridian flip,
and a run that opens under thick cloud and is told by the star count of
a clear night. The frames are stored under `tests/nights/`, whose
`README.md` says how they were made.
