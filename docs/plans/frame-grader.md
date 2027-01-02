# Plan: frame grader, which frames count and what each is worth

**Status: decided, and built stage by stage (§ Stages). The owner
decided the host, the uses, the timing, the cloud floor and the FITS
cards on 2026-12-31, and the rest on 2027-01-01 (§ Decisions).**

## Goal

Every light frame counts as good today. `rp` reads a `grading` section
from each frame's exposure document and judges it against thresholds
([rp.md § Progress derivation](../services/rp.md#progress-derivation)),
and no component writes that section. So on rig2 a frame trailed by a
slip of the mount, and a frame taken through thin cloud, count toward
their target's goal and go into the stack at full weight, and the frame
through cloud enters the `exposure-model` provider's sky fit as well.

This plan adds the grader. It measures each light frame against the
other frames of its own run, and its star count against its target's
other nights as well, writes what it measured into the frame's document,
and leaves the verdict to `rp`'s thresholds. Three readers use the
result:

- **the planner**: a rejected frame stops counting toward its goal, so a
  replacement is taken;
- **the `exposure-model` provider**: its fit and its scores take a frame
  the grade marks as cloud as they take one that the sky temperature or
  its own screen of the background marks today. The sky temperature does
  not see thin cloud, and the background misses some of it
  (§ Where rig2 stands);
- **the stack**: `rp` writes the grade into the frame's FITS header, so
  a rejected frame can be left out of a stack.

The grader runs in the
[`exposure-model`](../services/exposure-model.md) service, as a crate of
its own.

## Where rig2 stands

Four nights of rig2's frames, 893 lights, were measured for this plan:
2026-12-26, 12-27, 12-28 and 12-30. The frames' documents came from the
data directory, the guide star's flux from the guider's logs of those
nights. The HFR and the star count were measured over every night whose
documents hold them as well: 1,570 lights of 17 nights, 2026-12-06 to
12-30. The background against the frames around it, and the star count
against a target's other nights, were measured after that, over the 19
nights to 2026-12-31 (§ The background, and a target's other nights).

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

**Cloud.** On the California Nebula after the flip, the background rose
four times as cloud passed: 04:12 to 04:37, 04:47 to 05:10, 05:22 to
05:26 and 05:39 to 06:00 UTC, 65 frames in all. The sky did not clear
fully between them: of the 127 frames after the flip, 70 read under 90 %
of their run's clear level, 61 of them inside the passes. The clear sky
is 93 ADU above the bias.

| Witness | Clear frames | Inside a pass | Verdict |
|---|---|---|---|
| Guide star's flux over the exposure, against the clear level of its run | within 3.7 % on the 79 frames of 02:25 to 04:00 UTC; 97 % at the median between passes | down to 60 %, median 81 % | Follows the background's rise at a correlation of −0.98 |
| Background against the run's lowest | moves 0.17 ADU between consecutive frames, 1.3 at most | up to 27 ADU above it | A second witness; it needs the camera's bias to become a ratio |
| Star count | down to 79 % of its neighbours' on a clear frame | down to 70 % | Too noisy for a floor of 90 %: on NGC 2264 it runs from 10,839 to 30,390, and the frame with the fewest reads a transparency of 0.99 |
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

The same measurement over the four nights. A frame's transparency is its
guide star's flux, corrected for extinction at 0.15 magnitudes per
airmass, against the second highest such figure among the frames of its
run on the same guide stars, with the field in the same place, and
within half an airmass of it. A trailed frame is one whose HFR is more
than 1.4 times the median of the frames around it in its run that show
at least half as many stars as it does.

| Night | Lights | Trailed | Below 90 % |
|---|---:|---:|---:|
| 2026-12-26 | 123 | 5 (25 min) | 0 |
| 2026-12-27 | 213 | 3 (7 min) | 0 |
| 2026-12-28 | 224 | 3 (7 min) | 4 (20 min) |
| 2026-12-30 | 333 | 4 (7 min) | 77 (83 min) |

On the two clear nights no frame reads under 0.92. An extinction of 0.10
or 0.20 magnitudes per airmass moves no night's count by more than two
frames.

**The clear level is the run's, not the neighbours'.** Held against the
25 frames around it instead, a frame under a long cloud is held against
frames under the same cloud: 24 frames of 2026-12-30 that read 0.80 to
0.90 of their run's clear level pass that way.

**Sharp frames stay close to their run.** Over the 17 nights, 1,513
frames have an HFR ratio. Of the 1,469 guided throughout, three are
trailed; of the rest, 99 % are within 1.2 and none exceeds 1.35. The
four frames whose guiding failed without trailing them read 1.44 to
1.67, and the 23 trailed ones 4.4 and up.

Three things mislead the measurement as it was made here, and the grader
has to handle each:

1. **The guide stars change.** The guide log gives the median flux of
   the stars usable in a guide frame, and that set changes from one
   guide frame to the next. A slip changes the stars themselves: the
   guider goes on measuring what lies at the places of the stars it
   selected, without losing them. A slip of 80″ is 50 px on rig2's guide
   camera, and the guider looks for a star within
   `stars.search_region_px` of its place, 15 px by default. On
   2026-12-28 one selection on vdB 34's mosaic in L read three levels as
   the field moved under it by 78 to 85″: 250,000 on the eight frames of
   03:29 to 03:38 UTC, 313,000 on the next and 410,000 and 431,000 on
   the two after it. Held against that selection's clear level the eight
   read 0.60 to 0.63 and the ninth 0.76, with the HFR and the star count
   of their run. On 2026-12-30 a selection read 28,000 on the frame of
   02:22 UTC and 270,000 on those from 02:24 UTC, taken 99″ from it: the
   frame reads 0.10, as sharp as its neighbours and with as many stars.
   Held only against frames taken with the field in the same place, the
   eight read 0.96 to 1, and the other two, each the one frame of its
   place, have no transparency. A frame with no plate solution can hide
   such a move. On 2026-12-30 the frame that the first slip trails has
   none, and the frames on each side of it lie 0.5″ apart on one
   selection: the one after it reads 303,000 where the sharp frames
   before it read 211,000. Of the ten frames with no plate solution on
   the four nights, eight are trailed and a ninth lies between two
   places of its field.
2. **A setting target dims without cloud.** Uncorrected, the Rosette on
   2026-12-26 reads down to 0.88 as it sets to 21° of altitude (airmass
   2.8). The three runs whose flux follows the airmass cleanly fit 0.13,
   0.13 and 0.16 magnitudes per airmass. A run under cloud fits 0.49, so
   a coefficient fitted to the night it corrects is not safe. Four
   frames of the Rosette on 2026-12-28, below 28° of altitude, still
   read 0.83 to 0.89 against frames within half an airmass. Their star
   count fell with the flux, to 0.67, 0.71, 0.62 and 0.28 of their
   run's, so the plan takes them as dimmed.
3. **A slip blinds the guide star.** While the guider has lost its
   stars, their flux says nothing about the sky.

**When the guider loses its stars.** Over the 17 nights, 55 frames have
star-lost guide frames in their `guiding` block, and 22 of the 23
trailed frames are among them: on rig2 the guide stars are lost to a
slip. Twelve of the 55 have no guide step at all; of the eight of those
that have ratios, seven are sharp, with 0.87 to 1.03 of their run's star
count. So a lost guide star is not a witness of cloud. On 2026-12-06,
the one spell of cloud thick enough to take the main camera's star count
to 0.11 of its run's, with the sky temperature up to −10 °C, the guider
kept its stars in 71 to 98 % of its guide frames.

**The star count.** Too noisy to judge thin cloud, it still tells a
frame that is all but empty. Over the 17 nights, eight frames have under
a quarter of their run's median star count: four are trailed, and the
other four have no plate solution. The lowest figure of a frame that is
not trailed and has a solution is 0.28, and the next 0.30.

The count is held against the whole run, because a spell of thick cloud
fills the frames around it with its own. The run of 2026-12-31 opened
with the sky temperature at −8 to −11 °C: its 16 frames of 01:15 to
01:33 UTC have 900 to 4,000 stars, where the 45 sharp frames of 02:01 to
03:00 UTC have 19,500 to 26,900. Against the median of the 25 frames
around them, those 16 read 0.48 and up.

The same 16 frames have an HFR of 1.1 to 1.5 px, where those 45 have
2.3 to 2.8: under thick cloud only the cores of the bright stars are
detected. So a clear frame held against cloudy neighbours reads as soft,
and the cloudy ones are not always marked as cloud. Had that run ended
after its first 25 frames, the median of its star count would be a
cloudy one and mark none of them, and two of its clearest frames, of
01:43 and 01:45 UTC, would read 1.48 and 1.43 against the frames around
them.

So a frame's HFR is held only against the frames around it that show at
least half as many stars as it does. No frame of those 25 then reads
over 1.12. Over the 17 nights the same 27 frames read over 1.4 as
against all the frames around them, and one frame is left without a
ratio.

The HFR cannot be held against the whole run the same way. Seeing and
focus move through a night: against their run's median, 14 sharp frames
of the 17 nights read over 1.3, and one 1.41.

A frame with fewer than five frames to be held against has no clear
level: a mosaic's panels of two or three frames, and a test set. On
2026-12-26 that is 27 of the 123 lights, and four more have no plate
solution.

### The background, and a target's other nights

Two more witnesses were measured on the 19 nights rig2 held by
2027-01-01: 2,346 lights, to the night of 2026-12-31.

**The background against the frames around it.** The `exposure-model`
provider screens its fit by it
([exposure-model.md § Thin cloud](../services/exposure-model.md#thin-cloud)):
a frame reads cloud when its background above the bias stands more than
a limit above that of two of its run's frames in the two hours before
it, and of two in the two hours after it. Held against the transparency
of the four nights, by how many frames it marks:

| Limit | Of the 82 under 0.90 | Of the 33 from 0.90 to 0.95 | Of the 699 at 0.95 and up | Of the 1,097 under a sky of −25 °C or colder, 19 nights |
|---|---:|---:|---:|---:|
| 5 % | 68 | 4 | 0 | 2 |
| 6 % | 64 | 0 | 0 | 1 |
| 7 % | 55 | 0 | 0 | 0 |
| 8 % | 51 | 0 | 0 | 0 |
| 10 % | 41 | 0 | 0 | 0 |

The 82 are the 81 of the table above and one frame of 2026-12-30 that
is trailed as well.

[exposure-model.md § Thin cloud](../services/exposure-model.md#thin-cloud)
counts that night by another measure of the guide flux: the guide star's
flux over the exposure against its level on the clear frames around it.
That level follows a dimming that lasts, so 55 frames read as having
lost more than a tenth and 238 as having kept 95 %, nine of which the
5 % limit marks. The transparency holds a frame against the clear level
of its whole group, corrected for the airmass (§ What the grader
measures), and reads 78 of that night's frames under 0.90. By it the
71 frames the 5 % limit marks on that night are 67 of those 78 and four
that read 0.91 to 0.92, the nine among them. The grader goes by the
transparency, and the crate's fixtures hold its counts (F2). At 6 % the background marks no frame of the four
nights that the guide flux reads at 0.90 or above, so it rejects none
there that the flux passes. What it adds is a verdict where there is no
transparency: on the nights whose documents hold no guide flux, and on a
frame without a clear level that has two of its run on each side, which
25 of the four nights' 79 frames without a transparency have. The others
stand in runs too short, or at a run's end. Over the 19 nights it marks 84 frames at
6 %: 63 of 2026-12-30, 20 of 2026-12-31 and one of 2026-12-28. It judges
a frame only with two of its run's frames within two hours on each side
of it, which 1,533 of the 1,877 frames with a background above a
measured bias have. The rise stays quiet where the background is faint:
of the 127 frames it judges under 20 ADU above the bias none reads over
1.04, and of the 21 under 10 ADU none over 1.02.

**The star count against the target's other nights.** A run under cloud
from its first frame to its last has no clear frame of its own to be
held against. Its target's other nights have one. 38 night-runs of the
19 nights have another night of their target with the same filter,
exposure and camera settings. Against the best of those nights, by the
median star count, their medians read 0.56 to 1. The lowest is Andromeda
in R on 2026-12-11, taken at an airmass of 2.2 to 3.2 where its best
night was taken at 1.0 to 1.2. The next two read 0.69 and 0.70.

The run of 2026-12-31 that opened under thick cloud is the other end.
Had it ended after its first 25 frames, none of them would read under a
quarter of that run's own median. Against the median of the California
Nebula's best night, 25,988 stars, 21 of the 25 read 0.04 to 0.22. Over
the 19 nights, a quarter of the best night's median rejects the same 32
frames as a quarter of the frame's own run: no stored run is under thick
cloud from end to end.

**The sky against the model's prediction** was measured for the same
purpose and does not serve. Where the target has a dark level of its
own, 95 % of the 955 frames the provider's fit takes as clear read no
more than 1.07 times the prediction; where it has none, frames read up
to 1.53 times, at a high airmass under the Moon. On 64 of the 82 frames
under the thin cloud of the four nights, the background stands less than
15 % above the frames around it, which a prediction that far off does
not tell. The thick cloud of 2026-12-31 lifted it to 1.7 to 2 times that
of the clear frames after it, and the star count tells that cloud by a
wider margin and without a fit.

### What a frame through cloud is worth

A frame's signal falls with the transparency `T` and its noise rises
with the background. For a sub whose sky swamps the read noise, the
frame's weight in a stack, against a clear frame of the same run, is

    worth = T² ÷ (background ÷ clear background)

The 65 frames inside the passes of 2026-12-30 are worth 37.4 clear
frames: 0.57 at the median and 0.28 at the worst. The read noise changes
the figure little: by under 2 % at a swamp factor of 10
([exposure-model.md § The rules](exposure-model.md#the-rules)), and by
about 6 % for rig2's 5-minute H subs at a swamp factor of 2.6.

## Decisions

| # | Question | Decision |
|---|----------|----------|
| D1 | Where the grader runs | In the `exposure-model` service, as a crate of its own with no dependency on the model's code. The provider needs the grade in its fit and its scores, it reads every frame already, and it has the camera's bias, which the background ratio needs. The crate boundary keeps a fault in the model's arithmetic away from which frames are re-shot, and leaves a later split cheap (owner, 2026-12-31) |
| D2 | What a grade is for in the first version | Rejected frames stop counting toward their goal; the `exposure-model` provider screens by the grade; the grade is marked on the frame for stacking. A view in `ui-htmx` is not part of the first version (owner, 2026-12-31) |
| D3 | When a frame is graded | At the end of the night, in `session-runner`'s `exposure_model.json`. A replacement for a rejected frame is taken on a later night. A provisional grade seconds after each frame is a later stage (owner, 2026-12-31) |
| D4 | How cloud counts | A floor on the transparency, 90 % by default, settable per target. A frame below it is rejected. Each frame's worth is recorded too (owner, 2026-12-31) |
| D5 | How the grade reaches a stack | FITS header cards. `rp` reserves them at capture and overwrites them in place once the frame is graded (owner, 2026-12-31) |
| D6 | Who gives the verdict | `rp`, as today: the grader writes measurements into the `grading` section, and `rp` judges them against the target's effective thresholds. Nothing is moved or renamed, and a changed threshold changes the verdict (owner, 2027-01-01) |
| D7 | Against what a frame is measured | Its own run: the frames of one night with its target, filter, exposure, readout mode, gain, offset and binning. A fixed figure cannot serve every target: M 106 shows 4,000 stars in R and the Rosette 34,000 in L (owner, 2027-01-01) |
| D8 | The witness of cloud | The guide star's flux over the exposure, and the background against the frames around it: either rejects a frame. The flux measures the dimming itself. The background judges the frames the flux cannot, where two of their run lie within two hours on each side of them: those with no transparency (D14), of which it reaches 24 of the four nights' 78, and those taken before the grader (D16). Its limit is 6 % by default, where it marks no frame of the four nights that the flux reads at 0.90 or above. The provider's fit keeps its own 5 %: a clear frame left out of a fit costs nothing, and a clear frame rejected is taken again. A good transparency does not overrule the background. The frames that would turn on it, a background over its limit with a transparency that passes, are logged and counted by `grade_frames`, and F6 settles by that record whether it should. The sky temperature is not used, and the star count only to tell a frame all but empty of stars (D17) (owner, 2027-01-01) |
| D9 | What the guider reports | A relative flux that depends neither on which of its stars are usable nor on one frame's noise: the sum of the usable stars' fluxes over the sum of those stars' references. A star's reference is the median of its flux over its first ten usable frames after it was selected, and it stands until the next selection. The bright stars carry the figure, so a faint star's reference moves it little. The running totals sum it over the guide frames that have one and count them, as they sum the squared errors, and they count the selections, so a reader knows when the stars are new ones. A slip that moves the field puts other stars at the places of the selected ones, which no reference corrects (D18) (owner, 2027-01-01) |
| D10 | A setting target | The clear level a frame is held against follows the airmass: each flux is corrected by a configured extinction coefficient, 0.15 magnitudes per airmass by default, and held only against frames within half an airmass of it. A coefficient wrong by 0.05 then moves the figure by little over 2 %, against a floor 10 % down. The grader does not fit the coefficient: a night under cloud fits a wrong one (owner, 2027-01-01) |
| D11 | A trailed or soft frame | The HFR against the median of the frames around it in its run, 25 at most, that show at least half as many stars as it does: thick cloud halves the HFR and leaves few stars, and a clear frame held against such neighbours would read as soft. A ratio above 1.4 is rejected by default: over 17 nights no frame guided throughout exceeds 1.35 unless it is trailed, the frames whose guiding failed read 1.44 and up, and the trailed ones 4.4 and up. A soft spell that outlasts those frames is not caught by the ratio, which has to follow the night's seeing and focus; `max_hfr_pixels` is the operator's limit on it. The 1.4 is a default, which a target or the rig's `default_grading` replaces with its own (owner, 2027-01-01) |
| D12 | An unguided frame, and one whose guider lost its stars | Recorded, and never rejected for it. A frame taken with no guide step can be sharp, and on rig2 a lost guide star marks a slip and not cloud. The image says whether the frame is sharp, and the guide frames that kept their stars say how clear the sky was (owner, 2027-01-01) |
| D13 | A displaced field | The offset is recorded in the grade and not judged in the first version (owner, 2027-01-01) |
| D14 | A frame with no clear level | No transparency is written for a frame with fewer than five frames of its run on its selection of guide stars, with the field where it is (D18) and within half an airmass; nor for a frame with no plate solution or no airmass; nor for a frame with no guide flux: the guider was not exposing, none of its guide frames had a usable star, or the selection changed during the exposure. By `rp`'s rule a frame is rejected only on evidence, so it counts as good unless its image or its background rejects it (D8, D11, D17) (owner, 2027-01-01) |
| D15 | Cloud with no clear frame to be held against | Thick cloud is caught by the star count, which is held against the target's other nights as well (D17): a run under it from its first frame to its last, and a run it covers for more than half. Thin cloud is not caught in the first version where it leaves no clear frame in reach: over a whole run, or for longer than the frames the transparency and the background are held against (D10, D8). Nor is thick cloud on the first night of a target in a filter and an exposure, which has no other night until a later one is taken, and is held against that only by a grade made again by hand. A target grown into a mosaic begins again there: the frames its anchor panel takes from then on name the panel and not the target ([rp.md § Frame Records](../services/rp.md#frame-records)), so the panel's first night is a first night. Nor is cloud over a run too short for either witness, as the two or three frames of a mosaic's panel: fewer than five frames have no clear level (D14), and a frame with fewer than two of its run on either side has no background rise. Such frames count toward their goal. The provider's predicted sky does not serve as the witness: thin cloud lifts the sky by less than the prediction is off (§ The background, and a target's other nights) (owner, 2027-01-01) |
| D16 | Frames taken before the grader | Graded from what their documents hold: the HFR against the run, the star count against the run and the other nights, and the background against the frames around it. Their documents carry no guide flux, so they get no transparency (owner, 2027-01-01) |
| D17 | A frame all but empty of stars | The star count against the clear count of its kind, rejected under a quarter by default. The clear count is the highest median among the night-runs of the frame's target with its filter, exposure, readout mode, gain, offset and binning, its own run among them. Within a night it rejects the frame that thick cloud leaves with no guide flux to be judged by, and it is held against the whole run and not against the frames around it, which a spell of thick cloud fills with its own. Across nights it rejects a run that thick cloud covers from end to end (D15). A quarter is far from the star count's own scatter: over 17 nights every frame under a quarter of its run is trailed or has no plate solution, and no other frame reads under 0.28; and a clear night-run reads 0.56 and up of its target's best night (owner, 2027-01-01) |
| D18 | A field that moves under the guider | The frames of a selection are held against each other only while the field stays where it is. A frame whose plate solution lies more than a configured distance, 30″ by default, from that of the last frame solved before it ends the group, and the frames after it form a new one. A frame with no plate solution belongs to no group and ends the one before it as well: nothing says where its field was, and the field can be back in its place after it with other stars under the guider. After a slip the guider measures what lies at the places of the stars it selected, and that flux is another star's. On rig2's four nights, two frames in a row of one selection lie within 20″ of each other, through the dithers, or 84″ and more apart, seven times (owner, 2027-01-01) |

## What the grader measures

The crate is pure: it takes a train's frames as `rp` lists them, with
each camera setting's bias where the provider has one, and answers a
grade for each. It reads no file and calls nothing.

**The run** of a frame is the frames of its night with the same target,
filter, exposure, readout mode, gain, offset and binning, by the start
of their exposures (D7).

**The transparency** of a frame, from 0 to 1 (D8 to D10, D14, D18):

1. Within the run, the frames that have a guide flux and a plate
   solution form groups, in the order they were taken. A frame joins the
   group of the one before it when the two share a selection of guide
   stars and the field stayed in its place between them, and starts a
   new group otherwise. The field has left its place when a frame of the
   run lies more than 30″ from the last one solved before it, and when a
   frame has no plate solution: a frame trailed by a slip often has
   none, and the field can be back in its place after it with other
   stars under the guider.
2. Each frame's relative flux is divided by the extinction its airmass
   costs against the zenith, at the configured coefficient.
3. The clear level at a frame is the second highest of those figures
   among its group's frames within half an airmass of it: the highest
   alone would follow one frame's noise. High in the sky that is the
   whole group, so a cloud of any length is held against the group's
   clear frames. Low in the sky it narrows to the frames taken near it.
4. The transparency is the frame's figure over the clear level, and 1 at
   most.

A frame without guide flux, a frame with no plate solution, a frame
that records no airmass, and a frame with fewer than five frames to take
its clear level from, get no transparency; the grade says which applies.

**The star count ratio** is the frame's star count over the clear count
of its kind (D17): the highest median star count among the night-runs of
its target with its filter, exposure, readout mode, gain, offset and
binning, its own run among them. A night-run with fewer than three
frames that have a star count gives no median, and a frame with no
median of its kind has no ratio.

**The background rise** is the frame's background above the bias over
that of the darker frames around it (D8). On each side of the frame,
before it and after it, the darker figure is the second lowest
background above the bias among its run's frames within two hours of
it; the rise is the frame's figure over the higher of the two. A clear
sky that only brightens or only fades through a night has its darker
frames on one side, so the rise stays at 1 or under. A frame with fewer
than two such frames on either side has no rise, nor has one whose
camera setting has no entry in the camera table. The section records the
bias a grade is measured against, and none for such a frame, so its
night is graded again once the setting is measured (below). A background less than
3 ADU above the bias, where the bias's own drift shows, is left out on
both sides of the ratio. It is the arithmetic the provider's fit screens
thin cloud by
([exposure-model.md § Thin cloud](../services/exposure-model.md#thin-cloud)),
as a figure instead of a verdict at a fixed limit.

Two clear skies read a rise as well, as they do in that screen: a sky
that brightens and fades again within a few hours, as under a bright
Moon that stays low; and, at a site without glow, where cloud darkens
the sky, the clear frames between two passes of it. The limit rejects
clear frames there. On rig2 it marks one of 1,097 frames taken under a
sky of −25 °C or colder. A rig at a site without glow sets
`max_background_rise` out of every frame's reach (below).

**The HFR ratio** is the frame's HFR over the median of the frames
around it in its run that show at least half as many stars as it does
(D11). The frames around it are the 25 nearest, itself among them, and
fewer at the run's ends. A frame with fewer than three such frames has
no HFR ratio.

**The worth** is the transparency squared over the background ratio
(§ What a frame through cloud is worth). The background ratio is not the
rise: it is the frame's background above the bias over the second lowest
background above the bias among the frames its clear level is taken
from, and 1 at least. A frame whose camera setting has no entry in the camera table, or
with no transparency, has no worth.

**The section.** The grader's measurements, as `rp` stores them in the
frame's document:

```jsonc
"sections": {
  "grading": {
    "hfr": 2.61,                      // image_analysis.hfr, for the absolute threshold
    "star_count": 26632,              // image_analysis.star_count, likewise
    "hfr_ratio": 1.02,
    "star_count_ratio": 0.98,
    "background_rise": 1.09,
    "bias_adu": 491.09,               // what the rise and the worth are measured against; null where the camera table has no entry
    "transparency": 0.87,
    "no_transparency": null,          // "short_run", "unsolved", "no_airmass" or "no_guide_flux"
    "worth": 0.70,
    "guided_throughout": true,
    "offset_arcsec": 15.4,
    "graded_at": "2026-12-31T10:49:19Z"
  }
}
```

`rp` judges `transparency`, `background_rise`, `hfr_ratio` and
`star_count_ratio` as it judges the four metrics it reads today, each
against a threshold of the target's effective
`GradingThresholds`
([rp-targets.md](../crates/rp-targets.md)):

| Metric | Threshold | Default | Frame is rejected when |
|---|---|---|---|
| `transparency` | `min_transparency` | 0.9 | `transparency < min_transparency` |
| `background_rise` | `max_background_rise` | 1.06 | `background_rise > max_background_rise` |
| `hfr_ratio` | `max_hfr_ratio` | 1.4 | `hfr_ratio > max_hfr_ratio` |
| `star_count_ratio` | `min_star_count_ratio` | 0.25 | `star_count_ratio < min_star_count_ratio` |

These four have defaults where the four absolute thresholds have none.
The transparency, the HFR ratio and the star count ratio mean the same
on every rig and target. The background rise means cloud only where
cloud brightens the sky (above), and its default is on because that is
the common case: a site with any glow, or a Moon in the sky. A threshold left
out or `null`, in a target's `grading` or in
`target_store.default_grading`, leaves the decision to the level above
it, as it does for the four today. What differs is the end of that
chain: an absolute threshold nobody set is not judged, and one of
these four that nobody set takes its default. So none of them is
switched off by leaving it empty, and a setup page that saves an empty
field changes nothing. It is switched off by a value no frame fails: 0
for `min_transparency` and `min_star_count_ratio`, and a
`max_background_rise` or a `max_hfr_ratio` no frame reaches, such as
1000.

A frame is still rejected only on evidence: a rig with no grader has
none of the four in any document, and every frame of it counts as good.
With defaults in force the thresholds are never empty, so `rp` reads the
documents of every frame it counts where today it opens none; stage F3
measures that on rig2's data directory before the defaults are turned
on.

## What changes around it

**The guider** adds the relative flux, the count of guide frames that
have one and the count of selections to its running totals and to
`guiding/stats` (D9). The reference it divides by is fixed for as long
as the selection stands: the median of a star's flux over its first ten
usable frames. It is not the reference of the guider's flux test, which
follows a star's slow dimming
([guider.md § Star selection and measurement](../services/guider.md#star-selection-and-measurement))
and would follow cloud with it. A star enters the sums once it has its
reference.

**`rp`** changes in four places:

- **The `guiding` block** of a frame's document gains the mean relative
  flux over the exposure's guide frames that have one, how many they
  are, and the selection the flux belongs to, all from the two reads it
  makes already. A selection is named by the guider's `epoch` with its
  count of selections, because the count starts again when the guider
  service does. A star-lost guide frame has no flux and leaves the mean
  as it is. An exposure during which the selection changed, or with no
  guide frame that has a flux, records none.
- **`list_frames`** answers what the grader and the provider read and it
  lacks today: the `guiding` block, the airmass, the plate solution's
  centre and its offset from the target, and the `grading` section, so
  that the provider reads back the grades it recorded and knows which
  frames have none.
- **A tool writes the section.** `rp` serves no route through which
  another process can write a section of a document. `record_grading`
  takes a document and its grade, stores the `grading` section and
  rewrites the frame's FITS cards (below). It answers the verdict the
  frame gets at its target's thresholds in force, and every metric that
  fails one, so the grader counts by `rp`'s judgement and holds no
  target's threshold. It moves nothing and is ungated.
- **The thresholds** above join `GradingThresholds` and
  `target_store.default_grading`.

**The FITS header** (D5). `rp` writes a frame's header once, with its
document, from the values of the capture
([rp.md § FITS header](../services/rp.md#fits-header)). The grade's
cards are the one part written again:

| Keyword | Type | Value |
|---|---|---|
| `RPGRADE` | string | `'ungraded'`, `'good'` or `'rejected'`, by the thresholds in force when the card was written |
| `RPREASON` | string | the metric that rejected the frame: `'transparency'`, `'background_rise'`, `'hfr_ratio'`, `'star_count_ratio'`, `'hfr'`, `'star_count'`, `'eccentricity'` or `'snr'`; no value otherwise |
| `RPTRANSP` | real | `transparency` |
| `RPHFRREL` | real | `hfr_ratio` |
| `RPWORTH` | real | `worth`: the frame against a clear frame of its own run, from 0 to 1 |

- `RPGRADE` is what a stack goes by: the rejected frames are left out.
  `RPWORTH` holds a frame against the clear frames of its own run and
  not against another night's: a clear frame under the Moon and a clear
  frame of a dark night both read 1. So it records the measurement, and
  a stacking program's own weighting, which holds every frame of a stack
  against the others, stands as it is. A metric the frame does not have
  leaves its card with no value.
- `capture` reserves the five cards in every light frame's header, next
  to each other, with `RPGRADE` as `'ungraded'` and the others with no
  value.
- `record_grading` confirms the file by its `DOC_ID`, as a read of a
  frame's pixels does, and overwrites those cards in place, in one
  write, where they differ from the grade: a night graded again leaves
  the files it has already marked as they are. A card is 80 bytes, so
  the file's length and every other byte stay as they were.
- The cards are an export, like the rest of the header: the document is
  the record. A write that fails, as on Windows while another process
  holds the file, leaves the grade standing in the document and the
  header behind it. `rp` keeps in the document whether the header
  carries the stored grade; `record_grading` answers it, and
  `list_frames` answers it with the section, so a later `grade_frames`
  writes the header that was left behind (below). A frame captured
  without the reserved cards keeps its header, and is not one left
  behind.
- A threshold edited later does not rewrite a header. Grading the night
  again does.
- A rewritten file is a changed file to whatever mirrors the data
  directory. rig2's mirror rescans it and sends the changed block; a
  night of 333 frames is about 40 GB to rescan.

**The `exposure-model` provider** gains `grade_frames {train_id,
first_night?, last_night?, only_new?}`, which lists the train's frames, grades them through the crate and records the
grades of the nights asked for through `rp`. Its answer counts those
frames by what they lacked, by the metrics `rp` answers as failing
(above), and by whether their header took the grade. It counts apart the
frames `rp` answers as failing on the background rise with a
transparency that passes, and logs each of them at info with both
figures: that is the record D8 asks for.

- A frame's star count is held against every night `rp` holds of the
  train, whichever nights the call grades, so a call for one night
  judges it as a call for all of them does.
- A train whose telescope or camera was changed under its name, or
  whose workflow counts stars with another `min_area` or
  `threshold_sigma`, shows another count of stars under a clear sky, and
  a frame's document does not say which it was counted with. The
  provider's configuration names the first night of the change for such
  a train, in `grading.reference_first_night`, and a star count is then
  held against the nights on its own side of that night, the earlier
  ones against each other and the later ones likewise: the provider
  hands the crate each side apart. It is a setting and not a parameter
  of the call, so every grade keeps to it, the nightly one and one made
  by hand. The nights graded between the change and the writing of the
  setting keep their grades until they are graded again, by their dates.
  Where the telescope or the camera changed, the workflow's
  `first_night` says the same of the fit and is set beside it
  ([session-runner.md § `exposure_model.json`](../services/session-runner.md#exposure_modeljson-the-nights-model-upkeep)).
  A changed `min_area` or `threshold_sigma` leaves `first_night` as it
  is: the fit reads the background and not the star count.
- The first night of a target in a filter and an exposure has only
  itself to be held against. Once later nights exist, a grade of it made
  again holds it against them. `only_new` passes over a graded night,
  and `exposure_model.json` calls with it, so that grade is the
  operator's to ask for, by the night's date.
- A night is graded whole, because a frame is measured against its run.
  With `only_new` the tool takes the nights that hold a light frame with
  no `grading` section, one whose header was left behind its grade, or
  one graded with no bias whose camera setting the camera table has come
  to hold since. Every light frame of a graded night gets a section, so
  a finished night is taken once; a night graded while it was still
  running is taken again, whole, once it has new frames; and a night
  taken before its camera setting was measured is taken again once the
  setting is.
- `exposure_model.json` calls it first, with `only_new`, so the fit and
  the scores of the same run read the night's grades, and the documents
  and headers of earlier nights are not written again.
- **Registration.** `grade_frames` joins the `gate` map of the
  provider's entry in `rp`'s `plugins[]` as `"none"`, and
  `record_grading` its `requires_tools`
  ([exposure-model.md § Registration in `rp`](../services/exposure-model.md#registration-in-rp)).
  `rp` gates a provider's tool that the map leaves out, and an end run
  that calls a gated tool after an unsafe end of the night waits for
  safe conditions, with the fit, the scores and the cameras' warm-up
  behind it. A rig's existing entry gets both before its workflow calls
  the tool.
- **The provider's settings.** It marks a frame as cloud by two limits
  of its own configuration, on the transparency and on the star count
  ratio, which default to `rp`'s thresholds. The extinction coefficient
  (D10) and the distance a field may move (D18) are its configuration
  too, and it hands them to the crate. So is
  `grading.reference_first_night`, a night for each train that has one
  (above).
- **The provider's screen of thin cloud** stays as it is, at its own
  5 % (D8), and on every frame a fit reads, graded or not
  ([exposure-model.md § Thin cloud](../services/exposure-model.md#thin-cloud)).
  It takes its arithmetic from the crate's background rise, so the two
  cannot drift apart.
- **The fit and the sky scores** go by a frame's background. They leave
  out a frame marked as cloud. A trailed frame stays: a trail leaves the
  background as it is. The sky temperature and the screen of thin cloud
  screen every frame beside the grade, as they do today
  ([exposure-model.md § Which frames count](../services/exposure-model.md#which-frames-count)):
  a frame is fitted when it passes all three. A run under thin cloud
  from end to end reads a transparency and a background rise near 1
  (D15), and stays in the fit; under thick cloud its star count and the
  sky temperature keep it out.
- **`score_frames` waits for the grade.** It scores a frame once the
  frame has a `grading` section, and counts the ones it held back. With
  `only_new` a scored frame is not scored again, so a frame scored
  before its grade was stored would keep a score its grade rules out.
  A frame whose grade comes to mark it as cloud after it was scored, as
  a night graded again can, has its score replaced, with `only_new`
  too, as a frame the screen of thin cloud comes to mark has today.
- **The scores of the highlight and of the clipped stars** take a frame
  marked as cloud as they take one the sky temperature or the background
  marks today
  ([exposure-model.md § What is scored](../services/exposure-model.md#what-is-scored)):
  it has no score of its stars and no ratio of its highlight, and its
  highlight is kept as unclear, because a target that clips even through
  cloud says that its sub was too long.
- **`collect_highlights` stays as it is.** Its figure is the 90th
  percentile of a target's frames, which cloud and a soft frame only
  dim, and a clipped frame is a lower limit whatever its sky
  ([exposure-model.md § Target highlights](../services/exposure-model.md#target-highlights)).
  Its screen of trailed frames stays too, in the provider and in `rp`'s
  planner, which reads a frame before it has a grade: an HFR over three
  times the median of the frames read of the same target, filter,
  binning and exposure. That screen holds a frame against every night
  read of its kind, where sharp frames reach 1.94 times the median.

## Worked example: the night of 2026-12-30

By the measurement of § Where rig2 stands, at the default thresholds:

| Target | Lights | Trailed | Below the floor | Count as good |
|---|---:|---:|---:|---:|
| California Nebula, L | 261 | 3 | 70 | 188 |
| Rosette, L | 34 | 0 | 5 | 29 |
| NGC 2264, L | 34 | 1 | 2 | 31 |
| M 106, R | 4 | 0 | 0 | 4 |

- The planner takes 73 more frames of the California Nebula on a later
  night, about an hour and a half at the night's pace of 73 s a frame.
- The background rejects none of the night's frames that the guide flux
  passes: at 6 % it marks 63 of the 78 that read under 0.90.
- M 106's second frame was taken through cloud: its guide star read
  70 % of the others' and its background 130 ADU above them. It counts
  as good: a run of four frames has no clear level (D14), and the frame
  has one frame before it, where the background rise takes two (D8).
  Thin cloud on a run that short is not caught in the first version
  (D15).
- By their sky temperature the provider scored 42 of the night's
  frames, two of them from inside a pass, at transparencies of 0.87 and
  0.77. With the grade beside the sky temperature it leaves those two
  out.

## Stages

| Stage | What | Status |
|---|---|---|
| F0 | This plan | Done |
| F1 | The guide flux in a frame's document: the guider's relative flux, its count of guide frames and its count of selections in its totals and `guiding/stats`; `rp`'s `guiding` block records them; `list_frames` answers the `guiding` block, the airmass, the solution's centre and offset and the `grading` section | To do |
| F2 | The grading crate: runs, selections, a field that moves, the extinction, the transparency, the background rise, the HFR ratio, the star count ratio against a target's nights and the worth, with the four nights of § Where rig2 stands and the opening of the run of 2026-12-31 as its fixtures, their guide flux taken from the guide logs. Among them is a field that moves across a frame with no plate solution, on 2026-12-28 at 03:40 UTC | To do |
| F3 | `rp` stores and judges a grade: `record_grading`, which answers the verdict; `min_transparency`, `max_background_rise`, `max_hfr_ratio` and `min_star_count_ratio` in `rp-targets` and in progress, with their defaults at the end of the fallback; the cost of reading every counted frame's document, measured on rig2's data directory | To do |
| F4 | `exposure-model` grades and screens: `grade_frames`, registered ungated in `rp`; `exposure_model.json` calling it first; the provider's `grading.reference_first_night`; the fit and the scores reading the grade, `score_frames` waiting for it, and the screen of thin cloud taking the crate's background rise | To do |
| F5 | The FITS cards: reserved by `capture`, overwritten by `record_grading`, a header left behind its grade written on a later run; a frame with the reserved cards, graded and ungraded, read by ASTAP, Siril and PixInsight; what it takes for a PixInsight integration to leave out the frames `RPGRADE` rejects | To do |
| F6 | On rig2: the stored nights graded, a month of grades held against the pier camera's record of the sky and the owner's own culling, the thresholds settled, and whether a good transparency overrules the background (D8) | To do |
| F7 | Later: a provisional grade after each frame, so a replacement is taken the same night (D3); thin cloud with no clear frame in reach (D15); a weight that holds a target's frames of different nights against each other; the stars' elongation, which `rp` does not measure; a view in `ui-htmx` (D2) | Not planned in detail |

F1 comes first because every night imaged before it records no guide
flux in its documents, and those frames are graded without a
transparency (D16). F2 needs nothing of F1 but its field names, so the two can be
built side by side. F1 to F4 make the first useful whole: rejected
frames are re-shot and the model is screened. F5 adds the stack.
