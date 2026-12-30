# Plan: exposure-model, what a frame collects and the exposures that follow

**Status: E1 to E6 are built: the [`exposure-model`](../services/exposure-model.md)
service measures the camera's modes, fits the sky, recommends a target's
goals and scores its predictions, and `rp`'s planner holds goals back from
the Moon and chooses each time goal's sub length by what it publishes.
What remains is on rig2: its camera table and its sky are to measure and
publish, its filters to be given budgets, and the month of scored
predictions (E6) is to run.**

## Goal

A target's goals today name a filter, a readout mode, a sub length and a
count, chosen by the operator from experience. The right choice depends
on four facts: the camera mode's read noise and well depth, the sky's
brightness in that filter tonight, the brightest part of the target and
its stars, and what each frame costs in overhead. Choosing well makes a
large difference. On rig2, a 12-minute H sub on the Rosette in the
camera's Extend Fullwell mode carries more read noise than sky: the
read noise adds 85 % to the frame's noise, where High Gain Mode's adds
7 % (§ Worked example).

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
Moon avoidance and for the sub length of each pass: the shortest sub
that comfortably swamps the read noise with the sky (D14). Goals become
time-based, so the sub length can follow the sky night by night.

The plan carries forward [sky-brightness-model.md](sky-brightness-model.md):
its study is this provider's first sky fit, and its steps 3 (the
planner) and 4 (live correction) continue here as stages E3 and E5.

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
- **Overhead.** On the night of 2026-12-26, 123 frames from 01:12 to
  11:25 UTC kept the shutter open 88 % of the time. Each frame cost
  1.9 s of download and 1.4 s before the next exposure started; a
  dither and its settle about 29 s (20–58 s), every third frame; a
  filter change's refocus about 50 s; a temperature refocus about 43 s;
  an acquisition (slew, focus, centring, guiding) about 2.3 minutes.
  Dithers and acquisitions cost 17–18 minutes each over the night.
  2-minute subs ran at 12 s of overhead per frame, 5-minute subs at
  15 s, refocuses included.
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
| D9 | Who chooses a pass's sub length | `rp`'s planner, from the published parameters, the target's last frames and the ladder, for the reason it evaluates the Moon in-process (D2). `deep_sky.json` captures at the planner's duration already. A rung change re-baselines its HFR rule, as any new exposure does; with D12's band that happens a few times a night, and the temperature and frame-count refocus rules are unaffected (proposed) |
| D10 | Where a pass's sky comes from | The published model's prediction for the pass, scaled by the ratio of the goal's newest measured frame tonight to the model's prediction for that frame, so moonrise or haze since that frame shows in both directions. A frame `rp` has not measured yet does not count, so the ratio lags one frame. Without a measured frame tonight, the prediction alone; without a publication, the goal's fallback sub (proposed) |
| D11 | Fixed goals and what each goal counts | The count form stays beside the time form, for star-core goals and any work that needs one exposure. Goals match frames as `rp-targets` matches them today: a setting a goal leaves unset matches any value. A time goal counts every good frame it matches, whatever its exposure, except frames of an exposure that a fixed goal matching the same frames names; those count for the fixed goal alone, and the time goal's passes never take that exposure as a rung. Progress therefore does not depend on the ladder: frames of exposures off the ladder, or of a rung later dropped, keep counting. Two goals that could count the same frame are refused, as they are today, which now covers two time goals that overlap (proposed) |
| D12 | Rung changes within a night | With hysteresis: the planner moves to a longer rung when the current rung's swamp factor falls below the target (default 10), and to a shorter rung only when the shorter one clears the target by a margin (default 20 %, a factor of 12), so a sky near the target does not flap the subs between neighbours. A current rung that is no longer allowed, because the target would now clip or, once the dark check blocks, its master is missing, is left at once for the pass rule's choice among the allowed rungs. The current rung is the exposure of the goal's newest frame tonight; a night's first pass takes the base rule (proposed) |
| D13 | Service basics | Port 11175, a redb store keyed by camera and target, the observatory credential, registered with `rp` like `focus-model` (proposed) |
| D14 | The exposure principle | The shortest sub that comfortably swamps the read noise with the sky, so fewer frames are lost to satellites, cloud and a bad focus and focus drifts less within a frame. "Comfortably" is a swamp factor, sky electrons per frame over read noise squared, of 10 by default, where the read noise adds 5 % to a frame's noise. The longest rung is a ceiling for skies too dark to swamp, not a goal (owner, 2026-12-27; the factor of 10 proposed) |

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

Each mode is measured at every binning the camera offers, or at the
ones the call names, since a binned pixel's read noise and its usable
well in electrons differ from a single pixel's. The table keeps every
measurement with its date, the camera's unique id and the driver's
version, which tell a different camera or driver apart. A change neither
shows, such as the camera's firmware or its vendor SDK, shows as drift in
the scored record, and a new `characterize_mode` run answers it.
`get_camera_modes` reads it.

