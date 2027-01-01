# Plan: frame grader, which frames count and what each is worth

**Status: proposed. Nothing is built. The owner decided the host, the
uses, the timing, the cloud floor and the FITS cards on 2026-12-31
(§ Decisions); the rest is proposed here.**

## Goal

Every light frame counts as good today. `rp` reads a `grading` section
from each frame's exposure document and judges it against thresholds
([rp.md § Progress derivation](../services/rp.md#progress-derivation)),
and no component writes that section. So on rig2 a frame trailed by a
slip of the mount, and a frame taken through thin cloud, count toward
their target's goal, enter the `exposure-model` provider's sky fit, and
go into the stack at full weight.

This plan adds the grader. It measures each light frame against the
other frames of its own run, writes what it measured into the frame's
document, and leaves the verdict to `rp`'s thresholds. Three readers use
the result:

- **the planner**: a rejected frame stops counting toward its goal, so a
  replacement is taken;
- **the `exposure-model` provider**: its fit, its highlights and its
  scores leave out frames the grade marks as cloud or as trailed, in
  place of a sky temperature that does not see thin cloud
  (§ Where rig2 stands);
- **the stack**: `rp` writes the grade into the frame's FITS header, so
  a stacking program can weight or drop the frame.

The grader runs in the
[`exposure-model`](../services/exposure-model.md) service, as a crate of
its own.

## Where rig2 stands

Four nights of rig2's frames, 893 lights, were measured for this plan:
2026-12-26, 12-27, 12-28 and 12-30. The frames' documents came from the
data directory, the guide star's flux from the guider's logs of those
nights.

### What a frame's document holds

Each light frame's document records, among the rest
([rp.md § Rig state](../services/rp.md#rig-state)):

- `image_analysis`: the half-flux radius (HFR), the star count, the
  background's mean and spread, the saturated stars and the target's
  highlight;
- `guiding`: whether the guider guided throughout, its steps, the RMS
  error on each axis and the star-lost frames, over the exposure;
- `wcs` and `frame_solve`: the plate solution and the field's offset
  from the target;
- the pier side, the altitude and the airmass, each focuser's position
  and temperature, and the observing-conditions readings, the sky
  temperature among them.

It does not hold the guide star's flux. The guider measures it in every
guide frame, under 3 s apart on rig2, and writes it to its guide log and
its `guiding/metrics` window
([guider.md § Star selection and measurement](../services/guider.md#star-selection-and-measurement)).

### The night of 2026-12-30

333 lights: the California Nebula in L (261 × 60 s, 2CMS-0 at gain 26),
the Rosette in L (34 × 60 s), NGC 2264 in L (34 × 240 s, Extend Fullwell
2CMS at gain 0) and M 106 in R (4 × 600 s). The meridian flip on the
California Nebula completed at 04:01:48 UTC, and the pier camera's video
shows thin cloud after it.

**Cloud.** On the California Nebula after the flip, cloud passed four
times: 04:12 to 04:37, 04:47 to 05:10, 05:22 to 05:26 and 05:39 to 06:00
UTC, 65 frames in all. The background is about 100 ADU above the bias.

| Witness | Clear frames | Inside a pass | Verdict |
|---|---|---|---|
| Guide star's flux over the exposure, against its level on the clear frames around it | within 3.3 % on the 79 frames of 02:25 to 04:00 UTC; 91 % or more between passes | down to 60 %, median 87 % | Follows the background's rise at a correlation of −0.97 |
| Background against the neighbouring frames | moves 0.17 ADU between consecutive frames, 1.3 at most | up to 25 ADU above the level between passes | A second witness; it needs the camera's bias to become a ratio |
| Star count | down to 79 % of its neighbours' on a clear frame | down to 70 % | Too noisy alone: on NGC 2264 it runs from 10,839 to 30,390 while the guide star's flux falls by 5 % |
| Sky temperature | −19.55 °C (median) | −19.1 °C | Under half a degree, against 0.7 to 1.8 °C of spread within a clear quarter hour |
| Sky temperature less ambient | −30.2 °C before the flip, −28.45 °C between passes | −28.4 °C | Nothing |
| Guide RMS | 0.30 px | 0.30 px | Nothing: the guider keeps its stars through thin cloud |

**Trailed frames.** The mount's right-ascension axis slipped twice, and
four frames are trailed: HFR 21 to 32 px in runs whose median is 2.6 to
3.0 px.

- The HFR against the run finds all four.
- The `guiding` block reads `guided_throughout: false` on six frames:
  three of the four, and three that are sharp (HFR 2.6 to 3.0 px), two
  of them a 60 s and a 240 s frame taken with no guide step at all. The
  fourth trailed frame reads `guided_throughout: true`, no star lost and
  an RMS of 0.76 px against a median of 0.30.
- On frames that are not trailed, the guide RMS and the HFR are
  unrelated: correlations of 0.14, 0.31 and 0.12 on the three larger
  runs.

So the image judges a frame's sharpness, and the guiding record says
why.

**A displaced field.** After the first slip, 82 frames of the California
Nebula, 81 of them sharp, sat 67 to 92″ from the target, where the run's
frames before it sat 6″ away, until the flip's acquisition centred the
field again.

### Four nights at a floor of 90 %

The same measurement over the four nights, with a frame's transparency
taken as its guide star's flux against the second highest of the 25
frames around it in the same run, and a trailed frame as one whose HFR
is more than 1.3 times its run's median:

| Night | Lights | Trailed | Below 90 % |
|---|---:|---:|---:|
| 2026-12-26 | 123 | 5 (25 min) | 0 |
| 2026-12-27 | 213 | 3 (7 min) | 0 |
| 2026-12-28 | 224 | 3 (7 min) | 12, at least 9 of them falsely |
| 2026-12-30 | 333 | 4 (7 min) | 55 (64 min) |

Sharp frames stay close to their run: of the 866 frames guided
throughout, 99 % have an HFR within 1.12 times their run's median, none
but two trailed ones exceeds 1.19, and the trailed and degraded frames
read 1.44 and up.

Three things mislead the measurement as it was made here, and the grader
has to handle each:

1. **The guide stars change.** On 2026-12-28, nine frames of vdB 34 in L
   (03:29 to 03:39 UTC) read a flat 0.59 to 0.61, with the background,
   the star count and the HFR unchanged. They follow a spell of
   star-lost frames and end at the next one. The guide log gives the
   median flux of the usable stars, so the plan reads this as a change
   in which stars were usable; the log does not say.
2. **A setting target dims without cloud.** The Rosette on 2026-12-26
   reads 0.93 falling to 0.90 as it sets from 26° to 21° of altitude
   (airmass 2.2 to 2.8), and Ced 89d on 2026-12-27 reads 0.91 at 21°.
   That is extinction.
3. **A slip blinds the guide star.** While the guider has lost its
   stars, their flux says nothing about the sky.

A run shorter than five frames on one selection of guide stars has no
clear level to be held against: a mosaic's panels of two or three
frames, and a test set. On 2026-12-26 that is 29 of the 123 lights.

### What a frame through cloud is worth

A frame's signal falls with the transparency `T` and its noise rises
with the background. For a sub whose sky swamps the read noise, the
frame's weight in a stack, against a clear frame of the same run, is

    worth = T² ÷ (background ÷ clear background)

The 65 frames inside the passes of 2026-12-30 are worth 43.8 clear
frames: 0.71 at the median and 0.29 at the worst. The read noise changes
the figure little: by under 2 % at a swamp factor of 10
([exposure-model.md § The rules](exposure-model.md#the-rules)), and by
about 6 % for rig2's 5-minute H subs at a swamp factor of 2.6.

## Decisions

| # | Question | Decision |
|---|----------|----------|
| D1 | Where the grader runs | In the `exposure-model` service, as a crate of its own with no dependency on the model's code. The provider needs the grade in its fit, its highlights and its scores, it reads every frame already, and it has the camera's bias, which the background ratio needs. The crate boundary keeps a fault in the model's arithmetic away from which frames are re-shot, and leaves a later split cheap (owner, 2026-12-31) |
| D2 | What a grade is for in the first version | Rejected frames stop counting toward their goal; the `exposure-model` provider screens by the grade; the grade is marked on the frame for stacking. A view in `ui-htmx` is not part of the first version (owner, 2026-12-31) |
| D3 | When a frame is graded | At the end of the night, in `session-runner`'s `exposure_model.json`. A replacement for a rejected frame is taken on a later night. A provisional grade seconds after each frame is a later stage (owner, 2026-12-31) |
| D4 | How cloud counts | A floor on the transparency, 90 % by default, settable per target. A frame below it is rejected. Each frame's worth is recorded too (owner, 2026-12-31) |
| D5 | How the grade reaches a stack | FITS header cards. `rp` reserves them at capture and overwrites them in place once the frame is graded (owner, 2026-12-31) |
| D6 | Who gives the verdict | `rp`, as today: the grader writes measurements into the `grading` section, and `rp` judges them against the target's effective thresholds. Nothing is moved or renamed, and a changed threshold changes the verdict (proposed) |
| D7 | Against what a frame is measured | Its own run: the frames of one night with its target, filter, exposure, readout mode, gain, offset and binning. A fixed figure cannot serve every target: M 106 shows 4,000 stars in R and the Rosette 34,000 in L (proposed) |
| D8 | The witness of cloud | The guide star's flux over the exposure. The background against its neighbours enters the worth and not the verdict. The star count and the sky temperature are not used (proposed) |
| D9 | What the guider reports | A relative flux that does not depend on which of its stars are usable: each usable star's flux over that star's flux when it was selected, the median over the usable stars, summed in the running totals as the squared errors are; and a count of selections, so a reader knows when the stars are new ones (proposed) |
| D10 | A setting target | The clear level a frame is held against follows the airmass, by an extinction coefficient fitted over the night's runs where they span enough airmass, and by a configured default where they do not (proposed) |
| D11 | A trailed or soft frame | The HFR against the median of the run's frames around it. A ratio above 1.3 is rejected by default: sharp frames stay within 1.19, and the trailed and degraded ones measured here read 1.44 and up (proposed) |
| D12 | An unguided frame | Recorded, and never rejected for it: a frame taken with no guide step can be sharp, and the image says whether it is (proposed) |
| D13 | A displaced field | The offset is recorded in the grade and not judged in the first version (proposed) |
| D14 | A frame with no clear level | No transparency is written for a frame of a run shorter than five frames on one selection of guide stars, a frame during which guiding was interrupted, or a frame with no guide flux. By `rp`'s rule a frame is rejected only on evidence, so it counts as good (proposed) |
| D15 | A run under cloud from its first frame to its last | Not caught in the first version: it has no clear frame to be held against. The provider's predicted sky for the target is the witness a later stage uses (proposed) |
| D16 | Frames taken before the grader | Graded from what their documents hold: the HFR against the run. Their documents carry no guide flux, so they get no transparency (proposed) |

## What the grader measures

The crate is pure: it takes a night's frames as `rp` lists them, with
each camera setting's bias where the provider has one, and answers a
grade for each. It reads no file and calls nothing.

**The run** of a frame is the frames of its night with the same target,
filter, exposure, readout mode, gain, offset and binning, by the start
of their exposures (D7).

**The transparency** of a frame, from 0 to 1 (D8 to D10, D14):

1. Within the run, frames are taken together while they share a
   selection of guide stars.
2. Each frame's relative flux is divided by the extinction its airmass
   costs against the zenith.
3. The clear level at a frame is the second highest of those figures
   over the frames around it in the same selection: the highest alone
   would follow one frame's noise.
4. The transparency is the frame's figure over the clear level, and 1 at
   most.

A frame with `guided_throughout` false, a frame without guide flux, and
a frame whose selection holds fewer than five of the run's frames get no
transparency; the grade says which applies.

**The HFR ratio** is the frame's HFR over the median of the run's frames
around it (D11). A run of fewer than three frames has none.

**The worth** is the transparency squared over the background ratio
(§ What a frame through cloud is worth). The background ratio is the
frame's background above the bias over the lowest background above the
bias among the frames around it, and 1 at least. A frame whose camera
setting has no entry in the camera table, or with no transparency, has
no worth.

**The section.** The grader's measurements, as `rp` stores them in the
frame's document:

```jsonc
"sections": {
  "grading": {
    "hfr": 2.61,                      // image_analysis.hfr, for the absolute threshold
    "star_count": 26632,              // image_analysis.star_count, likewise
    "hfr_ratio": 1.02,
    "transparency": 0.87,
    "no_transparency": null,          // "short_run", "guiding_interrupted" or "no_guide_flux"
    "worth": 0.70,
    "guided_throughout": true,
    "offset_arcsec": 15.4,
    "graded_at": "2026-12-31T10:49:19Z"
  }
}
```

`rp` judges `hfr_ratio` and `transparency` as it judges the four metrics
it reads today, each against a threshold of the target's effective
`GradingThresholds`
([rp-targets.md](../crates/rp-targets.md)):

| Metric | Threshold | Default | Frame is rejected when |
|---|---|---|---|
| `transparency` | `min_transparency` | 0.9 | `transparency < min_transparency` |
| `hfr_ratio` | `max_hfr_ratio` | 1.3 | `hfr_ratio > max_hfr_ratio` |

The two have defaults where the four absolute thresholds have none,
because a ratio means the same on every rig and target. A frame is still
rejected only on evidence: a rig with no grader has neither metric in
any document, and every frame of it counts as good. A `min_transparency`
of 0 rejects no frame for cloud. With defaults in force the thresholds
are never empty, so `rp` reads the documents of every frame it counts
where today it opens none; stage F3 measures that on rig2's data
directory before the defaults are turned on.

## What changes around it

**The guider** adds the relative flux and the count of selections to its
running totals and to `guiding/stats` (D9). A star's flux when it was
selected is its reference for as long as the selection stands.

**`rp`** changes in four places:

- **The `guiding` block** of a frame's document gains the mean relative
  flux over the exposure, from the two reads it makes already, and the
  selection the flux belongs to. An exposure during which the selection
  changed records no flux.
- **`list_frames`** answers what the grader reads and it lacks today:
  the `guiding` block, the airmass and the plate solution's offset.
- **A tool writes the section.** `rp` serves no route through which
  another process can write a section of a document. `record_grading`
  takes a document and its grade, stores the `grading` section and
  rewrites the frame's FITS cards (below). It moves nothing and is
  ungated.
- **The thresholds** above join `GradingThresholds` and
  `target_store.default_grading`.

**The FITS header** (D5). `rp` writes a frame's header once, with its
document, from the values of the capture
([rp.md § FITS header](../services/rp.md#fits-header)). The grade's
cards are the one part written again:

| Keyword | Type | Value |
|---|---|---|
| `RPGRADE` | string | `'ungraded'`, `'good'` or `'rejected'`, by the thresholds in force when the card was written |
| `RPREASON` | string | the metric that rejected the frame: `'transparency'`, `'hfr_ratio'`, `'hfr'`, `'star_count'`, `'eccentricity'` or `'snr'`; no value otherwise |
| `RPTRANSP` | real | `transparency` |
| `RPHFRREL` | real | `hfr_ratio` |
| `RPWORTH` | real | `worth`, the weight a stacking program takes for the frame |

- `capture` reserves the five cards in every light frame's header, next
  to each other, with `RPGRADE` as `'ungraded'` and the others with no
  value.
- `record_grading` confirms the file by its `DOC_ID`, as a read of a
  frame's pixels does, and overwrites those cards in place, in one
  write. A card is 80 bytes, so the file's length and every other byte
  stay as they were.
- The cards are an export, like the rest of the header: the document is
  the record. A write that fails, as on Windows while another process
  holds the file, is logged, and the grade stands in the document. A
  frame captured without the reserved cards keeps its header.
- A threshold edited later does not rewrite a header. Grading the night
  again does.
- A rewritten file is a changed file to whatever mirrors the data
  directory. rig2's mirror rescans it and sends the changed block; a
  night of 333 frames is about 40 GB to rescan.

**The `exposure-model` provider** gains `grade_frames {train_id,
first_night?, last_night?, only_new?}`, which lists the nights' frames,
grades them through the crate and records each grade through `rp`. Its
answer counts the frames by what they lacked and by which threshold
would reject them.

- `exposure_model.json` calls it first, so the fit, the highlights and
  the scores of the same run read the night's grades.
- **The fit and the scores** leave out a frame whose `transparency` is
  below a floor of the provider's own configuration, as cloud; it
  defaults to `rp`'s, as the limit below does. A frame with no
  transparency is screened by its sky temperature, as every frame is
  today
  ([exposure-model.md § Which frames count](../services/exposure-model.md#which-frames-count)).
- **The highlights and the stars** leave out a frame whose `hfr_ratio`
  is above the provider's limit: a trailed frame smears the peak it
  would measure.

## Worked example: the night of 2026-12-30

By the measurement of § Where rig2 stands, at the default thresholds:

| Target | Lights | Trailed | Below the floor | Count as good |
|---|---:|---:|---:|---:|
| California Nebula, L | 261 | 3 | 48 | 210 |
| Rosette, L | 34 | 0 | 4 | 30 |
| NGC 2264, L | 34 | 1 | 3 | 30 |
| M 106, R | 4 | 0 | 0 | 4 |

- The planner takes 51 more frames of the California Nebula on a later
  night, about an hour at the night's pace of 73 s a frame.
- M 106's second frame was taken through cloud: its guide star read
  70 % of the others' and its background 130 ADU above them. It counts
  as good, because a run of four frames has no clear level (D14). D15's
  later stage is what catches it.
- By their sky temperature the provider scored 42 of the night's
  frames, two of them from inside a pass. By the grade it scores the
  frames of the clear stretches and none from a pass.

## Stages

| Stage | What | Status |
|---|---|---|
| F0 | This plan | Done |
| F1 | The guide flux in a frame's document: the guider's relative flux and selection count in its totals and `guiding/stats`; `rp`'s `guiding` block records them; `list_frames` answers the `guiding` block, the airmass and the solution's offset | To do |
| F2 | The grading crate: runs, selections, the extinction, the transparency, the HFR ratio and the worth, with the four nights of § Where rig2 stands as its fixtures, their guide flux taken from the guide logs | To do |
| F3 | `rp` stores and judges a grade: `record_grading`, `min_transparency` and `max_hfr_ratio` in `rp-targets` and in progress; the cost of reading every counted frame's document, measured on rig2's data directory | To do |
| F4 | `exposure-model` grades and screens: `grade_frames`, `exposure_model.json` calling it first, the fit, the scores, the highlights and the stars reading the grade | To do |
| F5 | The FITS cards: reserved by `capture`, overwritten by `record_grading`; a frame with the reserved cards, graded and ungraded, read by ASTAP, Siril and PixInsight, and `RPWORTH` taken as a weight in a PixInsight integration | To do |
| F6 | On rig2: the stored nights graded, a month of grades held against the pier camera's record of the sky and the owner's own culling, the thresholds settled | To do |
| F7 | Later: a provisional grade after each frame, so a replacement is taken the same night (D3); a run under cloud throughout, by the predicted sky (D15); the stars' elongation, which `rp` does not measure; a view in `ui-htmx` (D2) | Not planned in detail |

F1 comes first because every night imaged before it records no guide
flux in its documents, and those frames can be graded by their HFR alone
(D16). F2 needs nothing of F1 but its field names, so the two can be
built side by side. F1 to F4 make the first useful whole: rejected
frames are re-shot and the model is screened. F5 adds the stack.
