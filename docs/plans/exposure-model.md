# Plan: exposure-model, what a frame collects and the exposures that follow

**Status: design in review (E0).**

## Goal

A target's goals today name a filter, a readout mode, a sub length and a
count, chosen by the operator from experience. The right choice depends
on four facts: the camera mode's read noise and well depth, the sky's
brightness in that filter tonight, the brightest part of the target and
its stars, and what each frame costs in overhead. Choosing well makes a
large difference. On rig2, 10-minute narrowband subs in the camera's
Extend Fullwell mode need about 3.4 times the integration of the same
subs in High Gain Mode for the same signal-to-noise (§ Worked example).

This plan adds one tool provider, **`exposure-model`**, a sibling of
[`focus-model`](../services/focus-model.md). It owns knowing what a
frame collects:
- the camera's modes: bias, conversion gain, read noise and usable well
  depth, measured by the provider;
- the sky's brightness per filter, the moonlit sky included, fitted to
  the frames the rig takes;
- the target's highlights: the brightest region of the target and its
  bright stars;
- each prediction it makes, scored against the frames that follow.

From these it recommends a target's goals once the target is framed.
`rp`'s planner uses the provider's fitted parameters in-process, for
Moon avoidance and for the sub length of each pass. Goals become
time-based, so the sub length can follow the sky night by night.

The plan carries forward [sky-brightness-model.md](sky-brightness-model.md):
its study is this provider's first sky fit, and its steps 3 (the
planner) and 4 (live correction) continue here as stages E3 and E6.

## Where rig2 stands

- **The camera.** The QHY600M behind a 106 mm f/5 refractor, 1.463″/px,
  9576 × 6384 px; a full frame is 122 MB. Its driver reports no
  `ElectronsPerADU`. The sky-brightness study measured its modes at
  offset 30 from rig2's calibration frames: gain from flat pairs, read
  noise from bias spread, fixed-pattern noise included. The usable well
  is the linear range above bias: to 65535 ADU in High Gain and
  PhotoGraphic DSO, and to the onset of compression, about 45000 ADU,
  in Extend Fullwell 2CMS.

  | Readout mode, gain | Bias (ADU) | e⁻/ADU | Read noise (e⁻) | Usable well (e⁻) | Well / RN² |
  |---|---:|---:|---:|---:|---:|
  | High Gain Mode 16BIT, 56 | 487.3 | 0.337 | 1.3 | 21,900 | 12,970 |
  | PhotoGraphic DSO 16BIT, 30 | 489.6 | 0.377 | 2.4 | 24,500 | 4,260 |
  | Extend Fullwell 2CMS, 26 | 495.5 | 0.974 | 5.1 | — | — |
  | Extend Fullwell 2CMS, 0 | 490.1 | 1.296 | 5.4 | 57,700 | 1,980 |

  A separate photon-transfer run on 2026-12-19 gave Extend Fullwell 2CMS
  gain 0 1.347 e⁻/ADU and 5.6 e⁻, 4 % above the study's figures. The
  provider's own characterization settles the table (E1).
- **The sky.** Measured from the night of 2026-12-26 with the Moon down,
  on M31, in e⁻ per minute per pixel: L 39, G 15, B 12. With the Moon at
  various phases on emission nebulae: H 1.0 (Rosette) to 1.7 (vdB 34,
  J0637+1005) in High Gain Mode, S 0.8 (NGC 2264) in Extend Fullwell.
  Under a full Moon at airmass 2–3, 18–70° from it: broadband 300–3,500,
  H and S 7–21, O up to 47.
- **Overhead.** 2-minute subs dithered every third frame took a frame
  every 2.14 minutes on 2026-12-26, about 9 s of overhead per frame.
- **Goals.** rig2's targets mix PhotoGraphic DSO gain 30 for broadband,
  High Gain Mode gain 56 for narrowband, and since 2026-12-18 Extend
  Fullwell 2CMS gain 0 for NGC 2264 (H, S and O at 10 minutes, L at
  4 minutes), the Ced 55a mosaic (H at 10 minutes) and M31 test sets.