### The sky model

The sky-brightness study's model, per frame, in electrons per second
per pixel above bias ([sky-brightness-model.md § The model](sky-brightness-model.md#the-model)):

```text
rate = b[target, filter, mode] × (1 + c × (X − 1)) + s[filter] × B_moon(k)
```

The provider refits it from the frames `rp` records, as the study did,
and `predict_sky(target, filter, mode, time)` answers from it. A
target with too few moon-down frames to fix its own `b` takes the
filter's typical dark level in that mode, the median `b` of the
targets that have one, at its airmass.

### Target highlights

Before a target has frames, from catalogues:
- **stars:** the catalogue's stars in the framed field, with a per-filter,
  per-mode flux scale the provider calibrates from the rig's plate-solved
  frames, give each star's peak in electrons per second;
- **the target:** a galaxy's or a globular cluster's catalogue magnitude is
  the object's own light, and with its size gives a first estimate of its
  brightest region, deliberately cautious. A nebula, a cluster with
  nebulosity or a reflection nebula gets none, because its catalogue
  magnitude is mostly starlight; its first frames measure it.

Once frames exist, each frame's measured highlights replace the
estimate (§ Measuring for probe frames). Which star catalogue the
provider reads is for E4's design: the plate solver's local database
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
- for each goal, the swamp factor its rung reaches, the stars it clips per frame,
  the target's margin to clipping, and the reasons in one line each;
- goals in one filter listed together, so the planner's filter changes,
  each of which costs a focus run, stay few.

A filter the model has no sky for, because the rig has no frames
through it yet, gets its share of the total but no mode or sub: the
recommendation says so, the caller sets them, and the frames that
follow give the filter its sky.

It changes nothing: the caller writes the goals with `set_goals`.
`ui-htmx`'s framing view offers it as **Suggest exposures** once the
target is framed.

### The scored record

Every prediction the provider publishes or answers is kept, and each
frame that follows is scored against it: its sky, its highlights and
its clipped stars. `get_model_record` reads the scores, so a drifting
model or a poor catalogue estimate shows.

## The rules

**The principle (D14).** Each pass takes the shortest sub that
comfortably swamps the read noise with the sky. A frame is
sky-limited when its sky electrons are many times its read noise
squared; beyond that, a longer sub buys almost no signal-to-noise and
risks more: a satellite, a cloud, a gust or a soft focus spoils a
longer stretch of the night, and focus drifts further within each frame.

**Swamping.** For a sub of `t` minutes with sky `r` e⁻/min/px and read
noise `RN`, the swamp factor is

```text
F = r·t / RN²
```

and the read noise adds `√(1 + 1/F) − 1` to the frame's noise: 5 % at
the default target `F` = 10, 10 % at 5, 15 % at 3. `r`, `RN` and the
usable well are per output pixel at the goal's binning, from the camera
table's entry for that binning.

**Constraints.** A sub length is allowed when:
- it is a rung of the camera's ladder (D7);
- the target's brightest region stays within the usable well;
- stars it clips are recovered by the filter's star-core goal (D6), so
  stars do not limit it;
- once the dark library holds darks, the library has a master for it
  at that mode and the night's cooling rung. Until it does, a missing
  dark is named in the reasons and blocks nothing.

**The pass's sub length.** For a time goal the planner takes the
shortest allowed rung whose swamp factor reaches the target, or the
longest allowed rung when none does: a sky too dark to swamp within
the ladder takes the ceiling. It moves from the current rung only as
D12 allows. An exposure a fixed goal of the same frames names is not a
rung for it (D11). Its sky is D10's.

**The mode.** For each filter the recommendation takes the mode with
the lowest read noise whose swamping rung keeps the target unclipped,
because the lowest read noise swamps the sky in the shortest sub. A
mode with a deeper well and more read noise is chosen only where every
quieter mode would clip the target at its swamping rung and the deeper
mode's own rung reaches the swamp target: where the sky is too dark to
swamp any mode, a deeper well buys a longer sub with more noise than the
sub gains. Where no mode has an unclipped rung that reaches it, the mode
and rung with the highest swamp factor that keeps the target unclipped
is taken.

**Overhead.** Overhead does not lengthen a sub: weighing it in the
rung choice would trade the principle for a few percent of shutter
time. It is reported, and it sets two things:
- the ladder's shortest rung, which the operator chooses for the
  frames and data an hour it costs;
- how often the run dithers. A dither costs about 29 s on rig2, so a
  dither every third frame costs a 1-minute sub 18 % of the night and a
  12-minute sub 2 %. Dithering by time, about every 10 minutes, costs
  5–10 % at any sub of a minute or more, and `deep_sky` gains a dither
  interval in time beside its count of frames (E4).

The recommendation reports, per goal, the swamp factor its rung
reaches, the read noise's share of the frame's noise, and the overhead
share an hour: about 3.3 s per frame for download and restart, the
dithers, and a filter change's refocus of about 50 s.

**Star-core goals.** When the chosen rung clips stars, the
recommendation adds a fixed goal in the same filter and settings: a
short exposure below the ladder's shortest rung that holds the
brightest of them, and a count enough to stack them clean, for the
processing to merge into the cores.

**The ratio.** The total is split by the ratio and each share is
rounded to whole minutes; the ratio sets each goal's integration and
nothing else. The order the filters are imaged in stays the planner's:
a target's first incomplete goal in plan order, or under Moon
avoidance the allowed goal whose filter's rule is the strictest
([rp.md § Dynamic Planner](../services/rp.md#dynamic-planner)), so a
target's filters are worked through in turn, not side by side. A time
goal's progress, for ranking targets, is its good integration over the
integration asked.

## Time-based goals in `rp`

An `AcquisitionGoal` takes one of two forms:
- **time:** filter, binning, readout mode, gain, offset, `integration`
  (a humantime duration) and `fallback_sub` (a rung);
- **fixed:** today's goal, with `exposure_duration` and `desired_count`.

Progress for a time goal is the summed exposure of the good frames it
counts (D11), read from the filenames as today
([rp.md § Progress derivation](../services/rp.md#progress-derivation)).
Frames already on disk keep counting: a fixed goal converted to a time
goal asks for its count times its exposure, and its frames, of any
exposure, sum to the same. `get_next_target`'s `exposure.duration_secs` is the planner's
rung for the pass. A goal is met when its good integration reaches the
integration asked.

The planner's mosaic forecast
([rp.md § Mosaic Blocks](../services/rp.md#mosaic-blocks)) and its Moon
cost read a time goal's remaining integration directly. `ui-htmx`'s
goal chips show a time goal as `L 6h 51m · 2h 10m` (asked, good).

## The published model

`exposure-model` publishes to `rp` through a tool `rp` serves, and `rp`
stores the publication in its own store, not its configuration:
- per camera mode, gain, offset and binning: bias, conversion gain,
  read noise and usable well, with the camera's unique id and driver
  version they were measured with;
- per filter: the sky model's scale `s` and extinction `k`, and the
  airmass term `c`;
- per filter and mode: the typical dark level, for targets without
  their own;
- per target, filter and mode: the dark level `b` and the highlight
  peaks the provider has measured or estimated.

Each publication carries the time it was fitted. The planner uses the
newest, and ignores a camera entry whose camera now reports another
unique id or driver version, as if nothing were published for that
camera. With nothing published, it holds goals back by the configured
Moon rule and takes each time goal's `fallback_sub`.

## Measuring for probe frames

`rp`'s frame measurement (`image_analysis`) records, beside its
background and its stars, what the highlight comparison needs:
- the peak of the target's brightest region, a 5 × 5 median, in ADU,
  inside the target's catalogue footprint;
- the pixels inside that footprint at or above the mode's usable well
  and at the clip level.

The provider scores its catalogue estimates against these. If they
miss by more than D12's margin absorbs, often enough that the
first frames of a target clip or miss the swamp target, the record is the
case for probe frames, and the decision returns to the owner (E6).

## Worked example: rig2

D14 applied to rig2's table and skies, with the ladder 30 s, 1, 2, 3,
5, 8, 10 and 12 minutes, the swamp target of 10, and for broadband the
limit M31's nucleus sets: 129 e⁻/s in L, 54 in G and 40 in B, measured
on 2026-12-26. The nucleus clips L at 2.8 minutes in High Gain, 3.2 in
PhotoGraphic DSO and 7.4 in Extend Fullwell 2CMS. Each cell is the
pass's rung, the swamp factor it reaches and what the read noise adds
to the frame's noise:

| Filter (sky, e⁻/min/px) | High Gain 56 | PhotoGraphic DSO 30 | Extend Fullwell 2CMS 0 |
|---|---|---|---|
| L (39.4) | 30 s, F 12, +4 % | 2 min, F 14, +4 % | 5 min, F 7, +7 % (clip limit) |
| G (15.4) | 2 min, F 18, +3 % | 5 min, F 13, +4 % | 12 min, F 6, +8 % |
| B (12.4) | 2 min, F 15, +3 % | 5 min, F 11, +5 % | 12 min, F 5, +9 % |
| H, vdB 34 (1.7) | 10 min, F 10, +5 % | 12 min, F 4, +13 % | 12 min, F 1, +56 % |
| H, Rosette (1.0) | 12 min, F 7, +7 % | 12 min, F 2, +22 % | 12 min, F 0.4, +85 % |
| S, NGC 2264 (0.84) | 12 min, F 6, +8 % | 12 min, F 2, +25 % | 12 min, F 0.3, +97 % |

What follows:
- **High Gain Mode everywhere on rig2,** because its 1.3 e⁻ swamps the sky
  in the shortest subs: 30 s to 2 minutes in broadband, 10 minutes in H
  on vdB 34. Rosette's and NGC 2264's narrowband skies cannot be swamped
  within 12 minutes in any mode; High Gain at the ceiling comes closest,
  and Extend Fullwell 2CMS there nearly doubles the noise, which puts
  NGC 2264's and the Ced 55a mosaic's narrowband goals in the wrong mode.
- **The ladder's floor is the operator's call.** High Gain swamps L in
  30 s, at 108 frames and 13 GB an hour. A floor of 1 minute halves both
  and still swamps L 23 times over.
- **Dithering by time matters once subs are short.** At 1-minute subs a
  dither every third frame costs 18 % of the night, a dither every 10
  minutes 10 %.

## Inherited from the sky-brightness plan

Open points its reviews left to its step 3 and 4 design:
1. **The ranking figure needs a reference frame.** The planner ranks goals
   by one figure per filter; the time factor is in electrons per frame,
   so the figure needs a reference exposure, mode, read noise, gain and
   binning. With D9 the reference is the rung the planner would choose
   under the filter's typical sky, in the mode its goals use most. E3
   comes before the ladder (E4), so until then the reference is the
   exposure and mode most of the filter's goals use. The allow
   threshold stays as step 3 designed it: a per-filter budget, the
   largest time factor a goal may cost, configured in
   `planner.moon_avoidance`; only the fitted parameters come from the
   publication (D2).
2. **The moon-down ranking stays.** The planner ranks by the separation a
   rule requires at the call's time, Moon up or not, with its tie-breaks:
   transit band, progress, the filter in the wheel, hour angle. rig2's
   broadband width of 7 days, not 6, keeps that order. A model form
   must keep it too.
3. **A haze hold needs an expiry.** A target held for haze takes no frame,
   so nothing measures its haze again; the hold ends after a set time
   (E5).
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
| E0 | This plan | Done |
| E1 | `exposure-model` service: `characterize_mode`, `get_camera_modes`, the store; `rp` stores a published camera table ([exposure-model.md](../services/exposure-model.md), [rp.md § Published Exposure Model](../services/rp.md#published-exposure-model)) | Done; rig2's table is measured by a run on the rig |
| E2 | `rp`'s frame measurement records the target's highlight peak and clipped pixels: `target_highlight` in `image_analysis`, `frame_measured` and `measure_basic`, over the target's catalogue disc ([rp.md § The target's highlight](../services/rp.md#the-targets-highlight)) | Done |
| E3 | The sky model in the provider, refit from `rp`'s frames; `predict_sky`; `rp`'s planner allows and ranks goals by the published model, the configured rule its fallback (the sky-brightness plan's step 3) | Done; rig2 plans by its rules until its sky is published and its filters have budgets |
| E4 | Time-based goals and recommendations: time goals in `rp-targets` and `rp`; `dark_exposures` on cameras; `recommend_exposures` with catalogue highlights and star-core goals; the planner chooses each pass's rung ([rp.md § The Sub Length](../services/rp.md#the-sub-length)); `deep_sky`'s dither interval in time; `ui-htmx`'s goal editor for time goals and **Suggest exposures** in its framing view | Done |
| E5 | Live correction: each frame's measured sky against the prediction, a haze hold with an expiry (the sky-brightness plan's step 4) | Done; it acts on filters with a budget, on targets with a dark level of their own |
| E6 | The scored record: `score_frames`, `get_model_record` and `session-runner`'s nightly `exposure_model.json` ([exposure-model.md § The scored record](../services/exposure-model.md#the-scored-record)); and on rig2 a month of predictions against frames, which settles the probe-frame question | Record and workflow done; the month on rig2 is to run |

The rung choice and the highlight estimates that limit it come in one
stage, E4, so the target-unclipped constraint has its input from a time
goal's first pass. A target with neither a catalogue estimate nor a
measured frame in a filter, a nebula or a target added by its coordinates
alone, takes its goal's `fallback_sub` there until its first frame is
measured.

E1 to E4 make the first useful whole: measured modes, time goals, and
recommendations on rig2. The dark library that captures a master per
cooling rung and ladder rung is `rp`'s future dark-library provider
([rp.md § Future Considerations](../services/rp.md#future-considerations)),
a plan of its own; until it exists, the dark check reports and does
not block.