- **Darks.** rig2 has no imaging darks, and `rp`'s dark library is its
  cooling ladder alone ([rp.md § Camera Cooling](../services/rp.md#camera-cooling)).

## Decisions

| # | Question | Decision |
|---|----------|----------|
| D1 | One provider or two | One tool provider, `exposure-model`, owns the camera table, the sky model, target highlights, goal recommendations and the scored record. The sky-brightness plan's steps 3 and 4 continue here (owner, 2026-12-27) |
| D2 | How the planner uses the model | `exposure-model` publishes its fitted parameters to `rp`, a few numbers per camera mode and per filter, and the per-target levels it has measured. `rp`'s planner evaluates them itself, so it keeps planning when the provider is down. Without a publication, the planner holds goals back by the rule in `planner.moon_avoidance` as it does today (owner, 2026-12-27) |
| D3 | The shape of a goal | Time-based: filter, binning, readout mode, gain and offset, and the integration time it asks for. The planner chooses each pass's sub length (owner, 2026-12-27) |
| D4 | How the operator asks | A total time and a ratio across filters, such as 12 h at L:R:G:B 4:1:1:1 (owner, 2026-12-27) |
| D5 | Probe frames | None. A target's highlights come from catalogues until its own frames measure them, and every frame records what the comparison needs, so the record shows whether probe frames would serve better (owner, 2026-12-27) |
| D6 | Clipping | Ideally none. The target's brightest region never clips. Stars too bright for an efficient sub are recovered by a short star-core goal rather than by shortening every sub (owner, 2026-12-27, the star-core goal proposed) |
| D7 | The sub lengths | A configured ladder per camera, beside its cooling ladder, because the dark library needs a master for each: `equipment.cameras[].dark_exposures`. The longest rung is the longest sub; rig2's is 12 minutes (owner, 2026-12-27) |
| D8 | Mode per goal | A goal's readout mode, gain and offset are fixed, chosen when the goal is recommended; only the sub length follows the sky. A filter in two modes would need flats and darks in both and a stack of mixed gains (proposed) |
| D9 | Who chooses a pass's sub length | `rp`'s planner, from the published parameters, the target's last frames and the ladder, for the reason it evaluates the Moon in-process (D2). `deep_sky.json` needs no change: it already captures at the planner's duration (proposed) |
| D10 | Where a pass's sky comes from | The target's last frame in that filter and mode on the same night, when there is one; otherwise the published sky model at the target's position and time; otherwise the goal's fallback sub (proposed) |
| D11 | Fixed goals | The count form stays beside the time form, for star-core goals and any work that needs one exposure. A time goal counts frames whose exposure is a rung of its camera's ladder; a fixed goal counts frames of its own exposure; `rp` refuses a fixed goal whose exposure is a rung, in the filter and settings of a time goal (proposed) |
| D12 | Rung changes within a night | With hysteresis: the planner moves to a longer rung when the current one falls below the efficiency band, and to a shorter one only when the shorter one is inside it, so a night's subs do not flap between neighbours (proposed) |
| D13 | Service basics | Port 11175, a redb store keyed by camera and target, the observatory credential, registered with `rp` like `focus-model` (proposed) |

## What the provider does

### The camera table

`characterize_mode` measures one camera mode, gain and offset in
daylight with the train's cover closed and its flat panel lit, through
`rp`'s tools as `calibrator-flats` drives the rig:
- bias pairs at the camera's shortest exposure give the bias level and
  the read noise, fixed pattern included;
- flat pairs at four or more levels up to and past saturation give the
  conversion gain from photon transfer, and the level where the
  response leaves its line gives the usable well.

The table keeps every measurement with its date and the driver's
version, so a firmware change shows. `get_camera_modes` reads it.

### The sky model

The sky-brightness study's model, per frame, in electrons per second
per pixel above bias ([sky-brightness-model.md § The model](sky-brightness-model.md#the-model)):

```text
rate = b[target, filter, mode] × (1 + c × (X − 1)) + s[filter] × B_moon(k)
```

The provider refits it from the frames `rp` records, as the study did,
and `predict_sky(target, filter, mode, time)` answers from it. A
target with too few moon-down frames to fix its own `b` takes the
filter's typical dark level at its airmass.

### Target highlights

Before a target has frames, from catalogues:
- **stars:** the catalogue's stars in the framed field, with a per-filter,
  per-mode flux scale the provider calibrates from the rig's plate-solved
  frames, give each star's peak in electrons per second;
- **the target:** its catalogue magnitude and size give a first estimate of
  its brightest region, deliberately cautious.

Once frames exist, each frame's measured highlights replace the
estimate (§ Measuring for probe frames). Which star catalogue the
provider reads is for E5's design: the plate solver's local database
where the rig has one, or a bright-star subset the provider carries.

### Recommendations

`recommend_exposures(target, train_id, total, ratio)` returns the goals
it proposes, one per filter, and any star-core goals:
- each filter's share of the total, from the ratio;
- each goal's readout mode, gain and offset, chosen by the rules below
  for the sky that filter is typically imaged under: the planner gives
  narrowband the moonlit hours and broadband the dark ones;
- a fallback sub length, the rung the rules choose under that typical
  sky;
- for each goal, the predicted efficiency, the stars it clips per frame,
  the target's margin to clipping, and the reasons in one line each;
- goals in one filter listed together, so the planner's filter changes,
  each of which costs a focus run, stay few.

It changes nothing: the caller writes the goals with `set_goals`.
`ui-htmx`'s framing view offers it as **Suggest exposures** once the
target is framed.

### The scored record

Every prediction the provider publishes or answers is kept, and each
frame that follows is scored against it: its sky, its highlights and
its clipped stars. `get_model_record` reads the scores, so a drifting
model or a poor catalogue estimate shows.

## The rules

**Efficiency.** The share of the night's time that counts: a faint
target's signal-to-noise squared per hour, relative to a camera with no
read noise and no overhead, for a sub of `t` minutes with sky `r`
e⁻/min/px, read noise `RN` and `o` seconds of overhead per frame:

```text
efficiency = r·t / (r·t + RN²) × t / (t + o/60)
```

The first factor is the read noise's cost, the second the overhead's.

**Constraints.** A sub length is allowed when:
- it is a rung of the camera's ladder (D7);
- the target's brightest region stays within the usable well;
- it clips no more stars than the star-core goal recovers (D6);
- once the dark library holds darks, the library has a master for it
  at that mode and the night's cooling rung. Until it does, a missing
  dark is named in the reasons and blocks nothing.

**The mode.** For each filter the recommendation takes the mode whose
best allowed rung gives the highest efficiency. At the clipping limit
a mode's efficiency rises with its usable well over its read noise
squared, the table's last column. A mode with a deeper well wins only
where the others would clip the target at every efficient rung, and
fewer, longer frames weigh in through the overhead factor and the data
volume.

**The pass's sub length.** For a time goal the planner takes the
shortest allowed rung whose efficiency reaches the band's lower edge
(default 0.90), or the longest allowed rung when none does, with the
hysteresis of D12. Its sky is D10's.

**Star-core goals.** When the chosen rung clips stars, the
recommendation adds a fixed goal in the same filter and settings: a
short exposure below the ladder's shortest rung that holds the
brightest of them, and a count enough to stack them clean, for the
processing to merge into the cores.

**The ratio.** The total is split by the ratio and each share is
rounded to whole minutes. The planner's progress for a time goal is
its good integration over the integration asked, so the filters
advance together as they do now.

## Time-based goals in `rp`

An `AcquisitionGoal` takes one of two forms:
- **time:** filter, binning, readout mode, gain, offset, `integration`
  (a humantime duration) and `fallback_sub` (a rung);
- **fixed:** today's goal, with `exposure_duration` and `desired_count`.

Progress for a time goal is the summed exposure of its good frames:
frames whose filter, binning and settings match and whose exposure is
a rung of the camera's ladder, read from the filenames as today
([rp.md § Progress derivation](../services/rp.md#progress-derivation)).
Frames already on disk keep counting: a fixed goal converted to a time
goal asks for its count times its exposure, and its frames sum to the
same. `get_next_target`'s `exposure.duration_secs` is the planner's
rung for the pass. A goal is met when its good integration reaches the
integration asked.

The planner's mosaic forecast
([rp.md § Mosaic Blocks](../services/rp.md#mosaic-blocks)) and its Moon
cost read a time goal's remaining integration directly. `ui-htmx`'s
goal chips show a time goal as `L 6h 50m · 2h 10m` (asked, good).

## The published model

`exposure-model` publishes to `rp` through a tool `rp` serves, and `rp`
stores the publication in its own store, not its configuration:
- per camera mode, gain and offset: bias, conversion gain, read noise
  and usable well;
- per filter: the sky model's scale `s` and extinction `k`, and the
  airmass term `c`;
- per target, filter and mode: the dark level `b` and the highlight
  peaks the provider has measured or estimated.

Each publication carries the time it was fitted. The planner uses the
newest; with none, it holds goals back by the configured Moon rule and
takes each time goal's `fallback_sub`.

## Measuring for probe frames

`rp`'s frame measurement (`image_analysis`) records, beside its
background and its stars, what the highlight comparison needs:
- the peak of the target's brightest region, a 5 × 5 median, in ADU,
  inside the target's catalogue footprint;
- the pixels inside that footprint at or above the mode's usable well
  and at the clip level.

The provider scores its catalogue estimates against these. If they
miss by more than the hysteresis band absorbs, often enough that the
first frames of a target clip or waste efficiency, the record is the
case for probe frames, and the decision returns to the owner (E7).

## Worked example: rig2

The rules applied to rig2's table and skies, with the 12-minute ladder
30 s, 1, 2, 3, 5, 8, 10, 12 minutes, an efficiency band from 0.90, and
for broadband the limit M31's nucleus sets: 129 e⁻/s in L, 54 in G and
40 in B, measured on 2026-12-26 (read-noise factor only; the overhead
factor is applied after):

| Filter (sky, e⁻/min/px) | High Gain 56 | PhotoGraphic DSO 30 | Extend Fullwell 2CMS 0 |
|---|---|---|---|
| L (39) | 30 s, 92 % | 2 min, 93 % | 5 min, 87 % |
| G (15) | 1 min, 90 % | 5 min, 93 % | 12 min, 86 % |
| B (12) | 2 min, 94 % | 5 min, 91 % | 12 min, 84 % |
| H, Rosette (1.0) | 12 min, 88 % | 12 min, 68 % | 12 min, 29 % |
| S, NGC 2264 (0.84) | 12 min, 86 % | 12 min, 64 % | 12 min, 26 % |

M31's nucleus clips at 2.8 minutes in L in High Gain, 3.2 in
PhotoGraphic DSO and 7.4 in Extend Fullwell 2CMS. What follows:
- **Narrowband: High Gain Mode at the longest rung.** Extend Fullwell 2CMS
  wastes nearly three quarters of the time; NGC 2264's and the Ced 55a
  mosaic's narrowband goals are in it.
- **Broadband: the rules decide, not a habit.** High Gain reaches the band
  with the shortest subs, where 9 s of overhead per frame costs a 30-second
  L sub 23 % and the night 92 frames and 11 GB an hour. Stars clip
  at the same rate in High Gain at 2 minutes and in Extend Fullwell at
  about 5, so what decides is the star field, the overhead and the data
  volume, which is the computation this provider exists to do.
- **The 2-minute Extend Fullwell colour sets** taken on 2026-12-26
  reached 46–51 % in the read-noise factor alone.

## Inherited from the sky-brightness plan

Open points its reviews left to its step 3 and 4 design:
1. **The ranking figure needs a reference frame.** The planner ranks goals
   by one figure per filter; the time factor is in electrons per frame,
   so the figure needs a reference exposure, mode, read noise, gain and
   binning. With D9 the reference is the rung the planner would choose
   under the filter's typical sky, in the mode its goals use most.
2. **The moon-down ranking stays.** The planner ranks by the separation a
   rule requires at the call's time, Moon up or not, with its tie-breaks:
   transit band, progress, the filter in the wheel, hour angle. rig2's
   broadband width of 7 days, not 6, keeps that order. A model form
   must keep it too.
3. **A haze hold needs an expiry.** A target held for haze takes no frame,
   so nothing measures its haze again; the hold ends after a set time
   (E6).
4. **A target without moon-down frames** takes the filter's typical dark
   level, so its nebula or galaxy reads as haze until it has some.

The model's limits, from the study: `b` holds dark current and object
light, and the airmass term scales both; `c` = 0.37 underfits the glow
near the horizon; G's and B's scales rest on M31 frames 64–65° from the
Moon and L's on one geometry; H's fall-off is tested from 56° to 96°
and at 18°; one extinction, 0.061, serves every filter.

## Stages

| Stage | What | Status |
|---|---|---|
| E0 | This plan | In review |
| E1 | `exposure-model` service: `characterize_mode`, `get_camera_modes`, the store; `rp` stores a published camera table | Proposed |
| E2 | `rp`'s frame measurement records the target's highlight peak and clipped pixels | Proposed |
| E3 | The sky model in the provider, refit from `rp`'s frames; `predict_sky`; `rp`'s planner allows and ranks goals by the published model, the configured rule its fallback (the sky-brightness plan's step 3) | Proposed |
| E4 | Time-based goals in `rp-targets` and `rp`; `dark_exposures` on cameras; the planner chooses each pass's rung; `ui-htmx`'s goal editor for time goals | Proposed |
| E5 | `recommend_exposures` with catalogue highlights and star-core goals; **Suggest exposures** in `ui-htmx`'s framing view | Proposed |
| E6 | Live correction: each frame's measured sky against the prediction, a haze hold with an expiry (the sky-brightness plan's step 4) | Proposed |
| E7 | The scored record, and on rig2 a month of predictions against frames, which settles the probe-frame question | Proposed |

E1 to E5 make the first useful whole: measured modes, time goals, and
recommendations on rig2. The dark library that captures a master per
cooling rung and ladder rung is `rp`'s future dark-library provider
([rp.md § Future Considerations](../services/rp.md#future-considerations)),
a plan of its own; until it exists, the dark check reports and does
not block.
